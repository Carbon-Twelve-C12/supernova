//! JSON-RPC method handlers
//!
//! This module implements handlers for JSON-RPC methods.

use std::sync::Arc;
use actix_web::web;
use serde_json::{Value, json};
use crate::api_facade::ApiFacade;
use super::types::{JsonRpcError, ErrorCode};
use supernova_core::blockchain::{calculate_difficulty_from_bits, calculate_hashrate};

/// Every method `dispatch` knows.
const METHODS: &[&str] = &[
    "getinfo",
    "getblockchaininfo",
    "getblock",
    "getblockhash",
    "getbestblockhash",
    "getblockcount",
    "getdifficulty",
    "gettransaction",
    "getrawtransaction",
    "sendrawtransaction",
    "getaddressutxos",
    "getmempoolinfo",
    "getrawmempool",
    "getnetworkinfo",
    "getpeerinfo",
    "getlocalpeerid",
    "getmininginfo",
    "getblocktemplate",
    "submitblock",
    "generate",
    "getenvironmentalmetrics",
    "getenvironmentalinfo",
    "getnetworkstats",
    "getgreenattestations",
    "getnetworkgreenstats",
    "submitgreenattestation",
    "bootstraptestnetgreenquorum",
    "getnewaddress",
    "getbalance",
    "listunspent",
    "sendtoaddress",
    "createcoldvault",
    "createrecoveryvault",
    "decodeoutputdescriptor",
    "rescanwallet",
    "requestfaucet",
    "addnode",
    "addtestutxo",
];

/// Methods that create coins or attestations out of nothing, for test networks only.
const TEST_NETWORK_METHODS: &[&str] =
    &["generate", "addtestutxo", "bootstraptestnetgreenquorum", "requestfaucet"];

/// Name under which a call is rate limited. Unknown names share one entry, so a client cannot
/// fill the limiter's memory with invented ones.
pub(super) fn limiter_key(method: &str) -> &str {
    if METHODS.contains(&method) {
        method
    } else {
        "unknown"
    }
}

/// Dispatch method to appropriate handler
pub async fn dispatch(
    method: &str,
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // The `testnet` build feature alone is not enough: an operator who builds with
    // `--all-features` would otherwise have these on mainnet.
    let is_mainnet = node
        .config()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_production_or_mainnet();
    if is_mainnet && TEST_NETWORK_METHODS.contains(&method) {
        return Err(JsonRpcError {
            code: ErrorCode::MethodNotFound as i32,
            message: format!("Method '{}' is not available on mainnet", method),
            data: None,
        });
    }

    match method {
        // General info method
        "getinfo" => get_info(params, node).await,

        // Blockchain methods
        "getblockchaininfo" => get_blockchain_info(params, node).await,
        "getblock" => get_block(params, node).await,
        "getblockhash" => get_block_hash(params, node).await,
        "getbestblockhash" => get_best_block_hash(params, node).await,
        "getblockcount" => get_block_count(params, node).await,
        "getdifficulty" => get_difficulty(params, node).await,

        // Transaction methods
        "gettransaction" => get_transaction_rpc(params, node).await,
        "getrawtransaction" => get_raw_transaction_rpc(params, node).await,
        "sendrawtransaction" => send_raw_transaction(params, node).await,
        "getaddressutxos" => get_address_utxos(params, node).await,

        // Mempool methods
        "getmempoolinfo" => get_mempool_info(params, node).await,
        "getrawmempool" => get_raw_mempool(params, node).await,

        // Network methods
        "getnetworkinfo" => get_network_info(params, node).await,
        "getpeerinfo" => get_peer_info(params, node).await,
        "getlocalpeerid" => get_local_peer_id(params, node).await,

        // Mining methods
        "getmininginfo" => get_mining_info(params, node).await,
        "getblocktemplate" => get_block_template(params, node).await,
        "submitblock" => submit_block(params, node).await,
        "generate" => generate_blocks(params, node).await,

        // Environmental & ADR-0002 Green-Verification methods
        "getenvironmentalmetrics" => get_environmental_metrics(params, node).await,
        "getenvironmentalinfo" => get_environmental_info(params, node).await,
        "getnetworkstats" => get_network_stats(params, node).await,
        "getgreenattestations" => get_green_attestations(params, node).await,
        "getnetworkgreenstats" => get_network_green_stats(params, node).await,
        "submitgreenattestation" => submit_green_attestation(params, node).await,
        "bootstraptestnetgreenquorum" => bootstrap_testnet_green_quorum(params, node).await,

        // Wallet & Post-Quantum Vault methods
        "getnewaddress" => get_new_address(params, node).await,
        "getbalance" => get_balance(params, node).await,
        "listunspent" => list_unspent(params, node).await,
        "sendtoaddress" => send_to_address(params, node).await,
        "createcoldvault" => create_cold_vault(params, node).await,
        "createrecoveryvault" => create_recovery_vault(params, node).await,
        "decodeoutputdescriptor" => decode_output_descriptor(params, node).await,
        "rescanwallet" => rescan_wallet(params, node).await,
        "requestfaucet" => request_faucet(params, node).await,
        
        // Network admin methods
        "addnode" => add_node(params, node).await,
        
        // Test/admin methods
        "addtestutxo" => add_test_utxo(params, node).await,

        // Method not found
        _ => Err(JsonRpcError {
            code: ErrorCode::MethodNotFound as i32,
            message: format!("Method '{}' not found", method),
            data: None,
        }),
    }
}

/// Get general node information
async fn get_info(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Get blockchain info
    let storage = node.storage();
    let height = storage.get_height().map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get blockchain height: {}", e),
        data: None,
    })?;

    let best_block_hash = storage
        .get_block_hash_by_height(height)
        .map_err(|e| JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Failed to get best block hash: {}", e),
            data: None,
        })?
        .unwrap_or([0u8; 32]);

    let difficulty = if let Ok(Some(block)) = storage.get_block(&best_block_hash) {
        calculate_difficulty_from_bits(block.header().bits())
    } else {
        1.0
    };

    let chain_work = format!("0x{:x}", (difficulty * height as f64) as u128);
    let verification_progress = node.network().get_sync_progress();

    // Get network info (await live peer count from P2P proxy, not stale cache)
    let connections = node.network().peer_count().await as u32;

    // Get mempool info
    let mempool_size = node.mempool().size();
    let mempool_bytes = node.mempool().size_in_bytes();
    let mempool_usage = node.mempool().get_memory_usage() as u64;
    let min_fee_rate = node.mempool().get_info().min_fee_rate;

    // Combine into a single response
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocolversion": 70015,
        "blocks": height,
        "headers": height,
        "bestblockhash": hex::encode(best_block_hash),
        "difficulty": difficulty,
        "chainwork": chain_work,
        "verificationprogress": verification_progress,
        "chain": node.config().read()
            .map_err(|e| JsonRpcError {
                code: ErrorCode::InternalError as i32,
                message: format!("Failed to read config: {}", e),
                data: None,
            })?
            .network.network_id.clone(),
        "warnings": "",
        "networkhashps": calculate_hashrate(difficulty, 150), // 2.5 minute block time
        "connections": connections,
        "mempool": {
            "size": mempool_size,
            "bytes": mempool_bytes,
            "usage": mempool_usage,
            "minfee": min_fee_rate as f64 / 100000000.0, // Convert to SNV/kB
        },
        "time": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }))
}

// Extract parameters from value with proper error handling
fn extract_params<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, JsonRpcError> {
    serde_json::from_value(params).map_err(|e| JsonRpcError {
        code: ErrorCode::InvalidParams as i32,
        message: format!("Invalid parameters: {}", e),
        data: None,
    })
}

/// Get blockchain information
async fn get_blockchain_info(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let storage = node.storage();
    let height = storage.get_height().map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get height: {}", e),
        data: None,
    })?;

    let best_block_hash = storage
        .get_block_hash_by_height(height)
        .map_err(|e| JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Failed to get best block hash: {}", e),
            data: None,
        })?
        .unwrap_or_else(|| {
            node.chain_state()
                .read()
                .map(|c| c.get_best_block_hash())
                .unwrap_or([0u8; 32])
        });

    let (difficulty, median_time) = if height > 0 {
        if let Ok(Some(block)) = storage.get_block(&best_block_hash) {
            (calculate_difficulty_from_bits(block.header().bits()), block.timestamp())
        } else {
            (1.0, 0)
        }
    } else {
        (1.0, 0)
    };

    let chain_work = format!("0x{:x}", (difficulty * height as f64) as u128);
    let verification_progress = node.network().get_sync_progress();
    let size_on_disk = directory_size_on_disk(storage.path());
    let connections = node.network().peer_count().await as u32;
    let mempool_size = node.mempool().size();

    Ok(json!({
        "chain": node.config().read()
            .map_err(|e| JsonRpcError {
                code: ErrorCode::InternalError as i32,
                message: format!("Failed to read config: {}", e),
                data: None,
            })?
            .network.network_id.clone(),
        "blocks": height,
        "headers": height,
        "bestblockhash": hex::encode(best_block_hash),
        "difficulty": difficulty,
        "mediantime": median_time,
        "verificationprogress": verification_progress,
        "pruned": false,
        "chainwork": chain_work,
        "size_on_disk": size_on_disk,
        "connections": connections,
        "mempoolSize": mempool_size,
        "averageBlockTime": 150,
    }))
}

/// Get block by hash or numeric height (supports both u8 and boolean verbosity).
async fn get_block(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let parse_verbosity = |val: Option<&Value>| -> Result<u8, JsonRpcError> {
        match val {
            None | Some(Value::Null) => Ok(1),
            Some(Value::Bool(b)) => Ok(if *b { 1 } else { 0 }),
            Some(Value::Number(n)) => n
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Invalid verbosity parameter (must be 0, 1, or 2)".to_string(),
                    data: None,
                }),
            _ => Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Invalid verbosity parameter (must be boolean or 0, 1, 2)".to_string(),
                data: None,
            }),
        }
    };

    let (block_ref, verbosity): (Value, u8) = match params {
        Value::Array(arr) if !arr.is_empty() => {
            let v = parse_verbosity(arr.get(1))?;
            let id = arr.first().cloned().unwrap_or(Value::Null);
            (id, v)
        }
        Value::Object(map) => {
            let v = parse_verbosity(map.get("verbosity"))?;
            let id = map
                .get("blockhash")
                .or_else(|| map.get("hash"))
                .or_else(|| map.get("height"))
                .cloned()
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Missing blockhash or height parameter".to_string(),
                    data: None,
                })?;
            (id, v)
        }
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Expected [blockhash_or_height, verbosity?]".to_string(),
                data: None,
            });
        }
    };

    let storage = node.storage();
    let (hash, label): ([u8; 32], String) = match block_ref {
        Value::Number(n) => {
            let h = n.as_u64().ok_or_else(|| JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Block height must be a non-negative integer".to_string(),
                data: None,
            })?;
            let resolved = storage
                .get_block_hash_by_height(h)
                .map_err(|e| JsonRpcError {
                    code: ErrorCode::BlockchainError as i32,
                    message: format!("Failed to resolve block height {}: {}", h, e),
                    data: None,
                })?
                .or_else(|| {
                    if h == 0 {
                        node.chain_state().read().ok().map(|c| c.get_genesis_hash())
                    } else {
                        None
                    }
                })
                .filter(|bh| *bh != [0u8; 32])
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::BlockchainError as i32,
                    message: format!("Block not found at height {}", h),
                    data: None,
                })?;
            (resolved, h.to_string())
        }
        Value::String(s) => {
            let hash_bytes = hex::decode(&s).map_err(|_| JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Invalid block hash format".to_string(),
                data: None,
            })?;
            let mut arr = [0u8; 32];
            if hash_bytes.len() != 32 {
                return Err(JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Invalid block hash length".to_string(),
                    data: None,
                });
            }
            arr.copy_from_slice(&hash_bytes);
            (arr, s)
        }
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Block identifier must be a 64-char hex hash or integer height".to_string(),
                data: None,
            });
        }
    };

    // Get block
    let block = storage.get_block(&hash).map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get block: {}", e),
        data: None,
    })?;

    let block = match block {
        Some(block) => block,
        None => return Err(JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Block not found: {}", label),
            data: None,
        }),
    };

    // Format response based on verbosity
    match verbosity {
        0 => {
            // Return hex-encoded serialized block
            let serialized = bincode::serialize(&block).map_err(|e| JsonRpcError {
                code: ErrorCode::InternalError as i32,
                message: format!("Failed to serialize block: {}", e),
                data: None,
            })?;

            Ok(json!(hex::encode(serialized)))
        },
        1 | 2 => {
            // Format block as JSON
            let mut txids = Vec::with_capacity(block.transactions().len());
            let mut txs = Vec::with_capacity(if verbosity == 2 { block.transactions().len() } else { 0 });

            for tx in block.transactions() {
                let txid = tx.hash();
                txids.push(hex::encode(txid));

                if verbosity == 2 {
                    // Full transaction details for verbosity 2 with network-accurate Bech32m HRP
                    let chain_id = node
                        .config()
                        .read()
                        .map(|c| c.node.chain_id.clone())
                        .unwrap_or_default();
                    let hrp = match chain_id.as_str() {
                        "mainnet" | "supernova-mainnet" => "nova",
                        "regtest" | "supernova-regtest" | "devnet" | "supernova-devnet" => "rnova",
                        _ => "tnova",
                    };
                    txs.push(format_transaction(tx, hrp));
                }
            }

            let current_height = storage.get_height().unwrap_or(0);
            let confirmations = current_height.saturating_sub(block.height()) + 1;

            let block_size = bincode::serialize(&block).unwrap_or_default().len();
            let difficulty = calculate_difficulty_from_bits(block.header().bits());
            let prev_hash_hex = hex::encode(block.prev_block_hash());
            let merkle_root_hex = hex::encode(block.merkle_root());
            let validator_address = block
                .transactions()
                .first()
                .and_then(|tx| tx.outputs().first())
                .map(|out| {
                    let s = out.script_pubkey();
                    if s.is_empty() {
                        "genesis".to_string()
                    } else {
                        hex::encode(&s[..s.len().min(32)])
                    }
                })
                .unwrap_or_else(|| "genesis".to_string());

            let mut result = json!({
                "hash": hex::encode(block.hash()),
                "confirmations": confirmations,
                "size": block_size,
                "height": block.height(),
                "version": block.version(),
                "merkleroot": merkle_root_hex,
                "merkleRoot": merkle_root_hex,
                "tx": if verbosity == 2 { Value::Array(txs) } else { Value::Array(txids.into_iter().map(Value::String).collect()) },
                "transactions": block.transactions().len(),
                "time": block.timestamp(),
                "timestamp": block.timestamp(),
                "nonce": block.nonce(),
                "bits": format!("{:08x}", block.header().bits()),
                "difficulty": difficulty,
                "previousblockhash": prev_hash_hex,
                "previousHash": prev_hash_hex,
                "validatorAddress": validator_address,
            });

            if block.height() > 0 {
                if let Some(next_block_hash) = get_next_block_hash(&block.hash(), storage.clone()).await? {
                    result["nextblockhash"] = Value::String(hex::encode(next_block_hash));
                }
            }

            Ok(result)
        },
        _ => Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Invalid verbosity parameter (must be 0, 1, or 2)".to_string(),
            data: None,
        }),
    }
}

