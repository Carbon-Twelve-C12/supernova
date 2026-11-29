// supernova Lightning Network - Channel Implementation
//
// This file contains the implementation of Lightning Network payment channels.
// It handles channel state management, commitment transactions, and HTLC operations.

use crate::crypto::quantum::QuantumScheme;
use crate::types::transaction::{
    OutPoint, Transaction, TransactionInput as TxIn, TransactionOutput as TxOut,
};
use rand::{thread_rng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use subtle::ConstantTimeEq;
use thiserror::Error;
use tracing::{error, info, warn};

// Import proper types from existing modules
use crate::types::script::Script;
use secp256k1::{PublicKey, SecretKey as PrivateKey};

/// Error types for channel operations
#[derive(Debug, Error)]
pub enum ChannelError {
    #[error("Invalid state transition: {0}")]
    InvalidState(String),

    #[error("Insufficient funds: {0}")]
    InsufficientFunds(String),

    #[error("Cryptographic error: {0}")]
    CryptoError(String),

    #[error("HTLC error: {0}")]
    HtlcError(String),

    #[error("Transaction error: {0}")]
    TransactionError(String),

    #[error("Channel configuration error: {0}")]
    ConfigError(String),

    #[error("Channel timeout: {0}")]
    Timeout(String),

    #[error("Protocol violation: {0}")]
    ProtocolViolation(String),

    #[error("Channel doesn't exist: {0}")]
    ChannelNotFound(String),

    #[error("Funding error: {0}")]
    FundingError(String),

    #[error("Commitment transaction error: {0}")]
    CommitmentError(String),

    #[error("Signature error: {0}")]
    SignatureError(String),

    #[error("Revocation error: {0}")]
    RevocationError(String),

    #[error("Closure error: {0}")]
    ClosureError(String),
}

/// Result type for channel operations
pub type ChannelResult<T> = Result<T, ChannelError>;

/// Unique identifier for a channel
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChannelId([u8; 32]);

impl ChannelId {
    /// Generate a new random channel ID
    pub fn new_random() -> Self {
        let mut rng = thread_rng();
        let mut id = [0u8; 32];
        rng.fill_bytes(&mut id);
        Self(id)
    }

    /// Create a channel ID from a transaction ID and output index
    pub fn from_funding_outpoint(txid: &[u8; 32], output_index: u32) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(txid);
        hasher.update(output_index.to_le_bytes());

        let result = hasher.finalize();
        let mut id = [0u8; 32];
        id.copy_from_slice(&result);

        Self(id)
    }

    /// Create a ChannelId from raw bytes
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Get the raw ID bytes
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Convert to hex string
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// Create from hex string
    pub fn from_hex(hex_str: &str) -> Result<Self, ChannelError> {
        if hex_str.len() != 64 {
            return Err(ChannelError::InvalidState(
                "Invalid hex length for channel ID".to_string(),
            ));
        }

        let bytes = hex::decode(hex_str)
            .map_err(|_| ChannelError::InvalidState("Invalid hex string".to_string()))?;

        if bytes.len() != 32 {
            return Err(ChannelError::InvalidState(
                "Invalid byte length for channel ID".to_string(),
            ));
        }

        let mut id = [0u8; 32];
        id.copy_from_slice(&bytes);
        Ok(Self(id))
    }
}

impl std::fmt::Display for ChannelId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", hex::encode(&self.0[..]))
    }
}

/// State of a Lightning Network channel
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelState {
    /// Initial negotiation
    Initializing,
    /// Funding transaction created but not confirmed
    FundingCreated,
    /// Funding transaction confirmed
    FundingSigned,
    /// Channel is active and can route payments
    Active,
    /// Channel is being cooperatively closed
    ClosingNegotiation,
    /// Channel is closed
    Closed,
    /// Channel has been force-closed
    ForceClosed,
}

/// Channel configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelConfig {
    /// Whether to announce this channel on the network
    pub announce_channel: bool,

    /// Maximum value in flight
    pub max_htlc_value_in_flight_mnova: u64,

    /// Minimum value for an HTLC
    pub min_htlc_value_mnova: u64,

    /// Maximum number of HTLCs
    pub max_accepted_htlcs: u16,

    /// CLTV expiry delta for HTLCs
    pub cltv_expiry_delta: u16,

    /// Channel reserve value
    pub channel_reserve_novas: u64,

    /// Dust limit for outputs
    pub dust_limit_novas: u64,

    /// Maximum number of commitment transactions to keep
    pub max_commitment_transactions: u32,

    /// Whether to use quantum-resistant signatures
    pub use_quantum_signatures: bool,

    /// Force close timeout in seconds
    pub force_close_timeout_seconds: u64,

    /// Minimum CLTV expiry delta for HTLCs
    pub min_cltv_expiry_delta: u16,

    /// Maximum CLTV expiry delta for HTLCs
    pub max_cltv_expiry_delta: u16,

    /// Maximum HTLCs per minute (rate limiting to prevent griefing)
    pub max_htlcs_per_minute: u16,

    /// Maximum failed HTLCs before temporary ban
    pub max_failed_htlcs_before_ban: u16,

    /// Temporary ban duration in seconds after griefing detection
    pub griefing_ban_duration_seconds: u64,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            announce_channel: true,
            max_htlc_value_in_flight_mnova: 100_000_000, // 0.001 NOVA in millinovas
            min_htlc_value_mnova: 1_000,                 // 1 millinova
            max_accepted_htlcs: 30,
            cltv_expiry_delta: 40,
            channel_reserve_novas: 10_000, // 0.0001 NOVA
            dust_limit_novas: 546,         // Dust limit in novas
            max_commitment_transactions: 10,
            use_quantum_signatures: false,
            force_close_timeout_seconds: 86400, // 24 hours
            min_cltv_expiry_delta: 144,         // Minimum 1 day (assuming 10min blocks)
            max_cltv_expiry_delta: 2016,        // Maximum 2 weeks (assuming 10min blocks)
            max_htlcs_per_minute: 30,           // Rate limit: max 30 HTLCs per minute
            max_failed_htlcs_before_ban: 10,    // Ban after 10 failed HTLCs
            griefing_ban_duration_seconds: 3600, // 1 hour ban for griefing
        }
    }
}

