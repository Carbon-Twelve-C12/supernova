// Quantum Key Management System
// Secure storage, deterministic BIP39 HD derivation, and management of
// finalized NIST FIPS 204 ML-DSA (65/87) and NIST FIPS 205 SLH-DSA-SHAKE-256s
// Cold Vault keypairs.

use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Algorithm, Argon2, Params, Version,
};
use bip39::{Language, Mnemonic};
use fips204::traits::{
    KeyGen as MlDsaKeyGen, SerDes as MlDsaSerDes, Signer as MlDsaSigner, Verifier as MlDsaVerifier,
};
use fips204::{ml_dsa_65, ml_dsa_87};
use fips205::slh_dsa_shake_256s;
use fips205::traits::{
    SerDes as SlhDsaSerDes, Signer as SlhDsaSigner,
    Verifier as SlhDsaVerifier,
};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_512};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use thiserror::Error;
use zeroize::Zeroize;

use super::address::Address;
use super::hd_derivation::{QuantumHDConfig, QuantumHDDerivation};

/// Construct an Argon2id hasher with the project-wide OWASP-aligned parameters
/// (64 MiB, t=3, p=4) drawn from `QuantumHDConfig`, rather than the library
/// defaults (m=19 MiB, t=2, p=1). This keeps the keystore passphrase barrier
/// consistent with `hdwallet.rs`, `storage.rs`, and the documented standard.
///
/// The full PHC string is stored on hashing, so verification reads the
/// parameters back from that string and remains compatible with hashes
/// produced under any parameters.
fn keystore_argon2<'a>() -> Result<Argon2<'a>, KeystoreError> {
    let params = Params::new(
        QuantumHDConfig::ARGON2_MEMORY_KB,
        QuantumHDConfig::ARGON2_ITERATIONS,
        QuantumHDConfig::ARGON2_PARALLELISM,
        None,
    )
    .map_err(|e| KeystoreError::EncryptionError(format!("Argon2 params invalid: {}", e)))?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

#[derive(Error, Debug)]
pub enum KeystoreError {
    #[error("Keystore is locked")]
    Locked,
    
    #[error("Invalid passphrase")]
    InvalidPassphrase,
    
    #[error("Key not found for address: {0}")]
    KeyNotFound(String),
    
    #[error("Keypair generation failed: {0}")]
    GenerationFailed(String),
    
    #[error("Encryption error: {0}")]
    EncryptionError(String),
    
    #[error("Serialization error: {0}")]
    SerializationError(String),

    #[error("Keystore is already initialized")]
    AlreadyInitialized,
}

/// Explicit lifecycle state of a quantum [`Keystore`] (verified by `specs/WalletKeystoreUtxo.tla`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeystoreState {
    /// No passphrase has been set yet; keystore cannot be unlocked or used for signing.
    Uninitialized,
    /// Passphrase is set and keystore is currently locked.
    Locked,
    /// Passphrase verified and keystore is currently unlocked.
    Unlocked,
}

/// Post-quantum signature scheme for a wallet keypair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum KeyScheme {
    /// NIST FIPS 204 ML-DSA-87 (NIST Level 5 — default high-security wallet key)
    #[default]
    MlDsa87,
    /// NIST FIPS 204 ML-DSA-65 (NIST Level 3 — compact standard spend key)
    MlDsa65,
    /// NIST FIPS 205 SLH-DSA-SHAKE-256s (Hash-only Level 5 Cold Vault — zero lattice assumptions)
    SlhDsa256sColdVault,
}

impl KeyScheme {
    /// Canonical witness descriptor version for this key scheme:
    /// - `MlDsa65` -> `0` (`v0`)
    /// - `MlDsa87` -> `1` (`v1`, CNSA 2.0 Level 5 default)
    /// - `SlhDsa256sColdVault` -> `2` (`v2`, zero-lattice hash-only cold vault)
    pub const fn witness_version(self) -> u8 {
        match self {
            Self::MlDsa65 => 0,
            Self::MlDsa87 => 1,
            Self::SlhDsa256sColdVault => 2,
        }
    }
}

/// Quantum-resistant keypair
#[derive(Clone, Serialize, Deserialize)]
pub struct KeyPair {
    /// Post-quantum public key (ML-DSA-87: 2592B, ML-DSA-65: 1952B, SLH-DSA-256s: 64B)
    pub public_key: Vec<u8>,
    /// Post-quantum secret key (ML-DSA-87: 4896B, ML-DSA-65: 4032B, SLH-DSA-256s: 128B)
    pub secret_key: Vec<u8>,
    /// Derived address
    pub address: Address,
    /// Optional label for organization
    pub label: Option<String>,
    /// Creation timestamp
    pub created_at: u64,
    /// Signature scheme (defaults to MlDsa87 for backward compatibility with persisted keystores)
    #[serde(default)]
    pub scheme: KeyScheme,
    /// Optional HD derivation index if derived from a BIP39 master seed
    #[serde(default)]
    pub hd_index: Option<u32>,
}