/// Get block hash by height
async fn get_block_hash(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Extract height parameter
    let height = match params {
        Value::Array(arr) if !arr.is_empty() => {
            match &arr[0] {
                Value::Number(n) => {
                    n.as_u64().ok_or_else(|| JsonRpcError {
                        code: ErrorCode::InvalidParams as i32,
                        message: "Invalid height parameter (must be a non-negative integer)".to_string(),
                        data: None,
                    })?
                },
                _ => return Err(JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Invalid height parameter (must be a number)".to_string(),
                    data: None,
                }),
            }
        },
        _ => return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Missing height parameter".to_string(),
            data: None,
        }),
    };

    // Get block hash
    let storage = node.storage();
    let hash = storage.get_block_hash_by_height(height).map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get block hash: {}", e),
        data: None,
    })?;

    match hash {
        Some(hash) => Ok(Value::String(hex::encode(hash))),
        None => Err(JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Block at height {} not found", height),
            data: None,
        }),
    }
}

/// Get the hash of the best (tip) block
async fn get_best_block_hash(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let storage = node.storage();
    let height = storage.get_height().map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get height: {}", e),
        data: None,
    })?;

    let best_block_hash = storage
        .get_block_hash_by_height(height)
        .map_err(|e| JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Failed to get best block hash: {}", e),
            data: None,
        })?
        .ok_or_else(|| JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Best block hash not found at height {}", height),
            data: None,
        })?;

    Ok(Value::String(hex::encode(best_block_hash)))
}

/// Get the current block count
async fn get_block_count(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let storage = node.storage();
    let height = storage.get_height().map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get height: {}", e),
        data: None,
    })?;

    Ok(Value::Number(serde_json::Number::from(height)))
}

/// Get the proof-of-work difficulty
async fn get_difficulty(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let storage = node.storage();
    let height = storage.get_height().map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get height: {}", e),
        data: None,
    })?;

    let difficulty = if height > 0 {
        if let Ok(Some(hash)) = storage.get_block_hash_by_height(height) {
            if let Ok(Some(block)) = storage.get_block(&hash) {
                calculate_difficulty_from_bits(block.header().bits())
            } else {
                1.0
            }
        } else {
            1.0
        }
    } else {
        1.0
    };

    Ok(Value::Number(serde_json::Number::from_f64(difficulty).unwrap_or(serde_json::Number::from(0))))
}

/// Get transaction information (renamed to avoid conflict)
async fn get_transaction_rpc(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse txid parameter
    let txid_str = match params {
        Value::Array(ref arr) if !arr.is_empty() => {
            arr.get(0)
                .and_then(|v| v.as_str())
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Missing or invalid txid parameter".to_string(),
        data: None,
                })?
        }
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Missing txid parameter".to_string(),
                data: None,
            });
        }
    };
    
    // Decode txid
    let txid_bytes = hex::decode(txid_str)
        .map_err(|_| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Invalid txid format".to_string(),
            data: None,
        })?;
    
    if txid_bytes.len() != 32 {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Invalid txid length".to_string(),
            data: None,
        });
    }
    
    let mut txid = [0u8; 32];
    txid.copy_from_slice(&txid_bytes);
    
    // Query mempool and blockchain storage directly so walletless seed/RPC nodes serve tx lookups.
    let (transaction, mined_height) = find_transaction(&node, &txid)?;
    
    let confirmations = match mined_height {
        Some(height) => node
            .storage()
            .get_height()
            .ok()
            .and_then(|tip| tip.checked_sub(height))
            .map_or(0, |depth| depth.saturating_add(1)),
        None => 0,
    };

    // Format transaction as JSON
    Ok(json!({
        "txid": hex::encode(txid),
        "hash": hex::encode(transaction.hash()),
        "version": transaction.version(),
        "size": bincode::serialize(&transaction).map(|b| b.len()).unwrap_or(0),
        "locktime": transaction.lock_time(),
        "vin": transaction.inputs().len(),
        "vout": transaction.outputs().len(),
        "confirmations": confirmations,
    }))
}

/// Look up a transaction in the mempool, then on the chain. Returns the height it was mined
/// at, if any. Mined transactions are found while at least one output is unspent.
fn find_transaction(
    node: &ApiFacade,
    txid: &[u8; 32],
) -> Result<(supernova_core::types::transaction::Transaction, Option<u64>), JsonRpcError> {
    if let Some(tx) = node.mempool().get_transaction(txid) {
        return Ok((tx, None));
    }
    let storage = node.storage();
    let failed = |e: crate::storage::StorageError| JsonRpcError {
        code: -1,
        message: format!("Failed to get transaction: {}", e),
        data: None,
    };
    if let Some((tx, height)) = storage
        .find_transaction_with_unspent_output(txid)
        .map_err(failed)?
    {
        return Ok((tx, Some(height)));
    }
    storage
        .get_transaction(txid)
        .map_err(failed)?
        .map(|tx| (tx, None))
        .ok_or_else(|| JsonRpcError {
            code: -5,
            message: format!(
                "Transaction {} not found in the mempool or among mined transactions with an \
                 unspent output",
                hex::encode(txid)
            ),
            data: None,
        })
}

/// Get raw transaction data (renamed to avoid conflict)
async fn get_raw_transaction_rpc(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse txid parameter
    let txid_str = match params {
        Value::Array(ref arr) if !arr.is_empty() => {
            arr.get(0)
                .and_then(|v| v.as_str())
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Missing or invalid txid parameter".to_string(),
        data: None,
                })?
        }
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Missing txid parameter".to_string(),
                data: None,
            });
        }
    };
    
    // Decode txid
    let txid_bytes = hex::decode(txid_str)
        .map_err(|_| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Invalid txid format".to_string(),
            data: None,
        })?;
    
    if txid_bytes.len() != 32 {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Invalid txid length".to_string(),
            data: None,
        });
    }
    
    let mut txid = [0u8; 32];
    txid.copy_from_slice(&txid_bytes);
    
    // Query mempool and blockchain storage directly so walletless seed/RPC nodes serve tx lookups.
    let (transaction, _) = find_transaction(&node, &txid)?;
    
    // Serialize transaction to hex
    let tx_bytes = bincode::serialize(&transaction)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to serialize transaction: {}", e),
            data: None,
        })?;
    
    Ok(Value::String(hex::encode(tx_bytes)))
}

/// Send raw transaction
///
/// Accepts a hex-encoded, bincode-serialized transaction, submits it to the
/// mempool via the existing mempool-acceptance validation path, and on
/// success broadcasts it to the P2P network. Mirrors the REST
/// `/mempool/submit` handler in `node/src/api/routes/mempool.rs`.
async fn send_raw_transaction(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse raw transaction hex parameter
    let raw_tx_hex = match params {
        Value::Array(ref arr) if !arr.is_empty() => arr
            .get(0)
            .and_then(|v| v.as_str())
            .ok_or_else(|| JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Missing or invalid raw transaction parameter".to_string(),
                data: None,
            })?,
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Missing raw transaction parameter".to_string(),
                data: None,
            });
        }
    };

    // Enforce hex cap before decoding & bounded bincode deserialization (W2-07)
    let max_tx_hex = crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE.saturating_mul(2);
    if raw_tx_hex.len() > max_tx_hex {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Raw transaction exceeds maximum allowed size".to_string(),
            data: None,
        });
    }

    // Decode hex
    let tx_bytes = hex::decode(raw_tx_hex).map_err(|_| JsonRpcError {
        code: ErrorCode::InvalidParams as i32,
        message: "Invalid raw transaction hex encoding".to_string(),
        data: None,
    })?;

    // Bounded deserialization
    let transaction: supernova_core::types::transaction::Transaction =
        crate::network::message::bincode_deserialize_bounded(
            &tx_bytes,
            crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE,
        )
        .map_err(|_| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Invalid raw transaction format".to_string(),
            data: None,
        })?;

    let txid = hex::encode(transaction.hash());

    // Verify cryptographic authorization against the UTXO set and compute the
    // real UTXO-backed fee rate before admitting to the mempool (fail-closed).
    let fee_rate = {
        let chain_arc = node.chain_state();
        let chain = chain_arc.read().map_err(|_| JsonRpcError {
            code: ErrorCode::InternalError as i32,
            message: "Chain state lock unavailable".to_string(),
            data: None,
        })?;
        if chain.spends_reserved_soft_fork(&transaction) {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Non-standard transaction: spends reserved soft-fork witness version (v4..v15)".to_string(),
                data: None,
            });
        }
        if let Err(e) = chain.verify_transaction_authorization(&transaction) {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: format!("Transaction authorization failed: {}", e),
                data: None,
            });
        }
        chain
            .calculate_transaction_fee_rate(&transaction)
            .ok_or_else(|| JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Transaction inputs missing or fee invalid".to_string(),
                data: None,
            })?
    };

    // Submit to mempool via the existing mempool-acceptance validation path
    match node.mempool().add_transaction(transaction.clone(), fee_rate) {
        Ok(()) => {
            // Broadcast to the P2P network directly (avoids re-adding to the
            // mempool, which `ApiFacade::broadcast_transaction` would do and
            // which would short-circuit on `TransactionExists`).
            node.network().broadcast_transaction(&transaction);
            Ok(Value::String(txid))
        }
        Err(e) => Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: format!("Transaction rejected: {}", e),
            data: None,
        }),
    }
}

/// Get mempool information
async fn get_mempool_info(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let mempool = node.mempool();
    let tx_count = mempool.size();
    let size = mempool.size_in_bytes();
    let memory_usage = mempool.get_memory_usage() as u64;
    let min_fee_rate = mempool.get_info().min_fee_rate;

    Ok(json!({
        "size": tx_count,
        "bytes": size,
        "usage": memory_usage,
        "maxmempool": node.config().read()
            .map_err(|e| JsonRpcError {
                code: ErrorCode::InternalError as i32,
                message: format!("Failed to read config: {}", e),
                data: None,
            })?
            .mempool.max_size, // Already in bytes
        "mempoolminfee": min_fee_rate as f64 / 100000000.0, // Convert to SNV/kB
        "minrelaytxfee": min_fee_rate as f64 / 100000000.0, // Convert to SNV/kB
    }))
}

/// Get raw mempool transactions
async fn get_raw_mempool(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Extract verbose parameter
    let verbose = match params {
        Value::Array(arr) if !arr.is_empty() => {
            match &arr[0] {
                Value::Bool(b) => *b,
                _ => false,
            }
        },
        _ => false,
    };

    let mempool = node.mempool();

    if verbose {
        let mut result = serde_json::Map::new();

        // Real chain height; verbose mempool entries report the height at which
        // they are being considered for inclusion (the current best height).
        let height = node.storage().get_height().unwrap_or(0);

        for entry in mempool.get_all_transaction_entries() {
            // The pool tracks no in-mempool ancestry graph, so each entry is its
            // own (and only) ancestor/descendant. Fee, fee rate and entry time
            // are the real values recorded by the mempool.
            let tx_info = json!({
                "size": entry.size,
                "fee": entry.fee,
                "fee_rate": entry.fee_rate,
                "time": entry.time,
                "height": height,
                "descendantcount": 1,
                "descendantsize": entry.size,
                "descendantfees": entry.fee,
                "ancestorcount": 1,
                "ancestorsize": entry.size,
                "ancestorfees": entry.fee,
            });

            result.insert(entry.txid, tx_info);
        }

        Ok(Value::Object(result))
    } else {
        let txids: Vec<Value> = mempool
            .get_all_transactions()
            .iter()
            .map(|tx| Value::String(hex::encode(tx.hash())))
            .collect();

        Ok(Value::Array(txids))
    }
}

/// Get network information
async fn get_network_info(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let network = node.network();
    let connections = network.peer_count().await as u32;

    Ok(json!({
        "version": env!("CARGO_PKG_VERSION").replace(".", ""),
        "subversion": format!("/supernova:{}/", env!("CARGO_PKG_VERSION")),
        "protocolversion": 70015, // Protocol version
        "localservices": "000000000000000d",
        "localrelay": true,
        "timeoffset": 0,
        "connections": connections,
        "networks": [
            {
                "name": "ipv4",
                "limited": false,
                "reachable": true,
                "proxy": "",
                "proxy_randomize_credentials": false
            },
            {
                "name": "ipv6",
                "limited": false,
                "reachable": true,
                "proxy": "",
                "proxy_randomize_credentials": false
            }
        ],
        "relayfee": 0.00001000, // Minimum relay fee in SNV/kB
        "incrementalfee": 0.00001000, // Incremental fee in SNV/kB
        "localaddresses": [],
        "warnings": ""
    }))
}

/// Get peer information
async fn get_peer_info(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Get connected peers from network
    let peers = node.network().get_peers().await
        .map_err(|e| JsonRpcError {
        code: ErrorCode::NetworkError as i32,
            message: format!("Failed to get peers: {}", e),
        data: None,
    })?;

    // Format peers as JSON
    let peers_json: Vec<Value> = peers.iter().map(|peer| {
        json!({
            "id": peer.id,
            "addr": peer.address,
            "conntime": peer.connected_time,
            "lastsend": peer.last_send,
            "lastrecv": peer.last_recv,
            "bytessent": peer.bytes_sent,
            "bytesrecv": peer.bytes_received,
            "pingtime": peer.ping_time,
            "version": peer.version,
            "direction": peer.direction,
        })
    }).collect();

    Ok(Value::Array(peers_json))
}

/// Get local peer ID for P2P networking
async fn get_local_peer_id(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Get peer ID from network proxy
    let peer_id = node.network().local_peer_id();
    
    Ok(Value::String(peer_id.to_string()))
}

