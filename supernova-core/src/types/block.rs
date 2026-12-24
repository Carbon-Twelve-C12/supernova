use crate::hash::{hash_sha3_512_256, Hash256};
use crate::types::transaction::Transaction;
use crate::util::merkle::MerkleTree;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::error;

/// Maximum consensus block size in bytes (16 MiB, aligned with `MAX_BLOCK_WEIGHT = 16,000,000 WU`
/// under the 4:1 post-quantum witness discount and `config/mainnet.toml` 16 MiB Gossipsub ceiling).
pub const MAX_BLOCK_SIZE: usize = 16 * 1024 * 1024;

/// Maximum consensus block weight in weight units (16,000,000 WU under 4:1 PQ witness discount).
pub const MAX_BLOCK_WEIGHT: u64 = crate::types::weight::MAX_BLOCK_WEIGHT;

/// Canonical serialized block header size in bytes:
/// version(4) + prev_block_hash(32) + merkle_root(32) + timestamp(8) + bits(4) + nonce(4) = 84.
pub const BLOCK_HEADER_SERIALIZED_SIZE: usize = 84;

/// Canonical BIP-141 witness commitment header (`OP_RETURN 0x24 0xaa21a9ed`).
pub const WITNESS_COMMITMENT_HEADER: [u8; 6] = [0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed];

// Placeholder network protocol types for compilation compatibility
pub mod network_protocol {

    #[derive(Debug, Clone)]
    pub struct BlockHeader {
        pub version: u32,
        pub prev_block_hash: [u8; 32],
        pub merkle_root: [u8; 32],
        pub timestamp: u64,
        pub bits: u32,
        pub nonce: u32,
    }

    #[derive(Debug, Clone)]
    pub struct Block {
        // Placeholder fields
    }
}

/// BlockHeader structure representing the header of a block in the blockchain
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BlockHeader {
    /// Block version
    pub version: u32,

    /// Hash of the previous block header
    pub prev_block_hash: Hash256,

    /// Merkle root of the transactions in this block
    pub merkle_root: Hash256,

    /// Timestamp of the block (seconds since Unix epoch)
    pub timestamp: u64,

    /// Target difficulty bits
    pub bits: u32,

    /// Nonce used for proof of work
    pub nonce: u32,

    /// Height of this block in the blockchain
    pub height: u64,
}

impl BlockHeader {
    /// Create a new block header
    pub fn new(
        version: u32,
        prev_block_hash: Hash256,
        merkle_root: Hash256,
        timestamp: u64,
        bits: u32,
        nonce: u32,
    ) -> Self {
        Self {
            version,
            prev_block_hash,
            merkle_root,
            timestamp,
            bits,
            nonce,
            height: 0, // Default height, should be set by chain state
        }
    }

    /// Create a new block header with height
    pub fn new_with_height(
        version: u32,
        prev_block_hash: Hash256,
        merkle_root: Hash256,
        timestamp: u64,
        bits: u32,
        nonce: u32,
        height: u64,
    ) -> Self {
        Self {
            version,
            prev_block_hash,
            merkle_root,
            timestamp,
            bits,
            nonce,
            height,
        }
    }

    /// Calculate the NIST FIPS 202 SHA3-512 Proof-of-Work hash of this block header
    pub fn hash(&self) -> Hash256 {
        hash_sha3_512_256(&self.serialize_for_hash())
    }

    /// Serialize this header for hashing
    fn serialize_for_hash(&self) -> Vec<u8> {
        let mut buffer = Vec::new();

        // Version (Little Endian)
        buffer.extend_from_slice(&self.version.to_le_bytes());
        // Previous Block Hash (Little Endian)
        buffer.extend_from_slice(&self.prev_block_hash);
        // Merkle Root (Little Endian)
        buffer.extend_from_slice(&self.merkle_root);
        // Timestamp (Little Endian)
        buffer.extend_from_slice(&self.timestamp.to_le_bytes());
        // Target difficulty bits (Little Endian)
        buffer.extend_from_slice(&self.bits.to_le_bytes());
        // Nonce (Little Endian)
        buffer.extend_from_slice(&self.nonce.to_le_bytes());

        buffer
    }

