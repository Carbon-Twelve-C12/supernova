//! Weighted Header Merkle Mountain Range (MMR) for Variable-Difficulty FlyClient Light Clients.
//!
//! Every appended block header produces a weighted MMR leaf committing to:
//!   `(height, block_hash, block_work)`
//! Internal nodes commit to both child hashes AND the exact sum of their PoW weights
//! (`left_work + right_work`), enabling true **variable-difficulty FlyClient** sampling
//! proofs from mainnet genesis Block `#0` without constant-difficulty assumptions.
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use crate::crypto::domain_hash::{DomainHasher, DomainTag};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by Header MMR operations and inclusion proof verification.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HeaderMmrError {
    #[error("Expected sequential height {expected}, got {actual}")]
    NonSequentialHeight { expected: u64, actual: u64 },
    #[error("Cumulative proof-of-work overflow")]
    WorkOverflow,
    #[error("Leaf index {index} out of bounds for MMR with {leaf_count} leaves")]
    LeafOutOfBounds { index: u64, leaf_count: u64 },
    #[error("Rollback target height {target} exceeds current leaf count {leaf_count}")]
    InvalidRollbackTarget { target: u64, leaf_count: u64 },
    #[error("Inclusion proof verification failed: {0}")]
    InvalidProof(String),
}

/// A single block header commitment stored in the MMR leaf layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderMmrLeaf {
    /// Canonical block height (0-indexed from genesis).
    pub height: u64,
    /// Canonical 32-byte SHA3-512 block header hash.
    pub block_hash: [u8; 32],
    /// Proof-of-Work weight contributed by this block (`>= 1` on PoW blocks).
    pub block_work: u128,
}

impl HeaderMmrLeaf {
    /// Compute the domain-separated 32-byte leaf digest.
    pub fn digest(&self) -> [u8; 32] {
        let mut h = DomainHasher::new(DomainTag::HeaderMmrLeaf);
        h.update_u64(self.height)
            .update_part(&self.block_hash)
            .update_u128(self.block_work);
        h.finalize_32()
    }
}

/// An internal or peak weighted MMR node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeightedMmrNode {
    /// Subtree hash digest.
    pub hash: [u8; 32],
    /// Sum of `block_work` across all leaves under this subtree.
    pub total_work: u128,
    /// Height of this subtree (`0` for leaves).
    pub tree_height: u8,
}

impl WeightedMmrNode {
    fn from_leaf(leaf: &HeaderMmrLeaf) -> Self {
        Self {
            hash: leaf.digest(),
            total_work: leaf.block_work,
            tree_height: 0,
        }
    }

    fn merge(left: &Self, right: &Self) -> Result<Self, HeaderMmrError> {
        let total_work = left
            .total_work
            .checked_add(right.total_work)
            .ok_or(HeaderMmrError::WorkOverflow)?;
        let tree_height = left
            .tree_height
            .checked_add(1)
            .ok_or_else(|| HeaderMmrError::InvalidProof("Tree height overflow".to_string()))?;

        let mut h = DomainHasher::new(DomainTag::HeaderMmrNode);
        h.update_u8(tree_height)
            .update_part(&left.hash)
            .update_u128(left.total_work)
            .update_part(&right.hash)
            .update_u128(right.total_work);

        Ok(Self {
            hash: h.finalize_32(),
            total_work,
            tree_height,
        })
    }
}

/// One sibling step along a Merkle path inside a single MMR mountain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MmrProofStep {
    /// Sibling subtree hash.
    pub sibling_hash: [u8; 32],
    /// Sibling subtree total work.
    pub sibling_work: u128,
    /// True if sibling is on the right of the current node; false if on the left.
    pub sibling_is_right: bool,
}

/// Succinct inclusion proof authenticating a historical block header against an MMR root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderMmrProof {
    /// Total leaves in the MMR when this proof was generated.
    pub leaf_count: u64,
    /// The proven leaf payload.
    pub leaf: HeaderMmrLeaf,
    /// Sibling steps from `leaf` up to its mountain peak.
    pub mountain_path: Vec<MmrProofStep>,
    /// All mountain peaks to the left of the leaf's peak (in descending tree-height order).
    pub left_peaks: Vec<WeightedMmrNode>,
    /// All mountain peaks to the right of the leaf's peak (in descending tree-height order).
    pub right_peaks: Vec<WeightedMmrNode>,
}