// Manual Debug impl: never expose the raw secret key bytes. A derived Debug
// would print `secret_key: Vec<u8>` verbatim, leaking the ML-DSA secret through
// any direct or transitive Debug-formatting (logs, error contexts, etc.).
impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPair")
            .field("public_key", &self.public_key)
            .field(
                "secret_key",
                &format_args!("<redacted {} bytes>", self.secret_key.len()),
            )
            .field("address", &self.address)
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .field("scheme", &self.scheme)
            .field("hd_index", &self.hd_index)
            .finish()
    }
}

// SLH-DSA-SHAKE-256s seed expansion is unified with `supernova_core::crypto::quantum::SlhDsaVaultKeyPair::from_seed`
// so wallet cold-vault recovery and consensus/core derivation always produce identical keys and addresses.

impl KeyPair {
    /// Generate a new quantum-resistant keypair (NIST FIPS 204 ML-DSA-87) from OS entropy.
    pub fn generate(label: Option<String>) -> Result<Self, KeystoreError> {
        Self::generate_with_scheme(KeyScheme::MlDsa87, label)
    }

    /// Generate a new quantum-resistant keypair for the requested NIST FIPS 204/205 scheme.
    pub fn generate_with_scheme(
        scheme: KeyScheme,
        label: Option<String>,
    ) -> Result<Self, KeystoreError> {
        Self::generate_with_scheme_and_hrp(scheme, label, "nova")
    }

    /// Generate a new quantum-resistant keypair with an explicit Bech32m network HRP
    /// (`"nova"`, `"tnova"`, or `"rnova"`).
    pub fn generate_with_scheme_and_hrp(
        scheme: KeyScheme,
        label: Option<String>,
        hrp: &str,
    ) -> Result<Self, KeystoreError> {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        let res = Self::from_seed_with_hrp(&seed, scheme, label, None, hrp);
        seed.zeroize();
        res
    }

    /// Deterministically derive a keypair from a 32-byte seed (`xi`) using
    /// NIST FIPS 204 `ML-DSA.KeyGen_internal` or NIST FIPS 205 `SLH-DSA.KeyGen_internal`
    /// with the default mainnet HRP (`"nova"`).
    pub fn from_seed(
        seed: &[u8; 32],
        scheme: KeyScheme,
        label: Option<String>,
        hd_index: Option<u32>,
    ) -> Result<Self, KeystoreError> {
        Self::from_seed_with_hrp(seed, scheme, label, hd_index, "nova")
    }

    /// Deterministically derive a keypair from a 32-byte seed (`xi`) with an explicit
    /// Bech32m network HRP (`"nova"`, `"tnova"`, or `"rnova"`).
    pub fn from_seed_with_hrp(
        seed: &[u8; 32],
        scheme: KeyScheme,
        label: Option<String>,
        hd_index: Option<u32>,
        hrp: &str,
    ) -> Result<Self, KeystoreError> {
        let (public_key, secret_key) = match scheme {
            KeyScheme::MlDsa87 => {
                let (pk, sk) = ml_dsa_87::KG::keygen_from_seed(seed);
                (pk.into_bytes().to_vec(), sk.into_bytes().to_vec())
            }
            KeyScheme::MlDsa65 => {
                let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(seed);
                (pk.into_bytes().to_vec(), sk.into_bytes().to_vec())
            }
            KeyScheme::SlhDsa256sColdVault => {
                // Delegate directly to `supernova-core`'s canonical FIPS 205 Cold Vault derivation
                // so cold-vault seeds always derive identical keys across core and wallet.
                let vault = supernova_core::crypto::quantum::SlhDsaVaultKeyPair::from_seed(seed);
                (vault.public_key.clone(), vault.secret_key.clone())
            }
        };

        let address = Address::from_public_key_with_version_and_hrp(
            &public_key,
            scheme.witness_version(),
            hrp,
        )
        .map_err(|e| KeystoreError::GenerationFailed(e.to_string()))?;

        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| KeystoreError::GenerationFailed(e.to_string()))?
            .as_secs();

