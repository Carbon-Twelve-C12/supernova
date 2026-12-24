use supernova_core::types::block::{Block, BlockHeader};
use supernova_core::types::transaction::Transaction;
use lru::LruCache;
use serde::{Deserialize, Serialize};
use sled::{self, Db, IVec};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

const BLOCKS_TREE: &str = "blocks";
const TXNS_TREE: &str = "transactions";
const UTXO_TREE: &str = "utxos";
const METADATA_TREE: &str = "metadata";
const BLOCK_HEIGHT_INDEX_TREE: &str = "block_height_index";
const TX_INDEX_TREE: &str = "tx_index";
const HEADERS_TREE: &str = "headers";
const PENDING_BLOCKS_TREE: &str = "pending_blocks";
const PENDING_BLOCKS_META_TREE: &str = "pending_blocks_meta";
const PENDING_BLOCKS_INDEX_TREE: &str = "pending_blocks_index";
const SPENT_OUTPUTS_TREE: &str = "spent_outputs";
const HEIGHT_KEY: &[u8] = b"height";

/// Metadata about a pending block
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingBlockMetadata {
    /// Block hash
    pub hash: [u8; 32],
    /// Block height (if known)
    pub height: Option<u64>,
    /// Time the block was received
    pub received_time: u64,
    /// Priority (higher is more important)
    pub priority: u32,
    /// Source peer ID
    pub source: Option<String>,
    /// Whether the block has been validated
    pub validated: bool,
    /// Validation result (if validated)
    pub valid: Option<bool>,
    /// Whether dependencies have been requested
    pub dependencies_requested: bool,
    /// Missing dependency hashes
    pub missing_dependencies: Vec<[u8; 32]>,
}

impl PendingBlockMetadata {
    /// Create new metadata for a pending block
    pub fn new(hash: [u8; 32], height: Option<u64>, source: Option<String>) -> Self {
        Self {
            hash,
            height,
            received_time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            priority: 0, // Will be set when inserted
            source,
            validated: false,
            valid: None,
            dependencies_requested: false,
            missing_dependencies: Vec::new(),
        }
    }

    /// Check if the block has expired
    pub fn is_expired(&self, expiry_time: Duration) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let age = now.saturating_sub(self.received_time);
        age > expiry_time.as_secs()
    }
}

/// Most block data the block cache may hold. Blocks can be 16 MiB, so a limit on their
/// number alone would allow about 16 GB.
const BLOCK_CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;

/// LRU cache implementation for database objects
#[derive(Debug)]
struct DatabaseCache<T> {
    cache: RwLock<LruCache<Vec<u8>, T>>,
    capacity: usize,
}

/// Block cache limited by both entry count and total serialized size.
#[derive(Debug)]
struct BlockCache {
    /// Entries with their sizes, and the sum of those sizes.
    inner: RwLock<(LruCache<Vec<u8>, (Block, usize)>, usize)>,
    max_bytes: usize,
}

impl BlockCache {
    fn new(capacity: usize, max_bytes: usize) -> Self {
        let capacity = NonZeroUsize::new(capacity.max(1)).unwrap_or(NonZeroUsize::MIN);
        Self { inner: RwLock::new((LruCache::new(capacity), 0)), max_bytes }
    }

    fn get(&self, key: &[u8]) -> Option<Block> {
        let mut inner = self.inner.write().ok()?;
        inner.0.get(&key.to_vec()).map(|(block, _)| block.clone())
    }

    fn insert(&self, key: &[u8], block: Block, size: usize) {
        // Like `DatabaseCache`, a poisoned lock only disables caching.
        let Ok(mut inner) = self.inner.write() else { return };
        let (cache, bytes) = &mut *inner;
        if size > self.max_bytes {
            return;
        }
        // `push` returns the entry it displaced: an older value of this key, or the least
        // recently used one when the cache is full.
        if let Some((_, (_, old))) = cache.push(key.to_vec(), (block, size)) {
            *bytes = bytes.saturating_sub(old);
        }
        *bytes = bytes.saturating_add(size);
        while *bytes > self.max_bytes {
            let Some((_, (_, old))) = cache.pop_lru() else { break };
            *bytes = bytes.saturating_sub(old);
        }
    }

    fn clear(&self) {
        if let Ok(mut inner) = self.inner.write() {
            inner.0.clear();
            inner.1 = 0;
        }
    }
}

impl<T: Clone> DatabaseCache<T> {
    /// Create a new database cache with specified capacity
    pub fn new(capacity: usize) -> Self {
        Self {
            cache: RwLock::new(LruCache::new(
                // `.max(1)` guarantees non-zero; the fallback is unreachable.
                NonZeroUsize::new(capacity.max(1)).unwrap_or(NonZeroUsize::MIN),
            )),
            capacity,
        }
    }

    /// Get an item from cache
    pub fn get(&self, key: &[u8]) -> Option<T> {
        let mut cache = self.cache.write().ok()?;
        cache.get(&key.to_vec()).cloned()
    }

    /// Insert an item into cache
    pub fn insert(&self, key: &[u8], value: T) {
        if let Ok(mut cache) = self.cache.write() {
            cache.put(key.to_vec(), value);
        }
        // Silently ignore lock failures for cache inserts
    }

    /// Remove an item from cache
    pub fn remove(&self, key: &[u8]) {
        if let Ok(mut cache) = self.cache.write() {
            cache.pop(&key.to_vec());
        }
        // Silently ignore lock failures for cache removals
    }

    /// Clear the cache
    pub fn clear(&self) {
        if let Ok(mut cache) = self.cache.write() {
            cache.clear();
        }
        // Silently ignore lock failures for cache clears
    }

    /// Resize the cache
    pub fn resize(&self, new_capacity: usize) {
        if let Ok(mut cache) = self.cache.write() {
            if let Some(cap) = NonZeroUsize::new(new_capacity.max(1)) {
                cache.resize(cap);
            }
        }
        // Silently ignore lock failures for cache resizes
    }
}

/// Enhanced configuration for the blockchain database
#[derive(Debug, Clone)]
pub struct BlockchainDBConfig {
    /// Cache size in bytes
    pub cache_size: usize,
    /// Whether to use compression
    pub use_compression: bool,
    /// Flush interval in milliseconds
    pub flush_interval_ms: Option<u64>,
    /// Maximum number of pending blocks
    pub max_pending_blocks: usize,
    /// Expiry time for pending blocks
    pub pending_block_expiry: Duration,
    /// Whether to use bloom filters
    pub use_bloom_filters: bool,
    /// Bloom filter false positive rate
    pub bloom_filter_fpr: f64,
    /// Bloom filter expected item count
    pub bloom_filter_capacity: usize,
    /// Whether to use LRU caching
    pub use_lru_cache: bool,
    /// Block cache capacity (number of blocks)
    pub block_cache_capacity: usize,
    /// Transaction cache capacity (number of transactions)
    pub tx_cache_capacity: usize,
    /// UTXO cache capacity (number of UTXOs)
    pub utxo_cache_capacity: usize,
    /// Header cache capacity (number of headers)
    pub header_cache_capacity: usize,
}

impl Default for BlockchainDBConfig {
    fn default() -> Self {
        Self {
            cache_size: 512 * 1024 * 1024, // 512MB
            use_compression: false,
            flush_interval_ms: Some(1000), // 1 second
            max_pending_blocks: 5000,
            pending_block_expiry: Duration::from_secs(3600), // 1 hour
            // sled answers "not found" quickly by itself, and filling the filter means
            // reading every stored block at each start.
            use_bloom_filters: false,
            bloom_filter_fpr: 0.01,           // 1% false positive rate
            bloom_filter_capacity: 1_000_000, // Expect 1 million items
            use_lru_cache: true,
            block_cache_capacity: 1000,   // Cache 1000 blocks
            tx_cache_capacity: 10000,     // Cache 10000 transactions
            utxo_cache_capacity: 100000,  // Cache 100000 UTXOs
            header_cache_capacity: 10000, // Cache 10000 headers
        }
    }
}

/// Simple bloom filter implementation
#[derive(Debug, Clone)]
pub struct BloomFilter {
    bits: Vec<u8>,
    hash_count: usize,
    size: usize,
}

impl BloomFilter {
    pub fn new(capacity: usize, false_positive_rate: f64) -> Self {
        // Calculate optimal filter size and hash count
        let size = Self::optimal_size(capacity, false_positive_rate);
        let hash_count = Self::optimal_hash_count(size, capacity);

        Self {
            bits: vec![0; (size + 7) / 8], // Convert bits to bytes, rounded up
            hash_count,
            size,
        }
    }

    /// Calculate optimal size in bits for the bloom filter
    fn optimal_size(capacity: usize, false_positive_rate: f64) -> usize {
        let ln2_squared = std::f64::consts::LN_2.powi(2);
        (-1.0 * capacity as f64 * false_positive_rate.ln() / ln2_squared).ceil() as usize
    }

    /// Calculate optimal number of hash functions
    fn optimal_hash_count(size: usize, capacity: usize) -> usize {
        let m_over_n = size as f64 / capacity as f64;
        (m_over_n * std::f64::consts::LN_2).ceil() as usize
    }

    /// Insert an item into the bloom filter
    pub fn insert(&mut self, data: &[u8]) {
        for i in 0..self.hash_count {
            let hash = self.hash(data, i);
            let pos = hash % self.size;
            let byte_pos = pos / 8;
            let bit_pos = pos % 8;
            self.bits[byte_pos] |= 1 << bit_pos;
        }
    }

    /// Check if an item might be in the bloom filter
    pub fn contains(&self, data: &[u8]) -> bool {
        for i in 0..self.hash_count {
            let hash = self.hash(data, i);
            let pos = hash % self.size;
            let byte_pos = pos / 8;
            let bit_pos = pos % 8;
            if self.bits[byte_pos] & (1 << bit_pos) == 0 {
                return false;
            }
        }
        true
    }

    /// Hash function for bloom filter (based on FNV-1a with a seed)
    fn hash(&self, data: &[u8], seed: usize) -> usize {
        const FNV_PRIME: u64 = 1099511628211;
        const FNV_OFFSET_BASIS: u64 = 14695981039346656037;

        let mut hash = FNV_OFFSET_BASIS ^ (seed as u64);
        for byte in data {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash as usize
    }

    /// Clear the bloom filter
    pub fn clear(&mut self) {
        for byte in self.bits.iter_mut() {
            *byte = 0;
        }
    }
}

/// Batch operation for atomic database updates
pub struct BatchOperation {
    operations: Vec<BatchOp>,
}

enum BatchOp {
    Insert {
        tree: String,
        key: Vec<u8>,
        value: Vec<u8>,
    },
    Remove {
        tree: String,
        key: Vec<u8>,
    },
}

impl BatchOp {
    fn tree(&self) -> &str {
        match self {
            BatchOp::Insert { tree, .. } => tree,
            BatchOp::Remove { tree, .. } => tree,
        }
    }
}

impl Default for BatchOperation {
    fn default() -> Self {
        Self::new()
    }
}

impl BatchOperation {
    pub fn new() -> Self {
        Self {
            operations: Vec::new(),
        }
    }

    pub fn insert<K, V>(&mut self, tree: &str, key: K, value: V) -> Result<(), StorageError>
    where
        K: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        self.operations.push(BatchOp::Insert {
            tree: tree.to_string(),
            key: key.as_ref().to_vec(),
            value: value.as_ref().to_vec(),
        });

        Ok(())
    }

    pub fn remove<K>(&mut self, tree: &str, key: K) -> Result<(), StorageError>
    where
        K: AsRef<[u8]>,
    {
        self.operations.push(BatchOp::Remove {
            tree: tree.to_string(),
            key: key.as_ref().to_vec(),
        });

        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.operations.is_empty()
    }
}

pub struct BlockchainDB {
    db: Arc<Db>,
    db_path: PathBuf,
    blocks: sled::Tree,
    transactions: sled::Tree,
    utxos: sled::Tree,
    metadata: sled::Tree,
    block_height_index: sled::Tree,
    tx_index: sled::Tree,
    headers: sled::Tree,
    pending_blocks: sled::Tree,
    pending_blocks_meta: sled::Tree,
    pending_blocks_index: sled::Tree,
    spent_outputs: sled::Tree,
    /// Expiry time for pending blocks
    pending_block_expiry: Duration,
    /// Maximum number of pending blocks
    max_pending_blocks: usize,
    /// Bloom filter for blocks (helps with quick negative lookups)
    block_filter: Arc<RwLock<BloomFilter>>,
    /// Bloom filter for transactions
    tx_filter: Arc<RwLock<BloomFilter>>,
    /// Database configuration
    config: BlockchainDBConfig,
    /// Block cache
    block_cache: Option<Arc<BlockCache>>,
    /// Transaction cache
    tx_cache: Option<Arc<DatabaseCache<Transaction>>>,
    /// Block header cache
    header_cache: Option<Arc<DatabaseCache<BlockHeader>>>,
    /// UTXO cache
    utxo_cache: Option<Arc<DatabaseCache<Vec<u8>>>>,
    /// Number of further atomic writes that succeed before a simulated crash.
    #[cfg(test)]
    writes_until_failure: Arc<std::sync::Mutex<Option<usize>>>,
}

