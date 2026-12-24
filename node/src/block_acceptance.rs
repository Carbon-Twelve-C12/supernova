//! The one path by which a block enters the active chain.
//!
//! P2P gossip, initial sync, `submitblock` and the REST mining route all go through
//! [`accept_block`], so the mempool and wallet follow the chain identically no matter
//! where a block came from.

use std::sync::{Arc, PoisonError, RwLock};

use supernova_core::types::block::Block;

use crate::mempool::TransactionPool;
use crate::storage::{ChainState, StorageError, TipChange};
use crate::wallet_manager::WalletManager;

/// Most transactions re-verified for the mempool after a reorg. Bounds the signature
/// work an attacker can cause by orphaning full blocks; wallets rebroadcast the rest.
const MAX_READMITTED_TRANSACTIONS: usize = 5_000;

/// Why a block is being offered to the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockOrigin {
    /// Sent by a peer, miner or API client on its own account.
    Unrequested,
    /// Asked for by this node, because its headers belong to a chain with more work.
    Requested,
}

/// Validate `block`, add it to the chain and bring the mempool and wallet in line with
/// the resulting tip. Returns the block only if the active chain changed.
///
/// The returned block has the height that follows from its parent. The `height` field is not
/// covered by the block hash, so in the block passed in it is whatever the sender claimed:
/// callers must not store, announce or report that one.
///
/// Blocks are handled strictly one after the other, up to and including the mempool and
/// wallet. Otherwise a wallet could process a block after the one that replaced it.
pub async fn accept_block(
    block: Block,
    origin: BlockOrigin,
    chain_state: Arc<RwLock<ChainState>>,
    mempool: Arc<TransactionPool>,
    wallet: Option<Arc<RwLock<WalletManager>>>,
) -> Result<Option<Block>, StorageError> {
    // Validation is CPU- and disk-bound and needs the std write guard throughout, so
    // it runs on a blocking thread and never stalls the async executor.
    tokio::task::spawn_blocking(move || {
        let poisoned = || StorageError::DatabaseError("Chain state lock poisoned".to_string());
        let turn = chain_state
            .read()
            .map_err(|_| poisoned())?
            .acceptance_lock();
        let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);

        let mut block = block;
        let (result, change) = {
            let mut chain = chain_state.write().map_err(|_| poisoned())?;
            let runtime = tokio::runtime::Handle::current();
            let result = match origin {
                BlockOrigin::Unrequested => runtime.block_on(chain.add_block_checked(&block)),
                BlockOrigin::Requested => runtime.block_on(chain.add_requested_block(&block)),
            };
            if matches!(result, Ok(true)) {
                if let Some(height) = chain.height_of(&block) {
                    block.set_height(height);
                }
            }
            // Also after an error: a long reorg may have moved the tip before it failed.
            (result, chain.take_tip_change())
        };
        if let Some(change) = change {
            update_mempool(&change, &chain_state, &mempool);
            if let Some(wallet) = wallet {
                update_wallet(&change, &chain_state, &wallet);
            }
        }
        result.map(|changed| changed.then_some(block))
    })
    .await
    .map_err(|e| StorageError::DatabaseError(format!("Block processing task failed: {}", e)))?
}

/// Load blocks one at a time: after a deep reorg there may be too many to hold in memory.
fn load_blocks<'a>(
    hashes: impl Iterator<Item = &'a [u8; 32]> + 'a,
    chain_state: &'a Arc<RwLock<ChainState>>,
) -> impl Iterator<Item = Block> + 'a {
    hashes.filter_map(|hash| {
        let block = chain_state
            .read()
            .ok()
            .and_then(|chain| chain.get_block(hash));
        if block.is_none() {
            tracing::warn!(
                "Block {} is missing after a tip change",
                hex::encode(&hash[..8])
            );
        }
        block
    })
}

/// Evict everything the connected blocks confirmed or conflict with, then return the
/// still-valid transactions of disconnected blocks to the pool.
fn update_mempool(
    change: &TipChange,
    chain_state: &Arc<RwLock<ChainState>>,
    mempool: &TransactionPool,
) {
    for block in load_blocks(change.connected.iter(), chain_state) {
        mempool.remove_for_block(&block);
    }
    if change.disconnected.is_empty() {
        return;
    }

    let mut budget = MAX_READMITTED_TRANSACTIONS;
    // Oldest block first, so a parent is considered before its children.
    'blocks: for block in load_blocks(change.disconnected.iter().rev(), chain_state) {
        // One read guard per block lets a waiting writer in between blocks.
        let Ok(chain) = chain_state.read() else {
            return;
        };
        for tx in block.transactions().iter().filter(|tx| !tx.is_coinbase()) {
            // Cheap test first: most of these are confirmed on the new branch too.
            if !matches!(chain.inputs_spendable_in_next_block(tx), Ok(true)) {
                continue;
            }
            if budget == 0 {
                break 'blocks;
            }
            budget -= 1;
            if chain.spends_reserved_soft_fork(tx)
                || chain.verify_transaction_authorization(tx).is_err()
            {
                continue;
            }
            if let Some(fee_rate) = chain.calculate_transaction_fee_rate(tx) {
                if let Err(e) = mempool.add_transaction(tx.clone(), fee_rate) {
                    tracing::debug!("Reorged transaction not returned to mempool: {}", e);
                }
            }
        }
    }
    evict_unspendable(chain_state, mempool);
}

/// Drop pooled transactions whose inputs no longer exist or are immature again.
/// Also run periodically: admission checks the UTXO set before taking the pool lock,
/// so a transaction can slip in just after the block that conflicts with it.
pub fn evict_unspendable(
    chain_state: &Arc<RwLock<ChainState>>,
    mempool: &TransactionPool,
) -> usize {
    let Ok(chain) = chain_state.read() else {
        return 0;
    };
    // A storage error says nothing about the transaction, so keep it in that case.
    mempool.remove_where(|tx| matches!(chain.inputs_spendable_in_next_block(tx), Ok(false)))
}

fn update_wallet(
    change: &TipChange,
    chain_state: &Arc<RwLock<ChainState>>,
    wallet: &Arc<RwLock<WalletManager>>,
) {
    let Ok(wallet) = wallet.write() else {
        tracing::warn!("Wallet lock poisoned; run rescanwallet after restarting");
        return;
    };
    // Coins created or spent only on the abandoned branch need undoing.
    if !change.disconnected.is_empty()
        && wallet
            .is_affected_by(load_blocks(change.disconnected.iter(), chain_state))
            .unwrap_or(true)
    {
        if let Err(e) = wallet.sync_with_blockchain() {
            tracing::warn!("Failed to rebuild wallet coins after a reorg: {}", e);
        }
    }
    for block in load_blocks(change.connected.iter(), chain_state) {
        if let Err(e) = wallet.scan_block(&block) {
            tracing::warn!("Failed to scan block {} for wallet: {}", block.height(), e);
        }
    }
}