    /// Check if the block header hash meets the target difficulty
    pub fn meets_target(&self) -> bool {
        let target = bits_to_target(self.bits);
        let hash_val = self.hash();

        // Compare as 256-bit little-endian integers
        // Start from the most significant byte (last element in little-endian)
        for i in (0..32).rev() {
            if hash_val[i] < target[i] {
                return true;
            } else if hash_val[i] > target[i] {
                return false;
            }
            // If equal, continue to next byte
        }
        // If all bytes are equal, hash meets target
        true
    }

    /// Increment the nonce for mining
    pub fn increment_nonce(&mut self) {
        self.nonce = self.nonce.wrapping_add(1);
    }

    /// Convert to the network protocol format
    pub fn to_protocol_header(&self) -> network_protocol::BlockHeader {
        network_protocol::BlockHeader {
            version: self.version,
            prev_block_hash: self.prev_block_hash,
            merkle_root: self.merkle_root,
            timestamp: self.timestamp,
            bits: self.bits,
            nonce: self.nonce,
        }
    }

    /// Create from network protocol format
    pub fn from_protocol_header(header: &network_protocol::BlockHeader) -> Self {
        Self {
            version: header.version,
            prev_block_hash: header.prev_block_hash,
            merkle_root: header.merkle_root,
            timestamp: header.timestamp,
            bits: header.bits,
            nonce: header.nonce,
            height: 0, // Height must be set separately by chain state
        }
    }

    /// Get the height (returns the stored height)
    pub fn height(&self) -> u64 {
        self.height
    }

    /// Get version
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Get bits value
    pub fn bits(&self) -> u32 {
        self.bits
    }

    /// Get the hash of the previous block
    pub fn prev_block_hash(&self) -> &[u8; 32] {
        &self.prev_block_hash
    }

    /// Get timestamp
    pub fn timestamp(&self) -> u64 {
        self.timestamp
    }

    /// Get merkle root
    pub fn merkle_root(&self) -> &[u8; 32] {
        &self.merkle_root
    }

    /// Set the height of this block header
    pub fn set_height(&mut self, height: u64) {
        self.height = height;
    }

    /// Set the timestamp of this block header
    pub fn set_timestamp(&mut self, timestamp: u64) {
        self.timestamp = timestamp;
    }

    /// Set the nonce of this block header
    pub fn set_nonce(&mut self, nonce: u32) {
        self.nonce = nonce;
    }

    /// Get the target as a 256-bit value
    pub fn target(&self) -> [u8; 32] {
        bits_to_target(self.bits)
    }
}

impl fmt::Display for BlockHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlockHeader {{ version: {}, prev_block: {}, merkle_root: {}, timestamp: {}, bits: {:#x}, nonce: {} }}",
            self.version,
            hex::encode(self.prev_block_hash),
            hex::encode(self.merkle_root),
            self.timestamp,
            self.bits,
            self.nonce
        )
    }
}

/// Convert difficulty bits to a target hash
/// Compact representation: target = coefficient * 256^(exponent - 3)
pub(crate) fn bits_to_target(bits: u32) -> [u8; 32] {
    let mut target = [0u8; 32];

    // Extract the exponent (size in bytes) and coefficient
    let exponent = ((bits >> 24) & 0xFF) as usize;
    let coefficient = bits & 0x00FFFFFF;

    // Calculate the target based on the formula: target = coefficient * 256^(exponent-3)
    // The target is stored in little-endian (least significant byte first)
    
    if exponent <= 3 {
        // Handle special case where exponent <= 3
        // The coefficient itself needs to be shifted right
        let shift = 8 * (3 - exponent);
        let value = coefficient >> shift;
        target[0] = (value & 0xFF) as u8;
        if value > 0xFF {
            target[1] = ((value >> 8) & 0xFF) as u8;
        }
        if value > 0xFFFF {
            target[2] = ((value >> 16) & 0xFF) as u8;
        }
    } else if exponent <= 32 {
        // Normal case: place coefficient bytes starting at position (exponent - 3)
        // in little-endian order (lowest byte first)
        let start_pos = exponent - 3;
        
        // Place the 3 coefficient bytes in little-endian order
        if start_pos < 32 {
            target[start_pos] = (coefficient & 0xFF) as u8;
        }
        if start_pos + 1 < 32 {
            target[start_pos + 1] = ((coefficient >> 8) & 0xFF) as u8;
        }
        if start_pos + 2 < 32 {
            target[start_pos + 2] = ((coefficient >> 16) & 0xFF) as u8;
        }
    }

    target
}