impl BlockchainDB {
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        Self::with_config(path, BlockchainDBConfig::default())
    }

    pub fn with_config<P: AsRef<Path>>(
        path: P,
        db_config: BlockchainDBConfig,
    ) -> Result<Self, StorageError> {
        let path_buf = path.as_ref().to_path_buf();

        // Configure sled database with optimized settings
        let config = sled::Config::new()
            .path(&path_buf)
            .cache_capacity(db_config.cache_size as u64)
            .flush_every_ms(db_config.flush_interval_ms)
            .use_compression(false)
            .mode(sled::Mode::HighThroughput); // Optimize for throughput

        let db = config.open()?;

        // Create bloom filters if enabled
        let (block_filter, tx_filter) = if db_config.use_bloom_filters {
            (
                Arc::new(RwLock::new(BloomFilter::new(
                    db_config.bloom_filter_capacity,
                    db_config.bloom_filter_fpr,
                ))),
                Arc::new(RwLock::new(BloomFilter::new(
                    db_config.bloom_filter_capacity,
                    db_config.bloom_filter_fpr,
                ))),
            )
        } else {
            (
                Arc::new(RwLock::new(BloomFilter::new(1, 1.0))), // Dummy filter
                Arc::new(RwLock::new(BloomFilter::new(1, 1.0))), // Dummy filter
            )
        };

        // Create LRU caches if enabled
        let (block_cache, tx_cache, header_cache, utxo_cache) = if db_config.use_lru_cache {
            (
                Some(Arc::new(BlockCache::new(db_config.block_cache_capacity, BLOCK_CACHE_MAX_BYTES))),
                Some(Arc::new(DatabaseCache::new(db_config.tx_cache_capacity))),
                Some(Arc::new(DatabaseCache::new(
                    db_config.header_cache_capacity,
                ))),
                Some(Arc::new(DatabaseCache::new(db_config.utxo_cache_capacity))),
            )
        } else {
            (None, None, None, None)
        };

        let mut blockchain_db = Self {
            blocks: db.open_tree(BLOCKS_TREE)?,
            transactions: db.open_tree(TXNS_TREE)?,
            utxos: db.open_tree(UTXO_TREE)?,
            metadata: db.open_tree(METADATA_TREE)?,
            block_height_index: db.open_tree(BLOCK_HEIGHT_INDEX_TREE)?,
            tx_index: db.open_tree(TX_INDEX_TREE)?,
            headers: db.open_tree(HEADERS_TREE)?,
            pending_blocks: db.open_tree(PENDING_BLOCKS_TREE)?,
            pending_blocks_meta: db.open_tree(PENDING_BLOCKS_META_TREE)?,
            pending_blocks_index: db.open_tree(PENDING_BLOCKS_INDEX_TREE)?,
            spent_outputs: db.open_tree(SPENT_OUTPUTS_TREE)?,
            db_path: path_buf,
            db: Arc::new(db),
            pending_block_expiry: db_config.pending_block_expiry,
            max_pending_blocks: db_config.max_pending_blocks,
            block_filter,
            tx_filter,
            config: db_config,
            block_cache,
            tx_cache,
            header_cache,
            utxo_cache,
            #[cfg(test)]
            writes_until_failure: Arc::default(),
        };

        // Initialize bloom filters with existing data if enabled
        if blockchain_db.config.use_bloom_filters {
            blockchain_db.init_bloom_filters()?;
        }

        // Warm up caches with critical data
        if blockchain_db.config.use_lru_cache {
            // Preload best chain headers
            let current_height = blockchain_db.get_height().unwrap_or(0);
            let start_height = current_height.saturating_sub(1000); // Last 1000 blocks

            for height in start_height..=current_height {
                let height_key = height.to_be_bytes();
                if let Some(hash) = blockchain_db.block_height_index.get(height_key)? {
                    // Warm up header cache
                    if let Some(header_data) = blockchain_db.headers.get(&hash)? {
                        if let Some(header_cache) = &blockchain_db.header_cache {
                            if let Ok(header) = bincode::deserialize::<BlockHeader>(&header_data) {
                                header_cache.insert(&hash, header);
                            }
                        }
                    }
                }
            }
        }

        Ok(blockchain_db)
    }

    /// Initialize bloom filters with existing data
    fn init_bloom_filters(&mut self) -> Result<(), StorageError> {
        // Load existing blocks into the bloom filter
        for result in self.blocks.iter() {
            let (key, _) = result?;
            let mut block_filter = self.block_filter.write().map_err(|e| {
                StorageError::LockPoisoned(format!("Block filter write lock poisoned: {}", e))
            })?;
            block_filter.insert(&key);
        }

        // Load existing transactions into the bloom filter
        for result in self.transactions.iter() {
            let (key, _) = result?;
            let mut tx_filter = self.tx_filter.write().map_err(|e| {
                StorageError::LockPoisoned(format!("Transaction filter write lock poisoned: {}", e))
            })?;
            tx_filter.insert(&key);
        }

        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    /// Store a block in the database
    pub fn store_block(
        &self,
        block_hash: &[u8; 32],
        block_data: &[u8],
    ) -> Result<(), StorageError> {
        self.blocks.insert(block_hash, block_data)?;

        // Update bloom filter
        if self.config.use_bloom_filters {
            let mut block_filter = self.block_filter.write().map_err(|e| {
                StorageError::LockPoisoned(format!("Block filter write lock poisoned: {}", e))
            })?;
            block_filter.insert(block_hash);
        }

        // Update cache if enabled
        if let Some(block_cache) = &self.block_cache {
            // Deserialize and cache the block
            if let Ok(block) = bincode::deserialize::<Block>(block_data) {
                block_cache.insert(block_hash, block, block_data.len());
            }
        }

        Ok(())
    }

    /// Retrieve a block by its hash, using cache if available
    pub fn get_block(&self, block_hash: &[u8; 32]) -> Result<Option<Block>, StorageError> {
        // Check cache first if enabled
        if let Some(block_cache) = &self.block_cache {
            if let Some(block) = block_cache.get(block_hash) {
                return Ok(Some(block));
            }
        }

        // Check bloom filter for fast negative lookups
        if self.config.use_bloom_filters {
            let block_filter = self.block_filter.read().map_err(|e| {
                StorageError::LockPoisoned(format!("Block filter read lock poisoned: {}", e))
            })?;
            if !block_filter.contains(block_hash) {
                return Ok(None);
            }
        }

        // Retrieve from database
        if let Some(data) = self.blocks.get(block_hash)? {
            let block: Block = bincode::deserialize(&data)?;

            // Cache the block if caching is enabled
            if let Some(block_cache) = &self.block_cache {
                block_cache.insert(block_hash, block.clone(), data.len());
            }

            Ok(Some(block))
        } else {
            Ok(None)
        }
    }

    /// Store a block header in the database
    pub fn store_block_header(
        &self,
        header_hash: &[u8; 32],
        header_data: &[u8],
    ) -> Result<(), StorageError> {
        self.headers.insert(header_hash, header_data)?;

        // Update cache if enabled
        if let Some(header_cache) = &self.header_cache {
            // Deserialize and cache the header
            if let Ok(header) = bincode::deserialize::<BlockHeader>(header_data) {
                header_cache.insert(header_hash, header);
            }
        }

        Ok(())
    }

    /// Retrieve a block header by its hash, using cache if available
    pub fn get_block_header(
        &self,
        header_hash: &[u8; 32],
    ) -> Result<Option<BlockHeader>, StorageError> {
        // Check cache first if enabled
        if let Some(header_cache) = &self.header_cache {
            if let Some(header) = header_cache.get(header_hash) {
                return Ok(Some(header));
            }
        }

        // Retrieve from database
        if let Some(data) = self.headers.get(header_hash)? {
            let header: BlockHeader = bincode::deserialize(&data)?;

            // Cache the header if caching is enabled
            if let Some(header_cache) = &self.header_cache {
                header_cache.insert(header_hash, header.clone());
            }

            Ok(Some(header))
        } else {
            Ok(None)
        }
    }

    /// Store a pending block during sync
    pub fn store_pending_block(
        &self,
        block_hash: &[u8; 32],
        block_data: &[u8],
        height: Option<u64>,
        source: Option<String>,
        priority: Option<u32>,
    ) -> Result<(), StorageError> {
        // Create metadata
        let mut metadata = PendingBlockMetadata::new(*block_hash, height, source);

        // Set priority (higher for blocks we explicitly requested or at known heights)
        metadata.priority = priority.unwrap_or_else(|| {
            if height.is_some() {
                // Higher priority for blocks with known height
                2
            } else {
                // Lower priority for blocks without height
                1
            }
        });

        // Store block data
        self.pending_blocks.insert(block_hash, block_data)?;

        // Store metadata
        let meta_data = bincode::serialize(&metadata)?;
        self.pending_blocks_meta.insert(block_hash, meta_data)?;

        // If height is known, index by height
        if let Some(h) = height {
            let height_key = h.to_be_bytes();
            self.pending_blocks_index.insert(height_key, block_hash)?;
        }

        // Check if we need to prune old pending blocks
        self.prune_pending_blocks()?;

        Ok(())
    }

    /// Get a pending block by its hash
    pub fn get_pending_block(&self, block_hash: &[u8; 32]) -> Result<Option<Block>, StorageError> {
        // First check if metadata exists and block hasn't expired
        if let Some(meta_data) = self.pending_blocks_meta.get(block_hash)? {
            let metadata: PendingBlockMetadata = bincode::deserialize(&meta_data)?;

            // Check if expired
            if metadata.is_expired(self.pending_block_expiry) {
                // Remove expired block
                self.remove_pending_block(block_hash)?;
                return Err(StorageError::PendingBlockExpired);
            }

            // Get block data
            if let Some(data) = self.pending_blocks.get(block_hash)? {
                // Deserialize block
                match bincode::deserialize(&data) {
                    Ok(block) => Ok(Some(block)),
                    Err(e) => {
                        // Remove invalid block
                        self.remove_pending_block(block_hash)?;
                        Err(StorageError::Serialization(e))
                    }
                }
            } else {
                // Metadata exists but block doesn't - clean up
                self.pending_blocks_meta.remove(block_hash)?;
                Ok(None)
            }
        } else {
            Ok(None)
        }
    }

    /// Get pending block metadata
    pub fn get_pending_block_metadata(
        &self,
        block_hash: &[u8; 32],
    ) -> Result<Option<PendingBlockMetadata>, StorageError> {
        if let Some(meta_data) = self.pending_blocks_meta.get(block_hash)? {
            let metadata: PendingBlockMetadata = bincode::deserialize(&meta_data)?;
            Ok(Some(metadata))
        } else {
            Ok(None)
        }
    }

    /// Update pending block metadata
    pub fn update_pending_block_metadata(
        &self,
        metadata: &PendingBlockMetadata,
    ) -> Result<(), StorageError> {
        let meta_data = bincode::serialize(metadata)?;
        self.pending_blocks_meta.insert(metadata.hash, meta_data)?;
        Ok(())
    }

    /// Remove a pending block once it's been processed
    pub fn remove_pending_block(&self, block_hash: &[u8; 32]) -> Result<(), StorageError> {
        // Get metadata to remove height index if present
        if let Some(meta_data) = self.pending_blocks_meta.get(block_hash)? {
            let metadata: PendingBlockMetadata = bincode::deserialize(&meta_data)?;

            // Remove height index if present
            if let Some(height) = metadata.height {
                let height_key = height.to_be_bytes();
                self.pending_blocks_index.remove(height_key)?;
            }
        }

        // Remove block and metadata
        self.pending_blocks.remove(block_hash)?;
        self.pending_blocks_meta.remove(block_hash)?;

        Ok(())
    }

    /// Get a pending block by height
    pub fn get_pending_block_by_height(&self, height: u64) -> Result<Option<Block>, StorageError> {
        let height_key = height.to_be_bytes();

        if let Some(hash_bytes) = self.pending_blocks_index.get(height_key)? {
            let mut block_hash = [0u8; 32];
            block_hash.copy_from_slice(&hash_bytes);
            self.get_pending_block(&block_hash)
        } else {
            Ok(None)
        }
    }

    /// Count the number of pending blocks
    pub fn count_pending_blocks(&self) -> Result<usize, StorageError> {
        Ok(self.pending_blocks.len())
    }

    /// Get all pending block hashes, sorted by priority
    pub fn get_pending_block_hashes(&self) -> Result<Vec<[u8; 32]>, StorageError> {
        let mut blocks = Vec::new();
        let mut priorities = Vec::new();

        // Collect all block hashes and their priorities
        for result in self.pending_blocks_meta.iter() {
            let (key, value) = result?;

            let mut block_hash = [0u8; 32];
            block_hash.copy_from_slice(&key);

            let metadata: PendingBlockMetadata = bincode::deserialize(&value)?;

            blocks.push((block_hash, metadata.priority));
            priorities.push(metadata.priority);
        }

        // Sort by priority (descending)
        blocks.sort_by(|a, b| b.1.cmp(&a.1));

        // Return just the hashes
        Ok(blocks.into_iter().map(|(hash, _)| hash).collect())
    }

    /// Prune expired pending blocks
    pub fn prune_expired_pending_blocks(&self) -> Result<usize, StorageError> {
        let mut pruned = 0;
        let mut to_remove = Vec::new();

        // Find expired blocks
        for result in self.pending_blocks_meta.iter() {
            let (key, value) = result?;

            let metadata: PendingBlockMetadata = bincode::deserialize(&value)?;

            if metadata.is_expired(self.pending_block_expiry) {
                let mut block_hash = [0u8; 32];
                block_hash.copy_from_slice(&key);
                to_remove.push(block_hash);
            }
        }

        // Remove expired blocks
        for hash in to_remove {
            self.remove_pending_block(&hash)?;
            pruned += 1;
        }

        Ok(pruned)
    }

    /// Set the expiry time for pending blocks
    pub fn set_pending_block_expiry(&mut self, expiry: Duration) {
        self.pending_block_expiry = expiry;
    }

    /// Set the maximum number of pending blocks
    pub fn set_max_pending_blocks(&mut self, max: usize) {
        self.max_pending_blocks = max;
    }

    /// Prune pending blocks if we have too many
    fn prune_pending_blocks(&self) -> Result<(), StorageError> {
        let count = self.pending_blocks.len();

        // If we're under the limit, no need to prune
        if count <= self.max_pending_blocks {
            return Ok(());
        }

        // First, try to remove expired blocks
        let pruned = self.prune_expired_pending_blocks()?;

        // If we're still over the limit, remove oldest blocks
        if (count - pruned) > self.max_pending_blocks {
            let to_prune = count - pruned - self.max_pending_blocks;

            // Get blocks sorted by priority
            let hashes = self.get_pending_block_hashes()?;

            // Remove lowest priority blocks first (they're at the end of the list)
            for hash in hashes.iter().rev().take(to_prune) {
                self.remove_pending_block(hash)?;
            }
        }

        Ok(())
    }

    /// Clear all pending blocks
    pub fn clear_pending_blocks(&self) -> Result<(), StorageError> {
        self.pending_blocks.clear()?;
        self.pending_blocks_meta.clear()?;
        self.pending_blocks_index.clear()?;
        Ok(())
    }

    /// Store a transaction in the database
    pub fn store_transaction(
        &self,
        tx_hash: &[u8; 32],
        tx_data: &[u8],
    ) -> Result<(), StorageError> {
        self.transactions.insert(tx_hash, tx_data)?;

        // Update bloom filter
        if self.config.use_bloom_filters {
            let mut tx_filter = self.tx_filter.write().map_err(|e| {
                StorageError::LockPoisoned(format!("Transaction filter write lock poisoned: {}", e))
            })?;
            tx_filter.insert(tx_hash);
        }

        // Update cache if enabled
        if let Some(tx_cache) = &self.tx_cache {
            // Deserialize and cache the transaction
            if let Ok(tx) = bincode::deserialize::<Transaction>(tx_data) {
                tx_cache.insert(tx_hash, tx);
            }
        }

        Ok(())
    }

    /// Retrieve a transaction by its hash, using cache if available
    pub fn get_transaction(&self, tx_hash: &[u8; 32]) -> Result<Option<Transaction>, StorageError> {
        // Check cache first if enabled
        if let Some(tx_cache) = &self.tx_cache {
            if let Some(tx) = tx_cache.get(tx_hash) {
                return Ok(Some(tx));
            }
        }

        // Check bloom filter for fast negative lookups
        if self.config.use_bloom_filters {
            let tx_filter = self.tx_filter.read().map_err(|e| {
                StorageError::LockPoisoned(format!("Transaction filter read lock poisoned: {}", e))
            })?;
            if !tx_filter.contains(tx_hash) {
                return Ok(None);
            }
        }

        // Retrieve from database
        if let Some(data) = self.transactions.get(tx_hash)? {
            let tx: Transaction = bincode::deserialize(&data)?;

            // Cache the transaction if caching is enabled
            if let Some(tx_cache) = &self.tx_cache {
                tx_cache.insert(tx_hash, tx.clone());
            }

            Ok(Some(tx))
        } else {
            Ok(None)
        }
    }

    /// Store UTXO data
    pub fn store_utxo(
        &self,
        tx_hash: &[u8; 32],
        index: u32,
        output: &[u8],
    ) -> Result<(), StorageError> {
        let key = create_utxo_key(tx_hash, index);
        self.utxos.insert(key, output)?;
        Ok(())
    }

    /// Remove a spent UTXO
    pub fn remove_utxo(&self, tx_hash: &[u8; 32], index: u32) -> Result<(), StorageError> {
        let key = create_utxo_key(tx_hash, index);
        self.utxos.remove(key)?;
        Ok(())
    }

    /// Apply a whole reorganization change-set ATOMICALLY (#5).
    ///
    /// Every op is committed inside a SINGLE sled multi-tree transaction over
    /// the `blocks`, `utxos`, `metadata`, and `block_height_index` trees: either
    /// all of them land or none do. This replaces the no-op
    /// begin/commit/rollback primitives for the reorg path, so a crash or
    /// mid-reorg error can never leave a half-updated UTXO set or a dangling
    /// height index. The change-set holds only owned bytes, so the closure is
    /// pure and safe for sled to retry on contention. Durability is forced with
    /// a flush once the transaction commits.
    pub fn apply_reorg_atomically(
        &self,
        changes: &crate::storage::reorg::ReorgChangeSet,
    ) -> Result<(), StorageError> {
        use crate::storage::reorg::ReorgOp;
        use sled::transaction::{ConflictableTransactionError, TransactionError};
        use sled::Transactional;

        #[cfg(test)]
        if let Some(left) = self.writes_until_failure.lock().unwrap().as_mut() {
            *left = left.checked_sub(1).ok_or_else(|| {
                StorageError::DatabaseError("simulated crash".to_string())
            })?;
        }

        let outcome = (&self.blocks, &self.utxos, &self.metadata, &self.block_height_index)
            .transaction(|(blocks, utxos, metadata, height_idx)| {
                for op in &changes.ops {
                    match op {
                        ReorgOp::PutBlock(hash, bytes) => {
                            blocks.insert(&hash[..], bytes.as_slice())?;
                        }
                        ReorgOp::PutUtxo(key, value) => {
                            utxos.insert(key.as_slice(), value.as_slice())?;
                        }
                        ReorgOp::DelUtxo(key) => {
                            utxos.remove(key.as_slice())?;
                        }
                        ReorgOp::PutMeta(key, value) => {
                            metadata.insert(key.as_slice(), value.as_slice())?;
                        }
                        ReorgOp::DelMeta(key) => {
                            metadata.remove(key.as_slice())?;
                        }
                        ReorgOp::PutHeightIndex(be_height, hash) => {
                            height_idx.insert(&be_height[..], &hash[..])?;
                        }
                        ReorgOp::DelHeightIndex(be_height) => {
                            height_idx.remove(&be_height[..])?;
                        }
                        #[cfg(test)]
                        ReorgOp::AbortForTest => {
                            return sled::transaction::abort(StorageError::DatabaseError(
                                "reorg transaction aborted for test".to_string(),
                            ));
                        }
                    }
                }
                Ok::<(), ConflictableTransactionError<StorageError>>(())
            });

        match outcome {
            Ok(()) => {
                self.db.flush()?;
                Ok(())
            }
            // An application-level abort carries our own StorageError unchanged.
            Err(TransactionError::Abort(inner)) => Err(inner),
            // A sled-level storage failure during the transaction.
            Err(TransactionError::Storage(e)) => Err(StorageError::Database(e)),
        }
    }

    /// Store chain metadata
    pub fn store_metadata(&self, key: &[u8], value: &[u8]) -> Result<(), StorageError> {
        self.metadata.insert(key, value)?;
        Ok(())
    }

    /// Get metadata by key
    pub fn get_metadata(&self, key: &[u8]) -> Result<Option<IVec>, StorageError> {
        Ok(self.metadata.get(key)?)
    }

    /// Store block height to hash mapping
    pub fn store_block_height_index(
        &self,
        height: u64,
        block_hash: &[u8; 32],
    ) -> Result<(), StorageError> {
        self.block_height_index
            .insert(height.to_be_bytes(), block_hash)?;
        Ok(())
    }

    /// Rebuild the height->hash index for an existing database by walking the
    /// best chain from `best_hash` down to genesis (#5 migration). The index's
    /// only writer historically had no callers, so older databases never built
    /// it and every height-based lookup returned `None`; this repopulates it.
    ///
    /// Only best-chain blocks are indexed: we follow `prev_block_hash` links and
    /// NEVER iterate the raw `blocks` tree, so orphan and abandoned-fork blocks
    /// can never shadow the canonical (height -> hash) mapping. Idempotent —
    /// re-running overwrites identical entries — so it is safe to call on every
    /// startup behind an "is the tip indexed?" guard. Returns the number of
    /// best-chain blocks indexed.
    pub fn backfill_height_index(&self, best_hash: &[u8; 32]) -> Result<usize, StorageError> {
        let mut indexed = 0;
        let mut cursor = *best_hash;
        loop {
            if cursor == [0u8; 32] {
                break; // reached the genesis sentinel / null parent
            }
            let block = match self.get_block(&cursor)? {
                Some(block) => block,
                None => break, // tip or an ancestor is missing — stop, stay degraded
            };
            self.store_block_height_index(block.height(), &cursor)?;
            indexed += 1;
            if block.height() == 0 {
                break; // genesis indexed; done
            }
            cursor = *block.prev_block_hash();
        }
        self.flush()?;
        Ok(indexed)
    }

    /// Get block hash by height
    pub fn get_block_by_height(&self, height: u64) -> Result<Option<Block>, StorageError> {
        if let Some(hash) = self.block_height_index.get(height.to_be_bytes())? {
            let hash_array: [u8; 32] = hash.as_ref().try_into().map_err(|_| {
                // ENHANCED ERROR CONTEXT: Invalid block hash length in height index
                // This indicates database corruption or incorrect data serialization
                StorageError::DatabaseError(format!(
                    "Invalid block hash length in height index at height {}. \
                     Expected 32 bytes, got {} bytes. \
                     This indicates database corruption in the block_height_index. \
                     Block hash data: {}. Consider running integrity check and repair.",
                    height,
                    hash.len(),
                    hex::encode(&hash[..hash.len().min(16)])
                ))
            })?;
            self.get_block(&hash_array)
        } else {
            Ok(None)
        }
    }

    /// Implement block pruning
    pub fn prune_blocks(&self, height: u64) -> Result<(), StorageError> {
        let mut pruned_count = 0;
        for i in 0..height {
            if let Some(hash) = self.block_height_index.get(i.to_be_bytes())? {
                self.blocks.remove(hash.as_ref())?;
                self.block_height_index.remove(i.to_be_bytes())?;
                pruned_count += 1;
            }
        }
        self.store_metadata(b"pruned_height", &height.to_be_bytes())?;
        tracing::info!("Pruned {} blocks up to height {}", pruned_count, height);
        Ok(())
    }

    /// Clear the database
    pub fn clear(&self) -> Result<(), StorageError> {
        self.blocks.clear()?;
        self.transactions.clear()?;
        self.utxos.clear()?;
        self.metadata.clear()?;
        self.block_height_index.clear()?;
        self.tx_index.clear()?;
        self.headers.clear()?;
        self.pending_blocks.clear()?;
        self.pending_blocks_meta.clear()?;
        self.pending_blocks_index.clear()?;
        self.spent_outputs.clear()?;
        Ok(())
    }

    /// Clear only the UTXO set
    pub fn clear_utxos(&self) -> Result<(), StorageError> {
        self.utxos.clear()?;
        Ok(())
    }

    /// Begin a transaction
    pub fn begin_transaction(&self) -> Result<(), StorageError> {
        // sled doesn't have explicit transaction begin/commit
        // This is a placeholder for transaction functionality
        Ok(())
    }

    /// Commit a transaction
    pub fn commit_transaction(&self) -> Result<(), StorageError> {
        // In sled, transactions are automatically committed.
        // This is a placeholder for databases that support explicit transactions.
        // The actual transaction handling would depend on the specific requirements.
        Ok(())
    }

    /// Rollback the current transaction
    pub fn rollback_transaction(&self) -> Result<(), StorageError> {
        // In sled, transactions are automatically committed and can't be rolled back easily.
        // This is a placeholder for databases that support explicit rollback.
        // For sled, we'd need to implement rollback differently, potentially using snapshots.
        Ok(())
    }

    /// Compact the database to reclaim space
    pub fn compact(&self) -> Result<(), StorageError> {
        // sled 0.34 doesn't have compact_range, so we just flush the database
        self.db.flush()?;

        // For each tree, use the regular sled tree flush
        self.blocks.flush()?;
        self.transactions.flush()?;
        self.utxos.flush()?;
        self.metadata.flush()?;
        self.block_height_index.flush()?;
        self.tx_index.flush()?;
        self.headers.flush()?;
        self.pending_blocks.flush()?;
        self.pending_blocks_meta.flush()?;
        self.pending_blocks_index.flush()?;

        Ok(())
    }

    /// Flush all pending writes to disk
    pub fn flush(&self) -> Result<(), StorageError> {
        self.db.flush()?;
        Ok(())
    }

    // NEW METHODS BELOW THIS LINE - Added for CorruptionHandler support

    /// List all trees (collections) in the database
    pub fn list_trees(&self) -> Result<Vec<String>, StorageError> {
        // Since sled doesn't have a direct method to list all trees,
        // we maintain a registry of known trees
        let tree_names = match self.get_metadata(b"tree_registry") {
            Ok(Some(data)) => {
                bincode::deserialize::<Vec<String>>(&data).map_err(StorageError::Serialization)?
            }
            _ => {
                // If no registry exists, return the known default trees
                vec![
                    BLOCKS_TREE.to_string(),
                    TXNS_TREE.to_string(),
                    HEADERS_TREE.to_string(),
                    UTXO_TREE.to_string(),
                    METADATA_TREE.to_string(),
                    BLOCK_HEIGHT_INDEX_TREE.to_string(),
                    TX_INDEX_TREE.to_string(),
                    PENDING_BLOCKS_TREE.to_string(),
                ]
            }
        };

        Ok(tree_names)
    }

    /// Open a specific tree by name
    pub fn open_tree(&self, name: &str) -> Result<sled::Tree, StorageError> {
        let tree = self.db.open_tree(name).map_err(StorageError::Database)?;

        // Register the tree if it's new
        self.register_tree(name)?;

        Ok(tree)
    }

    /// Register a tree in the tree registry
    fn register_tree(&self, name: &str) -> Result<(), StorageError> {
        let mut trees = match self.get_metadata(b"tree_registry") {
            Ok(Some(data)) => {
                bincode::deserialize::<Vec<String>>(&data).map_err(StorageError::Serialization)?
            }
            _ => Vec::new(),
        };

        // Add the tree if it's not already registered
        if !trees.contains(&name.to_string()) {
            trees.push(name.to_string());
            let serialized = bincode::serialize(&trees).map_err(StorageError::Serialization)?;
            self.store_metadata(b"tree_registry", &serialized)?;
        }

        Ok(())
    }

    /// Get a reference to the underlying sled database
    pub fn db(&self) -> &sled::Db {
        &self.db
    }

    /// Check if a specific tree contains a key
    pub fn tree_contains_key(&self, tree_name: &str, key: &[u8]) -> Result<bool, StorageError> {
        let tree = self.open_tree(tree_name)?;
        tree.contains_key(key).map_err(StorageError::Database)
    }

    /// Get raw data from a tree by key
    pub fn get_raw_data(&self, tree_name: &str, key: &[u8]) -> Result<Option<IVec>, StorageError> {
        let tree = self.open_tree(tree_name)?;
        tree.get(key).map_err(StorageError::Database)
    }

    /// Store raw data in a tree
    pub fn store_raw_data(
        &self,
        tree_name: &str,
        key: &[u8],
        value: &[u8],
    ) -> Result<(), StorageError> {
        let tree = self.open_tree(tree_name)?;
        tree.insert(key, value)
            .map(|_| ())
            .map_err(StorageError::Database)
    }

    /// Remove a key from a specific tree
    pub fn remove_from_tree(&self, tree_name: &str, key: &[u8]) -> Result<(), StorageError> {
        let tree = self.open_tree(tree_name)?;
        tree.remove(key).map(|_| ()).map_err(StorageError::Database)
    }

    /// Perform a database backup to a specific directory
    pub async fn backup_to(&self, backup_path: &Path) -> Result<(), StorageError> {
        use tokio::fs;

        // Ensure backup directory exists
        if let Some(parent) = backup_path.parent() {
            fs::create_dir_all(parent).await?;
        }

        // Flush database to ensure all changes are written
        self.flush()?;

        // Copy database files
        let db_path = self.path();

        // Get list of database files
        let db_dir = db_path.parent().unwrap_or(Path::new("."));
        let mut entries = fs::read_dir(db_dir).await?;

        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.is_file() && path.extension().map_or(false, |ext| ext == "sst") {
                if let Some(file_name) = path.file_name() {
                    let target_path = backup_path.join(file_name);
                    fs::copy(&path, &target_path).await?;
                }
            }
        }

        tracing::info!("Database backup created at {:?}", backup_path);
        Ok(())
    }

    /// Repair a corrupted tree by rebuilding it
    pub fn repair_tree(&self, tree_name: &str) -> Result<(), StorageError> {
        // Create a new temporary tree
        let temp_tree_name = format!("{}_repair", tree_name);
        let temp_tree = self.open_tree(&temp_tree_name)?;

        // Get the original tree
        let orig_tree = self.open_tree(tree_name)?;

        // Copy all valid data to the new tree
        for result in orig_tree.iter() {
            match result {
                Ok((key, value)) => {
                    // Only copy data that can be validated
                    if self.is_valid_record(tree_name, &key, &value)? {
                        temp_tree.insert(key, value)?;
                    }
                }
                Err(e) => {
                    tracing::error!("Error reading tree {}: {}", tree_name, e);
                    // Continue with other records
                }
            }
        }

        // Clear the original tree
        orig_tree.clear()?;

        // Copy data back from temp tree
        for result in temp_tree.iter() {
            if let Ok((key, value)) = result {
                orig_tree.insert(key, value)?;
            }
        }

        // Remove the temporary tree
        self.db.drop_tree(temp_tree_name.as_bytes())?;

        tracing::info!("Successfully repaired tree: {}", tree_name);
        Ok(())
    }

    /// Check if a record is valid based on its tree type
    fn is_valid_record(
        &self,
        tree_name: &str,
        key: &[u8],
        value: &[u8],
    ) -> Result<bool, StorageError> {
        // Empty values are always invalid
        if value.is_empty() {
            return Ok(false);
        }

        match tree_name {
            BLOCKS_TREE => match bincode::deserialize::<Block>(value) {
                Ok(block) => Ok(block.validate()),
                Err(_) => Ok(false),
            },
            TXNS_TREE => bincode::deserialize::<Transaction>(value)
                .map(|_| true)
                .or(Ok(false)),
            HEADERS_TREE => bincode::deserialize::<BlockHeader>(value)
                .map(|_| true)
                .or(Ok(false)),
            // For other trees like UTXO or metadata, we can't easily validate without context
            // so we just check if it's not empty
            _ => Ok(true),
        }
    }

    /// Insert a block into the database
    pub fn insert_block(&self, block: &Block) -> Result<(), StorageError> {
        let block_hash = block.hash();
        let block_data = bincode::serialize(block)?;
        self.blocks.insert(block_hash, block_data)?;
        Ok(())
    }

    /// Make every later [`Self::store_block`] fail after its write.
    #[cfg(test)]
    pub(crate) fn poison_block_filter_for_test(&self) {
        let filter = Arc::clone(&self.block_filter);
        let _ = std::thread::spawn(move || {
            let _guard = filter.write();
            panic!("poison the block filter lock");
        })
        .join();
    }

    /// Let `count` more atomic writes succeed and fail all later ones.
    #[cfg(test)]
    pub(crate) fn fail_writes_after_for_test(&self, count: Option<usize>) {
        *self.writes_until_failure.lock().unwrap() = count;
    }

    /// Every record of the trees that describe the active chain, as `tree:key` and value.
    #[cfg(test)]
    pub(crate) fn dump_active_state_for_test(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        [
            ("utxos", &self.utxos),
            ("metadata", &self.metadata),
            ("height", &self.block_height_index),
        ]
        .into_iter()
        .flat_map(|(name, tree)| {
            tree.iter().map(move |record| {
                let (key, value) = record.unwrap();
                ([name.as_bytes(), b":", &key].concat(), value.to_vec())
            })
        })
        .collect()
    }

    /// Raw persisted bytes of a block, bypassing the LRU cache and bloom filter,
    /// so tests can assert on what a restarted node would actually read back.
    #[cfg(test)]
    pub(crate) fn persisted_block_for_test(
        &self,
        block_hash: &[u8; 32],
    ) -> Result<Option<Block>, StorageError> {
        match self.blocks.get(block_hash)? {
            Some(data) => Ok(Some(bincode::deserialize(&data)?)),
            None => Ok(None),
        }
    }

    /// Set metadata in the database
    pub fn set_metadata(&self, key: &[u8], value: &[u8]) -> Result<(), StorageError> {
        self.metadata.insert(key, value)?;
        Ok(())
    }

    /// Record the block height at which a coinbase transaction was mined
    /// (used to enforce 100-block coinbase maturity before spending).
    pub fn record_coinbase_height(
        &self,
        tx_hash: &[u8; 32],
        height: u64,
    ) -> Result<(), StorageError> {
        let mut key = Vec::with_capacity(10 + 32);
        key.extend_from_slice(b"cb_height:");
        key.extend_from_slice(tx_hash);
        self.metadata.insert(key, &height.to_be_bytes())?;
        Ok(())
    }

    /// Look up the creation height of a coinbase transaction, if `tx_hash` is a
    /// recorded coinbase transaction.
    pub fn get_coinbase_height(&self, tx_hash: &[u8; 32]) -> Result<Option<u64>, StorageError> {
        let mut key = Vec::with_capacity(10 + 32);
        key.extend_from_slice(b"cb_height:");
        key.extend_from_slice(tx_hash);
        self.height_record(&key)
    }

    /// Read a height stored as 8 bytes. A record of another length is an error: "no record"
    /// would mean "not a coinbase", and skip the maturity rule.
    fn height_record(&self, key: &[u8]) -> Result<Option<u64>, StorageError> {
        self.metadata
            .get(key)?
            .map(|bytes| {
                <[u8; 8]>::try_from(bytes.as_ref())
                    .map(u64::from_be_bytes)
                    .map_err(|_| StorageError::DatabaseError("damaged height record".to_string()))
            })
            .transpose()
    }

    /// Remove a coinbase creation-height record (when its block is disconnected in a reorg).
    pub fn remove_coinbase_height(&self, tx_hash: &[u8; 32]) -> Result<(), StorageError> {
        let mut key = Vec::with_capacity(10 + 32);
        key.extend_from_slice(b"cb_height:");
        key.extend_from_slice(tx_hash);
        self.metadata.remove(key)?;
        Ok(())
    }

    /// Look up the authoritative block confirmation height of a UTXO (`utxo_h:<txid><vout>`).
    pub fn get_utxo_height(
        &self,
        tx_hash: &[u8; 32],
        index: u32,
    ) -> Result<Option<u64>, StorageError> {
        self.height_record(&crate::storage::reorg::utxo_height_meta_key(tx_hash, index))
    }

    /// Look up the per-block undo record persisted when `block_hash` was connected.
    pub fn get_block_undo(
        &self,
        block_hash: &[u8; 32],
    ) -> Result<Option<crate::storage::reorg::BlockUndoRecord>, StorageError> {
        let key = crate::storage::reorg::block_undo_meta_key(block_hash);
        match self.metadata.get(key)? {
            Some(bytes) => {
                let undo = bincode::deserialize(&bytes).map_err(|e| {
                    StorageError::DatabaseError(format!("Failed to deserialize block undo: {}", e))
                })?;
                Ok(Some(undo))
            }
            None => Ok(None),
        }
    }

    /// Get UTXO from the database
    pub fn get_utxo(
        &self,
        tx_hash: &[u8; 32],
        index: u32,
    ) -> Result<Option<supernova_core::types::transaction::TransactionOutput>, StorageError> {
        let key = create_utxo_key(tx_hash, index);
        match self.utxos.get(key)? {
            Some(data) => {
                let output = bincode::deserialize(&data)?;
                Ok(Some(output))
            }
            None => Ok(None),
        }
    }

    /// Scan live UTXOs matching any script in `target_scripts`, returning
    /// `(txid, vout, output, confirm_height)` for standalone wallets and explorers.
    pub fn find_utxos_by_scripts(
        &self,
        target_scripts: &[Vec<u8>],
    ) -> Result<
        Vec<(
            [u8; 32],
            u32,
            supernova_core::types::transaction::TransactionOutput,
            u64,
        )>,
        StorageError,
    > {
        if target_scripts.is_empty() {
            return Ok(Vec::new());
        }
        let targets: std::collections::HashSet<&[u8]> =
            target_scripts.iter().map(Vec::as_slice).collect();
        let mut matched = Vec::new();
        for item in self.utxos.iter() {
            let (key, val) = item?;
            if key.len() != 36 {
                continue;
            }
            let output: supernova_core::types::transaction::TransactionOutput =
                match bincode::deserialize(&val) {
                    Ok(o) => o,
                    Err(_) => continue,
                };
            if targets.contains(output.script_pubkey()) {
                let mut txid = [0u8; 32];
                txid.copy_from_slice(&key[..32]);
                let mut vout_bytes = [0u8; 4];
                vout_bytes.copy_from_slice(&key[32..36]);
                let vout = u32::from_be_bytes(vout_bytes);
                let confirm_height = self.get_utxo_height(&txid, vout)?.unwrap_or(0);
                matched.push((txid, vout, output, confirm_height));
            }
        }
        Ok(matched)
    }

    /// Find a mined transaction that still has an unspent output, and its block's height.
    ///
    /// There is no index from txid to block, but the UTXO set records where each unspent
    /// output was confirmed. Wallets need exactly these transactions, to check the amounts
    /// of the coins they are about to spend.
    pub fn find_transaction_with_unspent_output(
        &self,
        txid: &[u8; 32],
    ) -> Result<Option<(supernova_core::types::transaction::Transaction, u64)>, StorageError> {
        for item in self.utxos.scan_prefix(txid) {
            let (key, _) = item?;
            let Some(vout) = key.get(32..36).and_then(|b| b.try_into().ok()) else {
                continue;
            };
            let Some(height) = self.get_utxo_height(txid, u32::from_be_bytes(vout))? else {
                continue;
            };
            let Some(block) = self.get_block_by_height(height)? else {
                return Ok(None);
            };
            return Ok(block
                .transactions()
                .iter()
                .find(|tx| tx.hash() == *txid)
                .map(|tx| (tx.clone(), height)));
        }
        Ok(None)
    }

    /// Check that `path` holds a readable copy of a node database with an intact chain tip at
    /// or above `min_height`.
    pub(crate) fn verify_copy(path: &Path, min_height: u64) -> Result<bool, StorageError> {
        let db = sled::Config::new().path(path).open()?;
        let metadata = db.open_tree(METADATA_TREE)?;
        let height = match metadata.get(HEIGHT_KEY)? {
            Some(bytes) => match <[u8; 8]>::try_from(&bytes[..]) {
                Ok(bytes) => u64::from_be_bytes(bytes),
                Err(_) => return Ok(false),
            },
            None => 0,
        };
        if height < min_height {
            return Ok(false);
        }
        let Some(tip) = metadata.get(b"best_hash")? else {
            return Ok(true); // nothing mined yet
        };
        let indexed = db.open_tree(BLOCK_HEIGHT_INDEX_TREE)?.get(height.to_be_bytes())?;
        let Some(data) = db.open_tree(BLOCKS_TREE)?.get(&tip)? else {
            return Ok(false);
        };
        let block: Block = bincode::deserialize(&data)?;
        Ok(indexed.is_none_or(|hash| hash == tip) && block.hash()[..] == tip[..])
    }

    /// Execute a batch operation atomically
    pub fn execute_batch(&self, batch: BatchOperation) -> Result<(), StorageError> {
        if batch.is_empty() {
            return Ok(());
        }

        // Group operations by tree
        let mut ops_by_tree: HashMap<String, Vec<BatchOp>> = HashMap::new();
        for op in batch.operations {
            ops_by_tree
                .entry(op.tree().to_string())
                .or_default()
                .push(op);
        }

        // Execute operations for each tree
        for (tree_name, ops) in ops_by_tree {
            let tree = self.db.open_tree(&tree_name)?;

            // Use sled's batch operation
            let mut sled_batch = sled::Batch::default();

            for op in ops {
                match op {
                    BatchOp::Insert {
                        tree: _,
                        key,
                        value,
                    } => {
                        sled_batch.insert(key.as_slice(), value.as_slice());
                    }
                    BatchOp::Remove { tree: _, key } => {
                        sled_batch.remove(key.as_slice());
                    }
                }
            }

            // Apply the batch atomically
            tree.apply_batch(sled_batch)?;
        }

        Ok(())
    }

    /// Create a new batch operation
    pub fn create_batch(&self) -> BatchOperation {
        BatchOperation::new()
    }

    /// Set database configuration
    pub fn set_config(&mut self, config: BlockchainDBConfig) -> Result<(), StorageError> {
        // Update bloom filters if the configuration changed
        if (config.use_bloom_filters != self.config.use_bloom_filters
            || config.bloom_filter_capacity != self.config.bloom_filter_capacity
            || config.bloom_filter_fpr != self.config.bloom_filter_fpr)
            && config.use_bloom_filters
        {
            // Create new bloom filters with the new settings
            self.block_filter = Arc::new(RwLock::new(BloomFilter::new(
                config.bloom_filter_capacity,
                config.bloom_filter_fpr,
            )));

            self.tx_filter = Arc::new(RwLock::new(BloomFilter::new(
                config.bloom_filter_capacity,
                config.bloom_filter_fpr,
            )));

            // Initialize with existing data
            self.init_bloom_filters()?;
        }

        // Update pending block settings
        self.pending_block_expiry = config.pending_block_expiry;
        self.max_pending_blocks = config.max_pending_blocks;

        // Update internal configuration
        self.config = config;

        Ok(())
    }

    /// Get the current database configuration
    pub fn get_config(&self) -> &BlockchainDBConfig {
        &self.config
    }

    /// Verify the integrity of the database
    pub fn verify_integrity(
        &self,
        level: IntegrityCheckLevel,
        repair: bool,
    ) -> Result<IntegrityCheckResult, StorageError> {
        let start_time = std::time::Instant::now();
        let mut result = IntegrityCheckResult {
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            passed: true,
            check_level: level,
            issues: Vec::new(),
            duration_ms: 0,
            items_checked: 0,
        };

        // Basic check of critical metadata (all levels)
        self.verify_metadata(&mut result, repair)?;

        // For all levels except Quick, check block headers and indices
        if level != IntegrityCheckLevel::Quick {
            self.verify_block_headers(&mut result, repair)?;
            self.verify_indices(&mut result, repair)?;
        }

        // For Standard level and beyond, check block-transaction references
        if level >= IntegrityCheckLevel::Standard {
            self.verify_block_transactions(&mut result, repair)?;
        }

        // For Comprehensive level and beyond, check all transactions and UTXO set
        if level >= IntegrityCheckLevel::Comprehensive {
            self.verify_transactions(&mut result, repair)?;
            self.verify_utxo_set(&mut result, repair)?;
        }

        // For Deep level, perform cross-reference verification
        if level == IntegrityCheckLevel::Deep {
            self.verify_cross_references(&mut result, repair)?;
        }

        // Update result
        result.duration_ms = start_time.elapsed().as_millis() as u64;
        result.passed = result.issues.iter().all(|issue| !issue.is_critical);

        Ok(result)
    }

    /// Verify critical metadata
    fn verify_metadata(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        // Check if basic metadata exists
        let basic_keys = ["height", "best_block_hash"];

        for key in basic_keys.iter() {
            if self.metadata.get(key.as_bytes())?.is_none() {
                result.issues.push(IntegrityIssue {
                    issue_type: IntegrityIssueType::MissingItem,
                    description: format!("Missing critical metadata: {}", key),
                    key: Some(key.as_bytes().to_vec()),
                    tree: METADATA_TREE.to_string(),
                    is_critical: true,
                });

                if repair {
                    // Try to repair by scanning database to find best chain
                    if *key == "height" {
                        // Find highest valid height
                        let mut max_height = 0;
                        for result in self.block_height_index.iter() {
                            let (key, _) = result?;
                            if key.len() == 8 {
                                let mut height_bytes = [0u8; 8];
                                height_bytes.copy_from_slice(&key);
                                let height = u64::from_be_bytes(height_bytes);
                                if height > max_height {
                                    max_height = height;
                                }
                            }
                        }

                        // If we found a valid height, repair it
                        if max_height > 0 {
                            self.metadata
                                .insert("height".as_bytes(), &max_height.to_be_bytes())?;
                        }
                    }
                }
            }

            result.items_checked += 1;
        }

        Ok(())
    }

    /// Verify block headers and their consistency
    fn verify_block_headers(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        // Check if headers match their hash
        let mut headers_checked = 0;
        for item in self.headers.iter() {
            let (key, value) = item?;

            // Skip if key isn't 32 bytes (not a block hash)
            if key.len() != 32 {
                continue;
            }

            // Deserialize header
            match bincode::deserialize::<BlockHeader>(&value) {
                Ok(header) => {
                    // Calculate hash and verify it matches the key
                    let computed_hash = header.hash();
                    let mut stored_hash = [0u8; 32];
                    stored_hash.copy_from_slice(&key);

                    if computed_hash != stored_hash {
                        result.issues.push(IntegrityIssue {
                            issue_type: IntegrityIssueType::HashMismatch,
                            description: format!(
                                "Block header hash mismatch. Stored: {}, Computed: {}",
                                hex::encode(&stored_hash[0..4]),
                                hex::encode(&computed_hash[0..4]),
                            ),
                            key: Some(key.to_vec()),
                            tree: HEADERS_TREE.to_string(),
                            is_critical: true,
                        });
                    }
                }
                Err(e) => {
                    result.issues.push(IntegrityIssue {
                        issue_type: IntegrityIssueType::InvalidFormat,
                        description: format!("Failed to deserialize block header: {}", e),
                        key: Some(key.to_vec()),
                        tree: HEADERS_TREE.to_string(),
                        is_critical: true,
                    });

                    if repair {
                        // Remove invalid header
                        self.headers.remove(&key)?;
                    }
                }
            }

            headers_checked += 1;
            result.items_checked += 1;
        }

        Ok(())
    }

    /// Verify indices for consistency
    fn verify_indices(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        // Check height -> hash index consistency
        let mut batch = self.create_batch();
        let mut indices_checked = 0;

        for item in self.block_height_index.iter() {
            let (key, value) = item?;

            // Check if the hash exists
            if self.blocks.get(&value)?.is_none() {
                result.issues.push(IntegrityIssue {
                    issue_type: IntegrityIssueType::BrokenReference,
                    description: format!(
                        "Height index references non-existent block: {}",
                        hex::encode(&value[0..4])
                    ),
                    key: Some(key.to_vec()),
                    tree: BLOCK_HEIGHT_INDEX_TREE.to_string(),
                    is_critical: false,
                });

                if repair {
                    batch.remove(BLOCK_HEIGHT_INDEX_TREE, &key)?;
                }
            }

            indices_checked += 1;
            result.items_checked += 1;
        }

        // Check tx index consistency
        for item in self.tx_index.iter() {
            let (key, value) = item?;

            // Check if the transaction exists
            if self.transactions.get(&key)?.is_none() {
                result.issues.push(IntegrityIssue {
                    issue_type: IntegrityIssueType::BrokenReference,
                    description: format!(
                        "Transaction index references non-existent transaction: {}",
                        hex::encode(&key[0..4])
                    ),
                    key: Some(key.to_vec()),
                    tree: TX_INDEX_TREE.to_string(),
                    is_critical: false,
                });

                if repair {
                    batch.remove(TX_INDEX_TREE, &key)?;
                }
            }

            indices_checked += 1;
            result.items_checked += 1;
        }

        // Execute repairs if needed
        if repair && !batch.is_empty() {
            self.execute_batch(batch)?;
        }

        Ok(())
    }

    /// Verify block-transaction references
    fn verify_block_transactions(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        let mut blocks_checked = 0;
        let mut batch = self.create_batch();

        for item in self.blocks.iter() {
            let (key, value) = item?;

            // Deserialize block
            match bincode::deserialize::<Block>(&value) {
                Ok(block) => {
                    // Check if each transaction exists
                    for tx in block.transactions() {
                        let tx_hash = tx.hash();

                        if self.transactions.get(tx_hash)?.is_none() {
                            result.issues.push(IntegrityIssue {
                                issue_type: IntegrityIssueType::BrokenReference,
                                description: format!(
                                    "Block {} references non-existent transaction {}",
                                    hex::encode(&key[0..4]),
                                    hex::encode(&tx_hash[0..4])
                                ),
                                key: Some(key.to_vec()),
                                tree: BLOCKS_TREE.to_string(),
                                is_critical: true,
                            });

                            if repair {
                                // Store missing transaction
                                let tx_data = bincode::serialize(tx)?;
                                batch.insert(TXNS_TREE, tx_hash, tx_data)?;
                            }
                        }
                    }
                }
                Err(e) => {
                    result.issues.push(IntegrityIssue {
                        issue_type: IntegrityIssueType::InvalidFormat,
                        description: format!("Failed to deserialize block: {}", e),
                        key: Some(key.to_vec()),
                        tree: BLOCKS_TREE.to_string(),
                        is_critical: true,
                    });
                }
            }

            blocks_checked += 1;
            result.items_checked += 1;
        }

        // Execute repairs if needed
        if repair && !batch.is_empty() {
            self.execute_batch(batch)?;
        }

        Ok(())
    }

    /// Verify all transactions
    fn verify_transactions(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        let mut transactions_checked = 0;
        let mut batch = self.create_batch();

        for item in self.transactions.iter() {
            let (key, value) = item?;

            // Try to deserialize transaction
            match bincode::deserialize::<Transaction>(&value) {
                Ok(tx) => {
                    // Verify hash matches key
                    let computed_hash = tx.hash();
                    let mut stored_hash = [0u8; 32];

                    if key.len() == 32 {
                        stored_hash.copy_from_slice(&key);

                        if computed_hash != stored_hash {
                            result.issues.push(IntegrityIssue {
                                issue_type: IntegrityIssueType::HashMismatch,
                                description: format!(
                                    "Transaction hash mismatch. Stored: {}, Computed: {}",
                                    hex::encode(&stored_hash[0..4]),
                                    hex::encode(&computed_hash[0..4])
                                ),
                                key: Some(key.to_vec()),
                                tree: TXNS_TREE.to_string(),
                                is_critical: true,
                            });
                        }
                    } else {
                        result.issues.push(IntegrityIssue {
                            issue_type: IntegrityIssueType::InvalidFormat,
                            description: "Transaction key is not 32 bytes".to_string(),
                            key: Some(key.to_vec()),
                            tree: TXNS_TREE.to_string(),
                            is_critical: false,
                        });

                        if repair {
                            // Remove invalid transaction and store with correct key
                            batch.remove(TXNS_TREE, &key)?;
                            batch.insert(TXNS_TREE, computed_hash, &value)?;
                        }
                    }
                }
                Err(e) => {
                    result.issues.push(IntegrityIssue {
                        issue_type: IntegrityIssueType::InvalidFormat,
                        description: format!("Failed to deserialize transaction: {}", e),
                        key: Some(key.to_vec()),
                        tree: TXNS_TREE.to_string(),
                        is_critical: true,
                    });

                    if repair {
                        batch.remove(TXNS_TREE, &key)?;
                    }
                }
            }

            transactions_checked += 1;
            result.items_checked += 1;
        }

        // Execute repairs if needed
        if repair && !batch.is_empty() {
            self.execute_batch(batch)?;
        }

        Ok(())
    }

    /// Verify UTXO set integrity
    fn verify_utxo_set(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        let mut utxos_checked = 0;
        let mut batch = self.create_batch();

        for item in self.utxos.iter() {
            let (key, value) = item?;

            // Try to parse UTXO key (tx_hash + output_index)
            if key.len() < 36 {
                result.issues.push(IntegrityIssue {
                    issue_type: IntegrityIssueType::InvalidFormat,
                    description: "UTXO key is invalid (too short)".to_string(),
                    key: Some(key.to_vec()),
                    tree: UTXO_TREE.to_string(),
                    is_critical: false,
                });

                if repair {
                    batch.remove(UTXO_TREE, &key)?;
                }
                continue;
            }

            // Extract tx_hash from key
            let mut tx_hash = [0u8; 32];
            tx_hash.copy_from_slice(&key[0..32]);

            // Check if the transaction exists
            if self.transactions.get(tx_hash)?.is_none() {
                result.issues.push(IntegrityIssue {
                    issue_type: IntegrityIssueType::BrokenReference,
                    description: format!(
                        "UTXO references non-existent transaction: {}",
                        hex::encode(&tx_hash[0..4])
                    ),
                    key: Some(key.to_vec()),
                    tree: UTXO_TREE.to_string(),
                    is_critical: false,
                });

                if repair {
                    batch.remove(UTXO_TREE, &key)?;
                }
            }

            utxos_checked += 1;
            result.items_checked += 1;
        }

        // Execute repairs if needed
        if repair && !batch.is_empty() {
            self.execute_batch(batch)?;
        }

        Ok(())
    }

    /// Perform deep cross-reference verification
    fn verify_cross_references(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        // This is the most comprehensive check that verifies relationships
        // between different components of the database

        // 1. Verify block chain consistency (each block references a valid parent)
        self.verify_blockchain_consistency(result, repair)?;

        // 2. Verify UTXO set completeness (all UTXOs exist in their transactions)
        self.verify_utxo_completeness(result, repair)?;

        // 3. Verify best chain is valid
        self.verify_best_chain(result, repair)?;

        Ok(())
    }

    /// Verify that blocks form a valid chain
    fn verify_blockchain_consistency(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        let mut blocks_checked = 0;
        let mut orphaned_blocks = Vec::new();

        for item in self.blocks.iter() {
            let (key, value) = item?;

            if key.len() != 32 {
                continue;
            }

            match bincode::deserialize::<Block>(&value) {
                Ok(block) => {
                    // Skip genesis block (has no parent)
                    let prev_hash = block.prev_block_hash();
                    let is_genesis = *prev_hash == [0u8; 32];

                    if !is_genesis {
                        // Check if parent exists
                        if self.blocks.get(prev_hash)?.is_none() {
                            result.issues.push(IntegrityIssue {
                                issue_type: IntegrityIssueType::BrokenReference,
                                description: format!(
                                    "Block {} references non-existent parent {}",
                                    hex::encode(&key[0..4]),
                                    hex::encode(&prev_hash[0..4])
                                ),
                                key: Some(key.to_vec()),
                                tree: BLOCKS_TREE.to_string(),
                                is_critical: false,
                            });

                            orphaned_blocks.push(key.to_vec());
                        }
                    }
                }
                Err(_) => {
                    // Already handled in transaction verification
                }
            }

            blocks_checked += 1;
            result.items_checked += 1;
        }

        // If repairing, move orphaned blocks to the pending_blocks tree
        if repair && !orphaned_blocks.is_empty() {
            let mut batch = self.create_batch();

            for orphan_key in orphaned_blocks {
                if let Some(block_data) = self.blocks.get(&orphan_key)? {
                    // Create metadata for the pending block
                    let mut block_hash = [0u8; 32];
                    block_hash.copy_from_slice(&orphan_key);

                    // Store as pending block
                    batch.insert(PENDING_BLOCKS_TREE, &orphan_key, &block_data)?;

                    // Create metadata
                    let metadata = PendingBlockMetadata::new(block_hash, None, None);
                    let meta_data = bincode::serialize(&metadata)?;
                    batch.insert(PENDING_BLOCKS_META_TREE, &orphan_key, meta_data)?;

                    // Remove from main blocks tree
                    batch.remove(BLOCKS_TREE, &orphan_key)?;
                }
            }

            // Execute batch
            self.execute_batch(batch)?;
        }

        Ok(())
    }

    /// Verify that all UTXOs are valid outputs in their transactions
    fn verify_utxo_completeness(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        let mut utxos_checked = 0;
        let mut invalid_utxos = Vec::new();

        for item in self.utxos.iter() {
            let (key, _) = item?;

            if key.len() < 36 {
                continue;
            }

            // Extract transaction hash and output index
            let mut tx_hash = [0u8; 32];
            tx_hash.copy_from_slice(&key[0..32]);
            let mut index_bytes = [0u8; 4];
            index_bytes.copy_from_slice(&key[32..36]);
            let output_index = u32::from_be_bytes(index_bytes);

            // Check if transaction exists and has this output
            match self.get_transaction(&tx_hash)? {
                Some(tx) => {
                    let outputs = tx.outputs();
                    if output_index as usize >= outputs.len() {
                        result.issues.push(IntegrityIssue {
                            issue_type: IntegrityIssueType::BrokenReference,
                            description: format!(
                                "UTXO references non-existent output {} in transaction {}",
                                output_index,
                                hex::encode(&tx_hash[0..4])
                            ),
                            key: Some(key.to_vec()),
                            tree: UTXO_TREE.to_string(),
                            is_critical: false,
                        });

                        invalid_utxos.push(key.to_vec());
                    }
                }
                None => {
                    // Already handled in UTXO set verification
                    invalid_utxos.push(key.to_vec());
                }
            }

            utxos_checked += 1;
            result.items_checked += 1;
        }

        // Remove invalid UTXOs if repairing
        if repair && !invalid_utxos.is_empty() {
            let mut batch = self.create_batch();

            for utxo_key in invalid_utxos {
                batch.remove(UTXO_TREE, &utxo_key)?;
            }

            self.execute_batch(batch)?;
        }

        Ok(())
    }

    /// Verify that the best chain is valid
    fn verify_best_chain(
        &self,
        result: &mut IntegrityCheckResult,
        repair: bool,
    ) -> Result<(), StorageError> {
        // Get current best block hash
        if let Some(best_hash_data) = self.metadata.get("best_block_hash".as_bytes())? {
            let mut best_hash = [0u8; 32];
            if best_hash_data.len() == 32 {
                best_hash.copy_from_slice(&best_hash_data);

                // Check if this block exists
                if self.blocks.get(best_hash)?.is_none() {
                    result.issues.push(IntegrityIssue {
                        issue_type: IntegrityIssueType::BrokenReference,
                        description: format!(
                            "Best block hash references non-existent block {}",
                            hex::encode(&best_hash[0..4])
                        ),
                        key: Some("best_block_hash".as_bytes().to_vec()),
                        tree: METADATA_TREE.to_string(),
                        is_critical: true,
                    });

                    if repair {
                        // Find highest valid block and use that as best hash
                        if let Some(height_data) = self.metadata.get("height".as_bytes())? {
                            if height_data.len() == 8 {
                                let mut height_bytes = [0u8; 8];
                                height_bytes.copy_from_slice(&height_data);
                                let height = u64::from_be_bytes(height_bytes);

                                // Try to find a valid block at this height or lower
                                for h in (0..=height).rev() {
                                    let height_key = h.to_be_bytes();
                                    if let Some(hash_data) =
                                        self.block_height_index.get(height_key)?
                                    {
                                        if hash_data.len() == 32 {
                                            // Check if this block exists
                                            if self.blocks.get(&hash_data)?.is_some() {
                                                // Found a valid block, use it as best hash
                                                self.metadata.insert(
                                                    "best_block_hash".as_bytes(),
                                                    &hash_data,
                                                )?;

                                                // Update height if needed
                                                if h != height {
                                                    self.metadata.insert(
                                                        "height".as_bytes(),
                                                        &h.to_be_bytes(),
                                                    )?;
                                                }

                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        result.items_checked += 1;
        Ok(())
    }

    /// Get the latest integrity check result
    pub fn get_latest_integrity_check(&self) -> Result<Option<IntegrityCheckResult>, StorageError> {
        if let Some(data) = self.metadata.get("latest_integrity_check".as_bytes())? {
            let result: IntegrityCheckResult = bincode::deserialize(&data)?;
            Ok(Some(result))
        } else {
            Ok(None)
        }
    }

    /// Store integrity check result
    pub fn store_integrity_check_result(
        &self,
        result: &IntegrityCheckResult,
    ) -> Result<(), StorageError> {
        let data = bincode::serialize(result)?;
        self.metadata
            .insert("latest_integrity_check".as_bytes(), data.as_slice())?;
        Ok(())
    }

    /// Optimize database performance
    pub fn optimize_for_performance(&self) -> Result<(), StorageError> {
        // Flush any pending writes to ensure a clean state
        self.db.flush()?;

        // Compact the database to reclaim space and optimize on-disk structure
        self.compact()?;

        // Optimize trees based on their access patterns
        for tree_name in self.list_trees()? {
            let tree = self.open_tree(&tree_name)?;

            match tree_name.as_str() {
                BLOCKS_TREE => {
                    // Blocks are rarely accessed in random order, optimize for sequential reads
                    // Note: sled doesn't have set_merge_operator, so we skip this optimization
                }
                TXNS_TREE => {
                    // Transactions are frequently accessed by hash, optimize for random reads
                    // Keep merge operator as default to optimize space
                }
                UTXO_TREE => {
                    // UTXOs are frequently accessed and modified, optimize for both reads and writes
                    // Note: sled doesn't have set_merge_operator, so we skip this optimization
                }
                _ => {
                    // Use default optimization for other trees
                }
            }
        }

        Ok(())
    }

    /// Optimize caching strategy
    pub fn optimize_caching(&mut self, memory_budget_mb: usize) -> Result<(), StorageError> {
        // Allocate memory budget across different components based on their importance
        let total_budget_bytes = memory_budget_mb * 1024 * 1024;

        // Allocate memory budget based on importance:
        // - UTXO set: 40% (most frequently accessed)
        // - Blocks: 20% (less frequently accessed but large)
        // - Transactions: 25% (frequently accessed)
        // - Others: 15% (headers, metadata, etc.)

        let utxo_budget = (total_budget_bytes as f64 * 0.4) as usize;
        let blocks_budget = (total_budget_bytes as f64 * 0.2) as usize;
        let tx_budget = (total_budget_bytes as f64 * 0.25) as usize;
        let _others_budget = total_budget_bytes - utxo_budget - blocks_budget - tx_budget;

        // Update bloom filter capacities based on available memory
        if self.config.use_bloom_filters {
            let block_filter_capacity = blocks_budget / 100; // Each block requires ~100 bytes in filter
            let tx_filter_capacity = tx_budget / 50; // Each tx requires ~50 bytes in filter

            let mut block_filter = self.block_filter.write().map_err(|e| {
                StorageError::LockPoisoned(format!("Block filter write lock poisoned: {}", e))
            })?;
            *block_filter = BloomFilter::new(
                block_filter_capacity.max(1000), // At least 1000 items
                self.config.bloom_filter_fpr,
            );

            let mut tx_filter = self.tx_filter.write().map_err(|e| {
                StorageError::LockPoisoned(format!("Transaction filter write lock poisoned: {}", e))
            })?;
            *tx_filter = BloomFilter::new(
                tx_filter_capacity.max(10000), // At least 10000 items
                self.config.bloom_filter_fpr,
            );
        }

        // Update the configuration
        self.config.cache_size = total_budget_bytes;
        self.config.bloom_filter_capacity = utxo_budget / 30; // Each UTXO requires ~30 bytes in filter

        // Reinitialize bloom filters with existing data
        if self.config.use_bloom_filters {
            self.init_bloom_filters()?;
        }

        Ok(())
    }

    /// Initialize and preload frequently accessed data to improve performance
    pub fn preload_critical_data(&self) -> Result<(), StorageError> {
        // Preload UTXO set into memory (this can be expensive but speeds up future operations)
        let mut utxo_count = 0;
        for result in self.utxos.iter() {
            let (key, _value) = result?;

            // Add to bloom filter
            if self.config.use_bloom_filters {
                let mut tx_filter = self.tx_filter.write().map_err(|e| {
                    StorageError::LockPoisoned(format!(
                        "Transaction filter write lock poisoned: {}",
                        e
                    ))
                })?;
                tx_filter.insert(&key);
            }

            utxo_count += 1;

            // Limit preloading to avoid excessive memory usage
            if utxo_count > 1_000_000 {
                break;
            }
        }

        // Preload recent blocks (last 1000 blocks)
        let current_height = self.get_height()?;
        let start_height = if current_height > 1000 {
            current_height - 1000
        } else {
            0
        };

        for height in start_height..=current_height {
            let height_key = height.to_be_bytes();
            if let Some(hash) = self.block_height_index.get(height_key)? {
                // This will load the block into sled's internal cache
                self.blocks.get(&hash)?;

                // Also preload the header
                self.headers.get(&hash)?;
            }
        }

        Ok(())
    }

    /// Optimize batch operations with enhanced batching efficiency
    pub fn execute_optimized_batch(&self, batch: BatchOperation) -> Result<(), StorageError> {
        if batch.is_empty() {
            return Ok(());
        }

        // Group operations by tree for better efficiency
        let mut tree_operations: std::collections::HashMap<String, Vec<BatchOp>> =
            std::collections::HashMap::new();

        for op in batch.operations {
            tree_operations
                .entry(op.tree().to_string())
                .or_default()
                .push(op);
        }

        // Execute operations tree by tree to reduce context switching
        for (tree_name, ops) in tree_operations {
            let tree = self.open_tree(&tree_name)?;

            // Create a tree-specific batch for better performance
            let mut tree_batch = sled::Batch::default();

            for op in ops {
                match op {
                    BatchOp::Insert { key, value, .. } => {
                        tree_batch.insert(key.clone(), value.as_slice());

                        // Update bloom filters if enabled
                        if self.config.use_bloom_filters {
                            if tree_name == BLOCKS_TREE {
                                if let Ok(mut block_filter) = self.block_filter.write() {
                                    block_filter.insert(&key);
                                }
                                // Silently ignore lock failures during restore
                            } else if tree_name == TXNS_TREE {
                                if let Ok(mut tx_filter) = self.tx_filter.write() {
                                    tx_filter.insert(&key);
                                }
                                // Silently ignore lock failures during restore
                            }
                        }
                    }
                    BatchOp::Remove { key, .. } => {
                        tree_batch.remove(key.clone());
                    }
                }
            }

            // Apply the batch to the tree
            tree.apply_batch(tree_batch)?;
        }

        Ok(())
    }

    /// Asynchronously flush database to disk, optimized for performance
    pub async fn async_flush(&self) -> Result<(), StorageError> {
        // Create a clone of the database reference to use in the async task
        let db_clone = Arc::clone(&self.db);

        // Spawn a task to perform the flush
        let task = tokio::task::spawn_blocking(move || db_clone.flush());

        // Await the result of the flush operation
        task.await
            .map_err(|e| StorageError::DatabaseError(format!("Async flush failed: {}", e)))?
            .map(|_| ()) // Discard the usize result and return ()
            .map_err(StorageError::Database)
    }

    /// Invalidate caches when necessary (e.g., during chain reorganization)
    pub fn invalidate_caches(&mut self) -> Result<(), StorageError> {
        if let Some(block_cache) = &self.block_cache {
            block_cache.clear();
        }

        if let Some(tx_cache) = &self.tx_cache {
            tx_cache.clear();
        }

        if let Some(header_cache) = &self.header_cache {
            header_cache.clear();
        }

        if let Some(utxo_cache) = &self.utxo_cache {
            utxo_cache.clear();
        }

        if self.config.use_bloom_filters {
            {
                if let Ok(mut block_filter) = self.block_filter.write() {
                    block_filter.clear();
                }
                // Silently ignore lock failures during clear
            } // Lock is dropped here

            {
                if let Ok(mut tx_filter) = self.tx_filter.write() {
                    tx_filter.clear();
                }
                // Silently ignore lock failures during clear
            } // Lock is dropped here

            // Reinitialize bloom filters
            self.init_bloom_filters()?;
        }

        Ok(())
    }

    /// Create a new in-memory database for testing
    pub fn create_in_memory() -> Result<Self, StorageError> {
        let config = sled::Config::new().temporary(true);
        let db = config.open()?;

        let db_config = BlockchainDBConfig::default();

        let blocks = db.open_tree(BLOCKS_TREE)?;
        let transactions = db.open_tree(TXNS_TREE)?;
        let utxos = db.open_tree(UTXO_TREE)?;
        let metadata = db.open_tree(METADATA_TREE)?;
        let block_height_index = db.open_tree(BLOCK_HEIGHT_INDEX_TREE)?;
        let tx_index = db.open_tree(TX_INDEX_TREE)?;
        let headers = db.open_tree(HEADERS_TREE)?;
        let pending_blocks = db.open_tree(PENDING_BLOCKS_TREE)?;
        let pending_blocks_meta = db.open_tree(PENDING_BLOCKS_META_TREE)?;
        let pending_blocks_index = db.open_tree(PENDING_BLOCKS_INDEX_TREE)?;
        let spent_outputs = db.open_tree(SPENT_OUTPUTS_TREE)?;

        let block_filter = Arc::new(RwLock::new(BloomFilter::new(
            db_config.bloom_filter_capacity,
            db_config.bloom_filter_fpr,
        )));

        let tx_filter = Arc::new(RwLock::new(BloomFilter::new(
            db_config.bloom_filter_capacity,
            db_config.bloom_filter_fpr,
        )));

        let block_cache = if db_config.use_lru_cache {
            Some(Arc::new(BlockCache::new(db_config.block_cache_capacity, BLOCK_CACHE_MAX_BYTES)))
        } else {
            None
        };

        let tx_cache = if db_config.use_lru_cache {
            Some(Arc::new(DatabaseCache::new(db_config.tx_cache_capacity)))
        } else {
            None
        };

        let header_cache = if db_config.use_lru_cache {
            Some(Arc::new(DatabaseCache::new(
                db_config.header_cache_capacity,
            )))
        } else {
            None
        };

        let utxo_cache = if db_config.use_lru_cache {
            Some(Arc::new(DatabaseCache::new(db_config.utxo_cache_capacity)))
        } else {
            None
        };

        Ok(Self {
            db: Arc::new(db),
            db_path: std::path::PathBuf::from(":memory:"),
            blocks,
            transactions,
            utxos,
            metadata,
            block_height_index,
            tx_index,
            headers,
            pending_blocks,
            pending_blocks_meta,
            pending_blocks_index,
            spent_outputs,
            pending_block_expiry: db_config.pending_block_expiry,
            max_pending_blocks: db_config.max_pending_blocks,
            block_filter,
            tx_filter,
            config: db_config,
            block_cache,
            tx_cache,
            header_cache,
            utxo_cache,
            #[cfg(test)]
            writes_until_failure: Arc::default(),
        })
    }

    /// Get block hash by height
    pub fn get_block_hash_by_height(&self, height: u64) -> Result<Option<[u8; 32]>, StorageError> {
        let height_key = height.to_be_bytes();
        if let Some(hash_data) = self.block_height_index.get(height_key)? {
            if hash_data.len() == 32 {
                let mut hash = [0u8; 32];
                hash.copy_from_slice(&hash_data);
                Ok(Some(hash))
            } else {
                Err(StorageError::InvalidBlock)
            }
        } else {
            Ok(None)
        }
    }

    /// Get block height by hash
    pub fn get_block_height(&self, block_hash: &[u8; 32]) -> Result<Option<u64>, StorageError> {
        // The stored block knows its height; the index says whether it is on the active chain.
        let Some(block) = self.get_block(block_hash)? else {
            return Ok(None);
        };
        let height = block.height();
        let on_active_chain = self.get_block_hash_by_height(height)? == Some(*block_hash);
        Ok(on_active_chain.then_some(height))
    }

    /// Get the block that contains a specific transaction
    pub fn get_transaction_block(
        &self,
        tx_hash: &[u8; 32],
    ) -> Result<Option<[u8; 32]>, StorageError> {
        // Check if we have an index for this transaction
        if let Some(block_hash_data) = self.tx_index.get(tx_hash)? {
            if block_hash_data.len() == 32 {
                let mut block_hash = [0u8; 32];
                block_hash.copy_from_slice(&block_hash_data);
                Ok(Some(block_hash))
            } else {
                Err(StorageError::InvalidBlock)
            }
        } else {
            Ok(None)
        }
    }

    /// Get a transaction output
    pub fn get_transaction_output(
        &self,
        tx_hash: &[u8; 32],
        vout: u32,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let utxo_key = create_utxo_key(tx_hash, vout);
        if let Some(output_data) = self.utxos.get(&utxo_key)? {
            Ok(Some(output_data.to_vec()))
        } else {
            Ok(None)
        }
    }

    /// Check if an output is spent
    pub fn is_output_spent(
        &self,
        tx_hash: &[u8; 32],
        vout: u32,
    ) -> Result<Option<[u8; 32]>, StorageError> {
        let utxo_key = create_utxo_key(tx_hash, vout);

        // First check if the UTXO exists (if it does, it's unspent)
        if self.utxos.contains_key(&utxo_key)? {
            return Ok(None); // Not spent
        }

        // Check the spent outputs index to find which transaction spent it
        if let Some(spending_tx_hash) = self.spent_outputs.get(&utxo_key)? {
            if spending_tx_hash.len() == 32 {
                let mut hash = [0u8; 32];
                hash.copy_from_slice(&spending_tx_hash);
                Ok(Some(hash))
            } else {
                Err(StorageError::InvalidBlock)
            }
        } else {
            // Output doesn't exist in UTXO set or spent outputs
            // This could mean it never existed or database is incomplete
            Ok(None)
        }
    }

    /// Mark an output as spent by a specific transaction
    pub fn mark_output_spent(
        &self,
        tx_hash: &[u8; 32],
        vout: u32,
        spending_tx_hash: &[u8; 32],
    ) -> Result<(), StorageError> {
        let utxo_key = create_utxo_key(tx_hash, vout);

        // Remove from UTXO set
        self.remove_utxo(tx_hash, vout)?;

        // Add to spent outputs index
        self.spent_outputs.insert(&utxo_key, spending_tx_hash)?;

        Ok(())
    }

    /// Mark an output as unspent (used during reorg)
    pub fn mark_output_unspent(
        &self,
        tx_hash: &[u8; 32],
        vout: u32,
        output_data: &[u8],
    ) -> Result<(), StorageError> {
        let utxo_key = create_utxo_key(tx_hash, vout);

        // Remove from spent outputs index
        self.spent_outputs.remove(&utxo_key)?;

        // Add back to UTXO set
        self.store_utxo(tx_hash, vout, output_data)?;

        Ok(())
    }

    /// Get the transaction that spent a specific output
    pub fn get_spending_transaction(
        &self,
        tx_hash: &[u8; 32],
        vout: u32,
    ) -> Result<Option<[u8; 32]>, StorageError> {
        let utxo_key = create_utxo_key(tx_hash, vout);

        if let Some(spending_tx_hash) = self.spent_outputs.get(&utxo_key)? {
            if spending_tx_hash.len() == 32 {
                let mut hash = [0u8; 32];
                hash.copy_from_slice(&spending_tx_hash);
                Ok(Some(hash))
            } else {
                Err(StorageError::InvalidBlock)
            }
        } else {
            Ok(None)
        }
    }

    /// Get current blockchain height
    pub fn get_height(&self) -> Result<u64, StorageError> {
        if let Some(height_bytes) = self.get_metadata(HEIGHT_KEY)? {
            let height = u64::from_be_bytes(
                height_bytes[..]
                    .try_into()
                    .map_err(|_| {
                        // ENHANCED ERROR CONTEXT: Invalid height metadata during blockchain height retrieval
                        // This is CRITICAL - affects all blockchain operations
                        StorageError::DatabaseError(format!(
                            "Invalid height metadata in database. Expected 8 bytes for u64 height, got {} bytes. \
                             Raw metadata: {}. \
                             This is a CRITICAL error indicating database corruption of the HEIGHT_KEY metadata. \
                             All blockchain operations depend on accurate height tracking. \
                             Immediate database integrity check and recovery required.",
                            height_bytes.len(),
                            hex::encode(&height_bytes[..height_bytes.len().min(32)])
                        ))
                    })?,
            );
            Ok(height)
        } else {
            Ok(0)
        }
    }

    /// Set current blockchain height
    pub fn set_height(&self, height: u64) -> Result<(), StorageError> {
        self.store_metadata(HEIGHT_KEY, &height.to_be_bytes())
    }

    /// Perform a health check on the database
    ///
    /// Verifies that the database is accessible and functional by:
    /// 1. Reading the current height metadata
    /// 2. Verifying the blocks tree is accessible
    ///
    /// Returns Ok(()) if healthy, Err with details if not.
    pub fn health_check(&self) -> Result<(), StorageError> {
        // Try to read height metadata - this exercises the metadata tree
        let _ = self.get_height()?;
        
        // Do not call `len()` here: sled counts by reading every stored block, and this
        // check is served to anyone through `/health/ready`.
        //
        // Try to verify the database is not in a corrupted state
        // by checking if we can iterate (quickly)
        if let Some(first) = self.blocks.first()? {
            // Just verify we can read the first entry
            let _ = first;
        }
        
        Ok(())
    }

    // ===== ARCHITECTURAL BRIDGE ADAPTER METHODS =====
    // These methods provide compatibility for the node layer

    /// Get the best block hash (adapter method)
    pub fn get_best_block_hash(&self) -> Result<[u8; 32], StorageError> {
        // Get the current height
        let height = self.get_height()?;

        // Get the block hash at that height
        if let Some(hash) = self.get_block_hash_by_height(height)? {
            Ok(hash)
        } else {
            // No blocks yet, return genesis hash
            Ok([0u8; 32])
        }
    }

    /// Get the best block (adapter method)
    pub fn get_best_block(&self) -> Result<Option<Block>, StorageError> {
        let hash = self.get_best_block_hash()?;
        if hash == [0u8; 32] {
            Ok(None)
        } else {
            self.get_block(&hash)
        }
    }

    /// Check if a block exists (adapter method)
    pub fn has_block(&self, block_hash: &[u8; 32]) -> Result<bool, StorageError> {
        // Check bloom filter first for fast negative lookups
        if self.config.use_bloom_filters {
            let block_filter = self.block_filter.read().map_err(|_| {
                // ENHANCED ERROR CONTEXT: Bloom filter lock poisoned during block existence check
                // This degrades performance but doesn't prevent operation (falls back to database query)
                StorageError::DatabaseError(format!(
                    "Bloom filter read lock poisoned during block existence check for block {}. \
                     Lock poisoning occurred due to panic in another thread while accessing the filter. \
                     This forces fallback to slower database query instead of fast bloom filter lookup. \
                     Performance impact: ~10-100x slower lookups. Filter may need rebuilding.",
                    hex::encode(&block_hash[..8])
                ))
            })?;
            if !block_filter.contains(block_hash) {
                return Ok(false);
            }
        }

        // Check if key exists in database
        Ok(self.blocks.contains_key(block_hash)?)
    }

    /// Get total block count (adapter method)
    pub fn get_block_count(&self) -> Result<u64, StorageError> {
        // Return height + 1 (since height is 0-indexed)
        Ok(self.get_height()? + 1)
    }

    // ===== END ADAPTER METHODS =====

    /// Get the total number of UTXOs in the database
    pub fn get_utxo_count(&self) -> Result<u64, StorageError> {
        Ok(self.utxos.len() as u64)
    }

    /// Get the total number of transactions stored in the database.
    ///
    /// Returns the actual number of entries in the transactions tree rather
    /// than an estimate, so callers can report a real statistic.
    pub fn get_transaction_count(&self) -> Result<u64, StorageError> {
        Ok(self.transactions.len() as u64)
    }

    /// Get the actual on-disk size of the database in bytes.
    ///
    /// Delegates to the underlying storage engine so callers report the real
    /// disk footprint rather than a block-count-based estimate.
    pub fn get_chain_size_bytes(&self) -> Result<u64, StorageError> {
        Ok(self.db.size_on_disk()?)
    }
}

/// Build the `utxos` tree key for an outpoint: `tx_hash || index.to_be_bytes()`
/// (36 bytes). Exposed to the reorg planner so its change-set keys match the
/// non-transactional `store_utxo`/`remove_utxo` byte format exactly.
pub(crate) fn create_utxo_key(tx_hash: &[u8; 32], index: u32) -> Vec<u8> {
    let mut key = Vec::with_capacity(36);
    key.extend_from_slice(tx_hash);
    key.extend_from_slice(&index.to_be_bytes());
    key
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("Database error: {0}")]
    Database(#[from] sled::Error),
    #[error("Serialization error: {0}")]
    Serialization(#[from] bincode::Error),
    #[error("Serialization error")]
    SerializationError,
    #[error("Invalid block")]
    InvalidBlock,
    #[error("Block is on a branch with too little work to be stored unasked")]
    UnrequestedFork,
    #[error("Invalid chain reorganization")]
    InvalidChainReorganization,
    #[error("Database error: {0}")]
    DatabaseError(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Database restore error")]
    RestoreError,
    #[error("Backup verification failed")]
    BackupVerificationFailed,
    #[error("Key not found: {0}")]
    KeyNotFound(String),
    #[error("Checkpoint error: {0}")]
    CheckpointError(String),
    #[error("Pending block expired")]
    PendingBlockExpired,
    #[error("Pending block invalid")]
    PendingBlockInvalid,
    #[error("Lock poisoned: {0}")]
    LockPoisoned(String),
    #[error("UTXO locked: {0}")]
    UtxoLocked(String),
    #[error("Invalid transaction: {0}")]
    InvalidTransaction(String),
}

// Add these implementations after the enum definition
impl From<serde_json::Error> for StorageError {
    fn from(err: serde_json::Error) -> Self {
        // Convert JSON error to a database error
        StorageError::DatabaseError(format!("JSON serialization error: {}", err))
    }
}

impl From<crate::storage::journal::WalError> for StorageError {
    fn from(err: crate::storage::journal::WalError) -> Self {
        StorageError::DatabaseError(format!("WAL error: {}", err))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrityCheckResult {
    /// Timestamp of the check
    pub timestamp: u64,
    /// Whether the check passed
    pub passed: bool,
    /// Level of the check
    pub check_level: IntegrityCheckLevel,
    /// Detected issues (if any)
    pub issues: Vec<IntegrityIssue>,
    /// Duration of the check in milliseconds
    pub duration_ms: u64,
    /// Number of items verified
    pub items_checked: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum IntegrityCheckLevel {
    /// Fast check of critical structures only
    Quick,
    /// Standard check of important data
    Standard,
    /// Comprehensive check of all data
    Comprehensive,
    /// Deep verification with cross-references
    Deep,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrityIssue {
    /// Type of issue
    pub issue_type: IntegrityIssueType,
    /// Description of the issue
    pub description: String,
    /// Affected key (if applicable)
    pub key: Option<Vec<u8>>,
    /// Tree where the issue was found
    pub tree: String,
    /// Whether the issue is critical
    pub is_critical: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntegrityIssueType {
    /// Missing item that should exist
    MissingItem,
    /// Invalid data format
    InvalidFormat,
    /// Corrupted data
    Corrupted,
    /// Hash mismatch
    HashMismatch,
    /// Index inconsistency
    IndexInconsistency,
    /// Reference to non-existent item
    BrokenReference,
    /// Other issue
    Other,
}

#[cfg(test)]
mod tests {
    /// `/health/ready` calls this without a login, so it must not read every stored block.
    #[test]
    fn health_check_does_not_scan_the_blocks() {
        use std::time::{Duration, Instant};
        let dir = tempdir().unwrap();
        let db = BlockchainDB::new(dir.path()).unwrap();
        for i in 0..20_000u32 {
            db.blocks.insert(i.to_be_bytes(), vec![0u8; 500]).unwrap();
        }
        // The best of several runs, so that a busy machine does not matter.
        let best = |runs: u32, work: &dyn Fn()| -> Duration {
            let time = |_| {
                let start = Instant::now();
                work();
                start.elapsed()
            };
            (0..runs).map(time).min().unwrap()
        };
        let one_scan = best(3, &|| assert_eq!(db.blocks.len(), 20_000));
        let ten_checks = best(5, &|| (0..10).for_each(|_| db.health_check().unwrap()));
        assert!(ten_checks < one_scan, "10 checks took {ten_checks:?}, one scan {one_scan:?}");
    }

    #[test]
    fn block_cache_is_limited_by_size() {
        let block = |n: u32| {
            Block::new(
                supernova_core::types::block::BlockHeader::new(1, [0; 32], [0; 32], 0, 0x207f_ffff, n),
                vec![],
            )
        };
        let cache = super::BlockCache::new(1_000, 100);
        for n in 0..50u32 {
            cache.insert(&n.to_be_bytes(), block(n), 30);
        }
        // Replacing an entry must not count it twice.
        for _ in 0..10 {
            cache.insert(&49u32.to_be_bytes(), block(49), 30);
        }
        cache.insert(b"huge", block(0), 101);
        let inner = cache.inner.read().unwrap();
        assert_eq!((inner.0.len(), inner.1), (3, 90));
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn apply_reorg_atomically_is_all_or_nothing() {
        use crate::storage::reorg::{ReorgChangeSet, ReorgOp};
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path()).unwrap();

        // A committed change-set lands every op across the trees it touches.
        let mut cs = ReorgChangeSet::new();
        cs.put_meta(b"reorg_k".to_vec(), b"v1".to_vec());
        cs.put_height_index(7, [7u8; 32]);
        db.apply_reorg_atomically(&cs).unwrap();
        assert_eq!(db.get_metadata(b"reorg_k").unwrap().as_deref(), Some(&b"v1"[..]));
        assert_eq!(db.get_block_hash_by_height(7).unwrap(), Some([7u8; 32]));

        // An aborting change-set discards ALL of its ops atomically: the writes
        // it staged before the abort never appear, and the deletes it staged
        // never take effect — so the prior committed state is untouched. This is
        // exactly the crash-safety the no-op begin/commit/rollback never gave.
        let mut bad = ReorgChangeSet::new();
        bad.put_meta(b"reorg_k2".to_vec(), b"v2".to_vec()); // would add
        bad.del_height_index(7); // would delete the committed index entry
        bad.put_height_index(8, [8u8; 32]); // would add
        bad.ops.push(ReorgOp::AbortForTest);
        assert!(db.apply_reorg_atomically(&bad).is_err());

        assert_eq!(
            db.get_metadata(b"reorg_k2").unwrap(),
            None,
            "staged write before abort must be discarded"
        );
        assert_eq!(
            db.get_block_hash_by_height(7).unwrap(),
            Some([7u8; 32]),
            "staged delete before abort must be discarded"
        );
        assert_eq!(
            db.get_block_hash_by_height(8).unwrap(),
            None,
            "second staged write before abort must be discarded"
        );
    }

    #[test]
    fn test_block_storage() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let block = Block::new_with_params(1, [0u8; 32], Vec::new(), 0);
        let block_hash = block.hash();

        let block_data = bincode::serialize(&block)?;
        db.store_block(&block_hash, &block_data)?;

        let retrieved = db.get_block(&block_hash)?.unwrap();
        assert_eq!(block.hash(), retrieved.hash());

        Ok(())
    }

    #[test]
    fn test_block_header_storage() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let header = BlockHeader::new(1, [0u8; 32], [0u8; 32], 0, 0, 0);
        let header_hash = header.hash();

        let header_data = bincode::serialize(&header)?;
        db.store_block_header(&header_hash, &header_data)?;

        let retrieved = db.get_block_header(&header_hash)?.unwrap();
        assert_eq!(header.hash(), retrieved.hash());

        Ok(())
    }

    #[test]
    fn test_pending_block_storage() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let block = Block::new_with_params(1, [0u8; 32], Vec::new(), 0);
        let block_hash = block.hash();

        let block_data = bincode::serialize(&block)?;
        db.store_pending_block(&block_hash, &block_data, None, None, None)?;

        assert_eq!(db.count_pending_blocks()?, 1);

        let retrieved = db.get_pending_block(&block_hash)?.unwrap();
        assert_eq!(block.hash(), retrieved.hash());

        db.remove_pending_block(&block_hash)?;
        assert_eq!(db.count_pending_blocks()?, 0);

        Ok(())
    }

    #[test]
    fn test_transaction_storage() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let tx = Transaction::new(1, Vec::new(), Vec::new(), 0);
        let tx_hash = tx.hash();

        let tx_data = bincode::serialize(&tx)?;
        db.store_transaction(&tx_hash, &tx_data)?;

        let retrieved = db.get_transaction(&tx_hash)?.unwrap();
        assert_eq!(tx.hash(), retrieved.hash());

        Ok(())
    }

    #[test]
    fn test_transaction_count_and_chain_size_are_real() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        // Empty database reports zero transactions.
        assert_eq!(db.get_transaction_count()?, 0);

        // Store a couple of distinct transactions and confirm the count
        // reflects the actual number stored (not an estimate).
        let tx1 = Transaction::new(1, Vec::new(), Vec::new(), 0);
        let tx2 = Transaction::new(2, Vec::new(), Vec::new(), 0);
        db.store_transaction(&tx1.hash(), &bincode::serialize(&tx1)?)?;
        db.store_transaction(&tx2.hash(), &bincode::serialize(&tx2)?)?;
        assert_eq!(db.get_transaction_count()?, 2);

        // On-disk size is a real, non-panicking measurement.
        let _ = db.get_chain_size_bytes()?;

        Ok(())
    }

    #[test]
    fn test_metadata_storage() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let key = b"test_key";
        let value = b"test_value";

        db.store_metadata(key, value)?;
        let retrieved = db.get_metadata(key)?.unwrap();

        assert_eq!(retrieved.as_ref(), value);

        Ok(())
    }

    // Additional tests for new methods

    #[test]
    fn test_list_trees() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let trees = db.list_trees()?;
        assert!(trees.contains(&BLOCKS_TREE.to_string()));
        assert!(trees.contains(&TXNS_TREE.to_string()));

        Ok(())
    }

    #[test]
    fn test_open_tree() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let custom_tree = db.open_tree("custom_tree")?;
        custom_tree.insert(b"test_key", b"test_value")?;

        let value = custom_tree.get(b"test_key")?.unwrap();
        assert_eq!(value.as_ref(), b"test_value");

        Ok(())
    }

    #[test]
    fn test_tree_contains_key() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        // Store a test value
        db.store_metadata(b"test_key", b"test_value")?;

        assert!(db.tree_contains_key(METADATA_TREE, b"test_key")?);
        assert!(!db.tree_contains_key(METADATA_TREE, b"non_existent_key")?);

        Ok(())
    }

    #[test]
    fn test_repair_tree() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        // Create a test tree with some valid and some "invalid" data
        let tree_name = "test_repair_tree";
        db.store_raw_data(tree_name, b"valid_key", b"valid_value")?;
        db.store_raw_data(tree_name, b"empty_value_key", b"")?; // This would be considered invalid

        // Repair the tree
        db.repair_tree(tree_name)?;

        // Check that the valid data is still there
        let valid_data = db.get_raw_data(tree_name, b"valid_key")?;
        assert_eq!(valid_data.unwrap().as_ref(), b"valid_value");

        // The invalid data should be gone
        let invalid_data = db.get_raw_data(tree_name, b"empty_value_key")?;
        assert!(invalid_data.is_none());

        Ok(())
    }

    #[test]
    fn test_spent_output_tracking() -> Result<(), StorageError> {
        let temp_dir = tempdir().unwrap();
        let db = BlockchainDB::new(temp_dir.path())?;

        let tx_hash = [1u8; 32];
        let spending_tx_hash = [2u8; 32];
        let output_data = b"test_output";
        let vout = 0;

        // Store a UTXO
        db.store_utxo(&tx_hash, vout, output_data)?;

        // Check it's not spent
        assert_eq!(db.is_output_spent(&tx_hash, vout)?, None);

        // Mark it as spent
        db.mark_output_spent(&tx_hash, vout, &spending_tx_hash)?;

        // Check it's now spent and returns the correct spending transaction
        assert_eq!(db.is_output_spent(&tx_hash, vout)?, Some(spending_tx_hash));
        assert_eq!(
            db.get_spending_transaction(&tx_hash, vout)?,
            Some(spending_tx_hash)
        );

        // Mark it as unspent again (simulating a reorg)
        db.mark_output_unspent(&tx_hash, vout, output_data)?;

        // Check it's unspent again
        assert_eq!(db.is_output_spent(&tx_hash, vout)?, None);
        assert_eq!(db.get_spending_transaction(&tx_hash, vout)?, None);

        Ok(())
    }
}