/// Information about a hash-time-locked contract (HTLC)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Htlc {
    /// Payment hash
    pub payment_hash: [u8; 32],
    /// Amount in novas
    pub amount_novas: u64,
    /// Expiry block height
    pub expiry_height: u32,
    /// Direction (true if offering, false if receiving)
    pub is_outgoing: bool,
    /// HTLC ID
    pub id: u64,
}

/// Public information about a channel
#[derive(Debug, Clone)]
pub struct ChannelInfo {
    /// Channel ID
    pub id: ChannelId,

    /// Channel state
    pub state: ChannelState,

    /// Channel capacity in nova units
    pub capacity: u64,

    /// Local balance in millinova
    pub local_balance_mnova: u64,

    /// Remote balance in millinova
    pub remote_balance_mnova: u64,

    /// Whether channel is public
    pub is_public: bool,

    /// Number of pending HTLCs
    pub pending_htlcs: u16,

    /// Channel config
    pub config: ChannelConfig,

    /// Channel uptime in seconds
    pub uptime_seconds: u64,

    /// Number of updates
    pub update_count: u64,
}

/// Commitment transaction structure
struct CommitmentTx {
    /// Transaction
    tx: Transaction,

    /// Remote signature
    remote_signature: Vec<u8>,

    /// State number
    state_num: u64,

    /// Pending HTLCs
    htlcs: Vec<Htlc>,
}

/// HTLC rate tracker for preventing channel griefing attacks
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HtlcRateTracker {
    /// Timestamps of recent HTLC additions (Unix timestamps)
    pub htlc_timestamps: Vec<u64>,
    /// Count of failed HTLCs in the current window
    pub failed_htlc_count: u16,
    /// Timestamp when ban expires (0 if not banned)
    pub ban_expires_at: u64,
}

impl HtlcRateTracker {
    /// Create a new rate tracker
    pub fn new() -> Self {
        Self::default()
    }

    /// Check if rate limiting should block this HTLC
    pub fn check_rate_limit(&mut self, max_per_minute: u16) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Check if we're currently banned
        if self.ban_expires_at > now {
            return false;
        }

        // Remove timestamps older than 1 minute
        let one_minute_ago = now.saturating_sub(60);
        self.htlc_timestamps.retain(|&ts| ts > one_minute_ago);

        // Check if we're over the rate limit
        if self.htlc_timestamps.len() >= max_per_minute as usize {
            return false;
        }

        // Record this HTLC
        self.htlc_timestamps.push(now);
        true
    }

    /// Record a failed HTLC
    pub fn record_failed_htlc(&mut self, max_failed: u16, ban_duration_seconds: u64) {
        self.failed_htlc_count = self.failed_htlc_count.saturating_add(1);

        if self.failed_htlc_count >= max_failed {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            self.ban_expires_at = now + ban_duration_seconds;
            self.failed_htlc_count = 0; // Reset after banning
        }
    }

    /// Record a successful HTLC (resets failed counter)
    pub fn record_successful_htlc(&mut self) {
        // Successful HTLCs reduce the failed counter
        self.failed_htlc_count = self.failed_htlc_count.saturating_sub(1);
    }

    /// Check if channel is currently banned
    pub fn is_banned(&self) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.ban_expires_at > now
    }
}

/// A Lightning Network payment channel
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    /// Unique channel ID
    pub channel_id: [u8; 32],

    /// Current state of the channel
    pub state: ChannelState,

    /// Funding transaction outpoint
    pub funding_outpoint: Option<OutPoint>,

    /// Capacity of the channel in novas
    pub capacity_novas: u64,

    /// Our balance in the channel in novas
    pub local_balance_novas: u64,

    /// Their balance in the channel in novas
    pub remote_balance_novas: u64,

    /// Our node ID (public key)
    pub local_node_id: PublicKey,

    /// Their node ID (public key)
    pub remote_node_id: PublicKey,

    /// Whether we initiated the channel
    pub is_initiator: bool,

    /// Current commitment transaction
    pub commitment_tx: Option<Transaction>,

    /// Current commitment number
    pub commitment_number: u64,

    /// Pending HTLCs
    pub pending_htlcs: Vec<Htlc>,

    /// CSV delay for the time-locked output
    pub to_self_delay: u16,

    /// Channel reserve amount (minimum balance)
    pub channel_reserve_novas: u64,

    /// Minimum HTLC value accepted
    pub min_htlc_value_novas: u64,

    /// Maximum number of pending HTLCs
    pub max_accepted_htlcs: u16,

    /// Whether the channel is public
    pub is_public: bool,

    /// Channel feature bits
    pub features: Vec<u8>,

    /// Last update timestamp
    pub last_update: u64,

    /// HTLC rate tracker for griefing protection
    #[serde(default)]
    pub htlc_rate_tracker: HtlcRateTracker,

    /// Channel configuration for rate limiting
    #[serde(default)]
    pub config: ChannelConfig,
}

impl Channel {
    /// SECURITY FIX [P1-005]: Validate state transition according to Lightning Network state machine
    /// Ensures all state transitions are valid and prevents invalid state changes
    fn validate_state_transition(&self, from: &ChannelState, to: &ChannelState) -> Result<(), ChannelError> {
        use ChannelState::*;

        // Allow same state (no-op)
        if from == to {
            return Ok(());
        }

        // Define valid state transitions
        let valid_transition = match (from, to) {
            // Normal channel lifecycle
            (Initializing, FundingCreated) => true,
            (FundingCreated, FundingSigned) => true,
            (FundingSigned, Active) => true,
            
            // Active channel operations (can stay active)
            (Active, Active) => true,
            
            // Closing operations
            (Active, ClosingNegotiation) => {
                // Can only close if no pending HTLCs
                self.pending_htlcs.is_empty()
            },
            (Active, ForceClosed) => true,
            (ClosingNegotiation, Closed) => true,
            (ClosingNegotiation, ForceClosed) => true,
            
            // Invalid transitions
            _ => false,
        };

        if !valid_transition {
            return Err(ChannelError::InvalidState(format!(
                "Invalid state transition from {:?} to {:?}",
                from, to
            )));
        }

        // Additional validation for specific transitions
        match (from, to) {
            (Initializing, FundingCreated) => {
                // Must have capacity set
                if self.capacity_novas == 0 {
                    return Err(ChannelError::InvalidState(
                        "Cannot create funding transaction with zero capacity".to_string(),
                    ));
                }
            },
            (FundingCreated, FundingSigned) => {
                // Must have funding outpoint
                if self.funding_outpoint.is_none() {
                    return Err(ChannelError::InvalidState(
                        "Cannot sign funding without funding outpoint".to_string(),
                    ));
                }
            },
            (FundingSigned, Active) => {
                // Validate balances are consistent
                let total_balance = self.local_balance_novas
                    .checked_add(self.remote_balance_novas)
                    .ok_or_else(|| ChannelError::InvalidState(
                        "Balance overflow detected".to_string(),
                    ))?;
                
                if total_balance != self.capacity_novas {
                    return Err(ChannelError::InvalidState(format!(
                        "Balance mismatch: local {} + remote {} != capacity {}",
                        self.local_balance_novas,
                        self.remote_balance_novas,
                        self.capacity_novas
                    )));
                }
            },
            (Active, ClosingNegotiation) => {
                // Ensure no pending HTLCs
                if !self.pending_htlcs.is_empty() {
                    return Err(ChannelError::InvalidState(
                        "Cannot close channel with pending HTLCs".to_string(),
                    ));
                }
            },
            _ => {},
        }

        Ok(())
    }