/// Append-only Weighted Header Merkle Mountain Range with clean reorg rollback support.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HeaderMmr {
    /// Canonical sequence of leaves (indexed by block height `0..leaf_count`).
    leaves: Vec<HeaderMmrLeaf>,
    /// Current mountain peaks in strictly descending `tree_height` order.
    peaks: Vec<WeightedMmrNode>,
}

impl HeaderMmr {
    /// Create an empty Header MMR.
    pub fn new() -> Self {
        Self {
            leaves: Vec::new(),
            peaks: Vec::new(),
        }
    }

    /// Number of headers committed (`0` when empty; tip height is `leaf_count - 1`).
    pub fn leaf_count(&self) -> u64 {
        self.leaves.len() as u64
    }

    /// Total cumulative PoW weight committed across all leaves.
    pub fn total_work(&self) -> u128 {
        self.peaks
            .iter()
            .fold(0u128, |acc, p| acc.saturating_add(p.total_work))
    }

    /// Current mountain peaks (strictly descending subtree height).
    pub fn peaks(&self) -> &[WeightedMmrNode] {
        &self.peaks
    }

    /// Append the next sequential block header to the MMR.
    pub fn append(&mut self, leaf: HeaderMmrLeaf) -> Result<[u8; 32], HeaderMmrError> {
        let expected = self.leaves.len() as u64;
        if leaf.height != expected {
            return Err(HeaderMmrError::NonSequentialHeight {
                expected,
                actual: leaf.height,
            });
        }

        // Pre-validate total work will not overflow before mutating state.
        let _ = self
            .total_work()
            .checked_add(leaf.block_work)
            .ok_or(HeaderMmrError::WorkOverflow)?;

        let mut candidate = WeightedMmrNode::from_leaf(&leaf);
        let mut next_peaks = self.peaks.clone();
        while let Some(top) = next_peaks.last() {
            if top.tree_height == candidate.tree_height {
                let left = *top;
                next_peaks.pop();
                candidate = WeightedMmrNode::merge(&left, &candidate)?;
            } else {
                break;
            }
        }
        next_peaks.push(candidate);

        self.leaves.push(leaf);
        self.peaks = next_peaks;
        Ok(self.root())
    }

    /// Compute the deterministic 32-byte MMR root by bagging all peaks left-to-right.
    pub fn root(&self) -> [u8; 32] {
        Self::bag_peaks(self.leaf_count(), &self.peaks)
    }

    /// Bag an explicit slice of mountain peaks into a canonical 32-byte MMR root.
    pub fn bag_peaks(leaf_count: u64, peaks: &[WeightedMmrNode]) -> [u8; 32] {
        let mut h = DomainHasher::new(DomainTag::HeaderMmrRoot);
        h.update_u64(leaf_count);
        h.update_u64(peaks.len() as u64);
        for peak in peaks {
            h.update_u8(peak.tree_height)
                .update_part(&peak.hash)
                .update_u128(peak.total_work);
        }
        h.finalize_32()
    }

    /// Roll back the MMR to retain exactly `new_leaf_count` leaves (heights `0..new_leaf_count`).
    /// Used during chain reorganizations so `header_mmr_root` matches the canonical fork cleanly.
    pub fn rollback_to(&mut self, new_leaf_count: u64) -> Result<[u8; 32], HeaderMmrError> {
        let current = self.leaf_count();
        if new_leaf_count > current {
            return Err(HeaderMmrError::InvalidRollbackTarget {
                target: new_leaf_count,
                leaf_count: current,
            });
        }
        if new_leaf_count == current {
            return Ok(self.root());
        }

        let retained = self.leaves[..new_leaf_count as usize].to_vec();
        let mut rebuilt = Self::new();
        for leaf in retained {
            rebuilt.append(leaf)?;
        }
        *self = rebuilt;
        Ok(self.root())
    }

