use crate::api::error::{ApiError, ApiResult};
use crate::api::types::{
    MiningConfiguration, MiningInfo, MiningStats, MiningStatus, MiningTemplate, SubmitBlockRequest,
    SubmitBlockResponse,
};
use crate::api_facade::ApiFacade;
use actix_web::{web, HttpResponse};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

/// Configure mining API routes
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/info", web::get().to(get_mining_info))
        .route("/template", web::get().to(get_mining_template))
        .route("/submit", web::post().to(submit_block))
        .route("/stats", web::get().to(get_mining_stats))
        .route("/status", web::get().to(get_mining_status))
        .route("/start", web::post().to(start_mining))
        .route("/stop", web::post().to(stop_mining))
        .route("/config", web::get().to(get_mining_config))
        .route("/config", web::put().to(update_mining_config));
}

fn bits_to_difficulty(bits: u32) -> f64 {
    let shift = (bits >> 24) & 0xff;
    let mantissa = (bits & 0x00ff_ffff) as f64;
    if mantissa <= 0.0 {
        return 1.0;
    }
    let mut diff = (0x0000_ffff_u32 as f64) / mantissa;
    if shift < 29 {
        for _ in shift..29 {
            diff *= 256.0;
        }
    } else {
        for _ in 29..shift {
            diff /= 256.0;
        }
    }
    if diff.is_finite() && diff > 0.0 {
        diff
    } else {
        1.0
    }
}

fn current_chain_snapshot(node: &ApiFacade) -> ApiResult<(u64, u32, f64, u64)> {
    let storage = node.storage();
    let height = storage
        .get_height()
        .map_err(|e| ApiError::internal_error(format!("Failed to get height: {}", e)))?;
    let (bits, seconds_since_last) = match storage.get_block_hash_by_height(height) {
        Ok(Some(hash)) => match storage.get_block(&hash) {
            Ok(Some(block)) => {
                let now = chrono::Utc::now().timestamp().max(0) as u64;
                let elapsed = now.saturating_sub(block.header().timestamp());
                (block.header().bits(), elapsed)
            }
            _ => (0x1e0f_ffff, 150),
        },
        _ => (0x1e0f_ffff, 150),
    };
    let difficulty = bits_to_difficulty(bits);
    Ok((height, bits, difficulty, seconds_since_last))
}