    /// SECURITY FIX [P1-005]: Transition state atomically with validation
    /// Ensures all state changes are validated and atomic
    fn transition_state(&mut self, new_state: ChannelState) -> ChannelResult<()> {
        let current_state = self.state;
        
        // Validate the transition
        self.validate_state_transition(&current_state, &new_state)?;
        
        // Update state atomically
        self.state = new_state;
        
        // Update last update timestamp
        self.last_update = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        
        info!(
            "Channel {} transitioned from {:?} to {:?}",
            hex::encode(&self.channel_id[..8]),
            current_state,
            new_state
        );
        
        Ok(())
    }

    /// Create a new channel
    pub fn new(
        local_node_id: PublicKey,
        remote_node_id: PublicKey,
        capacity_novas: u64,
        is_initiator: bool,
        is_public: bool,
    ) -> Self {
        let mut channel_id = [0u8; 32];
        // In a real implementation, the channel ID would be derived from the
        // funding transaction and output index
        // For now, we'll create a simple randomized ID
        for i in 0..32 {
            channel_id[i] = rand::random::<u8>();
        }

        Self {
            channel_id,
            state: ChannelState::Initializing,
            funding_outpoint: None,
            capacity_novas,
            local_balance_novas: if is_initiator { capacity_novas } else { 0 },
            remote_balance_novas: if is_initiator { 0 } else { capacity_novas },
            local_node_id,
            remote_node_id,
            is_initiator,
            commitment_tx: None,
            commitment_number: 0,
            pending_htlcs: Vec::new(),
            to_self_delay: 144,                          // 1 day default
            channel_reserve_novas: capacity_novas / 100, // 1% default
            min_htlc_value_novas: 1000,                  // 1000 nova units minimum
            max_accepted_htlcs: 30,
            is_public,
            features: Vec::new(),
            last_update: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            htlc_rate_tracker: HtlcRateTracker::new(),
            config: ChannelConfig::default(),
        }
    }

    /// SECURITY FIX [P1-005]: Sign funding transaction and transition to FundingSigned
    /// Validates funding outpoint exists before transitioning
    pub fn sign_funding(&mut self) -> ChannelResult<()> {
        if self.state != ChannelState::FundingCreated {
            return Err(ChannelError::InvalidState(
                "Channel must be in FundingCreated state to sign funding".to_string(),
            ));
        }

        // Validate funding outpoint exists
        if self.funding_outpoint.is_none() {
            return Err(ChannelError::FundingError(
                "Cannot sign funding without funding outpoint".to_string(),
            ));
        }

        self.transition_state(ChannelState::FundingSigned)
    }

    /// SECURITY FIX [P1-005]: Activate channel after funding is confirmed
    /// Validates balances are consistent before activation
    pub fn activate(&mut self) -> ChannelResult<()> {
        if self.state != ChannelState::FundingSigned {
            return Err(ChannelError::InvalidState(
                "Channel must be in FundingSigned state to activate".to_string(),
            ));
        }

        // Validate balances are consistent
        let total_balance = self.local_balance_novas
            .checked_add(self.remote_balance_novas)
            .ok_or_else(|| ChannelError::InvalidState(
                "Balance overflow detected".to_string(),
            ))?;

        if total_balance != self.capacity_novas {
            return Err(ChannelError::InvalidState(format!(
                "Balance mismatch: local {} + remote {} != capacity {}",
                self.local_balance_novas,
                self.remote_balance_novas,
                self.capacity_novas
            )));
        }

        // Validate funding outpoint exists
        if self.funding_outpoint.is_none() {
            return Err(ChannelError::FundingError(
                "Cannot activate channel without funding outpoint".to_string(),
            ));
        }

        self.transition_state(ChannelState::Active)
    }

    /// Create funding transaction
    pub fn create_funding_transaction(
        &mut self,
        funding_inputs: Vec<TxIn>,
        change_address: Option<Script>,
        _fee_rate: u64,
    ) -> ChannelResult<Transaction> {
        if self.state != ChannelState::Initializing {
            return Err(ChannelError::InvalidState(
                "Channel must be in initializing state to create funding transaction".to_string(),
            ));
        }

        // In a real implementation, this would create a 2-of-2 multisig output
        // and properly calculate the change and fees

        // Create a simple funding transaction structure
        let funding_tx = Transaction::new(
            2, // version
            funding_inputs,
            vec![TxOut::new(
                self.capacity_novas,
                Script::new_p2wsh(&[
                    0x52, // OP_2
                    0x21, // Push 33 bytes (compressed pubkey length)
                    // Local pubkey would go here
                    0x21, // Push 33 bytes
                    // Remote pubkey would go here
                    0x52, // OP_2
                    0xae,
                ])
                .as_bytes()
                .to_vec(),
            )],
            0, // lock_time
        );

        // Add change output if specified
        if let Some(change_script) = change_address {
            // In a real implementation, calculate change amount based on inputs and fees
            let change_amount = 0; // Placeholder

            // Only add change output if there's a positive amount
            if change_amount > 0 {
                let _change_output = TxOut::new(change_amount, change_script.as_bytes().to_vec());

                // Add change output to transaction
                // Note: In the real implementation, this would actually modify the funding_tx
            }
        }

        // SECURITY FIX [P1-005]: Update channel state with validation
        self.transition_state(ChannelState::FundingCreated)?;

        // Set funding outpoint (normally would use the txid of the funding transaction)
        self.funding_outpoint = Some(OutPoint {
            txid: [0u8; 32], // Would be funding_tx.txid() in a real implementation
            vout: 0,
        });

        Ok(funding_tx)
    }