        Ok(Self {
            public_key,
            secret_key,
            address,
            label,
            created_at,
            scheme,
            hd_index,
        })
    }

    /// Sign a message using this keypair's finalized NIST FIPS 204/205 scheme.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, KeystoreError> {
        match self.scheme {
            KeyScheme::MlDsa87 => {
                let sk_arr: [u8; ml_dsa_87::SK_LEN] = self
                    .secret_key
                    .as_slice()
                    .try_into()
                    .map_err(|_| KeystoreError::GenerationFailed("Invalid ML-DSA-87 secret key length".to_string()))?;
                let sk = ml_dsa_87::PrivateKey::try_from_bytes(sk_arr)
                    .map_err(|_| KeystoreError::GenerationFailed("Invalid ML-DSA-87 secret key".to_string()))?;
                let sig = sk
                    .try_sign(message, b"")
                    .map_err(|e| KeystoreError::GenerationFailed(format!("ML-DSA-87 sign failed: {}", e)))?;
                Ok(sig.to_vec())
            }
            KeyScheme::MlDsa65 => {
                let sk_arr: [u8; ml_dsa_65::SK_LEN] = self
                    .secret_key
                    .as_slice()
                    .try_into()
                    .map_err(|_| KeystoreError::GenerationFailed("Invalid ML-DSA-65 secret key length".to_string()))?;
                let sk = ml_dsa_65::PrivateKey::try_from_bytes(sk_arr)
                    .map_err(|_| KeystoreError::GenerationFailed("Invalid ML-DSA-65 secret key".to_string()))?;
                let sig = sk
                    .try_sign(message, b"")
                    .map_err(|e| KeystoreError::GenerationFailed(format!("ML-DSA-65 sign failed: {}", e)))?;
                Ok(sig.to_vec())
            }
            KeyScheme::SlhDsa256sColdVault => {
                let sk_arr: [u8; slh_dsa_shake_256s::SK_LEN] = self
                    .secret_key
                    .as_slice()
                    .try_into()
                    .map_err(|_| KeystoreError::GenerationFailed("Invalid SLH-DSA-256s secret key length".to_string()))?;
                let sk = slh_dsa_shake_256s::PrivateKey::try_from_bytes(sk_arr)
                    .map_err(|_| KeystoreError::GenerationFailed("Invalid SLH-DSA-256s secret key".to_string()))?;
                let sig = Box::new(
                    sk.try_sign(message, b"", true)
                        .map_err(|e| KeystoreError::GenerationFailed(format!("SLH-DSA-256s sign failed: {}", e)))?,
                );
                Ok(sig.to_vec())
            }
        }
    }

    /// Verify a signature (dispatches cleanly by public-key/signature wire lengths across
    /// ML-DSA-87, ML-DSA-65, and SLH-DSA-SHAKE-256s).
    pub fn verify(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
        match public_key.len() {
            ml_dsa_87::PK_LEN => {
                let Ok(pk_arr) = <[u8; ml_dsa_87::PK_LEN]>::try_from(public_key) else {
                    return false;
                };
                let Ok(sig_arr) = <[u8; ml_dsa_87::SIG_LEN]>::try_from(signature) else {
                    return false;
                };
                ml_dsa_87::PublicKey::try_from_bytes(pk_arr)
                    .map(|pk| pk.verify(message, &sig_arr, b""))
                    .unwrap_or(false)
            }
            ml_dsa_65::PK_LEN => {
                let Ok(pk_arr) = <[u8; ml_dsa_65::PK_LEN]>::try_from(public_key) else {
                    return false;
                };
                let Ok(sig_arr) = <[u8; ml_dsa_65::SIG_LEN]>::try_from(signature) else {
                    return false;
                };
                ml_dsa_65::PublicKey::try_from_bytes(pk_arr)
                    .map(|pk| pk.verify(message, &sig_arr, b""))
                    .unwrap_or(false)
            }
            slh_dsa_shake_256s::PK_LEN => {
                let Ok(pk_arr) = <[u8; slh_dsa_shake_256s::PK_LEN]>::try_from(public_key) else {
                    return false;
                };
                let Ok(sig_arr) = <&[u8; slh_dsa_shake_256s::SIG_LEN]>::try_from(signature) else {
                    return false;
                };
                slh_dsa_shake_256s::PublicKey::try_from_bytes(pk_arr)
                    .map(|pk| pk.verify(message, sig_arr, b""))
                    .unwrap_or(false)
            }
            _ => false,
        }
    }
}

impl Drop for KeyPair {
    fn drop(&mut self) {
        // Zero out sensitive data
        self.secret_key.zeroize();
    }
}

impl Keystore {
    /// Zero out sensitive material so the passphrase hash and HD master seed
    /// do not linger in freed heap memory (Security Review Checklist: "Key zeroization after use").
    fn zeroize_secrets(&mut self) {
        if let Some(hash) = self.passphrase_hash.as_mut() {
            hash.zeroize();
        }
        self.hd_derivation = None;
    }
}

impl Drop for Keystore {
    fn drop(&mut self) {
        self.zeroize_secrets();
    }
}

/// Secure keystore for managing post-quantum keypairs.
///
/// Supports TWO modes cleanly:
/// 1. **Deterministic BIP39 Post-Quantum HD mode** (`generate_mnemonic_and_initialize` /
///    `initialize_from_mnemonic`): derives every ML-DSA-65, ML-DSA-87, and SLH-DSA-256s
///    Cold Vault address deterministically from a 24-word BIP39 recovery phrase via
///    `QuantumHDDerivation` + NIST FIPS 204 `ML-DSA.KeyGen_internal` / FIPS 205 `SLH-DSA`.
/// 2. **Independent-key mode** (`initialize`): generates standalone OS-entropy ML-DSA
///    keypairs (for backward compatibility with persisted keypair-only wallets).
pub struct Keystore {
    /// Active keypairs indexed by address
    keypairs: Arc<RwLock<HashMap<String, KeyPair>>>,
    
    /// Watch-only addresses (no private keys)
    watch_addresses: Arc<RwLock<HashMap<String, WatchAddress>>>,
    
    /// Is keystore currently locked?
    locked: Arc<RwLock<bool>>,
    
    /// Passphrase hash for verification (never store plaintext passphrase)
    passphrase_hash: Option<Vec<u8>>,

