//! Atomic UTXO Set Implementation for Supernova
//!
//! This module provides thread-safe, atomic UTXO operations to prevent
//! double-spending and ensure consistency in concurrent environments.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use supernova_core::types::transaction::Transaction;
use serde::{Deserialize, Serialize};
use tracing::{info, debug, warn};
use dashmap::DashMap;
use parking_lot::Mutex as ParkingLotMutex;

use crate::storage::StorageError;

/// Maximum size of a single WAL entry (16MB). Guards against a corrupted or
/// maliciously modified length prefix triggering an oversized allocation
/// during crash-recovery replay before the entry has been structurally
/// validated (bincode's default `deserialize_from` has no size cap and would
/// otherwise eagerly allocate `Vec`s sized directly from untrusted bytes).
const MAX_WAL_ENTRY_SIZE: usize = 16 * 1024 * 1024;

/// Represents an unspent transaction output
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnspentOutput {
    /// Transaction ID
    pub txid: [u8; 32],
    /// Output index
    pub vout: u32,
    /// Output value
    pub value: u64,
    /// Output script
    pub script_pubkey: Vec<u8>,
    /// Block height where this UTXO was created
    pub height: u64,
    /// Whether this output is coinbase
    pub is_coinbase: bool,
}

/// Represents a reference to a transaction output
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutPoint {
    /// Transaction ID
    pub txid: [u8; 32],
    /// Output index
    pub vout: u32,
}

impl OutPoint {
    /// Create a new outpoint
    pub fn new(txid: [u8; 32], vout: u32) -> Self {
        Self { txid, vout }
    }
}

impl Ord for OutPoint {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // First compare by txid, then by vout for total ordering
        match self.txid.cmp(&other.txid) {
            std::cmp::Ordering::Equal => self.vout.cmp(&other.vout),
            other => other,
        }
    }
}

impl PartialOrd for OutPoint {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// UTXO Lock Manager - SECURITY FIX (P0-002)
/// 
/// Prevents double-spending by ensuring exclusive access to UTXOs during validation.
/// Uses DashMap for lock-free, atomic UTXO locking without complex lifetime management.
/// 
/// The presence of an entry in the DashMap indicates a UTXO is locked.
/// This approach provides strong atomicity guarantees while remaining simple and safe.
pub struct UtxoLockManager {
    /// Locked UTXOs - if present in map, UTXO is locked
    /// Using DashMap for lock-free concurrent access
    locked_utxos: Arc<DashMap<OutPoint, ()>>,
}

impl UtxoLockManager {
    /// Create a new UTXO lock manager
    pub fn new() -> Self {
        Self {
            locked_utxos: Arc::new(DashMap::new()),
        }
    }

