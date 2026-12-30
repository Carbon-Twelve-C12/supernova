//! Versioned Post-Quantum Output Descriptors (Witness Programs v0–v15)
//!
//! Provides Bitcoin-Taproot-grade cryptographic agility without centralized
//! on-chain governance or forkless runtime upgrades:
//! - `v0` (`0x00`): NIST FIPS 204 **ML-DSA-65** (NIST Level 3 standard spend)
//! - `v1` (`0x01`): NIST FIPS 204 **ML-DSA-87** (NIST Level 5 high-security spend)
//! - `v2` (`0x02`): NIST FIPS 205 **SLH-DSA-SHAKE-256s** Hash-Only Cold Vault
//!   (zero lattice assumptions — relies solely on SHAKE-256/Keccak security)
//! - `v3` (`0x03`): Opt-in **Timelocked Recovery Vault** (`OP_VAULT`-style:
//!   4-byte LE delay_blocks + 32-byte commitment to `hot_pk_hash || recovery_pk_hash`)
//! - `v4` (`0x04`): Consensus-enforced **SHA-256 HTLC** (cross-chain Bitcoin-compatible
//!   atomic swaps: 4-byte LE refund_delay_blocks + 32-byte commitment to
//!   `(sha256_hashlock, claim_pk_hash, refund_pk_hash)`)
//! - `v5..=v15` (`0x05..=0x0F`): Reserved soft-fork upgrade slots for future
//!   schemes (e.g., FIPS 206 FN-DSA, STARK-aggregated witnesses).

use crate::crypto::domain_hash::{DomainHasher, DomainTag};
use crate::crypto::quantum::{
    verify_quantum_signature, QuantumParameters, QuantumScheme, SlhDsaVaultKeyPair,
    ML_DSA_65_PK_LEN, ML_DSA_87_PK_LEN, SLH_DSA_256S_PK_LEN,
};
use crate::types::transaction::SignatureSchemeType;
use bech32::{self, FromBase32, ToBase32, Variant};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sha3::{Digest, Sha3_256, Sha3_512};
use subtle::ConstantTimeEq;
use thiserror::Error;

/// Errors returned when parsing, encoding, or verifying versioned output descriptors.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WitnessProgramError {
    #[error("Invalid witness version byte: {0:#x} (must be 0..=15)")]
    InvalidVersion(u8),

    #[error("Invalid witness program length for version {version}: expected {expected}, got {actual}")]
    InvalidProgramLength {
        version: u8,
        expected: usize,
        actual: usize,
    },

    #[error("Malformed scriptPubKey: {0}")]
    MalformedScript(String),

    #[error("Bech32m encoding/decoding error: {0}")]
    Bech32Error(String),

    #[error("Invalid public key length for descriptor: expected {expected}, got {actual}")]
    InvalidPublicKeyLength { expected: usize, actual: usize },

    #[error("Output version {version} forbids signature scheme {scheme:?} (level {security_level})")]
    SchemeMismatch {
        version: u8,
        scheme: SignatureSchemeType,
        security_level: u8,
    },

    #[error("Public key commitment does not match output descriptor")]
    CommitmentMismatch,

    #[error("Vault timelock not elapsed: current height {current_height} < unlock height {unlock_height}")]
    VaultTimelockNotElapsed {
        current_height: u64,
        unlock_height: u64,
    },

    #[error("Invalid vault witness: {0}")]
    InvalidVaultWitness(String),

    #[error("Invalid vault state transition from {from:?} to {to:?}")]
    InvalidVaultTransition {
        from: RecoveryVaultState,
        to: RecoveryVaultState,
    },

    #[error("Vault signature verification failed")]
    VaultSignatureInvalid,

    #[error("HTLC refund timelock not elapsed: current height {current_height} < unlock height {unlock_height}")]
    HtlcTimelockNotElapsed {
        current_height: u64,
        unlock_height: u64,
    },

    #[error("Invalid HTLC witness: {0}")]
    InvalidHtlcWitness(String),

    #[error("HTLC signature verification failed")]
    HtlcSignatureInvalid,
}

/// Explicit 1-byte Witness Version prefix (`0x00..=0x0F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WitnessVersion {
    /// `v0`: NIST FIPS 204 ML-DSA-65 (NIST Level 3 standard spend)
    V0MlDsa65,
    /// `v1`: NIST FIPS 204 ML-DSA-87 (NIST Level 5 high-security spend)
    V1MlDsa87,
    /// `v2`: NIST FIPS 205 SLH-DSA-SHAKE-256s Hash-Only Cold Vault
    V2SlhDsa256sVault,
    /// `v3`: Opt-in Timelocked Recovery Vault (`delay_blocks` + hot/recovery commitment)
    V3RecoveryVault,
    /// `v4`: Consensus-enforced SHA-256 HTLC for trustless cross-chain atomic swaps
    V4Htlc,
    /// `v5..=v15`: Forward-compatible soft-fork upgrade slots
    ReservedSoftFork(u8),
}

impl WitnessVersion {
    /// Convert a version byte (`0..=15`) into a `WitnessVersion`.
    pub fn from_byte(byte: u8) -> Result<Self, WitnessProgramError> {
        match byte {
            0 => Ok(Self::V0MlDsa65),
            1 => Ok(Self::V1MlDsa87),
            2 => Ok(Self::V2SlhDsa256sVault),
            3 => Ok(Self::V3RecoveryVault),
            4 => Ok(Self::V4Htlc),
            5..=15 => Ok(Self::ReservedSoftFork(byte)),
            other => Err(WitnessProgramError::InvalidVersion(other)),
        }
    }

    /// Encode this witness version as its canonical 1-byte wire tag.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::V0MlDsa65 => 0,
            Self::V1MlDsa87 => 1,
            Self::V2SlhDsa256sVault => 2,
            Self::V3RecoveryVault => 3,
            Self::V4Htlc => 4,
            Self::ReservedSoftFork(v) => v,
        }
    }

    /// Returns `true` if this version is a reserved future soft-fork slot (`v5..=v15`).
    pub const fn is_reserved_soft_fork(self) -> bool {
        matches!(self, Self::ReservedSoftFork(_))
    }
}

/// Compute the canonical 32-byte post-quantum public-key commitment (`SHA3-512(pk)[..32]`).
pub fn pq_pubkey_commitment(public_key: &[u8]) -> [u8; 32] {
    let mut hasher = Sha3_512::new();
    hasher.update(public_key);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..32]);
    out
}

/// Compute the 32-byte recovery-vault commitment binding a hot spend key and an
/// offline SLH-DSA recovery key (`SHA3-512("supernova-vault-v3" || hot_hash || recovery_hash)[..32]`).
pub fn recovery_vault_commitment(hot_pubkey: &[u8], recovery_pubkey: &[u8]) -> [u8; 32] {
    let hot_hash = pq_pubkey_commitment(hot_pubkey);
    let rec_hash = pq_pubkey_commitment(recovery_pubkey);
    let mut hasher = Sha3_512::new();
    hasher.update(b"supernova-vault-v3");
    hasher.update(hot_hash);
    hasher.update(rec_hash);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..32]);
    out
}

/// Compute the canonical 32-byte `v4` SHA-256 HTLC commitment binding a Bitcoin-compatible
/// SHA-256 hashlock, the claimer's post-quantum public-key commitment, and the refunder's
/// post-quantum public-key commitment using length-prefixed [`DomainHasher`].
pub fn htlc_v4_commitment(
    sha256_hashlock: &[u8; 32],
    claim_pubkey_hash: &[u8; 32],
    refund_pubkey_hash: &[u8; 32],
) -> [u8; 32] {
    let mut hasher = DomainHasher::new(DomainTag::HtlcV4Commitment);
    hasher
        .update_part(sha256_hashlock)
        .update_part(claim_pubkey_hash)
        .update_part(refund_pubkey_hash);
    hasher.finalize_32()
}