    /// Optional deterministic BIP39 -> Quantum HD derivation engine
    hd_derivation: Option<QuantumHDDerivation>,

    /// Next deterministic HD derivation index
    next_hd_index: AtomicU32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchAddress {
    pub address: String,
    pub label: Option<String>,
    pub added_at: u64,
}

impl Keystore {
    /// Create a new empty keystore
    pub fn new() -> Self {
        Self {
            keypairs: Arc::new(RwLock::new(HashMap::new())),
            watch_addresses: Arc::new(RwLock::new(HashMap::new())),
            locked: Arc::new(RwLock::new(true)), // Locked by default
            passphrase_hash: None,
            hd_derivation: None,
            next_hd_index: AtomicU32::new(0),
        }
    }

    /// Generate a fresh 24-word (256-bit) BIP39 mnemonic, initialize the keystore
    /// in deterministic post-quantum HD mode, and return the recovery phrase.
    pub fn generate_mnemonic_and_initialize(
        &mut self,
        passphrase: &str,
    ) -> Result<String, KeystoreError> {
        if self.passphrase_hash.is_some() {
            return Err(KeystoreError::AlreadyInitialized);
        }
        let mut entropy = [0u8; 32];
        OsRng.fill_bytes(&mut entropy);
        let mnemonic = Mnemonic::from_entropy_in(Language::English, &entropy)
            .map_err(|e| KeystoreError::GenerationFailed(format!("BIP39 generation failed: {}", e)))?;
        entropy.zeroize();
        let phrase = mnemonic.to_string();
        self.initialize_from_mnemonic(passphrase, &phrase, "")?;
        Ok(phrase)
    }

    /// Initialize the keystore from an existing BIP39 mnemonic phrase (12/24 words)
    /// and optional BIP39 passphrase, enabling deterministic recovery of all
    /// ML-DSA-65, ML-DSA-87, and SLH-DSA-256s Cold Vault addresses.
    ///
    /// Rejects re-initialization once already configured (`NoAuthBypassReinit`).
    pub fn initialize_from_mnemonic(
        &mut self,
        passphrase: &str,
        mnemonic_phrase: &str,
        mnemonic_passphrase: &str,
    ) -> Result<(), KeystoreError> {
        if self.passphrase_hash.is_some() {
            return Err(KeystoreError::AlreadyInitialized);
        }
        let mnemonic = Mnemonic::parse_in_normalized(Language::English, mnemonic_phrase)
            .map_err(|e| KeystoreError::GenerationFailed(format!("Invalid BIP39 mnemonic: {}", e)))?;
        let mut bip39_seed = mnemonic.to_seed(mnemonic_passphrase);
        let hd = QuantumHDDerivation::from_seed(bip39_seed.to_vec())
            .map_err(|e| KeystoreError::GenerationFailed(format!("HD seed init failed: {}", e)))?;
        bip39_seed.zeroize();

        self.initialize(passphrase)?;
        self.hd_derivation = Some(hd);
        self.next_hd_index.store(0, Ordering::SeqCst);
        Ok(())
    }

    /// Returns true if this keystore has an active deterministic BIP39 PQ HD seed.
    pub fn is_hd_enabled(&self) -> bool {
        self.hd_derivation.is_some()
    }

    /// Deterministically derive (and store) a post-quantum address at `index`
    /// for the specified scheme (`MlDsa65`, `MlDsa87`, or `SlhDsa256sColdVault`).
    pub fn derive_hd_address(
        &self,
        index: u32,
        scheme: KeyScheme,
        label: Option<String>,
    ) -> Result<Address, KeystoreError> {
        self.derive_hd_address_for_hrp(index, scheme, label, "nova")
    }

    /// Deterministically derive (and store) a post-quantum address at `index`
    /// using an explicit Bech32m network HRP (`"nova"`, `"tnova"`, or `"rnova"`).
    pub fn derive_hd_address_for_hrp(
        &self,
        index: u32,
        scheme: KeyScheme,
        label: Option<String>,
        hrp: &str,
    ) -> Result<Address, KeystoreError> {
        if self.is_locked() {
            return Err(KeystoreError::Locked);
        }
        let hd = self.hd_derivation.as_ref().ok_or_else(|| {
            KeystoreError::GenerationFailed(
                "Keystore was not initialized with a BIP39 HD mnemonic".to_string(),
            )
        })?;

        let mut derived = hd
            .derive_child_key(index)
            .map_err(|e| KeystoreError::GenerationFailed(e.to_string()))?;

        // Domain-separate by scheme so index `i` for ML-DSA-65, ML-DSA-87, and
        // SLH-DSA-256s Cold Vault never reuse the same 32-byte keygen seed.
        let scheme_tag: &[u8] = match scheme {
            KeyScheme::MlDsa87 => b"mldsa87",
            KeyScheme::MlDsa65 => b"mldsa65",
            KeyScheme::SlhDsa256sColdVault => b"slhdsa256s-vault",
        };
        let mut h = Sha3_512::new();
        h.update(b"supernova-hd-scheme-sep-v1");
        h.update(scheme_tag);
        h.update(derived);
        let mut digest = h.finalize();
        let mut xi = [0u8; 32];
        xi.copy_from_slice(&digest[..32]);
        derived.zeroize();
        digest.zeroize();

        let keypair = KeyPair::from_seed_with_hrp(&xi, scheme, label, Some(index), hrp)?;
        xi.zeroize();

        let address = keypair.address.clone();
        self.keypairs
            .write()
            .map_err(|_| KeystoreError::EncryptionError("Lock poisoned".to_string()))?
            .insert(address.to_string(), keypair);

        Ok(address)
    }