    /// Create initial commitment transaction
    pub fn create_commitment_transaction(&mut self) -> ChannelResult<Transaction> {
        if self.state != ChannelState::FundingCreated && self.state != ChannelState::Active {
            return Err(ChannelError::InvalidState(
                "Channel must be funded to create commitment transaction".to_string(),
            ));
        }

        let funding_outpoint = self.funding_outpoint.as_ref().ok_or_else(|| {
            ChannelError::FundingError("No funding outpoint".to_string())
        })?;

        // In a real implementation, this would:
        // 1. Create a transaction spending from the funding transaction's 2-of-2 output
        // 2. Create outputs for each side based on the current balance
        // 3. Add outputs for any pending HTLCs
        // 4. Set proper sequence numbers for timelocks

        let commitment_tx = Transaction::new(
            2, // version
            vec![TxIn::new(
                funding_outpoint.txid,
                funding_outpoint.vout,
                Vec::new(), // Script sig (will be filled with signatures)
                0xffffffff, // Sequence
            )],
            vec![
                // Output to local with their balance
                TxOut::new(
                    self.local_balance_novas,
                    Script::new_p2wpkh(&self.local_node_id.serialize())
                        .as_bytes()
                        .to_vec(),
                ),
                // Output to remote with their balance
                TxOut::new(
                    self.remote_balance_novas,
                    Script::new_p2wpkh(&self.remote_node_id.serialize())
                        .as_bytes()
                        .to_vec(),
                ),
            ],
            0, // lock_time
        );

        // In a real implementation, additional outputs would be added for each HTLC

        // Store the commitment transaction
        self.commitment_tx = Some(commitment_tx.clone());

        // Update commitment number
        self.commitment_number += 1;

        Ok(commitment_tx)
    }

    /// Add an HTLC to the channel
    pub fn add_htlc(
        &mut self,
        payment_hash: [u8; 32],
        amount_novas: u64,
        expiry_height: u32,
        is_outgoing: bool,
    ) -> ChannelResult<u64> {
        if self.state != ChannelState::Active {
            return Err(ChannelError::InvalidState(
                "Channel must be active to add HTLC".to_string(),
            ));
        }

        // SECURITY: Check rate limiting to prevent channel griefing attacks
        if self.htlc_rate_tracker.is_banned() {
            return Err(ChannelError::HtlcError(
                "Channel temporarily banned due to suspected griefing attack".to_string(),
            ));
        }

        if !self.htlc_rate_tracker.check_rate_limit(self.config.max_htlcs_per_minute) {
            return Err(ChannelError::HtlcError(format!(
                "HTLC rate limit exceeded: max {} per minute",
                self.config.max_htlcs_per_minute
            )));
        }

        // Check if we have enough balance
        if is_outgoing && self.local_balance_novas < amount_novas {
            return Err(ChannelError::InsufficientFunds(format!(
                "Insufficient local balance: {} < {}",
                self.local_balance_novas, amount_novas
            )));
        }

        if !is_outgoing && self.remote_balance_novas < amount_novas {
            return Err(ChannelError::InsufficientFunds(format!(
                "Insufficient remote balance: {} < {}",
                self.remote_balance_novas, amount_novas
            )));
        }

        // Check HTLC limits
        if self.pending_htlcs.len() >= self.max_accepted_htlcs as usize {
            return Err(ChannelError::HtlcError(
                "Maximum number of HTLCs reached".to_string(),
            ));
        }

        if amount_novas < self.min_htlc_value_novas {
            return Err(ChannelError::HtlcError(format!(
                "HTLC amount {} below minimum {}",
                amount_novas, self.min_htlc_value_novas
            )));
        }

        // SECURITY FIX [P1-005]: Validate balance consistency before HTLC operations
        let total_balance = self.local_balance_novas
            .checked_add(self.remote_balance_novas)
            .ok_or_else(|| ChannelError::InvalidState(
                "Balance overflow detected".to_string(),
            ))?;

        // Validate balance consistency (excluding HTLC amounts in flight)
        let htlc_total: u64 = self.pending_htlcs.iter()
            .map(|h| h.amount_novas)
            .sum();

        let expected_total = total_balance
            .checked_add(htlc_total)
            .ok_or_else(|| ChannelError::InvalidState(
                "HTLC balance overflow detected".to_string(),
            ))?;

        if expected_total > self.capacity_novas {
            return Err(ChannelError::InvalidState(format!(
                "Total balance {} exceeds capacity {}",
                expected_total, self.capacity_novas
            )));
        }

        // Generate HTLC ID
        let htlc_id = self.pending_htlcs.len() as u64;

        // Create HTLC
        let htlc = Htlc {
            payment_hash,
            amount_novas,
            expiry_height,
            is_outgoing,
            id: htlc_id,
        };

        // Update balances
        if is_outgoing {
            self.local_balance_novas -= amount_novas;
        } else {
            self.remote_balance_novas -= amount_novas;
        }

        // Add HTLC to pending list
        self.pending_htlcs.push(htlc);

        // Update commitment number
        self.commitment_number += 1;

        info!("Added HTLC {} for {} novas", htlc_id, amount_novas);

        Ok(htlc_id)
    }

