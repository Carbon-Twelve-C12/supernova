//! Environmental Oracle System for Supernova Blockchain
//!
//! This module implements a decentralized oracle system for verifying environmental claims
//! such as renewable energy certificates (RECs) and carbon offsets. It prevents gaming
//! by requiring cryptographic proofs, multi-oracle consensus, and economic incentives.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

use crate::environmental::bond::BondResolver;
use crate::environmental::emissions::{
    CarbonOffsetInfo, EnergySourceInfo, EnergySourceType, RECCertificateInfo, VerificationStatus,
};

/// Domain-separation tag (with embedded layout version) for the bytes an oracle
/// signs when answering a verification request. It prefixes every signed
/// message so a signature can never be reused under a different layout version
/// or — once emissions/retirement attestations are added in later
/// carbon-negative steps — under a different attestation type. Any change to the
/// signed-message layout MUST bump the `_v1` suffix.
const ENV_ATTESTATION_DOMAIN_V1: &[u8] = b"SNOVA_ENV_ORACLE_SUBMISSION_v1";

/// Oracle error types
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum OracleError {
    #[error("Oracle not registered: {0}")]
    OracleNotRegistered(String),

    #[error("Invalid signature: {0}")]
    InvalidSignature(String),

    #[error("Insufficient stake: required {required}, has {has}")]
    InsufficientStake { required: u64, has: u64 },

    #[error("Data verification failed: {0}")]
    VerificationFailed(String),

    #[error("Consensus not reached: {0}")]
    ConsensusNotReached(String),

    #[error("Oracle slashed: {0}")]
    OracleSlashed(String),

    #[error("Invalid proof: {0}")]
    InvalidProof(String),

    #[error("Expired data: {0}")]
    ExpiredData(String),

    #[error("Duplicate submission")]
    DuplicateSubmission,

    #[error("Network error: {0}")]
    NetworkError(String),

    #[error("Internal lock poisoned — another thread panicked while holding the lock")]
    LockPoisoned,
}

/// Oracle reputation and stake information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OracleInfo {
    /// Oracle identifier (display handle)
    pub oracle_id: String,

    /// Oracle's post-quantum (ML-DSA / Dilithium) public key. Every submission
    /// is authenticated against this key (carbon-negative Step 1); an oracle
    /// with an empty key cannot be registered.
    pub public_key: Vec<u8>,

    /// Outpoint (txid, vout) of this oracle's on-chain stake bond, if registered
    /// with one (carbon-negative Step 4). The authoritative stake is the LIVE
    /// value of this UTXO (see [`crate::environmental::bond::BondResolver`]);
    /// `stake_amount` caches the value observed at registration. `None` for
    /// oracles created via the legacy registry path until they post a bond.
    pub bond_outpoint: Option<([u8; 32], u32)>,

    /// Cached stake value (nova units), derived from the bond at registration.
    pub stake_amount: u64,

    /// Reputation score (0-1000)
    pub reputation_score: u32,

    /// Number of correct verifications
    pub correct_verifications: u64,

    /// Number of incorrect verifications
    pub incorrect_verifications: u64,

    /// Last activity timestamp
    pub last_activity: DateTime<Utc>,

    /// Specializations (e.g., "REC", "carbon_offset", "energy_grid")
    pub specializations: HashSet<String>,

    /// Whether oracle is currently active
    pub is_active: bool,

    /// Slashing history
    pub slashing_events: Vec<SlashingEvent>,
}

/// Slashing event record
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlashingEvent {
    pub timestamp: DateTime<Utc>,
    pub amount: u64,
    pub reason: String,
}

/// Environmental data submission from an oracle
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OracleSubmission {
    /// Oracle identifier
    pub oracle_id: String,

    /// Type of data (e.g., "rec_certificate", "carbon_offset", "grid_mix")
    pub data_type: String,

    /// Reference ID for the data (e.g., certificate ID)
    pub reference_id: String,

    /// Actual data payload
    pub data: EnvironmentalData,

    /// Cryptographic proof of data authenticity
    pub proof: CryptographicProof,

    /// Timestamp of submission
    pub timestamp: DateTime<Utc>,

    /// Oracle's signature
    pub signature: Vec<u8>,

    /// Additional metadata
    pub metadata: HashMap<String, String>,
}

/// Environmental data types that can be verified
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EnvironmentalData {
    /// Renewable Energy Certificate
    RECCertificate {
        certificate_id: String,
        issuer: String,
        amount_mwh: f64,
        generation_start: DateTime<Utc>,
        generation_end: DateTime<Utc>,
        location: String,
        energy_type: EnergySourceType,
        registry_url: String,
    },

    /// Carbon Offset
    CarbonOffset {
        offset_id: String,
        issuer: String,
        amount_tonnes: f64,
        project_type: String,
        project_location: String,
        vintage_year: u16,
        registry_url: String,
    },

    /// Regional Grid Energy Mix
    GridEnergyMix {
        region_id: String,
        timestamp: DateTime<Utc>,
        energy_sources: Vec<EnergySourceInfo>,
        total_generation_mwh: f64,
        carbon_intensity: f64,
        data_source: String,
    },

    /// Mining Operation Energy Data
    MiningEnergyData {
        miner_id: String,
        timestamp: DateTime<Utc>,
        energy_consumption_mwh: f64,
        renewable_percentage: f64,
        location: String,
        meter_readings: Vec<MeterReading>,
    },
}

/// Smart meter reading with cryptographic attestation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeterReading {
    pub meter_id: String,
    pub timestamp: DateTime<Utc>,
    pub energy_kwh: f64,
    pub power_kw: f64,
    pub attestation: Vec<u8>, // Signed by meter's secure element
}

/// Cryptographic proof for data verification
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CryptographicProof {
    /// Type of proof (e.g., "merkle", "signature", "zkproof")
    pub proof_type: String,

    /// The actual proof data
    pub proof_data: Vec<u8>,

    /// Root hash or commitment
    pub commitment: [u8; 32],

    /// Additional verification parameters
    pub parameters: HashMap<String, Vec<u8>>,
}

