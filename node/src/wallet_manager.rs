// Wallet Manager for Node
// Integrates quantum wallet with blockchain state

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use thiserror::Error;
use wallet::quantum_wallet::{
    Keystore, ReservationJournal, Utxo, UtxoIndex, WalletStorage,
};

use crate::config::{NetworkEnvironment, NodeConfig};
use crate::storage::BlockchainDB;
use crate::storage::ChainState;
use crate::mempool::TransactionPool;
use crate::network::NetworkProxy;
use supernova_core::types::transaction::Transaction;

/// Hardcoded fallback passphrase used when the operator hasn't supplied
/// `SUPERNOVA_WALLET_PASSPHRASE` AND the node is running in a non-production
/// environment. Anyone with read access to the keystore on disk can decrypt
/// it with this string — by design, since dev/testnet workflows must boot
/// without prompting for a passphrase. `resolve_wallet_passphrase` refuses
/// to use it on Production environments.
const TESTNET_DEFAULT_PASSPHRASE: &str = "testnet_default_passphrase";

/// Environment variable used to supply the wallet keystore passphrase.
/// Required when `[node].environment = "Production"`; optional (and
/// recommended) on testnet / development. Set this in the node operator's
/// startup environment, NOT in any committed config file.
pub const WALLET_PASSPHRASE_ENV: &str = "SUPERNOVA_WALLET_PASSPHRASE";

/// Resolve the wallet keystore passphrase for the configured environment.
///
/// Order of precedence:
/// 1. `SUPERNOVA_WALLET_PASSPHRASE` env var (always wins when non-empty).
/// 2. Hardcoded testnet/development default — only when the configured
///    `[node].environment` is `Testnet` or `Development`. A loud warning
///    is logged whenever this branch is taken.
/// 3. Refuse with `WalletManagerError::KeystoreError` when running in
///    `Production` without the env var set. Earlier revisions of this file
///    auto-unlocked the keystore with a published default passphrase on
///    every startup regardless of environment, which made the on-disk
///    Argon2id encryption decorative — anyone with shell access to the
///    wallet directory could decrypt it. Production now refuses to start
///    rather than silently degrade keystore protection.
pub fn resolve_wallet_passphrase(config: &NodeConfig) -> Result<String, WalletManagerError> {
    if let Ok(p) = std::env::var(WALLET_PASSPHRASE_ENV) {
        if !p.trim().is_empty() {
            tracing::info!(
                "Wallet keystore passphrase loaded from {} environment variable",
                WALLET_PASSPHRASE_ENV
            );
            return Ok(p);
        }
        tracing::warn!(
            "{} is set but empty/whitespace — falling through to environment-based resolution",
            WALLET_PASSPHRASE_ENV
        );
    }

    match config.node.environment {
        NetworkEnvironment::Production => Err(WalletManagerError::KeystoreError(format!(
            "{} environment variable is required when [node].environment = \"Production\". \
             Refusing to auto-unlock the wallet keystore with a published default \
             passphrase on a production node. Set the env var (>= 16 chars) and restart.",
            WALLET_PASSPHRASE_ENV
        ))),
        NetworkEnvironment::Testnet | NetworkEnvironment::Development => {
            tracing::warn!(
                "Wallet keystore auto-unlocked with the hardcoded development passphrase \
                 because {} is unset and [node].environment = {:?}. NEVER ship this to a \
                 production deployment — anyone with disk access can decrypt the keystore.",
                WALLET_PASSPHRASE_ENV,
                config.node.environment
            );
            Ok(TESTNET_DEFAULT_PASSPHRASE.to_string())
        }
    }
}

#[derive(Error, Debug)]
pub enum WalletManagerError {
    #[error("Wallet not initialized")]
    NotInitialized,
    
    #[error("Wallet locked")]
    WalletLocked,
    
    #[error("Storage error: {0}")]
    StorageError(String),
    
    #[error("Keystore error: {0}")]
    KeystoreError(String),
    
    #[error("Transaction error: {0}")]
    TransactionError(String),
    
    #[error("UTXO error: {0}")]
    UtxoError(String),
    
    #[error("Blockchain error: {0}")]
    BlockchainError(String),
}

/// Wallet manager integrating quantum wallet with blockchain
pub struct WalletManager {
    /// Wallet storage
    storage: Arc<RwLock<WalletStorage>>,
    