/// Derive the candidate-block weight and transaction count a miner would build
/// next, given the serialized sizes of the mempool transactions available for
/// selection.
///
/// Mirrors `mining::template::BlockTemplate::generate`, which assembles a
/// coinbase plus up to `TEMPLATE_MAX_TXS` mempool transactions (`take(100)`).
/// Returns `(currentblockweight, currentblocktx)` where weight is BIP141 units
/// (serialized size * 4) over the selected transactions and the count includes
/// the coinbase every block carries. This reports real state instead of the old
/// hardcoded `4000`/`10` placeholders; the weight omits the not-yet-assembled
/// coinbase but fabricates nothing.
fn current_block_stats(mempool_tx_sizes: &[usize]) -> (u64, u64) {
    const TEMPLATE_MAX_TXS: usize = 100;
    let selected_count = mempool_tx_sizes.len().min(TEMPLATE_MAX_TXS);
    let weight: u64 = mempool_tx_sizes
        .iter()
        .take(TEMPLATE_MAX_TXS)
        .map(|&size| size as u64)
        .sum::<u64>()
        .saturating_mul(4);
    // +1 for the coinbase transaction every block includes.
    (weight, selected_count as u64 + 1)
}

/// Get mining information
async fn get_mining_info(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let storage = node.storage();
    let height = storage.get_height().map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get height: {}", e),
        data: None,
    })?;

    let difficulty = if height > 0 {
        if let Ok(Some(hash)) = storage.get_block_hash_by_height(height) {
            if let Ok(Some(block)) = storage.get_block(&hash) {
                calculate_difficulty_from_bits(block.header().bits())
            } else {
                1.0
            }
        } else {
            1.0
        }
    } else {
        1.0
    };

    let network_hashrate = calculate_hashrate(difficulty, 150); // 2.5 minute block time

    // `currentblockweight`/`currentblocktx` describe the candidate block a miner
    // would build next. Derive them from real mempool state instead of hardcoded
    // placeholders (see `current_block_stats`).
    let mempool_tx_sizes: Vec<usize> = node
        .mempool()
        .get_all_transaction_entries()
        .iter()
        .map(|e| e.size)
        .collect();
    let (current_block_weight, current_block_tx) = current_block_stats(&mempool_tx_sizes);

    Ok(json!({
        "blocks": height,
        "currentblockweight": current_block_weight,
        "currentblocktx": current_block_tx,
        "difficulty": difficulty,
        "networkhashps": network_hashrate,
        "pooledtx": node.mempool().size(),
        "chain": node.config().read()
            .map_err(|e| JsonRpcError {
                code: ErrorCode::InternalError as i32,
                message: format!("Failed to read config: {}", e),
                data: None,
            })?
            .network.network_id.clone(),
        "warnings": ""
    }))
}

/// Get block template for mining (BIP-22 + SegWit post-quantum extensions)
///
/// Accepts optional caller-supplied coinbase payout address so external mining
/// pools and solo miners can direct block rewards straight to an offline cold
/// vault without generating throwaway wallet keys on every poll:
/// - `getblocktemplate [{"address": "nova1..."}]`
/// - `getblocktemplate ["nova1..."]`
/// - or `SUPERNOVA_COINBASE_ADDRESS` environment variable fallback.
async fn get_block_template(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // 1. Resolve optional caller-supplied payout address (avoids key spam on pool polls)
    let explicit_address: Option<String> = match &params {
        Value::Array(arr) => arr.first().and_then(|first| match first {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Object(map) => map
                .get("address")
                .or_else(|| map.get("payout_address"))
                .or_else(|| map.get("coinbase_address"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            _ => None,
        }),
        Value::Object(map) => map
            .get("address")
            .or_else(|| map.get("payout_address"))
            .or_else(|| map.get("coinbase_address"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
    .or_else(|| {
        std::env::var("SUPERNOVA_COINBASE_ADDRESS")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });

    let reward_address = if let Some(addr) = explicit_address {
        addr
    } else {
        let wallet_manager = require_wallet_manager(&node)?;
        let wallet = wallet_manager.read().map_err(|_| JsonRpcError {
            code: -1,
            message: "Wallet lock poisoned".to_string(),
            data: None,
        })?;
        let hrp = network_hrp(&node);
        wallet
            .mining_address(hrp)
            .map_err(|e| JsonRpcError {
                code: -1,
                message: format!("Failed to generate reward address: {}", e),
                data: None,
            })?
    };

    // Enforce network-matching Bech32m HRP so mainnet miners cannot accidentally mine to `tnova1`
    let expected_hrp = network_hrp(&node);
    let expected_prefix = format!("{}1", expected_hrp);
    if !reward_address.to_ascii_lowercase().starts_with(&expected_prefix) {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: format!(
                "Reward address '{}' does not match this network's HRP ('{}1...')",
                reward_address, expected_hrp
            ),
            data: None,
        });
    }

    let reward_addr = wallet::quantum_wallet::Address::from_str(&reward_address).map_err(|e| {
        JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: format!("Invalid reward address '{}': {}", reward_address, e),
            data: None,
        }
    })?;

    // Fair launch: 0% mandatory protocol tax, so treasury output is never emitted;
    // reuse reward_addr without generating an extra unused wallet key.
    use crate::mining::template::BlockTemplate;
    let template = BlockTemplate::generate(
        node.chain_state(),
        node.mempool(),
        &reward_addr,
        &reward_addr,
    )
    .map_err(|e| JsonRpcError {
        code: -1,
        message: format!("Failed to generate template: {}", e),
        data: None,
    })?;

    // Compute canonical 38-byte BIP-141 SegWit witness commitment script
    // (`0x6a 0x24 0xaa21a9ed || SHA3-256(witness_root || [0u8; 32])`)
    let witness_commitment_script = template.to_block(0).witness_commitment_script(&[0u8; 32]);
    let coinbase_hex = template
        .transactions
        .first()
        .and_then(|cb| bincode::serialize(cb).ok())
        .map(hex::encode)
        .unwrap_or_default();

    // Format as BIP-22 JSON-RPC response
    let mempool = node.mempool();
    let transactions_json: Vec<Value> = template
        .transactions
        .iter()
        .skip(1) // Skip coinbase
        .map(|tx| {
            let txid = tx.hash();
            let wtxid = tx.wtxid();
            let fee = mempool.get_transaction_fee(&txid).unwrap_or(0);
            let weight = tx.weight().value();
            json!({
                "data": hex::encode(bincode::serialize(tx).unwrap_or_default()),
                "txid": hex::encode(txid),
                "hash": hex::encode(wtxid),
                "fee": fee,
                "weight": weight,
            })
        })
        .collect();

    Ok(json!({
        "version": template.version,
        "previousblockhash": hex::encode(template.previous_block_hash),
        "transactions": transactions_json,
        "coinbasevalue": template.coinbase_value,
        "coinbasetxn": {
            "data": coinbase_hex,
        },
        "totalfees": template.total_fees,
        "payoutaddress": reward_address,
        "target": format!("{:08x}", template.bits),
        "mintime": template.min_time,
        "curtime": template.timestamp,
        "bits": format!("{:08x}", template.bits),
        "height": template.height,
        "merkleroot": hex::encode(template.merkle_root),
        "default_witness_commitment": hex::encode(&witness_commitment_script),
        "weightlimit": supernova_core::types::weight::MAX_BLOCK_WEIGHT,
        "sizelimit": 16_777_216u64,
        "rules": ["segwit", "pq-descriptors-v0-v4"],
        "capabilities": ["proposal"],
    }))
}

/// Submit a mined block
async fn submit_block(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse hex-encoded block
    let block_hex = match params {
        Value::Array(ref arr) if !arr.is_empty() => {
            arr.get(0)
                .and_then(|v| v.as_str())
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Missing or invalid block data".to_string(),
                    data: None,
                })?
            }
        _ => {
            return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Missing block data parameter".to_string(),
            data: None,
            });
        }
    };

    // Enforce hex length cap before decoding to prevent OOM amplification (W2-07)
    let max_hex_len = crate::network::message::MessageSizeLimits::MAX_BLOCK_SIZE.saturating_mul(2);
    if block_hex.len() > max_hex_len {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: format!(
                "Block hex exceeds max size ({} > {} chars)",
                block_hex.len(),
                max_hex_len
            ),
            data: None,
        });
    }

    // Decode hex
    let block_bytes = hex::decode(block_hex).map_err(|_| JsonRpcError {
        code: ErrorCode::InvalidParams as i32,
        message: "Invalid block hex encoding".to_string(),
        data: None,
    })?;

    // Bounded block deserialization (prevents bincode allocation amplification)
    let block: supernova_core::types::block::Block =
        crate::network::message::bincode_deserialize_bounded(
            &block_bytes,
            crate::network::message::MessageSizeLimits::MAX_BLOCK_SIZE,
        )
        .map_err(|e| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: format!("Failed to deserialize block: {}", e),
            data: None,
        })?;

    // Validate block
    if !block.validate() {
        return Err(JsonRpcError {
            code: -25, // Block validation error
            message: "Block validation failed".to_string(),
            data: None,
        });
    }
    
    // Verify proof-of-work
    if !block.header().meets_target() {
        return Err(JsonRpcError {
            code: -25,
            message: "Block does not meet difficulty target".to_string(),
            data: Some(json!({
                "hash": hex::encode(block.hash()),
                "target": hex::encode(block.header().target()),
            })),
        });
    }
    
    // `accept_block` persists the block and updates the mempool and wallet. Nothing
    // here may store `block` again: its height field is the submitter's claim.
    let accepted = crate::block_acceptance::accept_block(
        block,
        crate::block_acceptance::BlockOrigin::Unrequested,
        node.chain_state(),
        node.mempool(),
        node.wallet_manager(),
    )
    .await
    .map_err(|e| JsonRpcError {
        code: -25,
        message: format!("Failed to add block: {}", e),
        data: None,
    })?;

    // W2-07: Do NOT broadcast or report accepted when the block was a duplicate,
    // lower-work side branch, or rejected reorg (return BIP-22 rejection string).
    let Some(block) = accepted else {
        return Ok(Value::String("duplicate-or-inconclusive".to_string()));
    };

    // Broadcast block to P2P network
    let block_hash = block.hash();
    tracing::info!("Broadcasting block {} to network", hex::encode(&block_hash[..8]));
    node.network().broadcast_block(&block);
    
    tracing::info!("Accepted block {} at height {}", 
        hex::encode(&block_hash[..8]), block.height());
    
    // Success - return null
        Ok(Value::Null)
}

/// Generate blocks using CPU mining (testnet only)
#[cfg(feature = "testnet")]
// The `wallet` read guard is explicitly dropped before the spawn_blocking
// await, and the chain-state write guard lives entirely on the dedicated
// spawn_blocking thread; clippy's await_holding_lock ignores explicit drops
// and cannot see the thread boundary, so both are false positives here.
#[allow(clippy::await_holding_lock)]
async fn generate_blocks(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse number of blocks to generate
    let num_blocks = match params {
        Value::Array(ref arr) if !arr.is_empty() => {
            arr.get(0)
                .and_then(|v| v.as_u64())
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Missing or invalid number of blocks parameter".to_string(),
                    data: None,
                })?
        }
        Value::Number(n) => n.as_u64().ok_or_else(|| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Invalid number of blocks".to_string(),
            data: None,
        })?,
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Expected number of blocks as parameter".to_string(),
                data: None,
            });
        }
    };

    if num_blocks == 0 {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Number of blocks must be greater than 0".to_string(),
            data: None,
        });
    }

    if num_blocks > 1000 {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Cannot generate more than 1000 blocks at once".to_string(),
            data: None,
        });
    }

    tracing::info!("Generating {} block(s) using CPU miner", num_blocks);

    let mut block_hashes = Vec::new();

    for i in 0..num_blocks {
        tracing::debug!("Mining block {} of {}", i + 1, num_blocks);

        // Get wallet manager for addresses.
        // `wallet` is explicitly dropped (see drop(wallet) below) before the
        // later spawn_blocking await (fn-level allow covers the clippy false
        // positive from await_holding_lock ignoring the explicit drop).
        let wallet_manager = require_wallet_manager(&node)?;
        let wallet = wallet_manager.read()
            .map_err(|_| JsonRpcError {
                code: -1,
                message: "Wallet lock poisoned".to_string(),
                data: None,
            })?;

        // Generate reward address
        let reward_address = wallet.generate_new_address(Some("mining_reward".to_string()))
            .map_err(|e| JsonRpcError {
                code: -1,
                message: format!("Failed to generate reward address: {}", e),
                data: None,
            })?;
        
        let reward_addr = wallet::quantum_wallet::Address::from_str(&reward_address)
            .map_err(|e| JsonRpcError {
                code: -1,
                message: format!("Invalid reward address: {}", e),
                data: None,
            })?;
        
        // Generate treasury address
        let treasury_address = wallet.generate_new_address(Some("environmental_treasury".to_string()))
            .map_err(|e| JsonRpcError {
                code: -1,
                message: format!("Failed to generate treasury address: {}", e),
                data: None,
            })?;
        
        let treasury_addr = wallet::quantum_wallet::Address::from_str(&treasury_address)
            .map_err(|e| JsonRpcError {
                code: -1,
                message: format!("Invalid treasury address: {}", e),
                data: None,
            })?;
        
        drop(wallet); // Release wallet lock

        // Generate block template
        use crate::mining::template::BlockTemplate;
        let template = BlockTemplate::generate(
            node.chain_state(),
            node.mempool(),
            &reward_addr,
            &treasury_addr,
        ).map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to generate template: {}", e),
            data: None,
        })?;

        // Build block from template (nonce will be set during mining)
        let block = template.to_block(0);

        // Mine the block
        use crate::mining::mine_block_simple;
        let mined_block = mine_block_simple(block)
            .map_err(|e| JsonRpcError {
                code: -1,
                message: format!("Mining failed: {}", e),
                data: None,
            })?;

        // Verify block meets target
        if !mined_block.header().meets_target() {
            return Err(JsonRpcError {
                code: -25,
                message: "Mined block does not meet difficulty target".to_string(),
                data: None,
            });
        }

        let block_hash = mined_block.hash();
        tracing::info!(
            "Successfully mined block {} at height {} with hash {}",
            i + 1,
            mined_block.height(),
            hex::encode(&block_hash[..8])
        );

        let accepted = crate::block_acceptance::accept_block(
            mined_block,
            crate::block_acceptance::BlockOrigin::Unrequested,
            node.chain_state(),
            node.mempool(),
            node.wallet_manager(),
        )
        .await
        .map_err(|e| JsonRpcError {
            code: -25,
            message: format!("Failed to add block to chain: {}", e),
            data: None,
        })?;
        let Some(mined_block) = accepted else {
            return Err(JsonRpcError {
                code: -25,
                message: "Another block was added first, so the mined block is not on the active chain"
                    .to_string(),
                data: Some(json!({ "generated": block_hashes })),
            });
        };

        // Broadcast block to network
        tracing::info!("Broadcasting mined block {} to network", hex::encode(&block_hash[..8]));
        node.network().broadcast_block(&mined_block);
        tracing::info!("Block {} broadcast complete", hex::encode(&block_hash[..8]));

        block_hashes.push(hex::encode(block_hash));
    }

    tracing::info!("Successfully generated {} blocks", num_blocks);
    Ok(Value::Array(block_hashes.into_iter().map(Value::String).collect()))
}