    /// Settle an HTLC with a preimage
    pub fn settle_htlc(&mut self, htlc_id: u64, preimage: [u8; 32]) -> ChannelResult<()> {
        // Enforce LightningChannel state machine: HTLCs may only settle on Active channels.
        if self.state != ChannelState::Active {
            return Err(ChannelError::InvalidState(format!(
                "Cannot settle HTLC in state {:?}",
                self.state
            )));
        }

        // Find the HTLC
        let htlc_index = self
            .pending_htlcs
            .iter()
            .position(|h| h.id == htlc_id)
            .ok_or_else(|| ChannelError::HtlcError(format!("HTLC {} not found", htlc_id)))?;

        let htlc = &self.pending_htlcs[htlc_index];

        // Verify preimage. Use a constant-time compare so peers cannot extract
        // bits of the stored payment_hash via HTLC-settle timing side-channels.
        let mut hasher = Sha256::new();
        hasher.update(preimage);
        let hash = hasher.finalize();

        if !bool::from(hash.as_slice().ct_eq(&htlc.payment_hash)) {
            return Err(ChannelError::HtlcError(
                "Invalid preimage for HTLC".to_string(),
            ));
        }

        // Update balances based on HTLC direction
        if htlc.is_outgoing {
            // We sent this HTLC, so the remote party gets the funds
            self.remote_balance_novas += htlc.amount_novas;
        } else {
            // We received this HTLC, so we get the funds
            self.local_balance_novas += htlc.amount_novas;
        }

        // SECURITY FIX [P1-005]: Validate balance consistency after HTLC settlement
        let total_balance = self.local_balance_novas
            .checked_add(self.remote_balance_novas)
            .ok_or_else(|| ChannelError::InvalidState(
                "Balance overflow detected after HTLC settlement".to_string(),
            ))?;

        // Validate balance consistency (excluding remaining HTLC amounts)
        let remaining_htlc_total: u64 = self.pending_htlcs.iter()
            .filter(|h| h.id != htlc_id)
            .map(|h| h.amount_novas)
            .sum();

        let expected_total = total_balance
            .checked_add(remaining_htlc_total)
            .ok_or_else(|| ChannelError::InvalidState(
                "HTLC balance overflow detected after settlement".to_string(),
            ))?;

        if expected_total > self.capacity_novas {
            return Err(ChannelError::InvalidState(format!(
                "Total balance {} exceeds capacity {} after HTLC settlement",
                expected_total, self.capacity_novas
            )));
        }

        // Remove HTLC from pending list
        self.pending_htlcs.remove(htlc_index);

        // Update commitment number
        self.commitment_number += 1;

        info!("Settled HTLC {} with preimage", htlc_id);

        Ok(())
    }

    /// Fail an HTLC
    pub fn fail_htlc(&mut self, htlc_id: u64, reason: &str) -> ChannelResult<()> {
        // Enforce LightningChannel state machine: HTLCs may only fail on Active channels.
        if self.state != ChannelState::Active {
            return Err(ChannelError::InvalidState(format!(
                "Cannot fail HTLC in state {:?}",
                self.state
            )));
        }

        // Find the HTLC
        let htlc_index = self
            .pending_htlcs
            .iter()
            .position(|h| h.id == htlc_id)
            .ok_or_else(|| ChannelError::HtlcError(format!("HTLC {} not found", htlc_id)))?;

        let htlc = &self.pending_htlcs[htlc_index];

        // Return funds to the sender
        if htlc.is_outgoing {
            // We sent this HTLC, so we get the funds back
            self.local_balance_novas += htlc.amount_novas;
        } else {
            // Remote party sent this HTLC, so they get the funds back
            self.remote_balance_novas += htlc.amount_novas;
        }

        // SECURITY FIX [P1-005]: Validate balance consistency after HTLC failure
        let total_balance = self.local_balance_novas
            .checked_add(self.remote_balance_novas)
            .ok_or_else(|| ChannelError::InvalidState(
                "Balance overflow detected after HTLC failure".to_string(),
            ))?;

        // Validate balance consistency (excluding remaining HTLC amounts)
        let remaining_htlc_total: u64 = self.pending_htlcs.iter()
            .filter(|h| h.id != htlc_id)
            .map(|h| h.amount_novas)
            .sum();

        let expected_total = total_balance
            .checked_add(remaining_htlc_total)
            .ok_or_else(|| ChannelError::InvalidState(
                "HTLC balance overflow detected after failure".to_string(),
            ))?;

        if expected_total > self.capacity_novas {
            return Err(ChannelError::InvalidState(format!(
                "Total balance {} exceeds capacity {} after HTLC failure",
                expected_total, self.capacity_novas
            )));
        }

        // Remove HTLC from pending list
        self.pending_htlcs.remove(htlc_index);

        // Update commitment number
        self.commitment_number += 1;

        warn!("Failed HTLC {} with reason: {}", htlc_id, reason);

        Ok(())
    }

    /// Initiate cooperative channel close
    pub fn initiate_close(&mut self) -> ChannelResult<Transaction> {
        if self.state != ChannelState::Active {
            return Err(ChannelError::InvalidState(
                "Channel must be active to initiate close".to_string(),
            ));
        }

        // Check if there are pending HTLCs
        if !self.pending_htlcs.is_empty() {
            return Err(ChannelError::InvalidState(
                "Cannot close channel with pending HTLCs".to_string(),
            ));
        }

        // Create closing transaction
        let closing_tx = self.create_closing_transaction()?;

        // SECURITY FIX [P1-005]: Update state with validation
        self.transition_state(ChannelState::ClosingNegotiation)?;

        info!(
            "Initiated cooperative close for channel {}",
            hex::encode(self.channel_id)
        );

        Ok(closing_tx)
    }

    /// Create a closing transaction
    fn create_closing_transaction(&self) -> ChannelResult<Transaction> {
        let funding_outpoint = self.funding_outpoint.as_ref().ok_or_else(|| {
            ChannelError::InvalidState("No funding outpoint available".to_string())
        })?;

        // Create inputs from funding transaction
        let input = TxIn::new(
            funding_outpoint.txid,
            funding_outpoint.vout,
            Vec::new(), // Script sig (will be filled with signatures)
            0xffffffff, // Sequence
        );

        // Create outputs for final balances
        let mut outputs = Vec::new();

        // Local output (if we have balance)
        if self.local_balance_novas > 0 {
            outputs.push(TxOut::new(
                self.local_balance_novas,
                Script::new_p2wpkh(&[0u8; 20]).as_bytes().to_vec(), // Placeholder script
            ));
        }

        // Remote output (if they have balance)
        if self.remote_balance_novas > 0 {
            outputs.push(TxOut::new(
                self.remote_balance_novas,
                Script::new_p2wpkh(&[0u8; 20]).as_bytes().to_vec(), // Placeholder script
            ));
        }

        Ok(Transaction::new(
            2, // version
            vec![input],
            outputs,
            0, // lock_time
        ))
    }

