// Block Template Generation for Mining
// Assembles transactions from mempool into minable block template

use supernova_core::types::block::Block;
use supernova_core::types::transaction::Transaction;
use supernova_core::types::weight::MAX_BLOCK_WEIGHT;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use thiserror::Error;

use crate::mempool::TransactionPool;
use crate::storage::ChainState;
use super::coinbase::build_coinbase_transaction;
use supernova_core::util::merkle::MerkleTree;
use wallet::quantum_wallet::Address;

#[derive(Error, Debug)]
pub enum TemplateError {
    #[error("Chain state error: {0}")]
    ChainStateError(String),
    
    #[error("No transactions in mempool")]
    NoTransactions,
    
    #[error("Coinbase error: {0}")]
    CoinbaseError(String),
    
    #[error("Merkle root calculation failed: {0}")]
    MerkleError(String),
    
    #[error("Address error: {0}")]
    AddressError(String),
}

/// Block template for mining
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockTemplate {
    /// Block version
    pub version: u32,
    
    /// Previous block hash
    pub previous_block_hash: [u8; 32],
    
    /// Merkle root of transactions
    pub merkle_root: [u8; 32],
    
    /// Block timestamp
    pub timestamp: u64,
    
    /// Difficulty target (bits format)
    pub bits: u32,
    
    /// Block height
    pub height: u64,
    
    /// Transactions to include (including coinbase)
    pub transactions: Vec<Transaction>,
    
    /// Total fees from transactions
    pub total_fees: u64,
    
    /// Coinbase value (reward + fees)
    pub coinbase_value: u64,
}

impl BlockTemplate {
    /// Generate new block template
    pub fn generate(
        chain_state: Arc<std::sync::RwLock<ChainState>>,
        mempool: Arc<TransactionPool>,
        reward_address: &Address,
        treasury_address: &Address,
    ) -> Result<Self, TemplateError> {
        // Get current chain state
        let chain = chain_state.read()
            .map_err(|_| TemplateError::ChainStateError("Lock poisoned".to_string()))?;
        
        let height = chain.get_height() + 1;
        let prev_hash = chain.get_best_block_hash();

        // The difficulty the chain REQUIRES for this next block (#2.2) — the same
        // `required_bits` rule `validate_block` enforces, so a block mined from
        // this template is accepted rather than rejected for wrong difficulty.
        // This replaces a hardcoded easy `0x207fffff`, which the testnet floor
        // (0x1e0fffff) would reject.
        let difficulty_bits = chain.get_difficulty_target();
        let retarget_params = chain.retarget_params();
        let db = Arc::clone(chain.get_db());

        drop(chain); // Release lock
        
        // Get current timestamp up front so locktime finality filtering and header match
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| TemplateError::ChainStateError(e.to_string()))?
            .as_secs();

        // Gather mempool transactions, rank by fee-per-weight descending, and
        // pack up to MAX_BLOCK_WEIGHT (16,000,000 WU) minus coinbase/header reserve.
        const COINBASE_WEIGHT_RESERVE: u64 = 4_000;
        let max_tx_weight = MAX_BLOCK_WEIGHT.saturating_sub(COINBASE_WEIGHT_RESERVE);

        let mut candidates: Vec<(Transaction, u64, u64)> = mempool
            .get_all_transactions()
            .into_iter()
            .filter(|tx| !tx.is_coinbase() && tx.is_final_at(height, timestamp))
            .map(|tx| {
                let fee = mempool.get_transaction_fee(&tx.hash()).unwrap_or(0);
                let weight = tx.weight().value().max(1);
                (tx, fee, weight)
            })
            .collect();

        // Integer cross-multiplication fee-rate sort (zero float drift):
        // tx_a precedes tx_b iff fee_a / weight_a > fee_b / weight_b.
        candidates.sort_by(|a, b| {
            let lhs = (b.1 as u128).saturating_mul(a.2 as u128);
            let rhs = (a.1 as u128).saturating_mul(b.2 as u128);
            lhs.cmp(&rhs)
        });

        let mut selected_txs = Vec::new();
        let mut spent_in_block: std::collections::HashSet<([u8; 32], u32)> =
            std::collections::HashSet::new();
        let mut cumulative_weight: u64 = 0;

        for (tx, _estimated_fee, weight) in candidates {
            // Skip any transaction conflicting with an input already selected in this block
            if tx
                .inputs()
                .iter()
                .any(|inp| spent_in_block.contains(&(inp.prev_tx_hash(), inp.prev_output_index())))
            {
                continue;
            }
            let next_weight = match cumulative_weight.checked_add(weight) {
                Some(w) if w <= max_tx_weight => w,
                _ => continue,
            };
            for inp in tx.inputs() {
                spent_in_block.insert((inp.prev_tx_hash(), inp.prev_output_index()));
            }
            cumulative_weight = next_weight;
            selected_txs.push(tx);
        }