#[cfg(not(feature = "testnet"))]
async fn generate_blocks(
    _params: Value,
    _node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
        Err(JsonRpcError {
        code: ErrorCode::MethodNotFound as i32,
        message: "generate method is only available in testnet mode".to_string(),
            data: None,
        })
}

// Helper functions

/// Format transaction as full verbose JSON (BIP-style `vin`/`vout`, SegWit PQ
/// `wtxid`/`weight`/`vsize`, and decoded Bech32m `v0`–`v3` descriptor addresses).
fn format_transaction(tx: &supernova_core::types::transaction::Transaction, hrp: &str) -> Value {
    use supernova_core::types::witness_program::{OutputDescriptor, WitnessVersion};

    let tx_size = bincode::serialize(tx).unwrap_or_default().len();
    let weight = tx.weight().value();
    let vsize = tx.vbytes();
    let is_coinbase = tx.is_coinbase();

    let vin: Vec<Value> = tx
        .inputs()
        .iter()
        .enumerate()
        .map(|(idx, inp)| {
            if is_coinbase {
                json!({
                    "coinbase": hex::encode(inp.script_sig()),
                    "sequence": inp.sequence(),
                })
            } else {
                let mut witness_hex: Vec<String> =
                    inp.witness().iter().map(hex::encode).collect();
                if witness_hex.is_empty() && idx == 0 {
                    if let Some(sig_data) = tx.signature_data() {
                        if !sig_data.data.is_empty() {
                            witness_hex.push(hex::encode(&sig_data.data));
                        }
                        if !sig_data.public_key.is_empty() {
                            witness_hex.push(hex::encode(&sig_data.public_key));
                        }
                    }
                }
                json!({
                    "txid": hex::encode(inp.prev_tx_hash()),
                    "vout": inp.prev_output_index(),
                    "scriptSig": {
                        "hex": hex::encode(inp.script_sig()),
                    },
                    "txinwitness": witness_hex,
                    "sequence": inp.sequence(),
                })
            }
        })
        .collect();

    let vout: Vec<Value> = tx
        .outputs()
        .iter()
        .enumerate()
        .map(|(n, out)| {
            let script = out.script_pubkey();
            let (script_type, address) = if script.first() == Some(&0x6a) {
                ("nulldata", None)
            } else if let Ok(desc) = OutputDescriptor::from_script_pubkey(script) {
                let ty = match desc.version {
                    WitnessVersion::V0MlDsa65 => "p2pq_mldsa65",
                    WitnessVersion::V1MlDsa87 => "p2pq_mldsa87",
                    WitnessVersion::V2SlhDsa256sVault => "p2pq_slhdsa_cold_vault",
                    WitnessVersion::V3RecoveryVault => "p2pq_recovery_vault",
                    WitnessVersion::V4Htlc => "p2pq_sha256_htlc",
                    _ => "p2pq_reserved",
                };
                (ty, desc.to_bech32m(hrp).ok())
            } else {
                ("nonstandard", None)
            };

            let mut spk = json!({
                "hex": hex::encode(script),
                "type": script_type,
            });
            if let Some(addr) = address {
                if let Some(obj) = spk.as_object_mut() {
                    obj.insert("address".to_string(), Value::String(addr));
                }
            }

            json!({
                "value": out.value() as f64 / 100_000_000.0,
                "n": n as u32,
                "scriptPubKey": spk,
            })
        })
        .collect();

    json!({
        "txid": hex::encode(tx.hash()),
        "wtxid": hex::encode(tx.wtxid()),
        "hash": hex::encode(tx.wtxid()),
        "version": tx.version(),
        "size": tx_size,
        "weight": weight,
        "vsize": vsize,
        "locktime": tx.lock_time(),
        "vin": vin,
        "vout": vout,
    })
}

/// Get next block hash
async fn get_next_block_hash(
    block_hash: &[u8; 32],
    storage: Arc<crate::storage::BlockchainDB>
) -> Result<Option<[u8; 32]>, JsonRpcError> {
    // Get current block height
    let current_height = storage.get_block_height(block_hash)
        .map_err(|e| JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Failed to get block height: {}", e),
            data: None,
        })?;

    if let Some(height) = current_height {
        // Try to get the next block
        storage.get_block_hash_by_height(height + 1)
            .map_err(|e| JsonRpcError {
                code: ErrorCode::BlockchainError as i32,
                message: format!("Failed to get next block hash: {}", e),
                data: None,
            })
    } else {
    Ok(None)
    }
}

/// Best-effort total on-disk size (in bytes) of the storage directory tree.
///
/// Walks the database directory recursively and sums regular-file lengths.
/// Any entry that cannot be read (permissions, races with compaction) is
/// skipped rather than failing the RPC, so the returned value is a lower
/// bound rather than an error.
fn directory_size_on_disk(path: &std::path::Path) -> u64 {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return 0,
    };

    if metadata.is_file() {
        return metadata.len();
    }

    if !metadata.is_dir() {
        // Skip symlinks and special files to avoid cycles / double counting.
        return 0;
    }

    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };

    let mut total: u64 = 0;
    for entry in entries.flatten() {
        total = total.saturating_add(directory_size_on_disk(&entry.path()));
    }
    total
}

/// Get environmental metrics
async fn get_environmental_metrics(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    environmental_metrics_json(&node.environmental())
}

/// Build the environmental-metrics JSON payload from real monitor telemetry.
///
/// Mirrors `environmental_info_json`: sourced from the deadlock-free
/// `get_carbon_footprint` path over a 1-hour window so `totalEmissions`,
/// `carbonOffsets` (gross minus net), `netCarbon`, `renewablePercentage`, and
/// `isCarbonNegative` reflect the node's measured resource usage rather than
/// hardcoded zeros. `treasuryBalance` and `greenMiners` have no telemetry
/// source wired into `ApiFacade` yet, so they are reported as JSON `null`
/// (unknown) instead of a fabricated `0`, keeping the endpoint honest for a
/// carbon-negative-branded chain.
fn environmental_metrics_json(
    monitor: &crate::environmental::EnvironmentalMonitor,
) -> Result<Value, JsonRpcError> {
    const PERIOD_SECS: u64 = 3600;

    let carbon = monitor
        .get_carbon_footprint(PERIOD_SECS, true)
        .map_err(|e| JsonRpcError {
            code: ErrorCode::InternalError as i32,
            message: format!("Failed to get environmental metrics: {}", e),
            data: None,
        })?;

    let total_emissions = carbon.total_emissions_g;
    let net_emissions = carbon.net_emissions_g;
    let total_offsets = (total_emissions - net_emissions).max(0.0);

    Ok(json!({
        "totalEmissions": total_emissions,
        "carbonOffsets": total_offsets,
        "netCarbon": net_emissions,
        "renewablePercentage": carbon.renewable_percentage,
        "treasuryBalance": Value::Null,
        "isCarbonNegative": net_emissions < 0.0,
        "greenMiners": Value::Null,
        "lastUpdated": carbon.timestamp,
    }))
}

/// Get environmental information
async fn get_environmental_info(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    environmental_info_json(&node.environmental())
}

/// List verified ADR-0002 green attestations, optionally filtered by Bech32
/// address, hex pubkey hash, or node label (`params[0]`).
async fn get_green_attestations(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let filter = match params {
        Value::Array(ref arr) => arr
            .first()
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
        _ => None,
    };

    let store = node.green_store();
    let attestations = store
        .list_attestations(filter.as_deref())
        .map_err(|e| JsonRpcError {
            code: ErrorCode::InternalError as i32,
            message: format!("Failed to read green attestations: {}", e),
            data: None,
        })?;
    let stats = store.network_stats().map_err(|e| JsonRpcError {
        code: ErrorCode::InternalError as i32,
        message: format!("Failed to read green network stats: {}", e),
        data: None,
    })?;

    Ok(json!({
        "committeeEpoch": stats.committee_epoch,
        "committeeSize": stats.committee_size,
        "committeeThreshold": stats.committee_threshold,
        "totalAttestations": attestations.len(),
        "nullifierCount": stats.nullifier_count,
        "genesisMonetaryPolicy": stats.genesis_monetary_policy,
        "attestations": attestations,
    }))
}

/// Get network-wide ADR-0002 green verification summary.
async fn get_network_green_stats(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let stats = node.green_store().network_stats().map_err(|e| JsonRpcError {
        code: ErrorCode::InternalError as i32,
        message: format!("Failed to read green network stats: {}", e),
        data: None,
    })?;

    serde_json::to_value(stats).map_err(|e| JsonRpcError {
        code: ErrorCode::InternalError as i32,
        message: format!("Failed to serialize green stats: {}", e),
        data: None,
    })
}

/// Submit a cryptographically signed ADR-0002 `GreenAttestation` for ML-DSA-65
/// quorum verification, nullifier deduplication, and persistence.
///
/// Expected params: `[ { "attestation": <GreenAttestation>, "metadata": <AttestationMetadata> } ]`
async fn submit_green_attestation(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    use crate::environmental::green_store::AttestationMetadata;
    use green_verification::attestation::GreenAttestation;

    let payload = match params {
        Value::Array(ref arr) => arr.first().cloned().ok_or_else(|| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Missing attestation submission object in params[0]".to_string(),
            data: None,
        })?,
        Value::Object(_) => params,
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Invalid parameters for submitgreenattestation".to_string(),
                data: None,
            });
        }
    };

    #[derive(serde::Deserialize)]
    struct SubmissionPayload {
        attestation: GreenAttestation,
        metadata: AttestationMetadata,
    }

    let parsed: SubmissionPayload = serde_json::from_value(payload).map_err(|e| JsonRpcError {
        code: ErrorCode::InvalidParams as i32,
        message: format!("Invalid green attestation payload: {}", e),
        data: None,
    })?;

    let current_height = node
        .chain_state()
        .read()
        .map(|c| c.get_height())
        .unwrap_or(0);

    let verified = node
        .green_store()
        .submit_attestation(parsed.attestation, parsed.metadata, current_height)
        .map_err(|e| JsonRpcError {
            code: -32000,
            message: e.to_string(),
            data: None,
        })?;

    serde_json::to_value(verified).map_err(|e| JsonRpcError {
        code: ErrorCode::InternalError as i32,
        message: format!("Failed to serialize verified attestation: {}", e),
        data: None,
    })
}

/// Testnet-only RPC: bootstrap a genuine 5-member ML-DSA-65 (Dilithium3) oracle
/// committee (4-of-5 quorum) and sign + verify real `GreenAttestation` objects
/// bound to the supplied testnet nodes.
///
/// Expected params: `[ [ { "nodeLabel": "...", "gridZone": "NL", "minerAddress": "nova1...", "energyType": "Wind", "mwhMilli": 1000 }, ... ] ]`
#[cfg(feature = "testnet")]
async fn bootstrap_testnet_green_quorum(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    use green_verification::types::EnergyType;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct NodeBootstrapSpec {
        node_label: String,
        grid_zone: String,
        miner_address: String,
        #[serde(default = "default_energy_type")]
        energy_type: String,
        #[serde(default = "default_mwh_milli")]
        mwh_milli: u64,
    }

    fn default_energy_type() -> String {
        "Wind".to_string()
    }
    fn default_mwh_milli() -> u64 {
        1000
    }

    let list_val = match params {
        Value::Array(ref arr) if arr.len() == 1 && arr[0].is_array() => arr[0].clone(),
        Value::Array(_) => params,
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Expected array of node bootstrap specs".to_string(),
                data: None,
            });
        }
    };

    let specs: Vec<NodeBootstrapSpec> =
        serde_json::from_value(list_val).map_err(|e| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: format!("Invalid node bootstrap specs: {}", e),
            data: None,
        })?;

    if specs.is_empty() || specs.len() > 32 {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Provide between 1 and 32 node specs".to_string(),
            data: None,
        });
    }

    let mut prepared = Vec::with_capacity(specs.len());
    for s in specs {
        let energy = match s.energy_type.to_ascii_lowercase().as_str() {
            "solar" => EnergyType::Solar,
            "wind" => EnergyType::Wind,
            "hydro" => EnergyType::Hydro,
            "geothermal" => EnergyType::Geothermal,
            "nuclear" => EnergyType::Nuclear,
            _ => EnergyType::Other,
        };
        prepared.push((s.node_label, s.grid_zone, s.miner_address, energy, s.mwh_milli));
    }

    let current_height = node
        .chain_state()
        .read()
        .map(|c| c.get_height())
        .unwrap_or(0);

    let verified = node
        .green_store()
        .bootstrap_testnet_quorum(&prepared, current_height)
        .map_err(|e| JsonRpcError {
            code: -32000,
            message: e.to_string(),
            data: None,
        })?;

    Ok(json!({
        "bootstrapped": verified.len(),
        "attestations": verified,
    }))
}

#[cfg(not(feature = "testnet"))]
async fn bootstrap_testnet_green_quorum(
    _params: Value,
    _node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    Err(JsonRpcError {
        code: ErrorCode::MethodNotFound as i32,
        message: "bootstraptestnetgreenquorum is only available in testnet mode".to_string(),
        data: None,
    })
}

/// Build the environmental-info JSON payload from real monitor telemetry.
///
/// Reports over a 1-hour window so `carbonIntensity` (g CO2e/kWh),
/// `totalEmissions`/`netEmissions` (grams), `totalOffsets` (grams, the
/// difference between gross and net), `greenMining` (renewable-mining bonus
/// %), and `carbonNegative` all reflect the node's measured resource usage
/// rather than hardcoded zeros. Split out from the async handler so the pure
/// mapping is unit-testable without standing up a full node.
///
/// Deliberately sourced from `get_carbon_footprint` (energy + emissions) rather
/// than `get_environmental_impact`: the latter also invokes
/// `get_resource_utilization`, whose `calculate_network_usage` helper re-locks
/// the monitor's `system` mutex while it is already held and self-deadlocks.
/// The carbon footprint already carries every field this endpoint returns, so
/// this path stays deadlock-free for the API worker thread.
fn environmental_info_json(
    monitor: &crate::environmental::EnvironmentalMonitor,
) -> Result<Value, JsonRpcError> {
    const PERIOD_SECS: u64 = 3600;

    let carbon = monitor
        .get_carbon_footprint(PERIOD_SECS, true)
        .map_err(|e| JsonRpcError {
            code: ErrorCode::InternalError as i32,
            message: format!("Failed to get environmental info: {}", e),
            data: None,
        })?;

    let total_emissions = carbon.total_emissions_g;
    let net_emissions = carbon.net_emissions_g;
    let total_offsets = (total_emissions - net_emissions).max(0.0);

    // Green-mining bonus mirrors EnvironmentalMonitor::calculate_green_mining_bonus:
    // renewable-share thresholds map to a percentage mining incentive.
    let green_mining = if carbon.renewable_percentage >= 75.0 {
        10.0
    } else if carbon.renewable_percentage >= 50.0 {
        5.0
    } else {
        0.0
    };

    Ok(json!({
        "carbonIntensity": carbon.intensity,
        "greenMining": green_mining,
        "carbonNegative": net_emissions < 0.0,
        "totalEmissions": total_emissions,
        "totalOffsets": total_offsets,
        "netEmissions": net_emissions,
    }))
}