    /// Try to acquire exclusive locks on a set of UTXOs atomically
    /// 
    /// SECURITY: Locks are acquired in sorted order to prevent deadlocks.
    /// Uses atomic DashMap operations for lock-free concurrent access.
    /// Returns a guard that automatically releases locks when dropped.
    ///
    /// # Arguments
    /// * `outpoints` - UTXOs to lock
    ///
    /// # Returns
    /// * `Ok(UtxoLockGuard)` - Guard holding all locks
    /// * `Err(StorageError)` - If any UTXO is already locked
    ///
    /// # Algorithm
    /// 1. Sort outpoints to ensure consistent lock ordering (prevents deadlocks)
    /// 2. Try to insert all outpoints into DashMap atomically
    /// 3. If any insertion fails, rollback all and return error
    /// 4. Return guard that will remove all entries on drop
    pub fn try_acquire_locks(
        &self,
        outpoints: &[OutPoint],
    ) -> Result<UtxoLockGuard, StorageError> {
        if outpoints.is_empty() {
            return Ok(UtxoLockGuard::empty());
        }

        // CRITICAL: Sort to prevent deadlocks
        // Example: Thread A wants [UTXO2, UTXO1], Thread B wants [UTXO1, UTXO2]
        // Without sorting: A locks UTXO2, B locks UTXO1, both wait for each other = DEADLOCK
        // With sorting: Both try UTXO1 first - one succeeds, one fails = NO DEADLOCK
        let mut sorted = outpoints.to_vec();
        sorted.sort();
        sorted.dedup(); // Remove duplicates to avoid locking same UTXO twice

        // Try to lock all UTXOs atomically
        let mut acquired = Vec::new();
        
        for outpoint in &sorted {
            // Atomic insert - if entry already exists, UTXO is locked
            if self.locked_utxos.insert(*outpoint, ()).is_some() {
                // Already locked by another thread - rollback all acquired locks
                for already_locked in &acquired {
                    self.locked_utxos.remove(already_locked);
                }

                debug!(
                    "UTXO lock conflict: {:02x}{:02x}...:{} already locked by another transaction",
                    outpoint.txid[0],
                    outpoint.txid[1],
                    outpoint.vout
                );

                return Err(StorageError::UtxoLocked(format!(
                    "UTXO already locked: {:02x}{:02x}...:{}", 
                    outpoint.txid[0],
                    outpoint.txid[1],
                    outpoint.vout
                )));
            }

            acquired.push(*outpoint);
        }

        debug!("Successfully acquired {} UTXO locks atomically", acquired.len());

        Ok(UtxoLockGuard::new(
            Arc::clone(&self.locked_utxos),
            acquired,
        ))
    }
}

/// RAII guard for UTXO locks
/// 
/// Automatically releases locked UTXOs when dropped.
/// Uses DashMap for lock-free concurrent access without complex lifetimes.
pub struct UtxoLockGuard {
    /// Reference to the DashMap tracking locked UTXOs
    locked_map: Arc<DashMap<OutPoint, ()>>,
    /// Outpoints locked by this guard
    outpoints: Vec<OutPoint>,
}

impl UtxoLockGuard {
    fn empty() -> Self {
        Self {
            locked_map: Arc::new(DashMap::new()),
            outpoints: Vec::new(),
        }
    }

    fn new(
        locked_map: Arc<DashMap<OutPoint, ()>>,
        outpoints: Vec<OutPoint>,
    ) -> Self {
        Self {
            locked_map,
            outpoints,
        }
    }
}

impl Drop for UtxoLockGuard {
    fn drop(&mut self) {
        // Release all locked UTXOs
        for outpoint in &self.outpoints {
            self.locked_map.remove(outpoint);
        }
        debug!("Released {} UTXO locks", self.outpoints.len());
    }
}

/// Atomic transaction for UTXO operations
#[derive(Serialize, Deserialize)]
pub struct UtxoTransaction {
    /// Outputs to be spent (removed)
    pub inputs: Vec<OutPoint>,
    /// New outputs to be created
    pub outputs: Vec<(OutPoint, UnspentOutput)>,
}

/// Thread-safe, atomic UTXO set implementation
pub struct AtomicUtxoSet {
    /// In-memory UTXO index protected by RwLock for concurrent reads
    utxos: Arc<RwLock<HashMap<OutPoint, UnspentOutput>>>,
    /// Transaction lock to ensure atomic operations
    tx_lock: Arc<Mutex<()>>,
    /// Spent outputs tracking to prevent double-spending
    spent_outputs: Arc<RwLock<HashSet<OutPoint>>>,
    /// Pending transactions that haven't been committed
    pending_txs: Arc<Mutex<HashMap<[u8; 32], UtxoTransaction>>>,
    /// Database file path
    db_path: PathBuf,
    /// Write-ahead log for crash recovery
    wal_path: PathBuf,
    /// UTXO lock manager to prevent double-spending (SECURITY FIX P0-002)
    lock_manager: UtxoLockManager,
}

impl AtomicUtxoSet {
    /// Create a new atomic UTXO set
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        let db_path = path.as_ref().to_path_buf();
        let wal_path = db_path.with_extension("wal");