// ============================================================================
// Byzantine Fault Tolerance Enhancement
// ============================================================================

/// Byzantine Oracle Configuration
/// 
/// SECURITY: Enhanced Byzantine fault tolerance with 75% threshold instead of 67%.
/// This provides stronger resistance against coordinated oracle attacks.
pub struct ByzantineOracleConfig;

impl ByzantineOracleConfig {
    /// Byzantine fault tolerance threshold
    /// 
    /// SECURITY: Increased from 67% (2/3) to 75% (3/4) for stronger resistance.
    /// 
    /// Attack Analysis:
    /// - At 67%: Attacker needs >33% malicious oracles (4 out of 12)
    /// - At 75%: Attacker needs >25% malicious oracles (3 out of 12)
    /// 
    /// Additional security margin makes coordinated attacks significantly harder.
    pub const BYZANTINE_THRESHOLD_PERCENT: u8 = 75; // 75% super-majority
    pub const BYZANTINE_THRESHOLD: f64 = 0.75;
    
    /// Minimum oracle count for security
    /// 
    /// With fewer oracles, Byzantine tolerance is weaker.
    /// Minimum 7 ensures meaningful Byzantine resistance.
    pub const MIN_ORACLES: usize = 7;
    
    /// Minimum reputation score for oracle participation
    /// 
    /// Only trusted oracles (reputation >= 80%) participate in consensus.
    /// This filters out unreliable or potentially malicious oracles.
    pub const MIN_REPUTATION_SCORE: u32 = 800; // 80% out of 1000
    
    /// Agreement tolerance for numeric values
    /// 
    /// For numeric data (e.g., emissions), values within 5% are considered agreement.
    pub const VALUE_AGREEMENT_TOLERANCE: f64 = 0.05; // 5%
}

/// Oracle consensus mechanism
#[derive(Debug, Clone)]
pub struct OracleConsensus {
    /// Minimum number of oracles required for consensus
    pub min_oracles: usize,

    /// Required agreement percentage (e.g., 75 for 3/4 super-majority)
    /// SECURITY FIX (P1-002): Increased from 67 to 75
    pub consensus_threshold: u8,

    /// Submission timeout
    pub submission_timeout: Duration,

    /// Verification timeout
    pub verification_timeout: Duration,

    /// Reward distribution parameters
    pub reward_params: RewardParameters,
}

/// Parameters for oracle rewards and penalties
#[derive(Debug, Clone)]
pub struct RewardParameters {
    /// Base reward for correct verification
    pub base_reward: u64,

    /// Penalty for incorrect verification
    pub incorrect_penalty: u64,

    /// Penalty for non-participation
    pub non_participation_penalty: u64,

    /// Bonus for being first correct oracle
    pub first_oracle_bonus: u64,

    /// Reputation multiplier
    pub reputation_multiplier: f64,
}

/// Environmental Oracle System
pub struct EnvironmentalOracle {
    /// Registered oracles
    oracles: Arc<RwLock<HashMap<String, OracleInfo>>>,

    /// Pending verifications
    pending_verifications: Arc<RwLock<HashMap<String, VerificationRequest>>>,

    /// Completed verifications
    completed_verifications: Arc<RwLock<HashMap<String, VerificationResult>>>,

    /// Oracle submissions by verification ID
    oracle_submissions: Arc<RwLock<HashMap<String, Vec<OracleSubmission>>>>,

    /// Consensus parameters
    consensus_params: OracleConsensus,

    /// Minimum stake required to be an oracle
    min_oracle_stake: u64,

    /// Trusted data registries for cross-verification
    trusted_registries: Arc<RwLock<HashMap<String, RegistryInfo>>>,

    /// Cache of verified data
    verification_cache: Arc<RwLock<HashMap<String, CachedVerification>>>,

    /// Oracle performance metrics
    oracle_metrics: Arc<RwLock<HashMap<String, OracleMetrics>>>,
}

/// Verification request submitted to oracles
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationRequest {
    /// Unique request ID
    pub request_id: String,

    /// Type of verification needed
    pub verification_type: String,

    /// Data to verify
    pub data: EnvironmentalData,

    /// Requester (miner ID)
    pub requester: String,

    /// Request timestamp
    pub timestamp: DateTime<Utc>,

    /// Expiry time
    pub expiry: DateTime<Utc>,

    /// Required specializations
    pub required_specializations: HashSet<String>,

    /// Bounty offered for verification
    pub bounty: u64,
}

/// Result of oracle verification
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationResult {
    /// Request ID
    pub request_id: String,

    /// Final verification status
    pub status: VerificationStatus,

    /// Consensus details
    pub consensus_details: ConsensusDetails,

    /// Participating oracles
    pub participating_oracles: Vec<String>,

    /// Timestamp of completion
    pub completed_at: DateTime<Utc>,

    /// Additional verified data
    pub verified_data: Option<HashMap<String, String>>,

    /// Proof of consensus
    pub consensus_proof: [u8; 32],
}

/// Details about consensus achievement
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsensusDetails {
    pub total_oracles: usize,
    pub agreeing_oracles: usize,
    pub disagreeing_oracles: usize,
    pub consensus_percentage: f64,
    pub consensus_reached: bool,
}

/// Trusted registry information
#[derive(Debug, Clone)]
pub struct RegistryInfo {
    pub registry_id: String,
    pub registry_type: String,
    pub api_endpoint: String,
    pub public_key: Vec<u8>,
    pub supported_data_types: HashSet<String>,
}