/// Get comprehensive network statistics
async fn get_network_stats(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let storage = node.storage();
    let height = storage.get_height().map_err(|e| JsonRpcError {
        code: ErrorCode::BlockchainError as i32,
        message: format!("Failed to get height: {}", e),
        data: None,
    })?;

    let difficulty = if height > 0 {
        if let Ok(Some(hash)) = storage.get_block_hash_by_height(height) {
            if let Ok(Some(block)) = storage.get_block(&hash) {
                calculate_difficulty_from_bits(block.header().bits())
            } else {
                1.0
            }
        } else {
            1.0
        }
    } else {
        1.0
    };

    let network_hashrate = calculate_hashrate(difficulty, 150); // 2.5 minute block time
    let connections = node.network().peer_count().await as u32;
    let mempool_size = node.mempool().size();

    // Source carbon intensity and renewable-mining share from the environmental
    // monitor's measured 1-hour footprint. `None` (rendered as JSON null) when
    // telemetry is unavailable, never a fabricated 0.0. Uses get_carbon_footprint
    // (not get_environmental_impact, which self-deadlocks the monitor mutex).
    let carbon = node
        .environmental()
        .get_carbon_footprint(3600, true)
        .ok()
        .map(|c| (c.intensity, c.renewable_percentage));

    // Read node config once for both the network id and the real quantum-security
    // state, so quantumSecurityLevel reflects actual configuration rather than a
    // hardcoded constant.
    let config_handle = node.config();
    let config = config_handle.read().map_err(|e| JsonRpcError {
        code: ErrorCode::InternalError as i32,
        message: format!("Failed to read config: {}", e),
        data: None,
    })?;
    let network_id = config.network.network_id.clone();
    let enable_quantum_security = config.node.enable_quantum_security;
    drop(config);

    Ok(network_stats_json(
        height,
        network_hashrate,
        difficulty,
        connections,
        mempool_size,
        carbon,
        enable_quantum_security,
        &network_id,
    ))
}

/// Assemble the `getnetworkstats` JSON payload from already-resolved inputs.
///
/// Split out from the async handler so the honest field mapping is unit-testable
/// without standing up a node. Truthfulness guarantees enforced here:
/// - `mempoolSize` is the current mempool size, accurately labelled (the old
///   payload mislabelled this as `transactions24h`).
/// - `carbonIntensity` / `greenMiningPercentage` are the monitor's measured
///   values, or JSON `null` when telemetry is unavailable — never a fabricated
///   `0.0`.
/// - `quantumSecurityLevel` reflects the real `enable_quantum_security` config
///   flag instead of a hardcoded constant.
#[allow(clippy::too_many_arguments)]
fn network_stats_json(
    height: u64,
    network_hashrate: u64,
    difficulty: f64,
    connections: u32,
    mempool_size: usize,
    carbon: Option<(f64, f64)>,
    enable_quantum_security: bool,
    network_id: &str,
) -> Value {
    let (carbon_intensity, green_mining_percentage) = match carbon {
        Some((intensity, renewable)) => (json!(intensity), json!(renewable)),
        None => (Value::Null, Value::Null),
    };
    let quantum_security_level = if enable_quantum_security {
        "HIGH"
    } else {
        "NONE"
    };

    json!({
        "blockHeight": height,
        "hashrate": network_hashrate.to_string(),
        "difficulty": difficulty.to_string(),
        "nodes": connections,
        "mempoolSize": mempool_size,
        "carbonIntensity": carbon_intensity,
        "greenMiningPercentage": green_mining_percentage,
        "quantumSecurityLevel": quantum_security_level,
        "networkId": network_id,
    })
}

// ============================================================================
// WALLET RPC METHODS
// ============================================================================

/// Get new quantum-resistant address
async fn get_new_address(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse optional label parameter
    let label = match params {
        Value::Array(arr) if !arr.is_empty() => {
            match &arr[0] {
                Value::String(s) => Some(s.clone()),
                _ => None,
            }
        }
        _ => None,
    };
    
    // Get wallet manager
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.read()
        .map_err(|_| JsonRpcError {
            code: -13,
            message: "Wallet lock poisoned".to_string(),
            data: None,
        })?;
    
    // Generate new address with network-accurate Bech32m HRP (`nova1` / `tnova1` / `rnova1`)
    let hrp = network_hrp(&node);
    let address = wallet.generate_new_address_for_hrp(label, hrp)
        .map_err(|e| JsonRpcError {
            code: match e {
                crate::wallet_manager::WalletManagerError::WalletLocked => -13,
                _ => -1,
            },
            message: format!("Failed to generate address: {}", e),
            data: None,
        })?;
    
    Ok(Value::String(address))
}

/// Require the embedded wallet manager, returning a structured RPC error on walletless nodes.
fn require_wallet_manager(
    node: &ApiFacade,
) -> Result<Arc<std::sync::RwLock<crate::wallet_manager::WalletManager>>, JsonRpcError> {
    node.wallet_manager().ok_or_else(|| JsonRpcError {
        code: -13,
        message: "Wallet is not enabled on this node (set SUPERNOVA_WALLET_PASSPHRASE to enable)"
            .to_string(),
        data: None,
    })
}

/// Get wallet balance
async fn get_balance(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse parameters
    let (minconf, _include_watchonly) = match params {
        Value::Array(arr) => {
            let minconf = arr.get(0).and_then(|v| v.as_u64()).unwrap_or(1);
            let watchonly = arr.get(1).and_then(|v| v.as_bool()).unwrap_or(false);
            (minconf, watchonly)
        }
        _ => (1, false),
    };
    
    // Get wallet manager
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.read()
        .map_err(|_| JsonRpcError {
            code: -13,
            message: "Wallet lock poisoned".to_string(),
            data: None,
        })?;
    
    // Get actual balance from UTXO index
    let balance_attonovas = wallet.get_balance(minconf)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to get balance: {}", e),
            data: None,
        })?;
    
    let balance_nova = balance_attonovas as f64 / 100_000_000.0;
    
    Ok(json!(balance_nova))
}

/// List unspent transaction outputs
async fn list_unspent(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse parameters
    let (minconf, maxconf, addresses) = match params {
        Value::Array(arr) => {
            let minconf = arr.get(0).and_then(|v| v.as_u64()).unwrap_or(1);
            let maxconf = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(9999999);
            let addresses: Vec<String> = arr.get(2)
                .and_then(|v| v.as_array())
                .map(|a| a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect())
                .unwrap_or_default();
            (minconf, maxconf, addresses)
        }
        _ => (1, 9999999, vec![]),
    };
    
    // Get wallet manager
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.read()
        .map_err(|_| JsonRpcError {
            code: -13,
            message: "Wallet lock poisoned".to_string(),
            data: None,
        })?;
    
    // Get UTXOs from wallet
    let filter_addresses = if addresses.is_empty() { None } else { Some(addresses) };
    let utxos = wallet.list_unspent(minconf, maxconf, filter_addresses)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to list unspent: {}", e),
            data: None,
        })?;
    
    // Format UTXOs as JSON
    let utxos_json: Vec<Value> = utxos.iter().map(|utxo| {
        json!({
            "txid": hex::encode(&utxo.txid),
            "vout": utxo.vout,
            "address": &utxo.address,
            "scriptPubKey": hex::encode(&utxo.script_pubkey),
            "amount": utxo.value as f64 / 100_000_000.0,
            "confirmations": utxo.confirmations,
            "spendable": utxo.spendable,
            "solvable": utxo.solvable,
            "label": utxo.label.as_ref().unwrap_or(&String::new()),
        })
    }).collect();
    
    Ok(Value::Array(utxos_json))
}

/// Send SNV to an address
async fn send_to_address(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse parameters: address, amount, optional comment
    let (address_str, amount_nova, comment) = match params {
        Value::Array(ref arr) => {
            let address = arr.get(0)
                .and_then(|v| v.as_str())
                .map(String::from)
                .ok_or_else(|| JsonRpcError {
        code: ErrorCode::InvalidParams as i32,
                    message: "Missing address parameter".to_string(),
        data: None,
    })?;

            let amount = arr.get(1)
                .and_then(|v| v.as_f64())
                .ok_or_else(|| JsonRpcError {
        code: ErrorCode::InvalidParams as i32,
                    message: "Missing or invalid amount parameter".to_string(),
        data: None,
    })?;

            let comment = arr.get(2).and_then(|v| v.as_str()).map(String::from);
            
            (address, amount, comment)
        }
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Invalid parameters for sendtoaddress".to_string(),
                data: None,
            });
        }
    };
    
    let txid = send_to_address_internal(&address_str, amount_nova, comment, &node)?;
    Ok(Value::String(txid))
}

/// Shared wallet transaction builder & broadcaster for `sendtoaddress` and `requestfaucet`.
fn send_to_address_internal(
    address_str: &str,
    amount_nova: f64,
    comment: Option<String>,
    node: &web::Data<Arc<ApiFacade>>,
) -> Result<String, JsonRpcError> {
    // Validate address format
    use wallet::quantum_wallet::Address;
    let recipient_address = Address::from_str(address_str)
        .map_err(|e| JsonRpcError {
            code: -5, // Invalid address
            message: format!("Invalid address: {}", e),
            data: None,
        })?;

    // Validate finite positive amount within the 42,000,000 SNV hard supply cap (W3-07)
    if !amount_nova.is_finite() || amount_nova <= 0.0 || amount_nova > 42_000_000.0 {
        return Err(JsonRpcError {
            code: -3, // Invalid amount
            message: "Amount must be a finite positive value within the 42,000,000 SNV cap".to_string(),
            data: None,
        });
    }

    let amount_attonovas = (amount_nova * 100_000_000.0).round() as u64;
    if amount_attonovas == 0 {
        return Err(JsonRpcError {
            code: -3,
            message: "Amount is below minimum 1 attonova precision".to_string(),
            data: None,
        });
    }

    // Acquire write lock across coin selection -> broadcast to serialize concurrent
    // sends and prevent double-spending identical UTXOs (W3-01).
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.write()
        .map_err(|_| JsonRpcError {
            code: -13,
            message: "Wallet lock poisoned".to_string(),
            data: None,
        })?;

    // Check balance
    let balance = wallet.get_balance(1)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to check balance: {}", e),
            data: None,
        })?;

    // Estimate fee using SegWit vbytes for default ML-DSA-87 (1 input, 2 outputs)
    use wallet::quantum_wallet::{KeyScheme, TransactionBuilder};
    let estimated_fee = TransactionBuilder::estimate_transaction_vbytes_for_scheme(
        1,
        2,
        KeyScheme::default(),
    ) as u64
        * 1000; // 1000 attonovas/vbyte

    let total_needed = amount_attonovas.checked_add(estimated_fee)
        .ok_or_else(|| JsonRpcError {
            code: -3,
            message: "Amount overflow".to_string(),
            data: None,
        })?;

    if balance < total_needed {
        return Err(JsonRpcError {
            code: -6, // Insufficient funds
            message: format!(
                "Insufficient funds: need {} SNV (amount + fee), have {} SNV",
                total_needed as f64 / 100_000_000.0,
                balance as f64 / 100_000_000.0
            ),
            data: None,
        });
    }

    // Get available UTXOs
    let utxos = wallet.list_unspent(1, 9999999, None)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to get UTXOs: {}", e),
            data: None,
        })?;

    if utxos.is_empty() {
        return Err(JsonRpcError {
            code: -6,
            message: "No spendable UTXOs available".to_string(),
            data: None,
        });
    }

    // Build transaction
    use wallet::quantum_wallet::BuilderConfig;
    let builder_config = BuilderConfig {
        fee_rate: 1000, // 1000 attonovas per byte
        ..Default::default()
    };

    let network = node
        .chain_state()
        .read()
        .map_err(|_| JsonRpcError {
            code: ErrorCode::InternalError as i32,
            message: "Chain state lock unavailable".to_string(),
            data: None,
        })?
        .chain_params()
        .network;
    let mut builder = TransactionBuilder::new(wallet.keystore(), network, builder_config);

    // Add output to recipient
    builder.add_output(recipient_address, amount_attonovas)
        .map_err(|e| JsonRpcError {
            code: -3,
            message: format!("Failed to add output: {}", e),
            data: None,
        })?;

    // Select coins
    builder.select_coins(&utxos)
        .map_err(|e| JsonRpcError {
            code: -6,
            message: format!("Coin selection failed: {}", e),
            data: None,
        })?;

    // Generate change address, now that nothing but signing can fail
    let change_address = wallet
        .generate_new_address_for_hrp(Some("change".to_string()), network_hrp(node))
        .map_err(|e| JsonRpcError {
            code: -13,
            message: format!("Failed to generate change address: {}", e),
            data: None,
        })?;

    let change_addr = Address::from_str(&change_address)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Invalid change address: {}", e),
            data: None,
        })?;

    builder.set_change_address(change_addr);

    // Build and sign transaction
    let transaction = builder.build_and_sign()
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to build transaction: {}", e),
            data: None,
        })?;

    // Submit to mempool and broadcast
    let txid = wallet.submit_transaction_to_mempool(transaction)
        .map_err(|e| JsonRpcError {
            code: match e {
                crate::wallet_manager::WalletManagerError::TransactionError(_) => -25,
                _ => -1,
            },
            message: format!("Failed to submit transaction: {}", e),
            data: None,
        })?;

    tracing::info!(
        "Sent transaction {} ({} SNV to {}){}",
        hex::encode(&txid[..8]),
        amount_nova,
        address_str,
        comment.as_ref().map(|c| format!(" - {}", c)).unwrap_or_default()
    );

    Ok(hex::encode(txid))
}

/// Derive canonical Bech32m HRP (`nova`, `tnova`, `rnova`) from the node's configured chain ID.
pub(crate) fn network_hrp(node: &Arc<ApiFacade>) -> &'static str {
    let chain_id = node
        .config()
        .read()
        .map(|c| c.node.chain_id.clone())
        .unwrap_or_default();
    match chain_id.as_str() {
        "mainnet" | "supernova-mainnet" => "nova",
        "regtest" | "supernova-regtest" | "devnet" | "supernova-devnet" => "rnova",
        _ => "tnova",
    }
}

