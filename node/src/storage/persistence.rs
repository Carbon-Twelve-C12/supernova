use super::database::{create_utxo_key, BlockchainDB, StorageError};
use super::reorg::{
    block_undo_meta_key, block_work_meta_key, coinbase_height_meta_key, utxo_height_meta_key,
    BlockUndoRecord, ReorgChangeSet, SpentUtxoUndo,
};
use supernova_core::consensus::chain_params::ChainParams;
use supernova_core::consensus::chainwork::{self, Work};
use supernova_core::consensus::difficulty_retarget::{self, RetargetParams};
use supernova_core::types::block::{Block, MAX_BLOCK_SIZE, MAX_BLOCK_WEIGHT};
use supernova_core::types::block_subsidy;
use supernova_core::types::transaction::{Transaction, TransactionOutput};
use crate::blockchain::checkpoint::{validate_checkpoint, can_reorganize_below};
use crate::blockchain::invalidation::{InvalidBlockTracker, InvalidBlockTrackerConfig, InvalidationReason};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, error, info, warn};

/// A block that neither extends the tip nor was requested is stored only if its chain has at
/// least the work ours had this many blocks ago. This keeps strangers from filling the disk
/// with cheap branches. It never decides which chain wins: a heavier chain is announced by
/// its headers, and its blocks are then requested.
const UNREQUESTED_FORK_DEPTH: u64 = 100;
/// Retarget boundaries remembered by `period_boundary_timestamps`.
const MAX_CACHED_BOUNDARIES: usize = 64;
/// Reorgs that undo more blocks than this are reported as errors: payments that most people
/// consider final were undone.
const REORG_ALERT_DEPTH: u64 = 6;
/// A reorg writes what it has so far whenever its pending changes reach this size, so its
/// memory use does not depend on its depth.
const REORG_STEP_BYTES: usize = 32 * 1024 * 1024;
/// Metadata key of an unfinished reorg: the hash it leads to, then the hash it started from.
const REORG_JOURNAL_KEY: &[u8] = b"reorg_in_progress";
const FORK_CHOICE_WINDOW: u64 = 10;
const STALE_TIP_THRESHOLD: Duration = Duration::from_secs(3600);
/// Maximum seconds a block's timestamp may lead local time (#2.2). Enforced as a
/// NON-permanent relay/admission rule, mirroring Bitcoin's 2-hour window.
const MAX_FUTURE_BLOCK_TIME: u64 = 2 * 60 * 60;
/// BIP-94 / Consensus Cleanup time-warp margin (seconds) at retarget boundaries.
const TIME_WARP_GRACE_SECS: u64 = 600;

/// In-memory UTXO + metadata overlay layered over `BlockchainDB`.
///
/// Tracks additions (`Some`) AND removals (`None` tombstones) so both intra-block
/// chains and multi-block chain reorganizations validate against the exact evolving
/// UTXO set without writing to disk until the full atomic commit succeeds.
#[derive(Default)]
struct UtxoOverlay {
    utxos: HashMap<([u8; 32], u32), Option<(TransactionOutput, Option<u64>)>>,
    coinbase_heights: HashMap<[u8; 32], Option<u64>>,
}

impl UtxoOverlay {
    fn get_utxo(
        &self,
        db: &BlockchainDB,
        tx_hash: &[u8; 32],
        vout: u32,
    ) -> Result<Option<(TransactionOutput, Option<u64>)>, StorageError> {
        if let Some(entry) = self.utxos.get(&(*tx_hash, vout)) {
            return Ok(entry.clone());
        }
        match db.get_utxo(tx_hash, vout)? {
            Some(out) => {
                let h = db.get_utxo_height(tx_hash, vout)?;
                Ok(Some((out, h)))
            }
            None => Ok(None),
        }
    }

    fn get_coinbase_height(
        &self,
        db: &BlockchainDB,
        tx_hash: &[u8; 32],
    ) -> Result<Option<u64>, StorageError> {
        if let Some(entry) = self.coinbase_heights.get(tx_hash) {
            return Ok(*entry);
        }
        db.get_coinbase_height(tx_hash)
    }

    fn insert_utxo(
        &mut self,
        tx_hash: [u8; 32],
        vout: u32,
        output: TransactionOutput,
        confirm_height: Option<u64>,
    ) {
        self.utxos
            .insert((tx_hash, vout), Some((output, confirm_height)));
    }

    fn remove_utxo(&mut self, tx_hash: [u8; 32], vout: u32) {
        self.utxos.insert((tx_hash, vout), None);
    }

    fn set_coinbase_height(&mut self, tx_hash: [u8; 32], height: u64) {
        self.coinbase_heights.insert(tx_hash, Some(height));
    }

    fn remove_coinbase_height(&mut self, tx_hash: [u8; 32]) {
        self.coinbase_heights.insert(tx_hash, None);
    }
}

// Add the missing BlockNotFound variant to StorageError in persistence.rs
impl From<&'static str> for StorageError {
    fn from(error: &'static str) -> Self {
        StorageError::DatabaseError(error.to_string())
    }
}

/// Hashes of the blocks that left and joined the active chain since the last report.
///
/// Both lists are in application order: `disconnected` runs from the old tip down
/// to the fork point, `connected` from the fork point up to the new tip. Consumers
/// (mempool, wallet) need the whole set, because a reorg activates blocks that
/// were first received as side branches.
#[derive(Clone, Debug, Default)]
pub struct TipChange {
    pub disconnected: Vec<[u8; 32]>,
    pub connected: Vec<[u8; 32]>,
}

/// Changes of a reorg that are not written yet.
#[derive(Default)]
struct ReorgStep {
    overlay: UtxoOverlay,
    changes: ReorgChangeSet,
    /// Approximate memory of the first `measured` changes.
    size: usize,
    measured: usize,
}

impl ReorgStep {
    /// Whether the changes take at least `limit` bytes. Looks only at what was added since the
    /// last call.
    fn is_full(&mut self, limit: usize) -> bool {
        self.size = self.size.saturating_add(self.changes.size_from(self.measured));
        self.measured = self.changes.len();
        self.size >= limit
    }
}

#[derive(Clone)]
pub struct ChainState {
    db: Arc<BlockchainDB>,
    current_height: u64,
    best_block_hash: [u8; 32],
    chain_work: HashMap<[u8; 32], Work>,
    fork_points: HashSet<[u8; 32]>,
    last_reorg_time: SystemTime,
    reorg_count: u64,
    active_forks: HashMap<[u8; 32], ForkInfo>,
    /// First and last timestamps of the retarget period ending at a block, by its hash.
    boundary_timestamps: Arc<std::sync::Mutex<HashMap<[u8; 32], (u64, u64)>>>,
    /// See [`ChainState::acceptance_lock`].
    acceptance: Arc<std::sync::Mutex<()>>,
    last_block_time: SystemTime,
    rejected_reorgs: u64,
    invalid_block_tracker: Arc<InvalidBlockTracker>,
    /// Consensus parameters of the network this chain belongs to.
    params: ChainParams,
    /// Tip that [`ChainState::take_tip_change`] reported last.
    reported_tip: [u8; 32],
    /// Blocks undone by the deepest reorg since the node started.
    max_reorg_depth: u64,
    /// See [`REORG_STEP_BYTES`].
    reorg_step_bytes: usize,
}

#[derive(Debug)]
pub struct ReorganizationEvent {
    pub old_tip: [u8; 32],
    pub new_tip: [u8; 32],
    pub fork_point: [u8; 32],
    pub fork_height: u64,
    pub blocks_disconnected: u64,
    pub blocks_connected: u64,
    pub timestamp: SystemTime,
    pub time_since_last_reorg: Duration,
    pub fork_choice_reason: ForkChoiceReason,
}

/// Information tracked for each active fork
#[derive(Debug, Clone)]
pub struct ForkInfo {
    pub fork_point_hash: [u8; 32],
    pub fork_point_height: u64,
    pub tip_hash: [u8; 32],
    pub tip_height: u64,
    pub chain_work: Work,
    pub blocks_added: u64,
    pub first_seen: SystemTime,
    pub last_updated: SystemTime,
    pub is_active: bool,
}

/// Reason for choosing a particular fork
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForkChoiceReason {
    /// Fork has higher accumulated work (primary decision factor)
    HigherChainWork,
    /// First-seen fork in case of equal chain work
    FirstSeen,
    /// Fork with more blocks in case of equal chain work
    MoreBlocks,
    /// Fork with better connectivity (more peers supporting it)
    BetterConnectivity,
    /// Fork with better transaction efficiency
    BetterTransactionEfficiency,
    /// Fork with better block propagation metrics
    BetterPropagation,
    /// Manual override by operator
    ManualSelection,
}

impl ChainState {
    /// Open chain state with the default (launch-network = testnet) consensus
    /// parameters. Defaulting to the HARD difficulty floor is the consensus-safe
    /// choice: a caller that forgets to pass network params still enforces real
    /// difficulty rather than silently dropping to the easy regtest floor.
    pub fn new(db: Arc<BlockchainDB>) -> Result<Self, StorageError> {
        Self::with_params(db, ChainParams::testnet())
    }

    /// Open chain state for the network that `params` describes. Finishes a reorg that was
    /// interrupted by a crash, so callers never see a half-way tip.
    pub fn with_params(db: Arc<BlockchainDB>, params: ChainParams) -> Result<Self, StorageError> {
        let (current_height, best_block_hash) = Self::read_tip(&db)?;

        // One-time height->hash index backfill (#5 migration). Older databases
        // never populated `block_height_index` (its writer had no callers), so
        // every height-based lookup returned None. If the tip isn't indexed,
        // rebuild the index by walking the best chain. The guard makes normal
        // restarts (already indexed) skip the walk; failure is non-fatal so a
        // corrupt tail block cannot block startup — readers stay degraded until
        // repaired rather than the node refusing to boot.
        if current_height > 0
            && best_block_hash != [0u8; 32]
            && db.get_block_hash_by_height(current_height)?.is_none()
        {
            match db.backfill_height_index(&best_block_hash) {
                Ok(n) => tracing::info!("Backfilled block height index: {} entries", n),
                Err(e) => {
                    tracing::warn!("Height index backfill failed (non-fatal): {:?}", e)
                }
            }
        }

        tracing::debug!(
            "ChainState initialized: height={}, best_hash={}",
            current_height,
            hex::encode(&best_block_hash[..8])
        );

        let mut state = Self {
            db,
            current_height,
            best_block_hash,
            chain_work: HashMap::new(),
            fork_points: HashSet::new(),
            last_reorg_time: SystemTime::now(),
            reorg_count: 0,
            active_forks: HashMap::new(),
            boundary_timestamps: Arc::new(std::sync::Mutex::new(HashMap::new())),
            acceptance: Arc::default(),
            last_block_time: SystemTime::now(),
            rejected_reorgs: 0,
            invalid_block_tracker: Arc::new(InvalidBlockTracker::new(InvalidBlockTrackerConfig::default())),
            params,
            reported_tip: best_block_hash,
            max_reorg_depth: 0,
            reorg_step_bytes: REORG_STEP_BYTES,
        };
        state.resume_reorganization()?;
        state.reported_tip = state.best_block_hash;
        Ok(state)
    }

    /// Height and hash of the tip as stored.
    fn read_tip(db: &BlockchainDB) -> Result<(u64, [u8; 32]), StorageError> {
        // A damaged value must stop the node. Treating it as "height 0" would make it rebuild
        // or fork from the wrong tip.
        let damaged = |key: &str, len: usize| {
            StorageError::DatabaseError(format!(
                "Damaged '{key}' metadata ({len} bytes): the chain tip is unknown. \
                 Restore a backup or resynchronise."
            ))
        };
        // Read height as big-endian bytes (to match how we write it)
        let height = match db.get_metadata(b"height")? {
            Some(bytes) => u64::from_be_bytes(
                bytes[..].try_into().map_err(|_| damaged("height", bytes.len()))?,
            ),
            None => 0,
        };
        let hash = match db.get_metadata(b"best_hash")? {
            Some(bytes) => bytes[..].try_into().map_err(|_| damaged("best_hash", bytes.len()))?,
            None => [0u8; 32],
        };
        Ok((height, hash))
    }

    pub fn get_height(&self) -> u64 {
        self.current_height
    }

    pub fn get_best_block_hash(&self) -> [u8; 32] {
        self.best_block_hash
    }

    /// The per-network consensus parameters this chain enforces (difficulty
    /// floor, retarget interval, block time). The miner and the difficulty gate
    /// both read these so they agree on the required difficulty.
    pub fn retarget_params(&self) -> RetargetParams {
        self.params.retarget
    }

    /// Consensus parameters of the network this chain belongs to.
    pub fn chain_params(&self) -> ChainParams {
        self.params
    }

    /// Get the invalid block tracker
    pub fn invalid_block_tracker(&self) -> Arc<InvalidBlockTracker> {
        self.invalid_block_tracker.clone()
    }

    /// Initialize the chain state with a genesis block atomically across all sled trees.
    pub fn initialize_with_genesis(&mut self, genesis_block: Block) -> Result<(), StorageError> {
        // Check if already initialized (including at height 0 after genesis commit)
        if self.current_height > 0
            || self.best_block_hash != [0u8; 32]
            || self.db.get_metadata(b"genesis_hash")?.is_some()
        {
            return Err(StorageError::DatabaseError(
                "Chain already initialized".to_string(),
            ));
        }

        let genesis_hash = genesis_block.hash();
        tracing::info!("Initializing genesis block {}", hex::encode(&genesis_hash[..8]));

        let genesis_data = bincode::serialize(&genesis_block).map_err(|e| {
            StorageError::DatabaseError(format!("Genesis serialization failed: {}", e))
        })?;

        let mut overlay = UtxoOverlay::default();
        let mut changes = ReorgChangeSet::new();
        changes.put_block(genesis_hash, genesis_data.clone());
        changes.put_meta(b"genesis_hash".to_vec(), genesis_hash.to_vec());
        changes.put_meta(b"height".to_vec(), 0u64.to_be_bytes().to_vec());
        changes.put_meta(b"best_hash".to_vec(), genesis_hash.to_vec());
        let mut zero_work_bytes = [0u8; 32];
        Work::zero().to_big_endian(&mut zero_work_bytes);
        changes.put_meta(block_work_meta_key(&genesis_hash), zero_work_bytes.to_vec());
        self.plan_connect_block(&genesis_block, &mut overlay, &mut changes)?;

        // Commit block, metadata, height index, UTXOs, utxo_h:*, cb_height:*, and blk_work:*
        // in ONE atomic sled multi-tree transaction so a crash can never leave partial genesis.
        self.db.apply_reorg_atomically(&changes)?;
        self.best_block_hash = genesis_hash;
        self.current_height = 0;
        self.chain_work.insert(genesis_hash, Work::zero());
        self.reported_tip = genesis_hash;
        // Refresh bloom filter / cache (idempotent content-addressed write).
        self.db.store_block(&genesis_hash, &genesis_data)?;

        tracing::info!("Genesis block initialized atomically");
        Ok(())
    }

    /// Add a block to the chain
    pub async fn add_block(&mut self, block: &Block) -> Result<(), StorageError> {
        let _ = self.add_block_checked(block).await?;
        Ok(())
    }

    /// Add a block and return `Ok(true)` only if it extended or reorganized the active best chain
    /// (returns `Ok(false)` for duplicates, lower-work forks, or rejected reorgs).
    pub async fn add_block_checked(&mut self, block: &Block) -> Result<bool, StorageError> {
        self.process_block(block.clone()).await
    }

    /// Like [`Self::add_block_checked`], for a block this node asked for because its headers
    /// belong to a chain with more work. Such a block is stored even while its branch is
    /// still behind.
    pub async fn add_requested_block(&mut self, block: &Block) -> Result<bool, StorageError> {
        self.process(block.clone(), true)
    }

    /// Held while a block is added and the mempool and wallet follow, so that they see the
    /// changes of the chain in order. Take it before the lock around the chain state.
    pub(crate) fn acceptance_lock(&self) -> Arc<std::sync::Mutex<()>> {
        Arc::clone(&self.acceptance)
    }

    /// Height of `block` by its parent, or `None` if the parent is unknown.
    pub(crate) fn height_of(&self, block: &Block) -> Option<u64> {
        if self.best_block_hash == block.hash() {
            return Some(self.current_height);
        }
        self.expected_height(block).ok().flatten()
    }

    /// Blocks that left and joined the active chain since the last call. Call it while still
    /// holding the chain write guard, also after a failed `process_block`: the tip may have
    /// moved before the failure.
    pub fn take_tip_change(&mut self) -> Option<TipChange> {
        if self.reported_tip == self.best_block_hash {
            return None;
        }
        match self.tip_change_since(self.reported_tip) {
            Ok(change) => {
                self.reported_tip = self.best_block_hash;
                Some(change)
            }
            Err(e) => {
                // Kept for the next call.
                error!("Cannot determine how the active chain changed: {}", e);
                None
            }
        }
    }