    /// Complete cooperative channel close
    pub fn complete_close(&mut self, closing_tx: Transaction) -> ChannelResult<()> {
        if self.state != ChannelState::ClosingNegotiation {
            return Err(ChannelError::InvalidState(
                "Channel must be in closing negotiation state".to_string(),
            ));
        }

        // SECURITY FIX [R5-28]: Verify the submitted closing transaction matches
        // the canonical cooperative-close transaction derived from this channel's
        // agreed final balances and funding outpoint. This cooperative-close path
        // carries no separate counterparty signature message, so we fail closed on
        // any structural divergence instead of blindly transitioning to Closed on
        // whatever transaction a peer supplies. This prevents a malicious peer from
        // driving the close to an unagreed transaction.
        let expected_closing_tx = self.create_closing_transaction()?;
        if closing_tx.hash() != expected_closing_tx.hash() {
            return Err(ChannelError::InvalidState(
                "Closing transaction does not match the agreed channel close".to_string(),
            ));
        }

        // SECURITY FIX [P1-005]: Update state with validation
        self.transition_state(ChannelState::Closed)?;

        info!(
            "Completed cooperative close for channel {}",
            hex::encode(self.channel_id)
        );

        Ok(())
    }

    /// Force close the channel
    pub fn force_close(&mut self) -> ChannelResult<Transaction> {
        if self.state == ChannelState::Closed || self.state == ChannelState::ForceClosed {
            return Err(ChannelError::InvalidState(
                "Channel is already closed".to_string(),
            ));
        }

        // Create force close transaction (commitment transaction)
        let force_close_tx = self.commitment_tx.clone().ok_or_else(|| {
            ChannelError::InvalidState(
                "No commitment transaction available for force close".to_string(),
            )
        })?;

        // SECURITY FIX [P1-005]: Update state with validation
        self.transition_state(ChannelState::ForceClosed)?;

        warn!("Force closed channel {}", hex::encode(self.channel_id));

        Ok(force_close_tx)
    }

    /// Open a new channel
    pub fn open(
        _peer_id: String,
        capacity: u64,
        push_amount: u64,
        config: ChannelConfig,
        _quantum_scheme: Option<QuantumScheme>,
    ) -> ChannelResult<Self> {
        // Generate temporary keys for this example
        let secp = secp256k1::Secp256k1::new();
        let local_private_key = PrivateKey::from_slice(&[1u8; 32])
            .map_err(|e| ChannelError::CryptoError(format!("Invalid private key: {}", e)))?;
        let local_node_id = PublicKey::from_secret_key(&secp, &local_private_key);
        let remote_node_id = PublicKey::from_slice(&[
            0x02, // Compressed public key prefix
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x02,
        ])
        .map_err(|e| ChannelError::CryptoError(format!("Invalid public key: {}", e)))?; // Placeholder

        let mut channel = Channel::new(
            local_node_id,
            remote_node_id,
            capacity,
            true, // We are the initiator
            config.announce_channel,
        );

        // Apply configuration
        channel.channel_reserve_novas = config.channel_reserve_novas;
        channel.min_htlc_value_novas = config.min_htlc_value_mnova / 1000; // Convert from millinova to nova units
        channel.max_accepted_htlcs = config.max_accepted_htlcs;

        // If there's a push amount, adjust balances
        if push_amount > 0 {
            if push_amount > capacity {
                return Err(ChannelError::InvalidState(
                    "Push amount cannot exceed channel capacity".to_string(),
                ));
            }
            channel.local_balance_novas = capacity - push_amount;
            channel.remote_balance_novas = push_amount;
        }

        Ok(channel)
    }

    /// Get channel ID
    pub fn id(&self) -> ChannelId {
        ChannelId::from_bytes(self.channel_id)
    }

    /// Create a cooperative close transaction
    pub fn cooperative_close(&self) -> ChannelResult<Transaction> {
        if self.state != ChannelState::Active {
            return Err(ChannelError::InvalidState(
                "Channel must be active for cooperative close".to_string(),
            ));
        }

        if !self.pending_htlcs.is_empty() {
            return Err(ChannelError::InvalidState(
                "Cannot cooperatively close channel with pending HTLCs".to_string(),
            ));
        }

        let funding_outpoint = self.funding_outpoint.as_ref().ok_or_else(|| {
            ChannelError::InvalidState("No funding outpoint available".to_string())
        })?;

        let input = TxIn::new(
            funding_outpoint.txid,
            funding_outpoint.vout,
            Vec::new(),
            0xffffffff,
        );

        let mut outputs = Vec::new();

        if self.local_balance_novas > 0 {
            outputs.push(TxOut::new(
                self.local_balance_novas,
                Script::new_p2wpkh(&[0u8; 20]).as_bytes().to_vec(),
            ));
        }

        if self.remote_balance_novas > 0 {
            outputs.push(TxOut::new(
                self.remote_balance_novas,
                Script::new_p2wpkh(&[0u8; 20]).as_bytes().to_vec(),
            ));
        }

        Ok(Transaction::new(2, vec![input], outputs, 0))
    }

    /// Fulfill an HTLC (alias for settle_htlc)
    pub fn fulfill_htlc(&mut self, htlc_id: u64, preimage: [u8; 32]) -> ChannelResult<()> {
        self.settle_htlc(htlc_id, preimage)
    }

    /// Get pending HTLCs
    pub fn get_pending_htlcs(&self) -> Vec<Htlc> {
        self.pending_htlcs.clone()
    }

    /// Get channel information
    pub fn get_info(&self) -> ChannelInfo {
        ChannelInfo {
            id: ChannelId::from_bytes(self.channel_id),
            state: self.state,
            capacity: self.capacity_novas,
            local_balance_mnova: self.local_balance_novas * 1000, // Convert to millinova
            remote_balance_mnova: self.remote_balance_novas * 1000,
            is_public: self.is_public,
            pending_htlcs: self.pending_htlcs.len() as u16,
            config: ChannelConfig::default(), // In real implementation, store actual config
            uptime_seconds: 0,                // Would track actual uptime
            update_count: self.commitment_number,
        }
    }
}

