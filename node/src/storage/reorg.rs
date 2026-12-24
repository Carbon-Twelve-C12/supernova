//! Atomic reorganization change-set (#5).
//!
//! A blockchain reorg must update several DB trees together — block bytes, the
//! UTXO set, chain metadata, and the height->hash index — and a crash or error
//! partway through must leave NONE of them changed. The database's historical
//! `begin_transaction`/`commit_transaction`/`rollback_transaction` primitives
//! were pure no-ops, so the reorg path had no atomicity at all: a mid-reorg
//! failure left a half-unwound UTXO set and partially rewritten metadata.
//!
//! This type captures every tree mutation a reorg needs as a list of
//! owned-byte operations, computed BEFORE any write touches the database.
//! [`crate::storage::database::BlockchainDB::apply_reorg_atomically`] then
//! commits the whole list inside a single sled multi-tree transaction:
//! all-or-nothing. Because the change-set holds only owned bytes (no DB
//! handles, no `&self`), the transaction closure is pure and safe for sled to
//! retry on contention.
//!
//! Key/value bytes are pre-encoded to the EXACT formats the non-transactional
//! helpers use, so existing readers are unaffected:
//! * UTXO key  = `tx_hash || index.to_be_bytes()` (see `create_utxo_key`)
//! * height-index key = `height.to_be_bytes()` (big-endian, 8 bytes)

use serde::{Deserialize, Serialize};
use supernova_core::types::transaction::TransactionOutput;

/// One spent UTXO captured when connecting a block so disconnecting that block
/// during any future reorg can restore it in O(1) regardless of UTXO age.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpentUtxoUndo {
    pub tx_hash: [u8; 32],
    pub vout: u32,
    pub output: TransactionOutput,
    pub confirm_height: Option<u64>,
    pub coinbase_height: Option<u64>,
}

/// Complete per-block undo record persisted atomically under `undo:<block_hash>`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BlockUndoRecord {
    pub spent: Vec<SpentUtxoUndo>,
}

/// Metadata key for authoritative UTXO confirmation height (`utxo_h:<tx_hash><vout_be>`).
pub fn utxo_height_meta_key(tx_hash: &[u8; 32], vout: u32) -> Vec<u8> {
    let mut key = Vec::with_capacity(7 + 32 + 4);
    key.extend_from_slice(b"utxo_h:");
    key.extend_from_slice(tx_hash);
    key.extend_from_slice(&vout.to_be_bytes());
    key
}

/// Metadata key for coinbase creation height (`cb_height:<tx_hash>`), matching
/// `BlockchainDB::record_coinbase_height`.
pub fn coinbase_height_meta_key(tx_hash: &[u8; 32]) -> Vec<u8> {
    let mut key = Vec::with_capacity(10 + 32);
    key.extend_from_slice(b"cb_height:");
    key.extend_from_slice(tx_hash);
    key
}

/// Metadata key for a block's per-block undo record (`undo:<block_hash>`).
pub fn block_undo_meta_key(block_hash: &[u8; 32]) -> Vec<u8> {
    let mut key = Vec::with_capacity(5 + 32);
    key.extend_from_slice(b"undo:");
    key.extend_from_slice(block_hash);
    key
}

/// Metadata key for persisted cumulative 256-bit chain work (`blk_work:<block_hash>`),
/// stored as 32 big-endian bytes so `ChainState::calculate_chain_work` runs in O(1).
pub fn block_work_meta_key(block_hash: &[u8; 32]) -> Vec<u8> {
    let mut key = Vec::with_capacity(9 + 32);
    key.extend_from_slice(b"blk_work:");
    key.extend_from_slice(block_hash);
    key
}

/// One tree mutation in a reorg change-set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReorgOp {
    /// Persist a block's bytes under its 32-byte hash (`blocks` tree).
    PutBlock([u8; 32], Vec<u8>),
    /// Insert or overwrite a UTXO (`utxos` tree); key is a pre-encoded utxo key.
    PutUtxo(Vec<u8>, Vec<u8>),
    /// Remove a spent UTXO (`utxos` tree).
    DelUtxo(Vec<u8>),
    /// Insert or overwrite a metadata entry (`metadata` tree).
    PutMeta(Vec<u8>, Vec<u8>),
    /// Remove a metadata entry (`metadata` tree).
    DelMeta(Vec<u8>),
    /// Map a height (big-endian key) to a block hash (`block_height_index`).
    PutHeightIndex([u8; 8], [u8; 32]),
    /// Remove a height->hash mapping (`block_height_index`).
    DelHeightIndex([u8; 8]),
    /// Test-only: force the committing transaction to abort AFTER earlier ops
    /// have been staged, so the all-or-nothing discard path can be exercised.
    #[cfg(test)]
    AbortForTest,
}

impl ReorgOp {
    /// Approximate memory this operation takes.
    fn size(&self) -> usize {
        let data = match self {
            Self::PutBlock(_, bytes) => bytes.len(),
            Self::PutUtxo(key, value) | Self::PutMeta(key, value) => {
                key.len().saturating_add(value.len())
            }
            Self::DelUtxo(key) | Self::DelMeta(key) => key.len(),
            _ => 0,
        };
        data.saturating_add(std::mem::size_of::<Self>())
    }
}

/// An ordered set of tree mutations applied atomically by
/// `BlockchainDB::apply_reorg_atomically`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReorgChangeSet {
    /// Ops are applied in order inside one transaction.
    pub ops: Vec<ReorgOp>,
}

impl ReorgChangeSet {
    /// A new, empty change-set.
    pub fn new() -> Self {
        Self { ops: Vec::new() }
    }

    /// Stage a block's bytes (used for the new tip; fork ancestors are already
    /// stored).
    pub fn put_block(&mut self, hash: [u8; 32], bytes: Vec<u8>) {
        self.ops.push(ReorgOp::PutBlock(hash, bytes));
    }

    /// Stage a UTXO insertion (key pre-encoded via `create_utxo_key`).
    pub fn put_utxo(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.ops.push(ReorgOp::PutUtxo(key, value));
    }

    /// Stage a UTXO removal.
    pub fn del_utxo(&mut self, key: Vec<u8>) {
        self.ops.push(ReorgOp::DelUtxo(key));
    }

    /// Stage a metadata write.
    pub fn put_meta(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.ops.push(ReorgOp::PutMeta(key, value));
    }

    /// Stage a metadata removal.
    pub fn del_meta(&mut self, key: Vec<u8>) {
        self.ops.push(ReorgOp::DelMeta(key));
    }

    /// Stage a height->hash index write (encodes the height big-endian).
    pub fn put_height_index(&mut self, height: u64, hash: [u8; 32]) {
        self.ops
            .push(ReorgOp::PutHeightIndex(height.to_be_bytes(), hash));
    }

    /// Stage a height->hash index removal (encodes the height big-endian).
    pub fn del_height_index(&mut self, height: u64) {
        self.ops.push(ReorgOp::DelHeightIndex(height.to_be_bytes()));
    }

    /// Approximate memory the staged ops from index `start` on take.
    pub fn size_from(&self, start: usize) -> usize {
        self.ops.iter().skip(start).map(ReorgOp::size).sum()
    }

    /// Number of staged ops.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Whether the change-set has no ops.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}
