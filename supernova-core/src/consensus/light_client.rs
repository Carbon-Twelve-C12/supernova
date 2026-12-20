//! Variable-Difficulty FlyClient Light Client & SPV Transaction Verifier.
//!
//! Built directly on Supernova's weighted [`HeaderMmr`] (committing to exact
//! cumulative PoW work in every internal MMR node), enabling mobile, browser,
//! and cross-chain bridge clients to verify the heaviest SHA3-512 chain tip
//! in kilobytes without constant-difficulty assumptions or trusting an RPC node.
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use crate::consensus::capabilities::ConsensusCapabilityManifest;
use crate::consensus::chainwork::work_from_target;
use crate::consensus::header_mmr::{HeaderMmr, HeaderMmrError, HeaderMmrLeaf, HeaderMmrProof};
use crate::hash::Hash256;
use crate::types::block::BlockHeader;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Errors returned during FlyClient proof construction or verification.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LightClientError {
    #[error("Insufficient chain length ({actual}) for trailing confirmations ({required})")]
    ChainTooShort { actual: usize, required: usize },
    #[error("Sample count {actual} outside allowed bounds [{min}, {max}]")]
    InvalidSampleCount { actual: usize, min: usize, max: usize },
    #[error("Trusted checkpoint mismatch at height {height}")]
    CheckpointMismatch { height: u64 },
    #[error("Trailing header linkage invalid at height {height}")]
    BrokenHeaderLinkage { height: u64 },
    #[error("Block header at height {height} failed SHA3-512 proof-of-work target check")]
    InvalidProofOfWork { height: u64 },
    #[error("Sampled header hash or height mismatch at height {height}")]
    SampleHeaderMismatch { height: u64 },
    #[error("Deterministic FlyClient sample heights do not match proof samples")]
    SampleScheduleMismatch,
    #[error("Header MMR verification failed: {0}")]
    Mmr(#[from] HeaderMmrError),
    #[error("Merkle transaction inclusion proof failed")]
    InvalidMerkleProof,
    #[error("Capability manifest digest mismatch")]
    ManifestDigestMismatch,
}

/// Anchored genesis or checkpoint state trusted by a light client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedCheckpoint {
    /// Block height of the trusted anchor (`0` for genesis).
    pub height: u64,
    /// Canonical 32-byte SHA3-512 header hash at `height`.
    pub block_hash: Hash256,
    /// Expected weighted Header MMR root at `height`.
    pub mmr_root: [u8; 32],
    /// Cumulative PoW weight up to and including `height`.
    pub cumulative_work: u128,
    /// Pinned consensus capability manifest digest for this network.
    pub manifest_digest: [u8; 32],
}

/// Verification policy bounds for FlyClient proofs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlyClientConfig {
    /// Minimum trailing confirmation headers included verbatim at the chain tip (`k`).
    pub min_trailing_confirmations: usize,
    /// Minimum Fiat-Shamir historical samples required.
    pub min_samples: usize,
    /// Maximum Fiat-Shamir historical samples accepted (DoS guard).
    pub max_samples: usize,
    /// Enforce real SHA3-512 `meets_target()` PoW check on every trailing & sampled header.
    pub enforce_pow_targets: bool,
}

impl Default for FlyClientConfig {
    fn default() -> Self {
        Self {
            min_trailing_confirmations: 6,
            min_samples: 8,
            max_samples: 64,
            enforce_pow_targets: true,
        }
    }
}

/// One Fiat-Shamir–sampled historical block header paired with its weighted MMR proof.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlyClientSample {
    pub header: BlockHeader,
    pub mmr_proof: HeaderMmrProof,
}