/// Block structure representing a full block in the blockchain
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Block {
    /// Block header
    pub header: BlockHeader,

    /// Transactions in this block
    pub transactions: Vec<Transaction>,
}

/// Explicitly typed archival witness-pruned block.
///
/// Retains `header` and witness-stripped `transactions` (preserving every `txid`
/// and `header.merkle_root` bit-for-bit) while preventing pruned blocks from
/// accidentally entering full-block validation or P2P relay paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrunedBlock {
    pub header: BlockHeader,
    pub transactions: Vec<Transaction>,
}

impl PrunedBlock {
    /// Verify that the pruned block's transactions still match `header.merkle_root`.
    pub fn verify_merkle_root(&self) -> bool {
        if self.transactions.is_empty() {
            return self.header.merkle_root == [0u8; 32];
        }
        let tx_hashes: Vec<Hash256> = self.transactions.iter().map(|tx| tx.hash()).collect();
        MerkleTree::new(&tx_hashes).root_hash() == self.header.merkle_root
    }
}

impl Block {
    /// Create a new block
    pub fn new(header: BlockHeader, transactions: Vec<Transaction>) -> Self {
        Self {
            header,
            transactions,
        }
    }

    /// Create a new block with specific parameters
    pub fn new_with_params(
        version: u32,
        prev_block_hash: Hash256,
        transactions: Vec<Transaction>,
        bits: u32,
    ) -> Self {
        // Calculate Merkle root
        let merkle_root = if transactions.is_empty() {
            [0; 32]
        } else {
            let tx_hashes: Vec<Hash256> = transactions.iter().map(|tx| tx.hash()).collect();
            let merkle_tree = MerkleTree::new(&tx_hashes);
            merkle_tree.root_hash()
        };

        // Create timestamp. `duration_since(UNIX_EPOCH)` only fails if the
        // system clock predates 1970; fall back to 0 rather than panicking
        // mid-block-construction. A timestamp of 0 will be rejected by
        // consensus validation (median-time-past check), so the failure
        // surfaces at the validator instead of crashing the miner.
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_else(|_| {
                error!("system clock is before UNIX_EPOCH; emitting timestamp=0");
                std::time::Duration::ZERO
            })
            .as_secs();

        // Create header
        let header = BlockHeader::new(
            version,
            prev_block_hash,
            merkle_root,
            timestamp,
            bits,
            0, // Initial nonce
        );

        Self {
            header,
            transactions,
        }
    }

    /// Get the block hash
    pub fn hash(&self) -> Hash256 {
        self.header.hash()
    }

    /// Calculate the Merkle root of the transactions
    pub fn calculate_merkle_root(&self) -> Hash256 {
        if self.transactions.is_empty() {
            return [0; 32];
        }

        // Get transaction hashes
        let tx_hashes: Vec<Hash256> = self.transactions.iter().map(|tx| tx.hash()).collect();

        // Create Merkle tree
        let merkle_tree = MerkleTree::new(&tx_hashes);
        merkle_tree.root_hash()
    }

    /// Verify that the block meets the target difficulty
    pub fn verify_proof_of_work(&self) -> bool {
        self.header.meets_target()
    }

    /// Verify the Merkle root matches the transactions
    pub fn verify_merkle_root(&self) -> bool {
        let calculated = self.calculate_merkle_root();
        calculated == self.header.merkle_root
    }

    /// Calculate the SegWit-style Witness Merkle Root over `[wtxid_0 (=0), wtxid_1, ...]`.
    ///
    /// Commits to every post-quantum signature and witness stack in the block while
    /// keeping `header.merkle_root` strictly over non-malleable `txid`s.
    pub fn calculate_witness_merkle_root(&self) -> Hash256 {
        if self.transactions.is_empty() {
            return [0u8; 32];
        }
        let mut wtxids: Vec<Hash256> = Vec::with_capacity(self.transactions.len());
        // Coinbase wtxid is fixed to [0u8; 32] per BIP-141.
        wtxids.push([0u8; 32]);
        for tx in &self.transactions[1..] {
            wtxids.push(tx.wtxid());
        }
        MerkleTree::new(&wtxids).root_hash()
    }