    /// Keystore
    keystore: Arc<Keystore>,
    
    /// UTXO index
    utxo_index: Arc<UtxoIndex>,
    
    /// Blockchain database access
    db: Arc<BlockchainDB>,
    
    /// Chain state access
    chain_state: Arc<RwLock<ChainState>>,
    
    /// Transaction mempool
    mempool: Arc<TransactionPool>,
    
    /// Network proxy for broadcasting
    network: Arc<NetworkProxy>,

    /// Crash- & reorg-safe UTXO reservation journal (`specs/WalletReservationJournal.tla`)
    reservation_journal: Arc<RwLock<ReservationJournal>>,
}

impl WalletManager {
    /// Create a new wallet manager.
    ///
    /// `passphrase` is used both to (re)initialise the in-memory keystore and
    /// to unlock the on-disk `WalletStorage` (Argon2id-encrypted). Callers
    /// MUST source the passphrase via `resolve_wallet_passphrase(config)`
    /// rather than hard-coding it — that helper enforces the production
    /// guardrail that refuses to fall back to the published testnet default.
    pub fn new(
        wallet_path: PathBuf,
        passphrase: &str,
        db: Arc<BlockchainDB>,
        chain_state: Arc<RwLock<ChainState>>,
        mempool: Arc<TransactionPool>,
        network: Arc<NetworkProxy>,
    ) -> Result<Self, WalletManagerError> {
        // Open crash-safe UTXO reservation journal alongside wallet storage
        let journal_path = wallet_path.join("reservation_journal.json");
        let reservation_journal = ReservationJournal::open(&journal_path)
            .map_err(|e| WalletManagerError::StorageError(format!("Reservation journal open failed: {}", e)))?;

        // Open wallet storage
        let mut storage = WalletStorage::open(wallet_path)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;

        // Unlock storage with the operator-supplied passphrase first so we can
        // rehydrate an existing BIP39 PQ HD seed (or mint one for fresh wallets).
        storage.unlock(passphrase)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;

        let addresses = storage.list_addresses().unwrap_or_default();

        // Create and initialise keystore in deterministic BIP39 PQ HD mode for
        // fresh or HD-persisted wallets, preserving legacy keypair-only compatibility.
        let mut keystore = Keystore::new();
        match storage.load_hd_mnemonic() {
            Ok(Some((mnemonic, next_idx))) => {
                keystore
                    .initialize_from_mnemonic(passphrase, &mnemonic, "")
                    .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
                keystore.set_next_hd_index(next_idx);
            }
            Ok(None) if addresses.is_empty() => {
                let mnemonic = keystore
                    .generate_mnemonic_and_initialize(passphrase)
                    .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
                storage
                    .store_hd_mnemonic(&mnemonic, keystore.next_hd_index())
                    .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
            }
            _ => {
                keystore
                    .initialize(passphrase)
                    .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            }
        }
        
        // Create UTXO index
        let utxo_index = UtxoIndex::new();
        
        tracing::info!("Wallet loaded with {} existing addresses", addresses.len());
        
        // Load existing keypairs into keystore
        for address in &addresses {
            if let Ok(keypair) = storage.load_keypair(address) {
                // Re-add to keystore's in-memory index
                if let Err(e) = keystore.load_keypair(address.clone(), keypair) {
                    tracing::warn!("Failed to load keypair for {}: {}", address, e);
                } else {
                    tracing::debug!("Loaded keypair for address: {}", address);
                }
            }
        }
        
        // Load existing UTXOs from storage, pruning any already spent on-chain so
        // restarts never resurrect spent outputs.
        if let Ok(utxos) = storage.list_utxos() {
            let mut pruned_spent: usize = 0;
            for utxo in utxos {
                let still_unspent = match db.get_utxo(&utxo.txid, utxo.vout) {
                    Ok(Some(_)) => true,
                    Ok(None) => false,
                    Err(_) => true, // Fail-open on transient read error
                };
                if !still_unspent {
                    let _ = storage.delete_utxo(&utxo.txid, utxo.vout);
                    pruned_spent += 1;
                    continue;
                }
                if let Err(e) = utxo_index.add_utxo(utxo) {
                    tracing::warn!("Failed to load UTXO: {}", e);
                }
            }
            tracing::info!(
                "Loaded {} live UTXOs from storage (pruned {} already-spent)",
                utxo_index.total_utxos(),
                pruned_spent
            );
        }

        // Sync UTXO confirmation counts with current chain tip height on boot
        let initial_height = chain_state
            .read()
            .map(|c| c.get_height())
            .unwrap_or(0);
        if initial_height > 0 {
            if let Err(e) = utxo_index.update_height(initial_height) {
                tracing::warn!("Failed to sync UTXO heights at boot: {}", e);
            }
        }
        
        Ok(Self {
            storage: Arc::new(RwLock::new(storage)),
            keystore: Arc::new(keystore),
            utxo_index: Arc::new(utxo_index),
            db,
            chain_state,
            mempool,
            network,
            reservation_journal: Arc::new(RwLock::new(reservation_journal)),
        })
    }
    
