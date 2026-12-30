//! Fail-Closed Consensus Capability & Soft-Fork Activation Registry.
//!
//! Every witness program version (`v0–v4`) and consensus rule upgrade is explicitly
//! bound to `(network_id, genesis_hash, witness_version, activation_height, enabled)`
//! and committed via a deterministic SHA3-512 `manifest_digest`.
//!
//! Experimental or future soft-fork tiers (such as `v4` Opt-In PQ Shielded Pool)
//! are registered as **fail-closed (`enabled: false`)** so development/replay code
//! can never silently activate on mainnet or testnet without an explicit, height-bound
//! consensus capability entry.
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use crate::crypto::domain_hash::{DomainHasher, DomainTag};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical Supernova network identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NetworkProfile {
    Mainnet,
    Testnet,
    Regtest,
}

impl NetworkProfile {
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Mainnet => "supernova-mainnet",
            Self::Testnet => "supernova-testnet",
            Self::Regtest => "supernova-regtest",
        }
    }

    /// The network a configured chain id stands for. `None` for an unknown id: guessing would
    /// make a node follow, or a wallet sign for, the wrong network.
    pub fn from_chain_id(chain_id: &str) -> Option<Self> {
        match chain_id {
            "mainnet" | "supernova-mainnet" => Some(Self::Mainnet),
            "testnet" | "supernova-testnet" => Some(Self::Testnet),
            "regtest" | "supernova-regtest" | "devnet" | "supernova-devnet" => Some(Self::Regtest),
            _ => None,
        }
    }
}

/// Errors returned when validating a witness program or consensus capability.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CapabilityError {
    #[error("Witness version v{version} is disabled / not authorized on {network}")]
    VersionDisabled { version: u8, network: String },
    #[error("Witness version v{version} activates at height {activation_height}, current height is {current_height}")]
    NotYetActive {
        version: u8,
        activation_height: u64,
        current_height: u64,
    },
    #[error("Unknown or unregistered witness version v{0}")]
    UnknownVersion(u8),
}

/// Single capability binding a witness version to an activation height and safety policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WitnessCapability {
    /// Output descriptor witness version (`0` = ML-DSA-65, `1` = ML-DSA-87, `2` = SLH-DSA-256s,
    /// `3` = Timelocked Recovery Vault, `4` = Reserved Opt-In Shielded Pool).
    pub witness_version: u8,
    /// Human-readable canonical label.
    pub name: String,
    /// Block height at which consensus rules activate (`0` = from genesis).
    pub activation_height: u64,
    /// Fail-closed gate: must be `true` for consensus admission.
    pub enabled: bool,
    /// Maximum witness bytes permitted per input for this tier.
    pub max_witness_bytes: usize,
}

/// Complete, digest-pinned consensus capability manifest for a Supernova network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusCapabilityManifest {
    pub network: NetworkProfile,
    /// Pinned genesis block hash (`[0u8; 32]` prior to mainnet genesis ceremony freeze).
    pub genesis_hash: [u8; 32],
    /// Whether weighted `header_mmr_root` light-client commitments are active.
    pub header_mmr_activation_height: Option<u64>,
    /// Ordered witness-program capabilities.
    pub capabilities: Vec<WitnessCapability>,
}

impl ConsensusCapabilityManifest {
    /// Canonical capability manifest for Supernova Mainnet.
    ///
    /// - `v0` (ML-DSA-65), `v1` (ML-DSA-87 default), `v2` (SLH-DSA-256s Cold Vault),
    ///   `v3` (Timelocked Recovery Vault), and `v4` (Consensus SHA-256 HTLC for trustless
    ///   BTC-to-SNV atomic swaps) are active from genesis Block `#0`.
    /// - `v5` (Opt-In PQ Shielded Pool + Proof of Disclosure) is **fail-closed (`enabled = false`)**
    ///   until its independent ZK audit and soft-fork activation height are locked.
    pub fn mainnet(genesis_hash: [u8; 32]) -> Self {
        Self {
            network: NetworkProfile::Mainnet,
            genesis_hash,
            header_mmr_activation_height: Some(0),
            capabilities: Self::canonical_witness_tiers(),
        }
    }

    /// Canonical capability manifest for Supernova Public Testnet.
    pub fn testnet(genesis_hash: [u8; 32]) -> Self {
        Self {
            network: NetworkProfile::Testnet,
            genesis_hash,
            header_mmr_activation_height: Some(0),
            capabilities: Self::canonical_witness_tiers(),
        }
    }

