//! Key Encapsulation Mechanism (KEM) for post-quantum key exchange
//!
//! This module provides post-quantum secure key encapsulation using
//! finalized NIST FIPS 203 **ML-KEM-1024** (NIST Level 5, module rank `k = 4`,
//! pure Rust, zero unsafe) in alignment with CIRG Statement #1 recommendations
//! to select maximum module rank alongside hybrid classical+PQ transport.

use fips203::{ml_kem_1024, ml_kem_768};
use fips203::traits::{Decaps, Encaps, KeyGen, SerDes};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_512};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// NIST FIPS 203 ML-KEM-1024 (NIST Level 5, `k = 4`) canonical wire sizes.
pub const ML_KEM_1024_EK_LEN: usize = ml_kem_1024::EK_LEN;
pub const ML_KEM_1024_DK_LEN: usize = ml_kem_1024::DK_LEN;
pub const ML_KEM_1024_CT_LEN: usize = ml_kem_1024::CT_LEN;

/// Retained NIST FIPS 203 ML-KEM-768 wire size constants for backwards-compatible callers.
pub const ML_KEM_768_EK_LEN: usize = ml_kem_768::EK_LEN;
pub const ML_KEM_768_DK_LEN: usize = ml_kem_768::DK_LEN;
pub const ML_KEM_768_CT_LEN: usize = ml_kem_768::CT_LEN;
pub const ML_KEM_SHARED_SECRET_LEN: usize = fips203::SSK_LEN;

/// KEM errors
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum KemError {
    #[error("Invalid public key: {0}")]
    InvalidPublicKey(String),

    #[error("Invalid ciphertext: {0}")]
    InvalidCiphertext(String),

    #[error("Invalid secret key: {0}")]
    InvalidSecretKey(String),

    #[error("Decapsulation failed: {0}")]
    DecapsulationFailed(String),

    #[error("Key generation failed: {0}")]
    KeyGenerationFailed(String),

    #[error("Serialization error: {0}")]
    SerializationError(String),
}

/// KEM key pair
///
/// SECURITY FIX (P1-001): Added Zeroize and ZeroizeOnDrop to ensure
/// secret key material is securely erased from memory when dropped.
///
/// SECURITY FIX (R5-17): Replaced the derived `Debug` with a manual impl that
/// redacts `secret_key`, preventing the raw Kyber-768 secret key from leaking
/// into logs via `{:?}` formatting (directly or through containers such as
/// `QuantumP2PConfig`, whose derived `Debug` delegates to this impl).
///
/// NOTE: `Serialize`/`Deserialize` are intentionally retained (required by
/// `test_kem_serialization` and persistence paths). Be aware that
/// serialization emits the secret key as plaintext bytes; callers must only
/// persist `KemKeyPair` through an appropriately encrypted/protected channel.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct KemKeyPair {
    /// Public key - can be safely shared
    #[zeroize(skip)]
    pub public_key: Vec<u8>,
    /// Secret key - will be zeroized on drop
    pub secret_key: Vec<u8>,
}

impl std::fmt::Debug for KemKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KemKeyPair")
            .field("public_key", &hex::encode(&self.public_key))
            .field("secret_key", &"[REDACTED]")
            .finish()
    }
}

impl KemKeyPair {
    /// Generate a new KEM key pair using finalized NIST FIPS 203 ML-KEM-1024 (Level 5, `k = 4`).
    pub fn generate() -> Result<Self, KemError> {
        let (ek, dk) = ml_kem_1024::KG::try_keygen()
            .map_err(|e| KemError::KeyGenerationFailed(e.to_string()))?;

        Ok(Self {
            public_key: ek.into_bytes().to_vec(),
            secret_key: dk.into_bytes().to_vec(),
        })
    }