        // Create parent directory if it doesn't exist
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let utxo_set = Self {
            utxos: Arc::new(RwLock::new(HashMap::new())),
            tx_lock: Arc::new(Mutex::new(())),
            spent_outputs: Arc::new(RwLock::new(HashSet::new())),
            pending_txs: Arc::new(Mutex::new(HashMap::new())),
            db_path,
            wal_path,
            lock_manager: UtxoLockManager::new(),
        };

        // Load existing UTXO set if present
        utxo_set.load()?;

        Ok(utxo_set)
    }

    /// Load UTXO set from disk (snapshot first, then WAL replay on top — SM-NODE-11)
    fn load(&self) -> Result<(), StorageError> {
        // First, load the persisted base snapshot from disk
        if self.db_path.exists() {
            let mut file = File::open(&self.db_path)?;
            let mut contents = Vec::new();
            file.read_to_end(&mut contents)?;

            if !contents.is_empty() {
                let loaded_utxos: HashMap<OutPoint, UnspentOutput> =
                    bincode::deserialize(&contents)?;

                let mut utxos = self.utxos.write().map_err(|e| {
                    StorageError::LockPoisoned(format!("UTXO lock poisoned: {}", e))
                })?;
                *utxos = loaded_utxos;

                info!("Loaded {} UTXOs from disk", utxos.len());
            }
        }

        // Then replay any uncommitted WAL entries on top of the loaded snapshot
        // so crash-recovery writes are never overwritten by the base snapshot.
        self.replay_wal()?;

        Ok(())
    }

    /// Replay write-ahead log for crash recovery
    fn replay_wal(&self) -> Result<(), StorageError> {
        if !self.wal_path.exists() {
            return Ok(());
        }

        info!("Replaying WAL for crash recovery");

        let file = File::open(&self.wal_path)?;
        let mut reader = std::io::BufReader::new(file);

        // Read and apply each WAL entry. Entries are length-prefixed (see
        // `write_to_wal`) so a corrupted or tampered WAL cannot present a
        // fabricated Vec length that forces a large/failing allocation
        // before any structural validation of the entry occurs.
        let mut replayed = 0usize;
        loop {
            let mut len_bytes = [0u8; 4];
            match reader.read_exact(&mut len_bytes) {
                Ok(_) => {}
                Err(_) => break, // End of WAL (EOF or truncated prefix)
            }

            let len = u32::from_le_bytes(len_bytes) as usize;
            if len > MAX_WAL_ENTRY_SIZE {
                warn!(
                    "WAL entry size {} exceeds maximum {}, stopping replay",
                    len, MAX_WAL_ENTRY_SIZE
                );
                break;
            }

            let mut buf = vec![0u8; len];
            if reader.read_exact(&mut buf).is_err() {
                break; // Truncated/corrupted trailing entry
            }

            match bincode::deserialize::<UtxoTransaction>(&buf) {
                Ok(tx) => {
                    // Apply the transaction
                    self.apply_transaction_internal(&tx)?;
                    replayed += 1;
                }
                Err(_) => break, // Corrupted entry
            }
        }

        // Persist replayed state into the base snapshot before clearing the WAL
        // so a second crash immediately after recovery never loses replayed entries.
        if replayed > 0 {
            self.write_snapshot_locked()?;
        }

        // Clear WAL after replay
        std::fs::remove_file(&self.wal_path).ok();

        Ok(())
    }

    /// Begin a new UTXO transaction
    pub fn begin_transaction(&self) -> UtxoTransactionBuilder {
        UtxoTransactionBuilder::new(self)
    }