/// Compute the Bitcoin-compatible SHA-256 hashlock (`SHA-256(preimage)`) for a `v4` HTLC.
pub fn htlc_sha256_hashlock(preimage: &[u8; 32]) -> [u8; 32] {
    let digest = Sha256::digest(preimage);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Versioned post-quantum output descriptor committed in `TransactionOutput::pub_key_script`.
///
/// Canonical wire encoding: `[version: u8][program_len: u8][program: program_len bytes]`.
/// - `v0`/`v1`/`v2`: 34 bytes (`[ver, 0x20, <32-byte SHA3-512(pk)[..32]>]`)
/// - `v3`: 38 bytes (`[0x03, 0x24, <4-byte LE delay_blocks>, <32-byte vault_commitment>]`)
/// - `v4`: 38 bytes (`[0x04, 0x24, <4-byte LE refund_delay_blocks>, <32-byte htlc_commitment>]`)
/// - `v5..=v15`: `2 + program.len()` bytes (`2 <= program.len() <= 40`, matching BIP-141)
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutputDescriptor {
    pub version: WitnessVersion,
    pub program: Vec<u8>,
}

impl OutputDescriptor {
    /// Build a `v0` NIST FIPS 204 ML-DSA-65 output descriptor.
    pub fn p2pq_mldsa65(public_key: &[u8]) -> Result<Self, WitnessProgramError> {
        if public_key.len() != ML_DSA_65_PK_LEN {
            return Err(WitnessProgramError::InvalidPublicKeyLength {
                expected: ML_DSA_65_PK_LEN,
                actual: public_key.len(),
            });
        }
        if crate::crypto::quantum::is_degenerate_mldsa_pubkey(public_key) {
            return Err(WitnessProgramError::MalformedScript(
                "degenerate ML-DSA-65 public key (all-zero t1 vector)".to_string(),
            ));
        }
        Ok(Self {
            version: WitnessVersion::V0MlDsa65,
            program: pq_pubkey_commitment(public_key).to_vec(),
        })
    }

    /// Build a `v1` NIST FIPS 204 ML-DSA-87 (Level 5) output descriptor.
    pub fn p2pq_mldsa87(public_key: &[u8]) -> Result<Self, WitnessProgramError> {
        if public_key.len() != ML_DSA_87_PK_LEN {
            return Err(WitnessProgramError::InvalidPublicKeyLength {
                expected: ML_DSA_87_PK_LEN,
                actual: public_key.len(),
            });
        }
        if crate::crypto::quantum::is_degenerate_mldsa_pubkey(public_key) {
            return Err(WitnessProgramError::MalformedScript(
                "degenerate ML-DSA-87 public key (all-zero t1 vector)".to_string(),
            ));
        }
        Ok(Self {
            version: WitnessVersion::V1MlDsa87,
            program: pq_pubkey_commitment(public_key).to_vec(),
        })
    }

    /// Build a `v2` NIST FIPS 205 SLH-DSA-SHAKE-256s Hash-Only Cold Vault descriptor.
    pub fn p2pq_slhdsa_cold_vault(public_key: &[u8]) -> Result<Self, WitnessProgramError> {
        if public_key.len() != SLH_DSA_256S_PK_LEN {
            return Err(WitnessProgramError::InvalidPublicKeyLength {
                expected: SLH_DSA_256S_PK_LEN,
                actual: public_key.len(),
            });
        }
        Ok(Self {
            version: WitnessVersion::V2SlhDsa256sVault,
            program: pq_pubkey_commitment(public_key).to_vec(),
        })
    }

    /// Build a `v3` opt-in Timelocked Recovery Vault descriptor.
    ///
    /// Normal hot-key spends enforce a deposit-relative delay
    /// (`current_height >= utxo_confirm_height + delay_blocks`), while the committed
    /// `recovery_pubkey` (recommended: offline SLH-DSA-256s key) can immediately
    /// sweep funds to cold storage with zero delay (including atomic mempool displacement).
    /// Note: once a funded vault UTXO has aged past `delay_blocks`, the hot key can spend
    /// immediately; wallets should generate a fresh `hot_pubkey` per vault.
    pub fn p2pq_recovery_vault(
        delay_blocks: u32,
        hot_pubkey: &[u8],
        recovery_pubkey: &[u8],
    ) -> Result<Self, WitnessProgramError> {
        if delay_blocks == 0 {
            return Err(WitnessProgramError::MalformedScript(
                "Recovery vault delay_blocks must be > 0".to_string(),
            ));
        }
        if !matches!(hot_pubkey.len(), ML_DSA_65_PK_LEN | ML_DSA_87_PK_LEN) {
            return Err(WitnessProgramError::InvalidPublicKeyLength {
                expected: ML_DSA_87_PK_LEN,
                actual: hot_pubkey.len(),
            });
        }
        if crate::crypto::quantum::is_degenerate_mldsa_pubkey(hot_pubkey) {
            return Err(WitnessProgramError::MalformedScript(
                "degenerate ML-DSA hot public key (all-zero t1 vector)".to_string(),
            ));
        }
        if !matches!(recovery_pubkey.len(), SLH_DSA_256S_PK_LEN | ML_DSA_87_PK_LEN) {
            return Err(WitnessProgramError::InvalidPublicKeyLength {
                expected: SLH_DSA_256S_PK_LEN,
                actual: recovery_pubkey.len(),
            });
        }
        if recovery_pubkey.len() == ML_DSA_87_PK_LEN
            && crate::crypto::quantum::is_degenerate_mldsa_pubkey(recovery_pubkey)
        {
            return Err(WitnessProgramError::MalformedScript(
                "degenerate ML-DSA recovery public key (all-zero t1 vector)".to_string(),
            ));
        }
        let commitment = recovery_vault_commitment(hot_pubkey, recovery_pubkey);
        let mut program = Vec::with_capacity(36);
        program.extend_from_slice(&delay_blocks.to_le_bytes());
        program.extend_from_slice(&commitment);
        Ok(Self {
            version: WitnessVersion::V3RecoveryVault,
            program,
        })
    }

    /// Build a `v4` consensus-enforced SHA-256 HTLC output descriptor from key commitments.
    ///
    /// - Claim path: reveal 32-byte `preimage` (`SHA-256(preimage) == sha256_hashlock`) +
    ///   valid post-quantum signature from `claim_pubkey` (0 delay).
    /// - Refund path: after `utxo_confirm_height + refund_delay_blocks`, valid post-quantum
    ///   signature from `refund_pubkey` (no preimage required).
    pub fn p2pq_htlc_sha256(
        refund_delay_blocks: u32,
        sha256_hashlock: [u8; 32],
        claim_pubkey_hash: [u8; 32],
        refund_pubkey_hash: [u8; 32],
    ) -> Result<Self, WitnessProgramError> {
        if refund_delay_blocks == 0 {
            return Err(WitnessProgramError::MalformedScript(
                "HTLC refund_delay_blocks must be > 0".to_string(),
            ));
        }
        let commitment = htlc_v4_commitment(
            &sha256_hashlock,
            &claim_pubkey_hash,
            &refund_pubkey_hash,
        );
        let mut program = Vec::with_capacity(36);
        program.extend_from_slice(&refund_delay_blocks.to_le_bytes());
        program.extend_from_slice(&commitment);
        Ok(Self {
            version: WitnessVersion::V4Htlc,
            program,
        })
    }

    /// Build a `v4` consensus-enforced SHA-256 HTLC output descriptor from raw PQ public keys
    /// (ML-DSA-65, ML-DSA-87, or SLH-DSA-256s), validating key lengths and non-degeneracy.
    pub fn p2pq_htlc_sha256_from_pubkeys(
        refund_delay_blocks: u32,
        sha256_hashlock: [u8; 32],
        claim_pubkey: &[u8],
        refund_pubkey: &[u8],
    ) -> Result<Self, WitnessProgramError> {
        validate_htlc_pubkey(claim_pubkey)?;
        validate_htlc_pubkey(refund_pubkey)?;
        Self::p2pq_htlc_sha256(
            refund_delay_blocks,
            sha256_hashlock,
            pq_pubkey_commitment(claim_pubkey),
            pq_pubkey_commitment(refund_pubkey),
        )
    }

    /// Build a reserved future soft-fork descriptor (`v5..=v15`).
    pub fn reserved_soft_fork(version: u8, program: Vec<u8>) -> Result<Self, WitnessProgramError> {
        if !(5..=15).contains(&version) {
            return Err(WitnessProgramError::InvalidVersion(version));
        }
        if !(2..=40).contains(&program.len()) {
            return Err(WitnessProgramError::InvalidProgramLength {
                version,
                expected: 32,
                actual: program.len(),
            });
        }
        Ok(Self {
            version: WitnessVersion::ReservedSoftFork(version),
            program,
        })
    }

    /// Serialize into canonical `pub_key_script` wire bytes:
    /// `[version_byte][program_len][program...]`.
    pub fn to_script_pubkey(&self) -> Vec<u8> {
        let mut script = Vec::with_capacity(2 + self.program.len());
        script.push(self.version.to_byte());
        script.push(self.program.len() as u8);
        script.extend_from_slice(&self.program);
        script
    }

    /// Parse a canonical versioned `pub_key_script`.
    pub fn from_script_pubkey(script: &[u8]) -> Result<Self, WitnessProgramError> {
        if script.len() < 4 {
            return Err(WitnessProgramError::MalformedScript(format!(
                "script too short ({} bytes)",
                script.len()
            )));
        }
        let version_byte = script[0];
        let version = WitnessVersion::from_byte(version_byte)?;
        let declared_len = script[1] as usize;
        let program = &script[2..];
        if program.len() != declared_len {
            return Err(WitnessProgramError::MalformedScript(format!(
                "declared length {} does not match payload length {}",
                declared_len,
                program.len()
            )));
        }

        match version {
            WitnessVersion::V0MlDsa65
            | WitnessVersion::V1MlDsa87
            | WitnessVersion::V2SlhDsa256sVault => {
                if program.len() != 32 {
                    return Err(WitnessProgramError::InvalidProgramLength {
                        version: version_byte,
                        expected: 32,
                        actual: program.len(),
                    });
                }
            }
            WitnessVersion::V3RecoveryVault => {
                if program.len() != 36 {
                    return Err(WitnessProgramError::InvalidProgramLength {
                        version: version_byte,
                        expected: 36,
                        actual: program.len(),
                    });
                }
                let delay = u32::from_le_bytes([program[0], program[1], program[2], program[3]]);
                if delay == 0 {
                    return Err(WitnessProgramError::MalformedScript(
                        "Recovery vault delay_blocks cannot be zero".to_string(),
                    ));
                }
            }
            WitnessVersion::V4Htlc => {
                if program.len() != 36 {
                    return Err(WitnessProgramError::InvalidProgramLength {
                        version: version_byte,
                        expected: 36,
                        actual: program.len(),
                    });
                }
                let delay = u32::from_le_bytes([program[0], program[1], program[2], program[3]]);
                if delay == 0 {
                    return Err(WitnessProgramError::MalformedScript(
                        "HTLC refund_delay_blocks cannot be zero".to_string(),
                    ));
                }
            }
            WitnessVersion::ReservedSoftFork(_) => {
                if !(2..=40).contains(&program.len()) {
                    return Err(WitnessProgramError::InvalidProgramLength {
                        version: version_byte,
                        expected: 32,
                        actual: program.len(),
                    });
                }
            }
        }

        Ok(Self {
            version,
            program: program.to_vec(),
        })
    }

    /// Encode this versioned output descriptor as a Bech32m address (e.g., `nova1...`).
    ///
    /// Wire payload inside Bech32m: `[version_byte || program_bytes]`.
    pub fn to_bech32m(&self, hrp: &str) -> Result<String, WitnessProgramError> {
        let mut payload = Vec::with_capacity(1 + self.program.len());
        payload.push(self.version.to_byte());
        payload.extend_from_slice(&self.program);
        bech32::encode(hrp, payload.to_base32(), Variant::Bech32m)
            .map_err(|e| WitnessProgramError::Bech32Error(e.to_string()))
    }

    /// Decode a versioned Bech32m address back into `(hrp, OutputDescriptor)`.
    pub fn from_bech32m(address: &str) -> Result<(String, Self), WitnessProgramError> {
        let (hrp, data, variant) = bech32::decode(address)
            .map_err(|e| WitnessProgramError::Bech32Error(e.to_string()))?;
        if variant != Variant::Bech32m {
            return Err(WitnessProgramError::Bech32Error(
                "Address must use Bech32m (BIP-350)".to_string(),
            ));
        }
        let payload = Vec::<u8>::from_base32(&data)
            .map_err(|e| WitnessProgramError::Bech32Error(e.to_string()))?;
        if payload.len() < 3 {
            return Err(WitnessProgramError::MalformedScript(
                "Bech32m payload too short".to_string(),
            ));
        }
        let mut script = Vec::with_capacity(1 + payload.len());
        script.push(payload[0]);
        script.push((payload.len() - 1) as u8);
        script.extend_from_slice(&payload[1..]);
        let desc = Self::from_script_pubkey(&script)?;
        Ok((hrp, desc))
    }

    /// Extract the configured `refund_delay_blocks` if this is a `V4Htlc`.
    pub fn htlc_refund_delay_blocks(&self) -> Option<u32> {
        if self.version == WitnessVersion::V4Htlc && self.program.len() == 36 {
            Some(u32::from_le_bytes([
                self.program[0],
                self.program[1],
                self.program[2],
                self.program[3],
            ]))
        } else {
            None
        }
    }

    /// Extract the 32-byte HTLC commitment from a `V4Htlc` descriptor.
    pub fn htlc_commitment_bytes(&self) -> Option<[u8; 32]> {
        if self.version == WitnessVersion::V4Htlc && self.program.len() == 36 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&self.program[4..36]);
            Some(out)
        } else {
            None
        }
    }

    /// Extract the configured delay_blocks if this is a `V3RecoveryVault`.
    pub fn recovery_delay_blocks(&self) -> Option<u32> {
        if self.version == WitnessVersion::V3RecoveryVault && self.program.len() == 36 {
            Some(u32::from_le_bytes([
                self.program[0],
                self.program[1],
                self.program[2],
                self.program[3],
            ]))
        } else {
            None
        }
    }

    /// Verify that a spending transaction's `(scheme, security_level, public_key)`
    /// strictly satisfies this output descriptor's witness version & commitment.
    ///
    /// Enforces **anti-downgrade binding**: a `v2` SLH-DSA Cold Vault output can
    /// ONLY be spent with a matching SLH-DSA-SHAKE-256s key; a `v1` ML-DSA-87
    /// output can ONLY be spent with ML-DSA-87 (Level 5), etc.
    pub fn verify_spend_binding(
        &self,
        scheme: SignatureSchemeType,
        security_level: u8,
        public_key: &[u8],
    ) -> Result<(), WitnessProgramError> {
        match self.version {
            WitnessVersion::V0MlDsa65 => {
                if scheme != SignatureSchemeType::Dilithium
                    || security_level != 3
                    || public_key.len() != ML_DSA_65_PK_LEN
                {
                    return Err(WitnessProgramError::SchemeMismatch {
                        version: 0,
                        scheme,
                        security_level,
                    });
                }
                if crate::crypto::quantum::is_degenerate_mldsa_pubkey(public_key) {
                    return Err(WitnessProgramError::MalformedScript(
                        "degenerate ML-DSA-65 public key (all-zero t1 vector)".to_string(),
                    ));
                }
                if pq_pubkey_commitment(public_key).as_slice() != self.program.as_slice() {
                    return Err(WitnessProgramError::CommitmentMismatch);
                }
                Ok(())
            }
            WitnessVersion::V1MlDsa87 => {
                if scheme != SignatureSchemeType::Dilithium
                    || security_level != 5
                    || public_key.len() != ML_DSA_87_PK_LEN
                {
                    return Err(WitnessProgramError::SchemeMismatch {
                        version: 1,
                        scheme,
                        security_level,
                    });
                }
                if crate::crypto::quantum::is_degenerate_mldsa_pubkey(public_key) {
                    return Err(WitnessProgramError::MalformedScript(
                        "degenerate ML-DSA-87 public key (all-zero t1 vector)".to_string(),
                    ));
                }
                if pq_pubkey_commitment(public_key).as_slice() != self.program.as_slice() {
                    return Err(WitnessProgramError::CommitmentMismatch);
                }
                Ok(())
            }
            WitnessVersion::V2SlhDsa256sVault => {
                if scheme != SignatureSchemeType::SlhDsaVault
                    || security_level != 5
                    || public_key.len() != SLH_DSA_256S_PK_LEN
                {
                    return Err(WitnessProgramError::SchemeMismatch {
                        version: 2,
                        scheme,
                        security_level,
                    });
                }
                if pq_pubkey_commitment(public_key).as_slice() != self.program.as_slice() {
                    return Err(WitnessProgramError::CommitmentMismatch);
                }
                Ok(())
            }
            WitnessVersion::V3RecoveryVault => {
                // Spending a V3 vault requires the full vault witness verification
                // path (`verify_v3_vault_spend`: hot key + elapsed timelock OR
                // offline recovery key immediate 0-delay sweep).
                // Standard single-key authorization rejects direct un-vaulted spends.
                Err(WitnessProgramError::SchemeMismatch {
                    version: 3,
                    scheme,
                    security_level,
                })
            }
            WitnessVersion::V4Htlc => {
                // Spending a V4 HTLC requires an `HtlcSpendWitness` (either a valid
                // SHA-256 preimage + claim key signature, or an elapsed refund timelock +
                // refund key signature).
                Err(WitnessProgramError::SchemeMismatch {
                    version: 4,
                    scheme,
                    security_level,
                })
            }
            WitnessVersion::ReservedSoftFork(_) => {
                // BIP-141 forward-compatible soft-fork rule: unknown witness versions
                // v5..v15 are treated as valid by older consensus rules so future
                // schemes (FN-DSA / STARK witnesses) deploy as clean soft forks.
                Ok(())
            }
        }
    }

    /// Extract the 32-byte vault commitment from a `V3RecoveryVault` descriptor.
    pub fn recovery_vault_commitment_bytes(&self) -> Option<[u8; 32]> {
        if self.version == WitnessVersion::V3RecoveryVault && self.program.len() == 36 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&self.program[4..36]);
            Some(out)
        } else {
            None
        }
    }

    /// Verify a full `v3` Timelocked Recovery Vault spend against `sighash` at `current_height`.
    ///
    /// Standalone helper for off-chain / unit-test callers where no UTXO DB is attached.
    /// Consensus code MUST call [`OutputDescriptor::verify_v3_vault_spend_authoritative`]
    /// with the authoritative UTXO DB confirmation height (which fails closed on `None`).
    pub fn verify_v3_vault_spend(
        &self,
        sighash: &[u8; 32],
        witness: &VaultSpendWitness,
        current_height: u64,
    ) -> Result<(), WitnessProgramError> {
        let inferred_height = match witness.path {
            VaultSpendPath::HotTimelockedSpend { utxo_confirm_height } => Some(utxo_confirm_height),
            VaultSpendPath::RecoverySweep => None,
        };
        self.verify_v3_vault_spend_authoritative(sighash, witness, current_height, inferred_height)
    }

    /// Authoritative consensus verification of a `v3` Timelocked Recovery Vault spend.
    ///
    /// When `authoritative_utxo_confirm_height` is `Some(db_confirm_height)` (required
    /// by node consensus), a `HotTimelockedSpend` MUST match `db_confirm_height` and
    /// satisfy `current_height >= db_confirm_height + delay_blocks`. This prevents a
    /// stolen hot key from supplying a forged `utxo_confirm_height = 0` in the witness
    /// to bypass the anti-coercion delay window.
    pub fn verify_v3_vault_spend_authoritative(
        &self,
        sighash: &[u8; 32],
        witness: &VaultSpendWitness,
        current_height: u64,
        authoritative_utxo_confirm_height: Option<u64>,
    ) -> Result<(), WitnessProgramError> {
        if self.version != WitnessVersion::V3RecoveryVault {
            return Err(WitnessProgramError::InvalidVaultWitness(format!(
                "expected V3RecoveryVault descriptor, got {:?}",
                self.version
            )));
        }
        let delay_blocks = self.recovery_delay_blocks().ok_or_else(|| {
            WitnessProgramError::MalformedScript("missing v3 delay_blocks".to_string())
        })?;
        let expected_commitment = self.recovery_vault_commitment_bytes().ok_or_else(|| {
            WitnessProgramError::MalformedScript("missing v3 commitment".to_string())
        })?;

        // 1. Verify BOTH committed keys match the immutable on-chain vault commitment.
        //    Prevents a stolen hot key from substituting its own recovery key.
        let actual_commitment =
            recovery_vault_commitment(&witness.hot_pubkey, &witness.recovery_pubkey);
        if actual_commitment != expected_commitment {
            return Err(WitnessProgramError::CommitmentMismatch);
        }

        // 2. Validate path-specific timelock & cryptographic signature.
        match witness.path {
            VaultSpendPath::RecoverySweep => {
                // Recovery sweep works at ANY height (0 delay).
                verify_vault_witness_signature_only(sighash, witness)
            }
            VaultSpendPath::HotTimelockedSpend {
                utxo_confirm_height,
            } => {
                let effective_confirm_height = match authoritative_utxo_confirm_height {
                    Some(db_height) => {
                        if utxo_confirm_height != db_height {
                            return Err(WitnessProgramError::InvalidVaultWitness(format!(
                                "witness utxo_confirm_height ({}) does not match authoritative UTXO height ({})",
                                utxo_confirm_height, db_height
                            )));
                        }
                        db_height
                    }
                    // Fail-closed (P0-4): NEVER trust witness-supplied confirmation height when
                    // the UTXO database did not supply an authoritative confirmation height.
                    None => {
                        return Err(WitnessProgramError::InvalidVaultWitness(
                            "authoritative UTXO confirmation height is required for v3 hot spend"
                                .to_string(),
                        ));
                    }
                };
                let unlock_height = effective_confirm_height
                    .checked_add(delay_blocks as u64)
                    .ok_or_else(|| {
                        WitnessProgramError::InvalidVaultWitness(
                            "unlock height overflow".to_string(),
                        )
                    })?;
                if current_height < unlock_height {
                    return Err(WitnessProgramError::VaultTimelockNotElapsed {
                        current_height,
                        unlock_height,
                    });
                }

                verify_vault_witness_signature_only(sighash, witness)
            }
        }
    }

    /// Verify a full `v4` SHA-256 HTLC spend against `sighash` at `current_height`.
    ///
    /// Standalone helper for off-chain / unit-test callers where no UTXO DB is attached.
    /// Consensus code MUST call [`OutputDescriptor::verify_v4_htlc_spend_authoritative`]
    /// with the authoritative UTXO DB confirmation height (which fails closed on `None`
    /// for refund spends).
    pub fn verify_v4_htlc_spend(
        &self,
        sighash: &[u8; 32],
        witness: &HtlcSpendWitness,
        current_height: u64,
    ) -> Result<(), WitnessProgramError> {
        let inferred_height = match witness.path {
            HtlcSpendPath::Claim { .. } => None,
            HtlcSpendPath::Refund {
                utxo_confirm_height,
                ..
            } => Some(utxo_confirm_height),
        };
        self.verify_v4_htlc_spend_authoritative(sighash, witness, current_height, inferred_height)
    }

    /// Authoritative consensus verification of a `v4` SHA-256 HTLC spend.
    ///
    /// - **Claim path**: hashes the revealed 32-byte `preimage` with SHA-256 (1:1 compatible
    ///   with Bitcoin `OP_SHA256` P2WSH), checks the `(hashlock, claim_pk_hash, refund_pk_hash)`
    ///   commitment in constant time, and verifies the claimer's PQ signature over
    ///   `htlc_claim_sighash(sighash, &preimage)`. Succeeds with 0 delay once funded.
    /// - **Refund path**: requires `authoritative_utxo_confirm_height = Some(db_height)`
    ///   (fail-closed on `None`), enforces `utxo_confirm_height == db_height` and
    ///   `current_height >= db_height + refund_delay_blocks`, checks the commitment in
    ///   constant time, and verifies the refunder's PQ signature over
    ///   `htlc_refund_sighash(sighash, &hashlock)`.
    pub fn verify_v4_htlc_spend_authoritative(
        &self,
        sighash: &[u8; 32],
        witness: &HtlcSpendWitness,
        current_height: u64,
        authoritative_utxo_confirm_height: Option<u64>,
    ) -> Result<(), WitnessProgramError> {
        if self.version != WitnessVersion::V4Htlc {
            return Err(WitnessProgramError::InvalidHtlcWitness(format!(
                "expected V4Htlc descriptor, got {:?}",
                self.version
            )));
        }
        let refund_delay_blocks = self.htlc_refund_delay_blocks().ok_or_else(|| {
            WitnessProgramError::MalformedScript("missing v4 refund_delay_blocks".to_string())
        })?;
        let expected_commitment = self.htlc_commitment_bytes().ok_or_else(|| {
            WitnessProgramError::MalformedScript("missing v4 HTLC commitment".to_string())
        })?;

        validate_htlc_pubkey(&witness.signer_pubkey)?;
        let signer_pk_hash = pq_pubkey_commitment(&witness.signer_pubkey);

        match &witness.path {
            HtlcSpendPath::Claim {
                preimage,
                refund_pubkey_hash,
            } => {
                let hashlock = htlc_sha256_hashlock(preimage);
                let actual_commitment =
                    htlc_v4_commitment(&hashlock, &signer_pk_hash, refund_pubkey_hash);
                if !bool::from(actual_commitment.ct_eq(&expected_commitment)) {
                    return Err(WitnessProgramError::CommitmentMismatch);
                }
                verify_htlc_witness_signature_only(sighash, witness)
            }
            HtlcSpendPath::Refund {
                hashlock,
                claim_pubkey_hash,
                utxo_confirm_height,
            } => {
                let effective_confirm_height = match authoritative_utxo_confirm_height {
                    Some(db_height) => {
                        if *utxo_confirm_height != db_height {
                            return Err(WitnessProgramError::InvalidHtlcWitness(format!(
                                "witness utxo_confirm_height ({}) does not match authoritative UTXO height ({})",
                                utxo_confirm_height, db_height
                            )));
                        }
                        db_height
                    }
                    None => {
                        return Err(WitnessProgramError::InvalidHtlcWitness(
                            "authoritative UTXO confirmation height is required for v4 HTLC refund"
                                .to_string(),
                        ));
                    }
                };
                let unlock_height = effective_confirm_height
                    .checked_add(refund_delay_blocks as u64)
                    .ok_or_else(|| {
                        WitnessProgramError::InvalidHtlcWitness(
                            "HTLC refund unlock height overflow".to_string(),
                        )
                    })?;
                if current_height < unlock_height {
                    return Err(WitnessProgramError::HtlcTimelockNotElapsed {
                        current_height,
                        unlock_height,
                    });
                }

                let actual_commitment =
                    htlc_v4_commitment(hashlock, claim_pubkey_hash, &signer_pk_hash);
                if !bool::from(actual_commitment.ct_eq(&expected_commitment)) {
                    return Err(WitnessProgramError::CommitmentMismatch);
                }
                verify_htlc_witness_signature_only(sighash, witness)
            }
        }
    }
}