    /// Initialize wallet with passphrase (not needed for already initialized keystore)
    /// Use unlock() instead for normal operations
    pub fn unlock(&self, passphrase: &str) -> Result<(), WalletManagerError> {
        // Unlock keystore
        self.keystore.unlock(passphrase)
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        
        // Unlock storage
        self.storage.write()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?
            .unlock(passphrase)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        
        Ok(())
    }
    
    /// Generate new address using default mainnet HRP (`"nova"`).
    pub fn generate_new_address(&self, label: Option<String>) -> Result<String, WalletManagerError> {
        self.generate_new_address_for_hrp(label, "nova")
    }

    /// Generate new `v1` ML-DSA-87 address with an explicit network HRP (`"nova"`, `"tnova"`, `"rnova"`).
    pub fn generate_new_address_for_hrp(
        &self,
        label: Option<String>,
        hrp: &str,
    ) -> Result<String, WalletManagerError> {
        use wallet::quantum_wallet::KeyScheme;

        if self.keystore.is_locked() {
            return Err(WalletManagerError::WalletLocked);
        }

        let address = if self.keystore.is_hd_enabled() {
            self.keystore
                .derive_next_address_for_hrp(KeyScheme::default(), label, hrp)
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?
        } else {
            self.keystore
                .generate_address_with_hrp(label, hrp)
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?
        };

        let keypair = self
            .keystore
            .get_keypair(&address.to_string())
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;

        let storage = self
            .storage
            .read()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?;
        storage
            .store_keypair(&address.to_string(), &keypair)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        if self.keystore.is_hd_enabled() {
            if let Ok(Some((mnemonic, _))) = storage.load_hd_mnemonic() {
                let _ = storage.store_hd_mnemonic(&mnemonic, self.keystore.next_hd_index());
            }
        }

        Ok(address.to_string())
    }

    /// Create a `v2` NIST FIPS 205 SLH-DSA-SHAKE-256s Cold Vault address (zero lattice assumptions).
    /// Returns `(bech32m_address, script_pubkey_hex, pubkey_hash_hex)`.
    pub fn create_cold_vault(
        &self,
        label: Option<String>,
        hrp: &str,
    ) -> Result<(String, String, String), WalletManagerError> {
        use wallet::quantum_wallet::KeyScheme;

        if self.keystore.is_locked() {
            return Err(WalletManagerError::WalletLocked);
        }

        let keypair = if self.keystore.is_hd_enabled() {
            let addr = self
                .keystore
                .derive_next_address_for_hrp(KeyScheme::SlhDsa256sColdVault, label, hrp)
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            self.keystore
                .get_keypair(&addr.to_string())
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?
        } else {
            let kp = wallet::quantum_wallet::KeyPair::generate_with_scheme(
                KeyScheme::SlhDsa256sColdVault,
                label,
            )
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            self.keystore
                .load_keypair(kp.address.to_string(), kp.clone())
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            kp
        };

        let desc = supernova_core::types::witness_program::OutputDescriptor::p2pq_slhdsa_cold_vault(
            &keypair.public_key,
        )
        .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        let bech32m = desc
            .to_bech32m(hrp)
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        let script_hex = hex::encode(desc.to_script_pubkey());
        let pkh_hex = hex::encode(keypair.address.pubkey_hash());

        let storage = self
            .storage
            .read()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?;
        storage
            .store_keypair(&keypair.address.to_string(), &keypair)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        if self.keystore.is_hd_enabled() {
            if let Ok(Some((mnemonic, _))) = storage.load_hd_mnemonic() {
                let _ = storage.store_hd_mnemonic(&mnemonic, self.keystore.next_hd_index());
            }
        }

        Ok((bech32m, script_hex, pkh_hex))
    }