    /// Canonical capability manifest for local Regtest / CI testing.
    pub fn regtest(genesis_hash: [u8; 32]) -> Self {
        Self {
            network: NetworkProfile::Regtest,
            genesis_hash,
            header_mmr_activation_height: Some(0),
            capabilities: Self::canonical_witness_tiers(),
        }
    }

    fn canonical_witness_tiers() -> Vec<WitnessCapability> {
        vec![
            WitnessCapability {
                witness_version: 0,
                name: "v0_mldsa65".to_string(),
                activation_height: 0,
                enabled: true,
                max_witness_bytes: 8_192,
            },
            WitnessCapability {
                witness_version: 1,
                name: "v1_mldsa87_default".to_string(),
                activation_height: 0,
                enabled: true,
                max_witness_bytes: 10_240,
            },
            WitnessCapability {
                witness_version: 2,
                name: "v2_slhdsa256s_cold_vault".to_string(),
                activation_height: 0,
                enabled: true,
                max_witness_bytes: 65_536,
            },
            WitnessCapability {
                witness_version: 3,
                name: "v3_timelocked_recovery_vault".to_string(),
                activation_height: 0,
                enabled: true,
                max_witness_bytes: 65_536,
            },
            WitnessCapability {
                witness_version: 4,
                name: "v4_sha256_htlc".to_string(),
                activation_height: 0,
                enabled: true,
                max_witness_bytes: 65_536,
            },
            // Phase 1 opt-in shielded privacy tier — explicitly fail-closed until audited soft-fork
            WitnessCapability {
                witness_version: 5,
                name: "v5_pq_shielded_pool_reserved".to_string(),
                activation_height: u64::MAX,
                enabled: false,
                max_witness_bytes: 0,
            },
        ]
    }

    /// Check whether `witness_version` is authorized and active at `current_height`.
    pub fn check_witness_version(
        &self,
        witness_version: u8,
        current_height: u64,
    ) -> Result<&WitnessCapability, CapabilityError> {
        let cap = self
            .capabilities
            .iter()
            .find(|c| c.witness_version == witness_version)
            .ok_or(CapabilityError::UnknownVersion(witness_version))?;

        if !cap.enabled {
            return Err(CapabilityError::VersionDisabled {
                version: witness_version,
                network: self.network.id_str().to_string(),
            });
        }

        if current_height < cap.activation_height {
            return Err(CapabilityError::NotYetActive {
                version: witness_version,
                activation_height: cap.activation_height,
                current_height,
            });
        }

        Ok(cap)
    }

    /// Check whether weighted `header_mmr_root` commitments are active at `height`.
    pub fn is_header_mmr_active(&self, height: u64) -> bool {
        self.header_mmr_activation_height
            .map(|act| height >= act)
            .unwrap_or(false)
    }

    /// Compute the deterministic 32-byte SHA3-512 capability manifest digest.
    /// Peers and operators can compare this single digest to verify exact rule parity.
    pub fn manifest_digest(&self) -> [u8; 32] {
        let mut h = DomainHasher::new(DomainTag::CapabilityManifest);
        h.update_part(self.network.id_str().as_bytes())
            .update_part(&self.genesis_hash);
        match self.header_mmr_activation_height {
            Some(act) => {
                h.update_bool(true).update_u64(act);
            }
            None => {
                h.update_bool(false);
            }
        }
        h.update_u64(self.capabilities.len() as u64);
        for cap in &self.capabilities {
            h.update_u8(cap.witness_version)
                .update_part(cap.name.as_bytes())
                .update_u64(cap.activation_height)
                .update_bool(cap.enabled)
                .update_u64(cap.max_witness_bytes as u64);
        }
        h.finalize_32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mainnet_enables_v0_to_v4_and_fails_closed_on_v5() {
        let manifest = ConsensusCapabilityManifest::mainnet([0x11; 32]);
        for v in 0..=4u8 {
            assert!(manifest.check_witness_version(v, 0).is_ok());
        }
        assert!(matches!(
            manifest.check_witness_version(5, 1_000_000),
            Err(CapabilityError::VersionDisabled { version: 5, .. })
        ));
        assert!(matches!(
            manifest.check_witness_version(9, 0),
            Err(CapabilityError::UnknownVersion(9))
        ));
    }

    #[test]
    fn manifest_digest_changes_on_any_rule_or_network_change() {
        let m1 = ConsensusCapabilityManifest::mainnet([0x11; 32]);
        let m2 = ConsensusCapabilityManifest::testnet([0x11; 32]);
        let mut m3 = m1.clone();
        m3.capabilities[5].enabled = true;

        assert_ne!(m1.manifest_digest(), m2.manifest_digest());
        assert_ne!(m1.manifest_digest(), m3.manifest_digest());
    }
}