    /// Deterministically generate an ML-KEM-1024 key pair from two 32-byte seeds
    /// `(d, z)` per NIST FIPS 203 `ML-KEM.KeyGen_internal`.
    pub fn generate_from_seed(d: [u8; 32], z: [u8; 32]) -> Self {
        let (ek, dk) = ml_kem_1024::KG::keygen_from_seed(d, z);
        Self {
            public_key: ek.into_bytes().to_vec(),
            secret_key: dk.into_bytes().to_vec(),
        }
    }

    /// Get public key bytes
    pub fn public_key_bytes(&self) -> &[u8] {
        &self.public_key
    }

    /// Get secret key bytes
    pub fn secret_key_bytes(&self) -> &[u8] {
        &self.secret_key
    }
}

/// Encapsulate a shared secret using finalized NIST FIPS 203 ML-KEM-1024 (Level 5).
pub fn encapsulate(public_key: &[u8]) -> Result<(Vec<u8>, Vec<u8>), KemError> {
    let ek_bytes: [u8; ML_KEM_1024_EK_LEN] = public_key.try_into().map_err(|_| {
        KemError::InvalidPublicKey(format!(
            "Expected {} bytes (ML-KEM-1024), got {}",
            ML_KEM_1024_EK_LEN,
            public_key.len()
        ))
    })?;

    let ek = ml_kem_1024::EncapsKey::try_from_bytes(ek_bytes)
        .map_err(|e| KemError::InvalidPublicKey(format!("Failed to parse ML-KEM-1024 key: {}", e)))?;

    let (shared_secret, ciphertext) = ek
        .try_encaps()
        .map_err(|e| KemError::KeyGenerationFailed(format!("ML-KEM-1024 encaps failed: {}", e)))?;

    Ok((
        ciphertext.into_bytes().to_vec(),
        shared_secret.into_bytes().to_vec(),
    ))
}