    /// Create a `v3` Timelocked Recovery Vault (`ML-DSA-87` hot key + 0-delay `SLH-DSA-256s` recovery key).
    /// Returns `(vault_address, script_pubkey_hex, hot_address, recovery_address)`.
    pub fn create_recovery_vault(
        &self,
        delay_blocks: u32,
        label: Option<String>,
        hrp: &str,
    ) -> Result<(String, String, String, String), WalletManagerError> {
        use wallet::quantum_wallet::KeyScheme;

        if self.keystore.is_locked() {
            return Err(WalletManagerError::WalletLocked);
        }
        if delay_blocks == 0 {
            return Err(WalletManagerError::TransactionError(
                "delay_blocks must be >= 1 for a v3 Recovery Vault".to_string(),
            ));
        }

        let base_label = label.unwrap_or_else(|| "recovery-vault".to_string());
        let (hot_kp, rec_kp) = if self.keystore.is_hd_enabled() {
            let hot_addr = self
                .keystore
                .derive_next_address_for_hrp(
                    KeyScheme::MlDsa87,
                    Some(format!("{}-hot", base_label)),
                    hrp,
                )
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            let rec_addr = self
                .keystore
                .derive_next_address_for_hrp(
                    KeyScheme::SlhDsa256sColdVault,
                    Some(format!("{}-recovery", base_label)),
                    hrp,
                )
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            (
                self.keystore
                    .get_keypair(&hot_addr.to_string())
                    .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?,
                self.keystore
                    .get_keypair(&rec_addr.to_string())
                    .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?,
            )
        } else {
            let hot = wallet::quantum_wallet::KeyPair::generate_with_scheme(
                KeyScheme::MlDsa87,
                Some(format!("{}-hot", base_label)),
            )
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            let rec = wallet::quantum_wallet::KeyPair::generate_with_scheme(
                KeyScheme::SlhDsa256sColdVault,
                Some(format!("{}-recovery", base_label)),
            )
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            self.keystore
                .load_keypair(hot.address.to_string(), hot.clone())
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            self.keystore
                .load_keypair(rec.address.to_string(), rec.clone())
                .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
            (hot, rec)
        };

        let vault_desc =
            supernova_core::types::witness_program::OutputDescriptor::p2pq_recovery_vault(
                delay_blocks,
                &hot_kp.public_key,
                &rec_kp.public_key,
            )
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        let vault_addr = vault_desc
            .to_bech32m(hrp)
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        let script_hex = hex::encode(vault_desc.to_script_pubkey());

        let storage = self
            .storage
            .read()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?;
        storage
            .store_keypair(&hot_kp.address.to_string(), &hot_kp)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        storage
            .store_keypair(&rec_kp.address.to_string(), &rec_kp)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = storage.store_recovery_vault(&wallet::quantum_wallet::storage::RecoveryVaultRecord {
            vault_address: vault_addr.clone(),
            script_pubkey_hex: script_hex.clone(),
            delay_blocks,
            hot_address: hot_kp.address.to_string(),
            recovery_address: rec_kp.address.to_string(),
            label: base_label,
            created_at: now_unix,
        });
        if self.keystore.is_hd_enabled() {
            if let Ok(Some((mnemonic, _))) = storage.load_hd_mnemonic() {
                let _ = storage.store_hd_mnemonic(&mnemonic, self.keystore.next_hd_index());
            }
        }

        Ok((
            vault_addr,
            script_hex,
            hot_kp.address.to_string(),
            rec_kp.address.to_string(),
        ))
    }
    