/// Cached verification result
#[derive(Debug, Clone)]
pub struct CachedVerification {
    pub result: VerificationResult,
    pub cached_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Oracle performance metrics
#[derive(Debug, Clone, Default)]
pub struct OracleMetrics {
    pub total_verifications: u64,
    pub successful_verifications: u64,
    pub failed_verifications: u64,
    pub average_response_time: Duration,
    pub total_rewards_earned: u64,
    pub total_penalties_paid: u64,
}

impl EnvironmentalOracle {
    /// Create a new Environmental Oracle system
    pub fn new(min_stake: u64) -> Self {
        // SECURITY FIX (P1-002): Use enhanced Byzantine fault tolerance
        let consensus_params = OracleConsensus {
            min_oracles: ByzantineOracleConfig::MIN_ORACLES,        // 7 minimum (increased from 3)
            consensus_threshold: ByzantineOracleConfig::BYZANTINE_THRESHOLD_PERCENT, // 75% (increased from 67%)
            submission_timeout: Duration::from_secs(300),   // 5 minutes
            verification_timeout: Duration::from_secs(600), // 10 minutes
            reward_params: RewardParameters {
                base_reward: 100,              // 100 NOVA
                incorrect_penalty: 500,        // 500 NOVA
                non_participation_penalty: 50, // 50 NOVA
                first_oracle_bonus: 50,        // 50 NOVA bonus
                reputation_multiplier: 1.5,
            },
        };

        Self {
            oracles: Arc::new(RwLock::new(HashMap::new())),
            pending_verifications: Arc::new(RwLock::new(HashMap::new())),
            completed_verifications: Arc::new(RwLock::new(HashMap::new())),
            oracle_submissions: Arc::new(RwLock::new(HashMap::new())),
            consensus_params,
            min_oracle_stake: min_stake,
            trusted_registries: Arc::new(RwLock::new(HashMap::new())),
            verification_cache: Arc::new(RwLock::new(HashMap::new())),
            oracle_metrics: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Register a new oracle
    pub fn register_oracle(
        &self,
        oracle_id: String,
        public_key: Vec<u8>,
        bond_txid: [u8; 32],
        bond_vout: u32,
        specializations: HashSet<String>,
        bonds: &dyn BondResolver,
    ) -> Result<(), OracleError> {
        // Fail-closed: an oracle with no public key can never be authenticated,
        // so it must not be registerable (carbon-negative Step 1).
        if public_key.is_empty() {
            return Err(OracleError::InvalidSignature(
                "oracle public key must not be empty".to_string(),
            ));
        }
        // Stake must be a real, unspent on-chain bond committing to this key
        // (carbon-negative Step 4) — not a self-declared integer.
        let stake_amount = bonds
            .resolve_bond(&bond_txid, bond_vout, &public_key)
            .ok_or_else(|| {
                OracleError::InvalidProof(
                    "oracle stake bond is missing, spent, malformed, or not bound to this key"
                        .to_string(),
                )
            })?;
        if stake_amount < self.min_oracle_stake {
            return Err(OracleError::InsufficientStake {
                required: self.min_oracle_stake,
                has: stake_amount,
            });
        }

        let oracle_info = OracleInfo {
            oracle_id: oracle_id.clone(),
            public_key,
            bond_outpoint: Some((bond_txid, bond_vout)),
            stake_amount,
            reputation_score: 500, // Start with neutral reputation
            correct_verifications: 0,
            incorrect_verifications: 0,
            last_activity: Utc::now(),
            specializations,
            is_active: true,
            slashing_events: vec![],
        };

        self.oracles
            .write()
            .map_err(|_| OracleError::LockPoisoned)?
            .insert(oracle_id.clone(), oracle_info);
        self.oracle_metrics
            .write()
            .map_err(|_| OracleError::LockPoisoned)?
            .insert(oracle_id, OracleMetrics::default());

        Ok(())
    }

    /// Current on-chain stake of an oracle, resolved live from its bond UTXO
    /// (carbon-negative Step 4). Returns 0 if the oracle is unknown, has no
    /// bond, or its bond has been spent / withdrawn — so a slashed or exited
    /// oracle genuinely loses its economic weight, unlike the old in-memory
    /// integer. This is the value later steps will weight attestations by.
    pub fn live_stake(&self, oracle_id: &str, bonds: &dyn BondResolver) -> u64 {
        let oracles = match self.oracles.read() {
            Ok(o) => o,
            Err(_) => return 0,
        };
        let info = match oracles.get(oracle_id) {
            Some(i) => i,
            None => return 0,
        };
        match info.bond_outpoint {
            Some((txid, vout)) => bonds.resolve_bond(&txid, vout, &info.public_key).unwrap_or(0),
            None => 0,
        }
    }

    /// Submit a verification request
    pub fn request_verification(
        &self,
        data: EnvironmentalData,
        requester: String,
        bounty: u64,
        required_specializations: HashSet<String>,
    ) -> Result<String, OracleError> {
        let request_id = self.generate_request_id(&data, &requester);

        // Check cache first
        if let Some(cached) = self.check_cache(&request_id) {
            return Ok(cached.result.request_id);
        }

        let request = VerificationRequest {
            request_id: request_id.clone(),
            verification_type: self.get_data_type(&data),
            data,
            requester,
            timestamp: Utc::now(),
            // `Duration::from_std` only fails if the input exceeds ~292B
            // years (i64 ms overflow); any realistic timeout fits. Fall
            // back to zero on the impossible overflow rather than panic.
            expiry: Utc::now()
                + chrono::Duration::from_std(self.consensus_params.verification_timeout)
                    .unwrap_or_else(|_| chrono::Duration::zero()),
            required_specializations,
            bounty,
        };

        self.pending_verifications
            .write()
            .map_err(|_| OracleError::LockPoisoned)?
            .insert(request_id.clone(), request);

        Ok(request_id)
    }

    /// Submit oracle verification data
    pub fn submit_verification(
        &self,
        oracle_id: String,
        request_id: String,
        verification_data: OracleSubmission,
    ) -> Result<(), OracleError> {
        // Ensure submission payload's oracle_id matches the authenticated caller
        if verification_data.oracle_id != oracle_id {
            return Err(OracleError::InvalidSignature(
                "Submission oracle_id does not match caller".to_string(),
            ));
        }

        // Reject submissions for already-completed requests to prevent reward replay
        {
            let completed = self
                .completed_verifications
                .read()
                .map_err(|_| OracleError::LockPoisoned)?;
            if completed.contains_key(&request_id) {
                return Err(OracleError::VerificationFailed(format!(
                    "Verification request {} already completed",
                    request_id
                )));
            }
        }

        // Verify oracle is registered, active, and signature is valid.
        // Scoped so the read guard on `self.oracles` is dropped BEFORE
        // `process_consensus` -> `distribute_rewards_and_penalties` acquires
        // `self.oracles.write()` (prevents guaranteed RwLock self-deadlock).
        {
            let oracles = self
                .oracles
                .read()
                .map_err(|_| OracleError::LockPoisoned)?;
            let oracle_info = oracles
                .get(&oracle_id)
                .ok_or_else(|| OracleError::OracleNotRegistered(oracle_id.clone()))?;

            if !oracle_info.is_active {
                return Err(OracleError::OracleSlashed(oracle_id));
            }

            // Verify the submission's signature against the registered oracle's
            // ML-DSA public key (carbon-negative Step 1). Fail-closed.
            if !self.verify_oracle_signature(&verification_data, &request_id, &oracle_info.public_key)
            {
                return Err(OracleError::InvalidSignature(
                    "Invalid oracle signature".to_string(),
                ));
            }
        }

        // Add submission (enforce at-most-one submission per oracle per request)
        let mut submissions = self
            .oracle_submissions
            .write()
            .map_err(|_| OracleError::LockPoisoned)?;
        let entry = submissions.entry(request_id.clone()).or_default();
        if entry.iter().any(|s| s.oracle_id == oracle_id) {
            return Err(OracleError::VerificationFailed(format!(
                "Oracle {} already submitted verification for request {}",
                oracle_id, request_id
            )));
        }
        entry.push(verification_data);

        // Check if we have enough submissions for consensus
        let submission_count = entry.len();
        if submission_count >= self.consensus_params.min_oracles {
            drop(submissions);
            self.process_consensus(&request_id)?;
        }

        Ok(())
    }

    /// Process consensus for a verification request
    /// 
    /// SECURITY FIX (P1-002): Enhanced Byzantine fault tolerance with:
    /// - Reputation filtering (only trusted oracles participate)
    /// - 75% super-majority threshold (increased from 67%)
    /// - Minimum oracle count enforcement (7 minimum)
    ///
    /// # Arguments
    /// * `request_id` - Verification request to process
    ///
    /// # Returns
    /// * `Ok(())` - Consensus achieved and result stored
    /// * `Err(OracleError)` - Consensus failed or insufficient trusted oracles
    fn process_consensus(&self, request_id: &str) -> Result<(), OracleError> {
        let submissions = self
            .oracle_submissions
            .read()
            .map_err(|_| OracleError::LockPoisoned)?;
        let oracle_submissions = submissions
            .get(request_id)
            .ok_or_else(|| OracleError::ConsensusNotReached("No submissions".to_string()))?;

        // SECURITY FIX: Filter by reputation first
        // Only oracles with reputation >= 800 (80%) participate in consensus
        let oracles_lock = self
            .oracles
            .read()
            .map_err(|_| OracleError::LockPoisoned)?;
        let trusted_submissions: Vec<&OracleSubmission> = oracle_submissions
            .iter()
            .filter(|submission| {
                if let Some(oracle) = oracles_lock.get(&submission.oracle_id) {
                    oracle.reputation_score >= ByzantineOracleConfig::MIN_REPUTATION_SCORE
                } else {
                    false // Unknown oracle - exclude
                }
            })
            .collect();
        drop(oracles_lock);

        // SECURITY: Verify minimum trusted oracle count
        if trusted_submissions.len() < self.consensus_params.min_oracles {
            return Err(OracleError::ConsensusNotReached(format!(
                "Insufficient trusted oracles: {} < {} required",
                trusted_submissions.len(),
                self.consensus_params.min_oracles
            )));
        }

        // Group trusted submissions by verification result
        let mut verification_groups: HashMap<String, Vec<&OracleSubmission>> = HashMap::new();
        for submission in &trusted_submissions {
            let key = self.hash_verification_data(&submission.data);
            verification_groups.entry(key).or_default().push(*submission);
        }

        // Find the majority group among TRUSTED oracles
        let total_trusted = trusted_submissions.len();
        let mut majority_group = None;
        let mut max_count = 0;

        for (key, group) in &verification_groups {
            if group.len() > max_count {
                max_count = group.len();
                majority_group = Some(key.clone());
            }
        }

        // SECURITY: Check if consensus is reached with 75% threshold
        let consensus_percentage = (max_count as f64 / total_trusted as f64) * 100.0;
        let consensus_reached =
            consensus_percentage >= self.consensus_params.consensus_threshold as f64;

        if !consensus_reached {
            return Err(OracleError::ConsensusNotReached(format!(
                "Insufficient consensus among trusted oracles: {:.1}% < {}% required (max_count={}, total_trusted={})",
                consensus_percentage,
                self.consensus_params.consensus_threshold,
                max_count,
                total_trusted
            )));
        }

        // `majority_group` is Some whenever `verification_groups` has at
        // least one entry, which is guaranteed above by the `trusted_
        // submissions.len() >= min_oracles` check. Propagate defensively.
        let majority_key = majority_group.ok_or_else(|| {
            OracleError::ConsensusNotReached(
                "No majority group after consensus (invariant violation)".to_string(),
            )
        })?;

        let majority_representative = verification_groups
            .get(&majority_key)
            .and_then(|g| g.first())
            .ok_or_else(|| {
                OracleError::ConsensusNotReached(
                    "Majority group empty after consensus (invariant violation)".to_string(),
                )
            })?;

        // Atomically claim the pending request (removes it so rewards cannot be replayed)
        {
            let mut pending = self
                .pending_verifications
                .write()
                .map_err(|_| OracleError::LockPoisoned)?;
            let _request = pending
                .remove(request_id)
                .ok_or_else(|| OracleError::ConsensusNotReached("Request not found".to_string()))?;
        }

        let result = VerificationResult {
            request_id: request_id.to_string(),
            status: VerificationStatus::Verified,
            consensus_details: ConsensusDetails {
                total_oracles: total_trusted, // SECURITY: Use trusted oracle count
                agreeing_oracles: max_count,
                disagreeing_oracles: total_trusted - max_count,
                consensus_percentage,
                consensus_reached,
            },
            participating_oracles: trusted_submissions // SECURITY: Only list trusted oracles
                .iter()
                .map(|s| s.oracle_id.clone())
                .collect(),
            completed_at: Utc::now(),
            // SECURITY: Extract verified data from the majority consensus group,
            // never from an arbitrary index 0 submission (which could be a minority outlier).
            verified_data: self.extract_verified_data(&majority_representative.data),
            consensus_proof: self.generate_consensus_proof(oracle_submissions),
        };

        // Store result
        self.completed_verifications
            .write()
            .map_err(|_| OracleError::LockPoisoned)?
            .insert(request_id.to_string(), result.clone());

        // Distribute rewards and penalties
        self.distribute_rewards_and_penalties(&result, &verification_groups, &majority_key)?;

        // Cache result
        self.cache_verification(request_id, result);

        Ok(())
    }

    /// Verify REC certificate through oracle consensus
    pub fn verify_rec_certificate(
        &self,
        certificate: &RECCertificateInfo,
    ) -> Result<VerificationStatus, OracleError> {
        // The generation energy type is material to a REC's meaning; never
        // attest a fabricated value. Reject certificates that do not carry a
        // real energy type.
        let energy_type = certificate.energy_type.ok_or_else(|| {
            OracleError::VerificationFailed(format!(
                "REC certificate {} is missing an energy type",
                certificate.certificate_id
            ))
        })?;
        let data = EnvironmentalData::RECCertificate {
            certificate_id: certificate.certificate_id.clone(),
            issuer: certificate.issuer.clone(),
            amount_mwh: certificate.amount_mwh,
            generation_start: certificate.generation_start,
            generation_end: certificate.generation_end,
            location: certificate
                .generation_location
                .as_ref()
                .map(|r| {
                    format!(
                        "{}-{}",
                        r.country_code,
                        r.sub_region.as_ref().unwrap_or(&"".to_string())
                    )
                })
                .unwrap_or_default(),
            energy_type,
            registry_url: certificate.certificate_url.clone().unwrap_or_default(),
        };

        let _request_id = self.request_verification(
            data,
            "system".to_string(),
            100, // 100 NOVA bounty
            ["rec_certificate".to_string()].into(),
        )?;

        // Wait for consensus (in production, this would be async)
        // For now, return pending
        Ok(VerificationStatus::Pending)
    }

    /// Verify carbon offset through oracle consensus
    pub fn verify_carbon_offset(
        &self,
        offset: &CarbonOffsetInfo,
    ) -> Result<VerificationStatus, OracleError> {
        // Vintage is material to offset validity; never attest a fabricated
        // value. Reject offsets that do not carry a real vintage year.
        let vintage_year = offset.vintage_year.ok_or_else(|| {
            OracleError::VerificationFailed(format!(
                "carbon offset {} is missing a vintage year",
                offset.offset_id
            ))
        })?;
        let data = EnvironmentalData::CarbonOffset {
            offset_id: offset.offset_id.clone(),
            issuer: offset.issuer.clone(),
            amount_tonnes: offset.amount_tonnes,
            project_type: offset.project_type.clone(),
            project_location: offset
                .project_location
                .as_ref()
                .map(|r| {
                    format!(
                        "{}-{}",
                        r.country_code,
                        r.sub_region.as_ref().unwrap_or(&"".to_string())
                    )
                })
                .unwrap_or_default(),
            vintage_year,
            registry_url: offset.certificate_url.clone().unwrap_or_default(),
        };

        let _request_id = self.request_verification(
            data,
            "system".to_string(),
            100, // 100 NOVA bounty
            ["carbon_offset".to_string()].into(),
        )?;

        Ok(VerificationStatus::Pending)
    }

    /// Slash an oracle for misbehavior
    pub fn slash_oracle(
        &self,
        oracle_id: &str,
        amount: u64,
        reason: String,
    ) -> Result<(), OracleError> {
        let mut oracles = self
            .oracles
            .write()
            .map_err(|_| OracleError::LockPoisoned)?;
        let oracle = oracles
            .get_mut(oracle_id)
            .ok_or_else(|| OracleError::OracleNotRegistered(oracle_id.to_string()))?;

        // Reduce stake
        oracle.stake_amount = oracle.stake_amount.saturating_sub(amount);

        // Record slashing event
        oracle.slashing_events.push(SlashingEvent {
            timestamp: Utc::now(),
            amount,
            reason: reason.clone(),
        });

        // Reduce reputation
        oracle.reputation_score = oracle.reputation_score.saturating_sub(100);

        // Deactivate if stake too low
        if oracle.stake_amount < self.min_oracle_stake {
            oracle.is_active = false;
        }

        Ok(())
    }

    // Helper methods

    fn generate_request_id(&self, data: &EnvironmentalData, requester: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(requester.as_bytes());
        hasher.update(bincode::serialize(data).unwrap_or_default());
        hasher.update(
            // `duration_since(UNIX_EPOCH)` only fails on systems whose clock
            // predates 1970 — treat that pathological case as 0 rather than
            // panicking; the request ID just loses its time component.
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(std::time::Duration::ZERO)
                .as_secs()
                .to_le_bytes(),
        );
        format!("{:x}", hasher.finalize())
    }

    fn get_data_type(&self, data: &EnvironmentalData) -> String {
        match data {
            EnvironmentalData::RECCertificate { .. } => "rec_certificate".to_string(),
            EnvironmentalData::CarbonOffset { .. } => "carbon_offset".to_string(),
            EnvironmentalData::GridEnergyMix { .. } => "grid_energy_mix".to_string(),
            EnvironmentalData::MiningEnergyData { .. } => "mining_energy_data".to_string(),
        }
    }

    /// Authenticate a submission against the registered oracle's post-quantum
    /// (ML-DSA / Dilithium) public key.
    ///
    /// **Fail-closed**: returns `false` on an empty signature, an empty
    /// registered key, a canonicalization failure, or any verification error. A
    /// submission is accepted ONLY if `verify_quantum_signature` returns
    /// `Ok(true)`.
    ///
    /// NOTE: a valid signature proves the submission came from the holder of the
    /// registered key — it does NOT prove the data is accurate. Authenticity is
    /// not accuracy; accuracy is bounded by oracle staking + M-of-N median
    /// aggregation in later carbon-negative steps.
    fn verify_oracle_signature(
        &self,
        submission: &OracleSubmission,
        request_id: &str,
        oracle_public_key: &[u8],
    ) -> bool {
        if submission.signature.is_empty() || oracle_public_key.is_empty() {
            return false;
        }
        let message = match Self::oracle_signing_message(submission, request_id) {
            Some(m) => m,
            None => return false, // fail-closed on canonicalization failure
        };
        matches!(
            crate::crypto::quantum::verify_quantum_signature(
                oracle_public_key,
                &message,
                &submission.signature,
                crate::crypto::quantum::QuantumParameters::new(
                    crate::crypto::quantum::QuantumScheme::Dilithium,
                ),
            ),
            Ok(true)
        )
    }

    /// Canonical, domain-separated bytes an oracle signs for a submission
    /// answering a specific verification request.
    ///
    /// Deterministic and excludes the signature itself. The signature binds the
    /// payload (oracle id, data type, reference, data, proof commitment,
    /// timestamp) AND the `request_id` it answers, so a valid submission cannot
    /// be replayed against a different request (anti-replay / anti-
    /// misattribution). The leading [`ENV_ATTESTATION_DOMAIN_V1`] tag prevents a
    /// signature from being reused under any other domain or layout version.
    /// This is the wire contract any real oracle client must sign.
    fn oracle_signing_message(submission: &OracleSubmission, request_id: &str) -> Option<Vec<u8>> {
        bincode::serialize(&(
            ENV_ATTESTATION_DOMAIN_V1,
            request_id,
            &submission.oracle_id,
            &submission.data_type,
            &submission.reference_id,
            &submission.data,
            &submission.proof.commitment,
            submission.timestamp.timestamp(),
        ))
        .ok()
    }

    fn hash_verification_data(&self, data: &EnvironmentalData) -> String {
        let serialized = bincode::serialize(data).unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(&serialized);
        format!("{:x}", hasher.finalize())
    }

    fn extract_verified_data(&self, data: &EnvironmentalData) -> Option<HashMap<String, String>> {
        let mut result = HashMap::new();

        match data {
            EnvironmentalData::RECCertificate {
                certificate_id,
                amount_mwh,
                ..
            } => {
                result.insert("certificate_id".to_string(), certificate_id.clone());
                result.insert("amount_mwh".to_string(), amount_mwh.to_string());
            }
            EnvironmentalData::CarbonOffset {
                offset_id,
                amount_tonnes,
                ..
            } => {
                result.insert("offset_id".to_string(), offset_id.clone());
                result.insert("amount_tonnes".to_string(), amount_tonnes.to_string());
            }
            _ => {}
        }

        Some(result)
    }

    fn generate_consensus_proof(&self, submissions: &[OracleSubmission]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        for submission in submissions {
            hasher.update(&submission.signature);
        }
        let result = hasher.finalize();
        let mut proof = [0u8; 32];
        proof.copy_from_slice(&result);
        proof
    }

    fn distribute_rewards_and_penalties(
        &self,
        result: &VerificationResult,
        verification_groups: &HashMap<String, Vec<&OracleSubmission>>,
        majority_key: &str,
    ) -> Result<(), OracleError> {
        // `majority_key` is sourced from `verification_groups` by the caller,
        // so the lookup is guaranteed. Surface the violation as a typed
        // error rather than panicking if the invariant is ever broken.
        let majority_group = verification_groups.get(majority_key).ok_or_else(|| {
            OracleError::ConsensusNotReached(format!(
                "majority key `{}` not found in verification groups",
                majority_key
            ))
        })?;
        let majority_oracles: HashSet<_> =
            majority_group.iter().map(|s| s.oracle_id.clone()).collect();

        let mut oracles = self
            .oracles
            .write()
            .map_err(|_| OracleError::LockPoisoned)?;
        let mut metrics = self
            .oracle_metrics
            .write()
            .map_err(|_| OracleError::LockPoisoned)?;

        // Reward oracles in majority
        for oracle_id in &majority_oracles {
            if let Some(oracle) = oracles.get_mut(oracle_id) {
                oracle.correct_verifications += 1;
                oracle.reputation_score = (oracle.reputation_score + 10).min(1000);

                if let Some(metric) = metrics.get_mut(oracle_id) {
                    metric.successful_verifications += 1;
                    metric.total_rewards_earned += self.consensus_params.reward_params.base_reward;
                }
            }
        }

        // Penalize oracles not in majority
        for oracle_id in &result.participating_oracles {
            if !majority_oracles.contains(oracle_id) {
                if let Some(oracle) = oracles.get_mut(oracle_id) {
                    oracle.incorrect_verifications += 1;
                    oracle.reputation_score = oracle.reputation_score.saturating_sub(20);

                    if let Some(metric) = metrics.get_mut(oracle_id) {
                        metric.failed_verifications += 1;
                        metric.total_penalties_paid +=
                            self.consensus_params.reward_params.incorrect_penalty;
                    }
                }
            }
        }

        Ok(())
    }

    fn check_cache(&self, request_id: &str) -> Option<CachedVerification> {
        // Read-only cache access; recover from poison so the query path
        // never panics. Poisoning means a prior thread panicked with the
        // write lock held, but the map is still internally consistent.
        let cache = self
            .verification_cache
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .get(request_id)
            .cloned()
            .filter(|c| c.expires_at > Utc::now())
    }

    fn cache_verification(&self, request_id: &str, result: VerificationResult) {
        let cached = CachedVerification {
            result,
            cached_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::hours(24),
        };

        // Caching is best-effort: if the lock is poisoned, recover and
        // still write — a missed cache entry would only cause the next
        // consensus run to redo the verification.
        self.verification_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(request_id.to_string(), cached);
    }

    /// Get oracle statistics. Read-only; recovers from lock poisoning so
    /// the query never panics.
    pub fn get_oracle_stats(&self, oracle_id: &str) -> Option<(OracleInfo, OracleMetrics)> {
        let oracles = self
            .oracles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let metrics = self
            .oracle_metrics
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let (Some(info), Some(metric)) = (oracles.get(oracle_id), metrics.get(oracle_id)) {
            Some((info.clone(), metric.clone()))
        } else {
            None
        }
    }

    /// Number of currently-active registered oracles. Read-only accessor used
    /// by dependent subsystems (e.g. carbon tracking) to determine whether any
    /// independent oracle is available before requesting verification, instead
    /// of fabricating oracle agreement. Recovers from lock poisoning so the
    /// query never panics.
    pub fn active_oracle_count(&self) -> usize {
        self.oracles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|o| o.is_active)
            .count()
    }

    /// Get verification result. Read-only; recovers from lock poisoning.
    pub fn get_verification_result(&self, request_id: &str) -> Option<VerificationResult> {
        self.completed_verifications
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(request_id)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test bond resolver: returns a configured value for known outpoints,
    /// `None` otherwise (mirrors the node checking the UTXO set).
    struct MockBonds {
        bonds: std::collections::HashMap<([u8; 32], u32), u64>,
    }
    impl MockBonds {
        fn new() -> Self {
            Self {
                bonds: std::collections::HashMap::new(),
            }
        }
        fn with(mut self, outpoint: ([u8; 32], u32), value: u64) -> Self {
            self.bonds.insert(outpoint, value);
            self
        }
    }
    impl BondResolver for MockBonds {
        fn resolve_bond(&self, txid: &[u8; 32], vout: u32, _pk: &[u8]) -> Option<u64> {
            self.bonds.get(&(*txid, vout)).copied()
        }
    }

    #[test]
    fn test_oracle_registration() {
        let oracle_system = EnvironmentalOracle::new(1000);
        let bonds = MockBonds::new()
            .with(([1u8; 32], 0), 2000) // oracle1's bond is worth 2000
            .with(([2u8; 32], 0), 500); // oracle2's bond is below the minimum

        // Successful registration against a real, sufficient on-chain bond.
        let result = oracle_system.register_oracle(
            "oracle1".to_string(),
            vec![1u8; 32],
            [1u8; 32],
            0,
            ["rec_certificate".to_string()].into(),
            &bonds,
        );
        assert!(result.is_ok());
        assert_eq!(oracle_system.live_stake("oracle1", &bonds), 2000);

        // Insufficient bond value is rejected.
        let result = oracle_system.register_oracle(
            "oracle2".to_string(),
            vec![1u8; 32],
            [2u8; 32],
            0,
            ["rec_certificate".to_string()].into(),
            &bonds,
        );
        assert!(matches!(result, Err(OracleError::InsufficientStake { .. })));
    }

    #[test]
    fn test_verification_request() {
        let oracle_system = EnvironmentalOracle::new(1000);

        let data = EnvironmentalData::RECCertificate {
            certificate_id: "REC123".to_string(),
            issuer: "GreenCerts".to_string(),
            amount_mwh: 100.0,
            generation_start: Utc::now() - chrono::Duration::days(30),
            generation_end: Utc::now() - chrono::Duration::days(1),
            location: "US-CA".to_string(),
            energy_type: EnergySourceType::Solar,
            registry_url: "https://greencerts.com/REC123".to_string(),
        };

        let result = oracle_system.request_verification(
            data,
            "miner1".to_string(),
            100,
            ["rec_certificate".to_string()].into(),
        );

        assert!(result.is_ok());
        assert!(!result.unwrap().is_empty());
    }

    #[test]
    fn carbon_offset_without_vintage_rejected() {
        let oracle_system = EnvironmentalOracle::new(1000);

        // An offset that carries no vintage year must be rejected rather than
        // attested to oracles with a fabricated vintage.
        let missing = CarbonOffsetInfo {
            offset_id: "OFF-1".to_string(),
            issuer: "Verra".to_string(),
            amount_tonnes: 10.0,
            project_type: "reforestation".to_string(),
            project_location: None,
            vintage_year: None,
            verification_status: VerificationStatus::None,
            certificate_url: None,
        };
        assert!(matches!(
            oracle_system.verify_carbon_offset(&missing),
            Err(OracleError::VerificationFailed(_))
        ));

        // An offset with a real vintage year proceeds to verification.
        let present = CarbonOffsetInfo {
            vintage_year: Some(2025),
            ..missing
        };
        assert!(oracle_system.verify_carbon_offset(&present).is_ok());
    }

    #[test]
    fn rec_without_energy_type_rejected() {
        let oracle_system = EnvironmentalOracle::new(1000);

        // A REC that carries no energy type must be rejected rather than
        // attested to oracles with a fabricated energy source.
        let missing = RECCertificateInfo {
            certificate_id: "REC-1".to_string(),
            issuer: "GreenCerts".to_string(),
            amount_mwh: 100.0,
            generation_start: Utc::now() - chrono::Duration::days(30),
            generation_end: Utc::now() - chrono::Duration::days(1),
            generation_location: None,
            energy_type: None,
            verification_status: VerificationStatus::None,
            certificate_url: None,
        };
        assert!(matches!(
            oracle_system.verify_rec_certificate(&missing),
            Err(OracleError::VerificationFailed(_))
        ));

        // A REC with a real energy type proceeds to verification.
        let present = RECCertificateInfo {
            energy_type: Some(EnergySourceType::Solar),
            ..missing
        };
        assert!(oracle_system.verify_rec_certificate(&present).is_ok());
    }

    // --- carbon-negative Step 1: real ML-DSA oracle attestation signatures ---

    fn sample_submission(oracle_id: &str) -> OracleSubmission {
        OracleSubmission {
            oracle_id: oracle_id.to_string(),
            data_type: "carbon_offset".to_string(),
            reference_id: "CERT-123".to_string(),
            data: EnvironmentalData::CarbonOffset {
                offset_id: "CERT-123".to_string(),
                issuer: "Verra".to_string(),
                amount_tonnes: 100.0,
                project_type: "reforestation".to_string(),
                project_location: "Brazil".to_string(),
                vintage_year: 2025,
                registry_url: "https://registry.example/CERT-123".to_string(),
            },
            proof: CryptographicProof {
                proof_type: "signature".to_string(),
                proof_data: vec![],
                commitment: [7u8; 32],
                parameters: HashMap::new(),
            },
            timestamp: Utc::now(),
            signature: vec![],
            metadata: HashMap::new(),
        }
    }

    fn dilithium_keypair() -> crate::crypto::quantum::QuantumKeyPair {
        use crate::crypto::quantum::{QuantumKeyPair, QuantumParameters, QuantumScheme};
        QuantumKeyPair::generate(QuantumParameters::new(QuantumScheme::Dilithium))
            .expect("keypair generation")
    }

    #[test]
    fn oracle_valid_signature_accepted() {
        let oracle = EnvironmentalOracle::new(1000);
        let kp = dilithium_keypair();
        let mut sub = sample_submission("oracle1");
        let msg = EnvironmentalOracle::oracle_signing_message(&sub, "req-1").unwrap();
        sub.signature = kp.sign(&msg).expect("sign");
        assert!(oracle.verify_oracle_signature(&sub, "req-1", &kp.public_key));
    }

    #[test]
    fn oracle_forged_signature_rejected() {
        // The exact attack the old stub allowed: non-empty garbage must now fail.
        let oracle = EnvironmentalOracle::new(1000);
        let kp = dilithium_keypair();
        let mut sub = sample_submission("oracle1");
        sub.signature = vec![0xAA; 64];
        assert!(!oracle.verify_oracle_signature(&sub, "req-1", &kp.public_key));
    }

    #[test]
    fn oracle_empty_signature_rejected() {
        let oracle = EnvironmentalOracle::new(1000);
        let kp = dilithium_keypair();
        let sub = sample_submission("oracle1"); // signature left empty
        assert!(!oracle.verify_oracle_signature(&sub, "req-1", &kp.public_key));
    }

    #[test]
    fn oracle_tampered_payload_rejected() {
        let oracle = EnvironmentalOracle::new(1000);
        let kp = dilithium_keypair();
        let mut sub = sample_submission("oracle1");
        let msg = EnvironmentalOracle::oracle_signing_message(&sub, "req-1").unwrap();
        sub.signature = kp.sign(&msg).expect("sign");
        // Mutate the payload AFTER signing — the signature must no longer verify.
        sub.reference_id = "CERT-999".to_string();
        assert!(!oracle.verify_oracle_signature(&sub, "req-1", &kp.public_key));
    }

    #[test]
    fn oracle_wrong_key_rejected() {
        let oracle = EnvironmentalOracle::new(1000);
        let signer = dilithium_keypair();
        let other = dilithium_keypair();
        let mut sub = sample_submission("oracle1");
        let msg = EnvironmentalOracle::oracle_signing_message(&sub, "req-1").unwrap();
        sub.signature = signer.sign(&msg).expect("sign");
        assert!(!oracle.verify_oracle_signature(&sub, "req-1", &other.public_key));
    }

    #[test]
    fn oracle_signature_bound_to_request() {
        // A submission signed for one request must NOT verify for another
        // (anti-replay / anti-misattribution — carbon-negative Step 2).
        let oracle = EnvironmentalOracle::new(1000);
        let kp = dilithium_keypair();
        let mut sub = sample_submission("oracle1");
        let msg = EnvironmentalOracle::oracle_signing_message(&sub, "req-1").unwrap();
        sub.signature = kp.sign(&msg).expect("sign");
        assert!(oracle.verify_oracle_signature(&sub, "req-1", &kp.public_key));
        assert!(!oracle.verify_oracle_signature(&sub, "req-2", &kp.public_key));
    }

    #[test]
    fn oracle_signing_message_is_deterministic_and_request_separated() {
        let sub = sample_submission("oracle1");
        let a = EnvironmentalOracle::oracle_signing_message(&sub, "req-1").unwrap();
        let b = EnvironmentalOracle::oracle_signing_message(&sub, "req-1").unwrap();
        assert_eq!(a, b, "same submission + request must serialize identically");
        let c = EnvironmentalOracle::oracle_signing_message(&sub, "req-2").unwrap();
        assert_ne!(a, c, "different request must change the signed bytes");
        // The domain tag must prefix the signed bytes.
        assert!(a.windows(ENV_ATTESTATION_DOMAIN_V1.len()).any(|w| w == ENV_ATTESTATION_DOMAIN_V1));
    }

    #[test]
    fn oracle_empty_public_key_unregisterable() {
        let oracle = EnvironmentalOracle::new(1000);
        let bonds = MockBonds::new().with(([0u8; 32], 0), 10_000);
        let r = oracle.register_oracle(
            "o".to_string(),
            vec![],
            [0u8; 32],
            0,
            HashSet::new(),
            &bonds,
        );
        assert!(matches!(r, Err(OracleError::InvalidSignature(_))));
    }

    #[test]
    fn registration_requires_a_resolvable_bond() {
        // The stake is on-chain, not self-declared (carbon-negative Step 4):
        // registration against an outpoint that resolves to no bond is rejected.
        let oracle = EnvironmentalOracle::new(1000);
        let bonds = MockBonds::new(); // empty: nothing resolves
        let r = oracle.register_oracle(
            "o".to_string(),
            vec![9u8; 32],
            [5u8; 32],
            0,
            HashSet::new(),
            &bonds,
        );
        assert!(matches!(r, Err(OracleError::InvalidProof(_))));
    }

    #[test]
    fn live_stake_drops_to_zero_when_bond_spent() {
        let oracle = EnvironmentalOracle::new(1000);
        let outpoint = ([4u8; 32], 1);
        let funded = MockBonds::new().with(outpoint, 5000);
        oracle
            .register_oracle(
                "o".to_string(),
                vec![9u8; 32],
                outpoint.0,
                outpoint.1,
                HashSet::new(),
                &funded,
            )
            .expect("register");
        assert_eq!(oracle.live_stake("o", &funded), 5000);
        // Bond spent / withdrawn => resolver no longer returns it => stake is 0.
        let spent = MockBonds::new();
        assert_eq!(oracle.live_stake("o", &spent), 0);
    }
}
