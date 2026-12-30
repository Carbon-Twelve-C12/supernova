// Encrypted Wallet Storage for Supernova
// Persists wallet data securely with AES-256-GCM encryption

use aes_gcm::{
    aead::{Aead, KeyInit, OsRng, Payload},
    Aes256Gcm, Nonce,
};
use argon2::{Algorithm, Argon2, Params, PasswordHasher, Version};
use argon2::password_hash::SaltString;
use serde::{Deserialize, Serialize};
use sled::Db;
use std::path::Path;
use std::sync::Arc;
use thiserror::Error;
use zeroize::Zeroize;

use super::keystore::KeyPair;
use super::utxo_index::Utxo;

#[derive(Error, Debug)]
pub enum StorageError {
    #[error("Database error: {0}")]
    DatabaseError(String),
    
    #[error("Encryption error: {0}")]
    EncryptionError(String),
    
    #[error("Decryption error: {0}")]
    DecryptionError(String),
    
    #[error("Serialization error: {0}")]
    SerializationError(String),
    
    #[error("Key derivation error: {0}")]
    KeyDerivationError(String),
    
    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),
    
    #[error("Item not found: {0}")]
    NotFound(String),
}

/// Wallet storage backend
pub struct WalletStorage {
    /// Sled database handle
    db: Arc<Db>,
    
    /// Encryption cipher
    cipher: Option<Aes256Gcm>,
    
    /// Salt for key derivation
    salt: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct EncryptedData {
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WalletMetadata {
    pub version: u32,
    pub created_at: u64,
    pub last_modified: u64,
    pub network: String,
}

/// Persisted metadata for a `v3` Timelocked Recovery Vault owned by this wallet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryVaultRecord {
    pub vault_address: String,
    pub script_pubkey_hex: String,
    pub delay_blocks: u32,
    pub hot_address: String,
    pub recovery_address: String,
    pub label: String,
    pub created_at: u64,
}

/// Persisted public metadata for a `v4` SHA-256 HTLC atomic swap contract.
/// Note: secret preimages are NEVER stored in plaintext in this record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HtlcRecord {
    pub htlc_address: String,
    pub script_pubkey_hex: String,
    pub hashlock_hex: String,
    pub refund_delay_blocks: u32,
    pub claim_pubkey_hash_hex: String,
    pub refund_pubkey_hash_hex: String,
    /// Optional local wallet address controlling the claim key, if owned by this wallet.
    pub local_claim_address: Option<String>,
    /// Optional local wallet address controlling the refund key, if owned by this wallet.
    pub local_refund_address: Option<String>,
    pub label: String,
    pub created_at: u64,
}

const UNSETTLED_PAYMENT_KEY: &[u8] = b"unsettled_payment";

/// A signed payment that a node was asked to broadcast, with unknown result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsettledPayment {
    pub txid: [u8; 32],
    /// One of the coins it spends. Another payment that spends it too excludes this one.
    pub coin: ([u8; 32], u32),
    pub recipient: String,
    pub amount: u64,
}