/// Succinct variable-difficulty FlyClient proof authenticating the chain tip against a checkpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlyClientProof {
    /// Network capability manifest digest bound to this chain.
    pub manifest_digest: [u8; 32],
    /// Weighted MMR root covering all blocks `0..=tip_header.height`.
    pub tip_mmr_root: [u8; 32],
    /// Exact total cumulative PoW work committed by `tip_mmr_root`.
    pub tip_total_work: u128,
    /// Anchored checkpoint inclusion proof inside `tip_mmr_root`.
    pub checkpoint_proof: HeaderMmrProof,
    /// Last `k` consecutive headers ending at the chain tip (ascending height order).
    pub trailing_headers: Vec<BlockHeader>,
    /// Weighted MMR inclusion proof for the tip header itself.
    pub tip_proof: HeaderMmrProof,
    /// Variable-difficulty Fiat-Shamir–sampled historical headers + weighted MMR proofs.
    pub samples: Vec<FlyClientSample>,
}

/// Convert a block header's compact `bits` target into a strictly positive `u128` PoW weight.
pub fn header_work_u128(header: &BlockHeader) -> u128 {
    let target_le = header.target();
    let Some(work) = work_from_target(&target_le) else {
        return 1;
    };
    let mut bytes = [0u8; 32];
    work.to_big_endian(&mut bytes);
    // Saturate to u128::MAX if upper 128 bits are non-zero; floor at 1 so every valid block contributes work.
    let upper_non_zero = bytes[..16].iter().any(|&b| b != 0);
    if upper_non_zero {
        u128::MAX
    } else {
        let mut lo = [0u8; 16];
        lo.copy_from_slice(&bytes[16..32]);
        u128::from_be_bytes(lo).max(1)
    }
}

/// Prover helper that builds a [`FlyClientProof`] from a full node's header chain and [`HeaderMmr`].
pub struct FlyClientProver;

impl FlyClientProver {
    /// Build a complete variable-difficulty FlyClient proof from `headers` (`0..=tip`)
    /// anchored at `checkpoint_height`.
    pub fn build_proof(
        headers: &[BlockHeader],
        mmr: &HeaderMmr,
        manifest: &ConsensusCapabilityManifest,
        checkpoint_height: u64,
        trailing_confirmations: usize,
        sample_count: usize,
    ) -> Result<FlyClientProof, LightClientError> {
        let required_len = trailing_confirmations.max(1);
        if headers.len() < required_len || mmr.leaf_count() as usize != headers.len() {
            return Err(LightClientError::ChainTooShort {
                actual: headers.len(),
                required: required_len,
            });
        }
        if checkpoint_height >= mmr.leaf_count() {
            return Err(LightClientError::CheckpointMismatch {
                height: checkpoint_height,
            });
        }

        let tip_height = mmr.leaf_count().saturating_sub(1);
        let tip_mmr_root = mmr.root();
        let tip_total_work = mmr.total_work();
        let checkpoint_proof = mmr.generate_proof(checkpoint_height)?;
        let tip_proof = mmr.generate_proof(tip_height)?;

        let trailing_start = headers.len().saturating_sub(required_len);
        let trailing_headers = headers[trailing_start..].to_vec();

        let sample_heights = mmr.sample_weighted_heights(sample_count);
        let mut samples = Vec::with_capacity(sample_heights.len());
        for h in sample_heights {
            let header = headers
                .get(h as usize)
                .cloned()
                .ok_or(LightClientError::SampleHeaderMismatch { height: h })?;
            let mmr_proof = mmr.generate_proof(h)?;
            samples.push(FlyClientSample { header, mmr_proof });
        }

        Ok(FlyClientProof {
            manifest_digest: manifest.manifest_digest(),
            tip_mmr_root,
            tip_total_work,
            checkpoint_proof,
            trailing_headers,
            tip_proof,
            samples,
        })
    }
}

/// Stateless light-client verifier for [`FlyClientProof`] and SPV transaction inclusion.
pub struct FlyClientVerifier {
    checkpoint: TrustedCheckpoint,
    config: FlyClientConfig,
}

