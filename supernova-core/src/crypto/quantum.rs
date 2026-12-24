// Quantum-resistant cryptography module
// Implements finalized NIST post-quantum signature standards:
// - NIST FIPS 204: ML-DSA-44 / ML-DSA-65 / ML-DSA-87 (Module-Lattice Digital Signature)
// - NIST FIPS 205: SLH-DSA-SHAKE-128f / 192f / 256f / 256s (Stateless Hash-Based Signature)
// - Falcon (pre-FIPS 206) & Hybrid classical + ML-DSA modes

use fips204::traits::{
    KeyGen as MlDsaKeyGen, SerDes as MlDsaSerDes, Signer as MlDsaSigner, Verifier as MlDsaVerifier,
};
use fips204::{ml_dsa_44, ml_dsa_65, ml_dsa_87};
use fips205::traits::{
    KeyGen as SlhDsaKeyGen, SerDes as SlhDsaSerDes, Signer as SlhDsaSigner,
    Verifier as SlhDsaVerifier,
};
use fips205::{
    slh_dsa_shake_128f, slh_dsa_shake_192f, slh_dsa_shake_256f, slh_dsa_shake_256s,
};
use rand::{CryptoRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sha3::Sha3_512;
use std::collections::HashSet;
use std::fmt;
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Canonical empty context string per NIST FIPS 204 §5.2 & FIPS 205 §10.2
/// (pure ML-DSA / SLH-DSA for maximum hardware-wallet & HSM interoperability).
const FIPS_PURE_CONTEXT: &[u8] = b"";

/// Finalized NIST FIPS 204 ML-DSA byte sizes.
pub const ML_DSA_44_PK_LEN: usize = ml_dsa_44::PK_LEN;
pub const ML_DSA_44_SK_LEN: usize = ml_dsa_44::SK_LEN;
pub const ML_DSA_44_SIG_LEN: usize = ml_dsa_44::SIG_LEN;
pub const ML_DSA_65_PK_LEN: usize = ml_dsa_65::PK_LEN;
pub const ML_DSA_65_SK_LEN: usize = ml_dsa_65::SK_LEN;
pub const ML_DSA_65_SIG_LEN: usize = ml_dsa_65::SIG_LEN;
pub const ML_DSA_87_PK_LEN: usize = ml_dsa_87::PK_LEN;
pub const ML_DSA_87_SK_LEN: usize = ml_dsa_87::SK_LEN;
pub const ML_DSA_87_SIG_LEN: usize = ml_dsa_87::SIG_LEN;

/// Finalized NIST FIPS 205 SLH-DSA byte sizes (SHAKE parameter sets).
pub const SLH_DSA_128F_PK_LEN: usize = slh_dsa_shake_128f::PK_LEN;
pub const SLH_DSA_128F_SK_LEN: usize = slh_dsa_shake_128f::SK_LEN;
pub const SLH_DSA_128F_SIG_LEN: usize = slh_dsa_shake_128f::SIG_LEN;
pub const SLH_DSA_192F_PK_LEN: usize = slh_dsa_shake_192f::PK_LEN;
pub const SLH_DSA_192F_SK_LEN: usize = slh_dsa_shake_192f::SK_LEN;
pub const SLH_DSA_192F_SIG_LEN: usize = slh_dsa_shake_192f::SIG_LEN;
pub const SLH_DSA_256F_PK_LEN: usize = slh_dsa_shake_256f::PK_LEN;
pub const SLH_DSA_256F_SK_LEN: usize = slh_dsa_shake_256f::SK_LEN;
pub const SLH_DSA_256F_SIG_LEN: usize = slh_dsa_shake_256f::SIG_LEN;
/// Compact Level-5 hash-only Cold Vault parameter set (SLH-DSA-SHAKE-256s: 29,792-byte sig).
pub const SLH_DSA_256S_PK_LEN: usize = slh_dsa_shake_256s::PK_LEN;
pub const SLH_DSA_256S_SK_LEN: usize = slh_dsa_shake_256s::SK_LEN;
pub const SLH_DSA_256S_SIG_LEN: usize = slh_dsa_shake_256s::SIG_LEN;

// Log security warning on first use
use std::sync::Once;
static INIT: Once = Once::new();
use crate::crypto::falcon_real::FalconError;

use crate::validation::SecurityLevel;

// Add secp256k1 and ed25519 dependencies
use ed25519_dalek::{Signer, SigningKey as Ed25519Keypair, Verifier, VerifyingKey};
use secp256k1::{Message as Secp256k1Message, Secp256k1};

// Export signature types for compatibility
pub type FalconSignature = Vec<u8>;
pub type SPHINCSSignature = Vec<u8>;
pub type ECDSASignature = secp256k1::ecdsa::Signature;

/// Map the project-wide `security_level: u8` convention (see
/// `SecurityLevel::from`) onto Falcon's two NIST parameter sets.
///
/// Falcon only defines NIST level 1 (Falcon-512) and level 5 (Falcon-1024) —
/// unlike Dilithium/SPHINCS+ there is no distinct "Medium" parameter set —
/// so `SecurityLevel::Low` maps to Falcon-512 and every other tier
/// (Medium/High/Standard/Enhanced/Maximum) maps to Falcon-1024. This mirrors
/// how Dilithium/SPHINCS+/Hybrid all tolerate the shared default
/// `security_level` of 3 (Medium) via `SecurityLevel::from(u8)` instead of
/// erroring on it, so `QuantumParameters::new(QuantumScheme::Falcon)`
/// behaves consistently with the other schemes under default construction.
fn falcon_security_level_for(
    security_level: u8,
) -> Result<crate::crypto::falcon_real::FalconSecurityLevel, FalconError> {
    use crate::crypto::falcon_real::FalconSecurityLevel;
    let nist_level = match SecurityLevel::from(security_level) {
        SecurityLevel::Low => 1,
        _ => 5,
    };
    FalconSecurityLevel::from_level(nist_level)
}

/// Classical cryptographic schemes for hybrid quantum signatures
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum ClassicalScheme {
    /// secp256k1 curve (widely used)
    Secp256k1,
    /// Ed25519 curve (used in many modern cryptographic systems)
    Ed25519,
}

/// Quantum-resistant cryptographic schemes
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum QuantumScheme {
    /// CRYSTALS-Dilithium signature scheme
    Dilithium,
    /// FALCON signature scheme
    Falcon,
    /// SPHINCS+ signature scheme
    SphincsPlus,
    /// Hybrid scheme (classical + post-quantum)
    Hybrid(ClassicalScheme),
}

/// Parameters for quantum signatures
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuantumParameters {
    /// The quantum signature scheme to use
    pub scheme: QuantumScheme,
    /// Security level (higher = more secure but larger signatures)
    pub security_level: u8,
}

/// A quantum-resistant key pair
///
/// SECURITY: Implements ZeroizeOnDrop to securely erase secret key material
/// from memory when the key pair is dropped.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct QuantumKeyPair {
    /// The public key
    #[zeroize(skip)]
    pub public_key: Vec<u8>,
    /// The private key (sensitive information)
    /// SECURITY: Zeroized on drop to prevent memory leakage
    pub secret_key: Vec<u8>,
    /// Parameters used for this key pair
    #[zeroize(skip)]
    pub parameters: QuantumParameters,
}

/// A quantum-resistant signature
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuantumSignature {
    /// The signature bytes
    pub signature: Vec<u8>,
    /// Parameters used for this signature
    pub parameters: QuantumParameters,
}

/// Public key variants for different quantum schemes
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuantumPublicKey {
    /// Dilithium public key
    Dilithium(Vec<u8>),
    /// Falcon public key
    Falcon(Vec<u8>),
    /// Sphincs+ public key
    Sphincs(Vec<u8>),
    /// Hybrid public key (classical + quantum)
    Hybrid(ClassicalScheme, Vec<u8>, Vec<u8>),
}

/// Secret key variants for different quantum schemes
///
/// SECURITY: Implements Drop with zeroization to securely erase secret keys
/// from memory when dropped.
#[derive(Clone, Serialize, Deserialize)]
pub enum QuantumSecretKey {
    /// Dilithium secret key
    Dilithium(Vec<u8>),
    /// Falcon secret key
    Falcon(Vec<u8>),
    /// Sphincs+ secret key
    Sphincs(Vec<u8>),
    /// Hybrid secret key (classical + quantum)
    Hybrid(ClassicalScheme, Vec<u8>, Vec<u8>),
}

impl Drop for QuantumSecretKey {
    fn drop(&mut self) {
        match self {
            Self::Dilithium(ref mut key) => key.zeroize(),
            Self::Falcon(ref mut key) => key.zeroize(),
            Self::Sphincs(ref mut key) => key.zeroize(),
            Self::Hybrid(_, ref mut classical, ref mut quantum) => {
                classical.zeroize();
                quantum.zeroize();
            }
        }
    }
}

/// ML-DSA (Module-Lattice Digital Signature Algorithm) public key
/// This is the NIST standardized version of Dilithium
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MLDSAPublicKey {
    pub bytes: Vec<u8>,
    pub security_level: MLDSASecurityLevel,
}

/// ML-DSA signature
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MLDSASignature {
    pub bytes: Vec<u8>,
}

/// ML-DSA private key
///
/// SECURITY: Implements ZeroizeOnDrop to securely erase secret key material
/// from memory when dropped.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct MLDSAPrivateKey {
    /// SECURITY: Zeroized on drop
    secret_bytes: Vec<u8>,
    #[zeroize(skip)]
    public_key: MLDSAPublicKey,
}

/// ML-DSA security levels (matching Dilithium)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MLDSASecurityLevel {
    /// ML-DSA-44 (NIST Level 2)
    Level2,
    /// ML-DSA-65 (NIST Level 3)
    #[default]
    Level3,
    /// ML-DSA-87 (NIST Level 5)
    Level5,
}

/// Returns `true` if `pk` is a degenerate ML-DSA public key whose `t1` polynomial vector
/// (`pk[32..]`) is all zero. Per FIPS 204, `t1 == 0` collapses `Az - c·t1·2^d` to `Az` and
/// allows trivial universal forgeries on any verifier that only checks key length.
pub fn is_degenerate_mldsa_pubkey(pk: &[u8]) -> bool {
    pk.len() <= 32 || pk[32..].iter().all(|&b| b == 0)
}

impl Default for MLDSAPublicKey {
    fn default() -> Self {
        // Fill with 0x55 rather than 0x00 so an uninitialized placeholder can never form
        // a degenerate `t1 = 0` public key that accepts trivial FIPS 204 forgeries.
        Self {
            bytes: vec![0x55u8; ML_DSA_65_PK_LEN], // ML-DSA-65 public key size (1952 bytes)
            security_level: MLDSASecurityLevel::default(),
        }
    }
}

/// Internal helper: expand a 32-byte master seed into three independent
/// `N`-byte seeds `(sk_seed, sk_prf, pk_seed)` for deterministic NIST FIPS 205
/// SLH-DSA key generation via domain-separated SHA3-512.
fn expand_slh_dsa_seeds<const N: usize>(seed: &[u8; 32], domain: &[u8]) -> ([u8; N], [u8; N], [u8; N]) {
    let mut h1 = Sha3_512::new();
    h1.update(b"supernova-fips205-slhdsa-keygen-v1");
    h1.update(domain);
    h1.update(b"sk_seed");
    h1.update(seed);
    let d1 = h1.finalize();

    let mut h2 = Sha3_512::new();
    h2.update(b"supernova-fips205-slhdsa-keygen-v1");
    h2.update(domain);
    h2.update(b"sk_prf");
    h2.update(seed);
    let d2 = h2.finalize();

    let mut h3 = Sha3_512::new();
    h3.update(b"supernova-fips205-slhdsa-keygen-v1");
    h3.update(domain);
    h3.update(b"pk_seed");
    h3.update(seed);
    let d3 = h3.finalize();

    let mut sk_seed = [0u8; N];
    let mut sk_prf = [0u8; N];
    let mut pk_seed = [0u8; N];
    sk_seed.copy_from_slice(&d1[..N]);
    sk_prf.copy_from_slice(&d2[..N]);
    pk_seed.copy_from_slice(&d3[..N]);
    (sk_seed, sk_prf, pk_seed)
}

/// Isolated non-inlined FIPS 205 SLH-DSA sign/verify helpers so large signature
/// byte arrays (17 KB – 50 KB) never accumulate in a single stack frame on
/// async worker threads or test threads.
#[inline(never)]
fn slh_dsa_128f_sign(secret_key: &[u8], message: &[u8]) -> Result<Vec<u8>, QuantumError> {
    let sk_arr: [u8; SLH_DSA_128F_SK_LEN] = secret_key.try_into().map_err(|_| {
        QuantumError::InvalidKey(format!(
            "Invalid SLH-DSA-128f secret key length: expected {}, got {}",
            SLH_DSA_128F_SK_LEN,
            secret_key.len()
        ))
    })?;
    let sk = slh_dsa_shake_128f::PrivateKey::try_from_bytes(sk_arr)
        .map_err(|e| QuantumError::InvalidKey(format!("Invalid SLH-DSA-128f secret key: {}", e)))?;
    let sig = Box::new(
        sk.try_sign(message, FIPS_PURE_CONTEXT, true)
            .map_err(|e| QuantumError::SigningFailed(format!("SLH-DSA-128f sign failed: {}", e)))?,
    );
    Ok(sig.to_vec())
}

#[inline(never)]
fn slh_dsa_192f_sign(secret_key: &[u8], message: &[u8]) -> Result<Vec<u8>, QuantumError> {
    let sk_arr: [u8; SLH_DSA_192F_SK_LEN] = secret_key.try_into().map_err(|_| {
        QuantumError::InvalidKey(format!(
            "Invalid SLH-DSA-192f secret key length: expected {}, got {}",
            SLH_DSA_192F_SK_LEN,
            secret_key.len()
        ))
    })?;
    let sk = slh_dsa_shake_192f::PrivateKey::try_from_bytes(sk_arr)
        .map_err(|e| QuantumError::InvalidKey(format!("Invalid SLH-DSA-192f secret key: {}", e)))?;
    let sig = Box::new(
        sk.try_sign(message, FIPS_PURE_CONTEXT, true)
            .map_err(|e| QuantumError::SigningFailed(format!("SLH-DSA-192f sign failed: {}", e)))?,
    );
    Ok(sig.to_vec())
}