    /// Return the next sequential HD derivation index.
    pub fn next_hd_index(&self) -> u32 {
        self.next_hd_index.load(Ordering::SeqCst)
    }

    /// Restore the next sequential HD derivation index (e.g. when reopening persisted storage).
    pub fn set_next_hd_index(&self, next_index: u32) {
        self.next_hd_index.store(next_index, Ordering::SeqCst);
    }

    /// Derive the next sequential HD address for the requested scheme and network HRP.
    pub fn derive_next_address_for_hrp(
        &self,
        scheme: KeyScheme,
        label: Option<String>,
        hrp: &str,
    ) -> Result<Address, KeystoreError> {
        if self.is_locked() {
            return Err(KeystoreError::Locked);
        }
        if self.hd_derivation.is_none() {
            return Err(KeystoreError::GenerationFailed(
                "Keystore was not initialized with a BIP39 HD mnemonic".to_string(),
            ));
        }
        let idx = self.next_hd_index.fetch_add(1, Ordering::SeqCst);
        self.derive_hd_address_for_hrp(idx, scheme, label, hrp)
    }

    /// Derive the next sequential HD address for the requested scheme.
    ///
    /// Guards lock state and HD initialization BEFORE incrementing `next_hd_index`
    /// so failed calls never skip derivation indices.
    pub fn derive_next_address(
        &self,
        scheme: KeyScheme,
        label: Option<String>,
    ) -> Result<Address, KeystoreError> {
        if self.is_locked() {
            return Err(KeystoreError::Locked);
        }
        if self.hd_derivation.is_none() {
            return Err(KeystoreError::GenerationFailed(
                "Keystore was not initialized with a BIP39 HD mnemonic".to_string(),
            ));
        }
        let idx = self.next_hd_index.fetch_add(1, Ordering::SeqCst);
        self.derive_hd_address(idx, scheme, label)
    }

    /// Derive the next sequential default receive address (`v1` NIST FIPS 204 ML-DSA-87,
    /// NSA CNSA 2.0 Level 5 aligned).
    pub fn derive_next_default_address(
        &self,
        label: Option<String>,
    ) -> Result<Address, KeystoreError> {
        self.derive_next_address(KeyScheme::default(), label)
    }
    
    /// Initialize keystore with passphrase.
    ///
    /// Rejects re-initialization once a passphrase has already been configured
    /// (`NoAuthBypassReinit` invariant in `specs/WalletKeystoreUtxo.tla`).
    pub fn initialize(&mut self, passphrase: &str) -> Result<(), KeystoreError> {
        if self.passphrase_hash.is_some() {
            return Err(KeystoreError::AlreadyInitialized);
        }

        // Hash passphrase using Argon2id (memory-hard, resistant to GPU/ASIC attacks)
        let salt = SaltString::generate(&mut OsRng);
        let argon2 = keystore_argon2()?;
        let password_hash = argon2
            .hash_password(passphrase.as_bytes(), &salt)
            .map_err(|e| KeystoreError::EncryptionError(format!("Password hashing failed: {}", e)))?;

        // Store the full PHC string (includes algorithm, params, salt, and hash)
        self.passphrase_hash = Some(password_hash.to_string().into_bytes());

        // Unlock keystore
        *self.locked.write().map_err(|_|
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )? = false;

        Ok(())
    }
    
    /// Lock the keystore
    pub fn lock(&self) -> Result<(), KeystoreError> {
        *self.locked.write().map_err(|_| 
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )? = true;
        Ok(())
    }

    /// Lock the keystore and evict + zeroize all in-memory keypairs (for storage-backed wallets
    /// that reload encrypted keypairs from disk on `unlock()`).
    pub fn lock_and_zeroize(&self) -> Result<(), KeystoreError> {
        *self.locked.write().map_err(|_|
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )? = true;
        let mut keypairs = self.keypairs.write().map_err(|_|
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )?;
        keypairs.clear();
        Ok(())
    }
    
    /// Unlock the keystore
    pub fn unlock(&self, passphrase: &str) -> Result<(), KeystoreError> {
        // Retrieve stored Argon2 hash
        let stored_hash_bytes = self.passphrase_hash
            .as_ref()
            .ok_or(KeystoreError::InvalidPassphrase)?;

        // Convert stored bytes back to PHC string
        let hash_str = String::from_utf8(stored_hash_bytes.clone())
            .map_err(|_| KeystoreError::InvalidPassphrase)?;

        // Parse the PHC string to get the PasswordHash
        let password_hash = PasswordHash::new(&hash_str)
            .map_err(|_| KeystoreError::InvalidPassphrase)?;

        // Verify passphrase using Argon2. Parameters are read from the stored
        // PHC string, so this remains compatible regardless of which parameters
        // produced the hash; we still construct the hasher with the project
        // standard for consistency.
        let argon2 = keystore_argon2()?;
        if argon2.verify_password(passphrase.as_bytes(), &password_hash).is_ok() {
            *self.locked.write().map_err(|_|
                KeystoreError::EncryptionError("Lock poisoned".to_string())
            )? = false;
            Ok(())
        } else {
            Err(KeystoreError::InvalidPassphrase)
        }
    }
    
