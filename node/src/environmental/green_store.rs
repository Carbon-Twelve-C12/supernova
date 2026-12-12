//! Level-2 Verifiable Green-Mining Attestation Store (ADR-0002).
//!
//! Wires `green-verification` (ML-DSA-65 quorum verification + EAC nullifier set)
//! into `supernova-node` as a **strictly non-consensus, read-only provenance ledger**.
//!
//! Invariants preserved:
//! - Genesis monetary neutrality: 0% fee diversion, 0 NOVA minted, never mutates
//!   block validation, coinbase, or UTXO supply (`MonetarySupplyConservation.tla`).
//! - Cryptographic verification: every stored attestation passes
//!   `GreenAttestation::verify(&committee, height, &params)` (distinct ML-DSA-65
//!   committee signers >= threshold_m, SHA3-512 canonical digest, epoch binding,
//!   freshness, and vintage/MWh bounds) AND `NullifierSet::check_and_insert_eac`
//!   (rejecting double-claims).
//! - Honest provenance classification: distinguishes commercial retired EACs
//!   with a verifiable registry proof URL (`level2_eac_verified`) from testnet
//!   ML-DSA quorum proofs using simulated EAC serials (`level2_testnet_quorum_demo`).

use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use green_verification::attestation::{GreenAttestation, VerifyParams};
use green_verification::nullifier::NullifierSet;
use green_verification::oracle::Committee;
use green_verification::types::{EnergyType, MinerAddr, RegistryId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default maximum claimable MWh (in milli-MWh) per single attestation (10,000 MWh).
const DEFAULT_MAX_CLAIMABLE_MWH_MILLI: u64 = 10_000_000;

/// Honest verification tier distinguishing real commercial retired EACs from
/// testnet ML-DSA quorum demonstrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationTier {
    /// Commercial retired EAC/GO/I-REC verified by >= M-of-N ML-DSA oracles with
    /// an external public registry retirement proof URL.
    Level2EacVerified,
    /// Real ML-DSA-65 oracle quorum verification executed on testnet using a
    /// simulated/testnet EAC serial (no commercial certificate retired yet).
    Level2TestnetQuorumDemo,
}

impl VerificationTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Level2EacVerified => "level2_eac_verified",
            Self::Level2TestnetQuorumDemo => "level2_testnet_quorum_demo",
        }
    }
}

/// Metadata accompanying a cryptographically verified `GreenAttestation`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestationMetadata {
    /// Human-readable Bech32 address whose 32-byte pubkey hash matches `miner_pqc_addr`.
    pub miner_address_bech32: Option<String>,
    /// Optional human label for the node (e.g. "testnet1").
    pub node_label: Option<String>,
    /// Regional electricity bidding zone (e.g. "NL", "DE-LU").
    pub grid_zone: Option<String>,
    /// Human-readable EAC registry name (e.g. "Energy Web Origin (EU GO)").
    pub registry_name: String,
    /// Public registry retirement certificate URL, if backed by a commercial EAC.
    pub retirement_proof_url: Option<String>,
}

/// Persisted, verified attestation entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredGreenAttestation {
    pub attestation: GreenAttestation,
    pub metadata: AttestationMetadata,
    pub verification_tier: VerificationTier,
    pub canonical_digest_hex: String,
    pub eac_retirement_id_hex: String,
    pub miner_pqc_addr_hex: String,
    pub valid_signers: usize,
    pub threshold_m: usize,
    pub verified_at_height: u64,
    pub verified_at_unix: u64,
}

/// Public read-only summary returned by JSON-RPC (`getgreenattestations` / `getnetworkgreenstats`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGreenAttestation {
    pub version: u16,
    pub eac_retirement_id: String,
    pub canonical_digest: String,
    pub registry_id: u16,
    pub registry_name: String,
    pub energy_type: String,
    pub mwh: f64,
    pub mwh_milli: u64,
    pub vintage_epoch: u64,
    pub expiry_height: u64,
    pub committee_epoch: u64,
    pub valid_signers: usize,
    pub threshold_m: usize,
    pub miner_pqc_addr: String,
    pub miner_address: Option<String>,
    pub node_label: Option<String>,
    pub grid_zone: Option<String>,
    pub verification_tier: String,
    pub retirement_proof_url: Option<String>,
    pub verified_at_height: u64,
    pub verified_at_unix: u64,
    pub has_time_match_proof: bool,
    pub has_meter_signature: bool,
}