/// Create a `v2` NIST FIPS 205 SLH-DSA-SHAKE-256s Cold Vault address.
async fn create_cold_vault(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let label = match params {
        Value::Array(ref arr) => arr.first().and_then(|v| v.as_str()).map(String::from),
        Value::Object(ref obj) => obj.get("label").and_then(|v| v.as_str()).map(String::from),
        _ => None,
    };

    let hrp = network_hrp(&node);
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.read().map_err(|_| JsonRpcError {
        code: -13,
        message: "Wallet lock poisoned".to_string(),
        data: None,
    })?;
    let (address, script_pubkey, pubkey_hash) = wallet
        .create_cold_vault(label, hrp)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to create v2 cold vault: {}", e),
            data: None,
        })?;

    Ok(json!({
        "address": address,
        "witness_version": 2,
        "scheme": "SLH-DSA-SHAKE-256s",
        "script_pubkey": script_pubkey,
        "pubkey_hash": pubkey_hash,
    }))
}

/// Timelock of a new vault: the default if none is given, but never in place of a bad one.
fn vault_delay(given: Option<&Value>) -> Result<u32, JsonRpcError> {
    match given {
        None | Some(Value::Null) => Ok(576),
        Some(value) => value
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v >= 1)
            .ok_or_else(|| JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: format!("delay_blocks must be a whole number from 1 to {}", u32::MAX),
                data: None,
            }),
    }
}

/// Create a `v3` Timelocked Recovery Vault (`ML-DSA-87` hot key + 0-delay `SLH-DSA-256s` recovery key).
async fn create_recovery_vault(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let (delay_blocks, label) = match params {
        Value::Array(ref arr) => {
            let delay = vault_delay(arr.first())?;
            let lbl = arr.get(1).and_then(|v| v.as_str()).map(String::from);
            (delay, lbl)
        }
        Value::Object(ref obj) => {
            let delay = vault_delay(obj.get("delay_blocks"))?;
            let lbl = obj.get("label").and_then(|v| v.as_str()).map(String::from);
            (delay, lbl)
        }
        _ => (576, None),
    };

    let hrp = network_hrp(&node);
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.read().map_err(|_| JsonRpcError {
        code: -13,
        message: "Wallet lock poisoned".to_string(),
        data: None,
    })?;
    let (vault_address, script_pubkey, hot_address, recovery_address) = wallet
        .create_recovery_vault(delay_blocks, label, hrp)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to create v3 recovery vault: {}", e),
            data: None,
        })?;

    Ok(json!({
        "vault_address": vault_address,
        "witness_version": 3,
        "delay_blocks": delay_blocks,
        "script_pubkey": script_pubkey,
        "hot_address": hot_address,
        "recovery_address": recovery_address,
    }))
}

/// Query live unspent UTXOs for one or more Supernova Bech32m addresses (v0-v3) directly
/// from the node's authoritative UTXO set. Works on walletless seed/RPC nodes too.
async fn get_address_utxos(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let raw_addresses: Vec<String> = match params {
        Value::Array(ref arr) => {
            if let Some(Value::Array(inner)) = arr.first() {
                inner
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect()
            }
        }
        Value::Object(ref obj) => {
            if let Some(Value::Array(inner)) = obj.get("addresses") {
                inner
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect()
            } else if let Some(addr) = obj.get("address").and_then(|v| v.as_str()) {
                vec![addr.trim().to_string()]
            } else {
                Vec::new()
            }
        }
        Value::String(ref s) if !s.trim().is_empty() => vec![s.trim().to_string()],
        _ => Vec::new(),
    };

    if raw_addresses.is_empty() || raw_addresses.len() > 256 {
        return Err(JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Provide between 1 and 256 Bech32m addresses".to_string(),
            data: None,
        });
    }

    let mut script_to_addr: std::collections::HashMap<Vec<u8>, String> =
        std::collections::HashMap::new();
    let mut target_scripts: Vec<Vec<u8>> = Vec::new();
    for addr_str in &raw_addresses {
        if let Ok((_hrp, desc)) =
            supernova_core::types::witness_program::OutputDescriptor::from_bech32m(addr_str)
        {
            let spk = desc.to_script_pubkey();
            script_to_addr.insert(spk.clone(), addr_str.clone());
            target_scripts.push(spk);
            if desc.program.len() == 32 {
                script_to_addr.insert(desc.program.clone(), addr_str.clone());
                target_scripts.push(desc.program);
            }
        } else if let Ok(addr) = wallet::quantum_wallet::Address::from_str(addr_str) {
            let spk = addr.to_script_pubkey();
            script_to_addr.insert(spk.clone(), addr_str.clone());
            target_scripts.push(spk);
            let h_vec = addr.pubkey_hash().to_vec();
            script_to_addr.insert(h_vec.clone(), addr_str.clone());
            target_scripts.push(h_vec);
        } else {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: format!("Invalid Supernova Bech32m address: {}", addr_str),
                data: None,
            });
        }
    }

    let storage = node.storage();
    let tip_height = storage.get_height().unwrap_or(0);
    let matches = storage
        .find_utxos_by_scripts(&target_scripts)
        .map_err(|e| JsonRpcError {
            code: ErrorCode::BlockchainError as i32,
            message: format!("Failed to scan UTXO set: {}", e),
            data: None,
        })?;

    let mut out = Vec::with_capacity(matches.len());
    for (txid, vout, output, confirm_height) in matches {
        let spk = output.script_pubkey().to_vec();
        let address = script_to_addr.get(&spk).cloned().unwrap_or_default();
        let confirmations = if confirm_height > 0 && tip_height >= confirm_height {
            tip_height.saturating_sub(confirm_height).saturating_add(1)
        } else if tip_height > 0 {
            1
        } else {
            0
        };
        out.push(json!({
            "address": address,
            "txid": hex::encode(txid),
            "vout": vout,
            "value": output.value(),
            "height": confirm_height,
            "confirmations": confirmations,
            "script_pubkey": hex::encode(&spk),
        }));
    }

    Ok(json!(out))
}

/// Decode any Supernova Bech32m address or hex `script_pubkey` (`v0`–`v3` and reserved soft-forks).
async fn decode_output_descriptor(
    params: Value,
    _node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    use supernova_core::types::witness_program::{OutputDescriptor, WitnessVersion};

    let target = match params {
        Value::Array(ref arr) => arr
            .first()
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
        Value::Object(ref obj) => obj
            .get("target")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
        _ => None,
    }
    .ok_or_else(|| JsonRpcError {
        code: ErrorCode::InvalidParams as i32,
        message: "Missing target Bech32m address or hex script_pubkey".to_string(),
        data: None,
    })?;

    let (hrp, desc) = if let Ok((h, d)) = OutputDescriptor::from_bech32m(&target) {
        (Some(h), d)
    } else {
        let raw = hex::decode(target.trim_start_matches("0x")).map_err(|_| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: "Target is neither a valid Bech32m address nor hex script_pubkey".to_string(),
            data: None,
        })?;
        let d = OutputDescriptor::from_script_pubkey(&raw).map_err(|e| JsonRpcError {
            code: ErrorCode::InvalidParams as i32,
            message: format!("Invalid OutputDescriptor: {}", e),
            data: None,
        })?;
        (None, d)
    };

    let detail = match desc.version {
        WitnessVersion::V0MlDsa65 => json!({
            "tier": "v0_mldsa65",
            "pubkey_hash": hex::encode(&desc.program),
        }),
        WitnessVersion::V1MlDsa87 => json!({
            "tier": "v1_mldsa87_default",
            "pubkey_hash": hex::encode(&desc.program),
        }),
        WitnessVersion::V2SlhDsa256sVault => json!({
            "tier": "v2_slhdsa256s_cold_vault",
            "pubkey_hash": hex::encode(&desc.program),
        }),
        WitnessVersion::V3RecoveryVault => {
            let delay_blocks = desc
                .program
                .get(..4)
                .and_then(|b| <[u8; 4]>::try_from(b).ok())
                .map(u32::from_le_bytes);
            let vault_commitment = desc.program.get(4..36).map(hex::encode);
            json!({
                "tier": "v3_timelocked_recovery_vault",
                "delay_blocks": delay_blocks,
                "vault_commitment": vault_commitment,
            })
        }
        WitnessVersion::V4Htlc => {
            let refund_delay_blocks = desc.htlc_refund_delay_blocks();
            let htlc_commitment = desc.htlc_commitment_bytes().map(hex::encode);
            json!({
                "tier": "v4_sha256_htlc",
                "refund_delay_blocks": refund_delay_blocks,
                "htlc_commitment": htlc_commitment,
            })
        }
        WitnessVersion::ReservedSoftFork(version) => json!({
            "tier": "reserved_soft_fork",
            "version": version,
            "program_hex": hex::encode(&desc.program),
            "reserved_soft_fork": true,
        }),
    };

    Ok(json!({
        "witness_version": desc.version.to_byte(),
        "hrp": hrp,
        "script_pubkey": hex::encode(desc.to_script_pubkey()),
        "descriptor": detail,
    }))
}

/// Rescan the entire canonical blockchain for wallet UTXOs and return updated balance.
async fn rescan_wallet(
    _params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.write().map_err(|_| JsonRpcError {
        code: -13,
        message: "Wallet lock poisoned".to_string(),
        data: None,
    })?;
    wallet.sync_with_blockchain().map_err(|e| JsonRpcError {
        code: -1,
        message: format!("Wallet rescan failed: {}", e),
        data: None,
    })?;
    let balance_atomic = wallet.get_balance(1).unwrap_or(0);
    let utxo_count = wallet.list_unspent(0, u64::MAX, None).map(|u| u.len()).unwrap_or(0);
    Ok(json!({
        "rescanned": true,
        "balance_snv": balance_atomic as f64 / 100_000_000.0,
        "utxo_count": utxo_count,
    }))
}

/// Request testnet tokens from the node faucet (real on-chain UTXO broadcast).
#[cfg(feature = "testnet")]
async fn request_faucet(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    let address_str = match params {
        Value::Array(ref arr) => arr
            .first()
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Missing recipient address parameter".to_string(),
                data: None,
            })?,
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Invalid parameters for requestfaucet".to_string(),
                data: None,
            });
        }
    };

    // Validate Bech32 post-quantum address up front
    use wallet::quantum_wallet::{Address, KeyScheme, TransactionBuilder};
    let _parsed = Address::from_str(&address_str).map_err(|e| JsonRpcError {
        code: -5,
        message: format!("Invalid recipient address: {}", e),
        data: None,
    })?;

    // Verify faucet is configured and enabled on this node
    let faucet = node
        .get_faucet()
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to access faucet: {}", e),
            data: None,
        })?
        .ok_or_else(|| JsonRpcError {
            code: -32000,
            message: "Testnet faucet is not enabled on this node".to_string(),
            data: None,
        })?;

    let status = faucet.get_faucet_status().await.map_err(|e| JsonRpcError {
        code: -32000,
        message: format!("Testnet faucet is not active: {}", e),
        data: None,
    })?;

    if !status.is_active {
        return Err(JsonRpcError {
            code: -32000,
            message: "Testnet faucet is disabled".to_string(),
            data: None,
        });
    }

    let amount_attonovas = status.distribution_amount;
    let amount_nova = amount_attonovas as f64 / 100_000_000.0;

    // Pre-check wallet liquidity before consuming the requester's cooldown slot
    let estimated_fee = TransactionBuilder::estimate_transaction_vbytes_for_scheme(
        1,
        2,
        KeyScheme::default(),
    ) as u64
        * 1000;
    let total_needed = amount_attonovas.saturating_add(estimated_fee);
    {
        let wallet_manager = require_wallet_manager(&node)?;
        let wallet = wallet_manager.read().map_err(|_| JsonRpcError {
            code: -13,
            message: "Wallet lock poisoned".to_string(),
            data: None,
        })?;
        let balance = wallet.get_balance(1).map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to check faucet wallet balance: {}", e),
            data: None,
        })?;
        if balance < total_needed {
            return Err(JsonRpcError {
                code: -6,
                message: format!(
                    "Faucet wallet has insufficient mature balance ({} SNV available, {} SNV needed)",
                    balance as f64 / 100_000_000.0,
                    total_needed as f64 / 100_000_000.0
                ),
                data: None,
            });
        }
    }

    // Enforce faucet cooldown / rate-limit rules
    faucet
        .request_faucet_coins(&address_str)
        .await
        .map_err(|e| JsonRpcError {
            code: -32000,
            message: e.to_string(),
            data: None,
        })?;

    // Broadcast real ML-DSA signed transaction to mempool & P2P network
    let txid = send_to_address_internal(
        &address_str,
        amount_nova,
        Some("testnet faucet".to_string()),
        &node,
    )?;

    Ok(json!({
        "txid": txid,
        "amount": amount_nova,
        "recipient": address_str,
    }))
}

/// Request faucet (disabled on mainnet builds)
#[cfg(not(feature = "testnet"))]
async fn request_faucet(
    _params: Value,
    _node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    Err(JsonRpcError {
        code: ErrorCode::MethodNotFound as i32,
        message: "requestfaucet is only available in testnet mode".to_string(),
        data: None,
    })
}

/// Add test UTXO (testnet only)
#[cfg(feature = "testnet")]
async fn add_test_utxo(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse parameters: address, amount
    let (address_str, amount_nova) = match params {
        Value::Array(ref arr) => {
            let address = arr.get(0)
                .and_then(|v| v.as_str())
                .map(String::from)
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Missing address parameter".to_string(),
                    data: None,
                })?;
            
            let amount = arr.get(1)
                .and_then(|v| v.as_f64())
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Missing or invalid amount parameter".to_string(),
                    data: None,
                })?;
            
            (address, amount)
        }
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Invalid parameters".to_string(),
                data: None,
            });
        }
    };
    
    // Convert to attonovas
    let amount_attonovas = (amount_nova * 100_000_000.0) as u64;
    
    // Generate fake txid
    let mut fake_txid = [0u8; 32];
    use rand::RngCore;
    rand::thread_rng().fill_bytes(&mut fake_txid);
    
    // Get wallet manager
    let wallet_manager = require_wallet_manager(&node)?;
    let wallet = wallet_manager.read()
        .map_err(|_| JsonRpcError {
            code: -13,
            message: "Wallet lock poisoned".to_string(),
            data: None,
        })?;
    
    // Add test UTXO
    wallet.add_test_utxo(&address_str, amount_attonovas, fake_txid, 0)
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to add test UTXO: {}", e),
            data: None,
        })?;
    
    Ok(json!({
        "address": address_str,
        "amount": amount_nova,
        "txid": hex::encode(fake_txid),
        "vout": 0,
    }))
}

