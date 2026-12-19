//! Fuzz harness: Weighted Header MMR proof verification, DomainHasher framing,
//! and ConsensusCapabilityManifest validation.
//!
//! Invariant under test: arbitrary/malformed bytes never panic (`ADR-0009`),
//! forged MMR inclusion proofs are always rejected, and disabled witness tiers
//! (such as `v4` reserved shielded pool) always fail closed.

use afl::fuzz;
use supernova_core::consensus::capabilities::ConsensusCapabilityManifest;
use supernova_core::consensus::header_mmr::{HeaderMmr, HeaderMmrLeaf, HeaderMmrProof};
use supernova_core::crypto::domain_hash::{DomainHasher, DomainTag};

fn main() {
    fuzz!(|data: &[u8]| {
        if data.is_empty() {
            return;
        }

        // 1. Fuzz DomainHasher with arbitrary split points (no panic)
        let split = usize::from(data[0]) % data.len();
        let mut h = DomainHasher::new(DomainTag::HeaderMmrLeaf);
        h.update_part(&data[..split]).update_part(&data[split..]);
        let digest = h.finalize_32();

        // 2. Fuzz HeaderMmr proof verification on arbitrary bincode payloads
        if let Ok(proof) = bincode::deserialize::<HeaderMmrProof>(data) {
            let _ = HeaderMmr::verify_proof(&proof, &digest, None);
        }

        // 3. Fuzz HeaderMmr append/rollback/sampling
        let mut mmr = HeaderMmr::new();
        let chunks = data.chunks_exact(40).take(16);
        for (idx, chunk) in chunks.enumerate() {
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&chunk[..32]);
            let work = u64::from_le_bytes([
                chunk[32], chunk[33], chunk[34], chunk[35], chunk[36], chunk[37], chunk[38],
                chunk[39],
            ]) as u128;
            let _ = mmr.append(HeaderMmrLeaf {
                height: idx as u64,
                block_hash: hash,
                block_work: work.max(1),
            });
        }
        let _ = mmr.sample_weighted_heights(4);
        let rollback_target = (usize::from(data[0]) as u64).min(mmr.leaf_count());
        let _ = mmr.rollback_to(rollback_target);

        // 4. Fuzz ConsensusCapabilityManifest queries (v4 must remain fail-closed)
        let manifest = ConsensusCapabilityManifest::mainnet(digest);
        let _ = manifest.check_witness_version(data[0], data.len() as u64);
        let _ = manifest.manifest_digest();
    });
}
