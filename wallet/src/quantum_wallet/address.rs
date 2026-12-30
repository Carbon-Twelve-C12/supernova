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
    /// Post-quantum witness program version (`0` = ML-DSA-65, `1` = ML-DSA-87 default,
    /// `2` = SLH-DSA-256s Cold Vault, `3` = Timelocked Recovery Vault)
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
    /// from a public key using the default mainnet HRP (`"nova"`).
    ///
    /// Wire format matches `supernova_core::types::witness_program::OutputDescriptor::to_bech32m`:
    /// Bech32m encoding of `[witness_version: u8 || SHA3-512(public_key)[..32]]` (33 bytes).
    pub fn from_public_key_with_version(
        public_key: &[u8],
        witness_version: u8,
    ) -> Result<Self, AddressError> {
        Self::from_public_key_with_version_and_hrp(public_key, witness_version, "nova")
    }

    /// Create a versioned post-quantum address with an explicit network HRP
    /// (`"nova"` mainnet, `"tnova"` testnet, `"rnova"` regtest).
    pub fn from_public_key_with_version_and_hrp(
        public_key: &[u8],
        witness_version: u8,
        hrp: &str,
    ) -> Result<Self, AddressError> {
        if public_key.is_empty() {
            return Err(AddressError::InvalidPublicKey);
        }
        if witness_version > 15 {
            return Err(AddressError::UnsupportedType(format!(
                "Invalid witness version: {} (must be 0..=15)",
                witness_version
            )));
        }
        if !matches!(hrp, "nova" | "tnova" | "rnova") {
            return Err(AddressError::InvalidFormat(format!(
                "Invalid network HRP '{}': expected 'nova', 'tnova', or 'rnova'",
                hrp
            )));
        }

        // Hash the public key using SHA3-512, then take first 32 bytes
        let mut hasher = Sha3_512::new();
        hasher.update(public_key);
        let full_hash = hasher.finalize();

        let mut pubkey_hash = [0u8; 32];
        pubkey_hash.copy_from_slice(&full_hash[..32]);

        // Encode `[witness_version || pubkey_hash]` (33 bytes) as Bech32m so the
        // witness version round-trips losslessly and is 100% wire-compatible with
        // `supernova_core::types::witness_program::OutputDescriptor::to_bech32m`.
        let mut payload = Vec::with_capacity(33);
        payload.push(witness_version);
        payload.extend_from_slice(&pubkey_hash);

        let address = bech32::encode(hrp, payload.to_base32(), Variant::Bech32m)
            .map_err(|e| AddressError::Bech32Error(e.to_string()))?;

        Ok(Self {
            address,
            address_type: AddressType::Standard,
            pubkey_hash,
            witness_version,
        })
    }
    
    /// Parse address from Bech32m string (case-insensitive per BIP-350; accepts
    /// `"nova"`, `"tnova"`, or `"rnova"` network HRPs and preserves exact witness version).
    pub fn from_str(address: &str) -> Result<Self, AddressError> {
        let lower_prefix = address
            .split('1')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(lower_prefix.as_str(), "nova" | "tnova" | "rnova") {
            return Err(AddressError::InvalidFormat(format!(
                "Invalid prefix: expected 'nova', 'tnova', or 'rnova', got '{}'",
                lower_prefix
            )));
        }

        // Decode Bech32m (rejects mixed case & validates checksum per BIP-350)
        let (hrp, data, variant) = bech32::decode(address)
            .map_err(|e| AddressError::Bech32Error(e.to_string()))?;
        
        if !matches!(hrp.as_str(), "nova" | "tnova" | "rnova") {
            return Err(AddressError::InvalidFormat(
                format!("Invalid prefix: expected 'nova', 'tnova', or 'rnova', got '{}'", hrp)
            ));
        }
        
        if variant != Variant::Bech32m {
            return Err(AddressError::InvalidFormat(
                "Invalid Bech32 variant: must use Bech32m".to_string()
            ));
        }
        
        let decoded = Vec::<u8>::from_base32(&data)
            .map_err(|e| AddressError::Bech32Error(e.to_string()))?;
        
        // Canonical payload is 33 bytes for v0/v1/v2 ([version || 32-byte hash])
        // or 37 bytes for v3 Timelocked Recovery Vault / v4 SHA-256 HTLC
        // ([version || delay_blocks_le (4B) || commitment (32B)]).
        if decoded.is_empty() {
            return Err(AddressError::InvalidFormat("Empty address payload".to_string()));
        }
        let witness_version = decoded[0];
        if witness_version > 15 {
            return Err(AddressError::UnsupportedType(format!(
                "Invalid witness version: {} (must be 0..=15)",
                witness_version
            )));
        }

        let mut pubkey_hash = [0u8; 32];
        if matches!(witness_version, 3 | 4) && decoded.len() == 37 {
            // Canonical v3/v4 layout: [version || delay_blocks_le (4B) || commitment (32B)]
            let delay = u32::from_le_bytes([decoded[1], decoded[2], decoded[3], decoded[4]]);
            if delay == 0 {
                return Err(AddressError::InvalidFormat(format!(
                    "v{} delay_blocks must be >= 1",
                    witness_version
                )));
            }
            pubkey_hash.copy_from_slice(&decoded[5..37]);
        } else if decoded.len() == 33 && !matches!(witness_version, 3 | 4) {
            // A 33-byte v3/v4 payload has no delay, so no witness could ever spend it.
            pubkey_hash.copy_from_slice(&decoded[1..33]);
        } else {
            return Err(AddressError::InvalidFormat(format!(
                "Invalid address payload length: expected 33 bytes (or 37 for v3 vault / v4 HTLC), got {}",
                decoded.len()
            )));
        }

        Ok(Self {
            address: address.to_ascii_lowercase(),
            address_type: AddressType::Standard,
            pubkey_hash,
            witness_version,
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

    /// Network prefix of the address (`nova`, `tnova` or `rnova`)
    pub fn hrp(&self) -> &str {
        self.address.split('1').next().unwrap_or_default()
    }

    /// Get the witness program version (`0` = ML-DSA-65, `1` = ML-DSA-87 default, `2` = SLH-DSA-256s)
    pub fn witness_version(&self) -> u8 {
        self.witness_version
    }

    /// Encode this address as a canonical versioned `OutputDescriptor` scriptPubKey:
    /// - `v0`/`v1`/`v2`: 34 bytes `[witness_version][0x20][32-byte hash]`
    /// - `v3` Recovery Vault / `v4` SHA-256 HTLC: 38 bytes `[ver][0x24][4-byte delay_le][32-byte commitment]`
    pub fn to_script_pubkey(&self) -> Vec<u8> {
        if matches!(self.witness_version, 3 | 4) {
            if let Ok((_, data, Variant::Bech32m)) = bech32::decode(&self.address) {
                if let Ok(decoded) = Vec::<u8>::from_base32(&data) {
                    if decoded.len() == 37 && decoded[0] == self.witness_version {
                        let mut script = Vec::with_capacity(38);
                        script.push(self.witness_version);
                        script.push(36);
                        script.extend_from_slice(&decoded[1..37]);
                        return script;
                    }
                }
            }
        }
        let mut script = Vec::with_capacity(34);
        script.push(self.witness_version);
        script.push(0x20);
        script.extend_from_slice(&self.pubkey_hash);
        script
    }
    
    /// The script to pay this address with, refusing versions nobody can own yet.
    ///
    /// v5-v15 are reserved for soft forks: they decode, but no wallet holds keys for them,
    /// so coins sent there are lost.
    pub fn payment_script(&self) -> Result<Vec<u8>, AddressError> {
        if self.witness_version > 4 {
            return Err(AddressError::UnsupportedType(format!(
                "witness version {} is reserved for a future upgrade",
                self.witness_version
            )));
        }
        Ok(self.to_script_pubkey())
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
        // Witness version MUST round-trip losslessly through Bech32m string encoding!
        let parsed_v2 = Address::from_str(&v2_vault.to_string()).unwrap();
        assert_eq!(parsed_v2.witness_version(), 2);
        assert_eq!(parsed_v2.to_script_pubkey(), v2_vault.to_script_pubkey());

        let v0_addr = Address::from_public_key_with_version(&pk_bytes, 0).unwrap();
        let parsed_v0 = Address::from_str(&v0_addr.to_string()).unwrap();
        assert_eq!(parsed_v0.witness_version(), 0);
        assert_eq!(parsed_v0.to_script_pubkey(), v0_addr.to_script_pubkey());

        // v4 SHA-256 HTLC round-trips cleanly and produces a 38-byte payment_script
        let v4_desc = supernova_core::types::witness_program::OutputDescriptor::p2pq_htlc_sha256(
            144,
            [0x11; 32],
            [0x22; 32],
            [0x33; 32],
        )
        .unwrap();
        let v4_bech = v4_desc.to_bech32m("tnova").unwrap();
        let parsed_v4 = Address::from_str(&v4_bech).unwrap();
        assert_eq!(parsed_v4.witness_version(), 4);
        assert_eq!(parsed_v4.payment_script().unwrap(), v4_desc.to_script_pubkey());

        // v5 remains reserved and refused by payment_script()
        let v5_desc = supernova_core::types::witness_program::OutputDescriptor::reserved_soft_fork(
            5,
            vec![0x55; 32],
        )
        .unwrap();
        let v5_bech = v5_desc.to_bech32m("tnova").unwrap();
        let parsed_v5 = Address::from_str(&v5_bech).unwrap();
        assert!(parsed_v5.payment_script().is_err());
    }
}