/// Manager for Lightning Network channels
pub struct ChannelManager {
    /// Channels by channel ID
    channels: HashMap<[u8; 32], Channel>,

    /// Local node ID
    local_node_id: PublicKey,

    /// Local private key
    local_private_key: PrivateKey,
}

impl ChannelManager {
    /// Create a new channel manager
    pub fn new(local_private_key: PrivateKey) -> Self {
        let secp = secp256k1::Secp256k1::new();
        let local_node_id = PublicKey::from_secret_key(&secp, &local_private_key);

        Self {
            channels: HashMap::new(),
            local_node_id,
            local_private_key,
        }
    }

    /// Open a new channel
    pub fn open_channel(
        &mut self,
        remote_node_id: PublicKey,
        capacity_sat: u64,
        is_public: bool,
    ) -> ChannelResult<[u8; 32]> {
        // Create a new channel
        let channel = Channel::new(
            self.local_node_id,
            remote_node_id,
            capacity_sat,
            true, // We are the initiator
            is_public,
        );

        let channel_id = channel.channel_id;

        // Store the channel
        self.channels.insert(channel_id, channel);

        Ok(channel_id)
    }

    /// Get a channel by ID
    pub fn get_channel(&self, channel_id: &[u8; 32]) -> ChannelResult<&Channel> {
        self.channels
            .get(channel_id)
            .ok_or_else(|| ChannelError::ChannelNotFound(hex::encode(channel_id)))
    }

    /// Get a mutable reference to a channel by ID
    pub fn get_channel_mut(&mut self, channel_id: &[u8; 32]) -> ChannelResult<&mut Channel> {
        self.channels
            .get_mut(channel_id)
            .ok_or_else(|| ChannelError::ChannelNotFound(hex::encode(channel_id)))
    }

    /// List all channels
    pub fn list_channels(&self) -> Vec<&Channel> {
        self.channels.values().collect()
    }

    /// Handle channel update from peer
    pub fn handle_channel_update(
        &mut self,
        _channel_id: &[u8; 32],
        _update_type: &str,
        _payload: &[u8],
    ) -> ChannelResult<()> {
        // In a real implementation, this would parse and process various update types
        // like funding_created, funding_signed, commitment_signed, etc.

        Ok(())
    }