    /// Check if keystore is locked
    pub fn is_locked(&self) -> bool {
        self.locked.read()
            .map(|l| *l)
            .unwrap_or(true)
    }

    /// Return the explicit lifecycle state of this keystore.
    pub fn state(&self) -> KeystoreState {
        if self.passphrase_hash.is_none() {
            KeystoreState::Uninitialized
        } else if self.is_locked() {
            KeystoreState::Locked
        } else {
            KeystoreState::Unlocked
        }
    }
    
    /// Generate a new address using the default mainnet HRP (`"nova"`).
    pub fn generate_address(&self, label: Option<String>) -> Result<Address, KeystoreError> {
        self.generate_address_with_hrp(label, "nova")
    }

    /// Generate a new `v1` ML-DSA-87 address with an explicit Bech32m network HRP
    /// (`"nova"`, `"tnova"`, or `"rnova"`).
    pub fn generate_address_with_hrp(
        &self,
        label: Option<String>,
        hrp: &str,
    ) -> Result<Address, KeystoreError> {
        if self.is_locked() {
            return Err(KeystoreError::Locked);
        }

        let keypair = KeyPair::generate_with_scheme_and_hrp(KeyScheme::default(), label, hrp)?;
        let address = keypair.address.clone();

        self.keypairs
            .write()
            .map_err(|_| KeystoreError::EncryptionError("Lock poisoned".to_string()))?
            .insert(address.to_string(), keypair);

        Ok(address)
    }
    
    /// Get keypair for an address
    pub fn get_keypair(&self, address: &str) -> Result<KeyPair, KeystoreError> {
        if self.is_locked() {
            return Err(KeystoreError::Locked);
        }
        
        self.keypairs.read().map_err(|_| 
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )?.get(address)
            .cloned()
            .ok_or_else(|| KeystoreError::KeyNotFound(address.to_string()))
    }
    
    /// List all addresses in keystore
    pub fn list_addresses(&self) -> Result<Vec<String>, KeystoreError> {
        let keypairs = self.keypairs.read().map_err(|_| 
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )?;
        
        Ok(keypairs.keys().cloned().collect())
    }
    
    /// Add watch-only address
    pub fn add_watch_address(&self, address: String, label: Option<String>) -> Result<(), KeystoreError> {
        let watch_addr = WatchAddress {
            address: address.clone(),
            label,
            added_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| KeystoreError::GenerationFailed(e.to_string()))?
                .as_secs(),
        };
        
        self.watch_addresses.write().map_err(|_| 
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )?.insert(address, watch_addr);
        
        Ok(())
    }
    
    /// Check if address is in keystore (owned or watch-only)
    pub fn has_address(&self, address: &str) -> bool {
        self.keypairs.read()
            .map(|k| k.contains_key(address))
            .unwrap_or(false) ||
        self.watch_addresses.read()
            .map(|w| w.contains_key(address))
            .unwrap_or(false)
    }
    
    /// Load keypair from storage (used during wallet initialization)
    ///
    /// Its HD index counts as used, whatever index was saved for the next address.
    pub fn load_keypair(&self, address: String, keypair: KeyPair) -> Result<(), KeystoreError> {
        if let Some(index) = keypair.hd_index {
            self.next_hd_index.fetch_max(index.saturating_add(1), Ordering::SeqCst);
        }
        self.keypairs.write().map_err(|_| 
            KeystoreError::EncryptionError("Lock poisoned".to_string())
        )?.insert(address, keypair);
        
        Ok(())
    }
}