/// Validate that a public key is an allowed non-degenerate post-quantum HTLC signer key
/// (ML-DSA-65, ML-DSA-87, or SLH-DSA-SHAKE-256s).
pub fn validate_htlc_pubkey(public_key: &[u8]) -> Result<(), WitnessProgramError> {
    match public_key.len() {
        ML_DSA_65_PK_LEN | ML_DSA_87_PK_LEN => {
            if crate::crypto::quantum::is_degenerate_mldsa_pubkey(public_key) {
                return Err(WitnessProgramError::MalformedScript(
                    "degenerate ML-DSA HTLC public key (all-zero t1 vector)".to_string(),
                ));
            }
            Ok(())
        }
        SLH_DSA_256S_PK_LEN => Ok(()),
        actual => Err(WitnessProgramError::InvalidPublicKeyLength {
            expected: ML_DSA_87_PK_LEN,
            actual,
        }),
    }
}

/// Domain-separated sighash for `v4` SHA-256 HTLC claim spends.
/// Commits to both the transaction sighash and the revealed 32-byte preimage.
pub fn htlc_claim_sighash(tx_sighash: &[u8; 32], preimage: &[u8; 32]) -> [u8; 32] {
    let mut h = DomainHasher::new(DomainTag::HtlcClaimSighash);
    h.update_part(tx_sighash).update_part(preimage);
    h.finalize_32()
}