#[inline(never)]
fn slh_dsa_256f_sign(secret_key: &[u8], message: &[u8]) -> Result<Vec<u8>, QuantumError> {
    let sk_arr: [u8; SLH_DSA_256F_SK_LEN] = secret_key.try_into().map_err(|_| {
        QuantumError::InvalidKey(format!(
            "Invalid SLH-DSA-256f secret key length: expected {}, got {}",
            SLH_DSA_256F_SK_LEN,
            secret_key.len()
        ))
    })?;
    let sk = slh_dsa_shake_256f::PrivateKey::try_from_bytes(sk_arr)
        .map_err(|e| QuantumError::InvalidKey(format!("Invalid SLH-DSA-256f secret key: {}", e)))?;
    let sig = Box::new(
        sk.try_sign(message, FIPS_PURE_CONTEXT, true)
            .map_err(|e| QuantumError::SigningFailed(format!("SLH-DSA-256f sign failed: {}", e)))?,
    );
    Ok(sig.to_vec())
}

#[inline(never)]
fn slh_dsa_128f_verify(
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<bool, QuantumError> {
    let pk_arr: [u8; SLH_DSA_128F_PK_LEN] = public_key.try_into().map_err(|_| {
        QuantumError::InvalidKey(format!(
            "Invalid SLH-DSA-128f public key length: expected {}, got {}",
            SLH_DSA_128F_PK_LEN,
            public_key.len()
        ))
    })?;
    let sig_arr: &[u8; SLH_DSA_128F_SIG_LEN] = signature.try_into().map_err(|_| {
        QuantumError::InvalidSignature(format!(
            "Invalid SLH-DSA-128f signature length: expected {}, got {}",
            SLH_DSA_128F_SIG_LEN,
            signature.len()
        ))
    })?;
    let pk = slh_dsa_shake_128f::PublicKey::try_from_bytes(pk_arr)
        .map_err(|e| QuantumError::InvalidKey(format!("Invalid SLH-DSA-128f public key: {}", e)))?;
    Ok(pk.verify(message, sig_arr, FIPS_PURE_CONTEXT))
}

#[inline(never)]
fn slh_dsa_192f_verify(
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<bool, QuantumError> {
    let pk_arr: [u8; SLH_DSA_192F_PK_LEN] = public_key.try_into().map_err(|_| {
        QuantumError::InvalidKey(format!(
            "Invalid SLH-DSA-192f public key length: expected {}, got {}",
            SLH_DSA_192F_PK_LEN,
            public_key.len()
        ))
    })?;
    let sig_arr: &[u8; SLH_DSA_192F_SIG_LEN] = signature.try_into().map_err(|_| {
        QuantumError::InvalidSignature(format!(
            "Invalid SLH-DSA-192f signature length: expected {}, got {}",
            SLH_DSA_192F_SIG_LEN,
            signature.len()
        ))
    })?;
    let pk = slh_dsa_shake_192f::PublicKey::try_from_bytes(pk_arr)
        .map_err(|e| QuantumError::InvalidKey(format!("Invalid SLH-DSA-192f public key: {}", e)))?;
    Ok(pk.verify(message, sig_arr, FIPS_PURE_CONTEXT))
}

#[inline(never)]
fn slh_dsa_256f_verify(
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<bool, QuantumError> {
    let pk_arr: [u8; SLH_DSA_256F_PK_LEN] = public_key.try_into().map_err(|_| {
        QuantumError::InvalidKey(format!(
            "Invalid SLH-DSA-256f public key length: expected {}, got {}",
            SLH_DSA_256F_PK_LEN,
            public_key.len()
        ))
    })?;
    let sig_arr: &[u8; SLH_DSA_256F_SIG_LEN] = signature.try_into().map_err(|_| {
        QuantumError::InvalidSignature(format!(
            "Invalid SLH-DSA-256f signature length: expected {}, got {}",
            SLH_DSA_256F_SIG_LEN,
            signature.len()
        ))
    })?;
    let pk = slh_dsa_shake_256f::PublicKey::try_from_bytes(pk_arr)
        .map_err(|e| QuantumError::InvalidKey(format!("Invalid SLH-DSA-256f public key: {}", e)))?;
    Ok(pk.verify(message, sig_arr, FIPS_PURE_CONTEXT))
}

/// First-class NIST FIPS 205 `SLH-DSA-SHAKE-256s` Hash-Only Cold Vault keypair.
///
/// Relies **exclusively on SHAKE-256 / Keccak hash security** (zero lattice assumptions),
/// giving long-term store-of-value holders a native cryptographic hedge against any
/// future lattice breakthrough while keeping signatures compact (29,792 bytes vs 49,856 for 256f).
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct SlhDsaVaultKeyPair {
    #[zeroize(skip)]
    pub public_key: Vec<u8>,
    pub secret_key: Vec<u8>,
}

impl fmt::Debug for SlhDsaVaultKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlhDsaVaultKeyPair")
            .field("public_key", &hex::encode(&self.public_key))
            .field("secret_key", &"[REDACTED]")
            .finish()
    }
}

impl SlhDsaVaultKeyPair {
    /// Generate a fresh SLH-DSA-SHAKE-256s Cold Vault keypair from OS entropy.
    pub fn generate() -> Result<Self, QuantumError> {
        let (pk, sk) = slh_dsa_shake_256s::KG::try_keygen()
            .map_err(|e| QuantumError::KeyGenerationFailed(format!("SLH-DSA-256s keygen: {}", e)))?;
        Ok(Self {
            public_key: pk.into_bytes().to_vec(),
            secret_key: sk.into_bytes().to_vec(),
        })
    }

    /// Deterministically derive an SLH-DSA-SHAKE-256s Cold Vault keypair from a 32-byte seed.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let (sk_seed, sk_prf, pk_seed) = expand_slh_dsa_seeds::<32>(seed, b"shake-256s-vault");
        let (pk, sk) = slh_dsa_shake_256s::KG::keygen_from_seed(&sk_seed, &sk_prf, &pk_seed);
        Self {
            public_key: pk.into_bytes().to_vec(),
            secret_key: sk.into_bytes().to_vec(),
        }
    }

    /// Sign a message using hedged NIST FIPS 205 SLH-DSA-SHAKE-256s.
    #[inline(never)]
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, QuantumError> {
        let sk_arr: [u8; SLH_DSA_256S_SK_LEN] = self.secret_key.as_slice().try_into().map_err(|_| {
            QuantumError::InvalidKey(format!(
                "Invalid SLH-DSA-256s secret key length: expected {}, got {}",
                SLH_DSA_256S_SK_LEN,
                self.secret_key.len()
            ))
        })?;
        let sk = slh_dsa_shake_256s::PrivateKey::try_from_bytes(sk_arr).map_err(|e| {
            QuantumError::InvalidKey(format!("Invalid SLH-DSA-256s secret key: {}", e))
        })?;
        let sig = Box::new(
            sk.try_sign(message, FIPS_PURE_CONTEXT, true)
                .map_err(|e| QuantumError::SigningFailed(format!("SLH-DSA-256s sign: {}", e)))?,
        );
        Ok(sig.to_vec())
    }

    /// Verify a NIST FIPS 205 SLH-DSA-SHAKE-256s signature.
    #[inline(never)]
    pub fn verify(public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<bool, QuantumError> {
        let pk_arr: [u8; SLH_DSA_256S_PK_LEN] = public_key.try_into().map_err(|_| {
            QuantumError::InvalidKey(format!(
                "Invalid SLH-DSA-256s public key length: expected {}, got {}",
                SLH_DSA_256S_PK_LEN,
                public_key.len()
            ))
        })?;
        let sig_arr: &[u8; SLH_DSA_256S_SIG_LEN] = signature.try_into().map_err(|_| {
            QuantumError::InvalidSignature(format!(
                "Invalid SLH-DSA-256s signature length: expected {}, got {}",
                SLH_DSA_256S_SIG_LEN,
                signature.len()
            ))
        })?;
        let pk = slh_dsa_shake_256s::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
            QuantumError::InvalidKey(format!("Invalid SLH-DSA-256s public key: {}", e))
        })?;
        Ok(pk.verify(message, sig_arr, FIPS_PURE_CONTEXT))
    }
}

impl MLDSAPublicKey {
    /// Verify a signature using finalized NIST FIPS 204 ML-DSA.
    pub fn verify(&self, message: &[u8], signature: &MLDSASignature) -> Result<bool, QuantumError> {
        if is_degenerate_mldsa_pubkey(&self.bytes) {
            return Err(QuantumError::InvalidKey(
                "Degenerate ML-DSA public key (all-zero t1 vector)".to_string(),
            ));
        }
        match self.security_level {
            MLDSASecurityLevel::Level2 => {
                let pk_arr: [u8; ML_DSA_44_PK_LEN] =
                    self.bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidKey(format!(
                            "Invalid ML-DSA-44 public key length: expected {}, got {}",
                            ML_DSA_44_PK_LEN,
                            self.bytes.len()
                        ))
                    })?;
                let sig_arr: [u8; ML_DSA_44_SIG_LEN] =
                    signature.bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidSignature(format!(
                            "Invalid ML-DSA-44 signature length: expected {}, got {}",
                            ML_DSA_44_SIG_LEN,
                            signature.bytes.len()
                        ))
                    })?;
                let pk = ml_dsa_44::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                    QuantumError::InvalidKey(format!("Invalid ML-DSA-44 public key: {}", e))
                })?;
                Ok(pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT))
            }
            MLDSASecurityLevel::Level3 => {
                let pk_arr: [u8; ML_DSA_65_PK_LEN] =
                    self.bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidKey(format!(
                            "Invalid ML-DSA-65 public key length: expected {}, got {}",
                            ML_DSA_65_PK_LEN,
                            self.bytes.len()
                        ))
                    })?;
                let sig_arr: [u8; ML_DSA_65_SIG_LEN] =
                    signature.bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidSignature(format!(
                            "Invalid ML-DSA-65 signature length: expected {}, got {}",
                            ML_DSA_65_SIG_LEN,
                            signature.bytes.len()
                        ))
                    })?;
                let pk = ml_dsa_65::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                    QuantumError::InvalidKey(format!("Invalid ML-DSA-65 public key: {}", e))
                })?;
                Ok(pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT))
            }
            MLDSASecurityLevel::Level5 => {
                let pk_arr: [u8; ML_DSA_87_PK_LEN] =
                    self.bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidKey(format!(
                            "Invalid ML-DSA-87 public key length: expected {}, got {}",
                            ML_DSA_87_PK_LEN,
                            self.bytes.len()
                        ))
                    })?;
                let sig_arr: [u8; ML_DSA_87_SIG_LEN] =
                    signature.bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidSignature(format!(
                            "Invalid ML-DSA-87 signature length: expected {}, got {}",
                            ML_DSA_87_SIG_LEN,
                            signature.bytes.len()
                        ))
                    })?;
                let pk = ml_dsa_87::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                    QuantumError::InvalidKey(format!("Invalid ML-DSA-87 public key: {}", e))
                })?;
                Ok(pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT))
            }
        }
    }
}

impl MLDSAPrivateKey {
    /// Deterministically derive a NIST FIPS 204 ML-DSA keypair from a 32-byte seed `xi`
    /// (`ML-DSA.KeyGen_internal(xi)`).
    pub fn from_seed(seed: &[u8; 32], security_level: MLDSASecurityLevel) -> Self {
        match security_level {
            MLDSASecurityLevel::Level2 => {
                let (pk, sk) = ml_dsa_44::KG::keygen_from_seed(seed);
                Self {
                    secret_bytes: sk.into_bytes().to_vec(),
                    public_key: MLDSAPublicKey {
                        bytes: pk.into_bytes().to_vec(),
                        security_level,
                    },
                }
            }
            MLDSASecurityLevel::Level3 => {
                let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(seed);
                Self {
                    secret_bytes: sk.into_bytes().to_vec(),
                    public_key: MLDSAPublicKey {
                        bytes: pk.into_bytes().to_vec(),
                        security_level,
                    },
                }
            }
            MLDSASecurityLevel::Level5 => {
                let (pk, sk) = ml_dsa_87::KG::keygen_from_seed(seed);
                Self {
                    secret_bytes: sk.into_bytes().to_vec(),
                    public_key: MLDSAPublicKey {
                        bytes: pk.into_bytes().to_vec(),
                        security_level,
                    },
                }
            }
        }
    }

    /// Generate a new NIST FIPS 204 ML-DSA private key using the provided RNG.
    pub fn generate<R: RngCore + CryptoRng>(
        rng: &mut R,
        security_level: MLDSASecurityLevel,
    ) -> Result<Self, QuantumError> {
        let mut xi = [0u8; 32];
        rng.fill_bytes(&mut xi);
        let kp = Self::from_seed(&xi, security_level);
        xi.zeroize();
        Ok(kp)
    }

    /// Get the public key
    pub fn public_key(&self) -> MLDSAPublicKey {
        self.public_key.clone()
    }

    /// Sign a message using finalized NIST FIPS 204 ML-DSA.
    pub fn sign(&self, message: &[u8]) -> Result<MLDSASignature, QuantumError> {
        match self.public_key.security_level {
            MLDSASecurityLevel::Level2 => {
                let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_44_SK_LEN]> = zeroize::Zeroizing::new(
                    self.secret_bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidKey(format!(
                            "Invalid ML-DSA-44 secret key length: expected {}, got {}",
                            ML_DSA_44_SK_LEN,
                            self.secret_bytes.len()
                        ))
                    })?,
                );
                let sk = ml_dsa_44::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                    QuantumError::InvalidKey(format!("Invalid ML-DSA-44 secret key: {}", e))
                })?;
                let sig = sk
                    .try_sign(message, FIPS_PURE_CONTEXT)
                    .map_err(|e| QuantumError::SigningFailed(format!("ML-DSA-44 sign: {}", e)))?;
                Ok(MLDSASignature {
                    bytes: sig.to_vec(),
                })
            }
            MLDSASecurityLevel::Level3 => {
                let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_65_SK_LEN]> = zeroize::Zeroizing::new(
                    self.secret_bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidKey(format!(
                            "Invalid ML-DSA-65 secret key length: expected {}, got {}",
                            ML_DSA_65_SK_LEN,
                            self.secret_bytes.len()
                        ))
                    })?,
                );
                let sk = ml_dsa_65::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                    QuantumError::InvalidKey(format!("Invalid ML-DSA-65 secret key: {}", e))
                })?;
                let sig = sk
                    .try_sign(message, FIPS_PURE_CONTEXT)
                    .map_err(|e| QuantumError::SigningFailed(format!("ML-DSA-65 sign: {}", e)))?;
                Ok(MLDSASignature {
                    bytes: sig.to_vec(),
                })
            }
            MLDSASecurityLevel::Level5 => {
                let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_87_SK_LEN]> = zeroize::Zeroizing::new(
                    self.secret_bytes.as_slice().try_into().map_err(|_| {
                        QuantumError::InvalidKey(format!(
                            "Invalid ML-DSA-87 secret key length: expected {}, got {}",
                            ML_DSA_87_SK_LEN,
                            self.secret_bytes.len()
                        ))
                    })?,
                );
                let sk = ml_dsa_87::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                    QuantumError::InvalidKey(format!("Invalid ML-DSA-87 secret key: {}", e))
                })?;
                let sig = sk
                    .try_sign(message, FIPS_PURE_CONTEXT)
                    .map_err(|e| QuantumError::SigningFailed(format!("ML-DSA-87 sign: {}", e)))?;
                Ok(MLDSASignature {
                    bytes: sig.to_vec(),
                })
            }
        }
    }
}