impl From<&StoredGreenAttestation> for PublicGreenAttestation {
    fn from(s: &StoredGreenAttestation) -> Self {
        let energy_type = match s.attestation.energy_type {
            EnergyType::Solar => "Solar",
            EnergyType::Wind => "Wind",
            EnergyType::Hydro => "Hydro",
            EnergyType::Geothermal => "Geothermal",
            EnergyType::Nuclear => "Nuclear",
            EnergyType::Other => "Other",
        }
        .to_string();

        Self {
            version: s.attestation.version,
            eac_retirement_id: s.eac_retirement_id_hex.clone(),
            canonical_digest: s.canonical_digest_hex.clone(),
            registry_id: s.attestation.registry_id.0,
            registry_name: s.metadata.registry_name.clone(),
            energy_type,
            mwh: s.attestation.mwh_milli as f64 / 1000.0,
            mwh_milli: s.attestation.mwh_milli,
            vintage_epoch: s.attestation.vintage_epoch,
            expiry_height: s.attestation.expiry_height,
            committee_epoch: s.attestation.committee_epoch,
            valid_signers: s.valid_signers,
            threshold_m: s.threshold_m,
            miner_pqc_addr: s.miner_pqc_addr_hex.clone(),
            miner_address: s.metadata.miner_address_bech32.clone(),
            node_label: s.metadata.node_label.clone(),
            grid_zone: s.metadata.grid_zone.clone(),
            verification_tier: s.verification_tier.as_str().to_string(),
            retirement_proof_url: s.metadata.retirement_proof_url.clone(),
            verified_at_height: s.verified_at_height,
            verified_at_unix: s.verified_at_unix,
            has_time_match_proof: s.attestation.time_match.is_some(),
            has_meter_signature: s.attestation.meter_sig.is_some(),
        }
    }
}

/// Network-wide summary for `getnetworkgreenstats`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkGreenStats {
    pub committee_epoch: Option<u64>,
    pub committee_size: usize,
    pub committee_threshold: usize,
    pub total_attestations: usize,
    pub verified_eac_attestations: usize,
    pub testnet_quorum_attestations: usize,
    pub total_attested_mwh: f64,
    pub verified_eac_mwh: f64,
    pub unique_miners: usize,
    pub nullifier_count: usize,
    pub genesis_monetary_policy: String,
    pub attestations: Vec<PublicGreenAttestation>,
}

/// Errors returned by [`GreenAttestationStore`].
#[derive(Debug, Error)]
pub enum GreenStoreError {
    #[error("No oracle committee registered for attestation verification")]
    NoCommitteeRegistered,
    #[error("Green attestation cryptographic verification failed: {0}")]
    VerificationFailed(#[from] green_verification::GreenError),
    #[error("Bech32 miner address does not match attestation miner_pqc_addr: {0}")]
    AddressBindingMismatch(String),
    #[error("Green store lock poisoned")]
    LockPoisoned,
    #[error("Persistence I/O error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedGreenState {
    committee: Option<Committee>,
    nullifiers: NullifierSet,
    attestations: Vec<StoredGreenAttestation>,
}

/// Thread-safe, crash-safe JSON-backed store for verified ADR-0002 green attestations.
pub struct GreenAttestationStore {
    path: PathBuf,
    state: RwLock<PersistedGreenState>,
}

impl GreenAttestationStore {
    /// Open or create a store at `path`. Missing files initialize an empty store.
    pub fn open(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let initial = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<PersistedGreenState>(&raw) {
                Ok(parsed) => {
                    tracing::info!(
                        "Loaded green attestation store from {:?}: {} attestations, {} nullifiers",
                        path,
                        parsed.attestations.len(),
                        parsed.nullifiers.used_eac_ids.len()
                    );
                    parsed
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to parse green attestation store {:?} ({}); starting empty",
                        path,
                        e
                    );
                    PersistedGreenState::default()
                }
            },
            Err(_) => PersistedGreenState::default(),
        };