    /// Generate a succinct weighted inclusion proof for the block at `height`.
    pub fn generate_proof(&self, height: u64) -> Result<HeaderMmrProof, HeaderMmrError> {
        let leaf_count = self.leaf_count();
        if height >= leaf_count {
            return Err(HeaderMmrError::LeafOutOfBounds {
                index: height,
                leaf_count,
            });
        }

        // Partition leaves into their exact mountain slices matching `self.peaks`.
        let mut start: usize = 0;
        let mut target_peak_idx: Option<usize> = None;
        let mut target_slice_start: usize = 0;
        let mut target_slice_len: usize = 0;

        for (idx, peak) in self.peaks.iter().enumerate() {
            let size = 1usize
                .checked_shl(u32::from(peak.tree_height))
                .ok_or_else(|| HeaderMmrError::InvalidProof("Mountain size overflow".to_string()))?;
            let end = start.saturating_add(size);
            if (height as usize) >= start && (height as usize) < end {
                target_peak_idx = Some(idx);
                target_slice_start = start;
                target_slice_len = size;
                break;
            }
            start = end;
        }

        let peak_idx = target_peak_idx.ok_or_else(|| {
            HeaderMmrError::InvalidProof("Leaf not covered by any mountain peak".to_string())
        })?;

        let mountain_leaves = &self.leaves[target_slice_start..target_slice_start + target_slice_len];
        let mut level: Vec<WeightedMmrNode> =
            mountain_leaves.iter().map(WeightedMmrNode::from_leaf).collect();
        let mut pos = (height as usize) - target_slice_start;
        let mut mountain_path = Vec::new();

        while level.len() > 1 {
            let is_left = pos % 2 == 0;
            let sibling_idx = if is_left { pos + 1 } else { pos - 1 };
            let sibling = level.get(sibling_idx).copied().ok_or_else(|| {
                HeaderMmrError::InvalidProof("Missing sibling during proof generation".to_string())
            })?;
            mountain_path.push(MmrProofStep {
                sibling_hash: sibling.hash,
                sibling_work: sibling.total_work,
                sibling_is_right: is_left,
            });

            let mut next_level = Vec::with_capacity(level.len() / 2);
            for pair in level.chunks_exact(2) {
                next_level.push(WeightedMmrNode::merge(&pair[0], &pair[1])?);
            }
            level = next_level;
            pos /= 2;
        }

        let leaf = self.leaves[height as usize];
        let left_peaks = self.peaks[..peak_idx].to_vec();
        let right_peaks = self.peaks[peak_idx + 1..].to_vec();

        Ok(HeaderMmrProof {
            leaf_count,
            leaf,
            mountain_path,
            left_peaks,
            right_peaks,
        })
    }

