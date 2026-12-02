// Quantum-Resistant Address System for Supernova
// Bech32 encoding with 'nova' prefix for post-quantum public keys

use bech32::{self, FromBase32, ToBase32, Variant};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_512};
use std::fmt;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum AddressError {
    #[error("Invalid address format: {0}")]
    InvalidFormat(String),
    
    #[error("Invalid address checksum")]
    InvalidChecksum,
    
    #[error("Unsupported address type: {0}")]
    UnsupportedType(String),
    
    #[error("Bech32 encoding error: {0}")]
    Bech32Error(String),
    
    #[error("Invalid public key")]
    InvalidPublicKey,
}

/// Address type for Supernova quantum-resistant addresses
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AddressType {
    /// Standard single-signature address
    Standard,
    /// Multisignature address (future)
    Multisig,
    /// Script hash address (future)
    ScriptHash,
}

/// Default witness version for new Supernova receive addresses:
/// `v1` (`0x01`) = NIST FIPS 204 ML-DSA-87 (NIST Level 5 / NSA CNSA 2.0 aligned).
pub const DEFAULT_WITNESS_VERSION: u8 = 1;

fn default_witness_version() -> u8 {
    DEFAULT_WITNESS_VERSION
}

/// Quantum-resistant address
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Address {
    /// Bech32-encoded address string
    address: String,
    /// Address type
    address_type: AddressType,
    /// Public key hash (32 bytes from SHA3-512)
    pubkey_hash: [u8; 32],
    /// Post-quantum witness program version (`0` = ML-DSA-65, `1` = ML-DSA-87 default, `2` = SLH-DSA-256s Cold Vault)
    #[serde(default = "default_witness_version")]
    witness_version: u8,
}

impl Address {
    /// Create a default `v1` (NIST FIPS 204 ML-DSA-87 / CNSA 2.0 Level 5) address
    /// from a quantum-resistant public key.
    pub fn from_public_key(public_key: &[u8]) -> Result<Self, AddressError> {
        Self::from_public_key_with_version(public_key, DEFAULT_WITNESS_VERSION)
    }

    /// Create a versioned post-quantum address (`v0` ML-DSA-65, `v1` ML-DSA-87, `v2` SLH-DSA-256s)
    /// from a public key.
    pub fn from_public_key_with_version(
        public_key: &[u8],
        witness_version: u8,
    ) -> Result<Self, AddressError> {
        if witness_version > 15 {
            return Err(AddressError::UnsupportedType(format!(
                "Invalid witness version: {} (must be 0..=15)",
                witness_version
            )));
        }

        // Hash the public key using SHA3-512, then take first 32 bytes
        let mut hasher = Sha3_512::new();
        hasher.update(public_key);
        let full_hash = hasher.finalize();

        let mut pubkey_hash = [0u8; 32];
        pubkey_hash.copy_from_slice(&full_hash[..32]);

        // Encode as Bech32m with 'nova' prefix
        let address = bech32::encode("nova", pubkey_hash.to_base32(), Variant::Bech32m)
            .map_err(|e| AddressError::Bech32Error(e.to_string()))?;

        Ok(Self {
            address,
            address_type: AddressType::Standard,
            pubkey_hash,
            witness_version,
        })
    }
    
    /// Parse address from string
    pub fn from_str(address: &str) -> Result<Self, AddressError> {
        // Fast-fail with InvalidFormat when the Bech32 HRP prefix is wrong
        if !address.starts_with("nova1") {
            let prefix = address.split('1').next().unwrap_or("");
            return Err(AddressError::InvalidFormat(format!(
                "Invalid prefix: expected 'nova', got '{}'",
                prefix
            )));
        }

        // Decode Bech32
        let (hrp, data, variant) = bech32::decode(address)
            .map_err(|e| AddressError::Bech32Error(e.to_string()))?;
        
        // Verify HRP is 'nova'
        if hrp.as_str() != "nova" {
            return Err(AddressError::InvalidFormat(
                format!("Invalid prefix: expected 'nova', got '{}'", hrp)
            ));
        }
        
        // Verify variant
        if variant != Variant::Bech32m {
            return Err(AddressError::InvalidFormat(
                "Invalid Bech32 variant: must use Bech32m".to_string()
            ));
        }
        
        // Convert from base32
        let decoded = Vec::<u8>::from_base32(&data)
            .map_err(|e| AddressError::Bech32Error(e.to_string()))?;
        
        // Verify length
        if decoded.len() != 32 {
            return Err(AddressError::InvalidFormat(
                format!("Invalid address length: expected 32 bytes, got {}", decoded.len())
            ));
        }
        
        let mut pubkey_hash = [0u8; 32];
        pubkey_hash.copy_from_slice(&decoded);
        
        Ok(Self {
            address: address.to_string(),
            address_type: AddressType::Standard,
            pubkey_hash,
            witness_version: DEFAULT_WITNESS_VERSION,
        })
    }
    