impl FlyClientVerifier {
    /// Create a new verifier anchored at `checkpoint` with policy `config`.
    pub fn new(checkpoint: TrustedCheckpoint, config: FlyClientConfig) -> Self {
        Self { checkpoint, config }
    }

    /// Verify a [`FlyClientProof`] and return the authenticated tip [`BlockHeader`] and total work.
    pub fn verify_proof(&self, proof: &FlyClientProof) -> Result<(BlockHeader, u128), LightClientError> {
        // 1. Bind network consensus capability manifest digest
        if proof.manifest_digest != self.checkpoint.manifest_digest {
            return Err(LightClientError::ManifestDigestMismatch);
        }

        // 2. Check trailing confirmation length and sample count bounds
        if proof.trailing_headers.len() < self.config.min_trailing_confirmations {
            return Err(LightClientError::ChainTooShort {
                actual: proof.trailing_headers.len(),
                required: self.config.min_trailing_confirmations,
            });
        }
        if proof.samples.len() < self.config.min_samples
            || proof.samples.len() > self.config.max_samples
        {
            return Err(LightClientError::InvalidSampleCount {
                actual: proof.samples.len(),
                min: self.config.min_samples,
                max: self.config.max_samples,
            });
        }

        // 3. Verify trusted checkpoint anchor exists inside `tip_mmr_root`
        if proof.checkpoint_proof.leaf.height != self.checkpoint.height
            || proof.checkpoint_proof.leaf.block_hash != self.checkpoint.block_hash
        {
            return Err(LightClientError::CheckpointMismatch {
                height: self.checkpoint.height,
            });
        }
        HeaderMmr::verify_proof(
            &proof.checkpoint_proof,
            &proof.tip_mmr_root,
            Some(proof.tip_total_work),
        )?;

        if proof.tip_total_work < self.checkpoint.cumulative_work {
            return Err(LightClientError::CheckpointMismatch {
                height: self.checkpoint.height,
            });
        }

        // 4. Verify trailing headers form a valid linked PoW chain ending at the tip
        for (idx, hdr) in proof.trailing_headers.iter().enumerate() {
            if self.config.enforce_pow_targets && !hdr.meets_target() {
                return Err(LightClientError::InvalidProofOfWork { height: hdr.height });
            }
            if idx > 0 {
                let prev = &proof.trailing_headers[idx - 1];
                if hdr.height != prev.height.saturating_add(1)
                    || hdr.prev_block_hash != prev.hash()
                {
                    return Err(LightClientError::BrokenHeaderLinkage { height: hdr.height });
                }
            }
        }

        let tip_header = proof
            .trailing_headers
            .last()
            .cloned()
            .ok_or(LightClientError::ChainTooShort {
                actual: 0,
                required: self.config.min_trailing_confirmations,
            })?;

        // 5. Verify tip header is the final leaf of `tip_mmr_root`
        let expected_tip_leaf = HeaderMmrLeaf {
            height: tip_header.height,
            block_hash: tip_header.hash(),
            block_work: header_work_u128(&tip_header),
        };
        if proof.tip_proof.leaf != expected_tip_leaf
            || proof.tip_proof.leaf_count != tip_header.height.saturating_add(1)
        {
            return Err(LightClientError::SampleHeaderMismatch {
                height: tip_header.height,
            });
        }
        HeaderMmr::verify_proof(
            &proof.tip_proof,
            &proof.tip_mmr_root,
            Some(proof.tip_total_work),
        )?;

        // 6. Verify every Fiat-Shamir–sampled historical header:
        //    (a) PoW target, (b) leaf hash & work, (c) weighted MMR inclusion & position,
        //    (d) exact Fiat-Shamir work-offset schedule (`prefix_work <= target_work < end_work`).
        for (sample_idx, sample) in proof.samples.iter().enumerate() {
            if self.config.enforce_pow_targets && !sample.header.meets_target() {
                return Err(LightClientError::InvalidProofOfWork {
                    height: sample.header.height,
                });
            }
            let expected_leaf = HeaderMmrLeaf {
                height: sample.header.height,
                block_hash: sample.header.hash(),
                block_work: header_work_u128(&sample.header),
            };
            if sample.mmr_proof.leaf != expected_leaf
                || sample.mmr_proof.leaf_count != proof.tip_proof.leaf_count
            {
                return Err(LightClientError::SampleHeaderMismatch {
                    height: sample.header.height,
                });
            }
            HeaderMmr::verify_proof(
                &sample.mmr_proof,
                &proof.tip_mmr_root,
                Some(proof.tip_total_work),
            )?;

            // Enforce the exact variable-difficulty Fiat-Shamir work-offset schedule
            // so a prover cannot cherry-pick arbitrary valid blocks in place of sampled slots.
            let target_work =
                HeaderMmr::sample_target_work(&proof.tip_mmr_root, proof.tip_total_work, sample_idx)
                    .ok_or(LightClientError::SampleScheduleMismatch)?;
            let prefix_work = HeaderMmr::prefix_work_before_leaf(&sample.mmr_proof)?;
            let end_work = prefix_work
                .checked_add(sample.mmr_proof.leaf.block_work)
                .ok_or(LightClientError::SampleScheduleMismatch)?;
            if target_work < prefix_work || target_work >= end_work {
                return Err(LightClientError::SampleScheduleMismatch);
            }
        }

        Ok((tip_header, proof.tip_total_work))
    }
}