/// Dilithium public key wrapper
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DilithiumPublicKey {
    /// The raw bytes of the public key
    pub bytes: Vec<u8>,
    /// Security level
    pub security_level: u8,
}

/// Dilithium secret key wrapper
///
/// SECURITY: Implements ZeroizeOnDrop to securely erase key material
/// from memory when dropped.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct DilithiumSecretKey {
    /// The raw bytes of the secret key
    /// SECURITY: Zeroized on drop
    pub bytes: Vec<u8>,
    /// Security level
    #[zeroize(skip)]
    pub security_level: u8,
}

/// Errors related to quantum operations
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum QuantumError {
    /// Unsupported quantum signature scheme
    #[error("Unsupported quantum scheme: {0}")]
    UnsupportedScheme(String),

    /// Invalid key
    #[error("Invalid quantum key: {0}")]
    InvalidKey(String),

    /// Invalid signature
    #[error("Invalid quantum signature: {0}")]
    InvalidSignature(String),

    /// Signature verification failed
    #[error("Signature verification failed: {0}")]
    VerificationFailed(String),

    /// Signing operation failed
    #[error("Signing operation failed: {0}")]
    SigningFailed(String),

    /// Key generation failed
    #[error("Key generation failed: {0}")]
    KeyGenerationFailed(String),

    /// Unsupported security level
    #[error("Unsupported security level: {0}")]
    UnsupportedSecurityLevel(u8),

    /// Cryptographic operation failed
    #[error("Cryptographic operation failed: {0}")]
    CryptoOperationFailed(String),

    /// SECURITY: Algorithm downgrade attempt detected (P0-003)
    #[error("CRITICAL SECURITY: Algorithm downgrade attack detected - from {from} to {attempted}")]
    AlgorithmDowngrade {
        from: String,
        attempted: String,
    },

    /// Algorithm not in allowed set
    #[error("Algorithm not allowed: {0}")]
    AlgorithmNotAllowed(String),

    /// Premature algorithm transition
    #[error("Premature algorithm transition at height {current_height}, allowed at {allowed_height}")]
    PrematureTransition {
        current_height: u64,
        allowed_height: u64,
    },

    /// Algorithm mismatch between key and signature
    #[error("Algorithm mismatch: key uses {key_algo}, signature uses {sig_algo}")]
    AlgorithmMismatch {
        key_algo: String,
        sig_algo: String,
    },
}

/// Convert FalconError to QuantumError
impl From<FalconError> for QuantumError {
    fn from(error: FalconError) -> Self {
        match error {
            FalconError::InvalidKey(msg) => {
                QuantumError::InvalidKey(format!("Falcon key error: {}", msg))
            }
            FalconError::InvalidSignature(msg) => {
                QuantumError::InvalidSignature(format!("Falcon signature error: {}", msg))
            }
            FalconError::UnsupportedSecurityLevel(level) => {
                QuantumError::UnsupportedSecurityLevel(level)
            }
            FalconError::CryptoOperationFailed(msg) => {
                QuantumError::CryptoOperationFailed(format!("Falcon operation failed: {}", msg))
            }
            FalconError::InvalidPublicKey => {
                QuantumError::InvalidKey("Invalid Falcon public key".to_string())
            }
            FalconError::InvalidSecretKey => {
                QuantumError::InvalidKey("Invalid Falcon secret key".to_string())
            }
            FalconError::InvalidMessage(msg) => {
                QuantumError::InvalidSignature(format!("Invalid message for Falcon: {}", msg))
            }
            FalconError::KeyGenerationFailed(msg) => QuantumError::CryptoOperationFailed(format!(
                "Falcon key generation failed: {}",
                msg
            )),
            FalconError::SigningFailed(msg) => {
                QuantumError::CryptoOperationFailed(format!("Falcon signing failed: {}", msg))
            }
            FalconError::VerificationFailed(msg) => {
                QuantumError::CryptoOperationFailed(format!("Falcon verification failed: {}", msg))
            }
        }
    }
}

// ============================================================================
// SECURITY FIX (P0-003): Algorithm Downgrade Prevention
// ============================================================================

/// Enforcement mode for algorithm transitions
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnforcementMode {
    /// Strict mode - no algorithm changes allowed after address creation
    Strict,
    /// Migration mode - allows specific upgrade paths only (no downgrades)
    Migration,
}

/// Algorithm policy for signature verification
/// 
/// SECURITY: Prevents quantum signature downgrade attacks by enforcing that
/// signatures must use the same or stronger algorithm as the address was created with.
/// This is critical for maintaining quantum resistance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlgorithmPolicy {
    /// Algorithms currently allowed in the network
    pub allowed_schemes: HashSet<QuantumScheme>,
    /// Block height where algorithm transitions are allowed
    pub transition_height: Option<u64>,
    /// Enforcement strictness
    enforcement_mode: EnforcementMode,
}

impl AlgorithmPolicy {
    /// Create a strict policy (no transitions allowed)
    pub fn strict() -> Self {
        let mut allowed_schemes = std::collections::HashSet::new();
        allowed_schemes.insert(QuantumScheme::Dilithium);
        allowed_schemes.insert(QuantumScheme::Falcon);
        allowed_schemes.insert(QuantumScheme::SphincsPlus);
        allowed_schemes.insert(QuantumScheme::Hybrid(ClassicalScheme::Secp256k1));
        allowed_schemes.insert(QuantumScheme::Hybrid(ClassicalScheme::Ed25519));
        
        Self {
            allowed_schemes,
            transition_height: None,
            enforcement_mode: EnforcementMode::Strict,
        }
    }

    /// Create a migration policy (allows upgrades only)
    pub fn migration() -> Self {
        let mut policy = Self::strict();
        policy.enforcement_mode = EnforcementMode::Migration;
        policy
    }

    /// Validate a signature algorithm transition
    /// 
    /// SECURITY: This is the core protection against algorithm downgrade attacks.
    /// It ensures that once an address is created with a quantum algorithm, it cannot
    /// be verified with a weaker algorithm.
    ///
    /// # Arguments
    /// * `key_scheme` - The algorithm the public key uses
    /// * `sig_scheme` - The algorithm the signature claims to use
    /// * `block_height` - Current blockchain height
    ///
    /// # Returns
    /// * `Ok(())` - Transition is allowed
    /// * `Err(QuantumError)` - Transition is forbidden (downgrade attempt)
    pub fn validate_signature_transition(
        &self,
        key_scheme: QuantumScheme,
        sig_scheme: QuantumScheme,
        block_height: u64,
    ) -> Result<(), QuantumError> {
        // CRITICAL: Never allow downgrades
        if !self.is_upgrade_or_same(key_scheme, sig_scheme) {
            return Err(QuantumError::AlgorithmDowngrade {
                from: format!("{:?}", key_scheme),
                attempted: format!("{:?}", sig_scheme),
            });
        }

        // Verify algorithm is in allowed set
        if !self.allowed_schemes.contains(&sig_scheme) {
            return Err(QuantumError::AlgorithmNotAllowed(
                format!("{:?} not in allowed algorithm set", sig_scheme)
            ));
        }

        // Check transition timing if specified
        if let Some(transition) = self.transition_height {
            if block_height < transition && sig_scheme != key_scheme {
                return Err(QuantumError::PrematureTransition {
                    current_height: block_height,
                    allowed_height: transition,
                });
            }
        }

        Ok(())
    }

    /// Check if algorithm transition is an upgrade or same
    /// 
    /// SECURITY: Defines the strict upgrade-only policy.
    /// Only transitions that increase security are allowed.
    ///
    /// # Security Levels (strongest to weakest in post-quantum era)
    /// 1. SphincsPlus - Stateless hash-based (most conservative)
    /// 2. Dilithium (ML-DSA) - Lattice-based (NIST standard)
    /// 3. Falcon - Lattice-based (smaller signatures)
    /// 4. Hybrid - Quantum + Classical (transition phase)
    ///
    /// # Allowed Transitions
    /// - Same → Same: Always allowed
    /// - Falcon → Dilithium: Upgrade to NIST standard
    /// - Falcon → SphincsPlus: Upgrade to hash-based
    /// - Dilithium → SphincsPlus: Upgrade to most conservative
    /// - Hybrid → Pure Quantum: Upgrade from transition scheme
    ///
    /// # Forbidden Transitions (ALL OTHERS)
    /// - Dilithium → Falcon: DOWNGRADE (forbidden)
    /// - SphincsPlus → Dilithium: DOWNGRADE (forbidden)
    /// - SphincsPlus → Falcon: DOWNGRADE (forbidden)
    /// - Pure Quantum → Hybrid: DOWNGRADE (forbidden)
    pub fn is_upgrade_or_same(&self, from: QuantumScheme, to: QuantumScheme) -> bool {
        use QuantumScheme::*;

        match (from, to) {
            // Same algorithm is always allowed
            (a, b) if a == b => true,

            // Defined upgrade paths (security INCREASING only)
            (Falcon, Dilithium) => true,         // Falcon → ML-DSA
            (Falcon, SphincsPlus) => true,       // Falcon → SPHINCS+
            (Dilithium, SphincsPlus) => true,    // ML-DSA → SPHINCS+

            // Hybrid to pure quantum upgrades
            (Hybrid(_), Dilithium) => true,      // Hybrid → ML-DSA
            (Hybrid(_), SphincsPlus) => true,    // Hybrid → SPHINCS+
            (Hybrid(_), Falcon) => true,         // Hybrid → Falcon

            // ALL OTHER TRANSITIONS ARE FORBIDDEN
            // This includes all downgrades
            _ => false,
        }
    }

    /// Enforce strict algorithm binding
    /// 
    /// For strict mode, schemes must match exactly.
    /// For migration mode, upgrades are allowed.
    pub fn enforce_algorithm_binding(
        &self,
        key_scheme: QuantumScheme,
        sig_scheme: QuantumScheme,
    ) -> Result<(), QuantumError> {
        match self.enforcement_mode {
            EnforcementMode::Strict => {
                if key_scheme != sig_scheme {
                    return Err(QuantumError::AlgorithmMismatch {
                        key_algo: format!("{:?}", key_scheme),
                        sig_algo: format!("{:?}", sig_scheme),
                    });
                }
            }
            EnforcementMode::Migration => {
                if !self.is_upgrade_or_same(key_scheme, sig_scheme) {
                    return Err(QuantumError::AlgorithmDowngrade {
                        from: format!("{:?}", key_scheme),
                        attempted: format!("{:?}", sig_scheme),
                    });
                }
            }
        }
        Ok(())
    }
}

impl QuantumParameters {
    /// Create new quantum parameters with default values
    pub fn new(scheme: QuantumScheme) -> Self {
        Self {
            scheme,
            security_level: 3, // Medium security by default
        }
    }

    /// Create new quantum parameters with specified values
    pub fn with_security_level(scheme: QuantumScheme, security_level: u8) -> Self {
        Self {
            scheme,
            security_level,
        }
    }

    /// Get the expected signature length for these parameters
    pub fn expected_signature_length(&self) -> Result<usize, QuantumError> {
        match self.scheme {
            QuantumScheme::Dilithium => match SecurityLevel::from(self.security_level) {
                SecurityLevel::Low => Ok(ML_DSA_44_SIG_LEN),
                SecurityLevel::Medium => Ok(ML_DSA_65_SIG_LEN),
                SecurityLevel::High => Ok(ML_DSA_87_SIG_LEN),
                _ => Err(QuantumError::UnsupportedSecurityLevel(self.security_level)),
            },
            QuantumScheme::Falcon => {
                let falcon_security_level = falcon_security_level_for(self.security_level)?;
                Ok(falcon_security_level.signature_length())
            }
            QuantumScheme::SphincsPlus => match SecurityLevel::from(self.security_level) {
                SecurityLevel::Low => Ok(SLH_DSA_128F_SIG_LEN),
                SecurityLevel::Medium => Ok(SLH_DSA_192F_SIG_LEN),
                SecurityLevel::High => Ok(SLH_DSA_256F_SIG_LEN),
                _ => Err(QuantumError::UnsupportedSecurityLevel(self.security_level)),
            },
            QuantumScheme::Hybrid(classical) => {
                // Hybrid signatures produced by `sign` are:
                //   2-byte big-endian classical-length prefix
                //   || classical signature
                //   || detached ML-DSA signature
                // (see the Hybrid branch of `sign`). The classical part is
                // DER-encoded for secp256k1, whose length is variable
                // (typically ~70-72 bytes), so this is an UPPER BOUND on the
                // real signature size, mirroring the variable-length caveat
                // for Falcon. Callers must size-check with `<=`, never `==`.
                const HYBRID_LEN_PREFIX: usize = 2;

                // Maximum classical signature length.
                let max_classical_len = match classical {
                    // Secp256k1 ECDSA is DER-encoded; the maximum DER encoding
                    // of two 256-bit integers is 72 bytes.
                    ClassicalScheme::Secp256k1 => 72,
                    // Ed25519 signatures are a fixed 64 bytes (R || s).
                    ClassicalScheme::Ed25519 => 64,
                };

                // Get quantum length and add
                let quantum_len = match SecurityLevel::from(self.security_level) {
                    SecurityLevel::Low => ML_DSA_44_SIG_LEN,
                    SecurityLevel::Medium => ML_DSA_65_SIG_LEN,
                    SecurityLevel::High => ML_DSA_87_SIG_LEN,
                    _ => return Err(QuantumError::UnsupportedSecurityLevel(self.security_level)),
                };

                Ok(HYBRID_LEN_PREFIX + max_classical_len + quantum_len)
            }
        }
    }
}

