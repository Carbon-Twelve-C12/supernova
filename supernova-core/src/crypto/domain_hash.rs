//! Typed, length-prefixed domain-separated cryptographic hashing (SHA3-512).
//!
//! Inspired by high-assurance cryptographic framing discipline, [`DomainHasher`]
//! deliberately omits any raw unframed `update(&[u8])` method. Every input part
//! is explicitly framed with its 8-byte little-endian byte length before hashing,
//! making concatenation ambiguity (e.g. `["ab", "c"]` vs `["a", "bc"]`) and
//! cross-subsystem hash collisions impossible by API construction.
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use sha3::{Digest, Sha3_512};

/// Central registry of domain separation tags across Supernova subsystems.
///
/// Every tag has a unique, immutable, NUL-terminated ASCII identifier. Adding a
/// new protocol commitment requires adding a variant here rather than inventing
/// ad-hoc prefix strings in caller modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DomainTag {
    /// Block header PoW & identity commitments.
    BlockHeader,
    /// Weighted Header MMR leaf commitment `(height, block_hash, cumulative_work)`.
    HeaderMmrLeaf,
    /// Weighted Header MMR internal node commitment `(left_hash, left_work, right_hash, right_work)`.
    HeaderMmrNode,
    /// Weighted Header MMR peak-bagging root commitment.
    HeaderMmrRoot,
    /// Transaction signature hash (SegWit v0–v4).
    TxSighash,
    /// Witness v3 Timelocked Recovery Vault commitment.
    VaultV3Commitment,
    /// Witness v4 SHA-256 HTLC output commitment `(sha256_hashlock, claim_pk_hash, refund_pk_hash)`.
    HtlcV4Commitment,
    /// Witness v4 SHA-256 HTLC claim path domain-separated sighash.
    HtlcClaimSighash,
    /// Witness v4 SHA-256 HTLC refund path domain-separated sighash.
    HtlcRefundSighash,
    /// Cross-chain or Lightning HTLC secret commitment.
    HtlcSecret,
    /// Hybrid X25519 + ML-KEM-1024 P2P handshake transcript binding.
    PqHandshakeTranscript,
    /// Persistent post-quantum ML-DSA-87 P2P node identity fingerprint.
    PqPeerIdentity,
    /// Forward-secret P2P session ratchet rekeying.
    PqSessionRekey,
    /// Detached NIST FIPS 204 ML-DSA-87 release artifact signature digest.
    ReleaseArtifact,
    /// Consensus capability & soft-fork activation manifest digest.
    CapabilityManifest,
    /// Voluntary clean-energy / REC / GO attestation commitment.
    GreenAttestation,
    /// Wallet crash/reorg-safe UTXO reservation journal integrity checksum.
    WalletReservation,
}

impl DomainTag {
    /// Canonical immutable domain tag bytes (NUL-terminated ASCII).
    pub const fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::BlockHeader => b"supernova.domain.block_header.v1\0",
            Self::HeaderMmrLeaf => b"supernova.domain.header_mmr_leaf.v1\0",
            Self::HeaderMmrNode => b"supernova.domain.header_mmr_node.v1\0",
            Self::HeaderMmrRoot => b"supernova.domain.header_mmr_root.v1\0",
            Self::TxSighash => b"supernova.domain.tx_sighash.v1\0",
            Self::VaultV3Commitment => b"supernova.domain.vault_v3_commitment.v1\0",
            Self::HtlcV4Commitment => b"supernova.domain.htlc_v4_commitment.v1\0",
            Self::HtlcClaimSighash => b"supernova.domain.htlc_v4_claim_sighash.v1\0",
            Self::HtlcRefundSighash => b"supernova.domain.htlc_v4_refund_sighash.v1\0",
            Self::HtlcSecret => b"supernova.domain.htlc_secret.v1\0",
            Self::PqHandshakeTranscript => b"supernova.domain.pq_handshake.v2\0",
            Self::PqPeerIdentity => b"supernova.domain.pq_peer_identity.v1\0",
            Self::PqSessionRekey => b"supernova.domain.pq_session_rekey.v1\0",
            Self::ReleaseArtifact => b"supernova.domain.release_artifact.v1\0",
            Self::CapabilityManifest => b"supernova.domain.capability_manifest.v1\0",
            Self::GreenAttestation => b"supernova.domain.green_attestation.v1\0",
            Self::WalletReservation => b"supernova.domain.wallet_reservation.v1\0",
        }
    }
}