/// Decapsulate a shared secret using finalized NIST FIPS 203 ML-KEM-1024 (Level 5).
pub fn decapsulate(secret_key: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, KemError> {
    let dk_bytes: zeroize::Zeroizing<[u8; ML_KEM_1024_DK_LEN]> = zeroize::Zeroizing::new(
        secret_key.try_into().map_err(|_| {
            KemError::InvalidSecretKey(format!(
                "Invalid secret key size: expected {} bytes (ML-KEM-1024), got {}",
                ML_KEM_1024_DK_LEN,
                secret_key.len()
            ))
        })?,
    );

    let ct_bytes: [u8; ML_KEM_1024_CT_LEN] = ciphertext.try_into().map_err(|_| {
        KemError::InvalidCiphertext(format!(
            "Invalid ciphertext size: expected {} bytes (ML-KEM-1024), got {}",
            ML_KEM_1024_CT_LEN,
            ciphertext.len()
        ))
    })?;

    let dk = ml_kem_1024::DecapsKey::try_from_bytes(*dk_bytes).map_err(|e| {
        KemError::InvalidSecretKey(format!("Failed to parse ML-KEM-1024 secret key: {}", e))
    })?;

    let ct = ml_kem_1024::CipherText::try_from_bytes(ct_bytes).map_err(|e| {
        KemError::InvalidCiphertext(format!("Failed to parse ML-KEM-1024 ciphertext: {}", e))
    })?;

    let shared_secret = dk
        .try_decaps(&ct)
        .map_err(|e| KemError::DecapsulationFailed(format!("ML-KEM-1024 decaps failed: {}", e)))?;

    Ok(shared_secret.into_bytes().to_vec())
}

/// Derive a 32-byte hybrid post-quantum P2P session key by combining a
/// classical X25519 ECDH secret with a NIST FIPS 203 ML-KEM-1024 (Level 5, `k = 4`)
/// shared secret and handshake transcript context via domain-separated SHA3-512.
///
/// The resulting key remains confidential as long as *either* X25519 *or*
/// ML-KEM-1024 remains unbroken (IND-CCA2 hybrid combiner).
pub fn derive_hybrid_p2p_session_key(
    classical_secret: &[u8],
    ml_kem_secret: &[u8],
    transcript_context: &[u8],
) -> Result<[u8; 32], KemError> {
    if ml_kem_secret.len() != ML_KEM_SHARED_SECRET_LEN {
        return Err(KemError::InvalidCiphertext(format!(
            "ML-KEM shared secret must be {} bytes, got {}",
            ML_KEM_SHARED_SECRET_LEN,
            ml_kem_secret.len()
        )));
    }
    let mut hasher = Sha3_512::new();
    hasher.update(b"supernova-p2p-hybrid-x25519-mlkem1024-v2");
    hasher.update((classical_secret.len() as u32).to_be_bytes());
    hasher.update(classical_secret);
    hasher.update((ml_kem_secret.len() as u32).to_be_bytes());
    hasher.update(ml_kem_secret);
    hasher.update((transcript_context.len() as u32).to_be_bytes());
    hasher.update(transcript_context);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..32]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

#[test]
fn test_kem_debug_redacts_secret_key() {
    // SECURITY FIX (R5-17): Debug formatting must never leak the raw secret key.
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");
    let debug_str = format!("{:?}", keypair);

    // Secret key must be redacted, not printed.
    assert!(debug_str.contains("[REDACTED]"), "secret_key must be redacted");
    let secret_hex = hex::encode(&keypair.secret_key);
    assert!(
        !debug_str.contains(&secret_hex),
        "Debug output must not contain the raw secret key bytes"
    );
    // Public key remains visible for diagnostics.
    assert!(debug_str.contains(&hex::encode(&keypair.public_key)));
}

#[test]
fn test_kem_key_generation() {
    // Verify key generation produces valid NIST FIPS 203 ML-KEM-1024 (Level 5) keys
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");

    // Verify key sizes match NIST FIPS 203 ML-KEM-1024 specification (1568B ek, 3168B dk)
    assert_eq!(
        keypair.public_key.len(),
        ML_KEM_1024_EK_LEN,
        "Public key size must match ML-KEM-1024 specification"
    );
    assert_eq!(
        keypair.secret_key.len(),
        ML_KEM_1024_DK_LEN,
        "Secret key size must match ML-KEM-1024 specification"
    );

    // Verify keys are not all zeros (were actually generated)
    assert!(
        keypair.public_key.iter().any(|&b| b != 0),
        "Public key should not be all zeros"
    );
    assert!(
        keypair.secret_key.iter().any(|&b| b != 0),
        "Secret key should not be all zeros"
    );
}

#[test]
fn test_kem_encapsulation_decapsulation() {
    // Verify ML-KEM-1024 encapsulation/decapsulation works correctly
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");

    // Encapsulate shared secret
    let (ciphertext, shared_secret1) = encapsulate(&keypair.public_key)
        .expect("Encapsulation should succeed");

    // Verify ciphertext size (1568 bytes for ML-KEM-1024)
    assert_eq!(
        ciphertext.len(),
        ML_KEM_1024_CT_LEN,
        "Ciphertext size must match ML-KEM-1024 specification"
    );

    // Verify shared secret size (ML-KEM-1024 produces 32 bytes)
    assert_eq!(
        shared_secret1.len(),
        ML_KEM_SHARED_SECRET_LEN,
        "Shared secret size must match ML-KEM-1024 specification"
    );

    // Decapsulate shared secret
    let shared_secret2 = decapsulate(&keypair.secret_key, &ciphertext)
        .expect("Decapsulation should succeed");

    // CRITICAL: Shared secrets must match (this proves actual cryptographic security)
    assert_eq!(
        shared_secret1, shared_secret2,
        "Shared secrets must match - this proves actual ML-KEM is working"
    );
}

#[test]
fn test_kem_multiple_encapsulations() {
    // SECURITY FIX (P0-001): Verify each encapsulation produces different ciphertexts
    // but same decapsulation works
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");

    let (ciphertext1, shared_secret1) = encapsulate(&keypair.public_key)
        .expect("First encapsulation should succeed");
    let (ciphertext2, shared_secret2) = encapsulate(&keypair.public_key)
        .expect("Second encapsulation should succeed");

    // Each encapsulation should produce different ciphertexts (randomness)
    assert_ne!(
        ciphertext1, ciphertext2,
        "Each encapsulation should produce different ciphertext"
    );

    // But shared secrets should also be different (IND-CCA2 security)
    assert_ne!(
        shared_secret1, shared_secret2,
        "Each encapsulation should produce different shared secret"
    );

    // Both ciphertexts should decrypt correctly
    let decapsulated1 = decapsulate(&keypair.secret_key, &ciphertext1)
        .expect("First decapsulation should succeed");
    let decapsulated2 = decapsulate(&keypair.secret_key, &ciphertext2)
        .expect("Second decapsulation should succeed");

    assert_eq!(shared_secret1, decapsulated1);
    assert_eq!(shared_secret2, decapsulated2);
}

#[test]
fn test_kem_invalid_public_key() {
    // SECURITY FIX (P0-001): Verify invalid public keys are rejected
    let invalid_key = vec![0u8; 100]; // Wrong size

    let result = encapsulate(&invalid_key);
    assert!(
        result.is_err(),
        "Encapsulation with invalid public key should fail"
    );

    match result {
        Err(KemError::InvalidPublicKey(_)) => {}
        _ => panic!("Expected InvalidPublicKey error"),
    }
}

#[test]
fn test_kem_invalid_ciphertext() {
    // SECURITY FIX (P0-001): Verify invalid ciphertexts are rejected
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");

    // Test with wrong ciphertext size (valid-size secret key isolates the ciphertext branch)
    let invalid_ciphertext = vec![0u8; 100];
    let result = decapsulate(&keypair.secret_key, &invalid_ciphertext);
    match result {
        Err(KemError::InvalidCiphertext(_)) => {}
        other => panic!("Expected InvalidCiphertext error, got {:?}", other),
    }

    // Test with wrong secret key size
    let invalid_secret_key = vec![0u8; 100];
    let (valid_ciphertext, _) = encapsulate(&keypair.public_key)
        .expect("Encapsulation should succeed");
    let result = decapsulate(&invalid_secret_key, &valid_ciphertext);
    // R5-20: a wrong-size secret key must be reported as InvalidSecretKey, not
    // InvalidCiphertext, so local key-management bugs are not misattributed to
    // peer-supplied ciphertext.
    match result {
        Err(KemError::InvalidSecretKey(_)) => {}
        other => panic!("Expected InvalidSecretKey error, got {:?}", other),
    }
}

#[test]
fn test_kem_corrupted_ciphertext() {
    // SECURITY FIX (P0-001): Verify corrupted ciphertexts produce different shared secret
    // This proves actual cryptographic security (not just random bytes)
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");
    let (ciphertext, original_shared_secret) = encapsulate(&keypair.public_key)
        .expect("Encapsulation should succeed");

    // Corrupt ciphertext
    let mut corrupted_ciphertext = ciphertext.clone();
    corrupted_ciphertext[0] ^= 0xFF; // Flip bits

    // Decapsulation should either fail or produce different shared secret
    let result = decapsulate(&keypair.secret_key, &corrupted_ciphertext);
    
    // ML-KEM should produce different shared secret (not same as original)
    if let Ok(corrupted_shared_secret) = result {
        assert_ne!(
            original_shared_secret,
            corrupted_shared_secret,
            "Corrupted ciphertext should produce different shared secret"
        );
    }
    // It's also acceptable for decapsulation to fail entirely
}

#[test]
fn test_kem_wrong_key_pair() {
    // SECURITY FIX (P0-001): Verify wrong keypair cannot decrypt ciphertext
    // This proves actual cryptographic security
    let keypair1 = KemKeyPair::generate().expect("Key generation should succeed");
    let keypair2 = KemKeyPair::generate().expect("Key generation should succeed");

    let (ciphertext, shared_secret1) = encapsulate(&keypair1.public_key)
        .expect("Encapsulation should succeed");

    // Try to decrypt with wrong secret key
    let result = decapsulate(&keypair2.secret_key, &ciphertext);
    
    // Should produce different shared secret (or fail)
    if let Ok(shared_secret2) = result {
        assert_ne!(
            shared_secret1,
            shared_secret2,
            "Wrong secret key should produce different shared secret"
        );
    }
    // It's also acceptable for decapsulation to fail entirely
}

#[test]
fn test_kem_serialization() {
    // SECURITY FIX (P0-001): Verify keypair can be serialized/deserialized
    use bincode;

    let keypair = KemKeyPair::generate().expect("Key generation should succeed");

    // Serialize
    let serialized = bincode::serialize(&keypair)
        .expect("Serialization should succeed");

    // Deserialize
    let deserialized: KemKeyPair = bincode::deserialize(&serialized)
        .expect("Deserialization should succeed");

    // Verify keys match
    assert_eq!(keypair.public_key, deserialized.public_key);
    assert_eq!(keypair.secret_key, deserialized.secret_key);

    // Verify deserialized keypair still works
    let (ciphertext, shared_secret1) = encapsulate(&deserialized.public_key)
        .expect("Encapsulation should succeed");
    let shared_secret2 = decapsulate(&deserialized.secret_key, &ciphertext)
        .expect("Decapsulation should succeed");

    assert_eq!(shared_secret1, shared_secret2);
}

#[test]
fn test_kem_key_independence() {
    // SECURITY FIX (P0-001): Verify each key generation produces different keys
    let keypair1 = KemKeyPair::generate().expect("Key generation should succeed");
    let keypair2 = KemKeyPair::generate().expect("Key generation should succeed");

    // Keys should be different (high probability)
    assert_ne!(
        keypair1.public_key, keypair2.public_key,
        "Each key generation should produce different public keys"
    );
    assert_ne!(
        keypair1.secret_key, keypair2.secret_key,
        "Each key generation should produce different secret keys"
    );
}

#[test]
fn test_kem_shared_secret_randomness() {
    // SECURITY FIX (P0-001): Verify shared secrets have sufficient entropy
    // Multiple encapsulations should produce different shared secrets
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");

    let mut shared_secrets = Vec::new();
    for _ in 0..10 {
        let (_, shared_secret) = encapsulate(&keypair.public_key)
            .expect("Encapsulation should succeed");
        shared_secrets.push(shared_secret);
    }

    // All shared secrets should be different (with high probability)
    for i in 0..shared_secrets.len() {
        for j in (i + 1)..shared_secrets.len() {
            assert_ne!(
                shared_secrets[i], shared_secrets[j],
                "Multiple encapsulations should produce different shared secrets"
            );
        }
    }
}

#[test]
fn test_kem_stress_test() {
    // SECURITY FIX (P0-001): Stress test to verify implementation stability
    const ITERATIONS: usize = 100;

    for _ in 0..ITERATIONS {
        let keypair = KemKeyPair::generate().expect("Key generation should succeed");
        let (ciphertext, shared_secret1) = encapsulate(&keypair.public_key)
            .expect("Encapsulation should succeed");
        let shared_secret2 = decapsulate(&keypair.secret_key, &ciphertext)
            .expect("Decapsulation should succeed");

        assert_eq!(
            shared_secret1, shared_secret2,
            "Stress test: Shared secrets must match on iteration"
        );
    }
}

#[test]
fn test_kem_key_bytes_accessors() {
    // Verify accessor methods work correctly
    let keypair = KemKeyPair::generate().expect("Key generation should succeed");

    assert_eq!(
        keypair.public_key_bytes(),
        &keypair.public_key,
        "public_key_bytes() should return reference to public_key"
    );
    assert_eq!(
        keypair.secret_key_bytes(),
        &keypair.secret_key,
        "secret_key_bytes() should return reference to secret_key"
    );
}
}