    /// Get balance with minimum confirmations
    pub fn get_balance(&self, min_confirmations: u64) -> Result<u64, WalletManagerError> {
        // Get all addresses
        let addresses = self.keystore.list_addresses()
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        
        // Calculate total balance
        self.utxo_index.get_total_balance(&addresses, min_confirmations, false)
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))
    }
    
    /// List unspent outputs (filtering out outpoints locked by active reservations)
    pub fn list_unspent(
        &self,
        min_conf: u64,
        max_conf: u64,
        addresses: Option<Vec<String>>,
    ) -> Result<Vec<Utxo>, WalletManagerError> {
        let mut utxos = self
            .utxo_index
            .list_unspent(min_conf, max_conf, addresses.as_deref())
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;
        if let Ok(journal) = self.reservation_journal.read() {
            utxos.retain(|u| {
                let outpoint = format!("{}:{}", hex::encode(u.txid), u.vout);
                !journal.is_outpoint_locked(&outpoint)
            });
        }
        Ok(utxos)
    }
    
    /// Scan a block for transactions relevant to wallet
    pub fn scan_block(&self, block: &supernova_core::types::block::Block) -> Result<(), WalletManagerError> {
        // Get all wallet addresses
        let addresses = self.keystore.list_addresses()
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        
        if addresses.is_empty() {
            return Ok(()); // No addresses to scan for
        }
        
        let block_height = block.height();
        let block_hash = block.hash();
        
        tracing::debug!("Scanning block {} at height {} for wallet transactions", 
            hex::encode(&block_hash[..8]), block_height);
        
        // Scan all transactions in the block
        for tx in block.transactions() {
            self.scan_transaction(tx, block_height, &addresses)?;
        }
        
        // Update UTXO index height for confirmation calculation
        self.utxo_index.update_height(block_height)
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;
        
        Ok(())
    }
    
    /// Scan a single transaction for wallet-relevant outputs
    fn scan_transaction(
        &self,
        tx: &supernova_core::types::transaction::Transaction,
        block_height: u64,
        wallet_addresses: &[String],
    ) -> Result<(), WalletManagerError> {
        let tx_hash = tx.hash();
        
        // Also match any persisted `v3` Recovery Vault scripts owned by this wallet.
        let owned_vaults: Vec<(String, Vec<u8>)> = self
            .storage
            .read()
            .ok()
            .and_then(|s| s.list_recovery_vaults().ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|v| hex::decode(&v.script_pubkey_hex).ok().map(|spk| (v.vault_address, spk)))
            .collect();

        // Check outputs for any to our addresses or owned v3 Recovery Vaults
        for (vout, output) in tx.outputs().iter().enumerate() {
            let script_pubkey = output.script_pubkey();
            let mut matched_addr: Option<String> = None;

            for wallet_addr in wallet_addresses {
                if let Ok(addr) = wallet::quantum_wallet::Address::from_str(wallet_addr) {
                    if script_pubkey == addr.to_script_pubkey().as_slice()
                        || script_pubkey == addr.pubkey_hash()
                    {
                        matched_addr = Some(wallet_addr.clone());
                        break;
                    }
                }
            }
            if matched_addr.is_none() {
                for (vault_addr, vault_spk) in &owned_vaults {
                    if script_pubkey == vault_spk.as_slice() {
                        matched_addr = Some(vault_addr.clone());
                        break;
                    }
                }
            }

            if let Some(owner_addr) = matched_addr {
                let utxo = Utxo {
                    txid: tx_hash,
                    vout: vout as u32,
                    address: owner_addr,
                    value: output.value(),
                    script_pubkey: script_pubkey.to_vec(),
                    block_height,
                    confirmations: 1, // Will be updated
                    spendable: true,
                    solvable: true,
                    label: None,
                    is_coinbase: tx.is_coinbase(),
                };

                self.utxo_index
                    .add_utxo(utxo.clone())
                    .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;

                self.storage
                    .read()
                    .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?
                    .store_utxo(&utxo)
                    .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;

                tracing::info!(
                    "Found wallet UTXO: {} SNV at {}:{}",
                    utxo.value as f64 / 100_000_000.0,
                    hex::encode(&tx_hash[..8]),
                    vout
                );
            }
        }
        
        // Check inputs to mark spent UTXOs and settle reservation journal entries
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for input in tx.inputs() {
            let prev_txid = input.prev_tx_hash();
            let prev_vout = input.prev_output_index();
            let outpoint = format!("{}:{}", hex::encode(prev_txid), prev_vout);

            if !self.utxo_index.is_spent(&prev_txid, prev_vout) {
                if let Ok(_utxo) = self.utxo_index.get_utxo(&prev_txid, prev_vout) {
                    self.utxo_index
                        .mark_spent(&prev_txid, prev_vout)
                        .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;
                    tracing::info!("UTXO spent: {}:{}", hex::encode(&prev_txid[..8]), prev_vout);
                }
            }
            if let Ok(mut journal) = self.reservation_journal.write() {
                let _ = journal.confirm_spent_by_outpoint(&outpoint, block_height, now_unix);
            }
            if let Ok(storage_guard) = self.storage.read() {
                let _ = storage_guard.delete_utxo(&prev_txid, prev_vout);
            }
        }
        
        Ok(())
    }
    
    /// Sync wallet with blockchain (full rescan from height 0 to active tip).
    pub fn sync_with_blockchain(&self) -> Result<(), WalletManagerError> {
        let blocks_to_scan: Vec<supernova_core::types::block::Block> = {
            let chain_state = self.chain_state.read().map_err(|_| {
                WalletManagerError::BlockchainError("Chain state lock poisoned".to_string())
            })?;
            let current_height = chain_state.get_height();
            let mut blocks = Vec::with_capacity((current_height as usize).saturating_add(1));
            for h in 0..=current_height {
                if let Ok(blk) = chain_state.get_block_at_height(h) {
                    blocks.push(blk);
                }
            }
            blocks
        };

        for block in &blocks_to_scan {
            self.scan_block(block)?;
        }

        let final_height = blocks_to_scan.last().map(|b| b.height()).unwrap_or(0);
        self.utxo_index
            .update_height(final_height)
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;

        tracing::info!(
            "Wallet full rescan completed across {} blocks (tip height {})",
            blocks_to_scan.len(),
            final_height
        );

        Ok(())
    }
    
    /// Get keystore reference
    pub fn keystore(&self) -> Arc<Keystore> {
        Arc::clone(&self.keystore)
    }
    
    /// Get UTXO index reference
    pub fn utxo_index(&self) -> Arc<UtxoIndex> {
        Arc::clone(&self.utxo_index)
    }
    
    /// Submit transaction to mempool with crash-safe `ReservationJournal` persistence
    /// (`BroadcastRequiresPersistedUncertain`), full consensus authorization verification,
    /// and SegWit `vbytes` fee-rate calculation.
    pub fn submit_transaction_to_mempool(
        &self,
        transaction: Transaction,
    ) -> Result<[u8; 32], WalletManagerError> {
        let txid = transaction.hash();

        // 1. Verify full consensus authorization against authoritative ChainState before
        //    reserving UTXOs or admitting to mempool.
        {
            let chain_state = self.chain_state.read().map_err(|_| {
                WalletManagerError::BlockchainError("Chain state lock poisoned".to_string())
            })?;
            chain_state
                .verify_transaction_authorization(&transaction)
                .map_err(|e| {
                    WalletManagerError::TransactionError(format!(
                        "Authorization verification failed: {}",
                        e
                    ))
                })?;
        }

        // 2. Compute real fee rate per SegWit virtual byte (`vbytes`, matching sendrawtransaction).
        let tx_vbytes = (transaction.vbytes() as u64).max(1);
        let input_total: Option<u64> = transaction.inputs().iter().try_fold(0u64, |acc, inp| {
            let prev = self
                .utxo_index
                .get_utxo(&inp.prev_tx_hash(), inp.prev_output_index())
                .ok()?;
            acc.checked_add(prev.value)
        });
        let output_total: u64 = transaction
            .outputs()
            .iter()
            .fold(0u64, |acc, out| acc.saturating_add(out.value()));
        let fee_rate = match input_total {
            Some(in_sum) if in_sum > output_total => (in_sum - output_total) / tx_vbytes,
            _ => 1,
        }
        .max(1);

        // 3. Persist Reserved -> SubmittedUncertain in ReservationJournal BEFORE
        //    any network broadcast (formal invariant `BroadcastRequiresPersistedUncertain`).
        let txid_hex = hex::encode(txid);
        let outpoints: Vec<String> = transaction
            .inputs()
            .iter()
            .map(|inp| format!("{}:{}", hex::encode(inp.prev_tx_hash()), inp.prev_output_index()))
            .collect();
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        {
            let mut journal = self.reservation_journal.write().map_err(|_| {
                WalletManagerError::StorageError("Reservation journal lock poisoned".to_string())
            })?;
            journal
                .reserve(txid_hex.clone(), outpoints, now_unix)
                .map_err(|e| WalletManagerError::UtxoError(format!("UTXO reservation failed: {}", e)))?;
            journal
                .mark_submitted_uncertain(&txid_hex, txid_hex.clone(), now_unix)
                .map_err(|e| {
                    WalletManagerError::StorageError(format!(
                        "Failed to persist SubmittedUncertain state: {}",
                        e
                    ))
                })?;
        }

        tracing::debug!(
            "Submitting transaction {} ({} vbytes, fee_rate={} novas/vB) to mempool",
            hex::encode(&txid[..8]),
            tx_vbytes,
            fee_rate
        );

        // 4. Submit to mempool; on local rejection before broadcast, safely abandon & release.
        if let Err(e) = self.mempool.add_transaction(transaction.clone(), fee_rate) {
            if let Ok(mut journal) = self.reservation_journal.write() {
                let _ = journal.abandon(&txid_hex, now_unix);
                let _ = journal.release_abandoned_tombstone(&txid_hex);
            }
            return Err(WalletManagerError::TransactionError(format!(
                "Mempool rejected: {}",
                e
            )));
        }

        tracing::info!("Transaction {} accepted to mempool", hex::encode(&txid[..8]));

        // 5. Broadcast transaction to P2P network (journal is already durably persisted!)
        tracing::debug!("Broadcasting transaction {} to network", hex::encode(&txid[..8]));
        self.network.broadcast_transaction(&transaction);
        tracing::info!("Transaction {} broadcast to network", hex::encode(&txid[..8]));

        // Store transaction in wallet history
        self.storage
            .read()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?
            .store_transaction(&txid, &transaction)
            .ok();

        // Mark input UTXOs as spent in memory and remove from disk storage
        for input in transaction.inputs() {
            let prev_txid = input.prev_tx_hash();
            let prev_vout = input.prev_output_index();

            if let Err(e) = self.utxo_index.mark_spent(&prev_txid, prev_vout) {
                tracing::warn!("Failed to mark UTXO as spent: {}", e);
            }
            if let Ok(storage_guard) = self.storage.read() {
                let _ = storage_guard.delete_utxo(&prev_txid, prev_vout);
            }
        }

        Ok(txid)
    }
    
    /// Get transaction by txid (from wallet history or blockchain)
    pub fn get_transaction(&self, txid: &[u8; 32]) -> Result<Option<Transaction>, WalletManagerError> {
        // First check wallet storage
        if let Ok(tx) = self.storage.read()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?
            .load_transaction(txid)
        {
            return Ok(Some(tx));
        }

        // Then check blockchain database
        match self.db.get_transaction(txid) {
            Ok(Some(tx)) => return Ok(Some(tx)),
            Ok(None) => { /* Transaction not in blockchain, continue checking */ }
            Err(e) => {
                // Log but don't fail - might still be in mempool
                tracing::debug!("Error looking up transaction in blockchain: {}", e);
            }
        }

        // Check mempool as last resort
        if let Some(tx) = self.mempool.get_transaction(txid) {
            return Ok(Some(tx));
        }

        Ok(None)
    }
    
    /// Add test UTXO for testing (testnet only - DO NOT USE IN PRODUCTION)
    #[cfg(feature = "testnet")]
    pub fn add_test_utxo(
        &self,
        address: &str,
        amount: u64,
        txid: [u8; 32],
        vout: u32,
    ) -> Result<(), WalletManagerError> {
        // Verify address is in wallet
        if !self.keystore.has_address(address) {
            return Err(WalletManagerError::KeystoreError(
                format!("Address {} not in wallet", address)
            ));
        }
        
        let utxo = Utxo {
            txid,
            vout,
            address: address.to_string(),
            value: amount,
            script_pubkey: vec![], // Will be filled by transaction builder
            block_height: 100, // Fake block height for testing
            confirmations: 10, // Enough confirmations for spending
            spendable: true,
            solvable: true,
            is_coinbase: false,
            label: Some("test_utxo".to_string()),
        };
        
        // Add to UTXO index
        self.utxo_index.add_utxo(utxo.clone())
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;
        
        // Save to storage
        self.storage.read()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?
            .store_utxo(&utxo)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        
        tracing::info!("Added test UTXO: {} SNV to address {}", 
            amount as f64 / 100_000_000.0, address);
        
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    
    // Tests would go here but require full blockchain context
}