    // Note: a previous inherent `to_string(&self) -> String` was removed
    // because it shadowed the `Display` impl below (clippy::
    // should_implement_trait). Callers get the same string via
    // `ToString::to_string()` driven by the `Display` impl.

    /// Get public key hash
    pub fn pubkey_hash(&self) -> &[u8; 32] {
        &self.pubkey_hash
    }

    /// Get the witness program version (`0` = ML-DSA-65, `1` = ML-DSA-87 default, `2` = SLH-DSA-256s)
    pub fn witness_version(&self) -> u8 {
        self.witness_version
    }

    /// Encode this address as a canonical 34-byte versioned `OutputDescriptor` scriptPubKey:
    /// `[witness_version: u8][0x20][32-byte SHA3-512(pk)[..32]]`.
    pub fn to_script_pubkey(&self) -> Vec<u8> {
        let mut script = Vec::with_capacity(34);
        script.push(self.witness_version);
        script.push(0x20);
        script.extend_from_slice(&self.pubkey_hash);
        script
    }
    
    /// Get address type
    pub fn address_type(&self) -> AddressType {
        self.address_type
    }
    
    /// Validate address format
    pub fn validate(address: &str) -> bool {
        Self::from_str(address).is_ok()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fips204::ml_dsa_87;
    use fips204::traits::{KeyGen as _, SerDes as _};

    #[test]
    fn test_address_from_public_key() {
        // Generate test keypair (NIST FIPS 204 ML-DSA-87)
        let (pk, _sk) = ml_dsa_87::KG::try_keygen().unwrap();
        let public_key = pk.into_bytes();

        // Create address
        let address = Address::from_public_key(&public_key).unwrap();

        // Verify format
        assert!(address.to_string().starts_with("nova1"));
        assert!(address.to_string().len() > 50); // Bech32m encoded 32 bytes
    }

    #[test]
    fn test_address_parsing() {
        // Generate test address
        let (pk, _sk) = ml_dsa_87::KG::try_keygen().unwrap();
        let original = Address::from_public_key(&pk.into_bytes()).unwrap();

        // Parse back from string
        let parsed = Address::from_str(&original.to_string()).unwrap();

        // Should match
        assert_eq!(original, parsed);
        assert_eq!(original.pubkey_hash(), parsed.pubkey_hash());
    }

    #[test]
    fn test_invalid_address_prefix() {
        let result = Address::from_str("btc1qinvalidprefix");
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AddressError::InvalidFormat(_)));
    }

    #[test]
    fn test_address_validation() {
        let (pk, _sk) = ml_dsa_87::KG::try_keygen().unwrap();
        let address = Address::from_public_key(&pk.into_bytes()).unwrap();

        // Valid address
        assert!(Address::validate(&address.to_string()));

        // Invalid addresses
        assert!(!Address::validate("invalid"));
        assert!(!Address::validate("btc1qinvalid"));
        assert!(!Address::validate("nova1invalid"));
    }

    #[test]
    fn test_deterministic_address_from_same_pubkey() {
        let (pk, _sk) = ml_dsa_87::KG::try_keygen().unwrap();
        let pk_bytes = pk.into_bytes();

        // Generate address twice from same pubkey
        let addr1 = Address::from_public_key(&pk_bytes).unwrap();
        let addr2 = Address::from_public_key(&pk_bytes).unwrap();

        // Should be identical
        assert_eq!(addr1, addr2);
        assert_eq!(addr1.to_string(), addr2.to_string());
    }

    #[test]
    fn test_default_v1_mldsa87_cnsa2_script_pubkey() {
        let (pk, _sk) = ml_dsa_87::KG::try_keygen().unwrap();
        let pk_bytes = pk.into_bytes();
        let addr = Address::from_public_key(&pk_bytes).unwrap();
        assert_eq!(addr.witness_version(), DEFAULT_WITNESS_VERSION);
        assert_eq!(addr.witness_version(), 1);

        let script = addr.to_script_pubkey();
        assert_eq!(script.len(), 34);
        assert_eq!(script[0], 0x01); // v1 NIST FIPS 204 ML-DSA-87 (CNSA 2.0 L5)
        assert_eq!(script[1], 0x20); // 32-byte SHA3-512 commitment
        assert_eq!(&script[2..34], addr.pubkey_hash());

        let v2_vault = Address::from_public_key_with_version(&pk_bytes, 2).unwrap();
        assert_eq!(v2_vault.to_script_pubkey()[0], 0x02);
    }
}