/// One step in a transaction SPV Merkle inclusion branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxMerkleStep {
    pub sibling: Hash256,
    pub sibling_is_right: bool,
}

/// Verify that `txid` is included in a Supernova block's consensus `merkle_root`.
///
/// Matches `crate::util::merkle::MerkleTree` bit-for-bit:
/// 1. Leaf hash = `SHA-256(txid)`
/// 2. Each internal step = `SHA-256(left || right)`
pub fn verify_tx_merkle_inclusion(
    txid: Hash256,
    merkle_root: Hash256,
    branch: &[TxMerkleStep],
) -> Result<(), LightClientError> {
    let mut current = [0u8; 32];
    let mut leaf_hasher = Sha256::new();
    leaf_hasher.update(txid);
    current.copy_from_slice(&leaf_hasher.finalize());

    for step in branch {
        let mut h = Sha256::new();
        if step.sibling_is_right {
            h.update(current);
            h.update(step.sibling);
        } else {
            h.update(step.sibling);
            h.update(current);
        }
        let digest = h.finalize();
        current.copy_from_slice(&digest[..32]);
    }
    if current == merkle_root {
        Ok(())
    } else {
        Err(LightClientError::InvalidMerkleProof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mine_easy_chain(count: u64) -> (Vec<BlockHeader>, HeaderMmr) {
        // Very easy regtest/unit-test target (`0x207fffff`) so real SHA3-512 PoW mines in microseconds.
        const EASY_BITS: u32 = 0x207f_ffff;
        let mut headers = Vec::with_capacity(count as usize);
        let mut mmr = HeaderMmr::new();
        let mut prev_hash = [0u8; 32];

        for h in 0..count {
            let mut merkle = [0u8; 32];
            merkle[..8].copy_from_slice(&h.to_le_bytes());
            let mut hdr = BlockHeader::new_with_height(
                1,
                prev_hash,
                merkle,
                1_700_000_000 + h * 150,
                EASY_BITS,
                0,
                h,
            );
            while !hdr.meets_target() {
                hdr.nonce = hdr.nonce.wrapping_add(1);
            }
            let hash = hdr.hash();
            let work = header_work_u128(&hdr);
            mmr.append(HeaderMmrLeaf {
                height: h,
                block_hash: hash,
                block_work: work,
            })
            .expect("append mmr");
            prev_hash = hash;
            headers.push(hdr);
        }

        (headers, mmr)
    }

    #[test]
    fn flyclient_verifies_real_sha3_512_chain_and_rejects_forgery() {
        let (headers, mmr) = mine_easy_chain(24);
        let genesis = &headers[0];
        let manifest = ConsensusCapabilityManifest::testnet(genesis.hash());

        let mut genesis_mmr = HeaderMmr::new();
        genesis_mmr
            .append(HeaderMmrLeaf {
                height: 0,
                block_hash: genesis.hash(),
                block_work: header_work_u128(genesis),
            })
            .expect("genesis mmr");

        let checkpoint = TrustedCheckpoint {
            height: 0,
            block_hash: genesis.hash(),
            mmr_root: genesis_mmr.root(),
            cumulative_work: genesis_mmr.total_work(),
            manifest_digest: manifest.manifest_digest(),
        };

        let proof = FlyClientProver::build_proof(&headers, &mmr, &manifest, 0, 6, 10)
            .expect("build proof");
        let verifier = FlyClientVerifier::new(checkpoint, FlyClientConfig::default());
        let (verified_tip, total_work) = verifier.verify_proof(&proof).expect("valid proof passes");
        assert_eq!(verified_tip.height, 23);
        assert_eq!(total_work, mmr.total_work());

        // Forging cumulative work must fail
        let mut forged_work = proof.clone();
        forged_work.tip_total_work += 1;
        assert!(verifier.verify_proof(&forged_work).is_err());

        // Tampering with a sampled header nonce (breaking PoW + hash) must fail
        let mut forged_sample = proof.clone();
        forged_sample.samples[0].header.nonce =
            forged_sample.samples[0].header.nonce.wrapping_add(1);
        assert!(verifier.verify_proof(&forged_sample).is_err());

        // Cherry-picking a valid non-scheduled sample (swapping sample 0 with genesis)
        // MUST fail Fiat-Shamir schedule verification!
        let mut cherry_picked = proof.clone();
        if cherry_picked.samples[0].header.height != 0 {
            cherry_picked.samples[0] = FlyClientSample {
                header: headers[0].clone(),
                mmr_proof: mmr.generate_proof(0).expect("proof 0"),
            };
        } else {
            cherry_picked.samples[0] = FlyClientSample {
                header: headers[1].clone(),
                mmr_proof: mmr.generate_proof(1).expect("proof 1"),
            };
        }
        assert!(matches!(
            verifier.verify_proof(&cherry_picked),
            Err(LightClientError::SampleScheduleMismatch)
        ));

        // Manifest mismatch (wrong network) must fail
        let mut wrong_manifest = proof;
        wrong_manifest.manifest_digest[0] ^= 0xFF;
        assert!(matches!(
            verifier.verify_proof(&wrong_manifest),
            Err(LightClientError::ManifestDigestMismatch)
        ));
    }

    #[test]
    fn spv_merkle_inclusion_accepts_valid_and_rejects_tampered() {
        use crate::util::merkle::MerkleTree;

        let tx0 = [0x11u8; 32];
        let tx1 = [0x22u8; 32];
        let tx2 = [0x33u8; 32];
        let tx3 = [0x44u8; 32];
        let tree = MerkleTree::new(&[tx0, tx1, tx2, tx3]);
        let proof = tree.create_proof(1).expect("merkle proof for tx1");
        let branch: Vec<TxMerkleStep> = proof
            .lemma
            .iter()
            .zip(proof.path_indices.iter())
            .map(|(sib, &idx)| TxMerkleStep {
                sibling: *sib,
                sibling_is_right: idx == 0,
            })
            .collect();

        assert!(verify_tx_merkle_inclusion(tx1, tree.root_hash(), &branch).is_ok());

        let mut bad_tx = tx1;
        bad_tx[0] ^= 1;
        assert!(verify_tx_merkle_inclusion(bad_tx, tree.root_hash(), &branch).is_err());
    }
}