impl QuantumKeyPair {
    /// Generate a new key pair with default RNG
    pub fn generate(parameters: QuantumParameters) -> Result<Self, QuantumError> {
        use rand::rngs::OsRng;
        let mut rng = OsRng;
        Self::generate_with_rng(&mut rng, parameters)
    }

    /// Generate a new key pair with provided RNG
    pub fn generate_with_rng<R: CryptoRng + RngCore>(
        rng: &mut R,
        parameters: QuantumParameters,
    ) -> Result<Self, QuantumError> {
        match parameters.scheme {
            QuantumScheme::Dilithium => Self::generate_dilithium(rng, parameters.security_level),
            QuantumScheme::Falcon => Self::generate_falcon(rng, parameters.security_level),
            QuantumScheme::SphincsPlus => Self::generate_sphincs(rng, parameters.security_level),
            QuantumScheme::Hybrid(classical) => {
                Self::generate_hybrid(rng, parameters.security_level, classical)
            }
        }
    }

    // Generate NIST FIPS 204 ML-DSA key pair using the caller's RNG (supports deterministic RNGs)
    fn generate_dilithium<R: CryptoRng + RngCore>(
        rng: &mut R,
        security_level: u8,
    ) -> Result<Self, QuantumError> {
        let mut xi = [0u8; 32];
        rng.fill_bytes(&mut xi);
        let result = match SecurityLevel::from(security_level) {
            SecurityLevel::Low => {
                let (pk, sk) = ml_dsa_44::KG::keygen_from_seed(&xi);
                Ok(Self {
                    public_key: pk.into_bytes().to_vec(),
                    secret_key: sk.into_bytes().to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::Dilithium,
                        security_level,
                    },
                })
            }
            SecurityLevel::Medium => {
                let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&xi);
                Ok(Self {
                    public_key: pk.into_bytes().to_vec(),
                    secret_key: sk.into_bytes().to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::Dilithium,
                        security_level,
                    },
                })
            }
            SecurityLevel::High => {
                let (pk, sk) = ml_dsa_87::KG::keygen_from_seed(&xi);
                Ok(Self {
                    public_key: pk.into_bytes().to_vec(),
                    secret_key: sk.into_bytes().to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::Dilithium,
                        security_level,
                    },
                })
            }
            _ => Err(QuantumError::UnsupportedSecurityLevel(security_level)),
        };
        xi.zeroize();
        result
    }

    // Generate Falcon key pair
    fn generate_falcon<R: CryptoRng + RngCore>(
        rng: &mut R,
        security_level: u8,
    ) -> Result<Self, QuantumError> {
        // Use our new Falcon implementation
        use crate::crypto::falcon_real::FalconKeyPair as RealFalconKeyPair;

        // Convert the project-wide security level to FalconSecurityLevel
        let falcon_security_level = falcon_security_level_for(security_level)?;

        // Create a Falcon keypair
        match RealFalconKeyPair::generate(rng, falcon_security_level) {
            Ok(falcon_keypair) => {
                // Create a hybrid keypair with a classical and quantum component
                Ok(Self {
                    public_key: falcon_keypair.public_key.clone(),
                    secret_key: falcon_keypair.secret_key.clone(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::Falcon,
                        security_level,
                    },
                })
            }
            Err(err) => Err(QuantumError::CryptoOperationFailed(format!(
                "Falcon key generation failed: {}",
                err
            ))),
        }
    }

    // Generate NIST FIPS 205 SLH-DSA key pair using the caller's RNG
    fn generate_sphincs<R: CryptoRng + RngCore>(
        rng: &mut R,
        security_level: u8,
    ) -> Result<Self, QuantumError> {
        let mut seed = [0u8; 32];
        rng.fill_bytes(&mut seed);
        let result = match SecurityLevel::from(security_level) {
            SecurityLevel::Low => {
                let (sk_seed, sk_prf, pk_seed) = expand_slh_dsa_seeds::<16>(&seed, b"shake-128f");
                let (pk, sk) = slh_dsa_shake_128f::KG::keygen_from_seed(&sk_seed, &sk_prf, &pk_seed);
                Ok(Self {
                    public_key: pk.into_bytes().to_vec(),
                    secret_key: sk.into_bytes().to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::SphincsPlus,
                        security_level,
                    },
                })
            }
            SecurityLevel::Medium => {
                let (sk_seed, sk_prf, pk_seed) = expand_slh_dsa_seeds::<24>(&seed, b"shake-192f");
                let (pk, sk) = slh_dsa_shake_192f::KG::keygen_from_seed(&sk_seed, &sk_prf, &pk_seed);
                Ok(Self {
                    public_key: pk.into_bytes().to_vec(),
                    secret_key: sk.into_bytes().to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::SphincsPlus,
                        security_level,
                    },
                })
            }
            SecurityLevel::High => {
                let (sk_seed, sk_prf, pk_seed) = expand_slh_dsa_seeds::<32>(&seed, b"shake-256f");
                let (pk, sk) = slh_dsa_shake_256f::KG::keygen_from_seed(&sk_seed, &sk_prf, &pk_seed);
                Ok(Self {
                    public_key: pk.into_bytes().to_vec(),
                    secret_key: sk.into_bytes().to_vec(),
                    parameters: QuantumParameters {
                        scheme: QuantumScheme::SphincsPlus,
                        security_level,
                    },
                })
            }
            _ => Err(QuantumError::UnsupportedSecurityLevel(security_level)),
        };
        seed.zeroize();
        result
    }

    // Generate hybrid key pair (classical + NIST FIPS 204 ML-DSA)
    fn generate_hybrid<R: CryptoRng + RngCore>(
        rng: &mut R,
        security_level: u8,
        classical: ClassicalScheme,
    ) -> Result<Self, QuantumError> {
        // Generate quantum part - use finalized FIPS 204 ML-DSA
        let mut xi = [0u8; 32];
        rng.fill_bytes(&mut xi);
        let quantum_keypair = match security_level {
            // Low security (ML-DSA-44)
            1 | 2 => {
                let (pk, sk) = ml_dsa_44::KG::keygen_from_seed(&xi);
                (pk.into_bytes().to_vec(), sk.into_bytes().to_vec())
            }
            // Medium security (ML-DSA-65, default)
            3 | 4 => {
                let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&xi);
                (pk.into_bytes().to_vec(), sk.into_bytes().to_vec())
            }
            // High security (ML-DSA-87)
            5 => {
                let (pk, sk) = ml_dsa_87::KG::keygen_from_seed(&xi);
                (pk.into_bytes().to_vec(), sk.into_bytes().to_vec())
            }
            _ => {
                xi.zeroize();
                return Err(QuantumError::UnsupportedSecurityLevel(security_level));
            }
        };
        xi.zeroize();

        // Generate classical part
        let classical_keypair = match classical {
            ClassicalScheme::Secp256k1 => {
                // Create a secp256k1 keypair
                use rand::rngs::OsRng;

                // Create a new random seed for key generation
                let mut seed = [0u8; 32];
                OsRng.fill_bytes(&mut seed);

                // Create a private key from slice
                let secret_key = secp256k1::SecretKey::from_slice(&seed).map_err(|e| {
                    QuantumError::KeyGenerationFailed(format!("Secp256k1 key error: {}", e))
                })?;

                // Create the secp256k1 context
                let secp = secp256k1::Secp256k1::new();

                // Create public key from secret key
                let public_key = secp256k1::PublicKey::from_secret_key(&secp, &secret_key);

                // Return the key pair as (private_key, public_key) tuple
                (
                    secret_key.secret_bytes().to_vec(),
                    public_key.serialize().to_vec(),
                )
            }
            ClassicalScheme::Ed25519 => {
                // Create an Ed25519 keypair using OsRng which implements both RngCore and CryptoRng
                use rand::rngs::OsRng;
                let mut seed = [0u8; 32];
                OsRng.fill_bytes(&mut seed);

                // Ed25519Keypair::from_bytes returns SigningKey directly
                let signing_key = Ed25519Keypair::from_bytes(&seed);
                let verifying_key = signing_key.verifying_key();
                (
                    signing_key.to_bytes().to_vec(),
                    verifying_key.to_bytes().to_vec(),
                )
            }
        };

        // Combine keys
        // Format: [classical_public_key_length (2 bytes)][classical_public_key][quantum_public_key]
        let mut combined_public_key = Vec::new();
        let classical_pk_len = classical_keypair.1.len() as u16;
        combined_public_key.extend_from_slice(&classical_pk_len.to_be_bytes());
        combined_public_key.extend_from_slice(&classical_keypair.1);
        combined_public_key.extend_from_slice(&quantum_keypair.0);

        // Format: [classical_private_key_length (2 bytes)][classical_private_key][quantum_private_key]
        let mut combined_secret_key = Vec::new();
        let classical_sk_len = classical_keypair.0.len() as u16;
        combined_secret_key.extend_from_slice(&classical_sk_len.to_be_bytes());
        combined_secret_key.extend_from_slice(&classical_keypair.0);
        combined_secret_key.extend_from_slice(&quantum_keypair.1);

        Ok(Self {
            public_key: combined_public_key,
            secret_key: combined_secret_key,
            parameters: QuantumParameters {
                scheme: QuantumScheme::Hybrid(classical),
                security_level,
            },
        })
    }

    /// Sign a message using the quantum-resistant secret key.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, QuantumError> {
        match self.parameters.scheme {
            QuantumScheme::Dilithium => match SecurityLevel::from(self.parameters.security_level) {
                SecurityLevel::Low => {
                    let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_44_SK_LEN]> = zeroize::Zeroizing::new(
                        self.secret_key.as_slice().try_into().map_err(|_| {
                            QuantumError::InvalidKey(format!(
                                "Invalid ML-DSA-44 secret key length: expected {}, got {}",
                                ML_DSA_44_SK_LEN,
                                self.secret_key.len()
                            ))
                        })?,
                    );
                    let sk = ml_dsa_44::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                        QuantumError::InvalidKey(format!("Invalid ML-DSA-44 secret key: {}", e))
                    })?;
                    let signature = sk.try_sign(message, FIPS_PURE_CONTEXT).map_err(|e| {
                        QuantumError::SigningFailed(format!("ML-DSA-44 sign failed: {}", e))
                    })?;
                    Ok(signature.to_vec())
                }
                SecurityLevel::Medium => {
                    let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_65_SK_LEN]> = zeroize::Zeroizing::new(
                        self.secret_key.as_slice().try_into().map_err(|_| {
                            QuantumError::InvalidKey(format!(
                                "Invalid ML-DSA-65 secret key length: expected {}, got {}",
                                ML_DSA_65_SK_LEN,
                                self.secret_key.len()
                            ))
                        })?,
                    );
                    let sk = ml_dsa_65::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                        QuantumError::InvalidKey(format!("Invalid ML-DSA-65 secret key: {}", e))
                    })?;
                    let signature = sk.try_sign(message, FIPS_PURE_CONTEXT).map_err(|e| {
                        QuantumError::SigningFailed(format!("ML-DSA-65 sign failed: {}", e))
                    })?;
                    Ok(signature.to_vec())
                }
                SecurityLevel::High => {
                    let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_87_SK_LEN]> = zeroize::Zeroizing::new(
                        self.secret_key.as_slice().try_into().map_err(|_| {
                            QuantumError::InvalidKey(format!(
                                "Invalid ML-DSA-87 secret key length: expected {}, got {}",
                                ML_DSA_87_SK_LEN,
                                self.secret_key.len()
                            ))
                        })?,
                    );
                    let sk = ml_dsa_87::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                        QuantumError::InvalidKey(format!("Invalid ML-DSA-87 secret key: {}", e))
                    })?;
                    let signature = sk.try_sign(message, FIPS_PURE_CONTEXT).map_err(|e| {
                        QuantumError::SigningFailed(format!("ML-DSA-87 sign failed: {}", e))
                    })?;
                    Ok(signature.to_vec())
                }
                _ => Err(QuantumError::UnsupportedSecurityLevel(
                    self.parameters.security_level,
                )),
            },
            QuantumScheme::Falcon => {
                // Use our new Falcon implementation
                use crate::crypto::falcon_real::falcon_sign;

                let falcon_security_level =
                    falcon_security_level_for(self.parameters.security_level)?;

                // Use the falcon_sign function directly
                falcon_sign(&self.secret_key, message, falcon_security_level).map_err(|e| {
                    QuantumError::CryptoOperationFailed(format!("Falcon signing failed: {}", e))
                })
            }
            QuantumScheme::SphincsPlus => {
                match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => slh_dsa_128f_sign(&self.secret_key, message),
                    SecurityLevel::Medium => slh_dsa_192f_sign(&self.secret_key, message),
                    SecurityLevel::High => slh_dsa_256f_sign(&self.secret_key, message),
                    _ => Err(QuantumError::UnsupportedSecurityLevel(
                        self.parameters.security_level,
                    )),
                }
            }
            QuantumScheme::Hybrid(classical_scheme) => {
                // Comprehensive hybrid key parsing with defensive bounds checking
                // Split the secret key into classical and quantum parts
                // Format: [classical_sk_len (2 bytes)][classical_sk][quantum_sk]
                
                if self.secret_key.len() < 2 {
                    return Err(QuantumError::InvalidKey(
                        "Hybrid secret key too short: missing length prefix".to_string(),
                    ));
                }

                // Read classical key length with bounds validation
                let classical_sk_len =
                    u16::from_be_bytes([self.secret_key[0], self.secret_key[1]]) as usize;
                
                // Validate classical key length is reasonable
                // Secp256k1 and Ed25519 both use exactly 32 bytes
                const EXPECTED_CLASSICAL_KEY_LEN: usize = 32;
                if classical_sk_len != EXPECTED_CLASSICAL_KEY_LEN {
                    return Err(QuantumError::InvalidKey(format!(
                        "Invalid classical key length in hybrid key: expected {}, got {}",
                        EXPECTED_CLASSICAL_KEY_LEN, classical_sk_len
                    )));
                }

                // Use checked arithmetic to prevent integer overflow
                let classical_start: usize = 2;
                let classical_end = match classical_start.checked_add(classical_sk_len) {
                    Some(end) => end,
                    None => {
                        return Err(QuantumError::InvalidKey(
                            "Integer overflow in hybrid key parsing: classical key length too large".to_string(),
                        ));
                    }
                };

                // Validate bounds before slicing
                if self.secret_key.len() < classical_end {
                    return Err(QuantumError::InvalidKey(format!(
                        "Hybrid secret key too short: expected at least {} bytes for classical key, got {}",
                        classical_end, self.secret_key.len()
                    )));
                }

                // Validate quantum key has minimum required length (NIST FIPS 204 ML-DSA)
                let quantum_sk_start = classical_end;
                let min_quantum_key_len = match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => ML_DSA_44_SK_LEN,
                    SecurityLevel::Medium => ML_DSA_65_SK_LEN,
                    SecurityLevel::High => ML_DSA_87_SK_LEN,
                    _ => {
                        return Err(QuantumError::UnsupportedSecurityLevel(
                            self.parameters.security_level,
                        ));
                    }
                };

                if self.secret_key.len() < quantum_sk_start + min_quantum_key_len {
                    return Err(QuantumError::InvalidKey(format!(
                        "Hybrid secret key too short: quantum key requires at least {} bytes, got {}",
                        min_quantum_key_len,
                        self.secret_key.len().saturating_sub(quantum_sk_start)
                    )));
                }

                // Safe slice operations with validated bounds
                let classical_sk = &self.secret_key[classical_start..classical_end];
                let quantum_sk = &self.secret_key[quantum_sk_start..];

                // Additional validation: classical key must be exactly the expected length
                if classical_sk.len() != EXPECTED_CLASSICAL_KEY_LEN {
                    return Err(QuantumError::InvalidKey(format!(
                        "Classical key slice length mismatch: expected {}, got {}",
                        EXPECTED_CLASSICAL_KEY_LEN, classical_sk.len()
                    )));
                }

                // Generate classical signature
                let classical_sig = match classical_scheme {
                    ClassicalScheme::Secp256k1 => {
                        // Create ECDSA signature with secp256k1
                        let secp = Secp256k1::new();
                        let secret_key =
                            secp256k1::SecretKey::from_slice(classical_sk).map_err(|e| {
                                QuantumError::InvalidKey(format!("Invalid secp256k1 key: {}", e))
                            })?;

                        let message_hash = Sha256::digest(message);
                        let secp_msg =
                            Secp256k1Message::from_slice(&message_hash).map_err(|e| {
                                QuantumError::CryptoOperationFailed(format!(
                                    "Invalid message hash: {}",
                                    e
                                ))
                            })?;

                        let sig = secp.sign_ecdsa(&secp_msg, &secret_key);
                        sig.serialize_der().to_vec()
                    }
                    ClassicalScheme::Ed25519 => {
                        // Use ed25519 for signing
                        if classical_sk.len() != 32 {
                            return Err(QuantumError::InvalidKey(
                                "Invalid Ed25519 secret key length".to_string(),
                            ));
                        }
                        let mut expanded_key = [0u8; 64];
                        expanded_key[..32].copy_from_slice(classical_sk);

                        // Create signing key from bytes and use it directly
                        let signing_key = ed25519_dalek::SigningKey::try_from(&expanded_key[..32])
                            .map_err(|e| {
                                QuantumError::InvalidKey(format!("Invalid Ed25519 key: {}", e))
                            })?;

                        let sig = signing_key.sign(message);
                        sig.to_bytes().to_vec()
                    }
                };

                // Generate quantum signature (NIST FIPS 204 ML-DSA)
                let quantum_sig = match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => {
                        let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_44_SK_LEN]> =
                            zeroize::Zeroizing::new(quantum_sk.try_into().map_err(|_| {
                                QuantumError::InvalidKey(
                                    "Invalid ML-DSA-44 secret key length".to_string(),
                                )
                            })?);
                        let sk = ml_dsa_44::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-44 secret key: {}", e))
                        })?;
                        sk.try_sign(message, FIPS_PURE_CONTEXT)
                            .map_err(|e| QuantumError::SigningFailed(e.to_string()))?
                            .to_vec()
                    }
                    SecurityLevel::Medium => {
                        let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_65_SK_LEN]> =
                            zeroize::Zeroizing::new(quantum_sk.try_into().map_err(|_| {
                                QuantumError::InvalidKey(
                                    "Invalid ML-DSA-65 secret key length".to_string(),
                                )
                            })?);
                        let sk = ml_dsa_65::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-65 secret key: {}", e))
                        })?;
                        sk.try_sign(message, FIPS_PURE_CONTEXT)
                            .map_err(|e| QuantumError::SigningFailed(e.to_string()))?
                            .to_vec()
                    }
                    SecurityLevel::High => {
                        let sk_arr: zeroize::Zeroizing<[u8; ML_DSA_87_SK_LEN]> =
                            zeroize::Zeroizing::new(quantum_sk.try_into().map_err(|_| {
                                QuantumError::InvalidKey(
                                    "Invalid ML-DSA-87 secret key length".to_string(),
                                )
                            })?);
                        let sk = ml_dsa_87::PrivateKey::try_from_bytes(*sk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-87 secret key: {}", e))
                        })?;
                        sk.try_sign(message, FIPS_PURE_CONTEXT)
                            .map_err(|e| QuantumError::SigningFailed(e.to_string()))?
                            .to_vec()
                    }
                    _ => {
                        return Err(QuantumError::UnsupportedSecurityLevel(
                            self.parameters.security_level,
                        ))
                    }
                };

                // Combine signatures with length prefixes
                let mut combined_sig = Vec::new();
                let classical_sig_len = classical_sig.len() as u16;
                combined_sig.extend_from_slice(&classical_sig_len.to_be_bytes());
                combined_sig.extend_from_slice(&classical_sig);
                combined_sig.extend_from_slice(&quantum_sig);

                Ok(combined_sig)
            }
        }
    }

    /// Verify a signature using the quantum-resistant public key.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> Result<bool, QuantumError> {
        match self.parameters.scheme {
            QuantumScheme::Dilithium => {
                if is_degenerate_mldsa_pubkey(&self.public_key) {
                    return Err(QuantumError::InvalidKey(
                        "Degenerate ML-DSA public key (all-zero t1 vector)".to_string(),
                    ));
                }
                match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => {
                        let pk_arr: [u8; ML_DSA_44_PK_LEN] =
                            self.public_key.as_slice().try_into().map_err(|_| {
                                QuantumError::InvalidKey(format!(
                                    "Invalid ML-DSA-44 public key length: expected {}, got {}",
                                    ML_DSA_44_PK_LEN,
                                    self.public_key.len()
                                ))
                            })?;
                        let sig_arr: [u8; ML_DSA_44_SIG_LEN] = signature.try_into().map_err(|_| {
                            QuantumError::InvalidSignature(format!(
                                "Invalid ML-DSA-44 signature length: expected {}, got {}",
                                ML_DSA_44_SIG_LEN,
                                signature.len()
                            ))
                        })?;
                        let pk = ml_dsa_44::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-44 public key: {}", e))
                        })?;
                        Ok(pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT))
                    }
                    SecurityLevel::Medium => {
                        let pk_arr: [u8; ML_DSA_65_PK_LEN] =
                            self.public_key.as_slice().try_into().map_err(|_| {
                                QuantumError::InvalidKey(format!(
                                    "Invalid ML-DSA-65 public key length: expected {}, got {}",
                                    ML_DSA_65_PK_LEN,
                                    self.public_key.len()
                                ))
                            })?;
                        let sig_arr: [u8; ML_DSA_65_SIG_LEN] = signature.try_into().map_err(|_| {
                            QuantumError::InvalidSignature(format!(
                                "Invalid ML-DSA-65 signature length: expected {}, got {}",
                                ML_DSA_65_SIG_LEN,
                                signature.len()
                            ))
                        })?;
                        let pk = ml_dsa_65::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-65 public key: {}", e))
                        })?;
                        Ok(pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT))
                    }
                    SecurityLevel::High => {
                        let pk_arr: [u8; ML_DSA_87_PK_LEN] =
                            self.public_key.as_slice().try_into().map_err(|_| {
                                QuantumError::InvalidKey(format!(
                                    "Invalid ML-DSA-87 public key length: expected {}, got {}",
                                    ML_DSA_87_PK_LEN,
                                    self.public_key.len()
                                ))
                            })?;
                        let sig_arr: [u8; ML_DSA_87_SIG_LEN] = signature.try_into().map_err(|_| {
                            QuantumError::InvalidSignature(format!(
                                "Invalid ML-DSA-87 signature length: expected {}, got {}",
                                ML_DSA_87_SIG_LEN,
                                signature.len()
                            ))
                        })?;
                        let pk = ml_dsa_87::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-87 public key: {}", e))
                        })?;
                        Ok(pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT))
                    }
                    _ => Err(QuantumError::UnsupportedSecurityLevel(
                        self.parameters.security_level,
                    )),
                }
            }
            QuantumScheme::Falcon => {
                // Use our new Falcon implementation
                use crate::crypto::falcon_real::falcon_verify;

                let falcon_security_level =
                    falcon_security_level_for(self.parameters.security_level)?;

                // Use the falcon_verify function directly
                falcon_verify(&self.public_key, message, signature, falcon_security_level).map_err(
                    |e| {
                        QuantumError::CryptoOperationFailed(format!(
                            "Falcon verification failed: {}",
                            e
                        ))
                    },
                )
            }
            QuantumScheme::SphincsPlus => {
                match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => slh_dsa_128f_verify(&self.public_key, message, signature),
                    SecurityLevel::Medium => {
                        slh_dsa_192f_verify(&self.public_key, message, signature)
                    }
                    SecurityLevel::High => {
                        slh_dsa_256f_verify(&self.public_key, message, signature)
                    }
                    _ => Err(QuantumError::UnsupportedSecurityLevel(
                        self.parameters.security_level,
                    )),
                }
            }
            QuantumScheme::Hybrid(classical_scheme) => {
                // SECURITY FIX [P1-004]: Comprehensive hybrid signature parsing with defensive bounds checking
                // Split the signature into classical and quantum parts
                // Format: [classical_sig_len (2 bytes)][classical_sig][quantum_sig]
                
                if signature.len() < 2 {
                    return Err(QuantumError::InvalidSignature(
                        "Hybrid signature too short: missing length prefix".to_string(),
                    ));
                }

                // Read classical signature length with bounds validation
                let classical_sig_len = u16::from_be_bytes([signature[0], signature[1]]) as usize;
                
                // Validate classical signature length is reasonable
                // Secp256k1 DER signatures: ~70-72 bytes typical, max ~73 bytes
                // Ed25519 signatures: exactly 64 bytes
                const MAX_CLASSICAL_SIG_LEN: usize = 128; // Reasonable upper bound
                if classical_sig_len > MAX_CLASSICAL_SIG_LEN {
                    return Err(QuantumError::InvalidSignature(format!(
                        "Classical signature length too large: {} (max: {})",
                        classical_sig_len, MAX_CLASSICAL_SIG_LEN
                    )));
                }
                if classical_sig_len == 0 {
                    return Err(QuantumError::InvalidSignature(
                        "Classical signature length cannot be zero".to_string(),
                    ));
                }

                // Use checked arithmetic to prevent integer overflow
                let classical_sig_start: usize = 2;
                let classical_sig_end = match classical_sig_start.checked_add(classical_sig_len) {
                    Some(end) => end,
                    None => {
                        return Err(QuantumError::InvalidSignature(
                            "Integer overflow in hybrid signature parsing: classical signature length too large".to_string(),
                        ));
                    }
                };

                // Validate bounds before slicing
                if signature.len() < classical_sig_end {
                    return Err(QuantumError::InvalidSignature(format!(
                        "Hybrid signature too short: expected at least {} bytes for classical signature, got {}",
                        classical_sig_end, signature.len()
                    )));
                }

                // Validate quantum signature has minimum required length (NIST FIPS 204 ML-DSA)
                let quantum_sig_start = classical_sig_end;
                let min_quantum_sig_len = match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => ML_DSA_44_SIG_LEN,
                    SecurityLevel::Medium => ML_DSA_65_SIG_LEN,
                    SecurityLevel::High => ML_DSA_87_SIG_LEN,
                    _ => {
                        return Err(QuantumError::UnsupportedSecurityLevel(
                            self.parameters.security_level,
                        ));
                    }
                };

                if signature.len() < quantum_sig_start + min_quantum_sig_len {
                    return Err(QuantumError::InvalidSignature(format!(
                        "Hybrid signature too short: quantum signature requires at least {} bytes, got {}",
                        min_quantum_sig_len,
                        signature.len().saturating_sub(quantum_sig_start)
                    )));
                }

                // Safe slice operations with validated bounds
                let classical_sig = &signature[classical_sig_start..classical_sig_end];
                let quantum_sig = &signature[quantum_sig_start..];

                // SECURITY FIX [P1-004]: Comprehensive hybrid public key parsing with defensive bounds checking
                // Split the public key into classical and quantum parts
                // Format: [classical_pk_len (2 bytes)][classical_pk][quantum_pk]
                
                if self.public_key.len() < 2 {
                    return Err(QuantumError::InvalidKey(
                        "Hybrid public key too short: missing length prefix".to_string(),
                    ));
                }

                // Read classical public key length with bounds validation
                let classical_pk_len =
                    u16::from_be_bytes([self.public_key[0], self.public_key[1]]) as usize;
                
                // Validate classical public key length is reasonable
                // Secp256k1 compressed: 33 bytes, uncompressed: 65 bytes
                // Ed25519: exactly 32 bytes
                const MAX_CLASSICAL_PK_LEN: usize = 128; // Reasonable upper bound
                if classical_pk_len > MAX_CLASSICAL_PK_LEN {
                    return Err(QuantumError::InvalidKey(format!(
                        "Classical public key length too large: {} (max: {})",
                        classical_pk_len, MAX_CLASSICAL_PK_LEN
                    )));
                }
                if classical_pk_len == 0 {
                    return Err(QuantumError::InvalidKey(
                        "Classical public key length cannot be zero".to_string(),
                    ));
                }

                // Use checked arithmetic to prevent integer overflow
                let classical_pk_start: usize = 2;
                let classical_pk_end = match classical_pk_start.checked_add(classical_pk_len) {
                    Some(end) => end,
                    None => {
                        return Err(QuantumError::InvalidKey(
                            "Integer overflow in hybrid public key parsing: classical key length too large".to_string(),
                        ));
                    }
                };

                // Validate bounds before slicing
                if self.public_key.len() < classical_pk_end {
                    return Err(QuantumError::InvalidKey(format!(
                        "Hybrid public key too short: expected at least {} bytes for classical key, got {}",
                        classical_pk_end, self.public_key.len()
                    )));
                }

                // Validate quantum public key has minimum required length
                let quantum_pk_start = classical_pk_end;
                let min_quantum_pk_len = match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => 1312,   // Dilithium2
                    SecurityLevel::Medium => 1952, // Dilithium3
                    SecurityLevel::High => 2592,   // Dilithium5
                    _ => {
                        return Err(QuantumError::UnsupportedSecurityLevel(
                            self.parameters.security_level,
                        ));
                    }
                };

                if self.public_key.len() < quantum_pk_start + min_quantum_pk_len {
                    return Err(QuantumError::InvalidKey(format!(
                        "Hybrid public key too short: quantum key requires at least {} bytes, got {}",
                        min_quantum_pk_len,
                        self.public_key.len().saturating_sub(quantum_pk_start)
                    )));
                }

                // Safe slice operations with validated bounds
                let classical_pk = &self.public_key[classical_pk_start..classical_pk_end];
                let quantum_pk = &self.public_key[quantum_pk_start..];

                // Verify classical signature
                let classical_valid = match classical_scheme {
                    ClassicalScheme::Secp256k1 => {
                        // Verify ECDSA signature with secp256k1
                        let secp = Secp256k1::new();

                        let message_hash = Sha256::digest(message);
                        let secp_msg =
                            Secp256k1Message::from_slice(&message_hash).map_err(|e| {
                                QuantumError::CryptoOperationFailed(format!(
                                    "Invalid message hash: {}",
                                    e
                                ))
                            })?;

                        let public_key =
                            secp256k1::PublicKey::from_slice(classical_pk).map_err(|e| {
                                QuantumError::InvalidKey(format!(
                                    "Invalid secp256k1 public key: {}",
                                    e
                                ))
                            })?;

                        let sig =
                            secp256k1::ecdsa::Signature::from_der(classical_sig).map_err(|e| {
                                QuantumError::InvalidSignature(format!(
                                    "Invalid secp256k1 signature: {}",
                                    e
                                ))
                            })?;

                        secp.verify_ecdsa(&secp_msg, &sig, &public_key).is_ok()
                    }
                    ClassicalScheme::Ed25519 => {
                        // Verify Ed25519 signature
                        if classical_pk.len() != 32 || classical_sig.len() != 64 {
                            return Err(QuantumError::InvalidSignature(
                                "Invalid Ed25519 signature format".to_string(),
                            ));
                        }

                        // Convert slice to fixed-size array
                        let mut pk_array = [0u8; 32];
                        pk_array.copy_from_slice(classical_pk);

                        let public_key = VerifyingKey::from_bytes(&pk_array).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid Ed25519 public key: {}", e))
                        })?;

                        // Convert slice to fixed-size array for new ed25519-dalek API
                        let mut sig_bytes = [0u8; 64];
                        sig_bytes.copy_from_slice(classical_sig);
                        let sig = ed25519_dalek::Signature::from_bytes(&sig_bytes);

                        public_key.verify(message, &sig).is_ok()
                    }
                };

                // Verify quantum signature (NIST FIPS 204 ML-DSA)
                let quantum_valid = match SecurityLevel::from(self.parameters.security_level) {
                    SecurityLevel::Low => {
                        let pk_arr: [u8; ML_DSA_44_PK_LEN] = quantum_pk.try_into().map_err(|_| {
                            QuantumError::InvalidKey("Invalid ML-DSA-44 public key length".to_string())
                        })?;
                        let sig_arr: [u8; ML_DSA_44_SIG_LEN] =
                            quantum_sig.try_into().map_err(|_| {
                                QuantumError::InvalidSignature(
                                    "Invalid ML-DSA-44 signature length".to_string(),
                                )
                            })?;
                        let pk = ml_dsa_44::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-44 public key: {}", e))
                        })?;
                        pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT)
                    }
                    SecurityLevel::Medium => {
                        let pk_arr: [u8; ML_DSA_65_PK_LEN] = quantum_pk.try_into().map_err(|_| {
                            QuantumError::InvalidKey("Invalid ML-DSA-65 public key length".to_string())
                        })?;
                        let sig_arr: [u8; ML_DSA_65_SIG_LEN] =
                            quantum_sig.try_into().map_err(|_| {
                                QuantumError::InvalidSignature(
                                    "Invalid ML-DSA-65 signature length".to_string(),
                                )
                            })?;
                        let pk = ml_dsa_65::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-65 public key: {}", e))
                        })?;
                        pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT)
                    }
                    SecurityLevel::High => {
                        let pk_arr: [u8; ML_DSA_87_PK_LEN] = quantum_pk.try_into().map_err(|_| {
                            QuantumError::InvalidKey("Invalid ML-DSA-87 public key length".to_string())
                        })?;
                        let sig_arr: [u8; ML_DSA_87_SIG_LEN] =
                            quantum_sig.try_into().map_err(|_| {
                                QuantumError::InvalidSignature(
                                    "Invalid ML-DSA-87 signature length".to_string(),
                                )
                            })?;
                        let pk = ml_dsa_87::PublicKey::try_from_bytes(pk_arr).map_err(|e| {
                            QuantumError::InvalidKey(format!("Invalid ML-DSA-87 public key: {}", e))
                        })?;
                        pk.verify(message, &sig_arr, FIPS_PURE_CONTEXT)
                    }
                    _ => {
                        return Err(QuantumError::UnsupportedSecurityLevel(
                            self.parameters.security_level,
                        ))
                    }
                };

                // Both signatures must be valid
                Ok(classical_valid && quantum_valid)
            }
        }
    }

    /// Deterministically derive a quantum keypair from a 64-byte seed.
    ///
    /// Uses domain-separated SHA3-512 to derive a 32-byte seed for NIST FIPS 204
    /// `ML-DSA.KeyGen_internal` (`Dilithium`) and NIST FIPS 205 `SLH-DSA` (`SphincsPlus`).
    pub fn from_seed(seed: &[u8; 64], parameters: QuantumParameters) -> Result<Self, QuantumError> {
        use rand::SeedableRng;
        use rand_chacha::ChaCha20Rng;

        let mut hasher = Sha3_512::new();
        hasher.update(b"supernova-quantum-keypair-from-seed-v2");
        hasher.update(seed);
        hasher.update([parameters.security_level]);
        let mut digest = hasher.finalize();

        let mut seed_bytes = [0u8; 32];
        seed_bytes.copy_from_slice(&digest[..32]);
        digest.zeroize();

        let result = match parameters.scheme {
            QuantumScheme::Dilithium | QuantumScheme::SphincsPlus => {
                let mut rng = ChaCha20Rng::from_seed(seed_bytes);
                Self::generate_with_rng(&mut rng, parameters)
            }
            _ => Self::generate(parameters),
        };
        seed_bytes.zeroize();
        result
    }

    /// Convert key pair to bytes
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();

        // Format: [public_key_len (4 bytes)][public_key][secret_key]
        bytes.extend_from_slice(&(self.public_key.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&self.public_key);
        bytes.extend_from_slice(&self.secret_key);

        bytes
    }

    /// Verify a signature with algorithm policy enforcement
    /// 
    /// SECURITY FIX (P0-003): This method enforces algorithm binding to prevent
    /// quantum signature downgrade attacks. It validates that the signature algorithm
    /// matches or upgrades from the public key's algorithm before verification.
    ///
    /// # Arguments
    /// * `message` - Message that was signed
    /// * `signature` - Signature bytes
    /// * `signature_params` - Parameters from the signature (includes claimed algorithm)
    /// * `policy` - Algorithm policy to enforce
    /// * `block_height` - Current blockchain height
    ///
    /// # Returns
    /// * `Ok(true)` - Signature is valid and algorithm transition is allowed
    /// * `Ok(false)` - Signature is cryptographically invalid
    /// * `Err(QuantumError)` - Algorithm downgrade attempt or policy violation
    ///
    /// # Security Guarantee
    /// This method ensures that:
    /// 1. Signature algorithm matches key algorithm (or is an allowed upgrade)
    /// 2. No downgrades are possible (e.g., Dilithium → Falcon forbidden)
    /// 3. All algorithm transitions are logged for audit
    pub fn verify_with_policy(
        &self,
        message: &[u8],
        signature: &[u8],
        signature_params: &QuantumParameters,
        policy: &AlgorithmPolicy,
        block_height: u64,
    ) -> Result<bool, QuantumError> {
        // CRITICAL SECURITY CHECK: Validate algorithm transition BEFORE verification
        // This prevents downgrade attacks where attacker substitutes weaker algorithm
        policy.validate_signature_transition(
            self.parameters.scheme,
            signature_params.scheme,
            block_height,
        )?;

        // Additional check: Enforce strict binding in the policy
        policy.enforce_algorithm_binding(
            self.parameters.scheme,
            signature_params.scheme,
        )?;

        // If we reach here, algorithm transition is valid - proceed with verification
        // Create a temporary keypair with the signature's parameters for verification
        let verify_keypair = QuantumKeyPair {
            public_key: self.public_key.clone(),
            secret_key: vec![], // Not needed for verification
            parameters: *signature_params, // Use signature's parameters
        };

        // Perform cryptographic verification
        verify_keypair.verify(message, signature)
    }
}