        Self {
            path,
            state: RwLock::new(initial),
        }
    }

    /// Register or replace the active epoch's ML-DSA oracle committee.
    pub fn register_committee(&self, committee: Committee) -> Result<(), GreenStoreError> {
        let mut guard = self.state.write().map_err(|_| GreenStoreError::LockPoisoned)?;
        guard.committee = Some(committee);
        self.persist_locked(&guard)
    }

    /// Verify and store a `GreenAttestation` using `green-verification` L3 rules
    /// and the EAC double-claim nullifier set.
    pub fn submit_attestation(
        &self,
        attestation: GreenAttestation,
        metadata: AttestationMetadata,
        current_height: u64,
    ) -> Result<PublicGreenAttestation, GreenStoreError> {
        // Optional Bech32 address binding check: if a human address is supplied,
        // verify its decoded 32-byte pubkey hash equals `attestation.miner_pqc_addr.0`.
        if let Some(ref addr_str) = metadata.miner_address_bech32 {
            let parsed = wallet::quantum_wallet::Address::from_str(addr_str).map_err(|e| {
                GreenStoreError::AddressBindingMismatch(format!("invalid Bech32 address: {e}"))
            })?;
            if *parsed.pubkey_hash() != attestation.miner_pqc_addr.0 {
                return Err(GreenStoreError::AddressBindingMismatch(
                    "decoded pubkey hash differs from attestation miner_pqc_addr".to_string(),
                ));
            }
        }

        let mut guard = self.state.write().map_err(|_| GreenStoreError::LockPoisoned)?;
        let committee = guard
            .committee
            .as_ref()
            .ok_or(GreenStoreError::NoCommitteeRegistered)?
            .clone();

        // Pure L3 cryptographic verification (ML-DSA-65 distinct signer quorum,
        // SHA3-512 canonical digest, epoch binding, expiry, vintage & MWh bounds).
        let params = VerifyParams {
            vintage_lo: 0,
            vintage_hi: u64::MAX,
            max_claimable_mwh_milli: DEFAULT_MAX_CLAIMABLE_MWH_MILLI,
        };
        attestation.verify(&committee, current_height, &params)?;

        // Reject double-claim of an already retired EAC serial.
        guard
            .nullifiers
            .check_and_insert_eac(attestation.eac_retirement_id)?;

        // Honest tier classification: only commercial registries (id > 0) with an
        // https:// external public retirement proof URL qualify as `Level2EacVerified`.
        let has_public_proof = metadata
            .retirement_proof_url
            .as_deref()
            .map(|u| u.starts_with("https://"))
            .unwrap_or(false);
        let verification_tier = if attestation.registry_id.0 > 0 && has_public_proof {
            VerificationTier::Level2EacVerified
        } else {
            VerificationTier::Level2TestnetQuorumDemo
        };

        let digest_hex = hex::encode(attestation.canonical_digest());
        let eac_hex = hex::encode(attestation.eac_retirement_id);
        let miner_hex = hex::encode(attestation.miner_pqc_addr.0);
        let valid_signers = attestation.signatures.len();
        let threshold_m = committee.threshold_m;
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let stored = StoredGreenAttestation {
            attestation,
            metadata,
            verification_tier,
            canonical_digest_hex: digest_hex,
            eac_retirement_id_hex: eac_hex,
            miner_pqc_addr_hex: miner_hex,
            valid_signers,
            threshold_m,
            verified_at_height: current_height,
            verified_at_unix: now_unix,
        };

        let public_view = PublicGreenAttestation::from(&stored);
        guard.attestations.push(stored);
        self.persist_locked(&guard)?;

        Ok(public_view)
    }

    /// List verified attestations, optionally filtered by Bech32 address or hex pubkey hash.
    pub fn list_attestations(
        &self,
        miner_filter: Option<&str>,
    ) -> Result<Vec<PublicGreenAttestation>, GreenStoreError> {
        let guard = self.state.read().map_err(|_| GreenStoreError::LockPoisoned)?;
        let filter_norm = miner_filter.map(|s| s.trim().to_ascii_lowercase());

        let items = guard
            .attestations
            .iter()
            .filter(|entry| match &filter_norm {
                None => true,
                Some(f) => {
                    entry.miner_pqc_addr_hex.eq_ignore_ascii_case(f)
                        || entry
                            .metadata
                            .miner_address_bech32
                            .as_deref()
                            .map(|a| a.eq_ignore_ascii_case(f))
                            .unwrap_or(false)
                        || entry
                            .metadata
                            .node_label
                            .as_deref()
                            .map(|l| l.eq_ignore_ascii_case(f))
                            .unwrap_or(false)
                }
            })
            .map(PublicGreenAttestation::from)
            .collect();

        Ok(items)
    }

    /// Aggregate network-wide green verification statistics.
    pub fn network_stats(&self) -> Result<NetworkGreenStats, GreenStoreError> {
        let guard = self.state.read().map_err(|_| GreenStoreError::LockPoisoned)?;
        let mut unique_miners = std::collections::HashSet::new();
        let mut total_mwh_milli: u64 = 0;
        let mut verified_eac_mwh_milli: u64 = 0;
        let mut verified_eac_attestations: usize = 0;
        let mut testnet_quorum_attestations: usize = 0;

        for entry in &guard.attestations {
            unique_miners.insert(entry.miner_pqc_addr_hex.clone());
            total_mwh_milli = total_mwh_milli.saturating_add(entry.attestation.mwh_milli);
            match entry.verification_tier {
                VerificationTier::Level2EacVerified => {
                    verified_eac_attestations += 1;
                    verified_eac_mwh_milli =
                        verified_eac_mwh_milli.saturating_add(entry.attestation.mwh_milli);
                }
                VerificationTier::Level2TestnetQuorumDemo => {
                    testnet_quorum_attestations += 1;
                }
            }
        }

        let (committee_epoch, committee_size, committee_threshold) = match &guard.committee {
            Some(c) => (Some(c.epoch), c.size(), c.threshold_m),
            None => (None, 0, 0),
        };

        Ok(NetworkGreenStats {
            committee_epoch,
            committee_size,
            committee_threshold,
            total_attestations: guard.attestations.len(),
            verified_eac_attestations,
            testnet_quorum_attestations,
            total_attested_mwh: total_mwh_milli as f64 / 1000.0,
            verified_eac_mwh: verified_eac_mwh_milli as f64 / 1000.0,
            unique_miners: unique_miners.len(),
            nullifier_count: guard.nullifiers.used_eac_ids.len(),
            genesis_monetary_policy: "strictly_neutral_0pct_diversion".to_string(),
            attestations: guard
                .attestations
                .iter()
                .map(PublicGreenAttestation::from)
                .collect(),
        })
    }

    /// Testnet-only helper: create a genuine 5-member ML-DSA-65 (Dilithium3)
    /// oracle committee (4-of-5 BFT quorum) and sign + verify real `GreenAttestation`
    /// proofs bound to the supplied node Bech32 addresses.
    ///
    /// Every attestation goes through the exact production `submit_attestation`
    /// pipeline (ML-DSA-65 verification + SHA3-512 canonical digest + nullifier check)
    /// and is explicitly tagged `Level2TestnetQuorumDemo` (registry_id = 0) so
    /// testnet cryptographic proofs are never confused with retired commercial EACs.
    #[cfg(feature = "testnet")]
    pub fn bootstrap_testnet_quorum(
        &self,
        nodes: &[(String, String, String, EnergyType, u64)], // (node_label, grid_zone, bech32_addr, energy_type, mwh_milli)
        current_height: u64,
    ) -> Result<Vec<PublicGreenAttestation>, GreenStoreError> {
        use green_verification::oracle::oracle_sign;
        use green_verification::types::OracleId;
        use rand::rngs::OsRng;
        use sha3::{Digest, Sha3_256};
        use supernova_core::crypto::{MLDSAPrivateKey, MLDSASecurityLevel};

        const COMMITTEE_SIZE: usize = 5;
        const THRESHOLD_M: usize = 4;
        const EPOCH: u64 = 1;

        let mut rng = OsRng;
        let mut signing_keys = Vec::with_capacity(COMMITTEE_SIZE);
        let mut members = Vec::with_capacity(COMMITTEE_SIZE);

        for idx in 0..COMMITTEE_SIZE {
            let sk = MLDSAPrivateKey::generate(&mut rng, MLDSASecurityLevel::Level3)
                .map_err(green_verification::GreenError::Quantum)?;
            let pk = sk.public_key();
            let mut id_hasher = Sha3_256::new();
            id_hasher.update(b"supernova.testnet.oracle.v1:");
            id_hasher.update((idx as u64).to_le_bytes());
            id_hasher.update(&pk.bytes);
            let id_bytes: [u8; 32] = id_hasher.finalize().into();
            let oracle_id = OracleId(id_bytes);
            members.push((oracle_id, pk));
            signing_keys.push((oracle_id, sk));
        }

        let committee = Committee::new(EPOCH, members, THRESHOLD_M);
        self.register_committee(committee)?;

        let mut results = Vec::with_capacity(nodes.len());
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        for (i, (node_label, grid_zone, bech32_addr, energy_type, mwh_milli)) in
            nodes.iter().enumerate()
        {
            let parsed = wallet::quantum_wallet::Address::from_str(bech32_addr).map_err(|e| {
                GreenStoreError::AddressBindingMismatch(format!(
                    "invalid Bech32 address for {node_label}: {e}"
                ))
            })?;

            // Deterministic unique testnet EAC retirement ID (distinct per node + timestamp)
            let mut eac_hasher = Sha3_256::new();
            eac_hasher.update(b"supernova.testnet.simulated_eac.v1:");
            eac_hasher.update(node_label.as_bytes());
            eac_hasher.update(bech32_addr.as_bytes());
            eac_hasher.update(now_unix.to_le_bytes());
            eac_hasher.update((i as u64).to_le_bytes());
            let eac_retirement_id: [u8; 32] = eac_hasher.finalize().into();

            let mut nonce_hasher = Sha3_256::new();
            nonce_hasher.update(b"supernova.testnet.nonce.v1:");
            nonce_hasher.update(eac_retirement_id);
            let nonce: [u8; 32] = nonce_hasher.finalize().into();

            let mut attestation = GreenAttestation {
                version: 1,
                eac_retirement_id,
                registry_id: RegistryId(0), // 0 = Testnet simulated registry (never masquerades as commercial EAC)
                mwh_milli: *mwh_milli,
                vintage_epoch: 2026,
                energy_type: *energy_type,
                miner_pqc_addr: MinerAddr(*parsed.pubkey_hash()),
                nonce,
                expiry_height: current_height.saturating_add(100_000),
                time_match: None,
                meter_sig: None,
                committee_epoch: EPOCH,
                signatures: Vec::with_capacity(THRESHOLD_M),
            };

            let digest = attestation.canonical_digest();
            for (oracle_id, sk) in signing_keys.iter().take(THRESHOLD_M) {
                let sig = oracle_sign(*oracle_id, sk, &digest)?;
                attestation.signatures.push(sig);
            }

            let metadata = AttestationMetadata {
                miner_address_bech32: Some(bech32_addr.clone()),
                node_label: Some(node_label.clone()),
                grid_zone: Some(grid_zone.clone()),
                registry_name: "Testnet ML-DSA-65 Oracle Quorum (Simulated EAC)".to_string(),
                retirement_proof_url: None,
            };

            let verified = self.submit_attestation(attestation, metadata, current_height)?;
            results.push(verified);
        }

        Ok(results)
    }

    fn persist_locked(&self, state: &PersistedGreenState) -> Result<(), GreenStoreError> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| GreenStoreError::Io(format!("create_dir_all failed: {e}")))?;
            }
        }

        let serialized = serde_json::to_string_pretty(state)
            .map_err(|e| GreenStoreError::Io(format!("serialize failed: {e}")))?;

        let tmp_path = self.path.with_extension("json.tmp");
        std::fs::write(&tmp_path, serialized)
            .map_err(|e| GreenStoreError::Io(format!("write temp file failed: {e}")))?;
        std::fs::rename(&tmp_path, &self.path)
            .map_err(|e| GreenStoreError::Io(format!("atomic rename failed: {e}")))?;

        Ok(())
    }
}