/// Get mining information
#[utoipa::path(
    get,
    path = "/api/v1/mining/info",
    responses(
        (status = 200, description = "Mining information retrieved successfully", body = MiningInfo),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_mining_info(node: web::Data<Arc<ApiFacade>>) -> ApiResult<MiningInfo> {
    let (height, _bits, difficulty, seconds_since_last_block) = current_chain_snapshot(&node)?;
    let min_fee = node
        .config()
        .read()
        .map(|c| c.mempool.min_fee_rate.max(1.0))
        .unwrap_or(1.0);
    let estimated_network_hashrate = ((difficulty * 4_294_967_296.0) / 150.0).max(0.0) as u64;

    Ok(MiningInfo {
        is_mining: false,
        mining_threads: 0,
        hashrate: 0,
        difficulty,
        network_hashrate: estimated_network_hashrate,
        current_height: height,
        seconds_since_last_block,
        fee_rates: crate::api::types::FeeTiers {
            high_priority: min_fee * 4.0,
            medium_priority: min_fee * 2.0,
            low_priority: min_fee,
            minimum: min_fee,
        },
        environmental_impact: None,
    })
}

/// Get mining template for block creation
#[derive(Debug, Deserialize, IntoParams)]
pub struct GetMiningTemplateParams {
    /// Payout address (Bech32m nova1/tnova1/rnova1; optional when node wallet is enabled)
    reward_address: Option<String>,
    /// Comma-separated list of capabilities (default: "standard")
    #[param(default = "standard")]
    capabilities: Option<String>,
    /// Maximum number of transactions to include (default: all available)
    max_transactions: Option<u32>,
}

#[utoipa::path(
    get,
    path = "/api/v1/mining/template",
    params(GetMiningTemplateParams),
    responses(
        (status = 200, description = "Mining template retrieved successfully", body = MiningTemplate),
        (status = 400, description = "Invalid request parameters", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_mining_template(
    params: web::Query<GetMiningTemplateParams>,
    node: web::Data<Arc<ApiFacade>>,
) -> ApiResult<MiningTemplate> {
    let _capabilities = params.capabilities.as_deref().unwrap_or("standard");
    let reward_address = if let Some(ref addr) = params.reward_address {
        addr.trim().to_string()
    } else {
        let wm = node.wallet_manager().ok_or_else(|| {
            ApiError::bad_request(
                "reward_address query parameter is required on walletless nodes",
            )
        })?;
        let wallet = wm
            .read()
            .map_err(|_| ApiError::internal_error("Wallet lock poisoned"))?;
        let hrp = match node.config().read() {
            Ok(cfg) if matches!(cfg.node.chain_id.as_str(), "mainnet" | "supernova-mainnet") => {
                "nova"
            }
            Ok(cfg) if cfg.node.chain_id.contains("regtest") => "rnova",
            _ => "tnova",
        };
        wallet
            .generate_new_address_for_hrp(Some("mining_reward".to_string()), hrp)
            .map_err(|e| ApiError::internal_error(format!("Failed to generate address: {}", e)))?
    };

    let reward_addr = wallet::quantum_wallet::Address::from_str(&reward_address)
        .map_err(|e| ApiError::bad_request(format!("Invalid reward address: {}", e)))?;

    let template = crate::mining::template::BlockTemplate::generate(
        node.chain_state(),
        node.mempool(),
        &reward_addr,
        &reward_addr,
    )
    .map_err(|e| ApiError::internal_error(format!("Failed to generate block template: {}", e)))?;

    let mut txs: Vec<crate::api::types::TemplateTransaction> = template
        .transactions
        .iter()
        .map(|tx| {
            let serialized = bincode::serialize(tx).unwrap_or_default();
            let weight = tx.weight().value() as usize;
            crate::api::types::TemplateTransaction {
                txid: hex::encode(tx.hash()),
                data: hex::encode(serialized),
                fee: 0,
                weight,
                ancestor_fee: 0,
                ancestor_weight: weight,
            }
        })
        .collect();
    if let Some(limit) = params.max_transactions {
        txs.truncate(limit as usize);
    }

    let preview_block = template.to_block(0);
    let block_size = bincode::serialize(&preview_block).map(|b| b.len()).unwrap_or(0);
    let block_weight: usize = preview_block
        .transactions()
        .iter()
        .map(|t| t.weight().value() as usize)
        .sum();

    Ok(MiningTemplate {
        version: template.version,
        prev_hash: hex::encode(template.previous_block_hash),
        timestamp: template.timestamp,
        height: template.height,
        target: template.bits,
        merkle_root: hex::encode(template.merkle_root),
        transactions: txs,
        total_fees: template.total_fees,
        size: block_size,
        weight: block_weight,
        estimated_time_to_mine: 150.0,
        environmental_data: None,
    })
}

/// Submit a mined block
#[utoipa::path(
    post,
    path = "/api/v1/mining/submit",
    request_body = SubmitBlockRequest,
    responses(
        (status = 200, description = "Block submitted successfully", body = SubmitBlockResponse),
        (status = 400, description = "Invalid block data", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn submit_block(
    request: web::Json<SubmitBlockRequest>,
    node: web::Data<Arc<ApiFacade>>,
) -> ApiResult<SubmitBlockResponse> {
    let block_bytes = hex::decode(&request.block_data)
        .map_err(|_| ApiError::bad_request("Invalid hex block_data"))?;
    let block: supernova_core::types::block::Block = bincode::deserialize(&block_bytes)
        .map_err(|e| ApiError::bad_request(format!("Invalid block encoding: {}", e)))?;

    let block_hash = hex::encode(block.hash());
    if !block.header().meets_target() {
        return Ok(SubmitBlockResponse {
            accepted: false,
            block_hash,
            reject_reason: Some("Block does not meet Proof-of-Work target".to_string()),
        });
    }

    let chain_state = node.chain_state();
    let block_clone = block.clone();
    let add_result = tokio::task::spawn_blocking(move || {
        tokio::runtime::Handle::current().block_on(async move {
            match chain_state.write() {
                Ok(mut chain) => chain.add_block_checked(&block_clone).await,
                Err(_) => Err(crate::storage::StorageError::DatabaseError(
                    "Chain state lock poisoned".to_string(),
                )),
            }
        })
    })
    .await
    .map_err(|e| ApiError::internal_error(format!("Block processing task failed: {}", e)))?;

    match add_result {
        Ok(became_active) => {
            if became_active {
                let mempool = node.mempool();
                for tx in block.transactions() {
                    mempool.remove_transaction(&tx.hash());
                }
                if let Some(wm) = node.wallet_manager() {
                    if let Ok(wallet) = wm.write() {
                        let _ = wallet.scan_block(&block);
                    }
                }
            }
            let _ = node.storage().insert_block(&block);
            node.network().broadcast_block(&block);
            Ok(SubmitBlockResponse {
                accepted: true,
                block_hash,
                reject_reason: None,
            })
        }
        Err(e) => Ok(SubmitBlockResponse {
            accepted: false,
            block_hash,
            reject_reason: Some(e.to_string()),
        }),
    }
}

/// Get mining statistics
#[derive(Debug, Deserialize, IntoParams)]
#[allow(dead_code)]
struct GetMiningStatsParams {
    /// Time period in seconds (default: 3600)
    #[param(default = "3600")]
    period: Option<u64>,
}

#[utoipa::path(
    get,
    path = "/api/v1/mining/stats",
    params(GetMiningStatsParams),
    responses(
        (status = 200, description = "Mining statistics retrieved successfully", body = MiningStats),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_mining_stats(node: web::Data<Arc<ApiFacade>>) -> ApiResult<MiningStats> {
    let (_height, _bits, difficulty, _elapsed) = current_chain_snapshot(&node)?;
    Ok(MiningStats {
        total_hashes: 0,
        blocks_found: 0,
        uptime_seconds: node.get_node_info().map(|i| i.uptime).unwrap_or(0),
        avg_hashrate_1h: 0.0,
        current_difficulty: difficulty,
        estimated_time_to_block: 150.0,
        power_consumption_watts: 0.0,
        energy_efficiency: 0.0,
        carbon_emissions_per_hash: 0.0,
        renewable_percentage: 0.0,
    })
}

/// Get mining status
#[utoipa::path(
    get,
    path = "/api/v1/mining/status",
    responses(
        (status = 200, description = "Mining status retrieved successfully", body = MiningStatus),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_mining_status(_node: web::Data<Arc<ApiFacade>>) -> ApiResult<MiningStatus> {
    Ok(MiningStatus {
        state: "external_miner".to_string(),
        active_workers: 0,
        template_age_seconds: 0,
        hashrate_1m: 0,
        hashrate_5m: 0,
        hashrate_15m: 0,
        hardware_temperature: None,
        fan_speed_percentage: None,
    })
}

/// Start mining request
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct StartMiningRequest {
    /// Number of threads to use for mining
    threads: Option<u32>,
}

#[utoipa::path(
    post,
    path = "/api/v1/mining/start",
    request_body = StartMiningRequest,
    responses(
        (status = 400, description = "Use standalone supernova-miner binary", body = ApiError)
    )
)]
pub async fn start_mining(
    _request: web::Json<StartMiningRequest>,
    _node: web::Data<Arc<ApiFacade>>,
) -> ApiResult<HttpResponse> {
    Err(ApiError::bad_request(
        "In-process node mining is disabled in production; run the standalone supernova-miner binary against JSON-RPC getblocktemplate/submitblock",
    ))
}

/// Stop mining
#[utoipa::path(
    post,
    path = "/api/v1/mining/stop",
    responses(
        (status = 200, description = "No in-process miner active")
    )
)]
pub async fn stop_mining(_node: web::Data<Arc<ApiFacade>>) -> ApiResult<HttpResponse> {
    Ok(HttpResponse::Ok().finish())
}

/// Get mining configuration
#[utoipa::path(
    get,
    path = "/api/v1/mining/config",
    responses(
        (status = 200, description = "Mining configuration retrieved successfully", body = MiningConfiguration)
    )
)]
pub async fn get_mining_config(_node: web::Data<Arc<ApiFacade>>) -> ApiResult<MiningConfiguration> {
    Ok(MiningConfiguration {
        threads: Some(0),
        intensity: Some(1.0),
        target_temperature: None,
        green_mining_enabled: Some(true),
        quantum_resistant: Some(true),
        algorithm_params: None,
    })
}

/// Update mining configuration
#[utoipa::path(
    put,
    path = "/api/v1/mining/config",
    request_body = MiningConfiguration,
    responses(
        (status = 400, description = "Configure standalone supernova-miner CLI flags", body = ApiError)
    )
)]
pub async fn update_mining_config(
    _request: web::Json<MiningConfiguration>,
    _node: web::Data<Arc<ApiFacade>>,
) -> ApiResult<MiningConfiguration> {
    Err(ApiError::bad_request(
        "Configure mining threads and payout address on the standalone supernova-miner binary",
    ))
}