    /// Build the canonical coinbase `OP_RETURN` witness commitment script:
    /// `[0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed || SHA3-256(witness_root || witness_nonce)]` (38 bytes).
    pub fn witness_commitment_script(&self, witness_nonce: &[u8; 32]) -> Vec<u8> {
        use sha3::{Digest, Sha3_256};
        let witness_root = self.calculate_witness_merkle_root();
        let mut hasher = Sha3_256::new();
        hasher.update(witness_root);
        hasher.update(witness_nonce);
        let commitment = hasher.finalize();

        let mut script = Vec::with_capacity(38);
        script.extend_from_slice(&WITNESS_COMMITMENT_HEADER);
        script.extend_from_slice(&commitment);
        script
    }

    /// Returns `true` if any non-coinbase transaction in this block carries
    /// segregated post-quantum signature or per-input witness data.
    pub fn has_witness_transactions(&self) -> bool {
        self.transactions
            .iter()
            .skip(1)
            .any(|tx| tx.signature_data().is_some() || tx.has_witness())
    }

    /// Verify the coinbase witness commitment per BIP-141 rules.
    ///
    /// - The coinbase MUST NOT carry `signature_data`, and may carry a witness only together
    ///   with a commitment output. Neither the txid nor the wtxid of a coinbase covers these
    ///   bytes, so otherwise any relayer could pad a block without changing its hash.
    /// - Whenever ANY non-coinbase transaction carries `signature_data` or per-input
    ///   witness data, a valid `WITNESS_COMMITMENT_HEADER` output in the coinbase is
    ///   **mandatory** (omitting it fails consensus).
    /// - When a `WITNESS_COMMITMENT_HEADER` output is present (last matching output
    ///   with `len >= 38`), the coinbase input MUST carry exactly one 32-byte witness
    ///   nonce item, and `out.script_pubkey()[..38]` MUST equal
    ///   `WITNESS_COMMITMENT_HEADER || SHA3-256(witness_merkle_root || witness_nonce)`.
    pub fn verify_witness_commitment(&self) -> bool {
        let Some(coinbase) = self.transactions.first() else {
            return false;
        };
        if coinbase.signature_data().is_some() {
            return false;
        }
        let commitment_output = coinbase.outputs().iter().rev().find(|out| {
            out.script_pubkey().len() >= 38
                && out.script_pubkey().starts_with(&WITNESS_COMMITMENT_HEADER)
        });
        let Some(out) = commitment_output else {
            // Only witness-free blocks (e.g., genesis or coinbase-only blocks) may omit
            // the witness commitment output. Any block carrying PQ signatures or witnesses,
            // in the coinbase too, MUST commit to them.
            return !self.has_witness_transactions() && !coinbase.has_witness();
        };
        let Some(first_input) = coinbase.inputs().first() else {
            return false;
        };
        let witness = first_input.witness();
        if witness.len() != 1 || witness[0].len() != 32 {
            return false;
        }
        let mut nonce = [0u8; 32];
        nonce.copy_from_slice(&witness[0]);
        let expected = self.witness_commitment_script(&nonce);
        out.script_pubkey()[..38] == expected[..38]
    }

    /// Total block weight in weight units (`header_size * 4 + sum(tx.weight())`).
    ///
    /// Uses checked addition and saturates to `u64::MAX` on overflow so consensus
    /// checks (`block_weight() > MAX_BLOCK_WEIGHT`) fail closed.
    pub fn block_weight(&self) -> u64 {
        let header_weight = (BLOCK_HEADER_SERIALIZED_SIZE as u64).saturating_mul(4);
        self.transactions.iter().fold(header_weight, |acc, tx| {
            acc.checked_add(tx.weight().value()).unwrap_or(u64::MAX)
        })
    }

    /// Produce a witness-pruned archival copy of this block.
    ///
    /// Strips all post-quantum `signature_data` and per-input `witness` stacks from
    /// SegWit (`version >= 2`) transactions while preserving `header.merkle_root` and
    /// every transaction's `txid()` bit-for-bit.
    pub fn prune_witnesses(&self) -> Block {
        let pruned_txs: Vec<Transaction> = self
            .transactions
            .iter()
            .map(|tx| tx.strip_witness())
            .collect();
        Block {
            header: self.header.clone(),
            transactions: pruned_txs,
        }
    }