#[cfg(not(feature = "testnet"))]
async fn add_test_utxo(
    _params: Value,
    _node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    Err(JsonRpcError {
        code: ErrorCode::MethodNotFound as i32,
        message: "Method only available in testnet mode".to_string(),
        data: None,
    })
}

/// Add a peer node manually for P2P network management
async fn add_node(
    params: Value,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<Value, JsonRpcError> {
    // Parse multiaddr from params
    let multiaddr_str = match params {
        Value::Array(ref arr) if !arr.is_empty() => {
            arr.get(0)
                .and_then(|v| v.as_str())
                .ok_or_else(|| JsonRpcError {
                    code: ErrorCode::InvalidParams as i32,
                    message: "Multiaddr string required".to_string(),
                    data: None,
                })?
        }
        Value::String(ref s) => s.as_str(),
        _ => {
            return Err(JsonRpcError {
                code: ErrorCode::InvalidParams as i32,
                message: "Invalid parameters for addnode".to_string(),
                data: None,
            });
        }
    };

    tracing::info!("Adding peer node via RPC: {}", multiaddr_str);
    
    // Use network proxy to broadcast connection command
    node.network().dial_peer_str(multiaddr_str).await
        .map_err(|e| JsonRpcError {
            code: -1,
            message: format!("Failed to dial peer: {}", e),
            data: None,
        })?;
    
    Ok(json!({
        "success": true,
        "message": format!("Dialing peer: {}", multiaddr_str)
    }))
}

#[cfg(test)]
mod send_raw_transaction_tests {
    use super::*;
    use crate::config::NodeConfig;
    use crate::node::Node;

    async fn create_test_facade() -> web::Data<Arc<ApiFacade>> {
        let mut config = NodeConfig::default();
        // NodeConfig::default()'s network settings are internally
        // inconsistent (max_inbound_connections > max_peers), which trips
        // NodeConfig::validate() during Node::new(). This is pre-existing,
        // unrelated to this handler; normalize it here so this test
        // exercises send_raw_transaction rather than an unrelated default
        // config bug.
        config.network.max_peers = config
            .network
            .max_peers
            .max(config.network.max_inbound_connections)
            .max(config.network.max_outbound_connections);
        // NodeConfig::default() points storage at the fixed relative path
        // "./data", which causes sled lock contention when multiple tests
        // in this module run concurrently. Give each test its own on-disk
        // temp directory instead.
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        config.storage.db_path = temp_dir.path().join("data");
        let node = Node::new(config)
            .await
            .expect("Failed to create test node");
        // Keep the temp dir alive for the lifetime of the node/facade by
        // leaking it; test processes are short-lived so this is fine.
        std::mem::forget(temp_dir);
        let facade = ApiFacade::new(&node).expect("Failed to create ApiFacade");
        web::Data::new(Arc::new(facade))
    }

    // All assertions share a single node/facade. `create_test_facade` starts a
    // real `Node`, which binds a fixed P2P TCP port; running several such tests
    // in parallel (or leaving leaked nodes holding the port) would collide on
    // that port. Exercising every case against one facade keeps full coverage
    // of `send_raw_transaction` while binding the port exactly once.
    #[tokio::test]
    async fn send_raw_transaction_behaviour() {
        let facade = create_test_facade().await;

        // Garbage hex decodes fine as bytes but fails transaction
        // deserialization; either way the handler must no longer return
        // the old placeholder MethodNotFound error.
        let params = json!(["deadbeef"]);
        let result = send_raw_transaction(params, facade.clone()).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_ne!(
            err.code,
            ErrorCode::MethodNotFound as i32,
            "send_raw_transaction must be implemented, not a MethodNotFound stub"
        );
        assert_eq!(err.code, ErrorCode::InvalidParams as i32);

        // Non-hex input is rejected at the hex-decode stage.
        let params = json!(["not-valid-hex!!"]);
        let result = send_raw_transaction(params, facade.clone()).await;
        let err = result.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams as i32);
        assert!(err.message.to_lowercase().contains("hex"));

        // Missing params are rejected before any decoding.
        let result = send_raw_transaction(Value::Null, facade).await;
        let err = result.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams as i32);
    }
}

/// Block-submission regressions shared by JSON-RPC `submitblock` and REST
/// `POST /api/v1/mining/submit`.
#[cfg(test)]
mod submit_block_security_tests {
    use super::*;
    use crate::api::routes::mining::submit_block as rest_submit_block;
    use crate::api::types::SubmitBlockRequest;
    use crate::config::NodeConfig;
    use crate::node::Node;
    use supernova_core::types::block::{Block, BlockHeader};
    use supernova_core::types::transaction::{Transaction, TransactionInput, TransactionOutput};

    async fn regtest_facade() -> web::Data<Arc<ApiFacade>> {
        let node = regtest_node().await;
        web::Data::new(Arc::new(ApiFacade::new(&node).expect("facade")))
    }

    async fn regtest_node() -> Node {
        let mut config = NodeConfig::default();
        config.node.chain_id = "regtest".to_string();
        // Config validation rejects port 0, so reserve a free loopback port instead;
        // this keeps parallel tests from colliding on the default P2P port.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        config.network.listen_addr = format!("/ip4/127.0.0.1/tcp/{port}");
        config.network.enable_mdns = false;
        config.network.max_peers = config
            .network
            .max_peers
            .max(config.network.max_inbound_connections)
            .max(config.network.max_outbound_connections);
        let temp_dir = tempfile::tempdir().expect("temp dir");
        config.storage.db_path = temp_dir.path().join("data");
        let node = Node::new(config).await.expect("regtest node");
        std::mem::forget(temp_dir);
        node
    }

    /// Mine a coinbase-only block on the facade's current tip. `tag` makes the
    /// coinbase (and therefore the block hash) unique.
    fn mine_on_tip(facade: &ApiFacade, tag: u64) -> Block {
        let chain_arc = facade.chain_state();
        let chain = chain_arc.read().expect("chain lock");
        let parent = chain
            .get_block(&chain.get_best_block_hash())
            .expect("tip block");
        let next_height = chain.get_height() + 1;
        let mut cb_script = supernova_core::types::coinbase::encode_height(next_height);
        cb_script.extend_from_slice(&tag.to_le_bytes());
        let coinbase = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(cb_script)],
            vec![TransactionOutput::new(
                supernova_core::types::block_subsidy(next_height),
                vec![0x11; 34],
            )],
            0,
        );
        let mut block = Block::new(
            BlockHeader::new(
                1,
                parent.hash(),
                [0u8; 32],
                parent.timestamp() + 30,
                chain.get_difficulty_target(),
                0,
            ),
            vec![coinbase],
        );
        block.set_height(chain.get_height() + 1);
        block.header.merkle_root = block.calculate_merkle_root();
        while !block.header.meets_target() {
            block.header.nonce += 1;
        }
        block
    }

    fn block_hex(block: &Block) -> String {
        hex::encode(bincode::serialize(block).expect("serialize block"))
    }

    /// Resubmitting a block the node already has must never count against it.
    #[actix_web::test]
    async fn resubmitting_genesis_does_not_block_the_chain() {
        let facade = regtest_facade().await;
        let genesis = {
            let chain = facade.chain_state();
            let chain = chain.read().expect("chain lock");
            chain.get_block(&chain.get_best_block_hash()).expect("genesis")
        };
        for _ in 0..4 {
            let _ = submit_block(json!([block_hex(&genesis)]), facade.clone()).await;
        }
        let block = mine_on_tip(&facade, 5);
        submit_block(json!([block_hex(&block)]), facade.clone()).await.expect("submit");
        assert_eq!(facade.storage().get_height().expect("height"), 1);
    }

    /// A chain backup is something operators share; it must not carry their keys.
    #[actix_web::test]
    async fn backup_holds_keys_only_on_request() {
        let facade = regtest_facade().await;
        let dir = tempfile::tempdir().expect("temp dir");
        facade.config().write().expect("config").backup.backup_dir = dir.path().join("backups");
        let files = |root: String| {
            let mut found = Vec::new();
            let mut pending = vec![std::path::PathBuf::from(root)];
            while let Some(dir) = pending.pop() {
                for entry in std::fs::read_dir(dir).expect("read dir") {
                    let entry = entry.expect("entry");
                    found.push(entry.file_name().to_string_lossy().into_owned());
                    if entry.file_type().expect("type").is_dir() {
                        pending.push(entry.path());
                    }
                }
            }
            found
        };
        std::fs::write(facade.storage().path().join("peer_id.key"), b"secret").expect("key");
        std::fs::write(facade.storage().path().join("pq_peer_id.key"), [0x55u8; 32]).expect("pq key");
        let chain_only = facade.create_backup(None, false, false).await.expect("backup");
        let chain_only = files(chain_only.file_path);
        assert!(
            !chain_only
                .iter()
                .any(|f| f == "wallet" || f == "peer_id.key" || f == "pq_peer_id.key"),
            "{chain_only:?}"
        );
        let full = files(facade.create_backup(None, true, false).await.expect("backup").file_path);
        assert!(
            full.iter().any(|f| f == "wallet")
                && full.iter().any(|f| f == "peer_id.key")
                && full.iter().any(|f| f == "pq_peer_id.key")
        );
    }

    /// Settings that decide which chain, which files and which keys the node uses can only
    /// change with a restart.
    #[actix_web::test]
    async fn api_cannot_change_identity_or_paths() {
        let facade = regtest_facade().await;
        let current = facade.get_config().expect("config");
        facade.update_config(current.clone()).expect("unchanged config");
        for (section, field, value) in [
            ("node", "chain_id", json!("supernova-mainnet")),
            ("storage", "db_path", json!("/tmp/supernova-elsewhere")),
            ("backup", "backup_dir", json!("/tmp/supernova-elsewhere")),
            ("api", "enable_auth", json!(false)),
            ("checkpoint", "data_dir", json!("/tmp/supernova-elsewhere")),
            ("network", "key_path", json!("/tmp/supernova-elsewhere")),
        ] {
            let mut changed = current.clone();
            assert!(changed[section].get(field).is_some(), "no setting {section}.{field}");
            changed[section][field] = value;
            assert!(facade.update_config(changed).is_err(), "{section}.{field} was changed");
        }
    }

    /// `Node` offers the same functions as the facade. They used to be separate copies, of
    /// which only the facade's checked anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn node_and_facade_apply_the_same_checks() {
        let node = regtest_node().await;
        let backups = tempfile::tempdir().expect("temp dir");
        {
            let config = node.config();
            let mut config = config.write().expect("config");
            config.backup.backup_dir = backups.path().to_path_buf();
            config.api.api_keys = Some(vec!["k".repeat(40)]);
        }
        let current = node.get_config().expect("config");
        let mut changed = current.clone();
        changed["node"]["chain_id"] = json!("supernova-mainnet");
        assert!(node.update_config(changed).is_err(), "network was changed");
        node.update_config(current).expect("unchanged config");
        let keys = node.config().read().expect("config").api.api_keys.clone();
        assert_eq!(keys, Some(vec!["k".repeat(40)]), "API keys were lost");

        assert!(node.create_backup(Some("../elsewhere"), true, false).await.is_err());
        node.create_backup(None, false, false).await.expect("backup");
        let listed = node.get_backup_info().expect("list");
        assert_eq!(listed.len(), 1);
        let copy = std::fs::read_dir(backups.path()).unwrap().next().unwrap().unwrap().path();
        assert!(!copy.join("wallet").exists(), "keys copied although not asked for");
    }

    /// The probes run every few seconds, so waiting for a long reorg would tie up all workers.
    #[tokio::test(flavor = "multi_thread")]
    async fn readiness_does_not_wait_for_the_chain() {
        use crate::api::routes::health::readiness;
        use actix_web::Responder;
        let facade = regtest_facade().await;
        let chain = facade.chain_state();
        let (locked_tx, locked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let reorg = std::thread::spawn(move || {
            let _guard = chain.write().expect("chain");
            locked_tx.send(()).expect("send");
            let _ = released.recv_timeout(std::time::Duration::from_secs(20));
        });
        locked.recv().expect("locked");
        let started = std::time::Instant::now();
        let request = actix_web::test::TestRequest::default().to_http_request();
        let response = readiness(facade.clone()).await.respond_to(&request);
        let took = started.elapsed();
        release.send(()).expect("release");
        reorg.join().expect("join");
        assert!(took < std::time::Duration::from_secs(10), "waited {took:?}");
        let body = actix_web::body::to_bytes(response.into_body()).await.ok().expect("body");
        let body: Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(body["checks"]["database"]["healthy"], true);
        assert_eq!(body["checks"]["synced"]["healthy"], true);

        // One percent behind is fine, more is not.
        for (behind, healthy) in [(9, true), (500, false)] {
            facade.network().sync_status().set(1_000, behind);
            let response = readiness(facade.clone()).await.respond_to(&request);
            let body = actix_web::body::to_bytes(response.into_body()).await.ok().expect("body");
            let body: Value = serde_json::from_slice(&body).expect("json");
            assert_eq!(body["checks"]["synced"]["healthy"], healthy, "{behind} blocks behind");
        }
    }

    /// `generate` must not report or broadcast a block that lost the race for its height.
    #[cfg(feature = "testnet")]
    #[actix_web::test]
    async fn generate_reports_a_lost_race() {
        let facade = regtest_facade().await;
        let rival = mine_on_tip(&facade, 7);
        let chain = facade.chain_state();
        let turn = chain.read().expect("chain").acceptance_lock();
        let idle = Arc::strong_count(&turn);
        let guard = turn.lock().expect("turn");
        let mut task = actix_web::rt::spawn(generate_blocks(json!([1]), facade.clone()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while Arc::strong_count(&turn) == idle {
            assert!(!task.is_finished(), "did not wait for its turn: {:?}", (&mut task).await);
            assert!(std::time::Instant::now() < deadline, "nothing was mined");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(chain.write().expect("chain").add_block_checked(&rival).await.expect("rival"));
        drop(guard);
        let error = task.await.expect("task").expect_err("reported a block that lost");
        assert_eq!(error.code, -25);
        assert_eq!(error.data, Some(json!({ "generated": [] })));
        assert_eq!(chain.read().expect("chain").get_best_block_hash(), rival.hash());
    }

    /// The per-method limiter must not keep one entry per made-up method name.
    #[actix_web::test]
    async fn unknown_methods_do_not_grow_the_limiter() {
        use crate::api::jsonrpc::handle_jsonrpc;
        let facade = regtest_facade().await;
        let limiter = web::Data::new(Arc::new(crate::api::rate_limiter::ApiRateLimiter::new()));
        for i in 0..50 {
            let request = serde_json::from_value(
                json!({"jsonrpc": "2.0", "id": 1, "method": format!("no-such-{i}"), "params": []}),
            )
            .expect("request");
            let _ = handle_jsonrpc(
                actix_web::test::TestRequest::default().to_http_request(),
                web::Json(request),
                facade.clone(),
                limiter.clone(),
            )
            .await;
        }
        assert!(limiter.get_stats().active_endpoint_limits <= 1);
    }

    #[actix_web::test]
    async fn absurd_retention_does_not_break_environmental_data() {
        let facade = regtest_facade().await;
        let monitor = facade.environmental();
        let mut settings = monitor.get_settings().expect("settings");
        settings.data_retention_days = u64::MAX;
        assert!(monitor.update_settings(settings).is_err());
        let usage = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            monitor.get_energy_usage(3600, true).map(|_| ())
        }));
        assert!(matches!(usage, Ok(Ok(()))), "energy usage failed after the update");
    }

    /// `METHODS` must stay in step with `dispatch`.
    #[test]
    fn method_list_matches_dispatch() {
        let source = include_str!("handlers.rs");
        let start = source.find("    match method {").expect("dispatch");
        let arms = &source[start..start + source[start..].find("// Method not found").expect("end")];
        let mut dispatched: Vec<_> = arms
            .lines()
            .filter_map(|l| l.trim().strip_prefix('"')?.split_once("\" =>").map(|(m, _)| m))
            .collect();
        let mut listed = METHODS.to_vec();
        dispatched.sort_unstable();
        listed.sort_unstable();
        assert_eq!(dispatched, listed);
    }

    #[cfg(feature = "testnet")]
    #[actix_web::test]
    async fn test_helpers_are_unavailable_on_mainnet() {
        let facade = regtest_facade().await;
        facade.config().write().expect("config").node.chain_id = "supernova-mainnet".to_string();
        for method in ["generate", "addtestutxo", "bootstraptestnetgreenquorum", "requestfaucet"] {
            let err = dispatch(method, json!([]), facade.clone()).await.expect_err(method);
            assert_eq!(err.code, ErrorCode::MethodNotFound as i32, "{method}: {}", err.message);
        }
    }

    /// Wallets check the amounts of their coins against the transactions that created them,
    /// and exchanges look up deposits, so mined transactions must be found.
    #[actix_web::test]
    async fn mined_transaction_with_an_unspent_output_is_found() {
        let facade = regtest_facade().await;
        let block = mine_on_tip(&facade, 77);
        submit_block(json!([block_hex(&block)]), facade.clone()).await.expect("submit");
        let txid = hex::encode(block.transactions()[0].hash());

        let raw = get_raw_transaction_rpc(json!([txid]), facade.clone()).await.expect("raw");
        let raw = hex::decode(raw.as_str().expect("hex")).expect("hex");
        let tx: Transaction = bincode::deserialize(&raw).expect("transaction");
        assert_eq!(hex::encode(tx.hash()), txid);

        let info = get_transaction_rpc(json!([txid]), facade.clone()).await.expect("info");
        assert_eq!(info["confirmations"], json!(1));
        assert!(get_raw_transaction_rpc(json!(["00".repeat(32)]), facade).await.is_err());
    }

    async fn rest_submit(facade: &web::Data<Arc<ApiFacade>>, block: &Block) -> bool {
        rest_submit_block(
            web::Json(SubmitBlockRequest {
                block_data: block_hex(block),
            }),
            facade.clone(),
        )
        .await
        .map(|r| r.accepted)
        .unwrap_or(false)
    }

    /// A delay that cannot be read must not become the default one. The owner would rely on
    /// more time to stop a thief than the vault gives.
    #[tokio::test(flavor = "multi_thread")]
    async fn unreadable_vault_delays_are_refused() {
        let facade = regtest_facade().await;
        for delay in [json!("52560"), json!(1u64 << 32), json!(-1), json!(5.5), json!(0)] {
            for params in [json!([delay]), json!({ "delay_blocks": delay })] {
                let error = create_recovery_vault(params, facade.clone()).await.unwrap_err();
                assert_eq!(error.code, ErrorCode::InvalidParams as i32, "{delay}: {}", error.message);
            }
        }
    }

    /// The header `height` is excluded from the block hash, so the
    /// submitter controls it for free. The chain derives the real height from the
    /// parent; the submission handlers must never persist the claimed one, or every
    /// child block derives a wrong height (subsidy era, retarget boundary, tip).
    #[tokio::test(flavor = "multi_thread")]
    async fn submitted_wire_height_is_never_persisted() {
        let facade = regtest_facade().await;

        let mut via_rpc = mine_on_tip(&facade, 1);
        via_rpc.set_height(777_777);
        let accepted = submit_block(json!([block_hex(&via_rpc)]), facade.clone())
            .await
            .expect("submitblock");
        assert_eq!(accepted, Value::Null, "valid block must be accepted");
        let stored = facade
            .storage()
            .persisted_block_for_test(&via_rpc.hash())
            .expect("read")
            .expect("stored");
        assert_eq!(stored.height(), 1, "JSON-RPC persisted an attacker-chosen height");

        let mut via_rest = mine_on_tip(&facade, 2);
        via_rest.set_height(888_888);
        assert!(rest_submit(&facade, &via_rest).await);
        let stored = facade
            .storage()
            .persisted_block_for_test(&via_rest.hash())
            .expect("read")
            .expect("stored");
        assert_eq!(stored.height(), 2, "REST persisted an attacker-chosen height");

        // Re-submitting an already-known block must not rewrite history either.
        via_rpc.set_height(0);
        let _ = rest_submit(&facade, &via_rpc).await;
        let stored = facade
            .storage()
            .persisted_block_for_test(&via_rpc.hash())
            .expect("read")
            .expect("stored");
        assert_eq!(stored.height(), 1, "duplicate submission rewrote a stored block");
    }

    /// A body that does not match its header says nothing about the
    /// header. Submitting an honest header with a corrupted body must not blacklist
    /// the honest block, whose hash is identical.
    #[tokio::test(flavor = "multi_thread")]
    async fn mutated_body_cannot_blacklist_honest_block() {
        let facade = regtest_facade().await;
        let honest = mine_on_tip(&facade, 3);

        let mut mutated = honest.clone();
        mutated.transactions[0] = Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(b"mutated".to_vec())],
            vec![TransactionOutput::new(
                supernova_core::types::block_subsidy(1),
                vec![0x22; 34],
            )],
            0,
        );
        assert_eq!(mutated.hash(), honest.hash(), "same header, same hash");
        for _ in 0..5 {
            assert!(!rest_submit(&facade, &mutated).await);
        }

        assert!(
            rest_submit(&facade, &honest).await,
            "honest block was blacklisted by a mutated copy sharing its header"
        );
    }
}