impl fmt::Debug for QuantumKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuantumKeyPair")
            .field("public_key", &hex::encode(&self.public_key))
            .field("secret_key", &"[REDACTED]")
            .field("parameters", &self.parameters)
            .finish()
    }
}

impl fmt::Debug for QuantumSecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dilithium(_) => f.write_str("QuantumSecretKey::Dilithium([REDACTED])"),
            Self::Falcon(_) => f.write_str("QuantumSecretKey::Falcon([REDACTED])"),
            Self::Sphincs(_) => f.write_str("QuantumSecretKey::Sphincs([REDACTED])"),
            Self::Hybrid(scheme, _, _) => write!(
                f,
                "QuantumSecretKey::Hybrid({:?}, [REDACTED], [REDACTED])",
                scheme
            ),
        }
    }
}

/// Sign a message with quantum-resistant signature
pub fn sign_quantum(keypair: &QuantumKeyPair, message: &[u8]) -> Result<Vec<u8>, QuantumError> {
    keypair.sign(message)
}

/// Verify a quantum-resistant signature
pub fn verify_quantum_signature(
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
    parameters: QuantumParameters,
) -> Result<bool, QuantumError> {
    // Create a keypair with just the public key
    let keypair = QuantumKeyPair {
        public_key: public_key.to_vec(),
        secret_key: vec![], // Empty secret key since we're only verifying
        parameters,
    };

    keypair.verify(message, signature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;

    #[test]
    fn test_dilithium_parameters() {
        let params1 = QuantumParameters::new(QuantumScheme::Dilithium);
        assert_eq!(params1.security_level, 3); // Default should be Medium

        let params2 = QuantumParameters::with_security_level(QuantumScheme::Dilithium, 5);
        assert_eq!(params2.security_level, 5); // Should be High
    }

    #[test]
    fn test_dilithium_signing_and_verification() {
        let mut rng = OsRng;
        let params = QuantumParameters::with_security_level(
            QuantumScheme::Dilithium,
            SecurityLevel::Medium.into(),
        );

        let keypair = QuantumKeyPair::generate(params).expect("Key generation should succeed");
        let message = b"This is a test message for quantum signature";

        // Sign the message
        let signature = keypair.sign(message).expect("Signing should succeed");

        // Verify the signature
        let result = keypair
            .verify(message, &signature)
            .expect("Verification should succeed");
        assert!(result, "Signature verification should return true");

        // Try with wrong message
        let wrong_message = b"This is a different message";
        let result = keypair
            .verify(wrong_message, &signature)
            .expect("Verification with wrong message should succeed");
        assert!(
            !result,
            "Verification with wrong message should return false"
        );
    }

    #[test]
    fn test_degenerate_all_zero_mldsa_pubkey_rejected() {
        let zero_65 = MLDSAPublicKey {
            bytes: vec![0u8; ML_DSA_65_PK_LEN],
            security_level: MLDSASecurityLevel::Level3,
        };
        let sig_65 = MLDSASignature {
            bytes: vec![0u8; ML_DSA_65_SIG_LEN],
        };
        assert!(zero_65.verify(b"msg", &sig_65).is_err());
        assert!(verify_quantum_signature(
            &vec![0u8; ML_DSA_87_PK_LEN],
            b"msg",
            &vec![0u8; ML_DSA_87_SIG_LEN],
            QuantumParameters::with_security_level(QuantumScheme::Dilithium, 5),
        )
        .is_err());
        // Default placeholder must never be all-zero t1.
        assert!(!is_degenerate_mldsa_pubkey(&MLDSAPublicKey::default().bytes));
    }

    #[test]
    fn test_falcon_not_implemented() {
        // Test Falcon with various security levels to ensure proper implementation
        let test_cases = vec![
            (SecurityLevel::Low, 1),
            (SecurityLevel::Medium, 3),
            (SecurityLevel::High, 5),
        ];

        for (level, level_value) in test_cases {
            let params = QuantumParameters::with_security_level(QuantumScheme::Falcon, level_value);
            let result = QuantumKeyPair::generate(params);

            // Falcon implementation status depends on security level support
            match result {
                Ok(keypair) => {
                    // If Falcon is implemented for this level, verify key sizes
                    assert!(
                        !keypair.public_key.is_empty(),
                        "Public key should not be empty"
                    );
                    assert!(
                        !keypair.secret_key.is_empty(),
                        "Secret key should not be empty"
                    );
                }
                Err(QuantumError::UnsupportedSecurityLevel(level)) => {
                    // Some security levels may not be supported
                    assert!(level > 0, "Invalid security level");
                }
                Err(QuantumError::CryptoOperationFailed(msg)) => {
                    // Implementation may be pending
                    assert!(
                        msg.contains("not yet implemented") || msg.contains("Not implemented"),
                        "Error should mention implementation pending, got: {}",
                        msg
                    );
                }
                Err(e) => panic!("Unexpected error type: {:?}", e),
            }
        }
    }

    #[test]
    fn test_falcon_default_security_level_signs_successfully() {
        // QuantumParameters::new() defaults security_level to 3 (Medium),
        // which is the natural, documented default-construction pattern for
        // every scheme in this module. Falcon must not error out on it, even
        // though Falcon itself only has two underlying parameter sets.
        let params = QuantumParameters::new(QuantumScheme::Falcon);
        assert_eq!(params.security_level, 3);

        // expected_signature_length() must also tolerate the default
        // (Medium) security level instead of erroring like the sign/verify
        // paths would without the shared SecurityLevel::from(u8) mapping.
        params
            .expected_signature_length()
            .expect("Falcon expected_signature_length should succeed under the default security level");

        let mut rng = OsRng;
        let keypair = QuantumKeyPair::generate_with_rng(&mut rng, params)
            .expect("Falcon key generation should succeed under the default security level");

        let message = b"falcon default security level regression message";
        let signature = keypair
            .sign(message)
            .expect("Falcon signing should succeed under the default security level");

        let valid = keypair
            .verify(message, &signature)
            .expect("Falcon verification should succeed under the default security level");
        assert!(valid, "Falcon signature should verify under the default security level");
    }

    #[test]
    fn test_falcon_expected_signature_length_matches_real_signature() {
        use crate::crypto::falcon_real::FalconSecurityLevel;

        // Falcon only supports NIST levels 1 (Falcon-512) and 5 (Falcon-1024).
        for level_value in [1u8, 5u8] {
            let params = QuantumParameters::with_security_level(QuantumScheme::Falcon, level_value);

            let expected_len = params
                .expected_signature_length()
                .expect("Falcon signature length should be computable, not a placeholder error");

            // expected_signature_length() must delegate to the same real
            // constant that the rest of the codebase treats as the
            // authoritative Falcon signature buffer size.
            let falcon_level = FalconSecurityLevel::from_level(level_value)
                .expect("supported Falcon level");
            assert_eq!(
                expected_len,
                falcon_level.signature_length(),
                "expected_signature_length() must match FalconSecurityLevel::signature_length() for level {}",
                level_value
            );

            let mut rng = OsRng;
            let keypair = QuantumKeyPair::generate_with_rng(&mut rng, params)
                .expect("Falcon key generation should succeed for supported level");
            let message = b"expected_signature_length regression message";
            let signature = keypair
                .sign(message)
                .expect("Falcon signing should succeed");

            // Falcon is a variable-length (compressed) signature scheme, so a
            // real signature may be shorter than the declared maximum, but it
            // must never exceed the buffer size callers are told to expect.
            assert!(
                signature.len() <= expected_len,
                "real Falcon signature ({} bytes) must not exceed expected_signature_length() ({} bytes) for level {}",
                signature.len(),
                expected_len,
                level_value
            );
        }

        // The project-wide default security_level (3, Medium) must be
        // tolerated like every other scheme instead of erroring: it maps to
        // Falcon-1024 (NIST level 5) via the shared SecurityLevel::from(u8)
        // convention used by falcon_security_level_for().
        let default_level = QuantumParameters::with_security_level(QuantumScheme::Falcon, 3);
        let default_expected_len = default_level
            .expected_signature_length()
            .expect("Falcon security level 3 (default Medium) should be tolerated, not error");
        assert_eq!(
            default_expected_len,
            FalconSecurityLevel::Falcon1024.signature_length(),
            "Falcon security level 3 (Medium) should map to Falcon-1024, matching sign/verify/generate"
        );
    }

    #[test]
    fn test_hybrid_expected_signature_length_is_upper_bound() {
        // Hybrid signatures are `2-byte length prefix || classical_sig ||
        // dilithium_sig`, where the secp256k1 classical part is DER-encoded
        // and therefore variable-length. expected_signature_length() must
        // report an UPPER BOUND that a real signature never exceeds, so that
        // any size-based validation accepts genuine hybrid signatures.
        for classical in [ClassicalScheme::Secp256k1, ClassicalScheme::Ed25519] {
            let params = QuantumParameters::with_security_level(
                QuantumScheme::Hybrid(classical),
                SecurityLevel::Medium as u8,
            );

            let expected_len = params
                .expected_signature_length()
                .expect("Hybrid signature length should be computable");

            let mut rng = OsRng;
            let keypair = QuantumKeyPair::generate_with_rng(&mut rng, params)
                .expect("Hybrid key generation should succeed");
            let message = b"hybrid expected_signature_length regression message";

            // Sign several times: ECDSA DER encoding length varies with the
            // signature values, so exercise multiple signatures to guard
            // against the previous under-count (64 + dilithium) that rejected
            // real DER-encoded signatures.
            for _ in 0..16 {
                let signature = keypair
                    .sign(message)
                    .expect("Hybrid signing should succeed");
                assert!(
                    signature.len() <= expected_len,
                    "real hybrid signature ({} bytes) must not exceed expected_signature_length() ({} bytes) for {:?}",
                    signature.len(),
                    expected_len,
                    classical
                );
            }
        }
    }

    #[test]
    fn test_sphincs_signing_and_verification() {
        let mut rng = OsRng;
        let parameters = QuantumParameters {
            scheme: QuantumScheme::SphincsPlus,
            security_level: SecurityLevel::Low as u8,
        };

        let keypair = QuantumKeyPair::generate(parameters).expect("SPHINCS+ key generation failed");

        let message = b"Test message for SPHINCS+ signatures";
        let signature = keypair.sign(message).expect("SPHINCS+ signing failed");

        let result = keypair
            .verify(message, &signature)
            .expect("SPHINCS+ verification failed");
        assert!(result, "SPHINCS+ signature verification should succeed");

        // Modify message to test failed verification
        let modified_message = b"Modified message for SPHINCS+ signatures";
        let modified_result = keypair
            .verify(modified_message, &signature)
            .expect("SPHINCS+ verification operation failed");
        assert!(
            !modified_result,
            "SPHINCS+ signature verification should fail for modified message"
        );
    }

    #[test]
    fn test_hybrid_signing_and_verification() {
        let mut rng = OsRng;

        // Test both hybrid schemes
        let test_schemes = [
            (ClassicalScheme::Secp256k1, SecurityLevel::Low as u8),
            (ClassicalScheme::Ed25519, SecurityLevel::Medium as u8),
        ];

        for (classical_scheme, security_level) in test_schemes.iter() {
            let parameters = QuantumParameters {
                scheme: QuantumScheme::Hybrid(*classical_scheme),
                security_level: *security_level,
            };

            let keypair =
                QuantumKeyPair::generate(parameters).expect("Hybrid key generation failed");

            let message = b"Test message for hybrid signatures";
            let signature = keypair.sign(message).expect("Hybrid signing failed");

            let result = keypair
                .verify(message, &signature)
                .expect("Hybrid verification failed");
            assert!(result, "Hybrid signature verification should succeed");

            // Modify message to test failed verification
            let modified_message = b"Modified message for hybrid signatures";
            let modified_result = keypair
                .verify(modified_message, &signature)
                .expect("Hybrid verification operation failed");
            assert!(
                !modified_result,
                "Hybrid signature verification should fail for modified message"
            );
        }
    }

    #[test]
    fn test_quantum_signature_security() {
        // CRITICAL SECURITY TEST: Verify that quantum signatures cannot be forged
        let mut rng = OsRng;

        // Test all quantum schemes
        let schemes = [
            (QuantumScheme::Dilithium, vec![2u8, 3u8, 5u8]),
            (QuantumScheme::SphincsPlus, vec![1u8, 3u8, 5u8]),
        ];

        for (scheme, security_levels) in schemes.iter() {
            for security_level in security_levels {
                let params = QuantumParameters::with_security_level(*scheme, *security_level);

                // Generate a legitimate key pair
                let legitimate_keypair =
                    QuantumKeyPair::generate(params).expect("Key generation should succeed");

                // Generate an attacker's key pair
                let attacker_keypair = QuantumKeyPair::generate(params)
                    .expect("Attacker key generation should succeed");

                let message = b"Critical transaction: Send 1000 NOVA to attacker";

                // Sign with legitimate key
                let legitimate_signature = legitimate_keypair
                    .sign(message)
                    .expect("Legitimate signing should succeed");

                // Verify legitimate signature works
                assert!(
                    legitimate_keypair
                        .verify(message, &legitimate_signature)
                        .unwrap(),
                    "Legitimate signature should verify"
                );

                // CRITICAL TEST 1: Attacker cannot use their signature on legitimate public key
                let attacker_signature = attacker_keypair
                    .sign(message)
                    .expect("Attacker signing should succeed");

                assert!(
                    !legitimate_keypair
                        .verify(message, &attacker_signature)
                        .unwrap(),
                    "Attacker signature should NOT verify with legitimate public key"
                );

                // CRITICAL TEST 2: Random bytes should not verify as valid signature
                let random_signature = vec![0u8; legitimate_signature.len()];
                assert!(
                    !legitimate_keypair
                        .verify(message, &random_signature)
                        .unwrap(),
                    "Random bytes should NOT verify as valid signature"
                );

                // CRITICAL TEST 3: Modified signature should not verify
                let mut modified_signature = legitimate_signature.clone();
                if !modified_signature.is_empty() {
                    modified_signature[0] ^= 0xFF; // Flip bits in first byte
                }
                assert!(
                    !legitimate_keypair
                        .verify(message, &modified_signature)
                        .unwrap(),
                    "Modified signature should NOT verify"
                );

                // CRITICAL TEST 4: Signature from one message should not work for another
                let other_message = b"Different transaction: Send 1 NOVA to charity";
                assert!(
                    !legitimate_keypair
                        .verify(other_message, &legitimate_signature)
                        .unwrap(),
                    "Signature for one message should NOT verify for different message"
                );
            }
        }
    }

    #[test]
    fn test_hybrid_quantum_signature_security() {
        // Test that hybrid signatures require BOTH classical and quantum parts to be valid
        let mut rng = OsRng;

        let params = QuantumParameters::with_security_level(
            QuantumScheme::Hybrid(ClassicalScheme::Ed25519),
            3,
        );

        let keypair1 = QuantumKeyPair::generate(params).unwrap();
        let keypair2 = QuantumKeyPair::generate(params).unwrap();

        let message = b"Hybrid security test message";
        let signature1 = keypair1.sign(message).unwrap();

        // Valid signature should verify
        assert!(keypair1.verify(message, &signature1).unwrap());

        // Different keypair's signature should not verify
        let signature2 = keypair2.sign(message).unwrap();
        assert!(!keypair1.verify(message, &signature2).unwrap());

        // Corrupting classical part should fail verification
        let mut corrupt_classical = signature1.clone();
        if corrupt_classical.len() > 10 {
            corrupt_classical[5] ^= 0xFF;
        }
        assert!(!keypair1.verify(message, &corrupt_classical).unwrap());

        // Corrupting quantum part should fail verification
        let mut corrupt_quantum = signature1.clone();
        if corrupt_quantum.len() > 100 {
            let idx = corrupt_quantum.len() - 10;
            corrupt_quantum[idx] ^= 0xFF;
        }
        assert!(!keypair1.verify(message, &corrupt_quantum).unwrap());
    }

    // SECURITY FIX [P1-004]: Comprehensive tests for malformed hybrid key parsing
    #[test]
    fn test_hybrid_key_parsing_bounds_validation() {
        // Test: Empty secret key
        let mut invalid_keypair = QuantumKeyPair {
            public_key: vec![0u8; 100],
            secret_key: vec![],
            parameters: QuantumParameters {
                scheme: QuantumScheme::Hybrid(ClassicalScheme::Secp256k1),
                security_level: 3,
            },
        };
        let result = invalid_keypair.sign(b"test");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Secret key too short (missing length prefix)
        invalid_keypair.secret_key = vec![0u8; 1];
        let result = invalid_keypair.sign(b"test");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Invalid classical key length (not 32 bytes)
        let mut invalid_key = vec![0u8; 2];
        invalid_key.extend_from_slice(&31u16.to_be_bytes()); // Wrong length: 31 instead of 32
        invalid_key.extend_from_slice(&vec![0u8; 31]); // Only 31 bytes
        invalid_key.extend_from_slice(&vec![0u8; 4000]); // Quantum key
        invalid_keypair.secret_key = invalid_key;
        let result = invalid_keypair.sign(b"test");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Classical key length causes integer overflow
        let mut invalid_key = vec![0u8; 2];
        invalid_key.extend_from_slice(&(usize::MAX as u16).to_be_bytes()); // Max u16
        invalid_keypair.secret_key = invalid_key;
        let result = invalid_keypair.sign(b"test");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Secret key too short for quantum key
        let mut invalid_key = vec![0u8; 2];
        invalid_key.extend_from_slice(&32u16.to_be_bytes()); // Correct classical length
        invalid_key.extend_from_slice(&vec![0u8; 32]); // Classical key
        invalid_key.extend_from_slice(&vec![0u8; 100]); // Quantum key too short (need 4000 for level 3)
        invalid_keypair.secret_key = invalid_key;
        let result = invalid_keypair.sign(b"test");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));
    }

    #[test]
    fn test_hybrid_signature_parsing_bounds_validation() {
        // Create a valid keypair first
        let params = QuantumParameters {
            scheme: QuantumScheme::Hybrid(ClassicalScheme::Secp256k1),
            security_level: 3,
        };
        let keypair = QuantumKeyPair::generate(params).unwrap();
        let message = b"test";
        let valid_signature = keypair.sign(message).unwrap();

        // Test: Empty signature
        let result = keypair.verify(message, &[]);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidSignature(_)
        ));

        // Test: Signature too short (missing length prefix)
        let result = keypair.verify(message, &[0u8; 1]);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidSignature(_)
        ));

        // Test: Classical signature length too large
        let mut invalid_sig = vec![0u8; 2];
        invalid_sig.extend_from_slice(&(1000u16).to_be_bytes()); // Too large
        invalid_sig.extend_from_slice(&vec![0u8; 100]);
        let result = keypair.verify(message, &invalid_sig);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidSignature(_)
        ));

        // Test: Classical signature length zero
        let mut invalid_sig = vec![0u8; 2];
        invalid_sig.extend_from_slice(&0u16.to_be_bytes()); // Zero length
        invalid_sig.extend_from_slice(&vec![0u8; 100]);
        let result = keypair.verify(message, &invalid_sig);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidSignature(_)
        ));

        // Test: Signature too short for quantum part
        let mut invalid_sig = vec![0u8; 2];
        invalid_sig.extend_from_slice(&(70u16).to_be_bytes()); // Classical sig length
        invalid_sig.extend_from_slice(&vec![0u8; 70]); // Classical signature
        invalid_sig.extend_from_slice(&vec![0u8; 100]); // Quantum signature too short
        let result = keypair.verify(message, &invalid_sig);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidSignature(_) | QuantumError::UnsupportedSecurityLevel(_)
        ));
    }

    #[test]
    fn test_hybrid_public_key_parsing_bounds_validation() {
        // Create a valid keypair
        let params = QuantumParameters {
            scheme: QuantumScheme::Hybrid(ClassicalScheme::Secp256k1),
            security_level: 3,
        };
        let keypair = QuantumKeyPair::generate(params).unwrap();
        let message = b"test";
        let signature = keypair.sign(message).unwrap();

        // Test: Empty public key
        let mut invalid_keypair = QuantumKeyPair {
            public_key: vec![],
            secret_key: keypair.secret_key.clone(),
            parameters: keypair.parameters,
        };
        let result = invalid_keypair.verify(message, &signature);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Public key too short (missing length prefix)
        invalid_keypair.public_key = vec![0u8; 1];
        let result = invalid_keypair.verify(message, &signature);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Classical public key length too large
        let mut invalid_pk = vec![0u8; 2];
        invalid_pk.extend_from_slice(&(500u16).to_be_bytes()); // Too large
        invalid_pk.extend_from_slice(&vec![0u8; 100]);
        invalid_keypair.public_key = invalid_pk;
        let result = invalid_keypair.verify(message, &signature);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Classical public key length zero
        let mut invalid_pk = vec![0u8; 2];
        invalid_pk.extend_from_slice(&0u16.to_be_bytes()); // Zero length
        invalid_pk.extend_from_slice(&vec![0u8; 100]);
        invalid_keypair.public_key = invalid_pk;
        let result = invalid_keypair.verify(message, &signature);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_)
        ));

        // Test: Public key too short for quantum part
        let mut invalid_pk = vec![0u8; 2];
        invalid_pk.extend_from_slice(&(33u16).to_be_bytes()); // Classical pk length
        invalid_pk.extend_from_slice(&vec![0u8; 33]); // Classical public key
        invalid_pk.extend_from_slice(&vec![0u8; 100]); // Quantum key too short
        invalid_keypair.public_key = invalid_pk;
        let result = invalid_keypair.verify(message, &signature);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_) | QuantumError::UnsupportedSecurityLevel(_)
        ));
    }

    #[test]
    fn test_hybrid_key_parsing_integer_overflow_protection() {
        // Test: Classical key length that would cause overflow when adding
        let params = QuantumParameters {
            scheme: QuantumScheme::Hybrid(ClassicalScheme::Secp256k1),
            security_level: 3,
        };

        // Create a key with maximum u16 value for classical_sk_len
        // This should trigger overflow protection
        let mut invalid_key = vec![0u8; 2];
        invalid_key.extend_from_slice(&(u16::MAX).to_be_bytes()); // Max u16: 65535
        invalid_key.extend_from_slice(&vec![0u8; 65535]); // Try to allocate max size
        invalid_key.extend_from_slice(&vec![0u8; 4000]); // Quantum key

        let mut invalid_keypair = QuantumKeyPair {
            public_key: vec![0u8; 2000],
            secret_key: invalid_key,
            parameters: params,
        };

        // This should fail with overflow protection or invalid length check
        let result = invalid_keypair.sign(b"test");
        assert!(result.is_err());
        // Should either fail on invalid length check (32 expected) or overflow protection
        assert!(matches!(
            result.unwrap_err(),
            QuantumError::InvalidKey(_) | QuantumError::UnsupportedSecurityLevel(_)
        ));
    }

    /// SECURITY FIX (P2-002): Comprehensive tests for algorithm downgrade prevention
    /// These tests verify that the AlgorithmPolicy correctly prevents downgrade attacks
    /// where an attacker attempts to use a weaker signature algorithm than the key was created with.

    #[test]
    fn test_algorithm_downgrade_prevention_mldsa() {
        let policy = AlgorithmPolicy::migration();
        let block_height = 1000;

        // SECURITY TEST: ML-DSA → Falcon downgrade should be REJECTED
        let result = policy.validate_signature_transition(
            QuantumScheme::Dilithium,
            QuantumScheme::Falcon,
            block_height,
        );
        assert!(
            result.is_err(),
            "ML-DSA → Falcon downgrade should be rejected"
        );
        assert!(
            matches!(result.unwrap_err(), QuantumError::AlgorithmDowngrade { .. }),
            "Should return AlgorithmDowngrade error"
        );

        // SECURITY TEST: ML-DSA → SPHINCS+ upgrade should be ALLOWED
        let result = policy.validate_signature_transition(
            QuantumScheme::Dilithium,
            QuantumScheme::SphincsPlus,
            block_height,
        );
        assert!(
            result.is_ok(),
            "ML-DSA → SPHINCS+ upgrade should be allowed"
        );

        // SECURITY TEST: Same algorithm should be ALLOWED
        let result = policy.validate_signature_transition(
            QuantumScheme::Dilithium,
            QuantumScheme::Dilithium,
            block_height,
        );
        assert!(
            result.is_ok(),
            "Same algorithm should always be allowed"
        );
    }

    #[test]
    fn test_algorithm_downgrade_prevention_sphincs() {
        let policy = AlgorithmPolicy::migration();
        let block_height = 1000;

        // SECURITY TEST: SPHINCS+ → ML-DSA downgrade should be REJECTED
        let result = policy.validate_signature_transition(
            QuantumScheme::SphincsPlus,
            QuantumScheme::Dilithium,
            block_height,
        );
        assert!(
            result.is_err(),
            "SPHINCS+ → ML-DSA downgrade should be rejected"
        );
        assert!(
            matches!(result.unwrap_err(), QuantumError::AlgorithmDowngrade { .. }),
            "Should return AlgorithmDowngrade error"
        );

        // SECURITY TEST: SPHINCS+ → Falcon downgrade should be REJECTED
        let result = policy.validate_signature_transition(
            QuantumScheme::SphincsPlus,
            QuantumScheme::Falcon,
            block_height,
        );
        assert!(
            result.is_err(),
            "SPHINCS+ → Falcon downgrade should be rejected"
        );
    }

    #[test]
    fn test_algorithm_downgrade_prevention_falcon() {
        let policy = AlgorithmPolicy::migration();
        let block_height = 1000;

        // SECURITY TEST: Falcon → ML-DSA upgrade should be ALLOWED
        let result = policy.validate_signature_transition(
            QuantumScheme::Falcon,
            QuantumScheme::Dilithium,
            block_height,
        );
        assert!(
            result.is_ok(),
            "Falcon → ML-DSA upgrade should be allowed"
        );

        // SECURITY TEST: Falcon → SPHINCS+ upgrade should be ALLOWED
        let result = policy.validate_signature_transition(
            QuantumScheme::Falcon,
            QuantumScheme::SphincsPlus,
            block_height,
        );
        assert!(
            result.is_ok(),
            "Falcon → SPHINCS+ upgrade should be allowed"
        );
    }

    #[test]
    fn test_algorithm_policy_enforcement_at_verification() {
        let policy = AlgorithmPolicy::migration();
        let block_height = 1000;

        // Create ML-DSA keypair
        let key_params = QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 3,
        };
        let keypair = QuantumKeyPair::generate(key_params).expect("ML-DSA key generation failed");
        let message = b"Test message for policy enforcement";

        // Sign with ML-DSA (same algorithm - should work)
        let signature = keypair.sign(message).expect("Signing failed");

        // SECURITY TEST: verify_with_policy should enforce policy
        // Try to verify with Falcon parameters (downgrade attempt)
        let sig_params_falcon = QuantumParameters {
            scheme: QuantumScheme::Falcon,
            security_level: 3,
        };

        let result = keypair.verify_with_policy(
            message,
            &signature,
            &sig_params_falcon,
            &policy,
            block_height,
        );

        assert!(
            result.is_err(),
            "verify_with_policy should reject downgrade attempt"
        );
        assert!(
            matches!(result.unwrap_err(), QuantumError::AlgorithmDowngrade { .. }),
            "Should return AlgorithmDowngrade error"
        );
    }

    #[test]
    fn test_algorithm_transition_rules() {
        let policy = AlgorithmPolicy::migration();
        let block_height = 1000;

        // SECURITY TEST: Verify all allowed upgrade paths
        let allowed_upgrades = vec![
            (QuantumScheme::Falcon, QuantumScheme::Dilithium),
            (QuantumScheme::Falcon, QuantumScheme::SphincsPlus),
            (QuantumScheme::Dilithium, QuantumScheme::SphincsPlus),
            (
                QuantumScheme::Hybrid(ClassicalScheme::Secp256k1),
                QuantumScheme::Dilithium,
            ),
        ];

        for (from, to) in allowed_upgrades {
            let result = policy.validate_signature_transition(from, to, block_height);
            assert!(
                result.is_ok(),
                "Upgrade from {:?} to {:?} should be allowed",
                from,
                to
            );
        }

        // SECURITY TEST: Verify all forbidden downgrade paths
        let forbidden_downgrades = vec![
            (QuantumScheme::Dilithium, QuantumScheme::Falcon),
            (QuantumScheme::SphincsPlus, QuantumScheme::Dilithium),
            (QuantumScheme::SphincsPlus, QuantumScheme::Falcon),
        ];

        for (from, to) in forbidden_downgrades {
            let result = policy.validate_signature_transition(from, to, block_height);
            assert!(
                result.is_err(),
                "Downgrade from {:?} to {:?} should be rejected",
                from,
                to
            );
        }
    }

    #[test]
    fn test_invalid_algorithm_rejection() {
        let mut policy = AlgorithmPolicy::migration();
        policy.allowed_schemes.clear();

        let result = policy.validate_signature_transition(
            QuantumScheme::Dilithium,
            QuantumScheme::Dilithium,
            1000,
        );

        assert!(
            result.is_err(),
            "Algorithm not in allowed set should be rejected"
        );
        assert!(
            matches!(result.unwrap_err(), QuantumError::AlgorithmNotAllowed(_)),
            "Should return AlgorithmNotAllowed error"
        );
    }

    #[test]
    fn test_strict_mode_enforcement() {
        let policy = AlgorithmPolicy::strict();

        // SECURITY TEST: Strict mode should reject ALL transitions (even upgrades)
        let result = policy.enforce_algorithm_binding(
            QuantumScheme::Dilithium,
            QuantumScheme::SphincsPlus,
        );

        assert!(
            result.is_err(),
            "Strict mode should reject all algorithm transitions"
        );
        assert!(
            matches!(result.unwrap_err(), QuantumError::AlgorithmMismatch { .. }),
            "Should return AlgorithmMismatch error in strict mode"
        );
    }

    #[test]
    fn test_premature_transition_prevention() {
        let mut policy = AlgorithmPolicy::migration();
        policy.transition_height = Some(5000);
        let current_height = 1000;

        // SECURITY TEST: Transition before allowed height should be rejected
        let result = policy.validate_signature_transition(
            QuantumScheme::Falcon,
            QuantumScheme::Dilithium,
            current_height,
        );

        assert!(
            result.is_err(),
            "Premature transition should be rejected"
        );
        assert!(
            matches!(result.unwrap_err(), QuantumError::PrematureTransition { .. }),
            "Should return PrematureTransition error"
        );
    }

    #[test]
    fn test_is_upgrade_or_same_comprehensive() {
        let policy = AlgorithmPolicy::migration();

        // SECURITY TEST: Verify is_upgrade_or_same correctly identifies upgrades
        assert!(
            policy.is_upgrade_or_same(QuantumScheme::Falcon, QuantumScheme::Dilithium),
            "Falcon → ML-DSA should be identified as upgrade"
        );
        assert!(
            !policy.is_upgrade_or_same(QuantumScheme::Dilithium, QuantumScheme::Falcon),
            "ML-DSA → Falcon should be identified as downgrade"
        );
        assert!(
            policy.is_upgrade_or_same(QuantumScheme::Dilithium, QuantumScheme::Dilithium),
            "Same algorithm should always be allowed"
        );
    }

    #[test]
    fn test_quantum_keypair_implements_zeroize_on_drop() {
        // Compile-time guarantee that `QuantumKeyPair` opts into the
        // zeroize-on-drop cascade. If someone strips `ZeroizeOnDrop` from the
        // derive list on the struct definition in a later refactor, this
        // function will fail to monomorphise and the test will fail to build
        // — which is the strongest regression signal we can give for a
        // memory-hygiene property that is otherwise invisible at runtime.
        fn assert_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
        assert_zeroize_on_drop::<QuantumKeyPair>();
    }

    #[test]
    fn test_quantum_keypair_zeroize_wipes_secret_key() {
        // Explicit `.zeroize()` must clear the secret-key buffer. The derive
        // macro expands to per-field zeroize calls, and `Vec<u8>::zeroize`
        // overwrites the backing allocation with zeros and resets length to
        // zero — observable through `len()` and, where we still hold the
        // buffer, a byte-by-byte check of the cleared Vec.
        let params = QuantumParameters::with_security_level(
            QuantumScheme::Dilithium,
            SecurityLevel::Medium.into(),
        );
        let mut keypair = QuantumKeyPair::generate(params)
            .expect("keypair generation must succeed");

        let original_secret_len = keypair.secret_key.len();
        assert!(
            original_secret_len > 0,
            "a freshly generated Dilithium secret key must be non-empty"
        );
        assert!(
            keypair.secret_key.iter().any(|&b| b != 0),
            "a freshly generated secret key should not be all-zero before zeroize"
        );

        // Public key is `#[zeroize(skip)]` and must survive zeroization —
        // pin its contents so we can verify only secret material is wiped.
        let public_key_before = keypair.public_key.clone();

        keypair.zeroize();

        assert_eq!(
            keypair.secret_key.len(),
            0,
            "Vec<u8>::zeroize must reset the secret key length to 0"
        );
        assert!(
            keypair.secret_key.iter().all(|&b| b == 0),
            "every live byte of the secret key must be zero after zeroize"
        );

        assert_eq!(
            keypair.public_key, public_key_before,
            "public key carries `#[zeroize(skip)]` and must be unchanged"
        );
    }
}