    /// Produce an explicitly typed archival witness-pruned block that cannot be
    /// confused with a full witness-bearing consensus block during relay/re-validation.
    pub fn prune_witnesses_archival(&self) -> PrunedBlock {
        PrunedBlock {
            header: self.header.clone(),
            transactions: self
                .transactions
                .iter()
                .map(|tx| tx.strip_witness())
                .collect(),
        }
    }

    /// Validate the block structure and proof of work
    pub fn validate(&self) -> bool {
        // Enforce consensus block size ceiling (16 MiB) and weight ceiling (16M WU)
        if self.size() > MAX_BLOCK_SIZE || self.block_weight() > MAX_BLOCK_WEIGHT {
            return false;
        }

        // Verify proof of work
        if !self.verify_proof_of_work() {
            return false;
        }

        // Verify Merkle root
        if !self.verify_merkle_root() {
            return false;
        }

        // Verify SegWit witness commitment if present
        if !self.verify_witness_commitment() {
            return false;
        }

        // Validate transactions
        if !self.validate_transactions() {
            return false;
        }

        true
    }

    /// Validate all transactions in the block
    pub fn validate_transactions(&self) -> bool {
        // Check that there is at least one transaction (coinbase)
        if self.transactions.is_empty() {
            return false;
        }

        // Check that the first transaction is a coinbase
        if !self.transactions[0].is_coinbase() {
            return false;
        }

        // Check that no other transaction is a coinbase
        for tx in &self.transactions[1..] {
            if tx.is_coinbase() {
                return false;
            }
        }

        // Validate each transaction
        for tx in &self.transactions {
            if !tx.validate_basic() {
                return false;
            }
        }

        true
    }

    /// Verify a specific transaction is in this block
    pub fn verify_transaction(&self, tx: &Transaction) -> bool {
        // Check if transaction exists in block
        self.transactions.iter().any(|t| t.hash() == tx.hash())
    }

    /// Get the total structural size of the block in bytes
    pub fn size(&self) -> usize {
        let header_size = BLOCK_HEADER_SERIALIZED_SIZE; // 84 bytes: 4 + 32 + 32 + 8 + 4 + 4
        let tx_count = self.transactions.len();
        let tx_count_size = if tx_count < 0xfd {
            1
        } else if tx_count <= 0xffff {
            3
        } else if tx_count <= 0xffff_ffff {
            5
        } else {
            9
        };
        let tx_sizes: usize = self
            .transactions
            .iter()
            .fold(0usize, |acc, tx| acc.saturating_add(tx.calculate_size()));

        header_size
            .saturating_add(tx_count_size)
            .saturating_add(tx_sizes)
    }

    /// Create a new genesis block
    pub fn genesis() -> Self {
        // Genesis runs once at chain creation; `duration_since(UNIX_EPOCH)`
        // only fails on a clock predating 1970, which is impossible in any
        // realistic deployment. Fall back to 0 with a log rather than
        // panicking — a downstream chain validator would still catch a
        // bogus timestamp.
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_else(|_| {
                error!("system clock is before UNIX_EPOCH at genesis construction");
                std::time::Duration::ZERO
            })
            .as_secs();

        let header = BlockHeader {
            version: 1,
            prev_block_hash: [0; 32],
            merkle_root: [0; 32], // Will be updated after adding coinbase
            timestamp,
            bits: 0x1f00ffff, // Easy difficulty for testing
            nonce: 0,
            height: 0, // Genesis block is at height 0
        };

        // Create a coinbase transaction
        let coinbase = Transaction::new_coinbase();

        let mut block = Block {
            header,
            transactions: vec![coinbase],
        };

        // Update the Merkle root
        let merkle_root = block.calculate_merkle_root();
        block.header.merkle_root = merkle_root;

        block
    }

    /// Serialize to binary format. Returns an empty `Vec` on bincode
    /// failure (which can only happen if a contained field exceeds
    /// bincode's size limits — not possible for a well-formed `Block`
    /// with standard derives). The empty result is detectable by
    /// callers and will fail downstream deserialization, surfacing the
    /// problem there rather than panicking mid-mining or mid-relay.
    pub fn serialize(&self) -> Vec<u8> {
        bincode::serialize(self).unwrap_or_else(|e| {
            error!("Block serialization failed: {}", e);
            Vec::new()
        })
    }