/// Domain-separated sighash for `v4` SHA-256 HTLC refund spends.
/// Commits to both the transaction sighash and the committed 32-byte hashlock.
pub fn htlc_refund_sighash(tx_sighash: &[u8; 32], hashlock: &[u8; 32]) -> [u8; 32] {
    let mut h = DomainHasher::new(DomainTag::HtlcRefundSighash);
    h.update_part(tx_sighash).update_part(hashlock);
    h.finalize_32()
}

/// Check that an `HtlcSpendWitness` carries a canonical `(scheme, security_level, pubkey_len, sig_len)`
/// tuple, preventing third-party `wtxid` malleability in both relay and consensus.
pub fn htlc_witness_has_standard_form(witness: &HtlcSpendWitness) -> bool {
    match (witness.signer_scheme, witness.signer_security_level) {
        (SignatureSchemeType::Dilithium, 3) => {
            witness.signer_pubkey.len() == ML_DSA_65_PK_LEN
                && !crate::crypto::quantum::is_degenerate_mldsa_pubkey(&witness.signer_pubkey)
                && QuantumParameters {
                    scheme: QuantumScheme::Dilithium,
                    security_level: 3,
                }
                .expected_signature_length()
                .map(|len| witness.signature.len() == len)
                .unwrap_or(false)
        }
        (SignatureSchemeType::Dilithium, 5) => {
            witness.signer_pubkey.len() == ML_DSA_87_PK_LEN
                && !crate::crypto::quantum::is_degenerate_mldsa_pubkey(&witness.signer_pubkey)
                && QuantumParameters {
                    scheme: QuantumScheme::Dilithium,
                    security_level: 5,
                }
                .expected_signature_length()
                .map(|len| witness.signature.len() == len)
                .unwrap_or(false)
        }
        (SignatureSchemeType::SlhDsaVault, 5) => {
            witness.signer_pubkey.len() == SLH_DSA_256S_PK_LEN
                && witness.signature.len() == crate::crypto::quantum::SLH_DSA_256S_SIG_LEN
        }
        _ => false,
    }
}

/// Standalone cryptographic verification of an `HtlcSpendWitness` signature (without UTXO lookup).
pub fn verify_htlc_witness_signature_only(
    sighash: &[u8; 32],
    witness: &HtlcSpendWitness,
) -> Result<(), WitnessProgramError> {
    if !htlc_witness_has_standard_form(witness) {
        return Err(WitnessProgramError::SchemeMismatch {
            version: 4,
            scheme: witness.signer_scheme,
            security_level: witness.signer_security_level,
        });
    }
    let digest = match &witness.path {
        HtlcSpendPath::Claim { preimage, .. } => htlc_claim_sighash(sighash, preimage),
        HtlcSpendPath::Refund { hashlock, .. } => htlc_refund_sighash(sighash, hashlock),
    };
    let ok = match (witness.signer_scheme, witness.signer_security_level) {
        (SignatureSchemeType::Dilithium, level @ (3 | 5)) => verify_quantum_signature(
            &witness.signer_pubkey,
            &digest,
            &witness.signature,
            QuantumParameters {
                scheme: QuantumScheme::Dilithium,
                security_level: level,
            },
        )
        .map_err(|_| WitnessProgramError::HtlcSignatureInvalid)?,
        (SignatureSchemeType::SlhDsaVault, 5) => {
            SlhDsaVaultKeyPair::verify(&witness.signer_pubkey, &digest, &witness.signature)
                .map_err(|_| WitnessProgramError::HtlcSignatureInvalid)?
        }
        (other, level) => {
            return Err(WitnessProgramError::SchemeMismatch {
                version: 4,
                scheme: other,
                security_level: level,
            });
        }
    };
    if !ok {
        return Err(WitnessProgramError::HtlcSignatureInvalid);
    }
    Ok(())
}

/// 4-byte magic prefix tagging a `v4` SHA-256 HTLC spend witness (`HTLC || bincode(HtlcSpendWitness)`).
pub const HTLC_WITNESS_MAGIC: [u8; 4] = *b"HTLC";

/// Maximum serialized byte size of an `HtlcSpendWitness` (covers SLH-DSA-256s sig + overhead).
pub const MAX_HTLC_WITNESS_BYTES: u64 = 64 * 1024;

/// Which authorization branch is exercised to spend a `v4` SHA-256 HTLC output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HtlcSpendPath {
    /// Immediate claim by revealing the 32-byte `preimage` (`SHA-256(preimage) == hashlock`)
    /// along with the committed claim key signature and the counterparty's `refund_pubkey_hash`.
    Claim {
        preimage: [u8; 32],
        refund_pubkey_hash: [u8; 32],
    },
    /// Post-timeout refund by the committed refund key once
    /// `current_height >= utxo_confirm_height + refund_delay_blocks`.
    Refund {
        hashlock: [u8; 32],
        claim_pubkey_hash: [u8; 32],
        utxo_confirm_height: u64,
    },
}