    /// Process a blockchain transaction atomically
    pub fn process_transaction(
        &self,
        tx: &Transaction,
        height: u64,
        is_coinbase: bool,
    ) -> Result<(), StorageError> {
        let txid = tx.hash();

        // Build the UTXO transaction
        let mut utxo_tx = UtxoTransaction {
            inputs: Vec::new(),
            outputs: Vec::new(),
        };

        // Collect inputs to spend (except for coinbase)
        if !is_coinbase {
            for input in tx.inputs() {
                let outpoint = OutPoint::new(input.prev_tx_hash(), input.prev_output_index());
                utxo_tx.inputs.push(outpoint);
            }
        }

        // Collect outputs to create
        for (vout, output) in tx.outputs().iter().enumerate() {
            let outpoint = OutPoint::new(txid, vout as u32);
            let unspent_output = UnspentOutput {
                txid,
                vout: vout as u32,
                value: output.value(),
                script_pubkey: output.script_pubkey().to_vec(),
                height,
                is_coinbase,
            };
            utxo_tx.outputs.push((outpoint, unspent_output));
        }

        // Apply the transaction atomically
        self.apply_transaction(utxo_tx)
    }

    /// Apply a UTXO transaction atomically
    /// 
    /// SECURITY FIX (P0-002): Acquires exclusive locks on all input UTXOs BEFORE validation
    /// to prevent double-spending race conditions. This ensures that between the time we
    /// validate a UTXO exists and the time we spend it, no other thread can spend it.
    ///
    /// # Security Guarantee
    /// The lock manager ensures that for any UTXO X:
    /// - Only ONE transaction can hold a lock on X at any given time
    /// - Locks are acquired in sorted order to prevent deadlocks
    /// - Locks are automatically released on error or completion
    ///
    /// # Arguments
    /// * `tx` - The UTXO transaction to apply
    ///
    /// # Returns
    /// * `Ok(())` - Transaction applied successfully
    /// * `Err(StorageError)` - If validation fails or UTXO is locked
    pub fn apply_transaction(&self, tx: UtxoTransaction) -> Result<(), StorageError> {
        // CRITICAL SECURITY FIX: Acquire locks on all inputs FIRST
        // This prevents the race condition where:
        // 1. Thread A validates UTXO X exists
        // 2. Thread B validates UTXO X exists (race!)
        // 3. Thread A spends UTXO X
        // 4. Thread B spends UTXO X again (double-spend!)
        //
        // With locks: Thread B's lock acquisition fails because A holds the lock
        let _utxo_locks = self.lock_manager.try_acquire_locks(&tx.inputs)?;

        // Now that we hold exclusive locks, proceed with transaction processing
        
        // Acquire global transaction lock for atomicity
        let _tx_guard = self
            .tx_lock
            .lock()
            .map_err(|e| StorageError::LockPoisoned(format!("Transaction lock poisoned: {}", e)))?;

        // Validate all inputs exist and aren't already spent BEFORE writing to WAL.
        // With locks held, we have exclusive access - no other thread can modify these UTXOs.
        {
            let utxos = self.utxos.read().map_err(|e| {
                StorageError::LockPoisoned(format!("UTXO read lock poisoned: {}", e))
            })?;
            let spent = self.spent_outputs.read().map_err(|e| {
                StorageError::LockPoisoned(format!("Spent outputs read lock poisoned: {}", e))
            })?;

            for input in &tx.inputs {
                // Check if already spent FIRST so double-spend attempts surface
                // the explicit "UTXO already spent" error instead of "UTXO not found".
                if spent.contains(input) {
                    return Err(StorageError::DatabaseError(format!(
                        "UTXO already spent: {:02x}{:02x}...:{}",
                        input.txid[0], input.txid[1], input.vout
                    )));
                }

                // Check if UTXO exists
                if !utxos.contains_key(input) {
                    return Err(StorageError::DatabaseError(format!(
                        "UTXO not found: {:02x}{:02x}...:{}",
                        input.txid[0], input.txid[1], input.vout
                    )));
                }
            }
        }

        // Append validated transaction to WAL for crash recovery.
        // Do NOT clear the WAL here: entries must remain durable until `save()`
        // persists the updated snapshot to disk, otherwise a crash before `save()`
        // would resurrect spent UTXOs.
        self.write_to_wal(&tx)?;

        // Apply the transaction in memory
        self.apply_transaction_internal(&tx)?;

        // Locks automatically released here when _utxo_locks and _tx_guard drop
        debug!(
            "Transaction applied successfully with {} inputs, {} outputs",
            tx.inputs.len(),
            tx.outputs.len()
        );

        Ok(())
    }

