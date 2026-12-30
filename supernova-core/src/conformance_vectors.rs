//! Deterministic Cross-Language Wire Conformance Vector Generator.
//!
//! Produces canonical JSON test vectors across Supernova's protocol boundaries:
//! - Monetary emission schedule (50 NOVA initial, 420k halving, 42M cap, 0% tax)
//! - Length-prefixed [`DomainHasher`] anti-aliasing digests
//! - Versioned output descriptors (`v0` ML-DSA-65, `v1` ML-DSA-87, `v2` SLH-DSA-256s,
//!   `v3` Timelocked Recovery Vault `[0x03][0x24][delay_le][commitment]`)
//! - Variable-difficulty [`HeaderMmr`] root, cumulative work, and FlyClient sample schedule
//! - Fail-closed [`ConsensusCapabilityManifest`] digests (Mainnet & Testnet)
//!
//! These vectors allow `supernova-indexer` (TypeScript), `@supernova/mcp-server`,
//! `supernova-web`, and third-party light clients / wallets to verify bit-for-bit
//! protocol parity in CI.
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use crate::consensus::capabilities::ConsensusCapabilityManifest;
use crate::consensus::header_mmr::{HeaderMmr, HeaderMmrLeaf};
use crate::crypto::domain_hash::{DomainHasher, DomainTag};
use crate::governance::TREASURY_ALLOCATION_PERCENT;
use crate::types::units::{block_subsidy, NOVAS_PER_NOVA};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmissionVector {
    pub height: u64,
    pub subsidy_satoshis: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainHashVector {
    pub tag: String,
    pub parts_utf8: Vec<String>,
    pub digest_32_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorVector {
    pub version: u8,
    pub label: String,
    pub delay_blocks: Option<u32>,
    pub script_pubkey_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderMmrVector {
    pub leaf_count: u64,
    pub total_work: String,
    pub mmr_root_hex: String,
    pub flyclient_sample_heights: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityVector {
    pub network: String,
    pub genesis_hash_hex: String,
    pub manifest_digest_hex: String,
    pub active_versions: Vec<u8>,
    pub disabled_versions: Vec<u8>,
}

/// Complete cross-language conformance suite exported to `specs/conformance_vectors.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConformanceVectorSuite {
    pub schema_version: u32,
    pub protocol: String,
    pub novas_per_nova: u64,
    pub treasury_allocation_percent: u64,
    pub emission_vectors: Vec<EmissionVector>,
    pub domain_hash_vectors: Vec<DomainHashVector>,
    pub descriptor_vectors: Vec<DescriptorVector>,
    pub header_mmr_vector: HeaderMmrVector,
    pub capability_vectors: Vec<CapabilityVector>,
}

impl ConformanceVectorSuite {
    /// Deterministically compute the full canonical conformance vector suite.
    pub fn generate() -> Self {
        // 1. Monetary emission schedule across genesis and halving boundaries
        let heights = [0u64, 1, 419_999, 420_000, 840_000, 1_260_000, 2_100_000];
        let emission_vectors: Vec<EmissionVector> = heights
            .iter()
            .map(|&height| EmissionVector {
                height,
                subsidy_satoshis: block_subsidy(height),
            })
            .collect();

        // 2. DomainHasher anti-aliasing & cross-domain vectors
        let mut h_ab_c = DomainHasher::new(DomainTag::TxSighash);
        h_ab_c.update_part(b"ab").update_part(b"c");
        let mut h_a_bc = DomainHasher::new(DomainTag::TxSighash);
        h_a_bc.update_part(b"a").update_part(b"bc");
        let mut h_vault = DomainHasher::new(DomainTag::VaultV3Commitment);
        h_vault.update_part(b"hot-key-hash").update_part(b"recovery-key-hash");
        let mut h_htlc = DomainHasher::new(DomainTag::HtlcV4Commitment);
        h_htlc
            .update_part(b"sha256-hashlock")
            .update_part(b"claim-key-hash")
            .update_part(b"refund-key-hash");

        let domain_hash_vectors = vec![
            DomainHashVector {
                tag: "TxSighash".to_string(),
                parts_utf8: vec!["ab".to_string(), "c".to_string()],
                digest_32_hex: hex::encode(h_ab_c.finalize_32()),
            },
            DomainHashVector {
                tag: "TxSighash".to_string(),
                parts_utf8: vec!["a".to_string(), "bc".to_string()],
                digest_32_hex: hex::encode(h_a_bc.finalize_32()),
            },
            DomainHashVector {
                tag: "VaultV3Commitment".to_string(),
                parts_utf8: vec!["hot-key-hash".to_string(), "recovery-key-hash".to_string()],
                digest_32_hex: hex::encode(h_vault.finalize_32()),
            },
            DomainHashVector {
                tag: "HtlcV4Commitment".to_string(),
                parts_utf8: vec![
                    "sha256-hashlock".to_string(),
                    "claim-key-hash".to_string(),
                    "refund-key-hash".to_string(),
                ],
                digest_32_hex: hex::encode(h_htlc.finalize_32()),
            },
        ];

        // 3. Versioned Output Descriptor wire format vectors (v0–v4)
        let hash_fill = "11".repeat(32);
        let delay: u32 = 576; // ~24h at 150s blocks
        let delay_hex = hex::encode(delay.to_le_bytes());
        let htlc_delay: u32 = 144; // ~6h at 150s blocks
        let htlc_delay_hex = hex::encode(htlc_delay.to_le_bytes());
        let commit_fill = "ab".repeat(32);
        let descriptor_vectors = vec![
            DescriptorVector {
                version: 0,
                label: "v0_mldsa65".to_string(),
                delay_blocks: None,
                script_pubkey_hex: format!("0020{hash_fill}"),
            },
            DescriptorVector {
                version: 1,
                label: "v1_mldsa87".to_string(),
                delay_blocks: None,
                script_pubkey_hex: format!("0120{hash_fill}"),
            },
            DescriptorVector {
                version: 2,
                label: "v2_slhdsa256s_vault".to_string(),
                delay_blocks: None,
                script_pubkey_hex: format!("0220{hash_fill}"),
            },
            DescriptorVector {
                version: 3,
                label: "v3_recovery_vault".to_string(),
                delay_blocks: Some(delay),
                script_pubkey_hex: format!("0324{delay_hex}{commit_fill}"),
            },
            DescriptorVector {
                version: 4,
                label: "v4_sha256_htlc".to_string(),
                delay_blocks: Some(htlc_delay),
                script_pubkey_hex: format!("0424{htlc_delay_hex}{commit_fill}"),
            },
        ];

        // 4. Deterministic 16-block variable-difficulty Header MMR vector
        let mut mmr = HeaderMmr::new();
        for h in 0..16u64 {
            let mut block_hash = [0u8; 32];
            block_hash[..8].copy_from_slice(&h.to_le_bytes());
            block_hash[24..32].copy_from_slice(&(0x5A5Au64 ^ h).to_le_bytes());
            let block_work = 1_000u128.saturating_add((h as u128).saturating_mul(250));
            let _ = mmr.append(HeaderMmrLeaf {
                height: h,
                block_hash,
                block_work,
            });
        }
        let header_mmr_vector = HeaderMmrVector {
            leaf_count: mmr.leaf_count(),
            total_work: mmr.total_work().to_string(),
            mmr_root_hex: hex::encode(mmr.root()),
            flyclient_sample_heights: mmr.sample_weighted_heights(8),
        };

        // 5. Consensus capability manifest digests (Mainnet & Testnet)
        let mainnet_genesis = [0x01u8; 32];
        let testnet_genesis = [0x02u8; 32];
        let main_manifest = ConsensusCapabilityManifest::mainnet(mainnet_genesis);
        let test_manifest = ConsensusCapabilityManifest::testnet(testnet_genesis);

        let to_cap_vec = |m: &ConsensusCapabilityManifest| CapabilityVector {
            network: m.network.id_str().to_string(),
            genesis_hash_hex: hex::encode(m.genesis_hash),
            manifest_digest_hex: hex::encode(m.manifest_digest()),
            active_versions: m
                .capabilities
                .iter()
                .filter(|c| c.enabled)
                .map(|c| c.witness_version)
                .collect(),
            disabled_versions: m
                .capabilities
                .iter()
                .filter(|c| !c.enabled)
                .map(|c| c.witness_version)
                .collect(),
        };

        Self {
            schema_version: 1,
            protocol: "supernova-l1-pqc".to_string(),
            novas_per_nova: NOVAS_PER_NOVA,
            treasury_allocation_percent: TREASURY_ALLOCATION_PERCENT,
            emission_vectors,
            domain_hash_vectors,
            descriptor_vectors,
            header_mmr_vector,
            capability_vectors: vec![to_cap_vec(&main_manifest), to_cap_vec(&test_manifest)],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conformance_vectors_are_deterministic_and_match_invariants() {
        let v1 = ConformanceVectorSuite::generate();
        let v2 = ConformanceVectorSuite::generate();
        assert_eq!(v1, v2);
        assert_eq!(v1.treasury_allocation_percent, 0);
        assert_eq!(v1.novas_per_nova, 100_000_000);
        assert_eq!(v1.emission_vectors[0].subsidy_satoshis, 0);
        assert_eq!(v1.emission_vectors[1].subsidy_satoshis, 5_000_000_000);
        assert_eq!(v1.emission_vectors[3].subsidy_satoshis, 2_500_000_000);
        // Anti-aliasing digests MUST differ
        assert_ne!(
            v1.domain_hash_vectors[0].digest_32_hex,
            v1.domain_hash_vectors[1].digest_32_hex
        );
        // v0–v4 active, v5 reserved disabled in both mainnet and testnet manifests
        for cap in &v1.capability_vectors {
            assert_eq!(cap.active_versions, vec![0, 1, 2, 3, 4]);
            assert_eq!(cap.disabled_versions, vec![5]);
        }
        // To renew the file, write what this prints with `--nocapture`.
        let json = serde_json::to_string_pretty(&v1).expect("serialize vectors");
        println!("CONFORMANCE_VECTORS_JSON_BEGIN\n{json}\nCONFORMANCE_VECTORS_JSON_END");
        // Other implementations test themselves against the file, so it has to match the code.
        let published = include_str!("../../specs/conformance_vectors.json");
        assert_eq!(json, published.trim_end());
    }
}