        // Topologically sort selected transactions so intra-block parent transactions
        // always precede children that spend their outputs (Kahn's algorithm, W3-03).
        let selected_txs = {
            let n = selected_txs.len();
            let mut txid_to_idx: std::collections::HashMap<[u8; 32], usize> =
                std::collections::HashMap::with_capacity(n);
            for (idx, tx) in selected_txs.iter().enumerate() {
                txid_to_idx.insert(tx.hash(), idx);
            }
            let mut in_degree = vec![0usize; n];
            let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
            for (idx, tx) in selected_txs.iter().enumerate() {
                let mut seen_parents = std::collections::HashSet::new();
                for inp in tx.inputs() {
                    if let Some(&parent_idx) = txid_to_idx.get(&inp.prev_tx_hash()) {
                        if parent_idx != idx && seen_parents.insert(parent_idx) {
                            children[parent_idx].push(idx);
                            in_degree[idx] += 1;
                        }
                    }
                }
            }
            let mut ready: std::collections::VecDeque<usize> = in_degree
                .iter()
                .enumerate()
                .filter_map(|(i, &deg)| if deg == 0 { Some(i) } else { None })
                .collect();
            let mut ordered_indices = Vec::with_capacity(n);
            while let Some(u) = ready.pop_front() {
                ordered_indices.push(u);
                for &v in &children[u] {
                    in_degree[v] = in_degree[v].saturating_sub(1);
                    if in_degree[v] == 0 {
                        ready.push_back(v);
                    }
                }
            }
            let mut slots: Vec<Option<Transaction>> = selected_txs.into_iter().map(Some).collect();
            let mut ordered = Vec::with_capacity(ordered_indices.len());
            for idx in ordered_indices {
                if let Some(tx) = slots[idx].take() {
                    ordered.push(tx);
                }
            }
            ordered
        };

        // Compute exact consensus-matching UTXO fees (`sum(prevouts) - sum(outputs)`) AND
        // re-validate full contextual authorization (`v0`-`v3` signatures, v3 timelocks,
        // coinbase maturity, and reserved soft-fork policy) so miners NEVER mine a stale
        // mempool tx that consensus would reject after a reorg (P0-6).
        let is_regtest = retarget_params
            == supernova_core::consensus::difficulty_retarget::RetargetParams::regtest();
        let coinbase_maturity: u64 = if is_regtest { 0 } else { 100 };
        let mut intra_block_utxos: std::collections::HashMap<
            ([u8; 32], u32),
            supernova_core::types::transaction::TransactionOutput,
        > = std::collections::HashMap::new();
        let mut verified_txs = Vec::with_capacity(selected_txs.len());
        let mut total_fees: u64 = 0;

        for tx in selected_txs {
            let get_prevout = |txid: &[u8; 32], vout: u32| {
                if let Some(out) = intra_block_utxos.get(&(*txid, vout)) {
                    return Some(out.clone());
                }
                db.get_utxo(txid, vout).ok().flatten()
            };
            if tx.spends_reserved_soft_fork(&get_prevout) {
                continue;
            }
            // Enforce coinbase maturity on non-regtest networks
            let maturity_ok = tx.inputs().iter().all(|inp| {
                match db.get_coinbase_height(&inp.prev_tx_hash()).ok().flatten() {
                    Some(cb_h) => height.saturating_sub(cb_h) >= coinbase_maturity,
                    None => true,
                }
            });
            if !maturity_ok {
                continue;
            }
            let get_prevout_with_height = |txid: &[u8; 32], vout: u32| {
                if let Some(out) = intra_block_utxos.get(&(*txid, vout)) {
                    return Some((out.clone(), Some(height)));
                }
                let out = db.get_utxo(txid, vout).ok().flatten()?;
                let h = db.get_utxo_height(txid, vout).ok().flatten();
                Some((out, h))
            };
            if tx
                .verify_authorization_with_heights(height, get_prevout_with_height)
                .is_err()
            {
                continue;
            }
            if let Some(fee) = tx.calculate_fee(&get_prevout) {
                if let Some(next_fees) = total_fees.checked_add(fee) {
                    total_fees = next_fees;
                    let tx_hash = tx.hash();
                    for (vout, out) in tx.outputs().iter().enumerate() {
                        intra_block_utxos.insert((tx_hash, vout as u32), out.clone());
                    }
                    verified_txs.push(tx);
                }
            }
        }
        let selected_txs = verified_txs;