    /// Internal method to apply transaction (used by both normal and WAL replay)
    fn apply_transaction_internal(&self, tx: &UtxoTransaction) -> Result<(), StorageError> {
        // Remove spent UTXOs
        {
            let mut utxos = self.utxos.write().map_err(|e| {
                StorageError::LockPoisoned(format!("UTXO write lock poisoned: {}", e))
            })?;
            let mut spent = self.spent_outputs.write().map_err(|e| {
                StorageError::LockPoisoned(format!("Spent outputs write lock poisoned: {}", e))
            })?;

            for input in &tx.inputs {
                utxos.remove(input);
                spent.insert(*input);
            }
        }

        // Add new UTXOs
        {
            let mut utxos = self.utxos.write().map_err(|e| {
                StorageError::LockPoisoned(format!("UTXO write lock poisoned: {}", e))
            })?;

            for (outpoint, output) in &tx.outputs {
                utxos.insert(*outpoint, output.clone());
            }
        }

        Ok(())
    }

    /// Write transaction to WAL
    fn write_to_wal(&self, tx: &UtxoTransaction) -> Result<(), StorageError> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.wal_path)?;

        // Length-prefix each entry so `replay_wal` can bound its allocation
        // before deserializing untrusted bytes (see MAX_WAL_ENTRY_SIZE).
        let serialized = bincode::serialize(tx)?;
        let len = serialized.len() as u32;
        file.write_all(&len.to_le_bytes())?;
        file.write_all(&serialized)?;
        file.sync_all()?;

        Ok(())
    }

    /// Clear WAL after successful transaction
    fn clear_wal(&self) -> Result<(), StorageError> {
        if self.wal_path.exists() {
            std::fs::remove_file(&self.wal_path)?;
        }
        Ok(())
    }

    /// Get a UTXO by outpoint
    pub fn get(&self, outpoint: &OutPoint) -> Option<UnspentOutput> {
        let utxos = self.utxos.read().ok()?;
        utxos.get(outpoint).cloned()
    }

    /// Check if a UTXO exists and is unspent
    pub fn contains(&self, outpoint: &OutPoint) -> bool {
        let utxos = match self.utxos.read() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        let spent = match self.spent_outputs.read() {
            Ok(guard) => guard,
            Err(_) => return false,
        };

        utxos.contains_key(outpoint) && !spent.contains(outpoint)
    }

    /// Get multiple UTXOs atomically
    pub fn get_batch(&self, outpoints: &[OutPoint]) -> Vec<Option<UnspentOutput>> {
        let utxos = match self.utxos.read() {
            Ok(guard) => guard,
            Err(_) => return outpoints.iter().map(|_| None).collect(),
        };

        outpoints
            .iter()
            .map(|outpoint| utxos.get(outpoint).cloned())
            .collect()
    }

    /// Validate that all inputs for a transaction exist
    pub fn validate_inputs(&self, tx: &Transaction) -> Result<bool, StorageError> {
        let utxos = self
            .utxos
            .read()
            .map_err(|e| StorageError::LockPoisoned(format!("UTXO read lock poisoned: {}", e)))?;
        let spent = self.spent_outputs.read().map_err(|e| {
            StorageError::LockPoisoned(format!("Spent outputs read lock poisoned: {}", e))
        })?;

        // Skip validation for coinbase
        if tx.inputs().is_empty() || tx.inputs()[0].prev_output_index() == 0xffffffff {
            return Ok(true);
        }

        for input in tx.inputs() {
            let outpoint = OutPoint::new(input.prev_tx_hash(), input.prev_output_index());

            // Check existence
            if !utxos.contains_key(&outpoint) {
                return Ok(false);
            }

            // Check if spent
            if spent.contains(&outpoint) {
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Persist the current in-memory UTXO snapshot to disk atomically.
    /// Caller must ensure no concurrent `apply_transaction` is mutating `utxos`
    /// (either by holding `tx_lock` or during single-threaded `load()`).
    fn write_snapshot_locked(&self) -> Result<(), StorageError> {
        let utxos = self
            .utxos
            .read()
            .map_err(|e| StorageError::LockPoisoned(format!("UTXO read lock poisoned: {}", e)))?;

        let serialized = bincode::serialize(&*utxos)?;

        // Write to temporary file first
        let temp_path = self.db_path.with_extension("tmp");
        let mut file = File::create(&temp_path)?;
        file.write_all(&serialized)?;
        file.sync_all()?;

        // Atomic rename
        std::fs::rename(&temp_path, &self.db_path)?;

        info!("Saved {} UTXOs to disk", utxos.len());

        Ok(())
    }

    /// Save UTXO set to disk and truncate the WAL once the snapshot is durable.
    pub fn save(&self) -> Result<(), StorageError> {
        let _tx_guard = self
            .tx_lock
            .lock()
            .map_err(|e| StorageError::LockPoisoned(format!("Transaction lock poisoned: {}", e)))?;

        self.write_snapshot_locked()?;
        self.clear_wal()?;

        Ok(())
    }

    /// Get current UTXO count
    pub fn len(&self) -> usize {
        let utxos = match self.utxos.read() {
            Ok(guard) => guard,
            Err(_) => return 0,
        };
        utxos.len()
    }

    /// Get total value of all UTXOs
    pub fn total_value(&self) -> u64 {
        let utxos = match self.utxos.read() {
            Ok(guard) => guard,
            Err(_) => return 0,
        };
        utxos
            .values()
            .map(|utxo| utxo.value)
            .fold(0u64, |acc, val| acc.saturating_add(val))
    }

    /// Clear spent outputs older than a certain height (pruning)
    pub fn prune_spent_outputs(&self, height_limit: u64) -> Result<usize, StorageError> {
        let spent = self.spent_outputs.write().map_err(|e| {
            StorageError::LockPoisoned(format!("Spent outputs write lock poisoned: {}", e))
        })?;
        let initial_size = spent.len();

        // In a real implementation, we'd track the spend height
        // For now, we can't prune without that information
        // This is a placeholder for the interface

        Ok(0)
    }
}

/// Builder for atomic UTXO transactions
pub struct UtxoTransactionBuilder<'a> {
    utxo_set: &'a AtomicUtxoSet,
    inputs: Vec<OutPoint>,
    outputs: Vec<(OutPoint, UnspentOutput)>,
}

impl<'a> UtxoTransactionBuilder<'a> {
    fn new(utxo_set: &'a AtomicUtxoSet) -> Self {
        Self {
            utxo_set,
            inputs: Vec::new(),
            outputs: Vec::new(),
        }
    }

    /// Add an input to spend
    pub fn spend(mut self, outpoint: OutPoint) -> Self {
        self.inputs.push(outpoint);
        self
    }

    /// Add an output to create
    pub fn create(mut self, outpoint: OutPoint, output: UnspentOutput) -> Self {
        self.outputs.push((outpoint, output));
        self
    }

    /// Apply the transaction
    pub fn apply(self) -> Result<(), StorageError> {
        let tx = UtxoTransaction {
            inputs: self.inputs,
            outputs: self.outputs,
        };

        self.utxo_set.apply_transaction(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;
    use tempfile::tempdir;

    fn create_test_utxo(txid: [u8; 32], vout: u32, value: u64) -> (OutPoint, UnspentOutput) {
        let outpoint = OutPoint::new(txid, vout);
        let output = UnspentOutput {
            txid,
            vout,
            value,
            script_pubkey: vec![],
            height: 1,
            is_coinbase: false,
        };
        (outpoint, output)
    }

    #[test]
    fn test_atomic_operations() {
        let temp_dir = tempdir().unwrap();
        let utxo_set = AtomicUtxoSet::new(temp_dir.path().join("utxo.db")).unwrap();

        // Create a UTXO
        let (outpoint1, output1) = create_test_utxo([1; 32], 0, 1000);

        // Add it atomically
        utxo_set
            .begin_transaction()
            .create(outpoint1, output1.clone())
            .apply()
            .unwrap();

        // Verify it exists
        assert!(utxo_set.contains(&outpoint1));
        assert_eq!(utxo_set.get(&outpoint1).unwrap().value, 1000);

        // Try to spend it
        let (outpoint2, output2) = create_test_utxo([2; 32], 0, 900);

        utxo_set
            .begin_transaction()
            .spend(outpoint1)
            .create(outpoint2, output2)
            .apply()
            .unwrap();

        // Verify the first is spent and second exists
        assert!(!utxo_set.contains(&outpoint1));
        assert!(utxo_set.contains(&outpoint2));
        assert_eq!(utxo_set.get(&outpoint2).unwrap().value, 900);
    }

    #[test]
    fn test_double_spend_prevention() {
        let temp_dir = tempdir().unwrap();
        let utxo_set = AtomicUtxoSet::new(temp_dir.path().join("utxo.db")).unwrap();

        // Create a UTXO
        let (outpoint, output) = create_test_utxo([1; 32], 0, 1000);

        utxo_set
            .begin_transaction()
            .create(outpoint, output)
            .apply()
            .unwrap();

        // Spend it once
        let (outpoint2, output2) = create_test_utxo([2; 32], 0, 900);

        utxo_set
            .begin_transaction()
            .spend(outpoint)
            .create(outpoint2, output2)
            .apply()
            .unwrap();

        // Try to spend it again - should fail
        let (outpoint3, output3) = create_test_utxo([3; 32], 0, 900);

        let result = utxo_set
            .begin_transaction()
            .spend(outpoint) // Already spent!
            .create(outpoint3, output3)
            .apply();

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("already spent"));
    }

    #[test]
    fn test_concurrent_access() {
        let temp_dir = tempdir().unwrap();
        let utxo_set = Arc::new(AtomicUtxoSet::new(temp_dir.path().join("utxo.db")).unwrap());

        // Create initial UTXOs
        for i in 0..10 {
            let (outpoint, output) = create_test_utxo([i; 32], 0, 1000);
            utxo_set
                .begin_transaction()
                .create(outpoint, output)
                .apply()
                .unwrap();
        }

        // Spawn multiple threads trying to spend the same UTXOs
        let mut handles = vec![];

        for thread_id in 0..5 {
            let utxo_set_clone = Arc::clone(&utxo_set);

            let handle = thread::spawn(move || {
                let mut successes = 0;

                // Each thread tries to spend UTXOs 0-9
                for i in 0..10 {
                    let input = OutPoint::new([i; 32], 0);
                    let (output_point, output) =
                        create_test_utxo([100 + thread_id; 32], i as u32, 900);

                    let result = utxo_set_clone
                        .begin_transaction()
                        .spend(input)
                        .create(output_point, output)
                        .apply();

                    if result.is_ok() {
                        successes += 1;
                    }
                }

                successes
            });

            handles.push(handle);
        }

        // Collect results
        let mut total_successes = 0;
        for handle in handles {
            total_successes += handle.join().unwrap();
        }

        // Each UTXO can only be spent once
        assert_eq!(total_successes, 10);
    }

    #[test]
    fn test_persistence() {
        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("utxo.db");

        // Create and populate UTXO set
        {
            let utxo_set = AtomicUtxoSet::new(&db_path).unwrap();

            for i in 0..5 {
                let (outpoint, output) = create_test_utxo([i; 32], 0, 1000 * i as u64);
                utxo_set
                    .begin_transaction()
                    .create(outpoint, output)
                    .apply()
                    .unwrap();
            }

            utxo_set.save().unwrap();
        }

        // Load and verify
        {
            let utxo_set = AtomicUtxoSet::new(&db_path).unwrap();

            assert_eq!(utxo_set.len(), 5);

            for i in 0..5 {
                let outpoint = OutPoint::new([i; 32], 0);
                assert!(utxo_set.contains(&outpoint));
                assert_eq!(utxo_set.get(&outpoint).unwrap().value, 1000 * i as u64);
            }
        }
    }

    #[test]
    fn test_crash_recovery() {
        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("utxo.db");
        let wal_path = temp_dir.path().join("utxo.wal");

        // Create initial state
        {
            let utxo_set = AtomicUtxoSet::new(&db_path).unwrap();

            let (outpoint1, output1) = create_test_utxo([1; 32], 0, 1000);
            utxo_set
                .begin_transaction()
                .create(outpoint1, output1)
                .apply()
                .unwrap();

            utxo_set.save().unwrap();
        }

        // Simulate crash during transaction
        {
            let utxo_set = AtomicUtxoSet::new(&db_path).unwrap();

            // Start a transaction
            let tx = UtxoTransaction {
                inputs: vec![OutPoint::new([1; 32], 0)],
                outputs: vec![create_test_utxo([2; 32], 0, 900)],
            };

            // Write to WAL but don't complete
            utxo_set.write_to_wal(&tx).unwrap();

            // Simulate crash (drop without completing)
        }

        // Verify WAL exists
        assert!(wal_path.exists());

        // Recovery on restart
        {
            let utxo_set = AtomicUtxoSet::new(&db_path).unwrap();

            // Should have replayed the WAL
            assert!(!utxo_set.contains(&OutPoint::new([1; 32], 0)));
            assert!(utxo_set.contains(&OutPoint::new([2; 32], 0)));
            assert_eq!(utxo_set.get(&OutPoint::new([2; 32], 0)).unwrap().value, 900);

            // WAL should be cleared
            assert!(!wal_path.exists());
        }
    }

    #[test]
    fn test_replay_wal_rejects_oversized_entry_length() {
        // A WAL file whose length prefix claims a size larger than
        // MAX_WAL_ENTRY_SIZE must not trigger a large allocation attempt;
        // replay should safely stop instead of deserializing untrusted
        // bytes with an unbounded length.
        let temp_dir = tempdir().unwrap();
        let db_path = temp_dir.path().join("utxo.db");
        let wal_path = temp_dir.path().join("utxo.wal");

        // Craft a corrupted WAL: a length prefix far exceeding
        // MAX_WAL_ENTRY_SIZE, followed by a tiny amount of data (nowhere
        // near enough to satisfy the claimed length).
        let bogus_len: u32 = (MAX_WAL_ENTRY_SIZE as u32).saturating_add(1);
        let mut corrupted = Vec::new();
        corrupted.extend_from_slice(&bogus_len.to_le_bytes());
        corrupted.extend_from_slice(&[0xAB, 0xCD, 0xEF]);
        std::fs::write(&wal_path, &corrupted).unwrap();

        // Opening the UTXO set triggers replay_wal() during load(). This
        // must return Ok and must not attempt to allocate/read the bogus
        // length, leaving the UTXO set empty and clearing the bad WAL.
        let utxo_set = AtomicUtxoSet::new(&db_path).unwrap();
        assert_eq!(utxo_set.len(), 0);
        assert!(!wal_path.exists());
    }
}