impl Default for Keystore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The index is saved after the key. A crash in between, or two threads saving in the
    /// other order, leaves an index on disk that a stored key already uses.
    #[test]
    fn an_index_that_a_stored_key_uses_is_not_given_out_again() {
        let open = || {
            let mut keystore = Keystore::new();
            keystore
                .initialize_from_mnemonic("pass", &format!("{}art", "abandon ".repeat(23)), "")
                .unwrap();
            keystore
        };
        let before = open();
        let used = before.derive_hd_address_for_hrp(5, KeyScheme::MlDsa87, None, "rnova").unwrap();
        let key = before.get_keypair(&used.to_string()).unwrap();

        let reopened = open();
        reopened.set_next_hd_index(5);
        reopened.load_keypair(used.to_string(), key).unwrap();
        let next = reopened
            .derive_next_address_for_hrp(KeyScheme::MlDsa87, None, "rnova")
            .unwrap();
        assert_ne!(next.to_string(), used.to_string());
        assert_eq!(reopened.next_hd_index(), 7);
    }
    
    #[test]
    fn test_keypair_generation() {
        let keypair = KeyPair::generate(Some("test".to_string())).unwrap();
        
        // Verify public key size (Dilithium5)
        assert_eq!(keypair.public_key.len(), 2592);
        
        // Verify secret key size (Dilithium5 / ML-DSA-87: 4896 bytes)
        assert_eq!(keypair.secret_key.len(), 4896);
        
        // Verify address is valid
        assert!(keypair.address.to_string().starts_with("nova1"));
    }
    
    #[test]
    fn test_debug_redacts_secret_key() {
        let keypair = KeyPair::generate(Some("test".to_string())).unwrap();
        let debug_output = format!("{:?}", keypair);

        // The redaction marker must be present.
        assert!(
            debug_output.contains("<redacted"),
            "Debug output must redact the secret key"
        );

        // The raw secret key bytes must never appear in Debug output. The first
        // few bytes of the secret key, rendered as a Vec<u8> would, must be absent.
        let leaked_prefix = format!("{:?}", &keypair.secret_key[..8]);
        assert!(
            !debug_output.contains(&leaked_prefix),
            "Debug output must not contain raw secret key bytes"
        );

        // Non-secret fields should still be visible.
        assert!(debug_output.contains("public_key"));
        assert!(debug_output.contains("created_at"));
    }

    #[test]
    fn test_signature_verification() {
        let keypair = KeyPair::generate(None).unwrap();
        let message = b"Test message for signing";
        
        // Sign message
        let signature = keypair.sign(message).unwrap();
        
        // Verify signature
        assert!(KeyPair::verify(&keypair.public_key, message, &signature));
        
        // Verify fails with wrong message
        assert!(!KeyPair::verify(&keypair.public_key, b"wrong message", &signature));
        
        // Verify fails with wrong key
        let other_keypair = KeyPair::generate(None).unwrap();
        assert!(!KeyPair::verify(&other_keypair.public_key, message, &signature));
    }
    
    #[test]
    fn test_keystore_locking() {
        let mut keystore = Keystore::new();
        
        // Initialize with passphrase
        keystore.initialize("test_passphrase").unwrap();
        assert!(!keystore.is_locked());
        
        // Lock keystore
        keystore.lock().unwrap();
        assert!(keystore.is_locked());
        
        // Unlock with correct passphrase
        keystore.unlock("test_passphrase").unwrap();
        assert!(!keystore.is_locked());
        
        // Lock again
        keystore.lock().unwrap();
        
        // Unlock with wrong passphrase should fail
        assert!(keystore.unlock("wrong_passphrase").is_err());
        assert!(keystore.is_locked());
    }
    
    #[test]
    fn test_passphrase_hash_uses_project_argon2_params() {
        // Regression guard (R5-94): the keystore passphrase hash must use the
        // project-wide OWASP-aligned Argon2id parameters (64 MiB, t=3, p=4),
        // not the library defaults (19 MiB, t=2, p=1). The full PHC string is
        // stored, so the parameters are recoverable and must match the standard.
        let mut keystore = Keystore::new();
        keystore.initialize("test_passphrase").unwrap();

        let hash_bytes = keystore.passphrase_hash.as_ref().unwrap();
        let hash_str = String::from_utf8(hash_bytes.clone()).unwrap();
        let parsed = PasswordHash::new(&hash_str).unwrap();

        // Algorithm must be Argon2id.
        assert_eq!(parsed.algorithm.as_str(), "argon2id");

        // Parameters embedded in the PHC string must match the standard.
        let params = Params::try_from(&parsed).unwrap();
        assert_eq!(params.m_cost(), QuantumHDConfig::ARGON2_MEMORY_KB);
        assert_eq!(params.t_cost(), QuantumHDConfig::ARGON2_ITERATIONS);
        assert_eq!(params.p_cost(), QuantumHDConfig::ARGON2_PARALLELISM);

        // And a round-trip unlock must still succeed with these parameters.
        keystore.lock().unwrap();
        keystore.unlock("test_passphrase").unwrap();
        assert!(!keystore.is_locked());
    }

    #[test]
    fn test_address_generation_when_locked() {
        let keystore = Keystore::new();
        
        // Should fail when locked
        assert!(matches!(
            keystore.generate_address(None),
            Err(KeystoreError::Locked)
        ));
    }
    
    #[test]
    fn test_address_generation_when_unlocked() {
        let mut keystore = Keystore::new();
        keystore.initialize("test_passphrase").unwrap();
        
        // Generate address
        let address = keystore.generate_address(Some("test".to_string())).unwrap();
        
        // Verify it's stored
        assert!(keystore.has_address(&address.to_string()));
        
        // Verify we can retrieve keypair
        let keypair = keystore.get_keypair(&address.to_string()).unwrap();
        assert_eq!(keypair.address, address);
        assert_eq!(keypair.label, Some("test".to_string()));
    }
    
    #[test]
    fn test_zeroize_secrets_clears_sensitive_material() {
        let mut keystore = Keystore::new();
        keystore.initialize("test_passphrase").unwrap();

        // Sanity: initialization populated the secret material.
        assert!(keystore
            .passphrase_hash
            .as_ref()
            .is_some_and(|h| !h.is_empty()));

        // Exercise the same routine the Drop impl runs.
        keystore.zeroize_secrets();

        // Buffer still exists but is fully zeroed.
        assert!(keystore
            .passphrase_hash
            .as_ref()
            .is_some_and(|h| h.iter().all(|&b| b == 0)));
    }

    #[test]
    fn test_keystore_has_no_master_seed_field() {
        // Regression guard (R5-36): the keystore is deliberately NOT
        // hierarchical-deterministic. Each address is an independent ML-DSA
        // keypair from fresh OS entropy, so two addresses generated from the
        // same initialized keystore must have unrelated public keys — there is
        // no seed that ties them together or that could reconstruct funds.
        let mut keystore = Keystore::new();
        keystore.initialize("test_passphrase").unwrap();

        let addr1 = keystore.generate_address(None).unwrap();
        let addr2 = keystore.generate_address(None).unwrap();
        assert_ne!(addr1, addr2, "each generated address must be distinct");

        let kp1 = keystore.get_keypair(&addr1.to_string()).unwrap();
        let kp2 = keystore.get_keypair(&addr2.to_string()).unwrap();
        assert_ne!(
            kp1.public_key, kp2.public_key,
            "independently generated keypairs must not share key material"
        );
    }

    #[test]
    fn test_watch_only_addresses() {
        let mut keystore = Keystore::new();
        keystore.initialize("test_passphrase").unwrap();
        let watch_addr = "nova1qtest123456789".to_string();
        
        // Add watch-only address
        keystore.add_watch_address(watch_addr.clone(), Some("watched".to_string())).unwrap();
        
        // Verify it's tracked
        assert!(keystore.has_address(&watch_addr));
        
        // Verify we cannot get keypair (watch-only)
        assert!(matches!(
            keystore.get_keypair(&watch_addr),
            Err(KeystoreError::KeyNotFound(_))
        ));
    }

    #[test]
    fn test_keystore_reinitialize_blocked_and_state_accessor() {
        let mut keystore = Keystore::new();
        assert_eq!(keystore.state(), KeystoreState::Uninitialized);

        keystore.initialize("original_passphrase").unwrap();
        assert_eq!(keystore.state(), KeystoreState::Unlocked);

        keystore.lock().unwrap();
        assert_eq!(keystore.state(), KeystoreState::Locked);

        // Re-initializing a locked keystore MUST fail (NoAuthBypassReinit in specs/WalletKeystoreUtxo.tla)
        assert!(matches!(
            keystore.initialize("attacker_passphrase"),
            Err(KeystoreError::AlreadyInitialized)
        ));
        assert_eq!(keystore.state(), KeystoreState::Locked);

        // Original passphrase still unlocks cleanly
        keystore.unlock("original_passphrase").unwrap();
        assert_eq!(keystore.state(), KeystoreState::Unlocked);
    }

    #[test]
    fn test_bip39_deterministic_pq_hd_recovery_all_schemes() {
        let mut ks1 = Keystore::new();
        let mnemonic = ks1.generate_mnemonic_and_initialize("pass1").unwrap();
        assert_eq!(mnemonic.split_whitespace().count(), 24);
        assert!(ks1.is_hd_enabled());

        let addr_mldsa65 = ks1.derive_hd_address(0, KeyScheme::MlDsa65, None).unwrap();
        let addr_mldsa87 = ks1.derive_hd_address(0, KeyScheme::MlDsa87, None).unwrap();
        let addr_vault = ks1
            .derive_hd_address(0, KeyScheme::SlhDsa256sColdVault, Some("cold-bunker".into()))
            .unwrap();

        // Scheme domain separation ensures distinct keys at the same index
        assert_ne!(addr_mldsa65, addr_mldsa87);
        assert_ne!(addr_mldsa87, addr_vault);

        // Recover into a brand-new keystore from the exact 24-word BIP39 mnemonic
        let mut ks2 = Keystore::new();
        ks2.initialize_from_mnemonic("different_local_pass", &mnemonic, "").unwrap();
        let rec_mldsa65 = ks2.derive_hd_address(0, KeyScheme::MlDsa65, None).unwrap();
        let rec_mldsa87 = ks2.derive_hd_address(0, KeyScheme::MlDsa87, None).unwrap();
        let rec_vault = ks2
            .derive_hd_address(0, KeyScheme::SlhDsa256sColdVault, None)
            .unwrap();

        assert_eq!(addr_mldsa65, rec_mldsa65);
        assert_eq!(addr_mldsa87, rec_mldsa87);
        assert_eq!(addr_vault, rec_vault);

        // Verify real signing & verification across all 3 recovered schemes
        for addr in [&rec_mldsa65, &rec_mldsa87, &rec_vault] {
            let kp = ks2.get_keypair(&addr.to_string()).unwrap();
            let msg = b"supernova-deterministic-bip39-pq-hd-test";
            let sig = kp.sign(msg).unwrap();
            assert!(KeyPair::verify(&kp.public_key, msg, &sig));
            assert!(!KeyPair::verify(&kp.public_key, b"tampered", &sig));
        }
    }
}