    fn tip_change_since(&self, old_tip: [u8; 32]) -> Result<TipChange, StorageError> {
        let (first_new, disconnected) = if old_tip == [0u8; 32] {
            (0, Vec::new())
        } else {
            let (fork_height, disconnected) = self.branch_off_active_chain(old_tip)?;
            (fork_height.saturating_add(1), disconnected)
        };
        let connected = (first_new..=self.current_height)
            .map(|height| {
                self.db.get_block_hash_by_height(height)?.ok_or_else(|| {
                    StorageError::DatabaseError(format!("height {height} is not indexed"))
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(TipChange { disconnected, connected })
    }

    /// Get a block by hash
    pub fn get_block(&self, hash: &[u8; 32]) -> Option<Block> {
        self.db.get_block(hash).ok().flatten()
    }

    /// Whether a block is stored, without reading its body. A storage error counts as
    /// "no": callers then ask for the block again.
    pub fn has_block(&self, hash: &[u8; 32]) -> bool {
        self.db.has_block(hash).unwrap_or(false)
    }

    /// Header of the active-chain block at `height`, without reading its body.
    pub fn get_header_at_height(
        &self,
        height: u64,
    ) -> Option<supernova_core::types::block::BlockHeader> {
        let hash = self.db.get_block_hash_by_height(height).ok().flatten()?;
        match self.db.get_block_header(&hash) {
            Ok(Some(header)) => Some(header),
            _ => self.get_block(&hash).map(|block| block.header().clone()),
        }
    }

    /// Get the genesis block hash
    pub fn get_genesis_hash(&self) -> [u8; 32] {
        // Fetch the genesis block hash from database or use a cached value
        if let Ok(Some(hash)) = self.db.get_metadata(b"genesis_hash") {
            let mut result = [0u8; 32];
            if hash.len() == 32 {
                result.copy_from_slice(&hash);
                return result;
            }
        }

        // Fallback to zeros if not found
        [0u8; 32]
    }

    /// Get total difficulty of the current chain tip
    pub fn get_total_difficulty(&self) -> u64 {
        if let Ok(Some(difficulty_bytes)) = self.db.get_metadata(b"total_difficulty") {
            if let Ok(difficulty) = bincode::deserialize::<u64>(&difficulty_bytes) {
                return difficulty;
            }
        }

        // Default value if not found
        0
    }

    /// Update total difficulty when adding a new block
    fn update_total_difficulty(&mut self, new_block_difficulty: u64) -> Result<(), StorageError> {
        let current_difficulty = self.get_total_difficulty();
        let new_total = current_difficulty.saturating_add(new_block_difficulty);

        let difficulty_bytes =
            bincode::serialize(&new_total).map_err(StorageError::Serialization)?;

        self.db
            .store_metadata(b"total_difficulty", &difficulty_bytes)?;
        Ok(())
    }

    /// Get the time since the tip last moved
    pub fn time_since_last_block(&self) -> Duration {
        SystemTime::now()
            .duration_since(self.last_block_time)
            .unwrap_or_else(|_| Duration::from_secs(0))
    }

    /// Check if the current tip is considered stale
    pub fn is_tip_stale(&self) -> bool {
        self.time_since_last_block() > STALE_TIP_THRESHOLD
    }

    /// Get number of active forks
    pub fn get_active_fork_count(&self) -> usize {
        self.active_forks.len()
    }

    /// Get stats about rejected reorganizations
    pub fn get_rejected_reorg_count(&self) -> u64 {
        self.rejected_reorgs
    }

    /// Get information about active forks
    pub fn get_active_forks(&self) -> Vec<ForkInfo> {
        self.active_forks.values().cloned().collect()
    }

    /// Get the difficulty target for the next block
    pub fn get_difficulty_target(&self) -> u32 {
        // The difficulty the NEXT block must use, computed with the SAME
        // `required_bits` rule the validator enforces (#2.2) so the node's own
        // miner never produces a block the validator would reject. Falls back to
        // the network floor only if the tip can't be read.
        self.next_required_bits()
            .unwrap_or(self.params.retarget.pow_limit_bits)
    }

    /// The earliest timestamp `validate_block` accepts for the next block on the current tip:
    /// above the median time past and, at a retarget boundary, at most
    /// `TIME_WARP_GRACE_SECS` before the parent.
    pub fn next_block_min_time(&self) -> Result<u64, StorageError> {
        let Some(tip) = self.db.get_block(&self.best_block_hash)? else {
            return Ok(0);
        };
        let mtp = self.median_time_past(&tip)?;
        let next_height = self.current_height.saturating_add(1);
        let activation_floor = if next_height == 1 {
            self.params.mining_activation_timestamp
        } else {
            0
        };
        if self.params.retarget.pow_limit_bits == RetargetParams::regtest().pow_limit_bits {
            return Ok(mtp.max(activation_floor));
        }
        let interval = self.params.retarget.interval;
        let is_boundary =
            self.params.retarget.lwma_window == 0 && interval > 0 && next_height % interval == 0;
        let boundary_min = if is_boundary {
            tip.timestamp().saturating_sub(TIME_WARP_GRACE_SECS)
        } else {
            0
        };
        let period_end_min = if self.params.retarget.lwma_window == 0
            && interval >= 2
            && next_height % interval == interval - 1
        {
            self.period_start_timestamp(&tip, interval)?
        } else {
            0
        };
        Ok(mtp
            .saturating_add(1)
            .max(boundary_min)
            .max(period_end_min)
            .max(activation_floor))
    }

    /// The required `bits` for the block at `current_height + 1`, derived from the
    /// tip (its parent). Shared with `validate_block` via `difficulty_retarget` so
    /// miner and validator cannot diverge.
    fn next_required_bits(&self) -> Result<u32, StorageError> {
        let params = self.params.retarget;
        // No tip yet -> the next block is genesis-level, mined at the floor.
        if self.best_block_hash == [0u8; 32] {
            return Ok(params.pow_limit_bits);
        }
        let tip = self.db.get_block(&self.best_block_hash)?.ok_or_else(|| {
            StorageError::DatabaseError("tip block missing for difficulty target".to_string())
        })?;
        let next_height = self.current_height + 1;
        if params.lwma_window > 0 {
            let window = self.lwma_window_headers(&tip, params.lwma_window)?;
            return Ok(difficulty_retarget::lwma_required_bits(
                next_height,
                &window,
                &params,
            ));
        }
        let boundary_timestamps =
            if next_height > 0 && params.interval > 0 && next_height % params.interval == 0 {
                Some(self.period_boundary_timestamps(&tip, params.interval)?)
            } else {
                None
            };
        Ok(difficulty_retarget::required_bits(
            next_height,
            tip.header().bits(),
            boundary_timestamps,
            &params,
        ))
    }

    /// Get the current network difficulty as a float
    pub fn get_current_difficulty(&self) -> f64 {
        // Convert target bits to difficulty
        let target = self.get_difficulty_target();

        // Bitcoin difficulty calculation
        // The maximum target (difficulty 1) is 0x1d00ffff in compact form
        // This represents: 0x00000000ffff0000000000000000000000000000000000000000000000000000

        // Convert compact bits to actual target value
        let exponent = (target >> 24) & 0xff;
        let mantissa = target & 0x00ffffff;

        if mantissa == 0 || exponent == 0 {
            return 1.0; // Minimum difficulty
        }

        // Calculate actual target value as f64 to avoid overflow
        let current_target: f64 = if exponent <= 3 {
            (mantissa >> (8 * (3 - exponent))) as f64
        } else {
            (mantissa as f64) * 2f64.powi((8 * (exponent - 3)) as i32)
        };

        if current_target == 0.0 {
            return 1.0; // Prevent division by zero
        }

        // Max target for difficulty 1 (0x1d00ffff)
        // This is 0xffff * 2^(8*(0x1d-3)) = 65535 * 2^208
        let max_target: f64 = 65535.0 * 2f64.powi(208);

        // Calculate difficulty
        max_target / current_target
    }

    pub async fn process_block(&mut self, block: Block) -> Result<bool, StorageError> {
        self.process(block, false)
    }

    fn process(&mut self, mut block: Block, requested: bool) -> Result<bool, StorageError> {
        self.resume_reorganization()?;

        // Stamp the authoritative height DERIVED from the parent (#5 height
        // reliability). The wire height is attacker-controlled yet feeds the
        // subsidy cap (`check_block_value`), chain-work accumulation, the
        // persisted tip, and future children's derivation — so consensus must
        // use the derived value, not the claim. Height is excluded from the
        // block hash (`serialize_for_hash`), so stamping changes neither block
        // identity nor proof-of-work. A genuinely orphan block (parent unknown)
        // keeps its claimed height and is rejected downstream when its ancestors
        // cannot be walked.
        if let Some(expected) = self.expected_height(&block)? {
            if block.height() != expected {
                tracing::warn!(
                    "Block {} claimed height {} but its parent implies {}; using the derived height",
                    hex::encode(&block.hash()[..8]),
                    block.height(),
                    expected
                );
            }
            block.set_height(expected);
        }

        let block_hash = block.hash();
        let prev_hash = *block.prev_block_hash();

        // A block we already hold was judged when it arrived. Validating it again could only
        // fail for the wrong reason (its own outputs are now in the UTXO set) and count
        // towards blacklisting it.
        if !self.invalid_block_tracker.is_permanently_invalid(&block_hash)
            && self.has_block(&block_hash)
        {
            debug!("Block already exists in database");
            // It may be the end of a heavier branch that was stored but not activated, for
            // example because the node stopped in between.
            if self.stored_chain_work(&block_hash)? > self.tip_work()? {
                return self.activate(block_hash);
            }
            return Ok(false);
        }

        // A second genesis block can never join this chain.
        let is_other_genesis = prev_hash == [0u8; 32] && self.best_block_hash != [0u8; 32];
        if is_other_genesis
            || (prev_hash != self.best_block_hash && !requested && self.is_cheap_branch(&block)?)
        {
            debug!(
                "Not storing unrequested block {}: its branch has too little work",
                hex::encode(&block_hash[..8])
            );
            return Err(StorageError::UnrequestedFork);
        }

        if !self.validate_block(&block)? {
            tracing::warn!("Block validation failed for block at height {}", block.height());
            return Err(StorageError::InvalidBlock);
        }

        let new_chain_work = self.calculate_chain_work(&block)?;
        tracing::debug!("Calculated chain work: {}", new_chain_work);

        if prev_hash != self.best_block_hash {
            tracing::info!(
                "Block on fork detected: prev={}, best={}",
                hex::encode(prev_hash),
                hex::encode(self.best_block_hash)
            );
            // Stored first, so that a crash during the switch loses nothing.
            self.store_block(&block)?;
            self.update_fork_info(&block)?;

            // The chain with the most work wins, at any depth. With equal work the current
            // tip stays, so nobody can make nodes flip between two chains.
            if new_chain_work > self.tip_work()? {
                return self.activate(block_hash);
            }
            self.fork_points.insert(prev_hash);
        } else {
            // Direct extension of current chain: commit block bytes, UTXO diffs,
            // authoritative UTXO confirmation heights, coinbase maturity metadata,
            // per-block undo record, height index, tip metadata, and total difficulty
            // inside ONE atomic sled transaction so a SIGKILL mid-block can never
            // leave the tip ahead of UTXOs or drop coinbase maturity metadata.
            tracing::debug!("Storing block {} at height {}", hex::encode(&block_hash[..8]), block.height());
            let block_data = bincode::serialize(&block)
                .map_err(|e| StorageError::DatabaseError(format!("Block serialization failed: {}", e)))?;

            let mut overlay = UtxoOverlay::default();
            let mut changes = ReorgChangeSet::new();
            changes.put_block(block_hash, block_data.clone());
            self.plan_connect_block(&block, &mut overlay, &mut changes)?;

            let new_total_difficulty = chainwork::work_to_u64_saturating(new_chain_work);
            changes.put_meta(
                b"total_difficulty".to_vec(),
                bincode::serialize(&new_total_difficulty)?,
            );
            changes.put_meta(b"height".to_vec(), block.height().to_be_bytes().to_vec());
            changes.put_meta(b"best_hash".to_vec(), block_hash.to_vec());
            let mut work_bytes = [0u8; 32];
            new_chain_work.to_big_endian(&mut work_bytes);
            changes.put_meta(block_work_meta_key(&block_hash), work_bytes.to_vec());

            // Atomic commit + flush before touching any in-memory chain tip fields
            if let Err(e) = self.db.apply_reorg_atomically(&changes) {
                // The write may have happened even so, for example if only the flush failed.
                (self.current_height, self.best_block_hash) = Self::read_tip(&self.db)?;
                return Err(e);
            }
            self.chain_work.insert(block_hash, new_chain_work);
            self.current_height = block.height();
            self.best_block_hash = block_hash;
            self.last_block_time = SystemTime::now();
            // Refresh the bloom filter and block cache. The block is the tip on disk already,
            // so this comes after the fields above: it may fail.
            self.db.store_block(&block_hash, &block_data)?;

            tracing::info!("Block added to chain: height={}, hash={}", self.current_height, hex::encode(&block_hash[..8]));

            // Update fork info for direct extension
            self.update_fork_info(&block)?;
            return Ok(true);
        }

        Ok(false)
    }

    /// Whether an unrequested block is on a branch with too little work to be worth storing.
    /// An unknown parent is not judged here: validation reports it as a retryable orphan.
    fn is_cheap_branch(&self, block: &Block) -> Result<bool, StorageError> {
        if !self.has_block(block.prev_block_hash()) {
            return Ok(false);
        }
        let Some(height) = self.current_height.checked_sub(UNREQUESTED_FORK_DEPTH) else {
            return Ok(false);
        };
        let Some(reference) = self.db.get_block_hash_by_height(height)? else {
            return Ok(false);
        };
        Ok(self.calculate_chain_work(block)? < self.stored_chain_work(&reference)?)
    }

    /// Work of the chain that ends in a stored block.
    pub fn stored_chain_work(&self, hash: &[u8; 32]) -> Result<Work, StorageError> {
        match self.load_persisted_chain_work(hash)? {
            Some(work) => Ok(work),
            None => self.calculate_chain_work(&self.stored_block(hash)?),
        }
    }

    /// Work of the active chain.
    pub fn tip_work(&self) -> Result<Work, StorageError> {
        if self.best_block_hash == [0u8; 32] {
            return Ok(Work::zero());
        }
        self.stored_chain_work(&self.best_block_hash)
    }

    fn stored_block(&self, hash: &[u8; 32]) -> Result<Block, StorageError> {
        self.db.get_block(hash)?.ok_or_else(|| {
            StorageError::DatabaseError(format!("Block {} not found", hex::encode(hash)))
        })
    }

    /// The authoritative height a block should have, DERIVED from its parent
    /// rather than trusted from the wire (#5 height reliability): a genesis block
    /// (null prev hash) is height 0; otherwise it is the stored parent's height
    /// plus one. Returns `None` when the parent is unknown (an orphan), since the
    /// height cannot be derived without it.
    ///
    /// The subsidy cap (`check_block_value`) and the retarget schedule depend on the height,
    /// so `process` replaces the claimed one with this value.
    fn expected_height(&self, block: &Block) -> Result<Option<u64>, StorageError> {
        let prev = block.prev_block_hash();
        if *prev == [0u8; 32] {
            return Ok(Some(0)); // genesis
        }
        Ok(self.db.get_block(prev)?.and_then(|p| p.height().checked_add(1)))
    }

    /// Validate a block's difficulty `bits` against what the chain requires
    /// (#2.2). Returns `Ok(false)` to reject a permanently-wrong block (easier
    /// than the floor, or not the required difficulty for its height/parent), and
    /// `Err` when the parent is not yet known (a retryable orphan — do NOT mark it
    /// permanently invalid).
    fn check_block_difficulty(&self, block: &Block) -> Result<bool, StorageError> {
        let params = self.params.retarget;

        // Floor + mineability: reject any target easier than `pow_limit` or zero
        // (over-range bits). This is a cheap pre-filter independent of the parent.
        if !difficulty_retarget::target_within_limit(block.header().bits(), &params) {
            tracing::warn!(
                "Block {} difficulty {:#x} is easier than the pow_limit floor {:#x}",
                hex::encode(&block.hash()[..8]),
                block.header().bits(),
                params.pow_limit_bits
            );
            return Ok(false);
        }

        // Genesis (null parent) has no parent-derived difficulty to enforce.
        let prev_hash = *block.prev_block_hash();
        if prev_hash == [0u8; 32] {
            return Ok(true);
        }

        // The parent must be known to derive the required difficulty. A missing
        // parent is an orphan we cannot yet judge — surface as Err so it is
        // rejected for now but not blacklisted (it may arrive in order later).
        let parent = self.db.get_block(&prev_hash)?.ok_or_else(|| {
            StorageError::DatabaseError(format!(
                "difficulty check: parent {} not yet known",
                hex::encode(&prev_hash[..8])
            ))
        })?;

        // `block.height()` is the trustworthy derived/stamped height.
        let height = block.height();
        let required = if params.lwma_window > 0 {
            let window = self.lwma_window_headers(&parent, params.lwma_window)?;
            difficulty_retarget::lwma_required_bits(height, &window, &params)
        } else {
            let boundary_timestamps =
                if height > 0 && params.interval > 0 && height % params.interval == 0 {
                    Some(self.period_boundary_timestamps(&parent, params.interval)?)
                } else {
                    None
                };
            difficulty_retarget::required_bits(
                height,
                parent.header().bits(),
                boundary_timestamps,
                &params,
            )
        };
        if block.header().bits() != required {
            tracing::warn!(
                "Block {} has bits {:#x} but the chain requires {:#x} at height {}",
                hex::encode(&block.hash()[..8]),
                block.header().bits(),
                required,
                height
            );
            return Ok(false);
        }

        Ok(true)
    }

    /// Gather up to `window + 1` trailing `(timestamp, bits)` pairs ordered
    /// oldest-to-newest along `parent`'s own ancestry (`prev_block_hash`) for
    /// per-block LWMA-1 difficulty calculation (ADR-0012).
    fn lwma_window_headers(
        &self,
        parent: &Block,
        window: u64,
    ) -> Result<Vec<(u64, u32)>, StorageError> {
        let needed = (window as usize).saturating_add(1);
        let mut rev = Vec::with_capacity(needed);
        let mut cursor = parent.clone();
        for _ in 0..needed {
            rev.push((cursor.header().timestamp(), cursor.header().bits()));
            let prev_hash = *cursor.prev_block_hash();
            if prev_hash == [0u8; 32] {
                break;
            }
            cursor = self.db.get_block(&prev_hash)?.ok_or_else(|| {
                StorageError::DatabaseError(format!(
                    "lwma difficulty: ancestor {} is missing",
                    hex::encode(&prev_hash[..8])
                ))
            })?;
        }
        rev.reverse();
        Ok(rev)
    }

    /// Gather the `(first_ts, last_ts)` timestamps of the difficulty period that
    /// closes just before a boundary block whose parent is `parent`, by walking
    /// the parent's OWN ancestry (`prev_block_hash`) — never the canonical height
    /// index. `last_ts` is the parent's timestamp (height `H-1`); `first_ts` is
    /// the timestamp `interval-1` ancestors back (height `H-interval`).
    fn period_boundary_timestamps(
        &self,
        parent: &Block,
        interval: u64,
    ) -> Result<(u64, u64), StorageError> {
        // The walk reads a whole period of blocks, and every template request repeats it
        // while the next block is a boundary block. The result depends only on the parent.
        let parent_hash = parent.hash();
        if let Some(cached) = self
            .boundary_timestamps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&parent_hash)
        {
            return Ok(*cached);
        }
        let last_ts = parent.header().timestamp();
        let mut cursor = parent.clone();
        for _ in 0..interval.saturating_sub(1) {
            let prev_hash = *cursor.prev_block_hash();
            cursor = self.db.get_block(&prev_hash)?.ok_or_else(|| {
                StorageError::DatabaseError(format!(
                    "difficulty retarget: period ancestor {} is missing",
                    hex::encode(&prev_hash[..8])
                ))
            })?;
        }
        let timestamps = (cursor.header().timestamp(), last_ts);
        let mut cache = self
            .boundary_timestamps
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.len() >= MAX_CACHED_BOUNDARIES {
            cache.clear();
        }
        cache.insert(parent_hash, timestamps);
        Ok(timestamps)
    }

    /// Return the timestamp of the first block of the difficulty retarget period whose
    /// final block is the direct child of `parent` (height `H` with `H % interval == interval - 1`).
    /// Walks `interval - 2` steps back from `parent` (height `H - 1`) along `prev_block_hash`.
    fn period_start_timestamp(
        &self,
        parent: &Block,
        interval: u64,
    ) -> Result<u64, StorageError> {
        let mut cursor = parent.clone();
        for _ in 0..interval.saturating_sub(2) {
            let prev_hash = *cursor.prev_block_hash();
            cursor = self.db.get_block(&prev_hash)?.ok_or_else(|| {
                StorageError::DatabaseError(format!(
                    "difficulty retarget: period start ancestor {} is missing",
                    hex::encode(&prev_hash[..8])
                ))
            })?;
        }
        Ok(cursor.header().timestamp())
    }

    /// Median-time-past: the median timestamp of up to the last 11 blocks ending
    /// at `parent` (inclusive), gathered by walking `prev_block_hash` along the
    /// block's OWN chain — never the canonical height index. A block's timestamp
    /// must be at least this value (see `validate_block`). This is Bitcoin's MTP;
    /// we reject timestamps strictly BELOW it, allowing equality so that blocks
    /// sharing a one-second tick are not rejected — the future-time ceiling and
    /// the retarget's 4x timespan clamp are what bound time-warp attacks.
    fn median_time_past(&self, parent: &Block) -> Result<u64, StorageError> {
        let mut timestamps = Vec::with_capacity(11);
        let mut cursor = parent.clone();
        loop {
            timestamps.push(cursor.header().timestamp());
            if timestamps.len() >= 11 {
                break;
            }
            let prev = *cursor.prev_block_hash();
            if prev == [0u8; 32] {
                break; // reached genesis
            }
            match self.db.get_block(&prev)? {
                Some(b) => cursor = b,
                None => break, // ancestor missing; median over what we have
            }
        }
        timestamps.sort_unstable();
        Ok(timestamps[timestamps.len() / 2])
    }

    fn validate_block(&self, block: &Block) -> Result<bool, StorageError> {
        let block_hash = block.hash();

        // Check if block is already marked as invalid
        if self.invalid_block_tracker.is_permanently_invalid(&block_hash) {
            tracing::warn!("Block {} is permanently invalid, rejecting", hex::encode(&block_hash[..8]));
            return Ok(false);
        }

        // Everything below may record the hash as invalid. That record must cost at least the
        // minimum work of a block, or a peer could fill the list for free.
        if !difficulty_retarget::target_within_limit(block.header().bits(), &self.params.retarget)
            || !block.verify_proof_of_work()
        {
            tracing::warn!("Block {} has no valid proof of work", hex::encode(&block_hash[..8]));
            return Ok(false);
        }

        // Check if parent is invalid
        let parent_hash = block.prev_block_hash();
        if self.invalid_block_tracker.is_permanently_invalid(parent_hash) {
            tracing::warn!("Parent block {} is invalid, marking block {} as invalid", 
                hex::encode(&parent_hash[..8]), hex::encode(&block_hash[..8]));
            self.invalid_block_tracker.mark_invalid(
                block_hash,
                InvalidationReason::ParentInvalid,
                Some(*parent_hash),
                Some(block.height()),
            ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
            return Ok(false);
        }

        tracing::debug!(
            "Validating block: height={}, prev_hash={}",
            block.height(),
            hex::encode(block.prev_block_hash())
        );
        
        // Enforce consensus block size ceiling (16 MiB) and SegWit weight ceiling (16M WU)
        let serialized_block_size = bincode::serialized_size(block)
            .map_err(|e| StorageError::DatabaseError(format!("Failed to measure block size: {}", e)))?;
        if block.size() > MAX_BLOCK_SIZE
            || serialized_block_size > MAX_BLOCK_SIZE as u64
            || block.block_weight() > MAX_BLOCK_WEIGHT
        {
            tracing::warn!(
                "Block {} exceeds consensus limits ({} B structural, {} B serialized, {} WU; max {} B / {} WU)",
                hex::encode(&block_hash[..8]),
                block.size(),
                serialized_block_size,
                block.block_weight(),
                MAX_BLOCK_SIZE,
                MAX_BLOCK_WEIGHT
            );
            // Not recorded against the hash: coinbase padding inflates the size
            // without changing the hash, so the honest block may still arrive.
            return Ok(false);
        }

        if !block.validate() {
            tracing::warn!("Block failed basic validation: height={}", block.height());
            // Record the hash as invalid only when the header commits to the body that
            // failed. Otherwise anyone could pair an honest header with a corrupted body
            // and get the honest block, which has the same hash, blacklisted.
            if !(block.verify_proof_of_work()
                && block.verify_merkle_root()
                && block.verify_witness_commitment())
            {
                return Ok(false);
            }
            self.invalid_block_tracker.mark_invalid(
                block_hash,
                InvalidationReason::InvalidStructure("Basic validation failed".to_string()),
                Some(*block.prev_block_hash()),
                Some(block.height()),
            ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
            return Ok(false);
        }

        // Difficulty (#2.2): the block's `bits` must equal the difficulty the
        // chain requires at its (derived, trustworthy) height and must not be
        // easier than the network floor. Required difficulty is derived by
        // PARENT-WALK along the block's OWN ancestry — never the canonical height
        // index, which would use the wrong chain for a fork. Checked early so an
        // easy-bits block never reaches transaction or value validation. A
        // missing parent surfaces as Err (retryable orphan), not a permanent mark.
        if !self.check_block_difficulty(block)? {
            tracing::warn!("Block failed difficulty validation: height={}", block.height());
            self.invalid_block_tracker.mark_invalid(
                block_hash,
                InvalidationReason::InvalidStructure("Difficulty bits not as required".to_string()),
                Some(*block.prev_block_hash()),
                Some(block.height()),
            ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
            return Ok(false);
        }

        // Timestamp (#2.2). Median-time-past is a PERMANENT consensus rule: a
        // block's timestamp must not predate the median of its recent ancestors
        // (walked along its own chain), which bounds backward-dated time-warp.
        // The 2-hour future ceiling is a NON-permanent relay rule: a block dated
        // slightly ahead becomes valid once local clocks catch up, so it is
        // rejected WITHOUT being blacklisted. Genesis has no ancestors to median.
        let ts_prev_hash = *block.prev_block_hash();
        let is_regtest =
            self.params.retarget.pow_limit_bits == RetargetParams::regtest().pow_limit_bits;
        if ts_prev_hash != [0u8; 32] {
            // ADR-0012: Pre-published binary activation gate. When configured,
            // Block 1 cannot carry a timestamp earlier than `mining_activation_timestamp`,
            // eliminating any head start during the 72-hour binary distribution window.
            if block.height() == 1
                && self.params.mining_activation_timestamp > 0
                && block.timestamp() < self.params.mining_activation_timestamp
            {
                tracing::warn!(
                    "Block 1 {} timestamp {} precedes mining activation timestamp {}",
                    hex::encode(&block_hash[..8]),
                    block.timestamp(),
                    self.params.mining_activation_timestamp
                );
                self.invalid_block_tracker
                    .mark_invalid(
                        block_hash,
                        InvalidationReason::InvalidStructure(
                            "Block 1 precedes mining activation timestamp".to_string(),
                        ),
                        Some(ts_prev_hash),
                        Some(block.height()),
                    )
                    .map_err(|e| {
                        StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e))
                    })?;
                return Ok(false);
            }

            if let Some(ts_parent) = self.db.get_block(&ts_prev_hash)? {
                let mtp = self.median_time_past(&ts_parent)?;
                // Strict BIP-113 MTP monotonicity (`timestamp > mtp`) on mainnet/testnet
                // prevents MTP pinning; regtest permits equality for sub-second unit tests.
                let mtp_violated = if is_regtest {
                    block.timestamp() < mtp
                } else {
                    block.timestamp() <= mtp
                };
                if mtp_violated {
                    tracing::warn!(
                        "Block {} timestamp {} violates median-time-past {}",
                        hex::encode(&block_hash[..8]),
                        block.timestamp(),
                        mtp
                    );
                    self.invalid_block_tracker.mark_invalid(
                        block_hash,
                        InvalidationReason::InvalidStructure(
                            "Timestamp violates median-time-past".to_string(),
                        ),
                        Some(ts_prev_hash),
                        Some(block.height()),
                    ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
                    return Ok(false);
                }

                // BIP-94 / Consensus Cleanup time-warp defense (legacy epoch mode).
                if !is_regtest
                    && self.params.retarget.lwma_window == 0
                    && block.height() > 0
                    && self.params.retarget.interval > 0
                    && block.height() % self.params.retarget.interval == 0
                    && block.timestamp() < ts_parent.timestamp().saturating_sub(TIME_WARP_GRACE_SECS)
                {
                    tracing::warn!(
                        "Block {} at retarget boundary {} backdated >{}s behind parent ({} < {})",
                        hex::encode(&block_hash[..8]),
                        block.height(),
                        TIME_WARP_GRACE_SECS,
                        block.timestamp(),
                        ts_parent.timestamp().saturating_sub(TIME_WARP_GRACE_SECS)
                    );
                    self.invalid_block_tracker.mark_invalid(
                        block_hash,
                        InvalidationReason::InvalidStructure(
                            "Time-warp boundary timestamp violation".to_string(),
                        ),
                        Some(ts_prev_hash),
                        Some(block.height()),
                    ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
                    return Ok(false);
                }

                // BIP-54 second retarget time rule (legacy epoch mode).
                if !is_regtest
                    && self.params.retarget.lwma_window == 0
                    && self.params.retarget.interval >= 2
                    && block.height() % self.params.retarget.interval
                        == self.params.retarget.interval - 1
                {
                    let period_start_ts = self.period_start_timestamp(
                        &ts_parent,
                        self.params.retarget.interval,
                    )?;
                    if block.timestamp() < period_start_ts {
                        tracing::warn!(
                            "Block {} at retarget period end {} precedes period start ({} < {})",
                            hex::encode(&block_hash[..8]),
                            block.height(),
                            block.timestamp(),
                            period_start_ts
                        );
                        self.invalid_block_tracker
                            .mark_invalid(
                                block_hash,
                                InvalidationReason::InvalidStructure(
                                    "Retarget period end timestamp precedes period start"
                                        .to_string(),
                                ),
                                Some(ts_prev_hash),
                                Some(block.height()),
                            )
                            .map_err(|e| {
                                StorageError::DatabaseError(format!(
                                    "Failed to mark block invalid: {}",
                                    e
                                ))
                            })?;
                        return Ok(false);
                    }
                }
            }
        }
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if now_secs > 0 && block.timestamp() > now_secs.saturating_add(MAX_FUTURE_BLOCK_TIME) {
            // Relay rule: reject but do NOT mark permanently invalid — the block
            // may become acceptable once this node's clock advances.
            tracing::warn!(
                "Block {} timestamp {} exceeds the 2h future ceiling (now {}); rejecting (retryable)",
                hex::encode(&block_hash[..8]),
                block.timestamp(),
                now_secs
            );
            return Ok(false);
        }

        // Validate against checkpoints
        if let Err(e) = validate_checkpoint(block) {
            tracing::warn!("Checkpoint validation failed: {}", e);
            self.invalid_block_tracker.mark_invalid(
                block_hash,
                InvalidationReason::CheckpointViolation,
                Some(*block.prev_block_hash()),
                Some(block.height()),
            ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
            return Ok(false);
        }

        // BIP-34 (P-10): Every non-genesis block's coinbase MUST commit to its exact
        // consensus height using canonical minimal little-endian push encoding (2..=100 bytes).
        if block.height() > 0 {
            let cb_height = block
                .transactions()
                .first()
                .and_then(supernova_core::types::coinbase::extract_height);
            if cb_height != Some(block.height()) {
                tracing::warn!(
                    "Block {} coinbase height {:?} does not match expected height {} (BIP-34)",
                    hex::encode(&block_hash[..8]),
                    cb_height,
                    block.height()
                );
                self.invalid_block_tracker
                    .mark_invalid(
                        block_hash,
                        InvalidationReason::InvalidStructure(format!(
                            "Coinbase height mismatch (BIP-34): got {:?}, expected {}",
                            cb_height,
                            block.height()
                        )),
                        Some(*block.prev_block_hash()),
                        Some(block.height()),
                    )
                    .map_err(|e| {
                        StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e))
                    })?;
                return Ok(false);
            }
        }

        let mut seen_txids: HashSet<[u8; 32]> =
            HashSet::with_capacity(block.transactions().len());

        for (i, tx) in block.transactions().iter().enumerate() {
            let tx_hash = tx.hash();
            if !seen_txids.insert(tx_hash) {
                tracing::warn!(
                    "Duplicate transaction {} detected in block {}",
                    hex::encode(&tx_hash[..8]),
                    hex::encode(&block_hash[..8])
                );
                self.invalid_block_tracker.mark_invalid(
                    block_hash,
                    InvalidationReason::TransactionValidation(format!(
                        "Duplicate transaction at index {}",
                        i
                    )),
                    Some(*block.prev_block_hash()),
                    Some(block.height()),
                ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
                return Ok(false);
            }

            if !tx.is_coinbase() && !tx.is_final_at(block.height(), block.timestamp()) {
                tracing::warn!(
                    "Non-final transaction {} (lock_time={}) in block {} at height {} / time {}",
                    hex::encode(&tx_hash[..8]),
                    tx.lock_time(),
                    hex::encode(&block_hash[..8]),
                    block.height(),
                    block.timestamp()
                );
                self.invalid_block_tracker.mark_invalid(
                    block_hash,
                    InvalidationReason::TransactionValidation(format!(
                        "Non-final transaction at index {} (lock_time={})",
                        i,
                        tx.lock_time()
                    )),
                    Some(*block.prev_block_hash()),
                    Some(block.height()),
                ).map_err(|e| StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e)))?;
                return Ok(false);
            }
        }

        // Contextual UTXO, authorization, maturity, and subsidy-cap checks depend on the
        // UTXO state of the block's parent chain:
        // - For blocks extending the active tip (or genesis), validate immediately against
        //   the live DB UTXO set.
        // - For side-branch fork blocks (`*prev != best_block_hash`), defer contextual UTXO
        //   validation to `move_tip`, where each block of the branch is validated
        //   sequentially against the exact post-disconnect UTXO overlay. This
        //   prevents BOTH (a) false permanent blacklisting of honest forks sharing mempool txs
        //   and (b) 2-block reorg double-spend / inflation attacks.
        let is_direct_extension =
            *block.prev_block_hash() == self.best_block_hash || *block.prev_block_hash() == [0u8; 32];
        if is_direct_extension {
            let empty_overlay = UtxoOverlay::default();
            if let Err(reason) = self
                .validate_block_context_with_overlay(block, &empty_overlay)?
            {
                self.invalid_block_tracker
                    .mark_invalid(
                        block_hash,
                        reason,
                        Some(*block.prev_block_hash()),
                        Some(block.height()),
                    )
                    .map_err(|e| {
                        StorageError::DatabaseError(format!("Failed to mark block invalid: {}", e))
                    })?;
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Validate all contextual UTXO, BIP-30 coinbase uniqueness, maturity, value conservation,
    /// cryptographic authorization (at `block.height()` with authoritative UTXO confirmation
    /// heights), and coinbase subsidy+fee cap rules against `base_overlay`.
    ///
    /// Returns `Ok(Ok(()))` if valid, `Ok(Err(InvalidationReason))` if consensus-invalid,
    /// or `Err(StorageError)` on transient DB I/O failure.
    fn validate_block_context_with_overlay(
        &self,
        block: &Block,
        base_overlay: &UtxoOverlay,
    ) -> Result<Result<(), InvalidationReason>, StorageError> {
        let block_hash = block.hash();
        let spending_height = block.height();
        let mut block_spent_outputs: HashSet<([u8; 32], u32)> = HashSet::new();
        let mut intra_block_utxos: HashMap<([u8; 32], u32), (TransactionOutput, Option<u64>)> =
            HashMap::new();

        for (i, tx) in block.transactions().iter().enumerate() {
            let tx_hash = tx.hash();
            if tx.is_coinbase() {
                // BIP-30: forbid duplicate unspent coinbase outpoints that would overwrite
                // historical coinbase UTXOs or their maturity metadata.
                for vout in 0..tx.outputs().len() as u32 {
                    if base_overlay.get_utxo(&self.db, &tx_hash, vout)?.is_some() {
                        tracing::warn!(
                            "BIP-30 violation: coinbase tx {} vout {} collides with existing unspent UTXO",
                            hex::encode(&tx_hash[..8]),
                            vout
                        );
                        return Ok(Err(InvalidationReason::TransactionValidation(
                            "Duplicate unspent coinbase outpoint (BIP-30)".to_string(),
                        )));
                    }
                }
                continue;
            }

            if !self
                .validate_transaction_in_block_with_overlay(
                    tx,
                    spending_height,
                    &mut block_spent_outputs,
                    base_overlay,
                    &intra_block_utxos,
                )?
            {
                tracing::warn!(
                    "Transaction {} failed validation in block {}",
                    i,
                    hex::encode(&block_hash[..8])
                );
                return Ok(Err(InvalidationReason::TransactionValidation(format!(
                    "Transaction {} invalid",
                    i
                ))));
            }

            for (vout, output) in tx.outputs().iter().enumerate() {
                intra_block_utxos.insert(
                    (tx_hash, vout as u32),
                    (output.clone(), Some(spending_height)),
                );
            }
        }

        if !self.check_block_value_with_overlay(block, base_overlay)? {
            return Ok(Err(InvalidationReason::InvalidStructure(
                "Coinbase exceeds block subsidy plus fees".to_string(),
            )));
        }

        Ok(Ok(()))
    }

    #[cfg(test)]
    fn check_block_value(&self, block: &Block) -> Result<bool, StorageError> {
        let empty = UtxoOverlay::default();
        self.check_block_value_with_overlay(block, &empty)
    }

    /// Verify that a block does not create monetary value beyond `block_subsidy(height) + fees`,
    /// reading inputs from `intra_block_utxos -> base_overlay -> self.db`.
    fn check_block_value_with_overlay(
        &self,
        block: &Block,
        base_overlay: &UtxoOverlay,
    ) -> Result<bool, StorageError> {
        let db_err: RefCell<Option<StorageError>> = RefCell::new(None);
        let mut intra_block_utxos: HashMap<([u8; 32], u32), TransactionOutput> = HashMap::new();

        let mut total_fees: u64 = 0;
        let mut coinbase_output: u64 = 0;
        for tx in block.transactions() {
            if tx.is_coinbase() {
                let out = match tx.total_output() {
                    Some(v) => v,
                    None => return Ok(false),
                };
                coinbase_output = match coinbase_output.checked_add(out) {
                    Some(v) => v,
                    None => return Ok(false),
                };
            } else {
                let get_prevout = |txid: &[u8; 32], vout: u32| -> Option<TransactionOutput> {
                    if let Some(out) = intra_block_utxos.get(&(*txid, vout)) {
                        return Some(out.clone());
                    }
                    match base_overlay.get_utxo(&self.db, txid, vout) {
                        Ok(Some((out, _))) => Some(out),
                        Ok(None) => None,
                        Err(e) => {
                            if db_err.borrow().is_none() {
                                *db_err.borrow_mut() = Some(e);
                            }
                            None
                        }
                    }
                };
                let fee = match tx.calculate_fee(&get_prevout) {
                    Some(v) => v,
                    None => {
                        if let Some(e) = db_err.borrow_mut().take() {
                            return Err(e);
                        }
                        return Ok(false);
                    }
                };
                total_fees = match total_fees.checked_add(fee) {
                    Some(v) => v,
                    None => return Ok(false),
                };

                let tx_hash = tx.hash();
                for (vout, output) in tx.outputs().iter().enumerate() {
                    intra_block_utxos.insert((tx_hash, vout as u32), output.clone());
                }
            }
        }

        let max_coinbase = match block_subsidy(block.height()).checked_add(total_fees) {
            Some(v) => v,
            None => return Ok(false),
        };
        if coinbase_output > max_coinbase {
            tracing::warn!(
                "Coinbase cap violated at height {}: coinbase output {} > subsidy + fees {}",
                block.height(),
                coinbase_output,
                max_coinbase
            );
            return Ok(false);
        }

        Ok(true)
    }

    /// Required confirmations before a coinbase output may be spent.
    /// Mainnet and testnet enforce 100 blocks; regtest (`0x207fffff`) uses 1 block.
    fn required_coinbase_maturity(&self) -> u64 {
        if self.params.retarget.pow_limit_bits == RetargetParams::regtest().pow_limit_bits {
            1
        } else {
            100
        }
    }

    /// Process transactions in a block to update UTXO set
    fn process_block_transactions(&mut self, block: &Block) -> Result<(), StorageError> {
        let block_height = block.height();
        for tx in block.transactions() {
            let tx_hash = tx.hash();
            
            // Remove spent UTXOs (skip for coinbase as it has no real inputs)
            if !tx.is_coinbase() {
                for input in tx.inputs() {
                    let prev_tx = input.prev_tx_hash();
                    let prev_vout = input.prev_output_index();

                    // Fail closed if a spent UTXO cannot be removed from storage.
                    self.db.remove_utxo(&prev_tx, prev_vout)?;
                }
            } else {
                self.db.record_coinbase_height(&tx_hash, block_height)?;
            }
            
            // Add new UTXOs from outputs
            for (vout, output) in tx.outputs().iter().enumerate() {
                let output_data = bincode::serialize(output)
                    .map_err(|e| StorageError::DatabaseError(format!("Output serialization failed: {}", e)))?;
                
                self.db.store_utxo(&tx_hash, vout as u32, &output_data)?;
            }
        }
        
        tracing::debug!("Processed {} transactions, updated UTXO set", block.transactions().len());
        Ok(())
    }

    #[cfg(test)]
    fn validate_transaction(&self, tx: &Transaction) -> Result<bool, StorageError> {
        let mut spent_outputs = HashSet::new();
        let empty_base = UtxoOverlay::default();
        let empty_intra = HashMap::new();
        self.validate_transaction_in_block_with_overlay(
            tx,
            self.current_height.saturating_add(1),
            &mut spent_outputs,
            &empty_base,
            &empty_intra,
        )
    }

    fn validate_transaction_in_block_with_overlay(
        &self,
        tx: &Transaction,
        spending_height: u64,
        block_spent_outputs: &mut HashSet<([u8; 32], u32)>,
        base_overlay: &UtxoOverlay,
        intra_block_utxos: &HashMap<([u8; 32], u32), (TransactionOutput, Option<u64>)>,
    ) -> Result<bool, StorageError> {
        // Skip UTXO validation for coinbase transactions
        if tx.is_coinbase() {
            return Ok(true);
        }

        let coinbase_maturity = self.required_coinbase_maturity();
        for (idx, input) in tx.inputs().iter().enumerate() {
            let outpoint = (input.prev_tx_hash(), input.prev_output_index());
            if !block_spent_outputs.insert(outpoint) {
                tracing::warn!(
                    "Double-spend detected in block/transaction: input {}",
                    idx
                );
                return Ok(false);
            }

            if !intra_block_utxos.contains_key(&outpoint)
                && base_overlay
                    .get_utxo(&self.db, &input.prev_tx_hash(), input.prev_output_index())?
                    .is_none()
            {
                tracing::warn!(
                    "UTXO not found for input {}: txid={}, vout={}",
                    idx,
                    hex::encode(input.prev_tx_hash()),
                    input.prev_output_index()
                );
                return Ok(false);
            }

            // Enforce coinbase maturity (100 blocks on mainnet/testnet)
            if let Some(cb_height) =
                base_overlay.get_coinbase_height(&self.db, &input.prev_tx_hash())?
            {
                if spending_height < cb_height.saturating_add(coinbase_maturity) {
                    tracing::warn!(
                        "Immature coinbase spend rejected for input {}: created at {}, spent at {}, requires {} confirmations",
                        idx,
                        cb_height,
                        spending_height,
                        coinbase_maturity
                    );
                    return Ok(false);
                }
            }
        }

        let db_err: RefCell<Option<StorageError>> = RefCell::new(None);
        let get_prevout = |txid: &[u8; 32], vout: u32| -> Option<TransactionOutput> {
            if let Some((out, _)) = intra_block_utxos.get(&(*txid, vout)) {
                return Some(out.clone());
            }
            match base_overlay.get_utxo(&self.db, txid, vout) {
                Ok(Some((out, _))) => Some(out),
                Ok(None) => None,
                Err(e) => {
                    if db_err.borrow().is_none() {
                        *db_err.borrow_mut() = Some(e);
                    }
                    None
                }
            }
        };
        let total_in = match tx.total_input(&get_prevout) {
            Some(v) => v,
            None => {
                if let Some(e) = db_err.borrow_mut().take() {
                    return Err(e);
                }
                tracing::warn!(
                    "Value conservation: input sum overflow or missing prevout for tx {}",
                    hex::encode(tx.hash())
                );
                return Ok(false);
            }
        };
        let total_out = match tx.total_output() {
            Some(v) => v,
            None => {
                tracing::warn!(
                    "Value conservation: output sum overflow for tx {}",
                    hex::encode(tx.hash())
                );
                return Ok(false);
            }
        };
        if total_in < total_out {
            tracing::warn!(
                "Value conservation violated for tx {}: inputs {} < outputs {}",
                hex::encode(tx.hash()),
                total_in,
                total_out
            );
            return Ok(false);
        }

        // Cryptographically verify every input at `spending_height` with authoritative
        // UTXO confirmation heights (prevents v3 Recovery Vault timelock bypass & unlocks
        // legitimate v3 hot spends once `spending_height >= confirm_height + delay_blocks`).
        match self.verify_transaction_authorization_with_overlay(
            tx,
            spending_height,
            base_overlay,
            intra_block_utxos,
        ) {
            Ok(()) => {}
            Err(StorageError::InvalidTransaction(msg)) => {
                tracing::warn!(
                    "Signature authorization failed for tx {}: {}",
                    hex::encode(tx.hash()),
                    msg
                );
                return Ok(false);
            }
            Err(e) => return Err(e),
        }

        Ok(true)
    }

    /// Verify that every input of `tx` is cryptographically authorized to spend
    /// its referenced UTXO at the next block height (`current_height + 1`),
    /// checked against the current UTXO set and authoritative confirmation heights.
    ///
    /// This is the single gate every mempool-admission path goes through (P2P, RPC,
    /// REST, wallet), so it also applies the relay policy in [`Self::check_relay_policy`].
    pub fn verify_transaction_authorization(&self, tx: &Transaction) -> Result<(), StorageError> {
        self.check_relay_policy(tx)?;
        let empty_base = UtxoOverlay::default();
        let empty_intra = HashMap::new();
        self.verify_transaction_authorization_with_overlay(
            tx,
            self.current_height.saturating_add(1),
            &empty_base,
            &empty_intra,
        )
    }

    /// Reject transactions that could not be mined in the next block, or that carry
    /// third-party padding, before the expensive signature checks.
    ///
    /// Everything here is admission policy: block validation enforces its own rules.
    /// It must reject at least what block validation rejects, because a pooled
    /// transaction that no block can contain makes every template that selects it
    /// unmineable and occupies the pool without ever paying its fee.
    fn check_relay_policy(&self, tx: &Transaction) -> Result<(), StorageError> {
        let reject = |why: &str| Err(StorageError::InvalidTransaction(why.to_string()));
        if tx.is_coinbase() {
            return reject("coinbase transactions cannot be relayed");
        }
        if !tx.validate_basic() {
            return reject("transaction violates structural consensus rules");
        }
        let mut seen = HashSet::with_capacity(tx.inputs().len());
        if !tx
            .inputs()
            .iter()
            .all(|input| seen.insert((input.prev_tx_hash(), input.prev_output_index())))
        {
            return reject("transaction spends the same output more than once");
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if !tx.is_final_at(self.current_height.saturating_add(1), now) {
            return reject("transaction lock time has not been reached");
        }
        if !self.inputs_spendable_in_next_block(tx)? {
            return reject("an input is missing, already spent, or an immature coinbase");
        }
        Ok(())
    }

    /// Whether every input of `tx` is an unspent output that has reached coinbase
    /// maturity at the next block height.
    pub fn inputs_spendable_in_next_block(&self, tx: &Transaction) -> Result<bool, StorageError> {
        let next_height = self.current_height.saturating_add(1);
        for input in tx.inputs() {
            let txid = input.prev_tx_hash();
            if self.db.get_utxo(&txid, input.prev_output_index())?.is_none() {
                return Ok(false);
            }
            if let Some(created) = self.db.get_coinbase_height(&txid)? {
                if next_height < created.saturating_add(self.required_coinbase_maturity()) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Mempool / relay standardness policy (`DISCOURAGE_UPGRADABLE_WITNESS_PROGRAM`):
    /// returns `true` if `tx` spends any reserved soft-fork witness program (`v4..=v15`).
    pub fn spends_reserved_soft_fork(&self, tx: &Transaction) -> bool {
        tx.spends_reserved_soft_fork(|txid, vout| self.db.get_utxo(txid, vout).ok().flatten())
    }

    /// Compute a transaction's true fee rate (base units per SegWit virtual byte)
    /// against the current UTXO set. Returns `None` if any input prevout is
    /// missing, inputs < outputs, or arithmetic overflows.
    pub fn calculate_transaction_fee_rate(&self, tx: &Transaction) -> Option<u64> {
        if tx.is_coinbase() {
            return Some(0);
        }
        let get_prevout = |txid: &[u8; 32], vout: u32| -> Option<TransactionOutput> {
            self.db.get_utxo(txid, vout).ok().flatten()
        };
        let fee = tx.calculate_fee(&get_prevout)?;
        let vbytes = tx.vbytes().max(1);
        Some(fee / vbytes)
    }

    fn verify_transaction_authorization_with_overlay(
        &self,
        tx: &Transaction,
        spending_height: u64,
        base_overlay: &UtxoOverlay,
        intra_block_utxos: &HashMap<([u8; 32], u32), (TransactionOutput, Option<u64>)>,
    ) -> Result<(), StorageError> {
        let db_err: RefCell<Option<StorageError>> = RefCell::new(None);
        let get_prevout_with_height =
            |txid: &[u8; 32], vout: u32| -> Option<(TransactionOutput, Option<u64>)> {
                if let Some(entry) = intra_block_utxos.get(&(*txid, vout)) {
                    return Some(entry.clone());
                }
                match base_overlay.get_utxo(&self.db, txid, vout) {
                    Ok(v) => v,
                    Err(e) => {
                        if db_err.borrow().is_none() {
                            *db_err.borrow_mut() = Some(e);
                        }
                        None
                    }
                }
            };
        let result = tx.verify_authorization_with_heights(
            self.params.network,
            spending_height,
            &get_prevout_with_height,
        );
        if let Some(e) = db_err.borrow_mut().take() {
            return Err(e);
        }
        result.map_err(|e| StorageError::InvalidTransaction(e.to_string()))
    }

    /// Retrieve a specific output from a block by transaction hash and output index
    /// Used during chain reorganization to restore spent UTXOs
    fn get_output_from_disconnected_block(
        &self,
        tx_hash: &[u8; 32],
        vout: u32,
    ) -> Result<TransactionOutput, StorageError> {
        let tip_height = self.get_height();
        
        // Search last 1000 blocks (should cover any reasonable reorg depth)
        for height in (tip_height.saturating_sub(1000)..=tip_height).rev() {
            // Get block hash for this height
            if let Ok(Some(block_hash)) = self.db.get_block_hash_by_height(height) {
                // Get the full block
                if let Some(block) = self.get_block(&block_hash) {
                    for tx in block.transactions() {
                        if tx.hash() == *tx_hash {
                            return tx.outputs()
                                .get(vout as usize)
                                .cloned()
                                .ok_or_else(|| {
                                    StorageError::DatabaseError(format!(
                                        "Output index {} not found in transaction {}",
                                        vout,
                                        hex::encode(tx_hash)
                                    ))
                                });
                        }
                    }
                }
            }
        }
        
        Err(StorageError::DatabaseError(format!(
            "Transaction {} not found in recent blocks (searched last 1000 blocks)",
            hex::encode(tx_hash)
        )))
    }

    /// Hashes from `tip` (first) down to where its chain leaves the active chain, and the
    /// height of the last block both have in common.
    fn branch_off_active_chain(
        &self,
        tip: [u8; 32],
    ) -> Result<(u64, Vec<[u8; 32]>), StorageError> {
        let mut branch = Vec::new();
        let mut cursor = tip;
        loop {
            let block = self.stored_block(&cursor)?;
            let height = block.height();
            if height <= self.current_height
                && self.db.get_block_hash_by_height(height)? == Some(cursor)
            {
                return Ok((height, branch));
            }
            if height == 0 {
                return Err(StorageError::InvalidChainReorganization);
            }
            branch.push(cursor);
            cursor = *block.prev_block_hash();
        }
    }

    /// Make the stored block `target`, whose chain has more work than ours, the tip.
    fn activate(&mut self, target: [u8; 32]) -> Result<bool, StorageError> {
        let (fork_height, branch) = self.branch_off_active_chain(target)?;
        if let Err(e) = can_reorganize_below(fork_height) {
            warn!("Rejected reorganization below checkpoint: {}", e);
            self.rejected_reorgs += 1;
            return Ok(false);
        }
        let origin = self.best_block_hash;
        let depth = self.current_height.saturating_sub(fork_height);
        if depth > REORG_ALERT_DEPTH {
            error!(
                "Deep reorganization: a chain with more work replaces the last {} blocks (from \
                 height {}). Payments in them may be undone; check deposits and exchange \
                 confirmations. Old tip {}, new tip {}",
                depth,
                fork_height,
                hex::encode(origin),
                hex::encode(target)
            );
        } else {
            info!(
                "Chain reorganization at height {}: {} blocks disconnected, {} connected",
                fork_height,
                depth,
                branch.len()
            );
        }

        let result = self.reorganize_to(target, origin);
        if self.best_block_hash != origin && depth > 0 {
            self.last_reorg_time = SystemTime::now();
            self.reorg_count += 1;
            self.max_reorg_depth = self.max_reorg_depth.max(depth);
        }
        result?;
        self.prune_fork_points()?;
        self.refresh_active_forks()?;
        info!(
            "Activated chain with tip {} at height {}",
            hex::encode(&target[..8]),
            self.current_height
        );
        Ok(true)
    }

    /// Finish a reorg that a crash or a storage error interrupted.
    fn resume_reorganization(&mut self) -> Result<(), StorageError> {
        let Some(journal) = self.db.get_metadata(REORG_JOURNAL_KEY)? else {
            return Ok(());
        };
        let (target, origin) = journal
            .split_at_checked(32)
            .and_then(|(t, o)| Some((<[u8; 32]>::try_from(t).ok()?, <[u8; 32]>::try_from(o).ok()?)))
            .ok_or_else(|| {
                StorageError::DatabaseError(
                    "Damaged reorg journal: restore a backup or resynchronise.".to_string(),
                )
            })?;
        warn!(
            "Finishing an interrupted reorganization from {} to {}",
            hex::encode(&origin[..8]),
            hex::encode(&target[..8])
        );
        match self.reorganize_to(target, origin) {
            // The branch was invalid. The best valid chain is active again.
            Ok(()) | Err(StorageError::InvalidBlock) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Move the tip to `target`. If a block on the way breaks a rule, end on the best valid
    /// chain instead, which is `origin` (the tip before the reorg) or the valid part of the
    /// branch, and return [`StorageError::InvalidBlock`].
    fn reorganize_to(
        &mut self,
        mut target: [u8; 32],
        origin: [u8; 32],
    ) -> Result<(), StorageError> {
        let mut refused = false;
        loop {
            match self.move_tip(target, origin) {
                Ok(None) => break,
                Ok(Some(invalid)) => {
                    refused = true;
                    self.rejected_reorgs += 1;
                    let last_valid = *self.stored_block(&invalid)?.prev_block_hash();
                    target = if self.stored_chain_work(&last_valid)?
                        > self.stored_chain_work(&origin)?
                    {
                        last_valid
                    } else {
                        origin
                    };
                }
                Err(e) => {
                    // The journal still names the target, so the next block or start resumes.
                    // What is on disk decides where the tip is now.
                    (self.current_height, self.best_block_hash) = Self::read_tip(&self.db)?;
                    return Err(e);
                }
            }
        }
        if refused {
            Err(StorageError::InvalidBlock)
        } else {
            Ok(())
        }
    }

    /// One pass of [`Self::reorganize_to`]. Returns the first invalid block of the branch, if
    /// there is one; the tip is then wherever the last written step left it.
    ///
    /// Every write moves the tip, UTXO set, undo records and indexes together, so the state on
    /// disk is always that of one particular block. A reorg that fits into one step is all or
    /// nothing. A longer one leaves a journal entry until it is done.
    fn move_tip(
        &mut self,
        target: [u8; 32],
        origin: [u8; 32],
    ) -> Result<Option<[u8; 32]>, StorageError> {
        let (fork_height, mut branch) = self.branch_off_active_chain(target)?;
        if let Some(position) = branch
            .iter()
            .rposition(|hash| self.invalid_block_tracker.is_permanently_invalid(hash))
        {
            let invalid = branch[position];
            self.condemn_descendants(invalid, &branch[..position])?;
            return Ok(Some(invalid));
        }

        let journal = [target, origin].concat();
        let mut step = ReorgStep::default();
        let (mut tip, mut height) = (self.best_block_hash, self.current_height);
        while height > fork_height {
            let block = self.stored_block(&tip)?;
            self.plan_disconnect_block(&block, &mut step.overlay, &mut step.changes)?;
            tip = *block.prev_block_hash();
            height = height.saturating_sub(1);
            if step.is_full(self.reorg_step_bytes) {
                self.commit_reorg_step(&mut step, tip, height, Some(&journal))?;
            }
        }
        while let Some(hash) = branch.pop() {
            let block = self.stored_block(&hash)?;
            // Blocks of the previous chain passed this check when they first connected.
            if target != origin {
                if let Err(reason) =
                    self.validate_block_context_with_overlay(&block, &step.overlay)?
                {
                    warn!(
                        "Block {} at height {} breaks a rule, so its branch cannot be used: {:?}",
                        hex::encode(&hash[..8]),
                        block.height(),
                        reason
                    );
                    self.invalid_block_tracker
                        .mark_permanently_invalid(hash, reason, Some(tip))
                        .map_err(|e| {
                            StorageError::DatabaseError(format!(
                                "Failed to mark block invalid: {e}"
                            ))
                        })?;
                    self.condemn_descendants(hash, &branch)?;
                    return Ok(Some(hash));
                }
            }
            self.plan_connect_block(&block, &mut step.overlay, &mut step.changes)?;
            (tip, height) = (hash, block.height());
            if !branch.is_empty() && step.is_full(self.reorg_step_bytes) {
                self.commit_reorg_step(&mut step, tip, height, Some(&journal))?;
            }
        }
        self.commit_reorg_step(&mut step, tip, height, None)?;
        Ok(None)
    }

    /// Write `step` and make `tip` the tip, in one transaction. `journal` is what is left to
    /// do; `None` ends the reorg.
    fn commit_reorg_step(
        &mut self,
        step: &mut ReorgStep,
        tip: [u8; 32],
        height: u64,
        journal: Option<&[u8]>,
    ) -> Result<(), StorageError> {
        let work = chainwork::work_to_u64_saturating(self.stored_chain_work(&tip)?);
        let ReorgStep { mut changes, .. } = std::mem::take(step);
        changes.put_meta(b"total_difficulty".to_vec(), bincode::serialize(&work)?);
        changes.put_meta(b"height".to_vec(), height.to_be_bytes().to_vec());
        changes.put_meta(b"best_hash".to_vec(), tip.to_vec());
        match journal {
            Some(journal) => changes.put_meta(REORG_JOURNAL_KEY.to_vec(), journal.to_vec()),
            None => changes.del_meta(REORG_JOURNAL_KEY.to_vec()),
        }
        self.db.apply_reorg_atomically(&changes)?;
        (self.best_block_hash, self.current_height) = (tip, height);
        self.last_block_time = SystemTime::now();
        Ok(())
    }

    /// Mark the `descendants` (newest first) of an invalid block as invalid for good.
    fn condemn_descendants(
        &self,
        invalid: [u8; 32],
        descendants: &[[u8; 32]],
    ) -> Result<(), StorageError> {
        let mut parent = invalid;
        for hash in descendants.iter().rev() {
            self.invalid_block_tracker
                .mark_permanently_invalid(*hash, InvalidationReason::ParentInvalid, Some(parent))
                .map_err(|e| {
                    StorageError::DatabaseError(format!("Failed to mark block invalid: {e}"))
                })?;
            parent = *hash;
        }
        Ok(())
    }

    /// Update which of the tracked forks lie on the active chain.
    fn refresh_active_forks(&mut self) -> Result<(), StorageError> {
        for fork in self.active_forks.values_mut() {
            fork.is_active =
                self.db.get_block_hash_by_height(fork.tip_height)? == Some(fork.tip_hash);
        }
        Ok(())
    }

    /// Plan the UTXO/metadata/index effects of DISCONNECTING `block` into `overlay` and `changes`.
    ///
    /// Uses the O(1) per-block `BlockUndoRecord` persisted at connect time (so disconnecting
    /// any block works regardless of how old its spent UTXOs are — no 1,000-block ceiling),
    /// with a fallback to `get_output_from_disconnected_block` for pre-undo legacy blocks.
    fn plan_disconnect_block(
        &self,
        block: &Block,
        overlay: &mut UtxoOverlay,
        changes: &mut ReorgChangeSet,
    ) -> Result<(), StorageError> {
        let block_hash = block.hash();
        let undo_record = self.db.get_block_undo(&block_hash)?;

        if let Some(undo) = undo_record {
            let block_tx_hashes: HashSet<[u8; 32]> =
                block.transactions().iter().map(|tx| tx.hash()).collect();

            // 1. Restore every external UTXO spent by this block in O(1) from the undo record.
            //    Skip any output created by a transaction inside THIS SAME block (defense-in-depth
            //    against legacy undo records so intra-block parent->child chains can NEVER
            //    resurrect a rolled-back output).
            for entry in undo.spent.iter().rev() {
                if block_tx_hashes.contains(&entry.tx_hash) {
                    continue;
                }
                let output_data = bincode::serialize(&entry.output).map_err(|e| {
                    StorageError::DatabaseError(format!("undo output serialize failed: {}", e))
                })?;
                changes.put_utxo(create_utxo_key(&entry.tx_hash, entry.vout), output_data);
                if let Some(h) = entry.confirm_height {
                    changes.put_meta(
                        utxo_height_meta_key(&entry.tx_hash, entry.vout),
                        h.to_be_bytes().to_vec(),
                    );
                }
                if let Some(cb_h) = entry.coinbase_height {
                    changes.put_meta(
                        coinbase_height_meta_key(&entry.tx_hash),
                        cb_h.to_be_bytes().to_vec(),
                    );
                    overlay.set_coinbase_height(entry.tx_hash, cb_h);
                }
                overlay.insert_utxo(
                    entry.tx_hash,
                    entry.vout,
                    entry.output.clone(),
                    entry.confirm_height,
                );
            }

            // 2. Remove every output created by this block (newest tx first).
            for tx in block.transactions().iter().rev() {
                let tx_hash = tx.hash();
                for vout in 0..tx.outputs().len() as u32 {
                    changes.del_utxo(create_utxo_key(&tx_hash, vout));
                    changes.del_meta(utxo_height_meta_key(&tx_hash, vout));
                    overlay.remove_utxo(tx_hash, vout);
                }
                if tx.is_coinbase() {
                    changes.del_meta(coinbase_height_meta_key(&tx_hash));
                    overlay.remove_coinbase_height(tx_hash);
                }
            }

            changes.del_meta(block_undo_meta_key(&block_hash));
        } else {
            // Legacy fallback when a pre-undo block is disconnected
            for tx in block.transactions().iter().rev() {
                let tx_hash = tx.hash();
                if !tx.is_coinbase() {
                    for input in tx.inputs() {
                        let prev_tx = input.prev_tx_hash();
                        let prev_vout = input.prev_output_index();
                        let prev_output =
                            self.get_output_from_disconnected_block(&prev_tx, prev_vout)?;
                        let output_data = bincode::serialize(&prev_output).map_err(|e| {
                            StorageError::DatabaseError(format!(
                                "undo output serialize failed: {}",
                                e
                            ))
                        })?;
                        changes.put_utxo(create_utxo_key(&prev_tx, prev_vout), output_data);
                        overlay.insert_utxo(prev_tx, prev_vout, prev_output, None);
                    }
                } else {
                    changes.del_meta(coinbase_height_meta_key(&tx_hash));
                    overlay.remove_coinbase_height(tx_hash);
                }

                for vout in 0..tx.outputs().len() as u32 {
                    changes.del_utxo(create_utxo_key(&tx_hash, vout));
                    changes.del_meta(utxo_height_meta_key(&tx_hash, vout));
                    overlay.remove_utxo(tx_hash, vout);
                }
            }
        }

        changes.del_height_index(block.height());
        Ok(())
    }

    /// Plan the UTXO/metadata/undo/index effects of CONNECTING `block` into `overlay` and `changes`.
    ///
    /// Emits ops only — no database writes, no tip mutation. Captures every spent UTXO
    /// (resolved from `overlay -> self.db`) into a per-block `BlockUndoRecord` so future
    /// disconnects restore spent outputs in O(1) regardless of UTXO age, and atomically
    /// records `utxo_h:*` confirmation heights and `cb_height:*` coinbase maturity metadata.
    fn plan_connect_block(
        &self,
        block: &Block,
        overlay: &mut UtxoOverlay,
        changes: &mut ReorgChangeSet,
    ) -> Result<(), StorageError> {
        let block_height = block.height();
        let block_hash = block.hash();
        let mut undo = BlockUndoRecord::default();
        let mut created_in_block: HashSet<([u8; 32], u32)> = HashSet::new();

        for tx in block.transactions() {
            let tx_hash = tx.hash();

            if !tx.is_coinbase() {
                for input in tx.inputs() {
                    let prev_tx = input.prev_tx_hash();
                    let prev_vout = input.prev_output_index();
                    // Only record external (pre-block) UTXOs in `undo.spent`. Outputs created
                    // and consumed within the same block must NOT be restored on disconnect.
                    if !created_in_block.contains(&(prev_tx, prev_vout)) {
                        if let Some((spent_output, confirm_height)) =
                            overlay.get_utxo(&self.db, &prev_tx, prev_vout)?
                        {
                            let cb_height = overlay.get_coinbase_height(&self.db, &prev_tx)?;
                            undo.spent.push(SpentUtxoUndo {
                                tx_hash: prev_tx,
                                vout: prev_vout,
                                output: spent_output,
                                confirm_height,
                                coinbase_height: cb_height,
                            });
                        }
                    }
                    changes.del_utxo(create_utxo_key(&prev_tx, prev_vout));
                    changes.del_meta(utxo_height_meta_key(&prev_tx, prev_vout));
                    overlay.remove_utxo(prev_tx, prev_vout);
                }
            } else {
                changes.put_meta(
                    coinbase_height_meta_key(&tx_hash),
                    block_height.to_be_bytes().to_vec(),
                );
                overlay.set_coinbase_height(tx_hash, block_height);
            }

            for (vout, output) in tx.outputs().iter().enumerate() {
                let output_data = bincode::serialize(output).map_err(|e| {
                    StorageError::DatabaseError(format!("output serialize failed: {}", e))
                })?;
                changes.put_utxo(create_utxo_key(&tx_hash, vout as u32), output_data);
                changes.put_meta(
                    utxo_height_meta_key(&tx_hash, vout as u32),
                    block_height.to_be_bytes().to_vec(),
                );
                overlay.insert_utxo(tx_hash, vout as u32, output.clone(), Some(block_height));
                created_in_block.insert((tx_hash, vout as u32));
            }
        }

        let undo_bytes = bincode::serialize(&undo).map_err(|e| {
            StorageError::DatabaseError(format!("block undo serialize failed: {}", e))
        })?;
        changes.put_meta(block_undo_meta_key(&block_hash), undo_bytes);
        changes.put_height_index(block_height, block_hash);
        Ok(())
    }

    /// Persist a non-best side-branch block in the database without touching the active
    /// chain tip, height metadata, or canonical `total_difficulty` (W1-02).
    fn store_block(&mut self, block: &Block) -> Result<(), StorageError> {
        let block_hash = block.hash();
        let block_data = bincode::serialize(block)
            .map_err(|e| StorageError::DatabaseError(format!("Block serialization failed: {}", e)))?;
        let cumulative_work = self.calculate_chain_work(block)?;
        let mut work_bytes = [0u8; 32];
        cumulative_work.to_big_endian(&mut work_bytes);
        self.db.store_block(&block_hash, &block_data)?;
        self.db
            .set_metadata(&block_work_meta_key(&block_hash), &work_bytes)?;
        self.db.flush()?;

        self.chain_work.insert(block_hash, cumulative_work);

        Ok(())
    }

    fn load_persisted_chain_work(&self, block_hash: &[u8; 32]) -> Result<Option<Work>, StorageError> {
        if let Some(work) = self.chain_work.get(block_hash) {
            return Ok(Some(*work));
        }
        if let Some(bytes) = self.db.get_metadata(&block_work_meta_key(block_hash))? {
            if bytes.len() == 32 {
                return Ok(Some(Work::from_big_endian(&bytes)));
            }
        }
        Ok(None)
    }

    /// Compute cumulative 256-bit chain work in O(1) using in-memory cache + persisted
    /// `blk_work:<hash>` metadata (falling back to walking only unindexed legacy ancestors).
    fn calculate_chain_work(&self, block: &Block) -> Result<Work, StorageError> {
        let block_hash = block.hash();
        if let Some(work) = self.load_persisted_chain_work(&block_hash)? {
            return Ok(work);
        }
        if block.height() == 0 {
            return Ok(Work::zero());
        }

        // Fast O(1) path: parent work is cached or persisted in sled.
        let prev_hash = block.prev_block_hash();
        if let Some(parent_work) = self.load_persisted_chain_work(prev_hash)? {
            return Ok(parent_work.saturating_add(block_work(block)?));
        }

        // Backwards-compatible fallback for pre-upgrade legacy DBs: walk back ONLY
        // until hitting the first ancestor with cached/persisted work or height 0.
        let mut accumulated = Work::zero();
        let mut current = block.clone();
        while current.height() > 0 {
            let h = current.hash();
            if let Some(known) = self.load_persisted_chain_work(&h)? {
                return Ok(known.saturating_add(accumulated));
            }
            accumulated = accumulated.saturating_add(block_work(&current)?);

            let parent_hash = current.prev_block_hash();
            if let Some(parent_work) = self.load_persisted_chain_work(parent_hash)? {
                return Ok(parent_work.saturating_add(accumulated));
            }

            if let Ok(Some(prev_block)) = self.db.get_block(parent_hash) {
                current = prev_block;
            } else {
                tracing::error!(
                    "Chain work calculation failed: block at height {} not found (hash: {})",
                    current.height() - 1,
                    hex::encode(parent_hash)
                );
                return Err(StorageError::DatabaseError(format!(
                    "Previous block not found at height {}",
                    current.height() - 1
                )));
            }
        }

        Ok(accumulated)
    }

    fn prune_fork_points(&mut self) -> Result<(), StorageError> {
        // Create a temporary set of hashes to avoid the borrow checker issue
        let mut hashes_to_keep = HashSet::new();

        // First collect the hashes that should be kept
        for hash in &self.fork_points {
            if let Ok(Some(block)) = self.db.get_block(hash) {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|e| StorageError::DatabaseError(e.to_string()))?
                    .as_secs();
                // saturating_sub guards against a fork block whose header
                // timestamp is ahead of the local clock (age would be 0, kept).
                let age = now.saturating_sub(self.header_timestamp(&block));

                if age < 86400 {
                    hashes_to_keep.insert(*hash);
                }
            }
        }

        // Now replace the fork_points with the filtered set
        self.fork_points = hashes_to_keep;

        Ok(())
    }

    // Helper method to get timestamp from block header
    fn header_timestamp(&self, block: &Block) -> u64 {
        // Return the block's real header timestamp so prune_fork_points can
        // actually age out stale fork points against the 24h retention window.
        block.timestamp()
    }

    pub fn get_block_at_height(&self, height: u64) -> Result<Block, StorageError> {
        if let Some(block) = self.db.get_block_by_height(height)? {
            return Ok(block);
        }

        let mut current_hash = self.best_block_hash;
        let mut current_height = self.current_height;

        while current_height > height {
            let block = self
                .db
                .get_block(&current_hash)?
                .ok_or(StorageError::DatabaseError("Block not found".to_string()))?;
            current_hash = *block.prev_block_hash();
            current_height -= 1;
        }

        self.db
            .get_block(&current_hash)?
            .ok_or_else(|| StorageError::DatabaseError("Block not found".to_string()))
    }

    /// Get a reference to the underlying database
    pub fn get_db(&self) -> &Arc<BlockchainDB> {
        &self.db
    }

    /// Update information about active forks when a new block arrives
    fn update_fork_info(&mut self, block: &Block) -> Result<(), StorageError> {
        let block_hash = block.hash();
        let prev_hash = block.prev_block_hash();
        let now = SystemTime::now();

        // Check if this is an extension of an existing fork
        let prev_hash_clone = *prev_hash;

        // First check if we need to update an existing fork
        let fork_update = if let Some(fork) = self.active_forks.get(&prev_hash_clone) {
            // Create updated fork info
            Some(ForkInfo {
                fork_point_hash: fork.fork_point_hash,
                fork_point_height: fork.fork_point_height,
                tip_hash: block_hash,
                tip_height: block.height(),
                blocks_added: fork.blocks_added + 1,
                first_seen: fork.first_seen,
                last_updated: now,
                chain_work: self.calculate_chain_work(block)?,
                is_active: fork.is_active,
            })
        } else {
            None
        };

        // Apply the update if needed
        if let Some(updated_fork) = fork_update {
            // Update existing fork
            self.active_forks
                .insert(prev_hash_clone, updated_fork.clone());
            // Also store under the new block hash
            self.active_forks.insert(block_hash, updated_fork);

            debug!(
                "Extended fork to height {} with tip {}",
                block.height(),
                hex::encode(&block_hash[..4])
            );
        } else if *prev_hash == self.best_block_hash {
            // This is a direct extension of the main chain
            let fork_info = ForkInfo {
                fork_point_hash: *prev_hash,
                fork_point_height: self.current_height,
                tip_hash: block_hash,
                tip_height: block.height(),
                chain_work: self.calculate_chain_work(block)?,
                blocks_added: 1,
                first_seen: now,
                last_updated: now,
                is_active: true,
            };

            self.active_forks.insert(block_hash, fork_info);
        } else {
            // This is a new fork or extension of an unknown fork
            // Try to find fork point with main chain
            let mut current = block.clone();
            let mut fork_point_hash = [0u8; 32];
            let mut fork_point_height = 0;
            let mut blocks_on_fork = 1;

            // Work backwards until we find a common block with our main chain
            while current.height() > 0 {
                let prev_hash = current.prev_block_hash();

                if let Ok(Some(_)) = self.db.get_block(prev_hash) {
                    // Found a block we know about
                    fork_point_hash = *prev_hash;
                    if let Ok(Some(prev_block)) = self.db.get_block(prev_hash) {
                        fork_point_height = prev_block.height();
                    }
                    break;
                }

                blocks_on_fork += 1;

                if let Ok(Some(prev_block)) = self.db.get_block(prev_hash) {
                    current = prev_block;
                } else {
                    // We don't have the previous block, so we can't determine the fork point
                    break;
                }
            }

            let fork_info = ForkInfo {
                fork_point_hash,
                fork_point_height,
                tip_hash: block_hash,
                tip_height: block.height(),
                chain_work: self.calculate_chain_work(block)?,
                blocks_added: blocks_on_fork,
                first_seen: now,
                last_updated: now,
                is_active: true,
            };

            self.active_forks.insert(block_hash, fork_info);

            info!(
                "Detected new fork at height {} with {} blocks since fork point",
                block.height(),
                blocks_on_fork
            );
        }

        // Clean up old forks
        self.prune_inactive_forks();

        Ok(())
    }

    /// Forget forks that end far below the tip. These records are only used for metrics. Every
    /// block adds a record and this runs for every block, so records must not
    /// be kept for longer, or the initial download gets slower with each block.
    fn prune_inactive_forks(&mut self) {
        self.active_forks.retain(|_, fork| {
            self.current_height.saturating_sub(fork.tip_height) <= UNREQUESTED_FORK_DEPTH
        });
    }

    /// Calculate metrics about the longest chain and active forks
    pub fn calculate_fork_metrics(&self) -> HashMap<String, u64> {
        let mut metrics = HashMap::new();

        metrics.insert("main_chain_height".to_string(), self.current_height);
        metrics.insert("active_forks".to_string(), self.active_forks.len() as u64);
        metrics.insert("fork_points".to_string(), self.fork_points.len() as u64);
        metrics.insert("reorg_count".to_string(), self.reorg_count);
        metrics.insert("rejected_reorgs".to_string(), self.rejected_reorgs);
        metrics.insert("max_reorg_depth".to_string(), self.max_reorg_depth);

        // Calculate maximum fork length
        let mut max_fork_length = 0;
        for fork in self.active_forks.values() {
            let fork_length = fork.tip_height.saturating_sub(fork.fork_point_height);
            if fork_length > max_fork_length {
                max_fork_length = fork_length;
            }
        }
        metrics.insert("max_fork_length".to_string(), max_fork_length);

        // Time since last block
        if let Ok(duration) = SystemTime::now().duration_since(self.last_block_time) {
            metrics.insert("seconds_since_last_block".to_string(), duration.as_secs());
        }

        metrics
    }

    /// Get all transactions for a given block hash
    pub fn get_transactions_for_block(&self, hash: &[u8; 32]) -> Option<Vec<Transaction>> {
        self.get_block(hash).map(|b| b.transactions().to_vec())
    }
}

/// Real proof-of-work contributed by a block (audit Critical #2).
///
/// Computed from the block's declared difficulty `target` — the SAME bytes
/// `BlockHeader::meets_target` checks the hash against — via Bitcoin's
/// `GetBlockProof` (`2^256 / (target + 1)`). This replaces the previous
/// `extract_target_from_block`, which derived "work" from the first four bytes
/// of the block hash and was trivially grindable to fake unlimited work.
///
/// Returns `Err(InvalidBlock)` for a malformed/over-range `bits` field (which
/// decodes to a zero target): such a block is unmineable and must never be
/// awarded work.
fn block_work(block: &Block) -> Result<Work, StorageError> {
    chainwork::work_from_target(&block.header().target()).ok_or(StorageError::InvalidBlock)
}

/// Saturating u64 projection of a block's real work, for the legacy
/// `total_difficulty` metric only. NON-AUTHORITATIVE: fork choice uses the full
/// [`Work`] value via the `chain_work` map, never this. A block with invalid
/// `bits` projects to 0 here (it is rejected separately on the accept path).
fn block_work_u64(block: &Block) -> u64 {
    chainwork::work_from_target(&block.header().target())
        .map(chainwork::work_to_u64_saturating)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Open chain state with the easy REGTEST difficulty floor (0x207fffff), which
    /// matches the `bits` every test block uses. Production defaults to the hard
    /// testnet floor (0x1e0fffff) via `ChainState::new`, so tests must opt into
    /// regtest or their easy blocks would be rejected once the difficulty gate is
    /// wired in.
    fn regtest_chain_state(db: Arc<BlockchainDB>) -> Result<ChainState, StorageError> {
        ChainState::with_params(db, ChainParams::regtest())
    }

    /// Seed `g0(h0) <- a1(h1)` directly as the chain tip and return their hashes.
    /// Heights 0/1 carry a genesis checkpoint that process_block would reject for
    /// a custom block, so the shared prefix is seeded and only heights >=2 are
    /// fed through the accept path.
    fn seed_base_chain(db: &Arc<BlockchainDB>, bits: u32, tag0: u64) -> ([u8; 32], [u8; 32]) {
        let mut g0 = unique_coinbase_block_at([0u8; 32], 0, bits, tag0);
        g0.set_height(0);
        let g0 = mine(g0);
        let gh = g0.hash();
        db.store_block(&gh, &bincode::serialize(&g0).unwrap()).unwrap();
        let mut a1 = unique_coinbase_block_at(gh, 1, bits, tag0 + 1);
        a1.set_height(1);
        let a1 = mine(a1);
        let a1h = a1.hash();
        db.store_block(&a1h, &bincode::serialize(&a1).unwrap()).unwrap();
        db.store_block_height_index(0, &gh).unwrap();
        db.store_block_height_index(1, &a1h).unwrap();
        db.set_metadata(b"height", &1u64.to_be_bytes()).unwrap();
        db.set_metadata(b"best_hash", &a1h).unwrap();
        (gh, a1h)
    }

    #[tokio::test]
    async fn test_chain_reorganization() -> Result<(), StorageError> {
        // A heavier competing fork must replace the main chain. (The exhaustive
        // UTXO/index/difficulty checks live in
        // reorg_switches_to_heavier_branch_atomically; this is the focused
        // tip-switch assertion the legacy test intended, with real mined blocks.)
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 220);
        let mut cs = regtest_chain_state(db.clone())?;

        // Main chain a1 -> a2 (height 2).
        let a2 = mine(unique_coinbase_block_at(a1h, 2, bits, 222));
        assert!(cs.process_block(a2.clone()).await?);
        assert_eq!(cs.get_best_block_hash(), a2.hash());

        // A strictly heavier fork off a1: b2(h2), b3(h3). b2 ties a2 (no switch);
        // b3 makes the fork heavier and triggers the reorg.
        let b2 = mine(unique_coinbase_block_at(a1h, 2, bits, 232));
        let b3 = mine(unique_coinbase_block_at(b2.hash(), 3, bits, 233));
        assert!(!cs.process_block(b2.clone()).await?, "equal-work fork must not switch");
        assert!(cs.process_block(b3.clone()).await?, "heavier fork must trigger a reorg");
        assert_eq!(cs.get_best_block_hash(), b3.hash());
        assert_eq!(cs.get_height(), 3);
        Ok(())
    }

    #[tokio::test]
    async fn test_fork_validation() -> Result<(), StorageError> {
        // validate_block accepts a well-formed mined block and rejects one whose
        // proof-of-work does not meet its target. (The legacy test asserted a
        // fork-distance rejection, which no longer exists: see
        // `most_work_wins_at_any_depth`.)
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 240);
        let cs = regtest_chain_state(db.clone())?;

        // A valid mined coinbase block extending the tip passes validation.
        let mut valid = unique_coinbase_block_at(a1h, 2, bits, 242);
        valid.set_height(2);
        let valid = mine(valid);
        assert!(cs.validate_block(&valid)?, "a valid mined block must pass");

        // Breaking its proof-of-work (nonce that misses the target) is rejected.
        let mut bad_pow = valid.clone();
        while bad_pow.verify_proof_of_work() {
            bad_pow.increment_nonce();
        }
        assert!(
            !cs.validate_block(&bad_pow)?,
            "a block that fails its PoW target must be rejected"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_total_difficulty() -> Result<(), StorageError> {
        // A fresh chain reports zero work; extending it accumulates proof-of-work.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 250);
        let mut cs = regtest_chain_state(db.clone())?;
        assert_eq!(cs.get_total_difficulty(), 0, "no difficulty recorded yet");

        let a2 = mine(unique_coinbase_block_at(a1h, 2, bits, 252));
        assert!(cs.process_block(a2).await?);
        assert!(cs.get_total_difficulty() > 0, "extending the chain accumulates work");
        Ok(())
    }

    #[test]
    fn plan_disconnect_restores_spent_prevout() {
        // The reorg undo path must restore a spent prevout to its EXACT original
        // output and remove the output the disconnected tx created. This drives
        // plan_disconnect_block directly (no signatures), since the accept-path
        // signature check is covered separately; it is the only test that
        // exercises the non-coinbase restore logic.
        use crate::storage::reorg::ReorgOp;
        use supernova_core::types::transaction::{Transaction, TransactionInput, TransactionOutput};

        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());

        // Source tx S creates output O (value 7777) in a stored, height-indexed
        // block, so get_output_from_disconnected_block can resolve S:0.
        let source_in =
            TransactionInput::new([0u8; 32], 0xffff_ffff, b"source".to_vec(), 0xffff_ffff);
        let o = TransactionOutput::new(7777, vec![1, 2, 3]);
        let s = Transaction::new(1, vec![source_in], vec![o.clone()], 0);
        let s_txid = s.hash();
        let mut src_block = Block::new_with_params(1, [0u8; 32], vec![s], 0x207f_ffff);
        src_block.set_height(1);
        let src_hash = src_block.hash();
        db.store_block(&src_hash, &bincode::serialize(&src_block).unwrap())
            .unwrap();
        db.store_block_height_index(1, &src_hash).unwrap();
        db.set_metadata(b"height", &1u64.to_be_bytes()).unwrap();
        db.set_metadata(b"best_hash", &src_hash).unwrap();

        let cs = regtest_chain_state(db.clone()).unwrap();

        // Disconnected block D (height 2): tx T spends S:0 and creates output P.
        let spend_in = TransactionInput::new(s_txid, 0, b"sig".to_vec(), 0xffff_ffff);
        let p = TransactionOutput::new(7000, vec![4, 5, 6]);
        let t = Transaction::new(1, vec![spend_in], vec![p], 0);
        let t_txid = t.hash();
        let mut d = Block::new_with_params(1, src_hash, vec![t], 0x207f_ffff);
        d.set_height(2);

        let mut changes = ReorgChangeSet::new();
        let mut overlay = UtxoOverlay::default();
        cs.plan_disconnect_block(&d, &mut overlay, &mut changes).unwrap();

        // S:0 restored to its EXACT original output; T:0 removed; index dropped.
        assert!(
            changes.ops.contains(&ReorgOp::PutUtxo(
                create_utxo_key(&s_txid, 0),
                bincode::serialize(&o).unwrap()
            )),
            "spent prevout must be restored with its exact original output"
        );
        assert!(
            changes
                .ops
                .contains(&ReorgOp::DelUtxo(create_utxo_key(&t_txid, 0))),
            "the output the disconnected tx created must be removed"
        );
        assert!(
            changes
                .ops
                .contains(&ReorgOp::DelHeightIndex(2u64.to_be_bytes())),
            "the disconnected block's height index entry must be dropped"
        );
    }

    /// A *transient* DB read error during value-conservation must propagate as
    /// `Err` (retryable) — NOT collapse into `Ok(false)`, which the caller turns
    /// into a PERMANENT `mark_invalid`, wedging a node on an otherwise-valid block
    /// (consensus-divergence hazard). A genuinely-missing UTXO must still reject
    /// with `Ok(false)`, so the fix changes behavior for the DB-error case ONLY.
    #[test]
    fn db_read_error_propagates_not_permanent_reject() {
        use supernova_core::types::transaction::{
            Transaction, TransactionInput, TransactionOutput,
        };

        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());

        let prev_txid = [0x11u8; 32];
        // A block with a coinbase plus one non-coinbase tx that spends prev_txid:0.
        let coinbase = Transaction::new(
            1,
            vec![TransactionInput::new_coinbase(vec![0u8])],
            vec![TransactionOutput::new(50_000_000, vec![0x88, 0xac])],
            0,
        );
        let spend = Transaction::new(
            1,
            vec![TransactionInput::new(
                prev_txid,
                0,
                b"sig".to_vec(),
                0xffff_ffff,
            )],
            vec![TransactionOutput::new(1_000, vec![0xab; 4])],
            0,
        );
        let mut block =
            Block::new_with_params(1, [0u8; 32], vec![coinbase, spend], 0x207f_ffff);
        block.set_height(2);

        let cs = regtest_chain_state(db.clone()).unwrap();

        // (1) Genuinely-missing prevout: fail-closed reject — unchanged behavior.
        assert!(
            matches!(cs.check_block_value(&block), Ok(false)),
            "a genuinely-missing UTXO must still reject with Ok(false)"
        );

        // (2) Transient DB read error: store CORRUPT bytes under the prevout key so
        // `get_utxo`'s bincode::deserialize fails — a real fallible read error,
        // like a temporarily-unreadable page. The block is otherwise well-formed,
        // so the error MUST propagate as Err, not be conflated with invalidity.
        db.store_utxo(&prev_txid, 0, &[0xAB, 0xCD]).unwrap();
        assert!(
            matches!(cs.check_block_value(&block), Err(_)),
            "a transient DB read error must propagate as Err, not Ok(false)"
        );
    }

    /// End-to-end check of the accept-path wiring (audit Critical #1): the owner
    /// of a UTXO can spend it, but an attacker signing with their own key cannot
    /// — the signing key is bound to the spent output's script.
    #[tokio::test]
    async fn test_verify_transaction_authorization_binds_signing_key_to_utxo(
    ) -> Result<(), StorageError> {
        use supernova_core::crypto::quantum::QuantumKeyPair;
        use supernova_core::types::transaction::TransactionInput;

        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let chain_state = regtest_chain_state(db.clone())?;

        // Seed a UTXO locked to the owner.
        let (owner, owner_script) = owner_key();
        let prev_txid = [9u8; 32];
        let prevout = TransactionOutput::new(1_000_000, owner_script);
        db.store_utxo(&prev_txid, 0, &bincode::serialize(&prevout).unwrap())?;

        let spend = |kp: &QuantumKeyPair| -> Transaction {
            let inputs = vec![TransactionInput::new(prev_txid, 0, vec![], 0xffff_ffff)];
            let outputs = vec![TransactionOutput::new(900_000, vec![0xab; 34])];
            let mut tx = Transaction::new(2, inputs, outputs, 0);
            sign(kp, &mut tx, ChainParams::regtest(), &[prevout.clone()]);
            tx
        };

        // The owner can spend their own UTXO.
        assert!(
            chain_state
                .verify_transaction_authorization(&spend(&owner))
                .is_ok(),
            "owner's signed transaction must be authorized"
        );

        // An attacker signing with their own key cannot spend the owner's UTXO.
        let (attacker, _) = owner_key();
        assert!(
            chain_state
                .verify_transaction_authorization(&spend(&attacker))
                .is_err(),
            "attacker's key must NOT authorize spending the owner's UTXO"
        );

        Ok(())
    }

    // --- audit Critical #2: real proof-of-work chain-work accounting ---

    fn coinbase_block(prev: [u8; 32], bits: u32) -> Block {
        Block::new_with_params(1, prev, vec![Transaction::new_coinbase()], bits)
    }

    fn coinbase_block_at(prev: [u8; 32], bits: u32, height: u64) -> Block {
        let cb = Transaction::new(
            1,
            vec![supernova_core::types::TransactionInput::new_coinbase(
                supernova_core::types::coinbase::encode_height(height),
            )],
            vec![TransactionOutput::new(
                block_subsidy(height).max(1),
                supernova_core::types::witness_program::OutputDescriptor::p2pq_mldsa65(
                    &[0x11u8; 1952],
                )
                .expect("descriptor")
                .to_script_pubkey(),
            )],
            0,
        );
        Block::new_with_params(1, prev, vec![cb], bits)
    }

    /// Grind the nonce until the block satisfies its proof-of-work target. Cheap
    /// for the easy regtest-style `0x207f_ffff` target these tests use.
    fn mine(mut block: Block) -> Block {
        while !block.verify_proof_of_work() {
            block.increment_nonce();
        }
        block
    }

    #[test]
    fn block_work_is_independent_of_hash_grinding() {
        // Two blocks with identical difficulty `bits` but different nonces (hence
        // different hashes) MUST contribute identical work. This is exactly the
        // property the old `extract_target_from_block` (first 4 hash bytes)
        // violated, letting an attacker grind a tiny hash prefix to fake huge
        // work and reorg the chain at no cost.
        let bits = 0x207f_ffff; // valid, easy regtest-style target
        let b1 = coinbase_block([0u8; 32], bits);
        let mut b2 = coinbase_block([0u8; 32], bits);
        b2.increment_nonce();
        assert_ne!(b1.hash(), b2.hash(), "different nonces must give different hashes");
        assert_eq!(
            block_work(&b1).unwrap(),
            block_work(&b2).unwrap(),
            "work must depend only on the difficulty bits, not on the block hash"
        );
    }

    #[test]
    fn harder_bits_yield_more_work() {
        // Lower target (harder to mine) must be worth more proof-of-work.
        let easy = coinbase_block([0u8; 32], 0x207f_ffff);
        let hard = coinbase_block([0u8; 32], 0x1d00_ffff);
        assert!(
            block_work(&hard).unwrap() > block_work(&easy).unwrap(),
            "a harder target must contribute more chain work"
        );
    }

    #[test]
    fn invalid_bits_have_no_work() {
        // An over-range `bits` (e.g. u32::MAX) decodes to a zero target and must
        // be rejected — never awarded (would-be infinite) work.
        let bad = coinbase_block([0u8; 32], u32::MAX);
        assert!(block_work(&bad).is_err());
        assert_eq!(block_work_u64(&bad), 0);
    }

    // --- audit Critical #3: value conservation + coinbase subsidy cap ---

    /// A coinbase transaction paying exactly `amount` (smallest units).
    fn coinbase_paying(amount: u64) -> Transaction {
        use supernova_core::types::transaction::TransactionInput;
        Transaction::new(
            1,
            vec![TransactionInput::new_coinbase(vec![0u8])],
            vec![TransactionOutput::new(amount, vec![0x88, 0xac])],
            0,
        )
    }

    #[tokio::test]
    async fn coinbase_cap_rejects_overpay_and_allows_exact_subsidy() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let chain_state = regtest_chain_state(db)?;

        // Height 1 starts at the slow-start floor (1 SNV); height 5,760 reaches 50 SNV.
        let bits = 0x207f_ffff;
        let mut exact_h1 = Block::new_with_params(
            1,
            [0u8; 32],
            vec![coinbase_paying(block_subsidy(1))],
            bits,
        );
        exact_h1.header.height = 1;
        assert!(
            chain_state.check_block_value(&exact_h1)?,
            "a coinbase paying exactly the slow-start subsidy at height 1 must be accepted"
        );

        let mut over_h1 = Block::new_with_params(
            1,
            [0u8; 32],
            vec![coinbase_paying(block_subsidy(1) + 1)],
            bits,
        );
        over_h1.header.height = 1;
        assert!(
            !chain_state.check_block_value(&over_h1)?,
            "a coinbase paying one unit over the slow-start subsidy must be rejected"
        );

        let mut exact_full = Block::new_with_params(
            1,
            [0u8; 32],
            vec![coinbase_paying(5_000_000_000)],
            bits,
        );
        exact_full.header.height = 5_760;
        assert!(
            chain_state.check_block_value(&exact_full)?,
            "a coinbase paying 50 SNV at height 5,760 must be accepted"
        );

        let mut over_full = Block::new_with_params(
            1,
            [0u8; 32],
            vec![coinbase_paying(5_000_000_001)],
            bits,
        );
        over_full.header.height = 5_760;
        assert!(
            !chain_state.check_block_value(&over_full)?,
            "a coinbase paying one unit over 50 SNV at height 5,760 must be rejected"
        );

        // Genesis / coinbase-less block conserves value trivially.
        let empty = Block::new_with_params(1, [0u8; 32], vec![], bits);
        assert!(
            chain_state.check_block_value(&empty)?,
            "a block with no coinbase creates no value"
        );
        Ok(())
    }

    #[tokio::test]
    async fn value_conservation_rejects_inflated_outputs() -> Result<(), StorageError> {
        use supernova_core::types::transaction::TransactionInput;

        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let chain_state = regtest_chain_state(db.clone())?;

        // Owner key + a UTXO of 1_000_000 locked to it.
        let (owner, owner_script) = owner_key();
        let prev_txid = [3u8; 32];
        let prevout = TransactionOutput::new(1_000_000, owner_script);
        db.store_utxo(&prev_txid, 0, &bincode::serialize(&prevout).unwrap())?;

        // A correctly-signed spend creating `out_amount` from the 1_000_000 UTXO.
        let signed_spend = |out_amount: u64| -> Transaction {
            let inputs = vec![TransactionInput::new(prev_txid, 0, vec![], 0xffff_ffff)];
            let outputs = vec![TransactionOutput::new(out_amount, vec![0xab; 34])];
            let mut tx = Transaction::new(2, inputs, outputs, 0);
            sign(&owner, &mut tx, ChainParams::regtest(), &[prevout.clone()]);
            tx
        };

        // Creating MORE value than is spent must be rejected (minting).
        assert!(
            !chain_state
                .validate_transaction(&signed_spend(1_000_001))?,
            "a transaction whose outputs exceed its inputs must be rejected"
        );
        // Spending exactly, or leaving a fee, is allowed.
        assert!(
            chain_state
                .validate_transaction(&signed_spend(1_000_000))?,
            "a value-conserving transaction must be accepted"
        );
        assert!(
            chain_state
                .validate_transaction(&signed_spend(900_000))?,
            "a transaction leaving a fee must be accepted"
        );
        Ok(())
    }

    // --- #5: atomic chain reorganization ---

    /// A key and the output script it controls.
    fn owner_key() -> (supernova_core::crypto::quantum::QuantumKeyPair, Vec<u8>) {
        use supernova_core::crypto::quantum::{QuantumKeyPair, QuantumParameters, QuantumScheme};
        use supernova_core::types::witness_program::OutputDescriptor;
        let kp = QuantumKeyPair::generate(QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 3,
        })
        .expect("keypair");
        let script = OutputDescriptor::p2pq_mldsa65(&kp.public_key).unwrap().to_script_pubkey();
        (kp, script)
    }

    fn signature_of(
        kp: &supernova_core::crypto::quantum::QuantumKeyPair,
        tx: &Transaction,
        params: ChainParams,
        spent: &[TransactionOutput],
    ) -> supernova_core::types::transaction::TransactionSignatureData {
        let message = tx.signature_hash(params.network, spent).expect("sighash");
        supernova_core::types::transaction::TransactionSignatureData {
            scheme: supernova_core::types::transaction::SignatureSchemeType::Dilithium,
            security_level: kp.parameters.security_level,
            data: kp.sign(&message).expect("sign"),
            public_key: kp.public_key.clone(),
        }
    }

    fn sign(
        kp: &supernova_core::crypto::quantum::QuantumKeyPair,
        tx: &mut Transaction,
        params: ChainParams,
        spent: &[TransactionOutput],
    ) {
        let signature = signature_of(kp, tx, params, spent);
        tx.set_signature_data(signature);
    }

    /// Nothing in the header commits to coinbase `signature_data`
    /// (the txid strips it and the coinbase wtxid is fixed to zero), so any relayer
    /// can pad an honest block with megabytes of junk under the same hash. The padded
    /// copy is refused, and the honest block is still accepted afterwards.
    #[tokio::test]
    async fn padded_coinbase_is_refused_without_harming_the_honest_block(
    ) -> Result<(), StorageError> {
        use supernova_core::types::transaction::{SignatureSchemeType, TransactionSignatureData};
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 300);
        let mut cs = regtest_chain_state(db.clone())?;

        // The id of a version 2 coinbase covers neither its witness nor its signature data.
        let honest = |prev, height, tag, has_commitment: bool| {
            let mut block = unique_coinbase_block_at(prev, height, bits, tag);
            let mut input = block.transactions[0].inputs()[0].clone();
            let mut outputs = block.transactions[0].outputs().to_vec();
            if has_commitment {
                input.set_witness(vec![vec![0; 32]]);
                let script = block.witness_commitment_script(&[0; 32]);
                outputs.push(TransactionOutput::new(0, script));
            }
            block.transactions[0] = Transaction::new(2, vec![input], outputs, 0);
            mine(Block::new_with_params(1, prev, block.transactions, bits))
        };

        // A copy with signature data, and one with a witness that nothing commits to.
        let padded = |block: &Block| {
            let mut signature = block.clone();
            signature.transactions[0].set_signature_data(TransactionSignatureData {
                scheme: SignatureSchemeType::Dilithium,
                security_level: 2,
                data: vec![0xEE; 50_000],
                public_key: vec![],
            });
            let mut witness = block.clone();
            witness.transactions[0].inputs_mut()[0].set_witness(vec![vec![0xEE; 50_000]]);
            [signature, witness]
        };
        // Direct extension, side branch, and the block that triggers a reorg.
        let a2 = honest(a1h, 2, 302, false);
        let b2 = honest(a1h, 2, 312, true);
        let b3 = honest(b2.hash(), 3, 313, false);
        for (block, moves_tip) in [(&a2, true), (&b2, false), (&b3, true)] {
            // More often than the number of failures that blacklists a hash.
            for copy in (0..3).flat_map(|_| padded(block)) {
                assert_eq!(copy.hash(), block.hash(), "padding does not change the block hash");
                assert!(copy.verify_merkle_root(), "nor anything the header commits to");
                assert!(matches!(cs.process_block(copy).await, Err(StorageError::InvalidBlock)));
                assert!(!cs.has_block(&block.hash()));
            }
            assert_eq!(cs.process_block(block.clone()).await?, moves_tip);
        }
        assert_eq!(cs.get_best_block_hash(), b3.hash());
        Ok(())
    }

    /// A transaction that cannot be mined in the next block must not
    /// occupy mempool space for free.
    #[tokio::test]
    async fn mempool_admission_rejects_unminable_transactions() -> Result<(), StorageError> {
        use supernova_core::types::transaction::TransactionInput;
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let mut cs = ChainState::with_params(db.clone(), ChainParams::mainnet())?;
        cs.current_height = 108;
        let (owner, script) = owner_key();
        let prevout = TransactionOutput::new(1_000_000, script);
        let out = bincode::serialize(&prevout).unwrap();
        db.store_utxo(&[1u8; 32], 0, &out)?;
        db.store_utxo(&[2u8; 32], 0, &out)?;
        db.record_coinbase_height(&[2u8; 32], 10)?;

        let spend = |txid: [u8; 32], sequence: u32, lock_time: u32| {
            let mut tx = Transaction::new(
                2,
                vec![TransactionInput::new(txid, 0, vec![], sequence)],
                vec![TransactionOutput::new(900_000, vec![0xab; 34])],
                lock_time,
            );
            sign(&owner, &mut tx, ChainParams::mainnet(), &[prevout.clone()]);
            tx
        };

        assert!(cs.verify_transaction_authorization(&spend([1u8; 32], u32::MAX, 0)).is_ok());
        assert!(
            cs.verify_transaction_authorization(&spend([1u8; 32], 0, 109)).is_ok(),
            "locktime satisfied by the next block height is final"
        );
        assert!(
            cs.verify_transaction_authorization(&spend([1u8; 32], 0, 400_000_000)).is_err(),
            "height-locked transaction far in the future was admitted"
        );
        assert!(
            cs.verify_transaction_authorization(&spend([1u8; 32], 0, u32::MAX)).is_err(),
            "time-locked transaction far in the future was admitted"
        );
        assert!(
            cs.verify_transaction_authorization(&spend([2u8; 32], u32::MAX, 0)).is_err(),
            "coinbase with 99 confirmations was admitted"
        );
        cs.current_height = 109;
        assert!(cs.verify_transaction_authorization(&spend([2u8; 32], u32::MAX, 0)).is_ok());

        let coinbase = coinbase_paying(1);
        assert!(
            cs.verify_transaction_authorization(&coinbase).is_err(),
            "a loose coinbase is never relayable"
        );
        Ok(())
    }

    /// Authorization material that no input needs is attacker-supplied
    /// padding. A third party can attach it to someone else's transaction without
    /// changing the txid, dragging its fee rate to the floor and pinning it there.
    #[tokio::test]
    async fn mempool_admission_rejects_third_party_witness_padding() -> Result<(), StorageError> {
        use supernova_core::types::transaction::{encode_input_sig_witness, TransactionInput};
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let cs = regtest_chain_state(db.clone())?;
        let (owner, script) = owner_key();
        let (attacker, _) = owner_key();
        let spent = [TransactionOutput::new(1_000_000, script)];
        db.store_utxo(&[1u8; 32], 0, &bincode::serialize(&spent[0]).unwrap())?;
        let params = ChainParams::regtest();
        let unsigned = Transaction::new(
            2,
            vec![TransactionInput::new([1u8; 32], 0, vec![], u32::MAX)],
            vec![TransactionOutput::new(900_000, vec![0xab; 34])],
            0,
        );

        // (a) Input carries its own witness; attacker adds a redundant tx-level signature.
        let mut per_input = unsigned.clone();
        let witness = encode_input_sig_witness(&signature_of(&owner, &unsigned, params, &spent)).expect("encode");
        per_input.inputs_mut()[0].set_witness(vec![witness]);
        assert!(cs.verify_transaction_authorization(&per_input).is_ok());
        let mut padded = per_input.clone();
        padded.set_signature_data(signature_of(&attacker, &unsigned, params, &spent));
        assert_eq!(padded.hash(), per_input.hash());
        assert!(
            cs.verify_transaction_authorization(&padded).is_err(),
            "redundant tx-level signature from a stranger was admitted"
        );

        // (b) Tx-level signature authorizes the input; attacker adds an ignored witness item.
        let mut tx_level = unsigned.clone();
        tx_level.set_signature_data(signature_of(&owner, &unsigned, params, &spent));
        assert!(cs.verify_transaction_authorization(&tx_level).is_ok());
        let mut padded = tx_level.clone();
        padded.inputs_mut()[0].set_witness(vec![vec![0x5a; 30_000]]);
        assert_eq!(padded.hash(), tx_level.hash());
        assert!(
            cs.verify_transaction_authorization(&padded).is_err(),
            "ignored witness item was admitted"
        );
        Ok(())
    }

    /// Tracking the known forks runs on every reorg while the chain lock is
    /// held. It must not read blocks below the fork point.
    #[tokio::test]
    async fn a_reorg_reads_nothing_below_the_fork_point() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 320);
        let mut cs = regtest_chain_state(db.clone())?;
        // 11 blocks above the damaged ones, because median time past reads that many.
        let main = extend(&mut cs, a1h, 322, 15).await?;
        let side = mine(unique_coinbase_block_at(main[13].hash(), 16, bits, 390));
        assert!(!cs.process_block(side.clone()).await?);
        for block in &main[..3] {
            db.store_block(&block.hash(), b"unreadable")?;
        }
        drop(cs);
        drop(db);
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let mut cs = regtest_chain_state(db)?;
        let next = mine(unique_coinbase_block_at(side.hash(), 17, bits, 391));
        assert!(cs.process_block(next.clone()).await?);
        assert_eq!(cs.get_best_block_hash(), next.hash());
        Ok(())
    }

    /// Once a block is on disk as the tip it is the tip in memory too, whatever fails after
    /// that. Otherwise its children look like a fork of themselves.
    #[tokio::test]
    async fn a_failure_after_the_commit_does_not_lose_the_tip() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::with_config(
            temp_dir.path(),
            crate::storage::database::BlockchainDBConfig { use_bloom_filters: true, ..Default::default() },
        )?);
        let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
        let mut cs = regtest_chain_state(db.clone())?;
        let block = mine(unique_coinbase_block_at(a1h, 2, 0x207f_ffff, 1_000));
        db.poison_block_filter_for_test();
        assert!(cs.process_block(block.clone()).await.is_err());
        assert_eq!(db.get_metadata(b"best_hash")?.as_deref(), Some(&block.hash()[..]));
        assert_eq!(cs.get_best_block_hash(), block.hash());
        assert_eq!(cs.get_height(), 2);
        Ok(())
    }

    /// Junk from peers must not make a node whose chain stands still look healthy.
    #[tokio::test]
    async fn only_a_new_tip_resets_the_time_since_the_last_block() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
        let mut cs = regtest_chain_state(db)?;
        cs.last_block_time = SystemTime::now() - STALE_TIP_THRESHOLD * 2;
        let orphan = mine(unique_coinbase_block_at([7; 32], 9, 0x207f_ffff, 1));
        assert!(cs.process_block(orphan).await.is_err());
        assert!(cs.is_tip_stale());
        let next = mine(unique_coinbase_block_at(a1h, 2, 0x207f_ffff, 2));
        assert!(cs.process_block(next).await?);
        assert!(!cs.is_tip_stale());
        Ok(())
    }

    /// The height a peer claims is never used because the parent could not be read.
    #[tokio::test]
    async fn an_unreadable_parent_is_an_error() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let parent = [9; 32];
        BlockchainDB::new(temp_dir.path())?.store_block(&parent, b"unreadable")?;
        let cs = regtest_chain_state(Arc::new(BlockchainDB::new(temp_dir.path())?))?;
        let block = Block::new_with_params(1, parent, vec![], 0x207f_ffff);
        assert!(cs.expected_height(&block).is_err());
        Ok(())
    }

    /// Mine `count` blocks on `parent` (starting at height 2) and feed them to the chain one by one.
    async fn extend(
        cs: &mut ChainState,
        parent: [u8; 32],
        tag: u64,
        count: u64,
    ) -> Result<Vec<Block>, StorageError> {
        let blocks = branch_at(parent, 2, tag, count);
        for block in &blocks {
            assert!(cs.process_block(block.clone()).await?);
        }
        Ok(blocks)
    }

    /// `count` linked regtest blocks on top of `parent` starting at height 2.
    fn branch(parent: [u8; 32], tag: u64, count: u64) -> Vec<Block> {
        branch_at(parent, 2, tag, count)
    }

    /// `count` linked regtest blocks on top of `parent` starting at `start_height`.
    fn branch_at(parent: [u8; 32], start_height: u64, tag: u64, count: u64) -> Vec<Block> {
        let mut prev = parent;
        (0..count)
            .map(|i| {
                let block = mine(unique_coinbase_block_at(
                    prev,
                    start_height + i,
                    0x207f_ffff,
                    tag + i,
                ));
                prev = block.hash();
                block
            })
            .collect()
    }

    /// Everything that depends on which chain is active.
    fn active_state(db: &BlockchainDB) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut state = db.dump_active_state_for_test();
        // Written for every known block, active or not.
        state.retain(|(key, _)| !key.starts_with(b"metadata:blk_work:"));
        state
    }