/// Wire witness payload carried in `TransactionInput::witness[0]` (prefixed with [`HTLC_WITNESS_MAGIC`])
/// for spending a `v4` SHA-256 HTLC UTXO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtlcSpendWitness {
    pub path: HtlcSpendPath,
    pub signer_pubkey: Vec<u8>,
    pub signer_scheme: SignatureSchemeType,
    pub signer_security_level: u8,
    pub signature: Vec<u8>,
}

impl HtlcSpendWitness {
    /// Serialize this HTLC witness with the canonical [`HTLC_WITNESS_MAGIC`] prefix.
    pub fn encode(&self) -> Result<Vec<u8>, WitnessProgramError> {
        let payload = bincode::serialize(self)
            .map_err(|e| WitnessProgramError::InvalidHtlcWitness(e.to_string()))?;
        let mut out = Vec::with_capacity(4 + payload.len());
        out.extend_from_slice(&HTLC_WITNESS_MAGIC);
        out.extend_from_slice(&payload);
        if out.len() as u64 > MAX_HTLC_WITNESS_BYTES {
            return Err(WitnessProgramError::InvalidHtlcWitness(format!(
                "HtlcSpendWitness exceeds max size ({} > {})",
                out.len(),
                MAX_HTLC_WITNESS_BYTES
            )));
        }
        Ok(out)
    }

    /// Decode a tagged `HtlcSpendWitness` from `TransactionInput::witness[0]` with strict
    /// allocation bounds (`MAX_HTLC_WITNESS_BYTES`) and trailing-byte rejection.
    pub fn decode(bytes: &[u8]) -> Result<Self, WitnessProgramError> {
        use bincode::Options;
        if bytes.len() < 4 || bytes[..4] != HTLC_WITNESS_MAGIC {
            return Err(WitnessProgramError::InvalidHtlcWitness(
                "missing HTLC witness magic prefix".to_string(),
            ));
        }
        if bytes.len() as u64 > MAX_HTLC_WITNESS_BYTES {
            return Err(WitnessProgramError::InvalidHtlcWitness(format!(
                "HtlcSpendWitness exceeds max size ({} > {})",
                bytes.len(),
                MAX_HTLC_WITNESS_BYTES
            )));
        }
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .with_limit(MAX_HTLC_WITNESS_BYTES)
            .reject_trailing_bytes()
            .deserialize(&bytes[4..])
            .map_err(|e| WitnessProgramError::InvalidHtlcWitness(e.to_string()))
    }

    /// Return the revealed 32-byte preimage if this witness exercises the `Claim` path.
    pub const fn claimed_preimage(&self) -> Option<[u8; 32]> {
        match self.path {
            HtlcSpendPath::Claim { preimage, .. } => Some(preimage),
            HtlcSpendPath::Refund { .. } => None,
        }
    }

    /// Extract the revealed 32-byte preimage from a raw witness item, if it is a valid
    /// `v4` HTLC `Claim` witness. Used by cross-chain swap watchers and wallets to learn
    /// the Bitcoin preimage from a confirmed Supernova claim transaction.
    pub fn extract_claimed_preimage(raw_witness: &[u8]) -> Option<[u8; 32]> {
        Self::decode(raw_witness).ok()?.claimed_preimage()
    }
}

/// Standalone cryptographic verification of a `VaultSpendWitness` signature (without
/// UTXO lookup), used for mempool / P2P relay so pure `v3` Recovery Vault spends —
/// including emergency 0-delay SLH-DSA `RecoverySweep` transactions — pass
/// `Transaction::verify_signature_only()` without being rejected.
pub fn verify_vault_witness_signature_only(
    sighash: &[u8; 32],
    witness: &VaultSpendWitness,
) -> Result<(), WitnessProgramError> {
    match witness.path {
        VaultSpendPath::RecoverySweep => {
            let digest = vault_recovery_sighash(sighash);
            let ok = match witness.signer_scheme {
                SignatureSchemeType::SlhDsaVault if witness.signer_security_level == 5 => {
                    SlhDsaVaultKeyPair::verify(
                        &witness.recovery_pubkey,
                        &digest,
                        &witness.signature,
                    )
                    .map_err(|_| WitnessProgramError::VaultSignatureInvalid)?
                }
                SignatureSchemeType::Dilithium if witness.signer_security_level == 5 => {
                    verify_quantum_signature(
                        &witness.recovery_pubkey,
                        &digest,
                        &witness.signature,
                        QuantumParameters {
                            scheme: QuantumScheme::Dilithium,
                            security_level: 5,
                        },
                    )
                    .map_err(|_| WitnessProgramError::VaultSignatureInvalid)?
                }
                other => {
                    return Err(WitnessProgramError::SchemeMismatch {
                        version: 3,
                        scheme: other,
                        security_level: witness.signer_security_level,
                    });
                }
            };
            if !ok {
                return Err(WitnessProgramError::VaultSignatureInvalid);
            }
            Ok(())
        }
        VaultSpendPath::HotTimelockedSpend { .. } => {
            let digest = vault_hot_sighash(sighash);
            let ok = match witness.signer_scheme {
                SignatureSchemeType::Dilithium
                    if matches!(witness.signer_security_level, 3 | 5) =>
                {
                    verify_quantum_signature(
                        &witness.hot_pubkey,
                        &digest,
                        &witness.signature,
                        QuantumParameters {
                            scheme: QuantumScheme::Dilithium,
                            security_level: witness.signer_security_level,
                        },
                    )
                    .map_err(|_| WitnessProgramError::VaultSignatureInvalid)?
                }
                other => {
                    return Err(WitnessProgramError::SchemeMismatch {
                        version: 3,
                        scheme: other,
                        security_level: witness.signer_security_level,
                    });
                }
            };
            if !ok {
                return Err(WitnessProgramError::VaultSignatureInvalid);
            }
            Ok(())
        }
    }
}

/// Domain-separated sighash for `v3` Recovery Vault immediate offline recovery sweeps.
pub fn vault_recovery_sighash(tx_sighash: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha3_256::new();
    h.update(b"supernova-vault-v3-recovery-sweep");
    h.update(tx_sighash);
    let d = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

/// Domain-separated sighash for `v3` Recovery Vault timelocked hot-key spends.
pub fn vault_hot_sighash(tx_sighash: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha3_256::new();
    h.update(b"supernova-vault-v3-hot-timelocked");
    h.update(tx_sighash);
    let d = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

/// Which authorization branch is being exercised to spend a `v3` Timelocked Recovery Vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VaultSpendPath {
    /// Immediate 0-delay sweep by the offline SLH-DSA-256s (or ML-DSA-87) recovery key.
    RecoverySweep,
    /// Timelocked withdrawal by the hot ML-DSA key after `utxo_confirm_height + delay_blocks`.
    HotTimelockedSpend { utxo_confirm_height: u64 },
}

/// Wire witness payload carried in `TransactionInput::witness[0]` for spending a `v3` vault UTXO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSpendWitness {
    pub path: VaultSpendPath,
    pub hot_pubkey: Vec<u8>,
    pub recovery_pubkey: Vec<u8>,
    pub signer_scheme: SignatureSchemeType,
    pub signer_security_level: u8,
    pub signature: Vec<u8>,
}

/// Maximum serialized byte size of a `VaultSpendWitness` (covers ML-DSA-87 hot pk +
/// SLH-DSA-256s/ML-DSA-87 recovery pk + 29,792-byte SLH-DSA-256s signature + overhead).
pub const MAX_VAULT_WITNESS_BYTES: u64 = 64 * 1024;

impl VaultSpendWitness {
    /// Serialize this vault witness for inclusion in `TransactionInput::witness`.
    pub fn encode(&self) -> Result<Vec<u8>, WitnessProgramError> {
        bincode::serialize(self)
            .map_err(|e| WitnessProgramError::InvalidVaultWitness(e.to_string()))
    }

    /// Decode a serialized vault witness from `TransactionInput::witness[0]` with strict
    /// allocation bounds (`MAX_VAULT_WITNESS_BYTES`) and trailing-byte rejection.
    pub fn decode(bytes: &[u8]) -> Result<Self, WitnessProgramError> {
        use bincode::Options;
        if bytes.len() as u64 > MAX_VAULT_WITNESS_BYTES {
            return Err(WitnessProgramError::InvalidVaultWitness(format!(
                "VaultSpendWitness exceeds max size ({} > {})",
                bytes.len(),
                MAX_VAULT_WITNESS_BYTES
            )));
        }
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .with_limit(MAX_VAULT_WITNESS_BYTES)
            .reject_trailing_bytes()
            .deserialize(bytes)
            .map_err(|e| WitnessProgramError::InvalidVaultWitness(e.to_string()))
    }
}

/// Lifecycle state of a [`RecoveryVaultController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryVaultState {
    /// Funds sit locked under the `v3` vault descriptor.
    Vaulted,
    /// Hot key initiated unvaulting; timelock countdown is active and recovery key can override.
    Unvaulting,
    /// Terminal: hot key completed withdrawal after `delay_blocks` elapsed.
    Withdrawn,
    /// Terminal: offline recovery key swept funds with 0 delay (anti-coercion / theft override).
    Recovered,
}

/// Lifecycle controller for a vault whose delay starts when the hot key begins to withdraw.
///
/// Consensus works differently: the delay of a `v3` output counts from the block that confirmed
/// the deposit, and there is no unvaulting step on the chain. `specs/RecoveryVault.tla` models
/// the consensus rule ([`OutputDescriptor::verify_v3_vault_spend_authoritative`]), not this type.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryVaultController {
    state: RecoveryVaultState,
    delay_blocks: u64,
    unlock_height: Option<u64>,
    vault_commitment: [u8; 32],
}

impl RecoveryVaultController {
    /// Create a new vaulted UTXO controller bound to an immutable `(hot, recovery)` commitment.
    pub fn new(delay_blocks: u64, vault_commitment: [u8; 32]) -> Result<Self, WitnessProgramError> {
        if delay_blocks == 0 {
            return Err(WitnessProgramError::MalformedScript(
                "delay_blocks must be > 0".to_string(),
            ));
        }
        Ok(Self {
            state: RecoveryVaultState::Vaulted,
            delay_blocks,
            unlock_height: None,
            vault_commitment,
        })
    }

    pub fn state(&self) -> RecoveryVaultState {
        self.state
    }

    pub fn delay_blocks(&self) -> u64 {
        self.delay_blocks
    }

    pub fn unlock_height(&self) -> Option<u64> {
        self.unlock_height
    }

    pub fn vault_commitment(&self) -> &[u8; 32] {
        &self.vault_commitment
    }

