/// Consensus subsystem for supernova blockchain
///
/// Provides algorithms and rules governing the blockchain consensus,
/// including difficulty adjustment, block validation, and fork resolution.
pub mod capabilities;
pub mod chain_params;
pub mod chainwork;
pub mod checkpoint;
pub mod difficulty;
pub mod difficulty_retarget;
pub mod fork_resolution_v2;
pub mod header_mmr;
pub mod light_client;
pub mod secure_fork_resolution;
pub mod time_warp_prevention;
pub mod timestamp_validation;
pub mod weak_subjectivity;

#[cfg(test)]
pub mod time_warp_tests;

#[cfg(test)]
mod fork_resolution_attack_tests;

#[cfg(test)]
mod security_fix_tests;

// Re-export key types
pub use capabilities::{
    CapabilityError, ConsensusCapabilityManifest, NetworkProfile, WitnessCapability,
};
pub use chain_params::ChainParams;
pub use chainwork::{work_from_target, work_to_u64_saturating, Work};
pub use header_mmr::{
    HeaderMmr, HeaderMmrError, HeaderMmrLeaf, HeaderMmrProof, MmrProofStep, WeightedMmrNode,
};
pub use light_client::{
    header_work_u128, verify_tx_merkle_inclusion, FlyClientConfig, FlyClientProof,
    FlyClientProver, FlyClientSample, FlyClientVerifier, LightClientError, TrustedCheckpoint,
    TxMerkleStep,
};
pub use checkpoint::{
    Checkpoint, CheckpointConfig, CheckpointError, CheckpointManager, CheckpointResult,
    CheckpointSource,
};
pub use difficulty::{
    DifficultyAdjuster, DifficultyAdjustment, DifficultyAdjustmentConfig,
    DifficultyAdjustmentError, BLOCK_TIME_TARGET,
};

// Import validation functions from the main validation module
pub use crate::validation::{validate_block, validate_transaction};
// Export the new fork resolution v2 as the primary implementation
pub use fork_resolution_v2::{
    ForkResolutionError, ForkResolutionResult, ProofOfWorkForkResolver as SecureForkResolver,
};

// Keep the old types for backward compatibility during transition
pub use secure_fork_resolution::{ChainMetrics, SecureForkConfig};

pub use timestamp_validation::{
    TimestampValidationConfig, TimestampValidationError, TimestampValidator, MAX_FUTURE_TIME,
    MEDIAN_TIME_BLOCKS,
};

pub use weak_subjectivity::{
    PeerChainInfo, WeakSubjectivityConfig, WeakSubjectivityError, WeakSubjectivityManager,
    WeakSubjectivityResult, WeakSubjectivityState, DEFAULT_WS_PERIOD_BLOCKS,
    DEFAULT_WS_PERIOD_SECONDS, MAX_WS_CHECKPOINT_AGE_SECONDS, MIN_WS_CONFIRMATIONS,
};