    /// Verify a weighted Header MMR inclusion proof against a trusted `expected_root`
    /// and optional `expected_total_work`.
    pub fn verify_proof(
        proof: &HeaderMmrProof,
        expected_root: &[u8; 32],
        expected_total_work: Option<u128>,
    ) -> Result<(), HeaderMmrError> {
        if proof.leaf.height >= proof.leaf_count {
            return Err(HeaderMmrError::LeafOutOfBounds {
                index: proof.leaf.height,
                leaf_count: proof.leaf_count,
            });
        }

        let mut node = WeightedMmrNode::from_leaf(&proof.leaf);
        let mut implied_index_in_mountain: u64 = 0;
        for (bit_pos, step) in proof.mountain_path.iter().enumerate() {
            let sibling = WeightedMmrNode {
                hash: step.sibling_hash,
                total_work: step.sibling_work,
                tree_height: node.tree_height,
            };
            node = if step.sibling_is_right {
                WeightedMmrNode::merge(&node, &sibling)?
            } else {
                let bit = 1u64.checked_shl(bit_pos as u32).ok_or_else(|| {
                    HeaderMmrError::InvalidProof("Mountain path depth exceeds u64 range".to_string())
                })?;
                implied_index_in_mountain = implied_index_in_mountain
                    .checked_add(bit)
                    .ok_or_else(|| HeaderMmrError::InvalidProof("Leaf index overflow".to_string()))?;
                WeightedMmrNode::merge(&sibling, &node)?
            };
        }

        let mut left_leaves: u64 = 0;
        for peak in &proof.left_peaks {
            let leaves_in_peak = 1u64.checked_shl(u32::from(peak.tree_height)).ok_or_else(|| {
                HeaderMmrError::InvalidProof("Peak height exceeds u64 range".to_string())
            })?;
            left_leaves = left_leaves
                .checked_add(leaves_in_peak)
                .ok_or_else(|| HeaderMmrError::InvalidProof("Leaf count overflow".to_string()))?;
        }
        let implied_height = left_leaves
            .checked_add(implied_index_in_mountain)
            .ok_or_else(|| HeaderMmrError::InvalidProof("Implied height overflow".to_string()))?;
        if implied_height != proof.leaf.height {
            return Err(HeaderMmrError::InvalidProof(format!(
                "Leaf height {} does not match MMR path position {}",
                proof.leaf.height, implied_height
            )));
        }

        let mut all_peaks =
            Vec::with_capacity(proof.left_peaks.len() + 1 + proof.right_peaks.len());
        all_peaks.extend_from_slice(&proof.left_peaks);
        all_peaks.push(node);
        all_peaks.extend_from_slice(&proof.right_peaks);

        // Enforce strictly descending peak heights and exact leaf count coverage.
        let mut covered_leaves: u64 = 0;
        let mut prev_height: Option<u8> = None;
        let mut total_work: u128 = 0;

        for peak in &all_peaks {
            if let Some(prev) = prev_height {
                if peak.tree_height >= prev {
                    return Err(HeaderMmrError::InvalidProof(
                        "Mountain peaks are not strictly descending".to_string(),
                    ));
                }
            }
            prev_height = Some(peak.tree_height);
            let leaves_in_peak = 1u64.checked_shl(u32::from(peak.tree_height)).ok_or_else(|| {
                HeaderMmrError::InvalidProof("Peak height exceeds u64 range".to_string())
            })?;
            covered_leaves = covered_leaves
                .checked_add(leaves_in_peak)
                .ok_or_else(|| HeaderMmrError::InvalidProof("Leaf count overflow".to_string()))?;
            total_work = total_work
                .checked_add(peak.total_work)
                .ok_or(HeaderMmrError::WorkOverflow)?;
        }

        if covered_leaves != proof.leaf_count {
            return Err(HeaderMmrError::InvalidProof(format!(
                "Peaks cover {} leaves, expected {}",
                covered_leaves, proof.leaf_count
            )));
        }

        let computed_root = Self::bag_peaks(proof.leaf_count, &all_peaks);
        if &computed_root != expected_root {
            return Err(HeaderMmrError::InvalidProof(
                "Computed MMR root does not match expected root".to_string(),
            ));
        }

        if let Some(expected_work) = expected_total_work {
            if total_work != expected_work {
                return Err(HeaderMmrError::InvalidProof(format!(
                    "Computed cumulative work {} does not match expected {}",
                    total_work, expected_work
                )));
            }
        }

        Ok(())
    }