    /// P-1: the chain with the most work wins at any depth. The old code refused forks more
    /// than 100 blocks deep, so a node on the wrong side of a long split stayed there.
    #[tokio::test]
    async fn most_work_wins_at_any_depth() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
        let mut cs = regtest_chain_state(db.clone())?;
        let ours = extend(&mut cs, a1h, 1_000, 120).await?;
        assert!(cs.take_tip_change().is_some());

        let theirs = branch(a1h, 5_000, 121);
        for block in &theirs[..120] {
            assert!(!cs.add_requested_block(block).await?, "less or equal work must not switch");
            assert_eq!(cs.get_best_block_hash(), ours[119].hash());
        }
        assert!(cs.take_tip_change().is_none());
        assert!(cs.add_requested_block(&theirs[120]).await?);
        assert_eq!(cs.get_best_block_hash(), theirs[120].hash());
        assert_eq!(cs.get_height(), 122);
        assert_eq!(cs.calculate_fork_metrics()["max_reorg_depth"], 120);

        let change = cs.take_tip_change().expect("the tip moved");
        let hashes = |blocks: &[Block]| blocks.iter().map(Block::hash).collect::<Vec<_>>();
        assert_eq!(change.connected, hashes(&theirs));
        let mut undone = hashes(&ours);
        undone.reverse();
        assert_eq!(change.disconnected, undone);
        Ok(())
    }

    /// P-1: a stranger cannot fill the disk with a cheap branch far below the tip, and trying
    /// must not blacklist the blocks: they may belong to a chain that turns out to be heavier.
    /// The check comes before the difficulty check, which reads a whole retarget period.
    #[tokio::test]
    async fn unrequested_cheap_branches_are_not_stored() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let (g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
        let mut cs = regtest_chain_state(db.clone())?;
        let ours = extend(&mut cs, a1h, 1_000, 110).await?;

        let deep = branch(a1h, 5_000, 112);
        let wrong_bits = mine(unique_coinbase_block_at(a1h, 2, 0x207f_fffe, 6_000));
        let other_genesis = mine(unique_coinbase_block_at([0; 32], 0, 0x207f_ffff, 6_001));
        assert_ne!(other_genesis.hash(), g);
        for block in [&deep[0], &wrong_bits, &other_genesis] {
            for _ in 0..5 {
                assert!(matches!(
                    cs.process_block(block.clone()).await,
                    Err(StorageError::UnrequestedFork)
                ));
            }
            assert!(!cs.has_block(&block.hash()));
            assert!(cs.invalid_block_tracker.get_invalid_block(&block.hash()).is_none());
        }
        // A recent fork is stored without being asked for.
        let recent = mine(unique_coinbase_block_at(ours[50].hash(), 53, 0x207f_ffff, 7_000));
        assert!(!cs.process_block(recent.clone()).await?);
        assert!(cs.has_block(&recent.hash()));

        for block in &deep {
            cs.add_requested_block(block).await?;
        }
        assert_eq!(cs.get_best_block_hash(), deep[111].hash());
        Ok(())
    }

    /// A reorg that is written in many steps leaves exactly the state that following the
    /// winning chain from the start does.
    #[tokio::test]
    async fn stepwise_reorg_equals_direct_sync() -> Result<(), StorageError> {
        let (dir_a, dir_b) = (tempdir().unwrap(), tempdir().unwrap());
        let db = Arc::new(BlockchainDB::new(dir_a.path())?);
        let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
        let mut cs = regtest_chain_state(db.clone())?;
        cs.reorg_step_bytes = 1;
        extend(&mut cs, a1h, 1_000, 12).await?;
        let theirs = branch(a1h, 5_000, 13);
        for block in &theirs {
            cs.process_block(block.clone()).await?;
        }
        assert_eq!(cs.get_best_block_hash(), theirs[12].hash());
        assert!(db.get_metadata(REORG_JOURNAL_KEY)?.is_none());

        let direct_db = Arc::new(BlockchainDB::new(dir_b.path())?);
        for hash in [_g, a1h] {
            let block = db.get_block(&hash)?.unwrap();
            direct_db.store_block(&hash, &bincode::serialize(&block).unwrap())?;
            direct_db.store_block_height_index(block.height(), &hash)?;
        }
        direct_db.set_metadata(b"height", &1u64.to_be_bytes())?;
        direct_db.set_metadata(b"best_hash", &a1h)?;
        let mut direct = regtest_chain_state(direct_db.clone())?;
        for block in &theirs {
            assert!(direct.process_block(block.clone()).await?);
        }
        assert_eq!(active_state(&db), active_state(&direct_db));
        Ok(())
    }

    /// A crash between two steps of a long reorg must not strand the node between chains.
    #[tokio::test]
    async fn interrupted_reorg_is_finished_on_restart() -> Result<(), StorageError> {
        for steps_before_crash in 1..=8 {
            let dir = tempdir().unwrap();
            let db = Arc::new(BlockchainDB::new(dir.path())?);
            let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
            let mut cs = regtest_chain_state(db.clone())?;
            cs.reorg_step_bytes = 1;
            let ours = extend(&mut cs, a1h, 1_000, 4).await?;
            cs.take_tip_change();
            let theirs = branch(a1h, 5_000, 5);
            for block in &theirs[..4] {
                assert!(!cs.process_block(block.clone()).await?);
            }
            db.fail_writes_after_for_test(Some(steps_before_crash));
            assert!(cs.process_block(theirs[4].clone()).await.is_err());
            db.fail_writes_after_for_test(None);
            // The state in memory follows what is on disk, and says so.
            assert_ne!(cs.get_best_block_hash(), ours[3].hash());
            assert_ne!(cs.get_best_block_hash(), theirs[4].hash());
            assert_eq!(cs.get_best_block_hash(), ChainState::read_tip(&db)?.1);
            assert!(cs.take_tip_change().is_some());
            assert!(db.get_metadata(REORG_JOURNAL_KEY)?.is_some());

            // Either a restart or the next block finishes it.
            if steps_before_crash % 2 == 0 {
                drop(cs);
                cs = regtest_chain_state(db.clone())?;
            } else {
                assert!(!cs.process_block(theirs[0].clone()).await?);
            }
            assert_eq!(cs.get_best_block_hash(), theirs[4].hash());
            assert!(db.get_metadata(REORG_JOURNAL_KEY)?.is_none());
            assert!(db.get_utxo(&ours[0].transactions()[0].hash(), 0)?.is_none());
            for block in &theirs {
                assert!(db.get_utxo(&block.transactions()[0].hash(), 0)?.is_some());
            }
        }
        Ok(())
    }

    /// What is on disk, as a state of `specs/MostWorkReorg.tla`. `branches` start at one block.
    fn model_state(
        db: &BlockchainDB,
        branches: [&[Block]; 3],
        stored: [usize; 3],
        bad: [usize; 3],
        up: bool,
    ) -> Result<String, StorageError> {
        // Branch and block number, both from 1. The block below the branches is in none.
        let place = |hash: &[u8]| {
            branches
                .iter()
                .enumerate()
                .find_map(|(i, branch)| {
                    let n = branch.iter().position(|block| block.hash() == hash)?;
                    Some((i + 1, n + 1))
                })
                .unwrap_or((0, 0))
        };
        let mut on = [0; 3];
        if let (branch @ 1.., n) = place(&ChainState::read_tip(db)?.1) {
            on[branch - 1] = n;
        }
        let ((to, to_h), (from, from_h)) = match db.get_metadata(REORG_JOURNAL_KEY)? {
            Some(journal) => (place(&journal[..32]), place(&journal[32..])),
            None => ((0, 0), (0, 0)),
        };
        Ok(format!(
            "\"state\":{{\"stored\":{stored:?},\"bad\":{bad:?},\"on\":{on:?},\
             \"journal\":{{\"to\":{to},\"toH\":{to_h},\"from\":{from},\"fromH\":{from_h}}},\
             \"up\":{up}}}}}"
        ))
    }

    /// `specs/MostWorkReorg.tla` describes this code only as long as the code takes the steps
    /// that the traces checked against it claim.
    #[tokio::test]
    async fn long_reorg_takes_the_steps_of_the_formal_model() -> Result<(), StorageError> {
        // Our branch has two blocks. The other has three, and in the second case its second
        // block pays too much. Each action is one write, except for "Retarget".
        let valid = &["Undo", "Undo", "Connect", "Connect", "Connect"][..];
        let invalid = &["Undo", "Undo", "Connect", "Undo", "Connect", "Connect"][..];
        let cases = [
            (0, valid, include_str!("../../../specs/traces/MostWorkReorg.crash_and_resume.jsonl")),
            (2, invalid, include_str!("../../../specs/traces/MostWorkReorg.invalid_block.jsonl")),
        ];
        for (bad, actions, recorded) in cases {
            let mut trace = Vec::new();
            for steps in 1..=actions.len() {
                let dir = tempdir().unwrap();
                let db = Arc::new(BlockchainDB::new(dir.path())?);
                let (_g, fork) = seed_base_chain(&db, 0x207f_ffff, 1);
                let mut cs = regtest_chain_state(db.clone())?;
                cs.reorg_step_bytes = 1;
                let a = extend(&mut cs, fork, 1_000, 2).await?;
                let b = if bad == 0 {
                    branch(fork, 5_000, 3)
                } else {
                    let mut b = branch(fork, 5_000, 1);
                    b.push(greedy_block(b[0].hash(), 3));
                    b.extend(branch_at(b[1].hash(), 4, 6_000, 1));
                    b
                };
                let state = |stored, up| {
                    model_state(&db, [&a, &b, &[]], [2, stored, 0], [0, bad, 0], up)
                };
                let mut received = vec![format!("{{{}", state(0, true)?)];
                for (i, block) in b[..2].iter().enumerate() {
                    assert!(!cs.process_block(block.clone()).await?);
                    received.push(format!("{{\"action\":\"ReceiveBlock\",{}", state(i + 1, true)?));
                }
                received.push(format!("{{\"action\":\"ReceiveBlock\",{}", state(3, true)?));
                if steps == 1 {
                    trace = received;
                }
                if steps < actions.len() {
                    db.fail_writes_after_for_test(Some(steps));
                    assert!(matches!(
                        cs.process_block(b[2].clone()).await,
                        Err(StorageError::DatabaseError(_))
                    ));
                    db.fail_writes_after_for_test(None);
                } else {
                    assert_eq!(cs.process_block(b[2].clone()).await.is_ok(), bad == 0);
                }
                // What a crash after this step would leave behind.
                let mut record = |action: &str, up| -> Result<(), StorageError> {
                    trace.push(format!("{{\"action\":\"{action}\",{}", state(3, up)?));
                    Ok(())
                };
                record(actions[steps - 1], true)?;
                if bad == 0 && steps == 2 {
                    record("Crash", false)?;
                    record("Restart", true)?;
                    record("Resume", true)?;
                }
                if bad != 0 && steps == 3 {
                    record("Retarget", true)?;
                }
            }
            assert_eq!(trace.join("\n"), recorded.trim_end());
        }
        Ok(())
    }

    /// A block at `height` whose coinbase claims one unit too much.
    fn greedy_block(parent: [u8; 32], height: u64) -> Block {
        let coinbase = Transaction::new(
            1,
            vec![supernova_core::types::transaction::TransactionInput::new_coinbase(
                supernova_core::types::coinbase::encode_height(height),
            )],
            vec![TransactionOutput::new(5_000_000_001, vec![0x88, 0xac])],
            0,
        );
        mine(Block::new_with_params(1, parent, vec![coinbase], 0x207f_ffff))
    }

    /// An invalid block in a heavier branch must cost the attacker the branch, not us the
    /// chain: the node ends on the valid chain with the most work.
    #[tokio::test]
    async fn invalid_block_in_a_heavier_branch_is_undone() -> Result<(), StorageError> {
        // The branch forks off 4 blocks below the tip. Its block at `bad` pays too much.
        for (bad, step_bytes) in [(0, 1), (2, 1), (2, usize::MAX), (4, 1), (5, 1), (5, usize::MAX)] {
            let dir = tempdir().unwrap();
            let db = Arc::new(BlockchainDB::new(dir.path())?);
            let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
            let mut cs = regtest_chain_state(db.clone())?;
            cs.reorg_step_bytes = step_bytes;
            let ours = extend(&mut cs, a1h, 1_000, 4).await?;
            let before = active_state(&db);

            let mut theirs = branch(a1h, 5_000, bad);
            let parent = theirs.last().map_or(a1h, Block::hash);
            let greedy_height = 2 + bad;
            let greedy = greedy_block(parent, greedy_height);
            theirs.push(greedy.clone());
            theirs.extend(branch_at(greedy.hash(), greedy_height + 1, 6_000, 7 - bad));
            // Blocks arrive out of the node's control, so store them all, then activate.
            for block in &theirs {
                let mut block = block.clone();
                block.set_height(cs.expected_height(&block).unwrap().unwrap());
                cs.store_block(&block)?;
            }
            let last = theirs.last().unwrap();
            assert!(matches!(
                cs.process_block(last.clone()).await,
                Err(StorageError::InvalidBlock)
            ));
            // Five or more valid blocks are more work than our four.
            if bad >= 5 {
                assert_eq!(cs.get_best_block_hash(), theirs[bad as usize - 1].hash());
            } else {
                assert_eq!(cs.get_best_block_hash(), ours[3].hash());
                assert_eq!(active_state(&db), before, "bad={bad} step={step_bytes}");
            }
            assert!(db.get_metadata(REORG_JOURNAL_KEY)?.is_none());
            for block in &theirs[bad as usize..] {
                assert!(cs.invalid_block_tracker.is_permanently_invalid(&block.hash()));
            }
            // The rest of the network keeps extending it; the node must not try again.
            let more = mine(unique_coinbase_block_at(
                last.hash(),
                2 + theirs.len() as u64,
                0x207f_ffff,
                7_000,
            ));
            assert!(matches!(
                cs.add_requested_block(&more).await,
                Err(StorageError::InvalidBlock)
            ));
        }
        Ok(())
    }

    /// The node may stop after storing a heavier branch and before switching to it. Seeing a
    /// block of it again must then switch.
    #[tokio::test]
    async fn a_known_heavier_branch_is_activated() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 1);
        let mut cs = regtest_chain_state(db.clone())?;
        extend(&mut cs, a1h, 1_000, 2).await?;
        let theirs = branch(a1h, 5_000, 3);
        for block in &theirs {
            let mut block = block.clone();
            block.set_height(cs.expected_height(&block).unwrap().unwrap());
            cs.store_block(&block)?;
        }
        assert!(!cs.process_block(theirs[1].clone()).await?, "equal work");
        assert!(cs.process_block(theirs[2].clone()).await?);
        assert_eq!(cs.get_best_block_hash(), theirs[2].hash());
        Ok(())
    }

    fn unique_coinbase_block_at(prev: [u8; 32], height: u64, bits: u32, tag: u64) -> Block {
        use supernova_core::types::transaction::{Transaction, TransactionInput, TransactionOutput};
        let mut script = supernova_core::types::coinbase::encode_height(height);
        script.extend_from_slice(&tag.to_le_bytes());
        let input = TransactionInput::new(
            [0u8; 32],
            0xffff_ffff,
            script,
            0xffff_ffff,
        );
        let reward = block_subsidy(height).max(1);
        let output = TransactionOutput::new(reward, vec![]);
        let coinbase = Transaction::new(1, vec![input], vec![output], 0);
        Block::new_with_params(1, prev, vec![coinbase], bits)
    }

    fn unique_coinbase_block(prev: [u8; 32], bits: u32, tag: u64) -> Block {
        unique_coinbase_block_at(prev, 0, bits, tag)
    }

    #[tokio::test]
    async fn reorg_switches_to_heavier_branch_atomically() -> Result<(), StorageError> {
        // A strictly heavier competing branch must atomically replace the main
        // chain: tip, height index, UTXO set, total difficulty, and the
        // persisted (reload-safe) height all switch to the new branch, and the
        // old branch's effects are fully unwound. The fork point is height 1 —
        // because height 0 carries a checkpoint — and every coinbase is
        // distinct so UTXO divergence between branches is observable.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let bits = 0x207f_ffff;

        // Seed the shared prefix g0(h0) <- a1(h1) directly: height 0 carries a
        // genesis checkpoint that process_block would reject for a custom block,
        // so only heights >= 2 are fed through the accept path.
        let mut g0 = unique_coinbase_block_at([0u8; 32], 0, bits, 100);
        g0.set_height(0);
        let g0 = mine(g0);
        let gh = g0.hash();
        db.store_block(&gh, &bincode::serialize(&g0).unwrap())?;
        let mut a1 = unique_coinbase_block_at(gh, 1, bits, 101);
        a1.set_height(1);
        let a1 = mine(a1);
        let a1h = a1.hash();
        db.store_block(&a1h, &bincode::serialize(&a1).unwrap())?;
        db.store_block_height_index(0, &gh)?;
        db.store_block_height_index(1, &a1h)?;
        db.set_metadata(b"height", &1u64.to_be_bytes())?;
        db.set_metadata(b"best_hash", &a1h)?;
        let w = block_work_u64(&g0); // all blocks share `bits`, so equal work
        db.store_metadata(b"total_difficulty", &bincode::serialize(&(2 * w)).unwrap())?;

        let mut cs = regtest_chain_state(db.clone())?;

        // Main chain extends a1: a2(h2), a3(h3) via the normal accept path.
        let a2 = mine(unique_coinbase_block_at(a1h, 2, bits, 2));
        let a3 = mine(unique_coinbase_block_at(a2.hash(), 3, bits, 3));
        let a2_cb = a2.transactions()[0].hash();
        let a3_cb = a3.transactions()[0].hash();
        assert!(cs.process_block(a2.clone()).await?);
        assert!(cs.process_block(a3.clone()).await?);

        // Pre-reorg baseline.
        assert_eq!(cs.get_height(), 3);
        assert_eq!(cs.get_best_block_hash(), a3.hash());
        assert!(db.get_utxo(&a2_cb, 0)?.is_some(), "main-chain coinbase present");

        // A strictly heavier fork off a1: b2(h2), b3(h3), b4(h4).
        let b2 = mine(unique_coinbase_block_at(a1h, 2, bits, 12));
        let b3 = mine(unique_coinbase_block_at(b2.hash(), 3, bits, 13));
        let b4 = mine(unique_coinbase_block_at(b3.hash(), 4, bits, 14));
        let (b2h, b3h, b4h) = (b2.hash(), b3.hash(), b4.hash());
        let b2_cb = b2.transactions()[0].hash();
        let b3_cb = b3.transactions()[0].hash();
        let b4_cb = b4.transactions()[0].hash();
        let (b2w, b3w, b4w) =
            (block_work_u64(&b2), block_work_u64(&b3), block_work_u64(&b4));

        assert!(db.get_utxo(&b2_cb, 0)?.is_none(), "fork coinbase not yet applied");

        // Forks at equal-or-lower cumulative work are stored but do not switch.
        assert!(!cs.process_block(b2.clone()).await?);
        assert!(!cs.process_block(b3.clone()).await?);
        // The fork now has strictly more work -> reorg.
        assert!(
            cs.process_block(b4.clone()).await?,
            "heavier fork must trigger a reorg"
        );

        // Tip + height switched to the new branch.
        assert_eq!(cs.get_best_block_hash(), b4h);
        assert_eq!(cs.get_height(), 4);

        // Height index resolves to the NEW branch for every reorged height.
        assert_eq!(db.get_block_hash_by_height(2)?, Some(b2h));
        assert_eq!(db.get_block_hash_by_height(3)?, Some(b3h));
        assert_eq!(db.get_block_hash_by_height(4)?, Some(b4h));

        // UTXO set reflects the new branch; the old branch is fully unwound.
        assert!(db.get_utxo(&a2_cb, 0)?.is_none(), "disconnected a2 coinbase removed");
        assert!(db.get_utxo(&a3_cb, 0)?.is_none(), "disconnected a3 coinbase removed");
        assert!(db.get_utxo(&b2_cb, 0)?.is_some(), "connected b2 coinbase added");
        assert!(db.get_utxo(&b3_cb, 0)?.is_some(), "connected b3 coinbase added");
        assert!(db.get_utxo(&b4_cb, 0)?.is_some(), "connected b4 coinbase added");

        // Total difficulty = cumulative PoW of the NEW best chain (genesis g0 at
        // height 0 is excluded by calculate_chain_work), proving no double-count
        // and no fork-block pollution carried over from the old metric.
        assert_eq!(
            cs.get_total_difficulty(),
            block_work_u64(&a1) + b2w + b3w + b4w,
            "total difficulty must equal the new best chain's cumulative work"
        );

        // The new height survives a reload (atomic big-endian metadata commit).
        let reloaded = regtest_chain_state(db.clone())?;
        assert_eq!(reloaded.get_height(), 4);
        assert_eq!(db.get_block_hash_by_height(4)?, Some(b4h));
        Ok(())
    }

    #[test]
    fn expected_height_is_derived_from_parent() {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let chain_state = regtest_chain_state(db.clone()).unwrap();

        // Genesis (null prev hash) is height 0.
        let genesis = Block::new_with_params(1, [0u8; 32], vec![], 0x207f_ffff);
        assert_eq!(chain_state.expected_height(&genesis).unwrap(), Some(0));

        // A stored parent at height 5 implies its child is height 6 — derived
        // from the parent, NOT from the child's (untrusted) wire height.
        let mut parent = Block::new_with_params(1, [9u8; 32], vec![], 0x207f_ffff);
        parent.set_height(5);
        db.store_block(&parent.hash(), &bincode::serialize(&parent).unwrap())
            .unwrap();
        let mut child = Block::new_with_params(1, parent.hash(), vec![], 0x207f_ffff);
        child.set_height(999); // lying wire height is ignored
        assert_eq!(chain_state.expected_height(&child).unwrap(), Some(6));

        // An unknown parent (orphan) cannot derive a height.
        let orphan = Block::new_with_params(1, [7u8; 32], vec![], 0x207f_ffff);
        assert_eq!(chain_state.expected_height(&orphan).unwrap(), None);
    }

    #[tokio::test]
    async fn process_block_stamps_derived_height_over_wire_claim() {
        // A block whose WIRE height lies must be accepted at its parent-derived
        // height, so the subsidy cap, the persisted tip, and the stored block all
        // reflect the real height — never the attacker's claim. Regression for
        // the fake-low-height inflation vector (a low claimed height would lift
        // the `block_subsidy` cap and let the coinbase mint extra coins).
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let mut chain_state = regtest_chain_state(db.clone()).unwrap();

        // Seed a tiny stored ancestry: genesis0 (height 0) <- parent (height 1).
        // These exist only for the chain-work walk and height derivation, so they
        // bypass validation (stored directly) and may be empty blocks.
        let genesis0 = Block::new_with_params(1, [0u8; 32], vec![], 0x207f_ffff);
        db.store_block(&genesis0.hash(), &bincode::serialize(&genesis0).unwrap())
            .unwrap();
        let mut parent = Block::new_with_params(1, genesis0.hash(), vec![], 0x207f_ffff);
        parent.set_height(1);
        db.store_block(&parent.hash(), &bincode::serialize(&parent).unwrap())
            .unwrap();
        chain_state.current_height = 1;
        chain_state.best_block_hash = parent.hash();

        // A valid coinbase child of `parent` that LIES about its height (claims 7
        // while the parent implies 2).
        let mut child = coinbase_block_at(parent.hash(), 0x207f_ffff, 2);
        child.set_height(7);
        let child = mine(child);
        let child_hash = child.hash();

        let accepted = chain_state
            .process_block(child)
            .await
            .expect("valid child of the tip must be accepted");
        assert!(accepted, "child extends the tip, so it must be accepted");

        // The tip height is the DERIVED 2, never the claimed 7.
        assert_eq!(
            chain_state.get_height(),
            2,
            "tip must use the parent-derived height, not the wire claim"
        );
        // The STORED block also carries the derived height, so its own children
        // derive correctly and the subsidy cap can never read the wire lie.
        let stored = db.get_block(&child_hash).unwrap().unwrap();
        assert_eq!(stored.height(), 2, "stored block height must be derived");
    }

    #[tokio::test]
    async fn direct_extension_populates_height_index() {
        // Accepting a block that extends the tip must record (height -> hash) so
        // get_block_hash_by_height resolves. The index was previously never
        // written by any production path, so every height lookup returned None.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let mut chain_state = regtest_chain_state(db.clone()).unwrap();

        // Seed a stored ancestry genesis0(0) <- parent(1) and point the tip at it.
        let genesis0 = Block::new_with_params(1, [0u8; 32], vec![], 0x207f_ffff);
        db.store_block(&genesis0.hash(), &bincode::serialize(&genesis0).unwrap())
            .unwrap();
        let mut parent = Block::new_with_params(1, genesis0.hash(), vec![], 0x207f_ffff);
        parent.set_height(1);
        db.store_block(&parent.hash(), &bincode::serialize(&parent).unwrap())
            .unwrap();
        chain_state.current_height = 1;
        chain_state.best_block_hash = parent.hash();

        // Extend the tip with a valid mined coinbase block (derived height 2).
        let child = mine(coinbase_block_at(parent.hash(), 0x207f_ffff, 2));
        let child_hash = child.hash();
        assert!(chain_state.process_block(child).await.unwrap());

        assert_eq!(
            db.get_block_hash_by_height(2).unwrap(),
            Some(child_hash),
            "a direct-extension accept must index (height -> hash)"
        );
    }

    #[test]
    fn backfill_rebuilds_height_index_idempotently() {
        // An older DB with blocks + height/best_hash metadata but an EMPTY height
        // index must be repaired on startup by ChainState::new, and the repair
        // must be idempotent and follow the best chain — never orphan blocks.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());

        // Store a 3-block best chain (heights 0,1,2) linked by prev_block_hash,
        // directly (bypassing the index), then set the tip metadata.
        let mut g = Block::new_with_params(1, [0u8; 32], vec![], 0x207f_ffff);
        g.set_height(0);
        let gh = g.hash();
        db.store_block(&gh, &bincode::serialize(&g).unwrap()).unwrap();
        let mut b1 = Block::new_with_params(1, gh, vec![], 0x207f_ffff);
        b1.set_height(1);
        let h1 = b1.hash();
        db.store_block(&h1, &bincode::serialize(&b1).unwrap()).unwrap();
        let mut b2 = Block::new_with_params(1, h1, vec![], 0x207f_ffff);
        b2.set_height(2);
        let h2 = b2.hash();
        db.store_block(&h2, &bincode::serialize(&b2).unwrap()).unwrap();
        db.set_metadata(b"height", &2u64.to_be_bytes()).unwrap();
        db.set_metadata(b"best_hash", &h2).unwrap();

        // The index starts empty.
        assert_eq!(db.get_block_hash_by_height(2).unwrap(), None);

        // ChainState::new triggers the guarded one-time backfill.
        let _chain_state = regtest_chain_state(db.clone()).unwrap();
        assert_eq!(db.get_block_hash_by_height(0).unwrap(), Some(gh));
        assert_eq!(db.get_block_hash_by_height(1).unwrap(), Some(h1));
        assert_eq!(db.get_block_hash_by_height(2).unwrap(), Some(h2));

        // An orphan at the SAME height as genesis, off the best chain, must not
        // shadow the canonical mapping — the walk follows parent links, never
        // blocks.iter() — and re-running is idempotent (same count).
        let mut orphan = Block::new_with_params(1, [0xaa; 32], vec![], 0x207f_ffff);
        orphan.set_height(0);
        db.store_block(&orphan.hash(), &bincode::serialize(&orphan).unwrap())
            .unwrap();
        let n1 = db.backfill_height_index(&h2).unwrap();
        let n2 = db.backfill_height_index(&h2).unwrap();
        assert_eq!(n1, 3, "backfill indexes exactly the 3 best-chain blocks");
        assert_eq!(n2, 3, "backfill is idempotent");
        assert_eq!(
            db.get_block_hash_by_height(0).unwrap(),
            Some(gh),
            "height 0 stays genesis, not the same-height orphan"
        );
    }

    #[tokio::test]
    async fn validate_block_rejects_easy_bits() {
        // A block claiming difficulty EASIER than the floor must be rejected even
        // though it satisfies its own (trivial) target. Regtest floor is
        // 0x207fffff; 0x20ffffff decodes to a larger (easier) target.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 300);
        let mut cs = regtest_chain_state(db.clone()).unwrap();

        let easy = mine(unique_coinbase_block_at(a1h, 2, 0x20ff_ffff, 301));
        assert!(
            cs.process_block(easy).await.is_err(),
            "a block easier than the pow_limit floor must be rejected"
        );

        // A correctly-difficultied block at the same height IS accepted, proving
        // the gate rejects only the easy one, not all blocks.
        let ok_block = mine(unique_coinbase_block_at(a1h, 2, 0x207f_ffff, 302));
        assert!(
            cs.process_block(ok_block).await.unwrap(),
            "a floor-difficulty block must be accepted"
        );
    }

    /// Remembering an invalid block takes memory and may push out an older entry, so a block
    /// must carry the work of a real one before that happens.
    #[tokio::test]
    async fn blocks_without_real_work_are_not_remembered() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let (_g, a1h) = seed_base_chain(&db, 0x207f_ffff, 300);
        let mut cs = regtest_chain_state(db)?;
        cs.invalid_block_tracker
            .mark_permanently_invalid([5; 32], InvalidationReason::ParentInvalid, None)
            .unwrap();

        let easy = mine(unique_coinbase_block_at(a1h, 2, 0x20ff_ffff, 301));
        let easy_child = mine(unique_coinbase_block_at([5; 32], 2, 0x20ff_ffff, 302));
        let no_work = (303..)
            .map(|tag| unique_coinbase_block_at([5; 32], 2, 0x207f_ffff, tag))
            .find(|block| !block.verify_proof_of_work())
            .unwrap();
        for block in [easy, easy_child, no_work] {
            assert!(cs.process_block(block.clone()).await.is_err());
            assert!(!cs.invalid_block_tracker.is_invalid(&block.hash()));
        }
        let child = mine(unique_coinbase_block_at([5; 32], 2, 0x207f_ffff, 400));
        assert!(cs.process_block(child.clone()).await.is_err());
        assert!(cs.invalid_block_tracker.is_invalid(&child.hash()));
        Ok(())
    }

    #[tokio::test]
    async fn validate_block_enforces_bip34_coinbase_height() {
        use supernova_core::types::transaction::TransactionInput;
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 305);
        let mut cs = regtest_chain_state(db.clone()).unwrap();

        // Wrong height encoded in coinbase (encodes 3 at height 2) -> rejected.
        let wrong_height = mine(unique_coinbase_block_at(a1h, 3, bits, 1));
        assert!(
            cs.process_block(wrong_height).await.is_err(),
            "coinbase committing to wrong height must be rejected"
        );

        // Missing/non-canonical height encoding -> rejected.
        let non_minimal_cb = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(vec![0x02, 0x02, 0x00])],
            vec![TransactionOutput::new(block_subsidy(2), vec![])],
            0,
        );
        let non_minimal = mine(Block::new_with_params(1, a1h, vec![non_minimal_cb], bits));
        assert!(
            cs.process_block(non_minimal).await.is_err(),
            "non-minimal BIP-34 height encoding must be rejected"
        );

        // Oversized (>100 bytes) coinbase script -> rejected.
        let mut long_script = supernova_core::types::coinbase::encode_height(2);
        long_script.resize(101, b'z');
        let oversized_cb = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(long_script)],
            vec![TransactionOutput::new(block_subsidy(2), vec![])],
            0,
        );
        let oversized = mine(Block::new_with_params(1, a1h, vec![oversized_cb], bits));
        assert!(
            cs.process_block(oversized).await.is_err(),
            "coinbase script exceeding 100 bytes must be rejected"
        );

        // Exact matching height -> accepted.
        let good = mine(unique_coinbase_block_at(a1h, 2, bits, 2));
        assert!(cs.process_block(good).await.unwrap());
    }

    #[tokio::test]
    async fn validate_block_rejects_wrong_bits_at_retarget_boundary() {
        // At a retarget boundary the chain requires a recomputed difficulty; a
        // block that ignores the retarget and keeps the parent's bits is rejected.
        // A tiny 4-block interval makes the boundary cheap to reach, and the fast
        // (near-instant) test blocks make the required difficulty rise above the
        // parent's bits — so the boundary path is exercised without expensive
        // mining at the harder target.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 310);
        let params = ChainParams {
            retarget: RetargetParams {
                target_block_time: 30,
                interval: 4,
                pow_limit_bits: bits,
                lwma_window: 0,
            },
            ..ChainParams::regtest()
        };
        let mut cs = ChainState::with_params(db.clone(), params).unwrap();

        // Heights 2 and 3 are off-boundary (interval 4): difficulty is unchanged,
        // so a block keeping `bits` is accepted.
        let a2 = mine(unique_coinbase_block_at(a1h, 2, bits, 312));
        assert!(cs.process_block(a2.clone()).await.unwrap());
        let a3 = mine(unique_coinbase_block_at(a2.hash(), 3, bits, 313));
        assert!(cs.process_block(a3.clone()).await.unwrap());

        // Height 4 IS a boundary -> the required difficulty rises, so a block
        // still claiming `bits` is rejected.
        let a4 = mine(unique_coinbase_block_at(a3.hash(), 4, bits, 314));
        assert!(
            cs.process_block(a4).await.is_err(),
            "a boundary block that ignores the required retarget must be rejected"
        );
    }

    #[tokio::test]
    async fn validate_block_enforces_bip54_period_end_not_before_start() {
        // BIP-54 second retarget time rule: on a non-regtest chain with interval 4,
        // block 3 (period end) must not carry a timestamp earlier than block 0 (period start),
        // even if block 3's timestamp is strictly above the median-time-past of blocks 0..=2.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_fffe; // non-regtest pow_limit_bits so strict time rules apply
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let start_ts = now - 500;

        let mut g = unique_coinbase_block_at([0u8; 32], 0, bits, 410);
        g.header.set_timestamp(start_ts);
        let g = mine(g);
        let params = ChainParams {
            retarget: RetargetParams {
                target_block_time: 30,
                interval: 4,
                pow_limit_bits: bits,
                lwma_window: 0,
            },
            ..ChainParams::regtest()
        };
        let mut cs = ChainState::with_params(db.clone(), params).unwrap();
        cs.initialize_with_genesis(g.clone()).unwrap();

        // Blocks 1 and 2 are backdated earlier than block 0 (legal individually since
        // block 0 alone gives MTP = start_ts for block 1? Make block 1 > start_ts and
        // wait: MTP of [start_ts] is start_ts, so to make MTP(0..=2) < start_ts we build
        // period 1 at heights 4..=7 where block 4 has a high timestamp and blocks 5, 6
        // drop back down above MTP!).
        let mut b1 = unique_coinbase_block_at(g.hash(), 1, bits, 411);
        b1.header.set_timestamp(start_ts + 10);
        let b1 = mine(b1);
        assert!(cs.process_block(b1.clone()).await.unwrap());

        let mut b2 = unique_coinbase_block_at(b1.hash(), 2, bits, 412);
        b2.header.set_timestamp(start_ts + 20);
        let b2 = mine(b2);
        assert!(cs.process_block(b2.clone()).await.unwrap());

        let mut b3 = unique_coinbase_block_at(b2.hash(), 3, bits, 413);
        b3.header.set_timestamp(start_ts + 90);
        let b3 = mine(b3);
        assert!(cs.process_block(b3.clone()).await.unwrap());

        // Block 4 starts period 1 with a jumped timestamp (start_ts + 400).
        let period1_bits = cs.get_difficulty_target();
        let mut b4 = unique_coinbase_block_at(b3.hash(), 4, period1_bits, 414);
        b4.header.set_timestamp(start_ts + 400);
        let b4 = mine(b4);
        assert!(cs.process_block(b4.clone()).await.unwrap());

        // Blocks 5 and 6 have timestamps above MTP (~start_ts + 20..90) but below b4 (start_ts + 400).
        let mut b5 = unique_coinbase_block_at(b4.hash(), 5, period1_bits, 415);
        b5.header.set_timestamp(start_ts + 100);
        let b5 = mine(b5);
        assert!(cs.process_block(b5.clone()).await.unwrap());

        let mut b6 = unique_coinbase_block_at(b5.hash(), 6, period1_bits, 416);
        b6.header.set_timestamp(start_ts + 110);
        let b6 = mine(b6);
        assert!(cs.process_block(b6.clone()).await.unwrap());

        // Now next_block_min_time() for period-end block 7 MUST be >= b4.timestamp() (start_ts + 400).
        assert!(
            cs.next_block_min_time().unwrap() >= start_ts + 400,
            "next_block_min_time must enforce BIP-54 period-end >= period-start floor"
        );

        // Block 7 (height 7 % 4 == 3, period end) dated start_ts + 200 is > MTP (~start_ts + 100),
        // yet < period 1 start (start_ts + 400) -> MUST be rejected!
        let mut bad_b7 = unique_coinbase_block_at(b6.hash(), 7, period1_bits, 417);
        bad_b7.header.set_timestamp(start_ts + 200);
        let bad_b7 = mine(bad_b7);
        assert!(
            cs.process_block(bad_b7).await.is_err(),
            "period-end block earlier than period start must be rejected"
        );

        // Block 7 dated start_ts + 400 (>= period 1 start and > MTP) -> MUST be accepted!
        let mut good_b7 = unique_coinbase_block_at(b6.hash(), 7, period1_bits, 418);
        good_b7.header.set_timestamp(start_ts + 400);
        let good_b7 = mine(good_b7);
        assert!(
            cs.process_block(good_b7).await.unwrap(),
            "period-end block at or after period start must be accepted"
        );
    }

    /// Damaged metadata must stop the node, not turn into "height 0".
    #[test]
    fn damaged_tip_metadata_is_an_error() {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        db.store_metadata(b"height", &[1, 2]).unwrap();
        assert!(db.get_height().is_err());
        assert!(regtest_chain_state(db.clone()).is_err());
        db.store_metadata(b"height", &3u64.to_be_bytes()).unwrap();
        db.store_metadata(b"best_hash", &[1, 2]).unwrap();
        assert!(regtest_chain_state(db).is_err());
    }

    #[tokio::test]
    async fn validate_block_rejects_out_of_range_timestamps() {
        // A block dated before median-time-past, or more than 2h in the future,
        // must be rejected. (Timestamp is part of the PoW hash, so each block's
        // timestamp is set BEFORE mining.)
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_ffff;
        let (_g, a1h) = seed_base_chain(&db, bits, 320);
        let mut cs = regtest_chain_state(db.clone()).unwrap();

        let a2 = mine(unique_coinbase_block_at(a1h, 2, bits, 322));
        assert!(cs.process_block(a2.clone()).await.unwrap());

        // Backdated (timestamp 1, far below the recent ancestors) -> rejected.
        let mut backdated = unique_coinbase_block_at(a2.hash(), 3, bits, 323);
        backdated.header.set_timestamp(1);
        let backdated = mine(backdated);
        assert!(
            cs.process_block(backdated).await.is_err(),
            "a block below median-time-past must be rejected"
        );

        // More than 2h in the future -> rejected by the relay ceiling.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut future = unique_coinbase_block_at(a2.hash(), 3, bits, 324);
        future.header.set_timestamp(now + 3 * 60 * 60);
        let future = mine(future);
        assert!(
            cs.process_block(future).await.is_err(),
            "a block more than 2h in the future must be rejected"
        );

        // A well-timed block at the same height IS accepted.
        let good = mine(unique_coinbase_block_at(a2.hash(), 3, bits, 325));
        assert!(
            cs.process_block(good).await.unwrap(),
            "a block with a current timestamp must be accepted"
        );
    }

    #[test]
    fn prune_fork_points_ages_out_stale_entries() {
        // header_timestamp must reflect each block's real header timestamp so
        // prune_fork_points can age fork points against the 24h window. The old
        // stub returned `now - 3600` for every block, so age was always ~1h and
        // NOTHING was ever pruned (unbounded growth). Here a fork point on a
        // >24h-old block is dropped while one on a fresh block is retained.
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_ffff;
        let mut cs = regtest_chain_state(db.clone()).unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // Stale: header timestamp two days in the past -> age > 86400 -> pruned.
        let mut stale = unique_coinbase_block([0u8; 32], bits, 400);
        stale.header.set_timestamp(now - 2 * 86400);
        let stale = mine(stale);
        let stale_hash = stale.hash();
        db.store_block(&stale_hash, &bincode::serialize(&stale).unwrap())
            .unwrap();

        // Fresh: header timestamp now -> age ~0 -> retained.
        let mut fresh = unique_coinbase_block([0u8; 32], bits, 401);
        fresh.header.set_timestamp(now);
        let fresh = mine(fresh);
        let fresh_hash = fresh.hash();
        db.store_block(&fresh_hash, &bincode::serialize(&fresh).unwrap())
            .unwrap();

        cs.fork_points.insert(stale_hash);
        cs.fork_points.insert(fresh_hash);

        cs.prune_fork_points().unwrap();

        assert!(
            !cs.fork_points.contains(&stale_hash),
            "a fork point older than 24h must be pruned"
        );
        assert!(
            cs.fork_points.contains(&fresh_hash),
            "a recent fork point must be retained"
        );
    }

    #[tokio::test]
    async fn coinbase_maturity_enforced_on_non_regtest_chain() -> Result<(), StorageError> {
        use supernova_core::types::transaction::TransactionInput;

        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let mut cs = ChainState::with_params(db.clone(), ChainParams::mainnet())?;

        let (owner, owner_script) = owner_key();
        let cb_txid = [0x42u8; 32];
        let spent = [TransactionOutput::new(5_000_000_000, owner_script)];
        db.store_utxo(&cb_txid, 0, &bincode::serialize(&spent[0]).unwrap())?;
        db.record_coinbase_height(&cb_txid, 10)?;

        let mut spend = Transaction::new(
            2,
            vec![TransactionInput::new(cb_txid, 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(4_999_000_000, vec![0xaa; 34])],
            0,
        );
        sign(&owner, &mut spend, ChainParams::mainnet(), &spent);

        // At current_height = 108 -> spending height = 109 (99 confirmations < 100): MUST reject
        cs.current_height = 108;
        assert!(
            !cs.validate_transaction(&spend)?,
            "coinbase with 99 confirmations must be rejected on mainnet"
        );

        // At current_height = 109 -> spending height = 110 (100 confirmations): MUST accept
        cs.current_height = 109;
        assert!(
            cs.validate_transaction(&spend)?,
            "coinbase with 100 confirmations must be accepted on mainnet"
        );

        Ok(())
    }

    /// P0-2 regression: disconnecting a block with an intra-block parent->child tx chain
    /// (Tx1 creates O1, Tx2 spends O1 to create O2) must NOT resurrect O1 into sled UTXOs.
    #[tokio::test]
    async fn reorg_intra_block_tx_chain_does_not_resurrect_spent_utxo() -> Result<(), StorageError> {
        use supernova_core::types::block::BlockHeader;
        use supernova_core::types::transaction::TransactionInput;

        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path())?);
        let mut cs = ChainState::with_params(db.clone(), ChainParams::regtest())?;

        let base_bits = RetargetParams::regtest().pow_limit_bits;
        let base_ts = 1_750_000_000u64;

        let mine = |height: u64, prev: [u8; 32], ts: u64, bits: u32, mut txs: Vec<Transaction>| -> Block {
            let has_witness = txs
                .iter()
                .skip(1)
                .any(|tx| tx.signature_data().is_some() || tx.has_witness());
            if has_witness {
                let tmp = Block::new(
                    BlockHeader::new(1, prev, [0u8; 32], ts, bits, 0),
                    txs.clone(),
                );
                let commitment_script = tmp.witness_commitment_script(&[0u8; 32]);
                let mut cb_ins = txs[0].inputs().to_vec();
                cb_ins[0].set_witness(vec![vec![0u8; 32]]);
                let mut cb_outs = txs[0].outputs().to_vec();
                cb_outs.push(TransactionOutput::new(0, commitment_script));
                txs[0] = Transaction::new(
                    txs[0].version(),
                    cb_ins,
                    cb_outs,
                    txs[0].lock_time(),
                );
            }
            let mut b = Block::new(
                BlockHeader::new(1, prev, [0u8; 32], ts, bits, 0),
                txs,
            );
            b.set_height(height);
            b.header.merkle_root = b.calculate_merkle_root();
            for nonce in 0u32..=u32::MAX {
                b.header.nonce = nonce;
                if b.header.meets_target() {
                    return b;
                }
            }
            panic!("failed to mine test block");
        };

        let (key, pub_script) = owner_key();

        // Genesis with spendable coinbase output
        let gen_cb = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(vec![0])],
            vec![TransactionOutput::new(5_000_000_000, pub_script.clone())],
            0,
        );
        let gen_cb_hash = gen_cb.hash();
        let genesis = mine(0, [0u8; 32], base_ts, base_bits, vec![gen_cb]);
        let genesis_hash = genesis.hash();
        cs.initialize_with_genesis(genesis)?;
        assert!(db.get_utxo_height(&gen_cb_hash, 0)?.is_some());
        assert!(db.get_metadata(&block_work_meta_key(&genesis_hash))?.is_some());

        // Advance 100 blocks so genesis coinbase satisfies 100-block maturity at height 101.
        let mut fork_base_hash = genesis_hash;
        for height in 1..=100u64 {
            let bits = cs.get_difficulty_target();
            let cb = Transaction::new(
                2,
                vec![TransactionInput::new_coinbase(
                    supernova_core::types::coinbase::encode_height(height),
                )],
                vec![TransactionOutput::new(block_subsidy(height), pub_script.clone())],
                0,
            );
            let blk = mine(height, fork_base_hash, base_ts + height * 30, bits, vec![cb]);
            fork_base_hash = blk.hash();
            assert!(cs.add_block_checked(&blk).await?);
        }

        // Block 101A (will be rolled back): contains Tx1 (spends gen_cb -> creates O1)
        // AND Tx2 (spends O1 -> creates O2) in the SAME block.
        let mut tx1 = Transaction::new(
            2,
            vec![TransactionInput::new(gen_cb_hash, 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(4_900_000_000, pub_script.clone())],
            0,
        );
        sign(
            &key,
            &mut tx1,
            ChainParams::regtest(),
            &[TransactionOutput::new(5_000_000_000, pub_script.clone())],
        );
        let tx1_hash = tx1.hash();

        let mut tx2 = Transaction::new(
            2,
            vec![TransactionInput::new(tx1_hash, 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(4_800_000_000, pub_script.clone())],
            0,
        );
        sign(
            &key,
            &mut tx2,
            ChainParams::regtest(),
            &[TransactionOutput::new(4_900_000_000, pub_script.clone())],
        );
        let tx2_hash = tx2.hash();

        let bits_101 = cs.get_difficulty_target();
        let mut cb1a_script = supernova_core::types::coinbase::encode_height(101);
        cb1a_script.push(0xaa);
        let cb1a = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(cb1a_script)],
            vec![TransactionOutput::new(block_subsidy(101) + 200_000_000, pub_script.clone())],
            0,
        );
        let blk1a = mine(101, fork_base_hash, base_ts + 101 * 30, bits_101, vec![cb1a, tx1, tx2]);
        assert!(cs.add_block_checked(&blk1a).await?);
        assert!(db.get_utxo(&gen_cb_hash, 0)?.is_none());
        assert!(db.get_utxo(&tx1_hash, 0)?.is_none());
        assert!(db.get_utxo(&tx2_hash, 0)?.is_some());

        // Competing heavier fork: Block 101B + Block 102B from height 100
        let mut cb1b_script = supernova_core::types::coinbase::encode_height(101);
        cb1b_script.push(0xbb);
        let cb1b = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(cb1b_script)],
            vec![TransactionOutput::new(block_subsidy(101), pub_script.clone())],
            0,
        );
        let blk1b = mine(101, fork_base_hash, base_ts + 101 * 30 + 5, bits_101, vec![cb1b]);
        let blk1b_hash = blk1b.hash();
        // Equal work -> does not switch yet
        assert!(!cs.add_block_checked(&blk1b).await?);

        let mut cb2b_script = supernova_core::types::coinbase::encode_height(102);
        cb2b_script.push(0xbb);
        let cb2b = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(cb2b_script)],
            vec![TransactionOutput::new(block_subsidy(102), pub_script)],
            0,
        );
        let blk2b = mine(102, blk1b_hash, base_ts + 102 * 30 + 5, bits_101, vec![cb2b]);
        let blk2b_hash = blk2b.hash();
        // Heavier work -> triggers atomic reorg disconnecting blk1a and connecting blk1b + blk2b
        assert!(cs.add_block_checked(&blk2b).await?);
        assert_eq!(cs.get_best_block_hash(), blk2b_hash);

        // CRITICAL INVARIANT:
        // 1. Original genesis output (external pre-block UTXO) MUST be restored.
        assert!(
            db.get_utxo(&gen_cb_hash, 0)?.is_some(),
            "external UTXO spent by rolled-back block must be restored"
        );
        // 2. Intra-block output O1 (tx1:0) MUST NOT be resurrected!
        assert!(
            db.get_utxo(&tx1_hash, 0)?.is_none(),
            "intra-block output O1 must NEVER be resurrected on reorg rollback"
        );
        // 3. Final output O2 (tx2:0) MUST be removed!
        assert!(
            db.get_utxo(&tx2_hash, 0)?.is_none(),
            "rolled-back output O2 must be removed"
        );

        // 4. Persisted O(1) chain work survives fresh ChainState reload with empty RAM map.
        let reloaded = ChainState::with_params(db.clone(), ChainParams::regtest())?;
        assert!(reloaded.chain_work.is_empty());
        let expected_work = cs.calculate_chain_work(&blk2b)?;
        let reloaded_work = reloaded.calculate_chain_work(&blk2b)?;
        assert_eq!(reloaded_work, expected_work);
        assert!(db.get_metadata(&block_work_meta_key(&blk2b_hash))?.is_some());

        Ok(())
    }

    /// Every block adds a fork record and prunes the rest, so old ones must go at once.
    #[test]
    fn fork_records_are_dropped_with_distance() {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let mut chain_state = regtest_chain_state(db).unwrap();
        for height in 0..500u64 {
            let mut hash = [0u8; 32];
            hash[..8].copy_from_slice(&height.to_be_bytes());
            let now = SystemTime::now();
            chain_state.active_forks.insert(
                hash,
                ForkInfo {
                    fork_point_hash: hash,
                    fork_point_height: height,
                    tip_hash: hash,
                    tip_height: height,
                    chain_work: Default::default(),
                    blocks_added: 1,
                    first_seen: now,
                    last_updated: now,
                    is_active: true,
                },
            );
        }
        chain_state.current_height = 499;
        chain_state.prune_inactive_forks();
        assert_eq!(chain_state.active_forks.len() as u64, UNREQUESTED_FORK_DEPTH + 1);
    }

    /// Without its height record a coinbase would look like an ordinary, mature output.
    #[test]
    fn damaged_height_records_are_errors() {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path()).unwrap();
        let txid = [7u8; 32];
        assert_eq!(db.get_coinbase_height(&txid).unwrap(), None);
        db.store_metadata(&[b"cb_height:".as_slice(), &txid].concat(), &[1, 2, 3]).unwrap();
        db.store_metadata(&crate::storage::reorg::utxo_height_meta_key(&txid, 0), &[]).unwrap();
        assert!(db.get_coinbase_height(&txid).is_err());
        assert!(db.get_utxo_height(&txid, 0).is_err());
    }

    /// ADR-0012: Block 1 must be rejected if its timestamp precedes `mining_activation_timestamp`,
    /// and accepted once `timestamp >= mining_activation_timestamp`.
    #[tokio::test]
    async fn validate_block_rejects_block1_before_mining_activation_timestamp() {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_ffff;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let genesis_ts = now - 600;
        let activation_ts = now - 100;

        let mut g = unique_coinbase_block_at([0u8; 32], 0, bits, 701);
        g.header.set_timestamp(genesis_ts);
        let g = mine(g);

        let params = ChainParams {
            mining_activation_timestamp: activation_ts,
            ..ChainParams::regtest()
        };
        let mut cs = ChainState::with_params(db.clone(), params).unwrap();
        cs.initialize_with_genesis(g.clone()).unwrap();

        assert!(
            cs.next_block_min_time().unwrap() >= activation_ts,
            "template min time must advertise the activation timestamp"
        );

        let mut early = unique_coinbase_block_at(g.hash(), 1, bits, 702);
        early.header.set_timestamp(activation_ts - 1);
        let early = mine(early);
        assert!(
            cs.process_block(early).await.is_err(),
            "Block 1 before mining_activation_timestamp must be rejected"
        );

        let mut on_time = unique_coinbase_block_at(g.hash(), 1, bits, 703);
        on_time.header.set_timestamp(activation_ts);
        let on_time = mine(on_time);
        assert!(
            cs.process_block(on_time).await.unwrap(),
            "Block 1 at mining_activation_timestamp must be accepted"
        );
    }

    /// ADR-0012: On an LWMA-1 chain, difficulty tightens on Block 2 after a fast Block 1,
    /// and a Block 2 claiming the stale genesis bits is rejected.
    #[tokio::test]
    async fn validate_block_enforces_lwma_per_block_difficulty() {
        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_ffff;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let genesis_ts = now - 600;

        let mut g = unique_coinbase_block_at([0u8; 32], 0, bits, 710);
        g.header.set_timestamp(genesis_ts);
        let g = mine(g);

        let params = ChainParams {
            retarget: RetargetParams {
                target_block_time: 150,
                interval: 2016,
                pow_limit_bits: bits,
                lwma_window: 60,
            },
            ..ChainParams::regtest()
        };
        let mut cs = ChainState::with_params(db.clone(), params).unwrap();
        cs.initialize_with_genesis(g.clone()).unwrap();

        // Block 1 uses genesis bits; solve time = 5s (30x faster than 150s target).
        let mut b1 = unique_coinbase_block_at(g.hash(), 1, bits, 711);
        b1.header.set_timestamp(genesis_ts + 5);
        let b1 = mine(b1);
        assert!(cs.process_block(b1.clone()).await.unwrap());

        // Block 2 MUST require tighter bits than genesis `bits`.
        let required_b2 = cs.get_difficulty_target();
        assert_ne!(
            required_b2, bits,
            "LWMA-1 must tighten difficulty immediately on Block 2 after a 5s Block 1"
        );

        let mut stale_b2 = unique_coinbase_block_at(b1.hash(), 2, bits, 712);
        stale_b2.header.set_timestamp(genesis_ts + 10);
        let stale_b2 = mine(stale_b2);
        assert!(
            cs.process_block(stale_b2).await.is_err(),
            "Block 2 ignoring LWMA-1 required bits must be rejected"
        );

        let mut valid_b2 = unique_coinbase_block_at(b1.hash(), 2, required_b2, 713);
        valid_b2.header.set_timestamp(genesis_ts + 10);
        let valid_b2 = mine(valid_b2);
        assert!(
            cs.process_block(valid_b2).await.unwrap(),
            "Block 2 matching LWMA-1 required bits must be accepted"
        );
    }

    /// Full-stack ChainState consensus test for `v4` SHA-256 HTLC atomic swaps:
    /// - Valid claim with SHA-256 preimage confirms immediately and reveals the preimage on disk.
    /// - Wrong preimage claim is rejected by `process_block`.
    /// - Premature refund (before `confirm_height + refund_delay`) and forged-height refund
    ///   are both rejected by `process_block`.
    /// - Post-delay refund confirms cleanly at `confirm_height + refund_delay`.
    #[tokio::test]
    async fn validate_block_enforces_v4_htlc_claim_and_refund_timelock() {
        use supernova_core::consensus::capabilities::NetworkProfile::Regtest;
        use supernova_core::crypto::quantum::{MLDSAPrivateKey, MLDSASecurityLevel};
        use supernova_core::types::transaction::{
            SignatureSchemeType, Transaction, TransactionInput, TransactionOutput,
        };
        use supernova_core::types::witness_program::{
            htlc_claim_sighash, htlc_refund_sighash, htlc_sha256_hashlock, pq_pubkey_commitment,
            HtlcSpendPath, HtlcSpendWitness, OutputDescriptor,
        };

        let temp_dir = tempdir().unwrap();
        let db = Arc::new(BlockchainDB::new(temp_dir.path()).unwrap());
        let bits = 0x207f_ffff;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let genesis_ts = now - 600;

        let claimer = MLDSAPrivateKey::from_seed(&[0x31u8; 32], MLDSASecurityLevel::Level5);
        let refunder = MLDSAPrivateKey::from_seed(&[0x42u8; 32], MLDSASecurityLevel::Level3);
        let preimage_a = [0x55u8; 32];
        let hashlock_a = htlc_sha256_hashlock(&preimage_a);
        let hashlock_b = htlc_sha256_hashlock(&[0x77u8; 32]);
        let delay = 2u32;

        let htlc_a_desc = OutputDescriptor::p2pq_htlc_sha256_from_pubkeys(
            delay,
            hashlock_a,
            &claimer.public_key().bytes,
            &refunder.public_key().bytes,
        )
        .unwrap();
        let htlc_b_desc = OutputDescriptor::p2pq_htlc_sha256_from_pubkeys(
            delay,
            hashlock_b,
            &claimer.public_key().bytes,
            &refunder.public_key().bytes,
        )
        .unwrap();
        let dest_script = OutputDescriptor::p2pq_mldsa87(&claimer.public_key().bytes)
            .unwrap()
            .to_script_pubkey();

        let mut g = unique_coinbase_block_at([0u8; 32], 0, bits, 800);
        g.header.set_timestamp(genesis_ts);
        let g = mine(g);
        let mut cs = regtest_chain_state(db.clone()).unwrap();
        cs.initialize_with_genesis(g.clone()).unwrap();

        // Seed Block 1 with a funded regular UTXO (direct v1 coinbase matured after 100 blocks,
        // or seed both v4 HTLC outputs directly as non-coinbase outputs confirmed at height 1
        // via a standard funding block!). Even simpler: mine 101 blocks paying `refunder` (v1),
        // then fund both HTLC_A and HTLC_B in Block 102!
        let refunder_script = OutputDescriptor::p2pq_mldsa65(&refunder.public_key().bytes)
            .unwrap()
            .to_script_pubkey();
        let mut prev = g.hash();
        let mut cb1_txid = [0u8; 32];
        let mut cb1_out = TransactionOutput::new(0, vec![]);
        for h in 1..=101u64 {
            let mut cb_script = supernova_core::types::coinbase::encode_height(h);
            cb_script.extend_from_slice(&h.to_le_bytes());
            let cb_in = TransactionInput::new([0u8; 32], 0xffff_ffff, cb_script, 0xffff_ffff);
            let out = TransactionOutput::new(block_subsidy(h), refunder_script.clone());
            let cb_tx = Transaction::new(2, vec![cb_in], vec![out.clone()], 0);
            if h == 1 {
                cb1_txid = cb_tx.hash();
                cb1_out = out;
            }
            let mut blk = Block::new_with_params(1, prev, vec![cb_tx], bits);
            blk.header.set_timestamp(genesis_ts + h * 2);
            let blk = mine(blk);
            prev = blk.hash();
            assert!(cs.process_block(blk).await.unwrap());
        }

        // Helper to build a block at height `h` carrying `txs` + valid BIP-34/BIP-141 coinbase
        let make_block = |prev_hash: [u8; 32], h: u64, txs: Vec<Transaction>, fee: u64| -> Block {
            let mut cb_script = supernova_core::types::coinbase::encode_height(h);
            cb_script.extend_from_slice(&h.to_le_bytes());
            let mut cb_in = TransactionInput::new([0u8; 32], 0xffff_ffff, cb_script, 0xffff_ffff);
            let cb_out =
                TransactionOutput::new(block_subsidy(h) + fee, refunder_script.clone());
            let has_witness = txs
                .iter()
                .any(|tx| tx.signature_data().is_some() || tx.has_witness());
            let mut all = vec![Transaction::new(2, vec![cb_in.clone()], vec![cb_out.clone()], 0)];
            all.extend(txs);
            let ts = genesis_ts + h * 2;
            if has_witness {
                let tmp = Block::new(
                    supernova_core::types::BlockHeader::new(1, prev_hash, [0u8; 32], ts, bits, 0),
                    all.clone(),
                );
                let commitment_script = tmp.witness_commitment_script(&[0u8; 32]);
                cb_in.set_witness(vec![vec![0u8; 32]]);
                all[0] = Transaction::new(
                    2,
                    vec![cb_in],
                    vec![cb_out, TransactionOutput::new(0, commitment_script)],
                    0,
                );
            }
            let mut blk = Block::new_with_params(1, prev_hash, all, bits);
            blk.header.set_timestamp(ts);
            mine(blk)
        };

        // Block 102: Fund HTLC_A (vout 0 = 10 SNV) and HTLC_B (vout 1 = 5 SNV)
        let htlc_a_out = TransactionOutput::new(1_000_000_000, htlc_a_desc.to_script_pubkey());
        let htlc_b_out = TransactionOutput::new(500_000_000, htlc_b_desc.to_script_pubkey());
        let mut fund_tx = Transaction::new(
            2,
            vec![TransactionInput::new(cb1_txid, 0, vec![], 0xffff_ffff)],
            vec![
                htlc_a_out.clone(),
                htlc_b_out.clone(),
                TransactionOutput::new(3_499_000_000, refunder_script.clone()),
            ],
            0,
        );
        let fund_sig = refunder
            .sign(&fund_tx.signature_hash(Regtest, &[cb1_out]).unwrap())
            .unwrap();
        fund_tx.set_signature_data(supernova_core::types::transaction::TransactionSignatureData {
            scheme: SignatureSchemeType::Dilithium,
            security_level: 3,
            public_key: refunder.public_key().bytes.clone(),
            data: fund_sig.bytes,
        });
        let fund_txid = fund_tx.hash();
        let b102 = make_block(prev, 102, vec![fund_tx], 1_000_000);
        prev = b102.hash();
        assert!(cs.process_block(b102).await.unwrap());

        // 1. Block 103 with WRONG preimage claim for HTLC_A MUST BE REJECTED
        let mut bad_claim_tx = Transaction::new(
            2,
            vec![TransactionInput::new(fund_txid, 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(999_000_000, dest_script.clone())],
            0,
        );
        let bad_pre = [0x00u8; 32];
        let bad_sig = claimer
            .sign(&htlc_claim_sighash(
                &bad_claim_tx
                    .signature_hash(Regtest, std::slice::from_ref(&htlc_a_out))
                    .unwrap(),
                &bad_pre,
            ))
            .unwrap();
        bad_claim_tx.inputs_mut()[0].set_witness(vec![HtlcSpendWitness {
            path: HtlcSpendPath::Claim {
                preimage: bad_pre,
                refund_pubkey_hash: pq_pubkey_commitment(&refunder.public_key().bytes),
            },
            signer_pubkey: claimer.public_key().bytes.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 5,
            signature: bad_sig.bytes,
        }
        .encode()
        .unwrap()]);
        assert!(
            cs.process_block(make_block(prev, 103, vec![bad_claim_tx], 1_000_000))
                .await
                .is_err(),
            "Wrong preimage v4 HTLC claim must be rejected by ChainState"
        );

        // 2. Block 103 with PREMATURE refund of HTLC_B (confirmed 102, delay 2 -> unlocks 104) MUST BE REJECTED
        let build_refund_tx = |claimed_confirm_height: u64| -> Transaction {
            let mut tx = Transaction::new(
                2,
                vec![TransactionInput::new(fund_txid, 1, vec![], 0xffff_ffff)],
                vec![TransactionOutput::new(499_000_000, dest_script.clone())],
                0,
            );
            let sig = refunder
                .sign(&htlc_refund_sighash(
                    &tx.signature_hash(Regtest, std::slice::from_ref(&htlc_b_out))
                        .unwrap(),
                    &hashlock_b,
                ))
                .unwrap();
            tx.inputs_mut()[0].set_witness(vec![HtlcSpendWitness {
                path: HtlcSpendPath::Refund {
                    hashlock: hashlock_b,
                    claim_pubkey_hash: pq_pubkey_commitment(&claimer.public_key().bytes),
                    utxo_confirm_height: claimed_confirm_height,
                },
                signer_pubkey: refunder.public_key().bytes.clone(),
                signer_scheme: SignatureSchemeType::Dilithium,
                signer_security_level: 3,
                signature: sig.bytes,
            }
            .encode()
            .unwrap()]);
            tx
        };
        assert!(
            cs.process_block(make_block(prev, 103, vec![build_refund_tx(102)], 1_000_000))
                .await
                .is_err(),
            "Premature v4 HTLC refund at height 103 (< 102 + 2) must be rejected"
        );
        assert!(
            cs.process_block(make_block(prev, 103, vec![build_refund_tx(0)], 1_000_000))
                .await
                .is_err(),
            "Forged utxo_confirm_height=0 v4 HTLC refund must be rejected"
        );

        // 3. Block 103 with VALID Claim of HTLC_A MUST SUCCEED immediately & reveal preimage on disk
        let mut claim_tx = Transaction::new(
            2,
            vec![TransactionInput::new(fund_txid, 0, vec![], 0xffff_ffff)],
            vec![TransactionOutput::new(999_000_000, dest_script.clone())],
            0,
        );
        let claim_sig = claimer
            .sign(&htlc_claim_sighash(
                &claim_tx
                    .signature_hash(Regtest, std::slice::from_ref(&htlc_a_out))
                    .unwrap(),
                &preimage_a,
            ))
            .unwrap();
        claim_tx.inputs_mut()[0].set_witness(vec![HtlcSpendWitness {
            path: HtlcSpendPath::Claim {
                preimage: preimage_a,
                refund_pubkey_hash: pq_pubkey_commitment(&refunder.public_key().bytes),
            },
            signer_pubkey: claimer.public_key().bytes.clone(),
            signer_scheme: SignatureSchemeType::Dilithium,
            signer_security_level: 5,
            signature: claim_sig.bytes,
        }
        .encode()
        .unwrap()]);
        let b103 = make_block(prev, 103, vec![claim_tx], 1_000_000);
        let b103_hash = b103.hash();
        prev = b103_hash;
        assert!(cs.process_block(b103).await.unwrap());
        // Extract revealed preimage straight from the persisted block in sled DB
        let stored_b103 = cs.get_block(&b103_hash).unwrap();
        let extracted = HtlcSpendWitness::extract_claimed_preimage(
            &stored_b103.transactions()[1].inputs()[0].witness()[0],
        );
        assert_eq!(extracted, Some(preimage_a));
        assert!(db.get_utxo(&fund_txid, 0).unwrap().is_none(), "HTLC_A UTXO spent");

        // 4. Block 104 (height == 102 + 2): VALID Refund of HTLC_B MUST SUCCEED
        let refund_tx = build_refund_tx(102);
        let refund_txid = refund_tx.hash();
        let b104 = make_block(prev, 104, vec![refund_tx], 1_000_000);
        assert!(cs.process_block(b104).await.unwrap());
        assert!(db.get_utxo(&fund_txid, 1).unwrap().is_none(), "HTLC_B UTXO refunded");
        assert!(db.get_utxo(&refund_txid, 0).unwrap().is_some(), "Refund output created");
    }
}