/// Length-prefixed SHA3-512 domain hasher.
///
/// Every call to [`Self::update_part`] hashes `(part.len() as u64).to_le_bytes() || part`,
/// preventing framing ambiguity and cross-domain collisions.
#[derive(Clone)]
pub struct DomainHasher {
    hasher: Sha3_512,
    part_count: u64,
}

impl DomainHasher {
    /// Initialize a new domain-separated SHA3-512 hasher bound to `tag`.
    pub fn new(tag: DomainTag) -> Self {
        let mut hasher = Sha3_512::new();
        let tag_bytes = tag.as_bytes();
        hasher.update((tag_bytes.len() as u64).to_le_bytes());
        hasher.update(tag_bytes);
        Self {
            hasher,
            part_count: 0,
        }
    }

    /// Feed a length-prefixed byte slice into the transcript.
    pub fn update_part(&mut self, part: &[u8]) -> &mut Self {
        self.hasher.update((part.len() as u64).to_le_bytes());
        self.hasher.update(part);
        self.part_count = self.part_count.saturating_add(1);
        self
    }

    /// Feed a single byte as an unambiguously framed 1-byte part.
    pub fn update_u8(&mut self, value: u8) -> &mut Self {
        self.update_part(&[value])
    }

    /// Feed a `u32` (little-endian) as a framed 4-byte part.
    pub fn update_u32(&mut self, value: u32) -> &mut Self {
        self.update_part(&value.to_le_bytes())
    }

    /// Feed a `u64` (little-endian) as a framed 8-byte part.
    pub fn update_u64(&mut self, value: u64) -> &mut Self {
        self.update_part(&value.to_le_bytes())
    }

    /// Feed a `u128` (little-endian) as a framed 16-byte part.
    pub fn update_u128(&mut self, value: u128) -> &mut Self {
        self.update_part(&value.to_le_bytes())
    }

    /// Feed a boolean as a framed 1-byte part (`0x00` or `0x01`).
    pub fn update_bool(&mut self, value: bool) -> &mut Self {
        self.update_u8(if value { 1 } else { 0 })
    }

    /// Finalize and return the full 64-byte (512-bit) SHA3-512 digest,
    /// committing also to the total number of framed parts.
    pub fn finalize_64(mut self) -> [u8; 64] {
        self.hasher.update(self.part_count.to_le_bytes());
        let raw = self.hasher.finalize();
        let mut out = [0u8; 64];
        out.copy_from_slice(&raw[..64]);
        out
    }

    /// Finalize and return the canonical 32-byte (256-bit) truncated SHA3-512 digest.
    pub fn finalize_32(self) -> [u8; 32] {
        let full = self.finalize_64();
        let mut out = [0u8; 32];
        out.copy_from_slice(&full[..32]);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_concatenation_aliasing() {
        let mut h1 = DomainHasher::new(DomainTag::TxSighash);
        h1.update_part(b"ab").update_part(b"c");

        let mut h2 = DomainHasher::new(DomainTag::TxSighash);
        h2.update_part(b"a").update_part(b"bc");

        let mut h3 = DomainHasher::new(DomainTag::TxSighash);
        h3.update_part(b"abc");

        let d1 = h1.finalize_32();
        let d2 = h2.finalize_32();
        let d3 = h3.finalize_32();

        assert_ne!(d1, d2);
        assert_ne!(d1, d3);
        assert_ne!(d2, d3);
    }

    #[test]
    fn enforces_cross_domain_separation() {
        let mut a = DomainHasher::new(DomainTag::HeaderMmrLeaf);
        a.update_part(b"same-payload");

        let mut b = DomainHasher::new(DomainTag::HeaderMmrNode);
        b.update_part(b"same-payload");

        assert_ne!(a.finalize_32(), b.finalize_32());
    }

    #[test]
    fn all_domain_tags_are_unique() {
        let tags = [
            DomainTag::BlockHeader,
            DomainTag::HeaderMmrLeaf,
            DomainTag::HeaderMmrNode,
            DomainTag::HeaderMmrRoot,
            DomainTag::TxSighash,
            DomainTag::VaultV3Commitment,
            DomainTag::HtlcV4Commitment,
            DomainTag::HtlcClaimSighash,
            DomainTag::HtlcRefundSighash,
            DomainTag::HtlcSecret,
            DomainTag::PqHandshakeTranscript,
            DomainTag::PqPeerIdentity,
            DomainTag::PqSessionRekey,
            DomainTag::ReleaseArtifact,
            DomainTag::CapabilityManifest,
            DomainTag::GreenAttestation,
            DomainTag::WalletReservation,
        ];
        let mut set = std::collections::HashSet::new();
        for tag in tags {
            assert!(set.insert(tag.as_bytes()), "Duplicate domain tag bytes");
        }
    }
}
