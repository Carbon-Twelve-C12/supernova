// Wallet Manager for Node
// Integrates quantum wallet with blockchain state

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use thiserror::Error;
use wallet::quantum_wallet::{
    Keystore, ReservationError, ReservationJournal, ReservationState, Utxo, UtxoError, UtxoIndex, WalletStorage,
};

use crate::config::{NetworkEnvironment, NodeConfig};
use crate::storage::BlockchainDB;
use crate::storage::ChainState;
use crate::mempool::TransactionPool;
use crate::network::NetworkProxy;
use supernova_core::types::block::Block;
use supernova_core::types::transaction::Transaction;

/// Hardcoded fallback passphrase used when the operator hasn't supplied
/// `SUPERNOVA_WALLET_PASSPHRASE` AND the node is running in a non-production
/// environment. Anyone with read access to the keystore on disk can decrypt
/// it with this string — by design, since dev/testnet workflows must boot
/// without prompting for a passphrase. `resolve_wallet_passphrase` refuses
/// to use it on Production environments.
/// Confirmed payments younger than this many blocks are checked again when resending, in case
/// a reorg undid them. Every check is cheap, and no reorg this deep has a benign cause.
const RESEND_DEPTH: u64 = 10_000;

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
///    `[node].environment` is `Testnet` or `Development` and the chain is not
///    mainnet. A loud warning is logged whenever this branch is taken.
/// 3. Refuse with `WalletManagerError::KeystoreError` when running in
///    `Production`, or on mainnet, without the env var set. Earlier revisions of this file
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

    // `environment` and `chain_id` are separate settings: mainnet coins need a real
    // passphrase even if the operator left `environment` at its default.
    let environment = match config.node.chain_id.as_str() {
        "mainnet" | "supernova-mainnet" => NetworkEnvironment::Production,
        _ => config.node.environment.clone(),
    };
    match environment {
        NetworkEnvironment::Production => Err(WalletManagerError::KeystoreError(format!(
            "{} environment variable is required on mainnet and when \
             [node].environment = \"Production\". \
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

/// The address a script pays, and whether it is a v3 vault rather than a plain address.
struct Owner {
    address: String,
    is_vault: bool,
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

        let wallet_dir = wallet_path.display().to_string();

        // Open wallet storage
        let mut storage = WalletStorage::open(wallet_path)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;

        // Unlock storage with the operator-supplied passphrase first so we can
        // rehydrate an existing BIP39 PQ HD seed (or mint one for fresh wallets).
        storage.unlock(passphrase)
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;

        let storage_err = |e: wallet::quantum_wallet::StorageError| {
            WalletManagerError::StorageError(e.to_string())
        };
        let addresses = storage.list_addresses().map_err(storage_err)?;

        // Create and initialise keystore in deterministic BIP39 PQ HD mode for
        // fresh or HD-persisted wallets, preserving legacy keypair-only compatibility.
        let mut keystore = Keystore::new();
        // An unreadable seed is an error, not a reason to continue with random keys: the
        // owner's recovery phrase would not cover the addresses handed out from then on.
        match storage.load_hd_mnemonic().map_err(storage_err)? {
            Some((mnemonic, next_idx)) => {
                let bip39_passphrase = storage.load_hd_bip39_passphrase().map_err(storage_err)?;
                keystore
                    .initialize_from_mnemonic(passphrase, &mnemonic, &bip39_passphrase)
                    .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
                keystore.set_next_hd_index(next_idx);
            }
            None if addresses.is_empty() => {
                let mnemonic = keystore
                    .generate_mnemonic_and_initialize(passphrase)
                    .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
                storage
                    .store_hd_mnemonic(&mnemonic, keystore.next_hd_index())
                    .map_err(storage_err)?;
                tracing::warn!(
                    "Created a new wallet seed. Back it up: stop the node and run \
                     `supernova-wallet --wallet-dir {} show-recovery-phrase`",
                    wallet_dir
                );
            }
            None => {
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
            // Re-add to keystore's in-memory index
            let loaded = storage
                .load_keypair(address)
                .map_err(|e| e.to_string())
                .and_then(|kp| {
                    keystore.load_keypair(address.clone(), kp).map_err(|e| e.to_string())
                });
            match loaded {
                Ok(()) => tracing::debug!("Loaded keypair for address: {}", address),
                Err(e) => tracing::error!("Failed to load keypair for {}: {}", address, e),
            }
        }
        
        let manager = Self {
            storage: Arc::new(RwLock::new(storage)),
            keystore: Arc::new(keystore),
            utxo_index: Arc::new(utxo_index),
            db,
            chain_state,
            mempool,
            network,
            reservation_journal: Arc::new(RwLock::new(reservation_journal)),
        };
        // Read the coins from the chain, not from a copy of our own: a crash between
        // committing a block and scanning it would leave that copy wrong.
        manager.sync_with_blockchain()?;
        Ok(manager)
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
    
    /// Save the next HD index. If this fails the address must not be handed out: after a
    /// restart the same index would be used again.
    fn persist_hd_index(&self, storage: &WalletStorage) -> Result<(), WalletManagerError> {
        if !self.keystore.is_hd_enabled() {
            return Ok(());
        }
        let (mnemonic, _) = storage
            .load_hd_mnemonic()
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?
            .ok_or_else(|| WalletManagerError::StorageError("Wallet seed is missing".to_string()))?;
        storage
            .store_hd_mnemonic(&mnemonic, self.keystore.next_hd_index())
            .and_then(|()| storage.flush())
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))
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
        self.persist_hd_index(&storage)?;

        Ok(address.to_string())
    }

    /// Address for block rewards when the miner names none.
    ///
    /// Miners ask for a template every few seconds. A new address each time would grow the
    /// wallet without limit and leave long runs of unused HD indexes, and restoring from the
    /// recovery phrase stops searching after such a run.
    pub fn mining_address(&self, hrp: &str) -> Result<String, WalletManagerError> {
        const LABEL: &str = "mining_reward";
        let keystore_err = |e: wallet::quantum_wallet::KeystoreError| WalletManagerError::KeystoreError(e.to_string());
        let prefix = format!("{hrp}1");
        for address in self.keystore.list_addresses().map_err(keystore_err)? {
            if address.starts_with(&prefix)
                && self.keystore.get_keypair(&address).map_err(keystore_err)?.label.as_deref()
                    == Some(LABEL)
            {
                return Ok(address);
            }
        }
        self.generate_new_address_for_hrp(Some(LABEL.to_string()), hrp)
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
        self.persist_hd_index(&storage)?;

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
        // Without this record the wallet cannot recognise deposits to the vault.
        storage.store_recovery_vault(&wallet::quantum_wallet::storage::RecoveryVaultRecord {
            vault_address: vault_addr.clone(),
            script_pubkey_hex: script_hex.clone(),
            delay_blocks,
            hot_address: hot_kp.address.to_string(),
            recovery_address: rec_kp.address.to_string(),
            label: base_label,
            created_at: now_unix,
        })
        .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        self.persist_hd_index(&storage)?;

        Ok((
            vault_addr,
            script_hex,
            hot_kp.address.to_string(),
            rec_kp.address.to_string(),
        ))
    }
    
    /// Get balance with minimum confirmations. Excludes coins committed to a payment that
    /// has not confirmed yet, and v3 vaults, which `sendtoaddress` cannot spend.
    pub fn get_balance(&self, min_confirmations: u64) -> Result<u64, WalletManagerError> {
        Ok(self
            .list_unspent(min_confirmations, u64::MAX, None)?
            .iter()
            .filter(|utxo| utxo.solvable)
            .fold(0u64, |total, utxo| total.saturating_add(utxo.value)))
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
        let journal = self.reservation_journal.read().map_err(|_| {
            WalletManagerError::StorageError("Reservation journal lock poisoned".to_string())
        })?;
        utxos.retain(|u| !journal.is_outpoint_locked(&u.outpoint()));
        Ok(utxos)
    }
    
    /// Every script this wallet can receive on.
    fn owned_scripts(&self) -> Result<HashMap<Vec<u8>, Owner>, WalletManagerError> {
        let mut owned = HashMap::new();
        let addresses = self
            .keystore
            .list_addresses()
            .map_err(|e| WalletManagerError::KeystoreError(e.to_string()))?;
        for address in addresses {
            let Ok(parsed) = wallet::quantum_wallet::Address::from_str(&address) else {
                continue;
            };
            // Legacy outputs hold the bare 32-byte key hash.
            for script in [parsed.to_script_pubkey(), parsed.pubkey_hash().to_vec()] {
                owned.insert(script, Owner { address: address.clone(), is_vault: false });
            }
        }
        let vaults = self
            .storage
            .read()
            .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?
            .list_recovery_vaults()
            .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        for vault in vaults {
            if let Ok(script) = hex::decode(&vault.script_pubkey_hex) {
                owned.insert(script, Owner { address: vault.vault_address, is_vault: true });
            }
        }
        Ok(owned)
    }

    /// Scan a block for transactions relevant to wallet
    pub fn scan_block(&self, block: &Block) -> Result<(), WalletManagerError> {
        let owned = self.owned_scripts()?;
        if owned.is_empty() {
            return Ok(()); // No addresses to scan for
        }
        let block_height = block.height();
        // A reorg may have replaced the block since. Its payments then never happened, and
        // recording them as confirmed could not be undone.
        let canonical = self
            .db
            .get_block_hash_by_height(block_height)
            .map_err(|e| WalletManagerError::BlockchainError(e.to_string()))?;
        if canonical != Some(block.hash()) {
            tracing::debug!("Not scanning block {}: not on the active chain", block_height);
            return Ok(());
        }
        for tx in block.transactions() {
            self.scan_transaction(tx, block_height, &owned)?;
        }
        // Update UTXO index height for confirmation calculation
        self.utxo_index
            .update_height(block_height)
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))
    }
    
    /// Scan a single transaction for wallet-relevant outputs
    fn scan_transaction(
        &self,
        tx: &Transaction,
        block_height: u64,
        owned: &HashMap<Vec<u8>, Owner>,
    ) -> Result<(), WalletManagerError> {
        let txid = tx.hash();
        for (vout, output) in tx.outputs().iter().enumerate() {
            let Some(owner) = owned.get(output.script_pubkey()) else {
                continue;
            };
            let vout = vout as u32;
            // The chain may have moved on since this block connected. Its UTXO set says
            // whether the output still exists.
            let exists = self
                .db
                .get_utxo(&txid, vout)
                .map_err(|e| WalletManagerError::BlockchainError(e.to_string()))?
                .is_some();
            if !exists {
                continue;
            }
            let utxo = Utxo {
                txid,
                vout,
                address: owner.address.clone(),
                value: output.value(),
                script_pubkey: output.script_pubkey().to_vec(),
                block_height,
                confirmations: 1, // Will be updated
                spendable: true,
                solvable: !owner.is_vault,
                label: None,
                is_coinbase: tx.is_coinbase(),
            };
            tracing::info!(
                "Found wallet UTXO: {} SNV at {}:{}",
                utxo.value as f64 / 100_000_000.0,
                hex::encode(&txid[..8]),
                vout
            );
            match self.utxo_index.add_utxo(utxo) {
                Ok(()) | Err(UtxoError::AlreadySpent { .. }) => {}
                Err(e) => return Err(WalletManagerError::UtxoError(e.to_string())),
            }
        }
        
        // Check inputs to mark spent UTXOs and settle reservation journal entries
        for input in tx.inputs() {
            let (prev_txid, prev_vout) = (input.prev_tx_hash(), input.prev_output_index());
            let unspent = self
                .db
                .get_utxo(&prev_txid, prev_vout)
                .map_err(|e| WalletManagerError::BlockchainError(e.to_string()))?
                .is_some();
            if unspent {
                continue;
            }
            if self.utxo_index.get_utxo(&prev_txid, prev_vout).is_ok() {
                self.utxo_index
                    .mark_spent(&prev_txid, prev_vout)
                    .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;
                tracing::info!("UTXO spent: {}:{}", hex::encode(&prev_txid[..8]), prev_vout);
            }
            let outpoint = format!("{}:{}", hex::encode(prev_txid), prev_vout);
            let mut journal = self.reservation_journal.write().map_err(|_| {
                WalletManagerError::StorageError("Reservation journal lock poisoned".to_string())
            })?;
            if journal.is_outpoint_locked(&outpoint) {
                journal
                    .confirm_spent_by_outpoint(&outpoint, block_height, unix_now())
                    .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
            }
        }
        
        Ok(())
    }

    /// Whether any of `blocks`, which have just left the active chain, paid this wallet or
    /// spent one of its coins.
    pub fn is_affected_by(
        &self,
        blocks: impl IntoIterator<Item = Block>,
    ) -> Result<bool, WalletManagerError> {
        let owned = self.owned_scripts()?;
        // The index forgets spent coins when the node restarts, but undoing the spend has put
        // the coin back into the chain's UTXO set.
        let is_owned_coin = |txid: &[u8; 32], vout: u32| -> Result<bool, WalletManagerError> {
            let coin = self
                .db
                .get_utxo(txid, vout)
                .map_err(|e| WalletManagerError::BlockchainError(e.to_string()))?;
            Ok(coin
                .is_some_and(|output| owned.contains_key(output.script_pubkey())))
        };
        for block in blocks {
            for tx in block.transactions() {
                if tx.outputs().iter().any(|o| owned.contains_key(o.script_pubkey())) {
                    return Ok(true);
                }
                for input in tx.inputs() {
                    let (txid, vout) = (input.prev_tx_hash(), input.prev_output_index());
                    if self.utxo_index.is_spent(&txid, vout) || is_owned_coin(&txid, vout)? {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
    
    /// Rebuild the wallet's coins from the chain's UTXO set.
    ///
    /// The UTXO set is the authority on what exists, so this gives the right answer after
    /// a reorg, a crash or a restored seed, without reading any block.
    pub fn sync_with_blockchain(&self) -> Result<(), WalletManagerError> {
        let db_err = |e: crate::storage::StorageError| {
            WalletManagerError::BlockchainError(e.to_string())
        };
        let tip = self
            .chain_state
            .read()
            .map_err(|_| {
                WalletManagerError::BlockchainError("Chain state lock poisoned".to_string())
            })?
            .get_height();
        let owned = self.owned_scripts()?;
        let scripts: Vec<Vec<u8>> = owned.keys().cloned().collect();
        let mut coins = Vec::new();
        for (txid, vout, output, height) in
            self.db.find_utxos_by_scripts(&scripts).map_err(db_err)?
        {
            let Some(owner) = owned.get(output.script_pubkey()) else {
                continue;
            };
            coins.push(Utxo {
                txid,
                vout,
                address: owner.address.clone(),
                value: output.value(),
                script_pubkey: output.script_pubkey().to_vec(),
                block_height: height,
                confirmations: 1, // Will be updated
                spendable: true,
                solvable: !owner.is_vault,
                label: None,
                is_coinbase: self.db.get_coinbase_height(&txid).map_err(db_err)?.is_some(),
            });
        }
        let count = coins.len();
        self.utxo_index
            .replace_all(coins, tip)
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;
        tracing::info!("Wallet has {} UTXO(s) at height {}", count, tip);
        Ok(())
    }

    /// Send payments again that have not confirmed, for instance because nodes dropped
    /// them from full mempools. Their inputs stay reserved, so without this a payment that
    /// was dropped everywhere would lock its coins for good.
    ///
    /// Returns how many were sent.
    pub fn rebroadcast_unconfirmed(&self) -> Result<usize, WalletManagerError> {
        let tip = self
            .chain_state
            .read()
            .map_err(|_| {
                WalletManagerError::BlockchainError("Chain state lock poisoned".to_string())
            })?
            .get_height();
        let pending: Vec<String> = {
            let mut journal = self.reservation_journal.write().map_err(|_| {
                WalletManagerError::StorageError("Reservation journal lock poisoned".to_string())
            })?;
            // The node stopped before sending these, so nobody else has seen them. It only ever
            // abandons payments that it did not send.
            let unsent: Vec<(String, ReservationState)> = journal
                .records()
                .filter(|r| {
                    matches!(
                        r.state,
                        ReservationState::Reserved | ReservationState::AbandonedTombstone
                    )
                })
                .map(|r| (r.reservation_id.clone(), r.state))
                .collect();
            for (id, state) in unsent {
                let journal_err =
                    |e: ReservationError| WalletManagerError::StorageError(e.to_string());
                if state == ReservationState::Reserved {
                    journal.abandon(&id, unix_now()).map_err(journal_err)?;
                }
                journal.release_abandoned_tombstone(&id).map_err(journal_err)?;
            }
            journal
                .records()
                .filter(|r| match r.state {
                    ReservationState::SubmittedUncertain => true,
                    // A reorg can undo a recent confirmation.
                    ReservationState::ConfirmedSpent => r
                        .confirmed_height
                        .is_some_and(|h| h.saturating_add(RESEND_DEPTH) >= tip),
                    _ => false,
                })
                .filter_map(|r| r.txid.clone())
                .collect()
        };

        let mut sent = 0usize;
        for txid in pending {
            let Some(txid) = hex::decode(&txid).ok().and_then(|b| <[u8; 32]>::try_from(b).ok())
            else {
                continue;
            };
            let stored = self
                .storage
                .read()
                .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?
                .load_transaction(&txid);
            let Ok(tx) = stored else {
                tracing::warn!("Cannot resend {}: not in wallet storage", hex::encode(txid));
                continue;
            };
            // Fails if an input does not exist (yet), is already spent or is not mature.
            let fee_rate = {
                let chain = self.chain_state.read().map_err(|_| {
                    WalletManagerError::BlockchainError("Chain state lock poisoned".to_string())
                })?;
                if chain.verify_transaction_authorization(&tx).is_ok() {
                    chain.calculate_transaction_fee_rate(&tx)
                } else {
                    None
                }
            };
            let Some(fee_rate) = fee_rate else { continue };
            if self.mempool.get_transaction(&txid).is_none() {
                if let Err(e) = self.mempool.add_transaction(tx.clone(), fee_rate) {
                    tracing::warn!("Cannot resend {}: {}", hex::encode(txid), e);
                    continue;
                }
            }
            self.network.broadcast_transaction(&tx);
            sent += 1;
        }
        Ok(sent)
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
        //    reserving UTXOs or admitting to mempool, and take the fee rate from there too.
        let fee_rate = {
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
            chain_state
                .calculate_transaction_fee_rate(&transaction)
                .ok_or_else(|| {
                    WalletManagerError::TransactionError(
                        "Inputs are missing or worth less than the outputs".to_string(),
                    )
                })?
        };

        // 2. Keep a copy, so the payment can be sent again if the network drops it.
        //    It must reach the disk before the journal says that the payment was sent.
        {
            let storage = self
                .storage
                .read()
                .map_err(|_| WalletManagerError::StorageError("Lock poisoned".to_string()))?;
            storage
                .store_transaction(&txid, &transaction)
                .and_then(|()| storage.flush())
                .map_err(|e| WalletManagerError::StorageError(e.to_string()))?;
        }

        // 3. Persist Reserved -> SubmittedUncertain in ReservationJournal BEFORE
        //    any network broadcast (formal invariant `BroadcastRequiresPersistedUncertain`).
        let txid_hex = hex::encode(txid);
        let outpoints: Vec<String> = transaction
            .inputs()
            .iter()
            .map(|inp| format!("{}:{}", hex::encode(inp.prev_tx_hash()), inp.prev_output_index()))
            .collect();
        let now_unix = unix_now();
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
            transaction.vbytes(),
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

        // The journal now hides the inputs. They count as spent once a block spends them.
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
        self.utxo_index.add_utxo(utxo)
            .map_err(|e| WalletManagerError::UtxoError(e.to_string()))?;
        
        tracing::info!("Added test UTXO: {} SNV to address {}", 
            amount as f64 / 100_000_000.0, address);
        
        Ok(())
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::mempool_chain_regressions::{mine, Harness, FUNDING};
    use supernova_core::types::transaction::TransactionOutput;
    use supernova_core::consensus::capabilities::NetworkProfile;
    use supernova_core::types::block::Block;
    use wallet::quantum_wallet::{Address, BuilderConfig, KeyScheme, TransactionBuilder};
    use supernova_core::types::witness_program::OutputDescriptor;

    const PASS: &str = "a long enough passphrase";
    const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                          abandon abandon abandon about";

    fn open(h: &Harness, path: &std::path::Path) -> Result<WalletManager, WalletManagerError> {
        let (command_tx, _) = tokio::sync::mpsc::channel(8);
        let (proxy, _, _) =
            NetworkProxy::new(libp2p::PeerId::random(), "test".to_string(), command_tx);
        WalletManager::new(
            path.to_path_buf(),
            PASS,
            Arc::clone(&h.db),
            Arc::clone(&h.chain),
            Arc::clone(&h.mempool),
            Arc::new(proxy),
        )
    }

    /// Hand a block to the node through the path every block takes.
    async fn accept(h: &Harness, wallet: &Arc<RwLock<WalletManager>>, block: &Block) -> bool {
        crate::block_acceptance::accept_block(
            block.clone(),
            crate::block_acceptance::BlockOrigin::Unrequested,
            Arc::clone(&h.chain),
            Arc::clone(&h.mempool),
            Some(Arc::clone(wallet)),
        )
        .await
        .unwrap()
        .is_some()
    }

    fn payment_to(address: &str, value: u64) -> TransactionOutput {
        TransactionOutput::new(value, Address::from_str(address).unwrap().to_script_pubkey())
    }

    fn pay_from(wallet: &WalletManager, value: u64) -> Transaction {
        pay_to(wallet, &wallet.generate_new_address(None).unwrap(), value)
    }

    /// The change goes to `address` too.
    fn pay_to(wallet: &WalletManager, address: &str, value: u64) -> Transaction {
        let to = Address::from_str(address).unwrap();
        let mut builder = TransactionBuilder::new(
            wallet.keystore(),
            NetworkProfile::Regtest,
            BuilderConfig::default(),
        );
        builder.add_output(to.clone(), value).unwrap();
        builder.set_change_address(to);
        builder
            .select_coins(&wallet.list_unspent(1, u64::MAX, None).unwrap())
            .unwrap();
        builder.build_and_sign().unwrap()
    }

    /// A deposit in an orphaned block no longer exists, so it must not be spendable.
    #[tokio::test(flavor = "multi_thread")]
    async fn orphaned_deposit_leaves_the_balance() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let address = wallet.read().unwrap().generate_new_address(None).unwrap();
        let deposit = h.spend(&[1], vec![payment_to(&address, FUNDING / 2)]);

        let genesis = h.genesis.hash();
        let a1 = mine(genesis, 1, 1_750_000_150, 1, vec![deposit]);
        assert!(accept(&h, &wallet, &a1).await);
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), FUNDING / 2);

        let b1 = mine(genesis, 1, 1_750_000_151, 2, vec![]);
        let b2 = mine(b1.hash(), 2, 1_750_000_301, 3, vec![]);
        accept(&h, &wallet, &b1).await;
        assert!(accept(&h, &wallet, &b2).await);
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), 0);
    }

    /// A spend that a reorg undid must give the coin back even if the node was restarted in
    /// between, when the index no longer lists the coin.
    #[tokio::test(flavor = "multi_thread")]
    async fn undone_spend_is_noticed_after_a_restart() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        let stranger = OutputDescriptor::p2pq_mldsa65(&[7; 1952]).unwrap();
        let stranger = stranger.to_bech32m("rnova").unwrap();
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let address = wallet.read().unwrap().generate_new_address(None).unwrap();
        let deposit = h.spend(&[1], vec![payment_to(&address, FUNDING / 2)]);
        let b1 = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![deposit]);
        accept(&h, &wallet, &b1).await;
        let payment = pay_to(&wallet.read().unwrap(), &stranger, FUNDING / 10);
        let b2 = mine(b1.hash(), 2, 1_750_000_300, 2, vec![payment]);
        assert!(accept(&h, &wallet, &b2).await);

        drop(wallet);
        let wallet = open(&h, dir.path()).unwrap();
        assert!(!wallet.is_affected_by([mine(b2.hash(), 3, 1_750_000_450, 3, vec![])].into_iter()).unwrap());
        let c2 = mine(b1.hash(), 2, 1_750_000_301, 4, vec![]);
        let c3 = mine(c2.hash(), 3, 1_750_000_451, 5, vec![]);
        for block in [c2, c3] {
            h.chain.write().unwrap().add_block_checked(&block).await.unwrap();
        }
        assert!(wallet.is_affected_by([b2].into_iter()).unwrap());
    }

    /// Two blocks arriving at once: the wallet may get to the first one only after the second
    /// one has replaced it.
    #[tokio::test(flavor = "multi_thread")]
    async fn replaced_block_is_not_scanned() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let address = wallet.read().unwrap().generate_new_address(None).unwrap();
        let genesis = h.genesis.hash();
        let deposit = h.spend(&[1], vec![payment_to(&address, FUNDING / 2)]);
        let replaced_deposit = mine(genesis, 1, 1_750_000_150, 1, vec![deposit.clone()]);
        let b1 = mine(genesis, 1, 1_750_000_151, 2, vec![]);
        accept(&h, &wallet, &b1).await;
        wallet.read().unwrap().scan_block(&replaced_deposit).unwrap();
        assert_eq!(wallet.read().unwrap().get_balance(0).unwrap(), 0);

        // The same for a spend of a coin that the active chain still has.
        let b2 = mine(b1.hash(), 2, 1_750_000_301, 3, vec![deposit]);
        accept(&h, &wallet, &b2).await;
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), FUNDING / 2);
        let payment = pay_from(&wallet.read().unwrap(), FUNDING / 10);
        let replaced = mine(b2.hash(), 3, 1_750_000_450, 4, vec![payment]);
        wallet.read().unwrap().scan_block(&replaced).unwrap();
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), FUNDING / 2);

        // A payment that is now in a later block keeps the height of that block.
        wallet.read().unwrap().scan_block(&replaced_deposit).unwrap();
        let coins = wallet.read().unwrap().list_unspent(0, u64::MAX, None).unwrap();
        assert_eq!(coins[0].block_height, 2);
    }

    /// The mempool and wallet must see the changes of the chain in order, so the next block
    /// has to wait until they are done with the last one.
    #[tokio::test(flavor = "multi_thread")]
    async fn blocks_are_handled_one_after_the_other() {
        let h = Harness::new(0);
        let dir = tempfile::tempdir().unwrap();
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let b1 = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![]);
        let b2 = mine(b1.hash(), 2, 1_750_000_300, 2, vec![]);
        let tip = || h.chain.read().unwrap().get_best_block_hash();
        let start = |block: &Block| {
            tokio::spawn(crate::block_acceptance::accept_block(
                block.clone(),
                crate::block_acceptance::BlockOrigin::Unrequested,
                Arc::clone(&h.chain),
                Arc::clone(&h.mempool),
                Some(Arc::clone(&wallet)),
            ))
        };

        let busy = wallet.write().unwrap();
        let first = start(&b1);
        while tip() != b1.hash() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let second = start(&b2);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let tip_while_busy = tip();
        drop(busy);
        assert!(first.await.unwrap().unwrap().is_some());
        assert!(second.await.unwrap().unwrap().is_some());
        assert!(tip_while_busy == b1.hash(), "the second block did not wait");
        assert_eq!(tip(), b2.hash());
    }

    /// The sender of a block chooses the `height` field freely; the hash does not cover it.
    #[tokio::test]
    async fn accepted_block_has_its_true_height() {
        let h = Harness::new(0);
        let accept = |block: Block| {
            crate::block_acceptance::accept_block(
                block,
                crate::block_acceptance::BlockOrigin::Unrequested,
                Arc::clone(&h.chain),
                Arc::clone(&h.mempool),
                None,
            )
        };
        let mut block = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![]);
        block.set_height(999);
        let accepted = accept(block.clone()).await.unwrap().unwrap();
        assert_eq!((accepted.hash(), accepted.height()), (block.hash(), 1));
        assert!(accept(block).await.unwrap().is_none(), "duplicate");
        let side = mine(h.genesis.hash(), 1, 1_750_000_151, 2, vec![]);
        assert!(accept(side).await.unwrap().is_none(), "side branch");
    }

    /// `rescanwallet` is the documented repair, and used to fail once anything was spent.
    #[tokio::test(flavor = "multi_thread")]
    async fn rescan_works_after_a_spend() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let address = wallet.read().unwrap().generate_new_address(None).unwrap();
        let deposit = h.spend(&[1], vec![payment_to(&address, FUNDING / 2)]);
        let b1 = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![deposit]);
        accept(&h, &wallet, &b1).await;

        let payment = pay_from(&wallet.read().unwrap(), FUNDING / 10);
        wallet.read().unwrap().submit_transaction_to_mempool(payment.clone()).unwrap();
        let b2 = mine(b1.hash(), 2, 1_750_000_300, 2, vec![payment.clone()]);
        assert!(accept(&h, &wallet, &b2).await);

        let kept: u64 = payment.outputs().iter().map(|o| o.value()).sum();
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), kept);
        wallet.read().unwrap().sync_with_blockchain().unwrap();
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), kept);
    }

    /// Without the BIP39 passphrase the node hands out addresses that the owner's
    /// recovery phrase does not cover.
    #[test]
    fn restored_wallet_keeps_its_bip39_passphrase() {
        let h = Harness::new(0);
        let dir = tempfile::tempdir().unwrap();
        {
            let mut storage = WalletStorage::open(dir.path().to_path_buf()).unwrap();
            storage.unlock(PASS).unwrap();
            storage.store_hd_bip39_passphrase("extra words").unwrap();
            storage.store_hd_mnemonic(PHRASE, 0).unwrap();
        }
        let mut expected = Keystore::new();
        expected.initialize_from_mnemonic(PASS, PHRASE, "extra words").unwrap();
        let expected = expected
            .derive_hd_address_for_hrp(0, KeyScheme::default(), None, "nova")
            .unwrap();
        let wallet = open(&h, dir.path()).unwrap();
        assert_eq!(wallet.generate_new_address(None).unwrap(), expected.to_string());
    }

    /// Falling back to random keys would hand out addresses no backup phrase covers.
    #[test]
    fn unreadable_seed_stops_the_wallet() {
        let h = Harness::new(0);
        let dir = tempfile::tempdir().unwrap();
        drop(open(&h, dir.path()).unwrap());
        let db = sled::open(dir.path()).unwrap();
        db.insert(b"__hd_mnemonic__", b"garbage".as_slice()).unwrap();
        db.flush().unwrap();
        drop(db);
        assert!(open(&h, dir.path()).is_err());
    }

    /// The default passphrase is published in the source, so a mainnet chain must never
    /// use it, whatever `environment` says.
    #[test]
    fn mainnet_chain_id_refuses_the_published_passphrase() {
        let mut config = NodeConfig::default();
        config.node.environment = NetworkEnvironment::Testnet;
        for chain_id in ["mainnet", "supernova-mainnet"] {
            config.node.chain_id = chain_id.to_string();
            assert!(resolve_wallet_passphrase(&config).is_err(), "{chain_id}");
        }
        config.node.chain_id = "supernova-testnet".to_string();
        assert!(resolve_wallet_passphrase(&config).is_ok());
    }

    #[test]
    fn vault_deposits_are_listed_but_not_solvable() {
        let h = Harness::new(0);
        let dir = tempfile::tempdir().unwrap();
        let wallet = open(&h, dir.path()).unwrap();
        let (vault, script, _, _) = wallet.create_recovery_vault(10, None, "rnova").unwrap();
        let output = TransactionOutput::new(FUNDING, hex::decode(script).unwrap());
        h.db.store_utxo(&[9; 32], 0, &bincode::serialize(&output).unwrap()).unwrap();
        let funding = Transaction::new(2, vec![], vec![output], 0);
        h.db.store_utxo(
            &funding.hash(),
            0,
            &bincode::serialize(&funding.outputs()[0]).unwrap(),
        )
        .unwrap();
        let mut block = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![]);
        block.transactions.push(funding);
        h.db.store_block_height_index(1, &block.hash()).unwrap();
        wallet.scan_block(&block).unwrap();
        let listed = wallet.list_unspent(0, u64::MAX, None).unwrap();
        assert!(!listed.is_empty());
        assert!(listed.iter().all(|u| u.address == vault && !u.solvable));
    }

    /// Mempools drop transactions. The coins of a dropped payment stay reserved, so the
    /// wallet has to keep offering it, also after a restart.
    #[tokio::test(flavor = "multi_thread")]
    async fn dropped_payment_is_sent_again() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let address = wallet.read().unwrap().generate_new_address(None).unwrap();
        let deposit = h.spend(&[1], vec![payment_to(&address, FUNDING / 2)]);
        let b1 = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![deposit]);
        accept(&h, &wallet, &b1).await;
        let payment = pay_from(&wallet.read().unwrap(), FUNDING / 10);
        wallet.read().unwrap().submit_transaction_to_mempool(payment.clone()).unwrap();
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), 0);

        h.mempool.clear_all().unwrap();
        drop(wallet);
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), 0, "coins stay reserved");
        assert_eq!(wallet.read().unwrap().rebroadcast_unconfirmed().unwrap(), 1);
        assert!(h.mempool.get_transaction(&payment.hash()).is_some());

        // As after a reorg that moved a spent reward to a later block. Peers and our own
        // mempool would refuse the payment, so sending it would only get us disconnected.
        h.mempool.clear_all().unwrap();
        let coin = payment.inputs()[0].prev_tx_hash();
        h.db.record_coinbase_height(&coin, 50).unwrap();
        assert_eq!(wallet.read().unwrap().rebroadcast_unconfirmed().unwrap(), 0);
        assert!(h.mempool.get_transaction(&payment.hash()).is_none());
        h.db.remove_coinbase_height(&coin).unwrap();

        let b2 = mine(b1.hash(), 2, 1_750_000_300, 2, vec![payment.clone()]);
        assert!(accept(&h, &wallet, &b2).await);
        assert_eq!(wallet.read().unwrap().rebroadcast_unconfirmed().unwrap(), 0);
        let kept: u64 = payment.outputs().iter().map(|o| o.value()).sum();
        assert_eq!(wallet.read().unwrap().get_balance(1).unwrap(), kept);
    }

    /// What the node never sent must not lock coins after a restart, wherever it stopped.
    #[tokio::test(flavor = "multi_thread")]
    async fn coins_of_unsent_payments_are_free_after_a_restart() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        for stop_after_abandon in [false, true] {
            let wallet = open(&h, dir.path()).unwrap();
            {
                let mut journal = wallet.reservation_journal.write().unwrap();
                journal.reserve("id", vec!["coin:0".to_string()], 1).unwrap();
                if stop_after_abandon {
                    journal.mark_submitted_uncertain("id", "id", 2).unwrap();
                    journal.abandon("id", 3).unwrap();
                }
            }
            drop(wallet);
            let wallet = open(&h, dir.path()).unwrap();
            assert_eq!(wallet.rebroadcast_unconfirmed().unwrap(), 0);
            let journal = wallet.reservation_journal.read().unwrap();
            assert!(!journal.is_outpoint_locked("coin:0"), "abandoned: {stop_after_abandon}");
        }
    }

    /// Records what the wallet does with a coin, as a run of `specs/WalletReservationJournal.tla`.
    #[tokio::test(flavor = "multi_thread")]
    async fn payments_take_the_steps_of_the_formal_model() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        let mut wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let address = wallet.read().unwrap().generate_new_address(None).unwrap();
        let deposit = h.spend(&[1], vec![payment_to(&address, FUNDING / 2)]);
        let coin = format!("{}:0", hex::encode(deposit.hash()));
        let b1 = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![deposit]);
        accept(&h, &wallet, &b1).await;

        let state = |wallet: &Arc<RwLock<WalletManager>>, sent: bool| {
            let of = |journal: &ReservationJournal| {
                let record = journal.records().find(|r| r.outpoints.contains(&coin));
                record.map_or("Available".to_string(), |r| format!("{:?}", r.state))
            };
            let on_disk = ReservationJournal::open(dir.path().join("reservation_journal.json")).unwrap();
            let wallet = wallet.read().unwrap();
            let in_memory = of(&wallet.reservation_journal.read().unwrap());
            format!(
                "\"state\":{{\"resState\":\"{in_memory}\",\"diskState\":\"{}\",\
                 \"broadcastSent\":{sent}}}}}",
                of(&on_disk)
            )
        };
        let restart = |wallet: Arc<RwLock<WalletManager>>| {
            drop(wallet);
            Arc::new(RwLock::new(open(&h, dir.path()).unwrap()))
        };
        let mut trace = vec![format!("{{{}", state(&wallet, false))];
        let mut add = |action: &str, state: String| {
            trace.push(format!("{{\"action\":\"{action}\",{state}"));
        };

        // The node stops after the first of the two writes before sending.
        wallet.read().unwrap().reservation_journal.write().unwrap()
            .reserve("id", vec![coin.clone()], 1)
            .unwrap();
        add("ReserveUtxo", state(&wallet, false));
        wallet = restart(wallet);
        add("CrashRestart", state(&wallet, false));
        // Both writes of the release happen in one call.
        wallet.read().unwrap().reservation_journal.write().unwrap().abandon("id", 2).unwrap();
        add("AbandonToTombstone", state(&wallet, false));
        assert_eq!(wallet.read().unwrap().rebroadcast_unconfirmed().unwrap(), 0);
        add("ReleaseTombstone", state(&wallet, false));

        // A payment, sent in one call.
        let payment = pay_from(&wallet.read().unwrap(), FUNDING / 10);
        wallet.read().unwrap().submit_transaction_to_mempool(payment.clone()).unwrap();
        trace.push("{\"action\":\"ReserveUtxo\"}".to_string());
        trace.push("{\"action\":\"PersistUncertain\"}".to_string());
        let mut add = |action: &str, state: String| {
            trace.push(format!("{{\"action\":\"{action}\",{state}"));
        };
        add("BroadcastTx", state(&wallet, h.mempool.get_transaction(&payment.hash()).is_some()));
        wallet = restart(wallet);
        add("CrashRestart", state(&wallet, true));
        assert_eq!(wallet.read().unwrap().rebroadcast_unconfirmed().unwrap(), 1);
        add("BroadcastTx", state(&wallet, true));
        let b2 = mine(b1.hash(), 2, 1_750_000_300, 2, vec![payment]);
        assert!(accept(&h, &wallet, &b2).await);
        add("ConfirmSpent", state(&wallet, true));
        wallet = restart(wallet);
        add("CrashRestart", state(&wallet, true));

        let recorded =
            include_str!("../../specs/traces/WalletReservationJournal.lifecycle.jsonl");
        assert_eq!(trace.join("\n"), recorded.trim_end());
    }

    /// The journal is on disk before a payment is sent. If the machine loses power while the
    /// payment itself is not, its coins stay reserved and nothing can be sent again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sent_payment_is_on_disk_at_once() {
        let h = Harness::new(1);
        let dir = tempfile::tempdir().unwrap();
        let wallet = Arc::new(RwLock::new(open(&h, dir.path()).unwrap()));
        let address = wallet.read().unwrap().generate_new_address(None).unwrap();
        let deposit = h.spend(&[1], vec![payment_to(&address, FUNDING / 2)]);
        let b1 = mine(h.genesis.hash(), 1, 1_750_000_150, 1, vec![deposit]);
        accept(&h, &wallet, &b1).await;
        let payment = pay_from(&wallet.read().unwrap(), FUNDING / 10);
        // Start right after a periodic flush, so that the next one cannot help.
        wallet.read().unwrap().storage.read().unwrap().flush().unwrap();
        wallet.read().unwrap().submit_transaction_to_mempool(payment.clone()).unwrap();

        // What a power cut would leave behind.
        let copy = tempfile::tempdir().unwrap();
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .arg(format!("{}/.", dir.path().display()))
            .arg(copy.path())
            .status()
            .unwrap();
        assert!(copied.success());
        let mut storage = WalletStorage::open(copy.path()).unwrap();
        storage.unlock(PASS).unwrap();
        assert!(storage.load_transaction(&payment.hash()).is_ok());
    }

    /// Polling for templates must neither fill the wallet nor use up HD indexes.
    #[test]
    fn templates_reuse_one_reward_address() {
        let dir = tempfile::tempdir().unwrap();
        let wallet = open(&Harness::new(1), dir.path()).unwrap();
        wallet.generate_new_address_for_hrp(None, "tnova").unwrap();
        let first = wallet.mining_address("tnova").unwrap();
        let before = wallet.keystore().list_addresses().unwrap().len();
        for _ in 0..3 {
            assert_eq!(wallet.mining_address("tnova").unwrap(), first);
        }
        assert_eq!(wallet.keystore().list_addresses().unwrap().len(), before);
        assert!(wallet.mining_address("nova").unwrap().starts_with("nova1"));
    }
}