impl WalletStorage {
    /// Open wallet storage with restricted directory permissions (`0o700` on Unix).
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        let path_ref = path.as_ref();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !path_ref.exists() {
                std::fs::create_dir_all(path_ref)?;
            }
            std::fs::set_permissions(path_ref, std::fs::Permissions::from_mode(0o700))?;
        }

        let db = sled::open(path_ref)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path_ref, std::fs::Permissions::from_mode(0o700));
            if let Ok(entries) = std::fs::read_dir(path_ref) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file() {
                        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
                    }
                }
            }
        }
        
        // Load or generate salt
        let salt = match db.get(b"__salt__")
            .map_err(|e| StorageError::DatabaseError(e.to_string()))? 
        {
            Some(s) => s.to_vec(),
            None => {
                // Generate new salt
                let salt = SaltString::generate(&mut OsRng);
                let salt_str = salt.as_str();
                db.insert(b"__salt__", salt_str.as_bytes())
                    .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
                db.flush()
                    .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
                salt_str.as_bytes().to_vec()
            }
        };
        
        Ok(Self {
            db: Arc::new(db),
            cipher: None,
            salt,
        })
    }
    
    /// Initialize encryption with passphrase
    pub fn unlock(&mut self, passphrase: &str) -> Result<(), StorageError> {
        // Derive encryption key from passphrase using Argon2id with the
        // project-wide OWASP-aligned parameters (64 MiB, t=3, p=4) rather than
        // library defaults (m=19 MiB, t=2, p=1). This matches hdwallet.rs and
        // the QuantumHDConfig ARGON2_* constants so the on-disk keypair database
        // is no easier to brute-force than the documented standard.
        //
        // NOTE: Argon2 parameters are not persisted alongside the stored salt,
        // so wallet databases created with the previous (weaker) parameters will
        // no longer decrypt. This is acceptable pre-testnet where no durable
        // wallet data exists; a stored KDF-params version would be required if
        // that assumption ever changes.
        let argon2 = Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(65536, 3, 4, None)
                .map_err(|e| StorageError::KeyDerivationError(e.to_string()))?,
        );
        
        let salt = SaltString::from_b64(&String::from_utf8_lossy(&self.salt))
            .map_err(|e| StorageError::KeyDerivationError(e.to_string()))?;
        
        let password_hash = argon2.hash_password(passphrase.as_bytes(), &salt)
            .map_err(|e| StorageError::KeyDerivationError(e.to_string()))?;
        
        // Extract 32-byte key from hash
        let hash_output = password_hash.hash
            .ok_or_else(|| StorageError::KeyDerivationError("No hash produced".to_string()))?;
        let key_bytes = hash_output.as_bytes();
        
        let mut key = [0u8; 32];
        key.copy_from_slice(&key_bytes[..32]);

        // Create candidate cipher and zeroize raw key material immediately.
        let candidate_cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|e| StorageError::EncryptionError(e.to_string()))?;
        key.zeroize();

        // Passphrase verification canary (SM-WALLET-05):
        // Prevent wrong passphrases from silently unlocking the wallet and
        // encrypting subsequent keypairs under a mismatched key.
        const CANARY_KEY: &[u8] = b"__canary__";
        const CANARY_PLAINTEXT: &[u8] = b"SUPERNOVA_WALLET_CANARY_V1";

        if let Some(canary_bytes) = self
            .db
            .get(CANARY_KEY)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
        {
            let encrypted: EncryptedData = bincode::deserialize(&canary_bytes)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?;
            if encrypted.nonce.len() != 12 {
                return Err(StorageError::DecryptionError(
                    "Invalid wallet canary nonce length".to_string(),
                ));
            }
            let nonce = Nonce::from_slice(&encrypted.nonce);
            // Verify with AAD bound to CANARY_KEY; fall back to legacy empty-AAD canary for migration.
            let plaintext = candidate_cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: encrypted.ciphertext.as_ref(),
                        aad: CANARY_KEY,
                    },
                )
                .or_else(|_| candidate_cipher.decrypt(nonce, encrypted.ciphertext.as_ref()))
                .map_err(|_| {
                    StorageError::DecryptionError("Invalid wallet passphrase".to_string())
                })?;
            if plaintext.as_slice() != CANARY_PLAINTEXT {
                return Err(StorageError::DecryptionError(
                    "Wallet passphrase verification failed".to_string(),
                ));
            }
            self.cipher = Some(candidate_cipher);
        } else {
            // SECURITY (W3-01): Refuse to mint a fresh canary on a non-empty wallet DB.
            // If `__canary__` was deleted or corrupted, allowing a fresh canary would let
            // any wrong passphrase unlock and overwrite/mix keys under a different AES key.
            let has_existing_keypairs = self.db.scan_prefix(b"keypair_").next().is_some();
            if has_existing_keypairs {
                return Err(StorageError::DecryptionError(
                    "Wallet canary missing on non-empty database; refusing unlock".to_string(),
                ));
            }
            // First unlock of a new wallet DB: persist AAD-bound encrypted canary durably.
            self.cipher = Some(candidate_cipher);
            let encrypted_canary = self.encrypt_data_with_aad(CANARY_PLAINTEXT, CANARY_KEY)?;
            let serialized = bincode::serialize(&encrypted_canary)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?;
            if let Err(e) = self.db.insert(CANARY_KEY, serialized) {
                self.cipher = None;
                return Err(StorageError::DatabaseError(e.to_string()));
            }
            if let Err(e) = self.db.flush() {
                self.cipher = None;
                return Err(StorageError::DatabaseError(e.to_string()));
            }
        }

        Ok(())
    }

    /// Lock the wallet and drop the active in-memory AES cipher.
    pub fn lock(&mut self) {
        self.cipher = None;
    }

    /// Returns true if the wallet storage is currently unlocked.
    pub fn is_unlocked(&self) -> bool {
        self.cipher.is_some()
    }
    
    /// Store keypair securely
    pub fn store_keypair(&self, address: &str, keypair: &KeyPair) -> Result<(), StorageError> {
        if self.cipher.is_none() {
            return Err(StorageError::EncryptionError("Wallet locked".to_string()));
        }
        
        // Serialize keypair and zeroize the plaintext buffer immediately after encryption
        let mut data = bincode::serialize(keypair)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        
        // Encrypt with AAD bound to the record key so ciphertexts cannot be swapped across addresses
        let key = format!("keypair_{}", address);
        let encrypted_res = self.encrypt_data_with_aad(&data, key.as_bytes());
        data.zeroize();
        let encrypted = encrypted_res?;
        
        // Store in database and flush durably
        self.db.insert(key.as_bytes(), bincode::serialize(&encrypted)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        self.db.flush()
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        
        Ok(())
    }
    
    /// Load keypair
    pub fn load_keypair(&self, address: &str) -> Result<KeyPair, StorageError> {
        if self.cipher.is_none() {
            return Err(StorageError::DecryptionError("Wallet locked".to_string()));
        }
        
        // Load from database
        let key = format!("keypair_{}", address);
        let encrypted_bytes = self.db.get(key.as_bytes())
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
            .ok_or_else(|| StorageError::NotFound(format!("Keypair for {}", address)))?;
        
        let encrypted: EncryptedData = bincode::deserialize(&encrypted_bytes)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        
        // Decrypt with AAD bound to record key (with legacy empty-AAD fallback)
        let mut data = self
            .decrypt_data_with_aad(&encrypted, key.as_bytes())
            .or_else(|_| self.decrypt_data(&encrypted))?;
        
        // Deserialize and immediately zeroize plaintext buffer
        let keypair_res = bincode::deserialize(&data)
            .map_err(|e| StorageError::SerializationError(e.to_string()));
        data.zeroize();
        let keypair = keypair_res?;
        
        Ok(keypair)
    }
    
    /// Store UTXO
    pub fn store_utxo(&self, utxo: &Utxo) -> Result<(), StorageError> {
        let key = format!("utxo_{}:{}", hex::encode(&utxo.txid), utxo.vout);
        
        self.db.insert(
            key.as_bytes(),
            bincode::serialize(utxo)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?
        ).map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        
        Ok(())
    }
    
    /// Load UTXO
    pub fn load_utxo(&self, txid: &[u8; 32], vout: u32) -> Result<Utxo, StorageError> {
        let key = format!("utxo_{}:{}", hex::encode(txid), vout);
        
        let bytes = self.db.get(key.as_bytes())
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
            .ok_or_else(|| StorageError::NotFound(format!("UTXO {}:{}", hex::encode(txid), vout)))?;
        
        bincode::deserialize(&bytes)
            .map_err(|e| StorageError::SerializationError(e.to_string()))
    }
    
    /// Delete UTXO (when spent)
    pub fn delete_utxo(&self, txid: &[u8; 32], vout: u32) -> Result<(), StorageError> {
        let key = format!("utxo_{}:{}", hex::encode(txid), vout);
        
        self.db.remove(key.as_bytes())
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        
        Ok(())
    }
    
    /// List all keypair addresses
    pub fn list_addresses(&self) -> Result<Vec<String>, StorageError> {
        let mut addresses = Vec::new();
        
        for item in self.db.scan_prefix(b"keypair_") {
            let (key, _) = item.map_err(|e| StorageError::DatabaseError(e.to_string()))?;
            
            // Extract address from key
            if let Ok(key_str) = String::from_utf8(key.to_vec()) {
                if let Some(address) = key_str.strip_prefix("keypair_") {
                    addresses.push(address.to_string());
                }
            }
        }
        
        Ok(addresses)
    }
    
    /// List all UTXOs
    pub fn list_utxos(&self) -> Result<Vec<Utxo>, StorageError> {
        let mut utxos = Vec::new();
        
        for item in self.db.scan_prefix(b"utxo_") {
            let (_, value) = item.map_err(|e| StorageError::DatabaseError(e.to_string()))?;
            
            let utxo: Utxo = bincode::deserialize(&value)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?;
            
            utxos.push(utxo);
        }
        
        Ok(utxos)
    }
    
    /// Store wallet metadata
    pub fn store_metadata(&self, metadata: &WalletMetadata) -> Result<(), StorageError> {
        self.db.insert(
            b"__metadata__",
            bincode::serialize(metadata)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?
        ).map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        
        Ok(())
    }
    
    /// Load wallet metadata
    pub fn load_metadata(&self) -> Result<WalletMetadata, StorageError> {
        let bytes = self.db.get(b"__metadata__")
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
            .ok_or_else(|| StorageError::NotFound("Metadata".to_string()))?;
        
        bincode::deserialize(&bytes)
            .map_err(|e| StorageError::SerializationError(e.to_string()))
    }

    /// Persist the wallet's BIP39 HD mnemonic and derivation index encrypted under AES-256-GCM
    /// with AAD bound to `__hd_mnemonic__`. Plaintext buffers are zeroized immediately.
    pub fn store_hd_mnemonic(&self, mnemonic: &str, next_index: u32) -> Result<(), StorageError> {
        if self.cipher.is_none() {
            return Err(StorageError::EncryptionError("Wallet locked".to_string()));
        }
        const HD_KEY: &[u8] = b"__hd_mnemonic__";
        let mut plaintext = bincode::serialize(&(mnemonic.to_string(), next_index))
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let encrypted_res = self.encrypt_data_with_aad(&plaintext, HD_KEY);
        plaintext.zeroize();
        let encrypted = encrypted_res?;
        let encoded = bincode::serialize(&encrypted)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        self.db
            .insert(HD_KEY, encoded)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        self.db
            .flush()
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        Ok(())
    }

    /// Load and decrypt the wallet's persisted BIP39 HD mnemonic and next derivation index.
    pub fn load_hd_mnemonic(&self) -> Result<Option<(String, u32)>, StorageError> {
        if self.cipher.is_none() {
            return Err(StorageError::DecryptionError("Wallet locked".to_string()));
        }
        const HD_KEY: &[u8] = b"__hd_mnemonic__";
        let Some(bytes) = self
            .db
            .get(HD_KEY)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
        else {
            return Ok(None);
        };
        let encrypted: EncryptedData = bincode::deserialize(&bytes)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let mut plaintext = self.decrypt_data_with_aad(&encrypted, HD_KEY)?;
        let res = bincode::deserialize::<(String, u32)>(&plaintext)
            .map_err(|e| StorageError::SerializationError(e.to_string()));
        plaintext.zeroize();
        res.map(Some)
    }

    /// Persist the optional BIP39 passphrase encrypted with AAD inside the wallet DB so
    /// restoring with `--bip39-passphrase` never silently falls back to `""` on reopen.
    pub fn store_hd_bip39_passphrase(&self, bip39_passphrase: &str) -> Result<(), StorageError> {
        if self.cipher.is_none() {
            return Err(StorageError::EncryptionError("Wallet locked".to_string()));
        }
        const PASS_KEY: &[u8] = b"__hd_bip39_passphrase__";
        let mut plaintext = bincode::serialize(&bip39_passphrase)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let encrypted_res = self.encrypt_data_with_aad(&plaintext, PASS_KEY);
        plaintext.zeroize();
        let encrypted = encrypted_res?;
        let serialized = bincode::serialize(&encrypted)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        self.db
            .insert(PASS_KEY, serialized)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        self.db
            .flush()
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        Ok(())
    }

    /// Load the encrypted BIP39 passphrase if persisted (defaults to `""` for older wallets).
    pub fn load_hd_bip39_passphrase(&self) -> Result<String, StorageError> {
        if self.cipher.is_none() {
            return Err(StorageError::DecryptionError("Wallet locked".to_string()));
        }
        const PASS_KEY: &[u8] = b"__hd_bip39_passphrase__";
        let Some(bytes) = self
            .db
            .get(PASS_KEY)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
        else {
            return Ok(String::new());
        };
        let encrypted: EncryptedData = bincode::deserialize(&bytes)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        let mut plaintext = self.decrypt_data_with_aad(&encrypted, PASS_KEY)?;
        let res = bincode::deserialize::<String>(&plaintext)
            .map_err(|e| StorageError::SerializationError(e.to_string()));
        plaintext.zeroize();
        res
    }

    /// Persist a `v3` Timelocked Recovery Vault record durably so wallet scanning and
    /// `spend-vault` / `recovery-sweep` commands can resolve its keys and timelock delay.
    pub fn store_recovery_vault(&self, vault: &RecoveryVaultRecord) -> Result<(), StorageError> {
        let key = format!("vault_{}", vault.vault_address);
        let serialized = bincode::serialize(vault)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        self.db
            .insert(key.as_bytes(), serialized)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        self.db
            .flush()
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        Ok(())
    }

    /// Load a persisted `v3` Recovery Vault record by its Bech32m vault address.
    pub fn load_recovery_vault(
        &self,
        vault_address: &str,
    ) -> Result<Option<RecoveryVaultRecord>, StorageError> {
        let key = format!("vault_{}", vault_address);
        match self
            .db
            .get(key.as_bytes())
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
        {
            Some(bytes) => {
                let rec = bincode::deserialize(&bytes)
                    .map_err(|e| StorageError::SerializationError(e.to_string()))?;
                Ok(Some(rec))
            }
            None => Ok(None),
        }
    }

    /// List all persisted `v3` Recovery Vault records in this wallet database.
    pub fn list_recovery_vaults(&self) -> Result<Vec<RecoveryVaultRecord>, StorageError> {
        let mut vaults = Vec::new();
        for item in self.db.scan_prefix(b"vault_") {
            let (_, val) = item.map_err(|e| StorageError::DatabaseError(e.to_string()))?;
            if let Ok(rec) = bincode::deserialize::<RecoveryVaultRecord>(&val) {
                vaults.push(rec);
            }
        }
        Ok(vaults)
    }

    /// Persist public metadata for a `v4` SHA-256 HTLC contract.
    pub fn store_htlc_record(&self, record: &HtlcRecord) -> Result<(), StorageError> {
        let key = format!("htlc_{}", record.htlc_address);
        let serialized = bincode::serialize(record)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        self.db
            .insert(key.as_bytes(), serialized)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        self.db
            .flush()
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        Ok(())
    }

    /// Load a persisted `v4` SHA-256 HTLC record by its Bech32m address.
    pub fn load_htlc_record(&self, htlc_address: &str) -> Result<Option<HtlcRecord>, StorageError> {
        let key = format!("htlc_{}", htlc_address);
        match self
            .db
            .get(key.as_bytes())
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
        {
            Some(bytes) => {
                let rec = bincode::deserialize(&bytes)
                    .map_err(|e| StorageError::SerializationError(e.to_string()))?;
                Ok(Some(rec))
            }
            None => Ok(None),
        }
    }

    /// List all persisted `v4` SHA-256 HTLC records in this wallet database.
    pub fn list_htlc_records(&self) -> Result<Vec<HtlcRecord>, StorageError> {
        let mut records = Vec::new();
        for item in self.db.scan_prefix(b"htlc_") {
            let (_, val) = item.map_err(|e| StorageError::DatabaseError(e.to_string()))?;
            if let Ok(rec) = bincode::deserialize::<HtlcRecord>(&val) {
                records.push(rec);
            }
        }
        Ok(records)
    }
    
    // Helper methods for encryption
    
    fn encrypt_data(&self, data: &[u8]) -> Result<EncryptedData, StorageError> {
        self.encrypt_data_with_aad(data, b"")
    }

    fn encrypt_data_with_aad(&self, data: &[u8], aad: &[u8]) -> Result<EncryptedData, StorageError> {
        let cipher = self.cipher.as_ref()
            .ok_or_else(|| StorageError::EncryptionError("Cipher not initialized".to_string()))?;
        
        let mut nonce_array = [0u8; 12];
        aes_gcm::aead::rand_core::RngCore::fill_bytes(&mut OsRng, &mut nonce_array);
        let nonce = Nonce::from_slice(&nonce_array);
        
        let ciphertext = cipher
            .encrypt(nonce, Payload { msg: data, aad })
            .map_err(|e| StorageError::EncryptionError(e.to_string()))?;
        
        Ok(EncryptedData {
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }
    
    fn decrypt_data(&self, encrypted: &EncryptedData) -> Result<Vec<u8>, StorageError> {
        self.decrypt_data_with_aad(encrypted, b"")
    }

    fn decrypt_data_with_aad(&self, encrypted: &EncryptedData, aad: &[u8]) -> Result<Vec<u8>, StorageError> {
        let cipher = self.cipher.as_ref()
            .ok_or_else(|| StorageError::DecryptionError("Cipher not initialized".to_string()))?;
        
        if encrypted.nonce.len() != 12 {
            return Err(StorageError::DecryptionError(
                "invalid nonce length".to_string(),
            ));
        }
        let nonce = Nonce::from_slice(&encrypted.nonce);
        
        let plaintext = cipher
            .decrypt(nonce, Payload { msg: encrypted.ciphertext.as_ref(), aad })
            .map_err(|e| StorageError::DecryptionError(e.to_string()))?;
        
        Ok(plaintext)
    }
    
    /// Remember a payment before it is broadcast, until a node confirms that it took it.
    pub fn store_unsettled_payment(&self, payment: &UnsettledPayment) -> Result<(), StorageError> {
        let bytes = bincode::serialize(payment)
            .map_err(|e| StorageError::SerializationError(e.to_string()))?;
        self.db
            .insert(UNSETTLED_PAYMENT_KEY, bytes)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        self.flush()
    }

    /// The payment, if any, of which nobody knows whether a node took it.
    pub fn load_unsettled_payment(&self) -> Result<Option<UnsettledPayment>, StorageError> {
        self.db
            .get(UNSETTLED_PAYMENT_KEY)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
            .map(|bytes| {
                bincode::deserialize(&bytes)
                    .map_err(|e| StorageError::SerializationError(e.to_string()))
            })
            .transpose()
    }

    /// Forget the payment stored by [`Self::store_unsettled_payment`].
    pub fn clear_unsettled_payment(&self) -> Result<(), StorageError> {
        self.db
            .remove(UNSETTLED_PAYMENT_KEY)
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        self.flush()
    }

    /// Store transaction
    pub fn store_transaction(&self, txid: &[u8; 32], transaction: &supernova_core::types::transaction::Transaction) -> Result<(), StorageError> {
        let key = format!("tx_{}", hex::encode(txid));
        
        self.db.insert(
            key.as_bytes(),
            bincode::serialize(transaction)
                .map_err(|e| StorageError::SerializationError(e.to_string()))?
        ).map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        
        Ok(())
    }
    
    /// Load transaction
    pub fn load_transaction(&self, txid: &[u8; 32]) -> Result<supernova_core::types::transaction::Transaction, StorageError> {
        let key = format!("tx_{}", hex::encode(txid));
        
        let bytes = self.db.get(key.as_bytes())
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?
            .ok_or_else(|| StorageError::NotFound(format!("Transaction {}", hex::encode(txid))))?;
        
        bincode::deserialize(&bytes)
            .map_err(|e| StorageError::SerializationError(e.to_string()))
    }
    
    /// Flush all pending writes to disk
    pub fn flush(&self) -> Result<(), StorageError> {
        self.db.flush()
            .map_err(|e| StorageError::DatabaseError(e.to_string()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    
    #[test]
    fn test_storage_creation() {
        let temp_dir = TempDir::new().unwrap();
        let storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();

        // A freshly created database is NOT recovered from a previous process.
        // (The prior assertion was inverted and always failed.)
        assert!(!storage.db.was_recovered());
    }
    
    #[test]
    fn test_encryption_unlock() {
        let temp_dir = TempDir::new().unwrap();
        let mut storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();
        
        // Unlock with passphrase
        storage.unlock("test_password").unwrap();
        
        // Should have cipher initialized
        assert!(storage.cipher.is_some());
    }
    
    #[test]
    fn test_keypair_storage() {
        let temp_dir = TempDir::new().unwrap();
        let mut storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();
        storage.unlock("test_password").unwrap();
        
        // Generate keypair
        let keypair = KeyPair::generate(Some("test".to_string())).unwrap();
        let address = keypair.address.to_string();
        
        // Store keypair
        storage.store_keypair(&address, &keypair).unwrap();
        
        // Load keypair
        let loaded = storage.load_keypair(&address).unwrap();
        
        // Verify data matches
        assert_eq!(loaded.public_key, keypair.public_key);
        assert_eq!(loaded.secret_key, keypair.secret_key);
        assert_eq!(loaded.address, keypair.address);
    }
    
    #[test]
    fn test_address_listing() {
        let temp_dir = TempDir::new().unwrap();
        let mut storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();
        storage.unlock("test_password").unwrap();
        
        // Store multiple keypairs
        for i in 0..3 {
            let keypair = KeyPair::generate(Some(format!("addr{}", i))).unwrap();
            storage.store_keypair(&keypair.address.to_string(), &keypair).unwrap();
        }
        
        // List addresses
        let addresses = storage.list_addresses().unwrap();
        assert_eq!(addresses.len(), 3);
    }
    
    #[test]
    fn test_metadata_storage() {
        let temp_dir = TempDir::new().unwrap();
        let storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();
        
        let metadata = WalletMetadata {
            version: 1,
            created_at: 1704067200,
            last_modified: 1704067200,
            network: "testnet".to_string(),
        };
        
        // Store metadata
        storage.store_metadata(&metadata).unwrap();

        // Load metadata
        let loaded = storage.load_metadata().unwrap();
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.network, "testnet");
    }

    /// audit Critical #4: the AES-GCM nonce must use all 96 bits and never
    /// repeat. The previous code filled only the low 64 bits, leaving bytes
    /// 8..12 permanently zero (collision bound ~2^32 — catastrophic for GCM).
    #[test]
    fn nonce_uses_full_96_bits_and_is_unique() {
        use std::collections::HashSet;

        let temp_dir = TempDir::new().unwrap();
        let mut storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();
        storage.unlock("test_password").unwrap();

        let mut seen = HashSet::new();
        let mut high_bytes_ever_nonzero = false;
        for _ in 0..64 {
            let enc = storage.encrypt_data(b"top secret key material").unwrap();
            assert_eq!(enc.nonce.len(), 12, "GCM nonce must be 96 bits");
            // The 4 high bytes were always zero under the old 64-bit nonce.
            if enc.nonce[8..12].iter().any(|&b| b != 0) {
                high_bytes_ever_nonzero = true;
            }
            assert!(
                seen.insert(enc.nonce.clone()),
                "GCM nonce repeated — reuse is catastrophic for AES-GCM"
            );
        }
        assert!(
            high_bytes_ever_nonzero,
            "high 32 bits of the nonce never set: nonce has only 64-bit entropy"
        );
    }

    /// The at-rest KDF must be deterministic across process restarts: the salt
    /// is persisted and the Argon2 parameters are fixed (64 MiB / t=3 / p=4,
    /// the project-wide OWASP-aligned standard), so a keypair stored in one
    /// session decrypts after reopening and unlocking with the same passphrase.
    #[test]
    fn kdf_is_deterministic_across_reopen() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("wallet.db");

        let keypair = KeyPair::generate(Some("persist".to_string())).unwrap();
        let address = keypair.address.to_string();

        {
            let mut storage = WalletStorage::open(&db_path).unwrap();
            storage.unlock("strong_passphrase").unwrap();
            storage.store_keypair(&address, &keypair).unwrap();
            storage.flush().unwrap();
        }

        // Reopen the same database in a fresh instance and unlock with the same
        // passphrase; the strengthened, fixed-parameter KDF must reproduce the
        // identical AES key so the stored secret keypair decrypts.
        let mut reopened = WalletStorage::open(&db_path).unwrap();
        reopened.unlock("strong_passphrase").unwrap();
        let loaded = reopened.load_keypair(&address).unwrap();
        assert_eq!(loaded.secret_key, keypair.secret_key);
        assert_eq!(loaded.public_key, keypair.public_key);
    }

    /// A malformed keystore record whose nonce is not exactly 12 bytes must
    /// return DecryptionError, not panic. bincode::deserialize will happily
    /// produce an EncryptedData with any nonce length from corrupted or
    /// hand-edited on-disk data, and Nonce::from_slice panics on len != 12.
    #[test]
    fn decrypt_rejects_malformed_nonce_length() {
        let temp_dir = TempDir::new().unwrap();
        let mut storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();
        storage.unlock("test_password").unwrap();

        for bad_len in [0usize, 4, 11, 13, 16] {
            let bad = EncryptedData {
                nonce: vec![0u8; bad_len],
                ciphertext: vec![0u8; 32],
            };
            let result = storage.decrypt_data(&bad);
            assert!(
                matches!(result, Err(StorageError::DecryptionError(_))),
                "nonce length {} must yield DecryptionError, got {:?}",
                bad_len,
                result
            );
        }
    }

    /// Encrypt/decrypt round-trips correctly with the full-width nonce.
    #[test]
    fn encrypt_decrypt_roundtrip() {
        let temp_dir = TempDir::new().unwrap();
        let mut storage = WalletStorage::open(temp_dir.path().join("wallet.db")).unwrap();
        storage.unlock("test_password").unwrap();

        let plaintext = b"recoverable secret key bytes";
        let enc = storage.encrypt_data(plaintext).unwrap();
        let dec = storage.decrypt_data(&enc).unwrap();
        assert_eq!(dec, plaintext);
    }

    /// SM-WALLET-05: unlocking an existing wallet with a wrong passphrase must
    /// fail immediately via the encrypted canary and leave the wallet locked.
    #[test]
    fn unlock_rejects_wrong_passphrase_and_supports_lock() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("wallet.db");

        {
            let mut storage = WalletStorage::open(&db_path).unwrap();
            assert!(!storage.is_unlocked());
            storage.unlock("correct_passphrase").unwrap();
            assert!(storage.is_unlocked());
            storage.lock();
            assert!(!storage.is_unlocked());
            storage.flush().unwrap();
        }

        let mut reopened = WalletStorage::open(&db_path).unwrap();
        let err = reopened.unlock("wrong_passphrase");
        assert!(matches!(err, Err(StorageError::DecryptionError(_))));
        assert!(!reopened.is_unlocked());

        reopened.unlock("correct_passphrase").unwrap();
        assert!(reopened.is_unlocked());
    }

    #[test]
    fn hd_bip39_passphrase_and_recovery_vault_roundtrip_across_reopen() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("wallet.db");

        let vault = RecoveryVaultRecord {
            vault_address: "tnova1qvaulttest".to_string(),
            script_pubkey_hex: "03deadbeef".to_string(),
            delay_blocks: 144,
            hot_address: "tnova1qhot".to_string(),
            recovery_address: "tnova1qrecovery".to_string(),
            label: "treasury".to_string(),
            created_at: 1_798_000_000,
        };

        {
            let mut storage = WalletStorage::open(&db_path).unwrap();
            storage.unlock("wallet_unlock_pass").unwrap();
            storage
                .store_hd_bip39_passphrase("optional_bip39_25th_word")
                .unwrap();
            storage.store_recovery_vault(&vault).unwrap();
            storage.flush().unwrap();
        }

        let mut reopened = WalletStorage::open(&db_path).unwrap();
        reopened.unlock("wallet_unlock_pass").unwrap();
        assert_eq!(
            reopened.load_hd_bip39_passphrase().unwrap(),
            "optional_bip39_25th_word"
        );
        let loaded_vault = reopened
            .load_recovery_vault(&vault.vault_address)
            .unwrap()
            .expect("vault must persist across reopen");
        assert_eq!(loaded_vault.delay_blocks, 144);
        assert_eq!(loaded_vault.recovery_address, "tnova1qrecovery");
        assert_eq!(reopened.list_recovery_vaults().unwrap().len(), 1);
    }
}