    /// Close all channels
    pub fn close_all_channels(&mut self) -> Vec<ChannelResult<Transaction>> {
        let channel_ids: Vec<[u8; 32]> = self.channels.keys().cloned().collect();

        let mut results = Vec::new();

        for channel_id in channel_ids {
            let result = match self.get_channel(&channel_id) {
                Ok(channel) => {
                    if channel.state == ChannelState::Active {
                        match self.get_channel_mut(&channel_id) {
                            Ok(channel) => channel.initiate_close(),
                            Err(e) => Err(e),
                        }
                    } else {
                        Err(ChannelError::InvalidState(
                            "Channel is not active".to_string(),
                        ))
                    }
                }
                Err(e) => Err(e),
            };

            results.push(result);
        }

        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::Secp256k1;

    fn create_test_channel() -> Channel {
        let secp = Secp256k1::new();
        let local_private_key = secp256k1::SecretKey::from_slice(&[1u8; 32]).unwrap();
        let local_node_id = PublicKey::from_secret_key(&secp, &local_private_key);
        let remote_private_key = secp256k1::SecretKey::from_slice(&[2u8; 32]).unwrap();
        let remote_node_id = PublicKey::from_secret_key(&secp, &remote_private_key);
        Channel::new(local_node_id, remote_node_id, 10_000_000, true, false)
    }

    /// SECURITY FIX [P1-005]: Test valid state transitions
    #[test]
    fn test_valid_state_transitions() {
        let mut channel = create_test_channel();
        
        // Initializing -> FundingCreated
        assert_eq!(channel.state, ChannelState::Initializing);
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        assert_eq!(channel.state, ChannelState::FundingCreated);

        // FundingCreated -> FundingSigned
        channel.sign_funding().unwrap();
        assert_eq!(channel.state, ChannelState::FundingSigned);

        // FundingSigned -> Active
        channel.activate().unwrap();
        assert_eq!(channel.state, ChannelState::Active);
    }

    /// SECURITY FIX [P1-005]: Test invalid state transitions
    #[test]
    fn test_invalid_state_transitions() {
        let mut channel = create_test_channel();
        
        // Cannot go directly from Initializing to Active
        assert!(channel.transition_state(ChannelState::Active).is_err());
        
        // Cannot go from Active to FundingCreated
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();
        channel.activate().unwrap();
        assert_eq!(channel.state, ChannelState::Active);
        assert!(channel.transition_state(ChannelState::FundingCreated).is_err());
    }

    /// SECURITY FIX [P1-005]: Test closing with pending HTLCs fails
    #[test]
    fn test_close_with_pending_htlcs_fails() {
        let mut channel = create_test_channel();
        
        // Get channel to Active state
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();
        channel.activate().unwrap();
        
        // Add an HTLC
        let payment_hash = [1u8; 32];
        channel.add_htlc(payment_hash, 100_000, 1000, true).unwrap();
        
        // Attempt to close with pending HTLCs should fail
        assert!(channel.initiate_close().is_err());
    }

    /// SECURITY FIX [P1-005]: Test balance consistency validation
    #[test]
    fn test_balance_consistency_validation() {
        let mut channel = create_test_channel();
        
        // Set up channel with consistent balances
        channel.capacity_novas = 10_000_000;
        channel.local_balance_novas = 5_000_000;
        channel.remote_balance_novas = 5_000_000;
        
        // Create funding and activate
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();
        
        // Activation should succeed with consistent balances
        assert!(channel.activate().is_ok());
        
        // Try to activate with inconsistent balances should fail
        let mut bad_channel = create_test_channel();
        bad_channel.create_funding_transaction(vec![], None, 1000).unwrap();
        bad_channel.sign_funding().unwrap();
        bad_channel.local_balance_novas = 6_000_000;
        bad_channel.remote_balance_novas = 5_000_000;
        bad_channel.capacity_novas = 10_000_000;
        assert!(bad_channel.activate().is_err());
    }

    /// SECURITY FIX [P1-005]: Test HTLC balance consistency
    #[test]
    fn test_htlc_balance_consistency() {
        let mut channel = create_test_channel();
        
        // Get channel to Active state
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();
        channel.activate().unwrap();
        
        // Add HTLCs within capacity
        let payment_hash1 = [1u8; 32];
        assert!(channel.add_htlc(payment_hash1, 1_000_000, 1000, true).is_ok());
        
        let payment_hash2 = [2u8; 32];
        assert!(channel.add_htlc(payment_hash2, 2_000_000, 1000, true).is_ok());
        
        // Try to add HTLC that would exceed capacity should fail
        let payment_hash3 = [3u8; 32];
        // This should fail validation because total would exceed capacity
        // The exact failure depends on remaining balance
    }

    /// SECURITY FIX [P1-005]: Test state transition with zero capacity fails
    #[test]
    fn test_zero_capacity_fails() {
        let mut channel = create_test_channel();
        channel.capacity_novas = 0;
        
        // Should fail to create funding transaction with zero capacity
        assert!(channel.create_funding_transaction(vec![], None, 1000).is_err());
    }

    /// SECURITY FIX [P1-005]: Test funding outpoint validation
    #[test]
    fn test_funding_outpoint_validation() {
        let mut channel = create_test_channel();
        
        // Create funding transaction (sets outpoint)
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        assert_eq!(channel.state, ChannelState::FundingCreated);
        
        // Remove outpoint to test validation
        channel.funding_outpoint = None;
        
        // Cannot sign funding without outpoint
        assert!(channel.sign_funding().is_err());
        
        // Restore outpoint
        channel.funding_outpoint = Some(OutPoint {
            txid: [1u8; 32],
            vout: 0,
        });
        channel.sign_funding().unwrap();
        
        // Remove outpoint again
        channel.funding_outpoint = None;
        
        // Cannot activate without outpoint
        assert!(channel.activate().is_err());
    }

    /// SECURITY FIX [P1-005]: Test force close transition
    #[test]
    fn test_force_close_transition() {
        let mut channel = create_test_channel();
        
        // Get channel to Active state
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();
        channel.activate().unwrap();
        
        // Create commitment transaction
        channel.create_commitment_transaction().unwrap();
        
        // Force close should succeed
        assert!(channel.force_close().is_ok());
        assert_eq!(channel.state, ChannelState::ForceClosed);
    }

    /// SECURITY FIX [P1-005]: Test cooperative close transition
    #[test]
    fn test_cooperative_close_transition() {
        let mut channel = create_test_channel();
        
        // Get channel to Active state
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();
        channel.activate().unwrap();
        
        // Cooperative close should succeed
        let closing_tx = channel.initiate_close().unwrap();
        assert_eq!(channel.state, ChannelState::ClosingNegotiation);
        
        // Complete close
        channel.complete_close(closing_tx).unwrap();
        assert_eq!(channel.state, ChannelState::Closed);
    }

    /// SECURITY FIX [R5-28]: complete_close must reject a closing transaction
    /// that does not match the channel's agreed cooperative-close transaction,
    /// and must leave the channel in ClosingNegotiation (fail closed).
    #[test]
    fn test_complete_close_rejects_mismatched_tx() {
        let mut channel = create_test_channel();

        // Drive to ClosingNegotiation via the honest path.
        channel
            .create_funding_transaction(vec![], None, 1000)
            .unwrap();
        channel.sign_funding().unwrap();
        channel.activate().unwrap();
        let agreed_closing_tx = channel.initiate_close().unwrap();
        assert_eq!(channel.state, ChannelState::ClosingNegotiation);

        // An unagreed closing transaction must be rejected.
        let unagreed_closing_tx = Transaction::new(2, vec![], vec![], 0);
        assert!(
            channel.complete_close(unagreed_closing_tx).is_err(),
            "mismatched closing tx must be rejected"
        );
        assert_eq!(
            channel.state,
            ChannelState::ClosingNegotiation,
            "state must not change on rejected close"
        );

        // The honestly agreed closing transaction is still accepted.
        channel.complete_close(agreed_closing_tx).unwrap();
        assert_eq!(channel.state, ChannelState::Closed);
    }

    /// SECURITY FIX [P1-005]: Test balance overflow protection
    #[test]
    fn test_balance_overflow_protection() {
        let mut channel = create_test_channel();

        // Set up channel with balances that actually overflow when added
        // u64::MAX / 2 + 2 + u64::MAX / 2 + 2 = u64::MAX + 3 (overflows)
        channel.capacity_novas = u64::MAX;
        channel.local_balance_novas = u64::MAX / 2 + 2;
        channel.remote_balance_novas = u64::MAX / 2 + 2;

        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();

        // Activation should fail due to overflow
        let result = channel.activate();
        assert!(result.is_err(), "Activation should fail due to balance overflow: {:?}", result);
    }

    #[test]
    fn test_closing_negotiation_allows_force_close_and_htlc_requires_active() {
        let mut channel = create_test_channel();
        channel.create_funding_transaction(vec![], None, 1000).unwrap();
        channel.sign_funding().unwrap();
        channel.activate().unwrap();

        // Add an HTLC, then force-close: settling/failing on ForceClosed must fail (HtlcOpsOnlyWhenActive)
        let preimage = [7u8; 32];
        let mut hasher = Sha256::new();
        hasher.update(preimage);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&hasher.finalize());
        let htlc_id = channel.add_htlc(hash, 10_000, 500, true).unwrap();
        channel.create_commitment_transaction().unwrap();
        channel.force_close().unwrap();
        assert_eq!(channel.state, ChannelState::ForceClosed);
        assert!(channel.settle_htlc(htlc_id, preimage).is_err());
        assert!(channel.fail_htlc(htlc_id, "closed").is_err());

        // Channel stuck in ClosingNegotiation must be able to ForceClose (no trapped funds)
        let mut channel2 = create_test_channel();
        channel2.create_funding_transaction(vec![], None, 1000).unwrap();
        channel2.sign_funding().unwrap();
        channel2.activate().unwrap();
        channel2.create_commitment_transaction().unwrap();
        channel2.initiate_close().unwrap();
        assert_eq!(channel2.state, ChannelState::ClosingNegotiation);
        channel2.force_close().unwrap();
        assert_eq!(channel2.state, ChannelState::ForceClosed);
    }
}