    /// Compute the deterministic Fiat-Shamir work target for sample `sample_idx`
    /// given the committed `mmr_root` and `total_work`. Shared by prover and verifier.
    pub fn sample_target_work(
        mmr_root: &[u8; 32],
        total_work: u128,
        sample_idx: usize,
    ) -> Option<u128> {
        if total_work == 0 {
            return None;
        }
        let mut h = DomainHasher::new(DomainTag::HeaderMmrRoot);
        h.update_part(mmr_root).update_u64(sample_idx as u64);
        let digest = h.finalize_32();
        let raw = u128::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6],
            digest[7], digest[8], digest[9], digest[10], digest[11], digest[12], digest[13],
            digest[14], digest[15],
        ]);
        Some(raw % total_work)
    }

    /// Compute the exact cumulative PoW work strictly BEFORE `proof.leaf` using only the
    /// authenticated `left_peaks` and left-sibling `mountain_path` entries in `proof`.
    pub fn prefix_work_before_leaf(proof: &HeaderMmrProof) -> Result<u128, HeaderMmrError> {
        let mut work: u128 = 0;
        for peak in &proof.left_peaks {
            work = work
                .checked_add(peak.total_work)
                .ok_or(HeaderMmrError::WorkOverflow)?;
        }
        for step in &proof.mountain_path {
            if !step.sibling_is_right {
                work = work
                    .checked_add(step.sibling_work)
                    .ok_or(HeaderMmrError::WorkOverflow)?;
            }
        }
        Ok(work)
    }

    /// Deterministically select FlyClient variable-difficulty sample heights across `[0, tip_height)`
    /// using a Fiat-Shamir seed derived from `mmr_root` and weighted by each block's actual work.
    pub fn sample_weighted_heights(&self, sample_count: usize) -> Vec<u64> {
        let n = self.leaves.len();
        if n == 0 || sample_count == 0 {
            return Vec::new();
        }
        let total_work = self.total_work();
        if total_work == 0 {
            return Vec::new();
        }

        let root = self.root();
        let mut heights = Vec::with_capacity(sample_count);

        for idx in 0..sample_count {
            let Some(target_work) = Self::sample_target_work(&root, total_work, idx) else {
                break;
            };

            let mut acc: u128 = 0;
            let mut chosen = 0u64;
            for leaf in &self.leaves {
                acc = acc.saturating_add(leaf.block_work);
                if acc > target_work {
                    chosen = leaf.height;
                    break;
                }
            }
            heights.push(chosen);
        }

        heights
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_leaf(height: u64, work: u128) -> HeaderMmrLeaf {
        let mut block_hash = [0u8; 32];
        block_hash[..8].copy_from_slice(&height.to_le_bytes());
        block_hash[8..24].copy_from_slice(&work.to_le_bytes());
        HeaderMmrLeaf {
            height,
            block_hash,
            block_work: work,
        }
    }

    #[test]
    fn append_proof_verify_and_tamper_rejection() {
        let mut mmr = HeaderMmr::new();
        for h in 0..19u64 {
            // Variable difficulty across blocks
            let work = 1_000u128 + (h as u128 * 37);
            mmr.append(mock_leaf(h, work)).expect("append succeeds");
        }

        let root = mmr.root();
        let total_work = mmr.total_work();

        for h in 0..19u64 {
            let proof = mmr.generate_proof(h).expect("proof generation succeeds");
            HeaderMmr::verify_proof(&proof, &root, Some(total_work)).expect("valid proof passes");

            // Tampering with block work must fail root verification
            let mut tampered = proof.clone();
            tampered.leaf.block_work += 1;
            assert!(HeaderMmr::verify_proof(&tampered, &root, Some(total_work)).is_err());

            // Tampering with block hash must fail root verification
            let mut tampered_hash = proof;
            tampered_hash.leaf.block_hash[0] ^= 0x01;
            assert!(HeaderMmr::verify_proof(&tampered_hash, &root, Some(total_work)).is_err());
        }
    }

    #[test]
    fn rollback_restores_exact_historical_root() {
        let mut mmr = HeaderMmr::new();
        let mut roots = Vec::new();
        for h in 0..15u64 {
            let r = mmr.append(mock_leaf(h, 500 + h as u128)).expect("append");
            roots.push(r);
        }

        let rolled_back = mmr.rollback_to(7).expect("rollback to 7 leaves");
        assert_eq!(mmr.leaf_count(), 7);
        assert_eq!(rolled_back, roots[6]);
    }

    #[test]
    fn weighted_sampling_is_deterministic_and_in_bounds() {
        let mut mmr = HeaderMmr::new();
        for h in 0..32u64 {
            mmr.append(mock_leaf(h, 100 + h as u128 * 50)).expect("append");
        }
        let s1 = mmr.sample_weighted_heights(12);
        let s2 = mmr.sample_weighted_heights(12);
        assert_eq!(s1, s2);
        assert_eq!(s1.len(), 12);
        assert!(s1.iter().all(|&h| h < 32));
    }
}