#[cfg(test)]
mod directory_size_tests {
    use super::directory_size_on_disk;
    use std::fs;
    use std::io::Write;

    #[test]
    fn sums_nested_file_sizes_and_ignores_missing_paths() {
        // A path that does not exist reports zero rather than erroring.
        let missing = std::path::Path::new("/definitely/not/a/real/path/for/supernova");
        assert_eq!(directory_size_on_disk(missing), 0);

        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let root = temp_dir.path();

        // Top-level file: 10 bytes.
        let mut f1 = fs::File::create(root.join("a.dat")).unwrap();
        f1.write_all(&[0u8; 10]).unwrap();

        // Nested directory with a 25-byte file.
        let nested = root.join("sub/deeper");
        fs::create_dir_all(&nested).unwrap();
        let mut f2 = fs::File::create(nested.join("b.dat")).unwrap();
        f2.write_all(&[0u8; 25]).unwrap();

        // Empty directory contributes nothing.
        fs::create_dir_all(root.join("empty")).unwrap();

        assert_eq!(directory_size_on_disk(root), 35);

        // A single regular file reports its own length.
        assert_eq!(directory_size_on_disk(&root.join("a.dat")), 10);
    }
}

#[cfg(test)]
mod environmental_info_tests {
    use super::*;
    use crate::environmental::EnvironmentalMonitor;

    // getenvironmentalinfo must surface real monitor telemetry, not the old
    // hardcoded all-zero placeholder. A real monitor measures nonzero energy
    // use, so emissions and carbon intensity must both be positive.
    #[test]
    fn environmental_info_returns_real_data() {
        let monitor = EnvironmentalMonitor::new();
        let value = environmental_info_json(&monitor).expect("should produce info");

        let carbon_intensity = value["carbonIntensity"]
            .as_f64()
            .expect("carbonIntensity present");
        let total_emissions = value["totalEmissions"]
            .as_f64()
            .expect("totalEmissions present");
        let net_emissions = value["netEmissions"]
            .as_f64()
            .expect("netEmissions present");
        let total_offsets = value["totalOffsets"]
            .as_f64()
            .expect("totalOffsets present");

        // Real telemetry, not the stubbed zeros.
        assert!(
            carbon_intensity > 0.0,
            "carbonIntensity must reflect real emission factor, got {carbon_intensity}"
        );
        assert!(
            total_emissions > 0.0,
            "totalEmissions must be measured from real energy use, got {total_emissions}"
        );
        // Offsets are the nonnegative gap between gross and net emissions.
        assert!(total_offsets >= 0.0, "totalOffsets must be nonnegative");
        assert!(
            (total_emissions - net_emissions - total_offsets).abs() < 1e-6,
            "totalOffsets must equal gross minus net emissions"
        );
        // greenMining and carbonNegative fields must be present and typed.
        assert!(value["greenMining"].is_number(), "greenMining present");
        assert!(value["carbonNegative"].is_boolean(), "carbonNegative present");
    }

    // getenvironmentalmetrics must surface real monitor telemetry, not the old
    // hardcoded all-zero placeholder. A real monitor measures nonzero energy
    // use, so total emissions must be positive; fields with no telemetry source
    // (treasuryBalance/greenMiners) must be null rather than a fabricated zero.
    #[test]
    fn environmental_metrics_returns_real_data() {
        let monitor = EnvironmentalMonitor::new();
        let value = environmental_metrics_json(&monitor).expect("should produce metrics");

        let total_emissions = value["totalEmissions"]
            .as_f64()
            .expect("totalEmissions present");
        let net_carbon = value["netCarbon"].as_f64().expect("netCarbon present");
        let carbon_offsets = value["carbonOffsets"]
            .as_f64()
            .expect("carbonOffsets present");

        // Real telemetry, not the stubbed zeros.
        assert!(
            total_emissions > 0.0,
            "totalEmissions must be measured from real energy use, got {total_emissions}"
        );
        assert!(carbon_offsets >= 0.0, "carbonOffsets must be nonnegative");
        assert!(
            (total_emissions - net_carbon - carbon_offsets).abs() < 1e-6,
            "carbonOffsets must equal gross minus net emissions"
        );
        assert!(
            value["renewablePercentage"].is_number(),
            "renewablePercentage present"
        );
        assert!(
            value["isCarbonNegative"].is_boolean(),
            "isCarbonNegative present"
        );
        // No telemetry source is wired for these yet: honest null, not a fake 0.
        assert!(
            value["treasuryBalance"].is_null(),
            "treasuryBalance must be null when unavailable"
        );
        assert!(
            value["greenMiners"].is_null(),
            "greenMiners must be null when unavailable"
        );
        // lastUpdated must be a real timestamp, not the stubbed 0.
        assert!(
            value["lastUpdated"].as_u64().expect("lastUpdated present") > 0,
            "lastUpdated must reflect a real measurement time"
        );
    }
}

#[cfg(test)]
mod network_stats_tests {
    use super::*;

    // getnetworkstats must not fabricate values. When environmental telemetry is
    // available the carbon fields carry the measured numbers; the mempool count is
    // labelled honestly; and quantumSecurityLevel reflects the real config flag.
    #[test]
    fn network_stats_reports_real_values_when_available() {
        let value = network_stats_json(
            42,             // height
            123_456,        // hashrate
            2.5,            // difficulty
            7,              // connections
            9,              // mempool size
            Some((480.0, 65.0)), // carbon intensity, renewable %
            true,           // quantum security enabled
            "testnet",
        );

        assert_eq!(value["blockHeight"], json!(42));
        assert_eq!(value["nodes"], json!(7));
        // Accurately labelled mempool size, and no fabricated 24h field.
        assert_eq!(value["mempoolSize"], json!(9));
        assert!(
            value.get("transactions24h").is_none(),
            "must not expose a fabricated 24h transaction count"
        );
        // Carbon fields are the measured monitor values, not hardcoded zeros.
        assert_eq!(value["carbonIntensity"], json!(480.0));
        assert_eq!(value["greenMiningPercentage"], json!(65.0));
        assert_eq!(value["quantumSecurityLevel"], json!("HIGH"));
        assert_eq!(value["networkId"], json!("testnet"));
    }

    // When telemetry is unavailable the carbon fields must be null (unknown),
    // never a fabricated 0.0; quantumSecurityLevel tracks the disabled flag.
    #[test]
    fn network_stats_nulls_carbon_when_telemetry_missing() {
        let value = network_stats_json(0, 0, 1.0, 0, 0, None, false, "dev");

        assert!(
            value["carbonIntensity"].is_null(),
            "carbonIntensity must be null when unknown, not fabricated"
        );
        assert!(
            value["greenMiningPercentage"].is_null(),
            "greenMiningPercentage must be null when unknown, not fabricated"
        );
        assert_eq!(value["quantumSecurityLevel"], json!("NONE"));
    }
}

#[cfg(test)]
mod mining_info_tests {
    use super::*;

    // getmininginfo must not serve the old hardcoded `4000`/`10` placeholders.
    // With an empty mempool the next block is just the coinbase: zero tx weight
    // and a transaction count of 1.
    #[test]
    fn current_block_stats_empty_mempool_is_coinbase_only() {
        let (weight, tx_count) = current_block_stats(&[]);
        assert_eq!(weight, 0, "no mempool txs means zero selected-tx weight");
        assert_eq!(tx_count, 1, "empty mempool still yields a coinbase-only block");
    }

    // Weight is BIP141 units (serialized size * 4) summed over selected txs, and
    // the count includes the coinbase (+1). Values come from real sizes, not a
    // fixed placeholder.
    #[test]
    fn current_block_stats_derives_from_real_sizes() {
        let (weight, tx_count) = current_block_stats(&[250, 500]);
        assert_eq!(weight, (250 + 500) * 4, "weight = total serialized size * 4");
        assert_eq!(tx_count, 3, "two mempool txs plus the coinbase");
    }

    // Selection mirrors the template's `take(100)` policy: at most 100 mempool
    // transactions contribute, so both weight and count are capped accordingly.
    #[test]
    fn current_block_stats_caps_at_template_limit() {
        let sizes = vec![10usize; 150];
        let (weight, tx_count) = current_block_stats(&sizes);
        assert_eq!(weight, 100 * 10 * 4, "only the first 100 txs count toward weight");
        assert_eq!(tx_count, 101, "100 selected mempool txs plus the coinbase");
    }
}