        // Build coinbase transaction (100% of block subsidy + real mempool fees to miner)
        let mut coinbase = build_coinbase_transaction(
            height,
            reward_address,
            total_fees,
            treasury_address,
        ).map_err(|e| TemplateError::CoinbaseError(e.to_string()))?;
        
        // Assemble all transactions (coinbase first) and attach BIP-141 SegWit witness
        // commitment output whenever any selected transaction carries PQ signatures/witnesses.
        let mut all_transactions = vec![coinbase.clone()];
        all_transactions.extend(selected_txs);

        let has_witness_txs = all_transactions
            .iter()
            .skip(1)
            .any(|tx| tx.signature_data().is_some() || tx.has_witness());
        if has_witness_txs {
            let temp_block = Block::new_with_params(2, prev_hash, all_transactions.clone(), difficulty_bits);
            let commitment_script = temp_block.witness_commitment_script(&[0u8; 32]);
            let mut outputs = coinbase.outputs().to_vec();
            outputs.push(supernova_core::types::transaction::TransactionOutput::new(
                0,
                commitment_script,
            ));
            coinbase = Transaction::new(
                coinbase.version(),
                coinbase.inputs().to_vec(),
                outputs,
                coinbase.lock_time(),
            );
            all_transactions[0] = coinbase.clone();
        }
        
        // Calculate merkle root using the EXACT algorithm consensus validation
        // uses (supernova_core MerkleTree: SHA-256, re-hashed leaves, promote-odd).
        let tx_hashes: Vec<[u8; 32]> = all_transactions.iter()
            .map(|tx| tx.hash())
            .collect();

        let merkle_root = MerkleTree::new(&tx_hashes).root_hash();
        
        // Calculate coinbase value (checked sum)
        let coinbase_value = coinbase
            .outputs()
            .iter()
            .try_fold(0u64, |acc, o| acc.checked_add(o.value()))
            .ok_or_else(|| TemplateError::CoinbaseError("coinbase value overflow".to_string()))?;
        
        Ok(Self {
            version: 2,
            previous_block_hash: prev_hash,
            merkle_root,
            timestamp,
            bits: difficulty_bits,
            height,
            transactions: all_transactions,
            total_fees,
            coinbase_value,
        })
    }
    
    /// Build actual Block from template (after nonce is found), preserving `self.timestamp`
    /// deterministically so PoW hashed against `template.timestamp` never invalidates.
    pub fn to_block(&self, nonce: u32) -> Block {
        let header = supernova_core::types::block::BlockHeader::new_with_height(
            self.version,
            self.previous_block_hash,
            self.merkle_root,
            self.timestamp,
            self.bits,
            nonce,
            self.height,
        );
        Block::new(header, self.transactions.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supernova_core::types::transaction::{Transaction, TransactionInput, TransactionOutput};

    fn sample_txs(n: usize) -> Vec<Transaction> {
        (0..n)
            .map(|i| {
                Transaction::new(
                    1,
                    vec![TransactionInput::new([i as u8; 32], i as u32, vec![], 0xffffffff)],
                    vec![TransactionOutput::new(50_000_000 + i as u64, vec![i as u8])],
                    0,
                )
            })
            .collect()
    }

    /// Regression test for R5-30: the merkle root advertised by the mining
    /// template MUST equal the consensus merkle root that `to_block` /
    /// `Block::validate` recompute, otherwise every externally mined block is
    /// rejected by `Block::verify_merkle_root`. The template uses the
    /// supernova_core `MerkleTree`; the block header is filled by
    /// `Block::new_with_params`, which uses the same tree.
    #[test]
    fn template_merkle_root_matches_consensus() {
        for count in [1usize, 2, 3, 5, 8] {
            let txs = sample_txs(count);

            // Root computed the way BlockTemplate::generate now computes it.
            let tx_hashes: Vec<[u8; 32]> = txs.iter().map(|tx| tx.hash()).collect();
            let template_root = MerkleTree::new(&tx_hashes).root_hash();

            // Root the actual block will carry / consensus will enforce.
            let block = Block::new_with_params(1, [0u8; 32], txs.clone(), 0x1e0fffff);
            let consensus_root = block.calculate_merkle_root();

            assert_eq!(
                template_root, consensus_root,
                "template merkle root diverged from consensus for {count} txs"
            );
            assert_eq!(
                template_root, block.header.merkle_root,
                "template merkle root diverged from block header for {count} txs"
            );
            assert!(
                block.verify_merkle_root(),
                "block built from template failed verify_merkle_root for {count} txs"
            );
        }
    }
}

