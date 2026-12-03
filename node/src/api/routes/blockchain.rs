//! Blockchain API routes
//!
//! This module provides API endpoints for accessing blockchain data,
//! including blocks and transactions.

use actix_web::web;
use bincode;

use super::NodeData;
use crate::api::error::{ApiError, ApiResult};
use crate::api::types::{
    BlockInfo, BlockchainInfo, BlockchainStats, SubmitTxRequest, TransactionInfo,
    TransactionSubmissionResponse,
};
use supernova_core::blockchain::{calculate_difficulty_from_bits, calculate_hashrate};

/// Configure blockchain routes
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/info", web::get().to(get_blockchain_info))
        .route("/block/{height}", web::get().to(get_block_by_height))
        .route("/block/hash/{hash}", web::get().to(get_block_by_hash))
        .route("/transaction/{txid}", web::get().to(get_transaction))
        .route("/submit", web::post().to(submit_transaction))
        .route("/stats", web::get().to(get_blockchain_stats));
}

/// Get blockchain information
///
/// Returns general information about the blockchain state.
#[utoipa::path(
    get,
    path = "/api/v1/blockchain/info",
    responses(
        (status = 200, description = "Blockchain information retrieved successfully", body = BlockchainInfo),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_blockchain_info(node: NodeData) -> ApiResult<BlockchainInfo> {
    let storage = node.storage();
    let height = storage
        .get_height()
        .map_err(|e| ApiError::internal_error(format!("Failed to get height: {}", e)))?;

    let best_block_hash = if height > 0 {
        storage
            .get_block_hash_by_height(height)
            .map_err(|e| ApiError::internal_error(format!("Failed to get best block hash: {}", e)))?
            .unwrap_or([0u8; 32])
    } else {
        [0u8; 32]
    };

    // Get the best block to extract difficulty
    let difficulty = if height > 0 {
        if let Ok(Some(block)) = storage.get_block(&best_block_hash) {
            calculate_difficulty_from_bits(block.header().bits())
        } else {
            1.0
        }
    } else {
        1.0
    };

    // Calculate total work (simplified - sum of difficulties)
    let total_work = format!("0x{:x}", (difficulty * height as f64) as u128);

    let config = node.config();
    let network_id = config
        .read()
        .map(|c| c.network.network_id.clone())
        .unwrap_or_else(|_| "supernova-testnet".to_string());

    let info = BlockchainInfo {
        height,
        best_block_hash: hex::encode(best_block_hash),
        difficulty,
        total_work,
        network: network_id,
        version: env!("CARGO_PKG_VERSION").to_string(),
    };

    Ok(info)
}

/// Get a block by height
///
/// Returns detailed information about a block at the specified height.
#[utoipa::path(
    get,
    path = "/api/v1/blockchain/block/{height}",
    params(
        ("height" = u64, Path, description = "Block height")
    ),
    responses(
        (status = 200, description = "Block retrieved successfully", body = BlockInfo),
        (status = 404, description = "Block not found", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_block_by_height(path: web::Path<u64>, node: NodeData) -> ApiResult<BlockInfo> {
    let height = path.into_inner();
    let storage = node.storage();

    let block_hash = storage
        .get_block_hash_by_height(height)
        .map_err(|e| ApiError::internal_error(format!("Failed to get block hash: {}", e)))?
        .ok_or_else(|| ApiError::not_found("Block not found"))?;

    let block = storage
        .get_block(&block_hash)
        .map_err(|e| ApiError::internal_error(format!("Failed to get block: {}", e)))?
        .ok_or_else(|| ApiError::not_found("Block not found"))?;

    let confirmations = node
        .chain_state()
        .read()
        .map(|state| state.get_height().saturating_sub(height) + 1)
        .unwrap_or(0);

    // Calculate actual block weight
    let block_size = bincode::serialize(&block).unwrap_or_default().len();
    let weight = block_size * 4; // Simplified weight calculation

    // Get actual difficulty
    let difficulty = calculate_difficulty_from_bits(block.header().bits());

    // Get next block hash if it exists
    let next_block_hash = if let Ok(Some(next_hash)) = storage.get_block_hash_by_height(height + 1)
    {
        Some(hex::encode(next_hash))
    } else {
        None
    };

    let block_info = BlockInfo {
        hash: hex::encode(block_hash),
        height,
        confirmations,
        size: block_size as u64,
        weight: weight as u64,
        version: block.version(),
        merkle_root: hex::encode(block.merkle_root()),
        time: block.timestamp(),
        nonce: block.nonce(),
        difficulty,
        previous_block_hash: hex::encode(block.prev_block_hash()),
        next_block_hash,
        transaction_count: block.transactions().len() as u32,
        transactions: block
            .transactions()
            .iter()
            .map(|tx| hex::encode(tx.hash()))
            .collect(),
    };

    Ok(block_info)
}

/// Get a block by hash
///
/// Returns detailed information about a block with the specified hash.
#[utoipa::path(
    get,
    path = "/api/v1/blockchain/block/hash/{hash}",
    params(
        ("hash" = String, Path, description = "Block hash")
    ),
    responses(
        (status = 200, description = "Block retrieved successfully", body = BlockInfo),
        (status = 404, description = "Block not found", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_block_by_hash(path: web::Path<String>, node: NodeData) -> ApiResult<BlockInfo> {
    let hash_str = path.into_inner();
    let hash =
        hex::decode(&hash_str).map_err(|_| ApiError::bad_request("Invalid block hash format"))?;

    if hash.len() != 32 {
        return Err(ApiError::bad_request("Invalid block hash length"));
    }

    let mut block_hash = [0u8; 32];
    block_hash.copy_from_slice(&hash);

    let storage = node.storage();
    let block = storage
        .get_block(&block_hash)
        .map_err(|e| ApiError::internal_error(format!("Failed to get block: {}", e)))?
        .ok_or_else(|| ApiError::not_found("Block not found"))?;

    let height = storage
        .get_block_height(&block_hash)
        .map_err(|e| ApiError::internal_error(format!("Failed to get block height: {}", e)))?
        .unwrap_or(0);

    let confirmations = node
        .chain_state()
        .read()
        .map(|state| state.get_height().saturating_sub(height) + 1)
        .unwrap_or(0);

    // Calculate actual block weight
    let block_size = bincode::serialize(&block).unwrap_or_default().len();
    let weight = block_size * 4; // Simplified weight calculation

    // Get actual difficulty
    let difficulty = calculate_difficulty_from_bits(block.header().bits());

    // Get next block hash if it exists
    let next_block_hash = if let Ok(Some(next_hash)) = storage.get_block_hash_by_height(height + 1)
    {
        Some(hex::encode(next_hash))
    } else {
        None
    };

    let block_info = BlockInfo {
        hash: hash_str,
        height,
        confirmations,
        size: block_size as u64,
        weight: weight as u64,
        version: block.version(),
        merkle_root: hex::encode(block.merkle_root()),
        time: block.timestamp(),
        nonce: block.nonce(),
        difficulty,
        previous_block_hash: hex::encode(block.prev_block_hash()),
        next_block_hash,
        transaction_count: block.transactions().len() as u32,
        transactions: block
            .transactions()
            .iter()
            .map(|tx| hex::encode(tx.hash()))
            .collect(),
    };

    Ok(block_info)
}

/// Get a transaction by ID
///
/// Returns detailed information about a transaction.
#[utoipa::path(
    get,
    path = "/api/v1/blockchain/transaction/{txid}",
    params(
        ("txid" = String, Path, description = "Transaction ID")
    ),
    responses(
        (status = 200, description = "Transaction retrieved successfully", body = TransactionInfo),
        (status = 404, description = "Transaction not found", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_transaction(
    path: web::Path<String>,
    node: NodeData,
) -> ApiResult<TransactionInfo> {
    let txid_str = path.into_inner();
    let txid = hex::decode(&txid_str)
        .map_err(|_| ApiError::bad_request("Invalid transaction ID format"))?;

    if txid.len() != 32 {
        return Err(ApiError::bad_request("Invalid transaction ID length"));
    }

    let mut tx_hash = [0u8; 32];
    tx_hash.copy_from_slice(&txid);

    let storage = node.storage();

    // First check mempool
    if let Some(mempool_tx) = node.mempool().get_transaction(&tx_hash) {
        let serialized_size = bincode::serialize(&mempool_tx).unwrap_or_default().len() as u64;
        let vsize = serialized_size; // Simplified - in reality would consider witness data
        let weight = serialized_size * 4; // Simplified weight calculation

        let tx_info = TransactionInfo {
            txid: txid_str.clone(),
            hash: txid_str,
            version: mempool_tx.version(),
            size: serialized_size,
            vsize,
            weight,
            locktime: mempool_tx.lock_time(),
            inputs: mempool_tx
                .inputs()
                .iter()
                .map(|input| {
                    serde_json::json!({
                        "txid": hex::encode(input.prev_tx_hash()),
                        "vout": input.prev_output_index(),
                        "script_sig": hex::encode(input.script_sig()),
                        "sequence": input.sequence()
                    })
                })
                .collect(),
            outputs: mempool_tx
                .outputs()
                .iter()
                .enumerate()
                .map(|(i, output)| {
                    serde_json::json!({
                        "value": output.value(),
                        "n": i,
                        "script_pubkey": hex::encode(output.script_pubkey())
                    })
                })
                .collect(),
            block_hash: None,
            block_height: None,
            confirmations: 0,
            time: None,
            block_time: None,
        };
        return Ok(tx_info);
    }

    // Check blockchain storage
    let tx = storage
        .get_transaction(&tx_hash)
        .map_err(|e| ApiError::internal_error(format!("Failed to get transaction: {}", e)))?
        .ok_or_else(|| ApiError::not_found("Transaction not found"))?;

    // Calculate transaction size and weight
    let tx_size = bincode::serialize(&tx).unwrap_or_default().len();
    let vsize = tx_size; // Simplified - in reality would consider witness data
    let weight = tx_size * 4; // Simplified weight calculation

    // Get block information if transaction is in a block
    let (block_hash, block_height, confirmations, time, block_time) = if let Some(block_hash) =
        storage.get_transaction_block(&tx_hash).map_err(|e| {
            ApiError::internal_error(format!("Failed to get transaction block: {}", e))
        })? {
        let block_height = storage
            .get_block_height(&block_hash)
            .map_err(|e| ApiError::internal_error(format!("Failed to get block height: {}", e)))?
            .unwrap_or(0);

        let block = storage
            .get_block(&block_hash)
            .map_err(|e| ApiError::internal_error(format!("Failed to get block: {}", e)))?
            .ok_or_else(|| ApiError::not_found("Block not found"))?;

        let confirmations = node
            .chain_state()
            .read()
            .map(|state| state.get_height().saturating_sub(block_height) + 1)
            .unwrap_or(0);
        let block_time = block.timestamp();

        (
            Some(hex::encode(block_hash)),
            Some(block_height),
            confirmations,
            Some(block_time),
            Some(block_time),
        )
    } else {
        (None, None, 0, None, None)
    };

    // Get input and output information
    let inputs: Vec<serde_json::Value> = tx
        .inputs()
        .iter()
        .map(|input| {
            let prev_output = storage
                .get_transaction_output(&input.prev_tx_hash(), input.prev_output_index())
                .ok()
                .flatten();

            serde_json::json!({
                "txid": hex::encode(input.prev_tx_hash()),
                "vout": input.prev_output_index(),
                "script_sig": hex::encode(input.script_sig()),
                "sequence": input.sequence(),
                "prev_output": prev_output.map(hex::encode)
            })
        })
        .collect();

    let outputs: Vec<serde_json::Value> = tx
        .outputs()
        .iter()
        .enumerate()
        .map(|(i, output)| {
            let spent_info = storage
                .get_transaction_output(&tx_hash, i as u32)
                .ok()
                .flatten();
            let is_spent = spent_info.is_none();
            let spent_by_tx = if is_spent {
                storage
                    .is_output_spent(&tx_hash, i as u32)
                    .ok()
                    .flatten()
                    .map(hex::encode)
            } else {
                None
            };

            serde_json::json!({
                "value": output.value(),
                "n": i,
                "script_pubkey": hex::encode(output.script_pubkey()),
                "spent": is_spent,
                "spent_by": spent_by_tx
            })
        })
        .collect();

    let tx_info = TransactionInfo {
        txid: txid_str.clone(),
        hash: hex::encode(tx.hash()),
        version: tx.version(),
        size: tx_size as u64,
        vsize: vsize as u64,
        weight: weight as u64,
        locktime: tx.lock_time(),
        inputs,
        outputs,
        block_hash,
        block_height,
        confirmations,
        time,
        block_time,
    };

    Ok(tx_info)
}

/// Submit a transaction to the blockchain
///
/// Submits a new transaction to the mempool for validation and broadcasting.
#[utoipa::path(
    post,
    path = "/api/v1/blockchain/submit",
    request_body = SubmitTxRequest,
    responses(
        (status = 200, description = "Transaction submitted successfully", body = TransactionSubmissionResponse),
        (status = 400, description = "Invalid transaction", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn submit_transaction(
    request: web::Json<SubmitTxRequest>,
    node: NodeData,
) -> ApiResult<TransactionSubmissionResponse> {
    // Bound raw hex size before decoding to prevent OOM DoS
    let max_hex_len = crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE * 2;
    if request.raw_tx.len() > max_hex_len {
        return Err(ApiError::bad_request(
            "Transaction exceeds maximum allowed size",
        ));
    }

    // Parse the raw transaction
    let tx_data = hex::decode(&request.raw_tx)
        .map_err(|_| ApiError::bad_request("Invalid transaction format"))?;

    // Bounded deserialization
    let tx = crate::network::message::bincode_deserialize_bounded::<
        supernova_core::types::transaction::Transaction,
    >(
        &tx_data,
        crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE,
    )
    .map_err(|_| ApiError::bad_request("Invalid transaction format"))?;

    let txid = hex::encode(tx.hash());

    // SECURITY (W2-08): Verify cryptographic authorization against the UTXO set,
    // reject reserved soft-fork witness versions, and compute the real UTXO-backed
    // fee rate before admitting to the mempool (fail-closed, matching sendrawtransaction).
    let fee_rate = {
        let chain_arc = node.chain_state();
        let chain = chain_arc
            .read()
            .map_err(|_| ApiError::internal_error("Chain state lock unavailable"))?;
        if chain.spends_reserved_soft_fork(&tx) {
            return Err(ApiError::bad_request(
                "Non-standard transaction: spends reserved soft-fork witness version (v4..v15)",
            ));
        }
        if let Err(e) = chain.verify_transaction_authorization(&tx) {
            return Err(ApiError::bad_request(format!(
                "Transaction authorization failed: {}",
                e
            )));
        }
        chain.calculate_transaction_fee_rate(&tx).ok_or_else(|| {
            ApiError::bad_request("Transaction inputs missing or fee invalid")
        })?
    };

    // Add to mempool with the real UTXO-backed fee rate
    match node.mempool().add_transaction(tx.clone(), fee_rate) {
        Ok(()) => {
            // Broadcast directly to the P2P network (tx is already in mempool)
            node.network().broadcast_transaction(&tx);

            Ok(TransactionSubmissionResponse {
                txid: Some(txid),
                accepted: true,
                error: None,
            })
        }
        Err(e) => match e {
            crate::mempool::MempoolError::TransactionExists(_) => Err(ApiError::bad_request(
                "Transaction already exists in mempool",
            )),
            crate::mempool::MempoolError::InvalidTransaction(msg) => Err(ApiError::bad_request(
                format!("Invalid transaction: {}", msg),
            )),
            crate::mempool::MempoolError::FeeTooLow { .. } => {
                Err(ApiError::bad_request("Insufficient transaction fee"))
            }
            _ => Err(ApiError::internal_error(format!(
                "Failed to add transaction to mempool: {}",
                e
            ))),
        },
    }
}

/// Get blockchain statistics
///
/// Returns statistical information about the blockchain.
#[utoipa::path(
    get,
    path = "/api/v1/blockchain/stats",
    responses(
        (status = 200, description = "Blockchain statistics retrieved successfully", body = BlockchainStats),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_blockchain_stats(node: NodeData) -> ApiResult<BlockchainStats> {
    let storage = node.storage();
    let height = storage
        .get_height()
        .map_err(|e| ApiError::internal_error(format!("Failed to get height: {}", e)))?;

    // Get the latest block for difficulty and hashrate calculation
    let (difficulty, hashrate) = if height > 0 {
        if let Ok(Some(hash)) = storage.get_block_hash_by_height(height) {
            if let Ok(Some(block)) = storage.get_block(&hash) {
                let diff = calculate_difficulty_from_bits(block.header().bits());
                let hr = calculate_hashrate(diff, 150); // 2.5 minute block time
                (diff, hr)
            } else {
                (1.0, 0)
            }
        } else {
            (1.0, 0)
        }
    } else {
        (1.0, 0)
    };

    // Get UTXO set size
    let utxo_set_size = storage.get_utxo_count().unwrap_or(0);

    // Actual on-disk database size in bytes (real measurement, not an estimate)
    let chain_size_bytes = storage.get_chain_size_bytes().unwrap_or(0);

    // Actual number of transactions stored (real count, not an estimate)
    let total_transactions = storage.get_transaction_count().unwrap_or(0);

    let stats = BlockchainStats {
        height,
        total_transactions,
        total_blocks: height + 1,
        difficulty,
        hashrate,
        mempool_size: node.mempool().size(),
        mempool_bytes: node.mempool().size_in_bytes(),
        utxo_set_size,
        chain_size_bytes,
    };

    Ok(stats)
}