    /// Deserialize from binary format
    pub fn deserialize(data: &[u8]) -> Result<Self, Box<dyn std::error::Error>> {
        let block: Block = bincode::deserialize(data)?;
        Ok(block)
    }

    /// Convert to the network protocol format block
    pub fn to_network_block(&self) -> Vec<u8> {
        // Serialize the entire block for network transmission
        self.serialize()
    }

    /// Get a reference to the block header
    pub fn header(&self) -> &BlockHeader {
        &self.header
    }

    /// Get the hash of the previous block
    pub fn prev_block_hash(&self) -> &[u8; 32] {
        &self.header.prev_block_hash
    }

    /// Get the transactions in this block
    pub fn transactions(&self) -> &Vec<Transaction> {
        &self.transactions
    }

    /// Calculate the total fees in this block
    pub fn calculate_total_fees(&self) -> u64 {
        // In a full implementation, we would:
        // 1. Sum up all input values
        // 2. Sum up all output values
        // 3. Subtract outputs from inputs
        // 4. Subtract block reward

        // For now, we'll return a simple estimate based on transaction count
        let base_fee = 1000; // 1000 nova units
        if self.transactions.is_empty() {
            0
        } else {
            // Skip coinbase transaction
            let transaction_count = self.transactions.len() - 1;
            base_fee * transaction_count as u64
        }
    }

    /// Increment the nonce for mining (delegates to header)
    pub fn increment_nonce(&mut self) {
        self.header.increment_nonce();
    }

    /// Get the height of this block (delegates to header)
    /// Note: In practice, this should be set by the chain state manager
    pub fn height(&self) -> u64 {
        self.header.height()
    }

    /// Get the timestamp of this block (delegates to header)
    pub fn timestamp(&self) -> u64 {
        self.header.timestamp
    }

    /// Get the merkle root of this block (delegates to header)
    pub fn merkle_root(&self) -> &[u8; 32] {
        &self.header.merkle_root
    }

    /// Set the height of this block (updates the header)
    /// This should be called by the chain state manager when adding blocks
    pub fn set_height(&mut self, height: u64) {
        self.header.set_height(height);
    }

    /// Get the version of this block (delegates to header)
    pub fn version(&self) -> u32 {
        self.header.version
    }

    /// Get the nonce of this block (delegates to header)
    pub fn nonce(&self) -> u32 {
        self.header.nonce
    }
}

impl fmt::Display for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Block {{ hash: {}, height: N/A, tx_count: {} }}",
            hex::encode(self.hash()),
            self.transactions.len()
        )
    }
}

// Add this implementation to support conversion from network protocol block to core block
impl network_protocol::Block {
    pub fn from_core_block(block: &Block) -> Self {
        // This is a placeholder implementation that should be replaced with proper conversion
        Self {}
    }

    pub fn to_core_block(&self) -> Block {
        // Placeholder implementation that should be replaced with proper
        // conversion. `duration_since(UNIX_EPOCH)` falls back to 0 on a
        // pre-1970 clock; this is a stub so the timestamp's accuracy is
        // not load-bearing.
        let header = BlockHeader::new(
            1,       // version
            [0; 32], // prev_block_hash
            [0; 32], // merkle_root
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(std::time::Duration::ZERO)
                .as_secs(), // timestamp
            0x1d00ffff, // bits
            0,       // nonce
        );

        Block::new(header, Vec::new())
    }

    pub fn hash(&self) -> [u8; 32] {
        [0; 32] // Placeholder implementation
    }
}

// Add this implementation to support conversion between protocol and core header types
impl network_protocol::BlockHeader {
    pub fn to_core_header(&self) -> BlockHeader {
        BlockHeader {
            version: self.version,
            prev_block_hash: self.prev_block_hash,
            merkle_root: self.merkle_root,
            timestamp: self.timestamp,
            bits: self.bits,
            nonce: self.nonce,
            height: 0, // Height must be set separately by chain state
        }
    }