    /// Returns whether transitioning from the current state to `target` is permitted.
    pub fn can_transition_to(&self, target: RecoveryVaultState) -> bool {
        matches!(
            (self.state, target),
            (RecoveryVaultState::Vaulted, RecoveryVaultState::Unvaulting)
                | (RecoveryVaultState::Vaulted, RecoveryVaultState::Recovered)
                | (RecoveryVaultState::Unvaulting, RecoveryVaultState::Withdrawn)
                | (RecoveryVaultState::Unvaulting, RecoveryVaultState::Recovered)
        )
    }

    /// Hot key initiates unvaulting at `current_height`, starting the `delay_blocks` countdown.
    pub fn begin_unvault(&mut self, current_height: u64) -> Result<u64, WitnessProgramError> {
        if self.state != RecoveryVaultState::Vaulted {
            return Err(WitnessProgramError::InvalidVaultTransition {
                from: self.state,
                to: RecoveryVaultState::Unvaulting,
            });
        }
        let unlock = current_height
            .checked_add(self.delay_blocks)
            .ok_or_else(|| {
                WitnessProgramError::InvalidVaultWitness("unlock height overflow".to_string())
            })?;
        self.state = RecoveryVaultState::Unvaulting;
        self.unlock_height = Some(unlock);
        Ok(unlock)
    }

    /// Hot key completes withdrawal ONLY after `current_height >= unlock_height`.
    pub fn complete_withdraw(&mut self, current_height: u64) -> Result<(), WitnessProgramError> {
        if self.state != RecoveryVaultState::Unvaulting {
            return Err(WitnessProgramError::InvalidVaultTransition {
                from: self.state,
                to: RecoveryVaultState::Withdrawn,
            });
        }
        let unlock = self.unlock_height.ok_or(WitnessProgramError::InvalidVaultTransition {
            from: self.state,
            to: RecoveryVaultState::Withdrawn,
        })?;
        if current_height < unlock {
            return Err(WitnessProgramError::VaultTimelockNotElapsed {
                current_height,
                unlock_height: unlock,
            });
        }
        self.state = RecoveryVaultState::Withdrawn;
        Ok(())
    }

    /// Offline SLH-DSA recovery key sweeps funds with **0 delay** from either `Vaulted`
    /// or `Unvaulting` (immediately defeating any coerced or stolen unvault attempt).
    pub fn emergency_recover(&mut self) -> Result<(), WitnessProgramError> {
        if !matches!(
            self.state,
            RecoveryVaultState::Vaulted | RecoveryVaultState::Unvaulting
        ) {
            return Err(WitnessProgramError::InvalidVaultTransition {
                from: self.state,
                to: RecoveryVaultState::Recovered,
            });
        }
        self.state = RecoveryVaultState::Recovered;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::quantum::{MLDSAPrivateKey, MLDSASecurityLevel, SlhDsaVaultKeyPair};

    #[test]
    fn test_versioned_descriptors_roundtrip_and_anti_downgrade() {
        let kp65 = MLDSAPrivateKey::from_seed(&[1u8; 32], MLDSASecurityLevel::Level3);
        let kp87 = MLDSAPrivateKey::from_seed(&[2u8; 32], MLDSASecurityLevel::Level5);
        let vault = SlhDsaVaultKeyPair::from_seed(&[3u8; 32]);

        let d0 = OutputDescriptor::p2pq_mldsa65(&kp65.public_key().bytes).unwrap();
        let d1 = OutputDescriptor::p2pq_mldsa87(&kp87.public_key().bytes).unwrap();
        let d2 = OutputDescriptor::p2pq_slhdsa_cold_vault(&vault.public_key).unwrap();
        let d3 = OutputDescriptor::p2pq_recovery_vault(
            144,
            &kp65.public_key().bytes,
            &vault.public_key,
        )
        .unwrap();

        // ScriptPubKey round-trip
        for desc in [&d0, &d1, &d2, &d3] {
            let script = desc.to_script_pubkey();
            let parsed = OutputDescriptor::from_script_pubkey(&script).unwrap();
            assert_eq!(*desc, parsed);

            // Bech32m round-trip
            let addr = desc.to_bech32m("nova").unwrap();
            assert!(addr.starts_with("nova1"));
            let (hrp, decoded) = OutputDescriptor::from_bech32m(&addr).unwrap();
            assert_eq!(hrp, "nova");
            assert_eq!(*desc, decoded);
        }

        // Valid bindings succeed
        assert!(d0
            .verify_spend_binding(SignatureSchemeType::Dilithium, 3, &kp65.public_key().bytes)
            .is_ok());
        assert!(d1
            .verify_spend_binding(SignatureSchemeType::Dilithium, 5, &kp87.public_key().bytes)
            .is_ok());
        // `SlhDsaVault` must carry fixed security_level == 5 in consensus as well as relay
        // policy, preventing third-party wtxid malleability.
        assert!(d2
            .verify_spend_binding(SignatureSchemeType::SlhDsaVault, 4, &vault.public_key)
            .is_err());
        assert!(d2
            .verify_spend_binding(SignatureSchemeType::SlhDsaVault, 0, &vault.public_key)
            .is_err());
        assert!(d2
            .verify_spend_binding(SignatureSchemeType::SlhDsaVault, 5, &vault.public_key)
            .is_ok());
        assert_eq!(d3.recovery_delay_blocks(), Some(144));

        // Anti-downgrade: attempting to spend v1 (ML-DSA-87) with ML-DSA-65 MUST fail
        assert!(matches!(
            d1.verify_spend_binding(SignatureSchemeType::Dilithium, 3, &kp65.public_key().bytes),
            Err(WitnessProgramError::SchemeMismatch { version: 1, .. })
        ));

        // Anti-downgrade: attempting to spend v2 (SLH-DSA Cold Vault) with ML-DSA MUST fail
        assert!(matches!(
            d2.verify_spend_binding(SignatureSchemeType::Dilithium, 5, &kp87.public_key().bytes),
            Err(WitnessProgramError::SchemeMismatch { version: 2, .. })
        ));

        // Reserved v4..v15 soft-fork slot round-trips cleanly
        let d7 = OutputDescriptor::reserved_soft_fork(7, vec![0xAB; 32]).unwrap();
        assert!(d7.version.is_reserved_soft_fork());
        let parsed7 = OutputDescriptor::from_script_pubkey(&d7.to_script_pubkey()).unwrap();
        assert_eq!(d7, parsed7);
    }

    #[test]
    fn test_v3_recovery_vault_full_spend_paths_and_anti_coercion() {
        use crate::consensus::capabilities::NetworkProfile::Regtest;
        use crate::types::transaction::{Transaction, TransactionInput, TransactionOutput};

        let hot_kp = MLDSAPrivateKey::from_seed(&[0xA1u8; 32], MLDSASecurityLevel::Level3);
        let recovery_kp = SlhDsaVaultKeyPair::from_seed(&[0xB2u8; 32]);
        let attacker_kp = SlhDsaVaultKeyPair::from_seed(&[0xC3u8; 32]);

        let delay_blocks = 144u32;
        let confirm_height = 1000u64;
        let vault_desc = OutputDescriptor::p2pq_recovery_vault(
            delay_blocks,
            &hot_kp.public_key().bytes,
            &recovery_kp.public_key,
        )
        .unwrap();
        let vault_prevout = TransactionOutput::new(500_000, vault_desc.to_script_pubkey());
        let spent = [vault_prevout.clone()];
        let dest_desc = OutputDescriptor::p2pq_slhdsa_cold_vault(&recovery_kp.public_key).unwrap();

        // 1. Hot-key timelocked spend attempt
        let mut hot_tx = Transaction::new(
            2,
            vec![TransactionInput::new([0x11u8; 32], 0, vec![], 0xffffffff)],
            vec![TransactionOutput::new(499_000, dest_desc.to_script_pubkey())],
            0,
        );
        let hot_sighash = vault_hot_sighash(&hot_tx.signature_hash(Regtest, &spent).unwrap());
        let hot_sig = hot_kp.sign(&hot_sighash).unwrap();
        let hot_witness = VaultSpendWitness {
            path: VaultSpendPath::HotTimelockedSpend {
                utxo_confirm_height: confirm_height,
            },
            hot_pubkey: hot_kp.public_key().bytes.clone(),
            recovery_pubkey: recovery_kp.public_key.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 3,
            signature: hot_sig.bytes,
        };
        hot_tx.inputs_mut()[0].set_witness(vec![hot_witness.encode().unwrap()]);

        let lookup = |txid: &[u8; 32], vout: u32| {
            if *txid == [0x11u8; 32] && vout == 0 {
                Some(vault_prevout.clone())
            } else {
                None
            }
        };

        let lookup_with_height = |txid: &[u8; 32], vout: u32| {
            lookup(txid, vout).map(|o| (o, Some(confirm_height)))
        };

        // P0-4 fail-closed: missing authoritative UTXO confirmation height MUST be rejected
        // even when the witness-claimed height appears elapsed.
        assert!(hot_tx.verify_authorization_at_height(Regtest, 1144, lookup).is_err());

        // Premature hot spend at height 1143 (< 1000 + 144) MUST fail closed!
        assert!(hot_tx
            .verify_authorization_with_heights(Regtest, 1143, lookup_with_height)
            .is_err());

        // Hot spend once timelock elapses at height 1144 MUST succeed with authoritative height!
        assert!(hot_tx
            .verify_authorization_with_heights(Regtest, 1144, lookup_with_height)
            .is_ok());

        // W1-05 regression: forged `utxo_confirm_height = 0` in witness MUST be rejected
        // when consensus supplies authoritative DB confirmation height (1000)!
        let mut forged_hot_tx = Transaction::new(
            2,
            vec![TransactionInput::new([0x11u8; 32], 0, vec![], 0xffffffff)],
            vec![TransactionOutput::new(499_000, dest_desc.to_script_pubkey())],
            0,
        );
        let forged_sig = hot_kp.sign(&vault_hot_sighash(&forged_hot_tx.signature_hash(Regtest, &spent).unwrap())).unwrap();
        let forged_witness = VaultSpendWitness {
            path: VaultSpendPath::HotTimelockedSpend {
                utxo_confirm_height: 0, // Forged! Real DB confirm height is 1000
            },
            hot_pubkey: hot_kp.public_key().bytes.clone(),
            recovery_pubkey: recovery_kp.public_key.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 3,
            signature: forged_sig.bytes,
        };
        forged_hot_tx.inputs_mut()[0].set_witness(vec![forged_witness.encode().unwrap()]);
        assert!(forged_hot_tx
            .verify_authorization_with_heights(Regtest, 1050, |txid, vout| {
                lookup(txid, vout).map(|o| (o, Some(confirm_height)))
            })
            .is_err());

        // 2. Emergency 0-delay SLH-DSA-256s Recovery Sweep succeeds IMMEDIATELY at height 1000
        //    AND passes mempool/relay `check_authorization_format()` without `tx.signature_data`!
        let mut rec_tx = Transaction::new(
            2,
            vec![TransactionInput::new([0x11u8; 32], 0, vec![], 0xffffffff)],
            vec![TransactionOutput::new(499_000, dest_desc.to_script_pubkey())],
            0,
        );
        let rec_sighash = vault_recovery_sighash(&rec_tx.signature_hash(Regtest, &spent).unwrap());
        let rec_sig = recovery_kp.sign(&rec_sighash).unwrap();
        let rec_witness = VaultSpendWitness {
            path: VaultSpendPath::RecoverySweep,
            hot_pubkey: hot_kp.public_key().bytes.clone(),
            recovery_pubkey: recovery_kp.public_key.clone(),
            signer_scheme: SignatureSchemeType::SlhDsaVault,
            signer_security_level: 5,
            signature: rec_sig,
        };
        rec_tx.inputs_mut()[0].set_witness(vec![rec_witness.encode().unwrap()]);
        assert!(rec_tx.check_authorization_format().is_ok());
        assert!(rec_tx.verify_authorization_at_height(Regtest, confirm_height, lookup).is_ok());

        // `SlhDsaVault` must carry fixed security_level == 5 at both relay and consensus levels
        // so nobody can relabel the security level to mutate the wtxid.
        let mut relabelled = rec_tx.clone();
        let mut witness = rec_witness.clone();
        witness.signer_security_level = 4;
        relabelled.inputs_mut()[0].set_witness(vec![witness.encode().unwrap()]);
        assert!(relabelled.check_authorization_format().is_err());
        assert!(relabelled.verify_authorization_at_height(Regtest, confirm_height, lookup).is_err());

        // 3. Key-substitution attack (attacker swaps recovery_pubkey) MUST fail CommitmentMismatch
        let bad_sig = attacker_kp.sign(&rec_sighash).unwrap();
        let bad_witness = VaultSpendWitness {
            path: VaultSpendPath::RecoverySweep,
            hot_pubkey: hot_kp.public_key().bytes.clone(),
            recovery_pubkey: attacker_kp.public_key.clone(),
            signer_scheme: SignatureSchemeType::SlhDsaVault,
            signer_security_level: 5,
            signature: bad_sig,
        };
        assert!(matches!(
            vault_desc.verify_v3_vault_spend(&rec_tx.signature_hash(Regtest, &spent).unwrap(), &bad_witness, confirm_height),
            Err(WitnessProgramError::CommitmentMismatch)
        ));

        // 4. Off-chain controller
        let commitment = vault_desc.recovery_vault_commitment_bytes().unwrap();
        let mut ctrl = RecoveryVaultController::new(144, commitment).unwrap();
        assert_eq!(ctrl.state(), RecoveryVaultState::Vaulted);
        let unlock = ctrl.begin_unvault(1000).unwrap();
        assert_eq!(unlock, 1144);
        assert!(matches!(
            ctrl.complete_withdraw(1100),
            Err(WitnessProgramError::VaultTimelockNotElapsed { .. })
        ));
        // Coercion detected during unvaulting -> immediate recovery overrides unvault!
        ctrl.emergency_recover().unwrap();
        assert_eq!(ctrl.state(), RecoveryVaultState::Recovered);
        // Terminal mutual exclusion: cannot withdraw after Recovered
        assert!(ctrl.complete_withdraw(2000).is_err());
    }

    /// Checks the consensus rule against the trace that conforms to `specs/RecoveryVault.tla`.
    #[test]
    fn vault_spends_take_the_steps_of_the_formal_model() {
        let hot = MLDSAPrivateKey::from_seed(&[0xA1u8; 32], MLDSASecurityLevel::Level3);
        let recovery = SlhDsaVaultKeyPair::from_seed(&[0xB2u8; 32]);
        let thief = SlhDsaVaultKeyPair::from_seed(&[0xC3u8; 32]);
        let vault = OutputDescriptor::p2pq_recovery_vault(
            2,
            &hot.public_key().bytes,
            &recovery.public_key,
        )
        .unwrap();
        let sighash = [7u8; 32];
        let withdraw = |claimed: u64, height: u64, confirmed: u64| {
            let witness = VaultSpendWitness {
                path: VaultSpendPath::HotTimelockedSpend { utxo_confirm_height: claimed },
                hot_pubkey: hot.public_key().bytes.clone(),
                recovery_pubkey: recovery.public_key.clone(),
                signer_scheme: SignatureSchemeType::Dilithium,
                signer_security_level: 3,
                signature: hot.sign(&vault_hot_sighash(&sighash)).unwrap().bytes,
            };
            vault
                .verify_v3_vault_spend_authoritative(&sighash, &witness, height, Some(confirmed))
                .is_ok()
        };
        let sweep = |key: &SlhDsaVaultKeyPair, height: u64, confirmed: u64| {
            let witness = VaultSpendWitness {
                path: VaultSpendPath::RecoverySweep,
                hot_pubkey: hot.public_key().bytes.clone(),
                recovery_pubkey: key.public_key.clone(),
                signer_scheme: SignatureSchemeType::SlhDsaVault,
                signer_security_level: 5,
                signature: key.sign(&vault_recovery_sighash(&sighash)).unwrap(),
            };
            vault
                .verify_v3_vault_spend_authoritative(&sighash, &witness, height, Some(confirmed))
                .is_ok()
        };
        let state = |name: &str, height: u64, confirmed: u64, premature: bool, foreign: bool| {
            format!(
                "\"state\":{{\"vaultState\":\"{name}\",\"height\":{height},\
                 \"confirmHeight\":{confirmed},\"withdrawn\":{},\"recovered\":{},\
                 \"prematureHotWithdraw\":{premature},\"recoveryKeyMutated\":{foreign}}}}}",
                name == "Withdrawn",
                name == "Recovered",
            )
        };

        let mut trace = vec![format!("{{{}", state("Unconfirmed", 1, 0, false, false))];
        let mut add = |action: &str, state: String| {
            trace.push(format!("{{\"action\":\"{action}\",{state}"));
        };
        // The deposit confirms at height 1. The hot key tries in every later block.
        let mut height = 2;
        add("Confirm", state("Vaulted", height, 1, false, false));
        let forged = (0..=6).any(|claimed| claimed != 1 && withdraw(claimed, height, 1));
        while !withdraw(1, height, 1) {
            height += 1;
            add("AdvanceBlock", state("Vaulted", height, 1, false, false));
        }
        add("HotWithdraw", state("Withdrawn", height, 1, height < 3 || forged, false));
        // The same deposit again after a reorg, but now the owner sweeps it at once.
        add("Reorg", state("Unconfirmed", 1, 0, false, false));
        add("Confirm", state("Vaulted", 2, 1, false, false));
        assert!(sweep(&recovery, 2, 1));
        add("RecoverySweep", state("Recovered", 2, 1, false, sweep(&thief, 2, 1)));

        let recorded = include_str!("../../../specs/traces/RecoveryVault.withdraw_and_sweep.jsonl");
        assert_eq!(trace.join("\n"), recorded.trim_end());
    }

    #[test]
    fn test_v4_sha256_htlc_claim_refund_and_anti_malleability() {
        use crate::consensus::capabilities::NetworkProfile::Regtest;
        use crate::types::transaction::{Transaction, TransactionInput, TransactionOutput};

        let claimer = MLDSAPrivateKey::from_seed(&[0xD1u8; 32], MLDSASecurityLevel::Level5);
        let refunder = MLDSAPrivateKey::from_seed(&[0xE2u8; 32], MLDSASecurityLevel::Level3);
        let attacker = MLDSAPrivateKey::from_seed(&[0xF3u8; 32], MLDSASecurityLevel::Level5);

        let preimage = [0x42u8; 32];
        let wrong_preimage = [0x99u8; 32];
        let hashlock = htlc_sha256_hashlock(&preimage);
        let refund_delay = 144u32;
        let confirm_height = 500u64;

        let htlc_desc = OutputDescriptor::p2pq_htlc_sha256_from_pubkeys(
            refund_delay,
            hashlock,
            &claimer.public_key().bytes,
            &refunder.public_key().bytes,
        )
        .unwrap();

        // Wire + Bech32m round-trip
        let script = htlc_desc.to_script_pubkey();
        assert_eq!(script.len(), 38);
        assert_eq!(script[0], 0x04);
        assert_eq!(script[1], 0x24);
        assert_eq!(OutputDescriptor::from_script_pubkey(&script).unwrap(), htlc_desc);
        let addr = htlc_desc.to_bech32m("nova").unwrap();
        let (hrp, decoded) = OutputDescriptor::from_bech32m(&addr).unwrap();
        assert_eq!(hrp, "nova");
        assert_eq!(decoded, htlc_desc);
        assert_eq!(htlc_desc.htlc_refund_delay_blocks(), Some(refund_delay));

        // Zero delay must be rejected
        assert!(OutputDescriptor::p2pq_htlc_sha256_from_pubkeys(
            0,
            hashlock,
            &claimer.public_key().bytes,
            &refunder.public_key().bytes,
        )
        .is_err());

        let htlc_prevout = TransactionOutput::new(100_000_000, script);
        let spent = [htlc_prevout.clone()];
        let dest = OutputDescriptor::p2pq_mldsa87(&claimer.public_key().bytes)
            .unwrap()
            .to_script_pubkey();

        let lookup = |txid: &[u8; 32], vout: u32| {
            if *txid == [0x22u8; 32] && vout == 0 {
                Some(htlc_prevout.clone())
            } else {
                None
            }
        };
        let lookup_with_height = |txid: &[u8; 32], vout: u32| {
            lookup(txid, vout).map(|o| (o, Some(confirm_height)))
        };

        // 1. Valid Claim with correct SHA-256 preimage succeeds immediately at height 500
        let mut claim_tx = Transaction::new(
            2,
            vec![TransactionInput::new([0x22u8; 32], 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(99_900_000, dest.clone())],
            0,
        );
        let claim_digest =
            htlc_claim_sighash(&claim_tx.signature_hash(Regtest, &spent).unwrap(), &preimage);
        let claim_sig = claimer.sign(&claim_digest).unwrap();
        let claim_witness = HtlcSpendWitness {
            path: HtlcSpendPath::Claim {
                preimage,
                refund_pubkey_hash: pq_pubkey_commitment(&refunder.public_key().bytes),
            },
            signer_pubkey: claimer.public_key().bytes.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 5,
            signature: claim_sig.bytes,
        };
        let raw_claim = claim_witness.encode().unwrap();
        assert_eq!(HtlcSpendWitness::extract_claimed_preimage(&raw_claim), Some(preimage));
        claim_tx.inputs_mut()[0].set_witness(vec![raw_claim]);
        assert!(claim_tx.check_authorization_format().is_ok());
        assert!(!claim_tx.spends_reserved_soft_fork(lookup));
        assert!(claim_tx
            .verify_authorization_with_heights(Regtest, confirm_height, lookup_with_height)
            .is_ok());

        // 2. Wrong preimage MUST fail CommitmentMismatch
        let bad_digest = htlc_claim_sighash(
            &claim_tx.signature_hash(Regtest, &spent).unwrap(),
            &wrong_preimage,
        );
        let bad_witness = HtlcSpendWitness {
            path: HtlcSpendPath::Claim {
                preimage: wrong_preimage,
                refund_pubkey_hash: pq_pubkey_commitment(&refunder.public_key().bytes),
            },
            signer_pubkey: claimer.public_key().bytes.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 5,
            signature: claimer.sign(&bad_digest).unwrap().bytes,
        };
        assert!(matches!(
            htlc_desc.verify_v4_htlc_spend_authoritative(
                &claim_tx.signature_hash(Regtest, &spent).unwrap(),
                &bad_witness,
                confirm_height,
                Some(confirm_height),
            ),
            Err(WitnessProgramError::CommitmentMismatch)
        ));

        // 3. Attacker who knows preimage but NOT claimer's key MUST fail CommitmentMismatch
        let thief_witness = HtlcSpendWitness {
            path: HtlcSpendPath::Claim {
                preimage,
                refund_pubkey_hash: pq_pubkey_commitment(&refunder.public_key().bytes),
            },
            signer_pubkey: attacker.public_key().bytes.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 5,
            signature: attacker.sign(&claim_digest).unwrap().bytes,
        };
        assert!(matches!(
            htlc_desc.verify_v4_htlc_spend_authoritative(
                &claim_tx.signature_hash(Regtest, &spent).unwrap(),
                &thief_witness,
                confirm_height,
                Some(confirm_height),
            ),
            Err(WitnessProgramError::CommitmentMismatch)
        ));

        // 4. Refund path: fail-closed before delay, fail-closed without authoritative height,
        //    fail-closed on forged utxo_confirm_height, succeed at confirm_height + refund_delay
        let mut refund_tx = Transaction::new(
            2,
            vec![TransactionInput::new([0x22u8; 32], 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(99_900_000, dest)],
            0,
        );
        let refund_digest =
            htlc_refund_sighash(&refund_tx.signature_hash(Regtest, &spent).unwrap(), &hashlock);
        let refund_witness = HtlcSpendWitness {
            path: HtlcSpendPath::Refund {
                hashlock,
                claim_pubkey_hash: pq_pubkey_commitment(&claimer.public_key().bytes),
                utxo_confirm_height: confirm_height,
            },
            signer_pubkey: refunder.public_key().bytes.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 3,
            signature: refunder.sign(&refund_digest).unwrap().bytes,
        };
        assert_eq!(refund_witness.claimed_preimage(), None);
        refund_tx.inputs_mut()[0].set_witness(vec![refund_witness.encode().unwrap()]);
        assert!(refund_tx.check_authorization_format().is_ok());

        // Missing authoritative height -> fail closed
        assert!(refund_tx
            .verify_authorization_at_height(Regtest, confirm_height + refund_delay as u64, lookup)
            .is_err());
        // Premature refund at confirm_height + refund_delay - 1 -> fail closed
        assert!(refund_tx
            .verify_authorization_with_heights(
                Regtest,
                confirm_height + refund_delay as u64 - 1,
                lookup_with_height,
            )
            .is_err());
        // Valid refund at confirm_height + refund_delay -> OK!
        assert!(refund_tx
            .verify_authorization_with_heights(
                Regtest,
                confirm_height + refund_delay as u64,
                lookup_with_height,
            )
            .is_ok());

        // Forged witness utxo_confirm_height = 0 MUST fail even before timeout
        let mut forged_refund = refund_witness.clone();
        forged_refund.path = HtlcSpendPath::Refund {
            hashlock,
            claim_pubkey_hash: pq_pubkey_commitment(&claimer.public_key().bytes),
            utxo_confirm_height: 0,
        };
        assert!(htlc_desc
            .verify_v4_htlc_spend_authoritative(
                &refund_tx.signature_hash(Regtest, &spent).unwrap(),
                &forged_refund,
                confirm_height + 10,
                Some(confirm_height),
            )
            .is_err());

        // Relabelled security_level MUST fail relay & consensus (anti-malleability)
        let mut relabelled = claim_tx.clone();
        let mut bad_level = claim_witness;
        bad_level.signer_security_level = 3; // pubkey is ML-DSA-87!
        relabelled.inputs_mut()[0].set_witness(vec![bad_level.encode().unwrap()]);
        assert!(relabelled.check_authorization_format().is_err());
        assert!(relabelled
            .verify_authorization_with_heights(Regtest, confirm_height, lookup_with_height)
            .is_err());
    }

    /// Checks the `v4` SHA-256 HTLC consensus rule against the trace that conforms to
    /// `specs/AtomicSwapHTLC.tla`.
    #[test]
    fn htlc_v4_spends_take_the_steps_of_the_formal_model() {
        let claimer = MLDSAPrivateKey::from_seed(&[0xD1u8; 32], MLDSASecurityLevel::Level3);
        let refunder = MLDSAPrivateKey::from_seed(&[0xE2u8; 32], MLDSASecurityLevel::Level3);
        let preimage = [0x42u8; 32];
        let bad_preimage = [0x00u8; 32];
        let hashlock = htlc_sha256_hashlock(&preimage);
        let claim_pk_hash = pq_pubkey_commitment(&claimer.public_key().bytes);
        let refund_pk_hash = pq_pubkey_commitment(&refunder.public_key().bytes);

        let htlc = OutputDescriptor::p2pq_htlc_sha256(2, hashlock, claim_pk_hash, refund_pk_hash)
            .unwrap();
        let sighash = [9u8; 32];

        let try_claim = |secret: [u8; 32], height: u64, confirmed: u64| {
            let digest = htlc_claim_sighash(&sighash, &secret);
            let witness = HtlcSpendWitness {
                path: HtlcSpendPath::Claim {
                    preimage: secret,
                    refund_pubkey_hash: refund_pk_hash,
                },
                signer_pubkey: claimer.public_key().bytes.clone(),
                signer_scheme: SignatureSchemeType::Dilithium,
                signer_security_level: 3,
                signature: claimer.sign(&digest).unwrap().bytes,
            };
            htlc.verify_v4_htlc_spend_authoritative(&sighash, &witness, height, Some(confirmed))
                .is_ok()
        };
        let try_refund = |claimed_confirm: u64, height: u64, confirmed: u64| {
            let digest = htlc_refund_sighash(&sighash, &hashlock);
            let witness = HtlcSpendWitness {
                path: HtlcSpendPath::Refund {
                    hashlock,
                    claim_pubkey_hash: claim_pk_hash,
                    utxo_confirm_height: claimed_confirm,
                },
                signer_pubkey: refunder.public_key().bytes.clone(),
                signer_scheme: SignatureSchemeType::Dilithium,
                signer_security_level: 3,
                signature: refunder.sign(&digest).unwrap().bytes,
            };
            htlc.verify_v4_htlc_spend_authoritative(&sighash, &witness, height, Some(confirmed))
                .is_ok()
        };

        let state = |swap: &str,
                     htlc_st: &str,
                     height: u64,
                     confirmed: u64,
                     claimed: bool,
                     refunded: bool,
                     premature: bool,
                     bad_pre: bool| {
            format!(
                "\"state\":{{\"swapState\":\"{swap}\",\"htlcState\":\"{htlc_st}\",\
                 \"height\":{height},\"confirmHeight\":{confirmed},\"claimed\":{claimed},\
                 \"refunded\":{refunded},\"prematureRefund\":{premature},\
                 \"badPreimageAccepted\":{bad_pre}}}}}"
            )
        };

        let mut trace = vec![format!(
            "{{{}",
            state("Initializing", "Created", 1, 0, false, false, false, false)
        )];
        let mut add = |action: &str, st: String| {
            trace.push(format!("{{\"action\":\"{action}\",{st}"));
        };

        // Branch 1: Fund at height 1 (next block height = 2), reject bad preimage, claim with real preimage.
        let mut height = 2u64;
        add(
            "FundHtlc",
            state("Funded", "Funded", height, 1, false, false, false, false),
        );
        let bad_accepted = try_claim(bad_preimage, height, 1);
        assert!(!bad_accepted);
        assert!(try_claim(preimage, height, 1));
        add(
            "ClaimSwap",
            state("Claimed", "Claimed", height, 1, true, false, false, bad_accepted),
        );

        // Branch 2: Reorg back, re-fund at height 1, verify forged/premature refund rejected,
        // advance blocks until delay elapses, mark expired, and refund cleanly.
        add(
            "Reorg",
            state("Initializing", "Created", 1, 0, false, false, false, false),
        );
        height = 2;
        add(
            "FundHtlc",
            state("Funded", "Funded", height, 1, false, false, false, false),
        );
        let forged = (0..=6).any(|claimed| claimed != 1 && try_refund(claimed, height, 1));
        assert!(!forged);
        while !try_refund(1, height, 1) {
            height += 1;
            add(
                "AdvanceBlock",
                state("Funded", "Funded", height, 1, false, false, false, false),
            );
        }
        add(
            "ExpireHtlc",
            state("Funded", "Expired", height, 1, false, false, false, false),
        );
        add(
            "RefundSwap",
            state(
                "Refunded",
                "Refunded",
                height,
                1,
                false,
                true,
                height < 3 || forged,
                false,
            ),
        );

        let recorded = include_str!("../../../specs/traces/AtomicSwapHTLC.v4_consensus.jsonl");
        assert_eq!(trace.join("\n"), recorded.trim_end());
    }
}