    pub fn from_core_header(header: &BlockHeader) -> Self {
        Self {
            version: header.version,
            prev_block_hash: header.prev_block_hash,
            merkle_root: header.merkle_root,
            timestamp: header.timestamp,
            bits: header.bits,
            nonce: header.nonce,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_common::{Transaction, TransactionInput, TransactionOutput};

    #[test]
    fn test_block_creation() {
        let prev_hash = [0u8; 32];
        // Create a coinbase transaction
        let coinbase_input = TransactionInput::new_coinbase(vec![1, 2, 3]);
        let coinbase_output = TransactionOutput::new(50_000_000_000, vec![1, 2, 3, 4]);
        let coinbase_tx = Transaction::new(1, vec![coinbase_input], vec![coinbase_output], 0);
        let transactions = vec![coinbase_tx];

        let block = Block::new_with_params(1, prev_hash, transactions, 0x1d00ffff);

        assert_eq!(block.header.version, 1);
        assert_eq!(block.header.prev_block_hash, prev_hash);
        assert!(block.verify_merkle_root());
        assert!(block.validate_transactions());
    }

    #[test]
    fn test_nonce_increment() {
        let mut header = BlockHeader::new(
            1,
            [0u8; 32],
            [0u8; 32],
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            0x1d00ffff,
            0,
        );

        let initial_nonce = header.nonce;
        header.increment_nonce();
        assert_eq!(header.nonce, initial_nonce + 1);
    }

    #[test]
    fn test_transaction_verification() {
        // Create a coinbase transaction
        let coinbase = Transaction::new_coinbase();

        // Create a block with the coinbase transaction
        let prev_hash = [0u8; 32];
        let block = Block::new_with_params(1, prev_hash, vec![coinbase.clone()], 0x1d00ffff);

        // Verify the transaction is in the block
        assert!(block.verify_transaction(&coinbase));

        // Create a different transaction
        let different_tx = Transaction::new(
            1,
            vec![TransactionInput::new([1u8; 32], 0, vec![], 0xffffffff)],
            vec![TransactionOutput::new(50_000_000, vec![])],
            0,
        );

        // Verify different transaction is not in the block
        assert!(!block.verify_transaction(&different_tx));
    }

    #[test]
    fn test_merkle_root_calculation() {
        // Create a coinbase transaction
        let coinbase = Transaction::new_coinbase();

        // Create a block with the coinbase transaction
        let prev_hash = [0u8; 32];
        let mut block = Block::new_with_params(1, prev_hash, vec![coinbase], 0x1d00ffff);

        // Calculate Merkle root manually
        let merkle_root = block.calculate_merkle_root();

        // Set the calculated Merkle root
        block.header.merkle_root = merkle_root;

        // Verify the Merkle root
        assert!(block.verify_merkle_root());

        // Modify the Merkle root to be invalid
        block.header.merkle_root = [1u8; 32];

        // Verify the Merkle root is now invalid
        assert!(!block.verify_merkle_root());
    }

    #[test]
    fn test_segwit_witness_commitment_pruning_and_versioned_outputs() {
        use crate::crypto::quantum::{MLDSAPrivateKey, MLDSASecurityLevel, SlhDsaVaultKeyPair};
        use crate::types::transaction::{SignatureSchemeType, TransactionSignatureData};
        use crate::types::witness_program::OutputDescriptor;

        // 1. Build a v2 transaction spending a v2 SLH-DSA-256s Cold Vault output
        let vault_kp = SlhDsaVaultKeyPair::from_seed(&[0x55u8; 32]);
        let vault_desc = OutputDescriptor::p2pq_slhdsa_cold_vault(&vault_kp.public_key).unwrap();
        let prevout = TransactionOutput::new(100_000, vault_desc.to_script_pubkey());

        let mldsa_kp = MLDSAPrivateKey::from_seed(&[0x77u8; 32], MLDSASecurityLevel::Level3);
        let dest_desc = OutputDescriptor::p2pq_mldsa65(&mldsa_kp.public_key().bytes).unwrap();

        let mut spend_tx = Transaction::new(
            2,
            vec![TransactionInput::new([0xAAu8; 32], 0, vec![], 0xffffffff)],
            vec![TransactionOutput::new(99_000, dest_desc.to_script_pubkey())],
            0,
        );
        let unsigned_txid = spend_tx.txid();

        let network = crate::consensus::capabilities::NetworkProfile::Regtest;
        let sighash = spend_tx.signature_hash(network, std::slice::from_ref(&prevout)).unwrap();
        let sig_bytes = vault_kp.sign(&sighash).unwrap();
        spend_tx.set_signature_data(TransactionSignatureData {
            scheme: SignatureSchemeType::SlhDsaVault,
            security_level: 5,
            data: sig_bytes,
            public_key: vault_kp.public_key.clone(),
        });

        // Non-malleability: signing MUST NOT change txid, while wtxid differs from txid
        assert_eq!(spend_tx.txid(), unsigned_txid);
        assert_ne!(spend_tx.wtxid(), spend_tx.txid());

        // 4:1 witness discount: vbytes must be dramatically smaller than raw serialized bytes
        let raw_bytes = bincode::serialized_size(&spend_tx).unwrap();
        assert!(spend_tx.vbytes() * 2 < raw_bytes);

        // Consensus authorization with versioned SLH-DSA Cold Vault output succeeds
        assert!(spend_tx
            .verify_authorization(network, |txid, vout| {
                if *txid == [0xAAu8; 32] && vout == 0 {
                    Some(prevout.clone())
                } else {
                    None
                }
            })
            .is_ok());

        // 2. Build a block with BIP-141 witness commitment in coinbase
        let witness_nonce = [0x11u8; 32];
        let mut coinbase = Transaction::new_coinbase();
        let mut block = Block::new_with_params(
            2,
            [0u8; 32],
            vec![coinbase.clone(), spend_tx.clone()],
            0x1d00ffff,
        );
        let commitment_script = block.witness_commitment_script(&witness_nonce);
        coinbase = Transaction::new(
            2,
            vec![TransactionInput::new_with_witness(
                [0u8; 32],
                0xffffffff,
                vec![],
                0xffffffff,
                vec![witness_nonce.to_vec()],
            )],
            vec![
                TransactionOutput::new(50_000_000, vec![]),
                TransactionOutput::new(0, commitment_script),
            ],
            0,
        );
        block.transactions[0] = coinbase;
        block.header.merkle_root = block.calculate_merkle_root();

        assert!(block.verify_merkle_root());
        assert!(block.verify_witness_commitment());
        // 0-value OP_RETURN witness commitment MUST pass validate_transactions() (W1-06)
        assert!(block.validate_transactions());

        // Omitting witness commitment when block contains witness txs MUST fail (W1-06)
        let mut stripped_cb_block = block.clone();
        let cb_no_commit = Transaction::new(
            2,
            block.transactions[0].inputs().to_vec(),
            vec![TransactionOutput::new(50_000_000, vec![])],
            0,
        );
        stripped_cb_block.transactions[0] = cb_no_commit;
        assert!(!stripped_cb_block.verify_witness_commitment());

        // Neither the txid nor the wtxid of a coinbase covers its signature data, so a relayer
        // could use it to pad the block without changing its hash.
        let mut padded = block.clone();
        if let Some(sig) = block.transactions[1].signature_data().cloned() {
            padded.transactions[0].set_signature_data(sig);
        }
        assert_eq!(padded.hash(), block.hash());
        assert!(padded.verify_merkle_root());
        assert!(!padded.verify_witness_commitment());

        // The same goes for a coinbase witness in a block without a commitment.
        let mut plain = Block::new_with_params(
            2,
            [0u8; 32],
            vec![Transaction::new_coinbase()],
            0x1d00ffff,
        );
        assert!(plain.verify_witness_commitment());
        let unpadded = plain.hash();
        plain.transactions[0].inputs_mut()[0].set_witness(vec![vec![0; 1_000]]);
        assert_eq!(plain.hash(), unpadded);
        assert!(!plain.verify_witness_commitment());

        // 3. Archival witness pruning preserves header.merkle_root bit-for-bit & slashes size >80%
        let pruned = block.prune_witnesses();
        assert!(pruned.verify_merkle_root());
        let full_size = bincode::serialized_size(&block).unwrap();
        let pruned_size = bincode::serialized_size(&pruned).unwrap();
        assert!(
            pruned_size * 5 < full_size,
            "pruned block ({}B) should be >80% smaller than full PQ block ({}B)",
            pruned_size,
            full_size
        );

        // 4. Tampering with a witness invalidates the coinbase witness commitment
        let mut tampered_block = block.clone();
        if let Some(sig) = tampered_block.transactions[1].signature_data().cloned() {
            let mut bad_sig = sig;
            bad_sig.data[0] ^= 0xFF;
            tampered_block.transactions[1].set_signature_data(bad_sig);
        }
        assert!(!tampered_block.verify_witness_commitment());
    }
}
