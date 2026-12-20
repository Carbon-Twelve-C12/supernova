use crate::api::error::ApiError;
use crate::api::types::MempoolTransactionSubmissionResponse;
use crate::api_facade::ApiFacade;
use actix_web::{web, HttpResponse};
use serde::Deserialize;
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

/// Configure mempool API routes
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/info", web::get().to(get_mempool_info))
        .route("/transactions", web::get().to(get_mempool_transactions))
        .route(
            "/transaction/{txid}",
            web::get().to(get_mempool_transaction),
        )
        .route("/submit", web::post().to(submit_transaction))
        .route("/validate", web::post().to(validate_transaction))
        .route("/fees", web::get().to(get_fee_estimates));
}

/// Request for submitting a transaction
#[derive(Debug, Deserialize, ToSchema)]
pub struct SubmitTxRequest {
    /// Raw transaction data in hex format
    pub raw_tx: String,
}

/// Alias for OpenAPI compatibility
pub type SubmitTransactionRequest = SubmitTxRequest;

/// Request for validating a transaction
#[derive(Debug, Deserialize, ToSchema)]
pub struct ValidateTransactionRequest {
    /// Raw transaction data in hex format
    pub raw_tx: String,
}

/// Get mempool information
///
/// Returns general information about the mempool.
#[utoipa::path(
    get,
    path = "/api/v1/mempool/info",
    responses(
        (status = 200, description = "Mempool information retrieved successfully", body = MempoolInfo),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_mempool_info(
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    let info = node.mempool().get_info();
    Ok(HttpResponse::Ok().json(info))
}

/// Get mempool transactions
///
/// Returns a list of transactions currently in the mempool.
#[derive(Debug, Deserialize, IntoParams)]
pub struct GetMempoolTransactionsParams {
    /// Maximum number of transactions to retrieve (default: 100)
    #[param(default = "100")]
    limit: Option<u32>,

    /// Offset for pagination (default: 0)
    #[param(default = "0")]
    offset: Option<u32>,

    /// Whether to include verbose transaction details (default: false)
    #[param(default = "false")]
    verbose: Option<bool>,
}

#[utoipa::path(
    get,
    path = "/api/v1/mempool/transactions",
    params(
        GetMempoolTransactionsParams
    ),
    responses(
        (status = 200, description = "Mempool transactions retrieved successfully", body = Vec<MempoolTransaction>),
        (status = 400, description = "Invalid request parameters", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_mempool_transactions(
    params: web::Query<GetMempoolTransactionsParams>,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    let limit = params.limit.unwrap_or(100) as usize;
    let offset = params.offset.unwrap_or(0) as usize;
    let _verbose = params.verbose.unwrap_or(false);

    match node.mempool().get_transactions(limit, offset, "fee_desc") {
        Ok(transactions) => Ok(HttpResponse::Ok().json(transactions)),
        Err(e) => Ok(
            HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                "Failed to get mempool transactions: {}",
                e
            ))),
        ),
    }
}

/// Get a specific transaction from the mempool
///
/// Returns detailed information about a specific transaction in the mempool.
#[utoipa::path(
    get,
    path = "/api/v1/mempool/transaction/{txid}",
    params(
        ("txid" = String, Path, description = "Transaction ID")
    ),
    responses(
        (status = 200, description = "Transaction retrieved successfully", body = MempoolTransaction),
        (status = 404, description = "Transaction not found", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_mempool_transaction(
    path: web::Path<String>,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    let txid = path.into_inner();

    match node.mempool().get_transaction_by_id(&txid) {
        Ok(Some(tx)) => Ok(HttpResponse::Ok().json(tx)),
        Ok(None) => {
            Ok(HttpResponse::NotFound()
                .json(ApiError::not_found("Transaction not found in mempool")))
        }
        Err(e) => Ok(
            HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                "Failed to get transaction: {}",
                e
            ))),
        ),
    }
}

/// Submit a transaction to the mempool
///
/// Submits a new transaction to the mempool for validation and broadcasting.
#[utoipa::path(
    post,
    path = "/api/v1/mempool/submit",
    request_body = SubmitTxRequest,
    responses(
        (status = 200, description = "Transaction submitted successfully", body = MempoolTransactionSubmissionResponse),
        (status = 400, description = "Invalid transaction", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn submit_transaction(
    request: web::Json<SubmitTxRequest>,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    // Bound raw hex size before decoding to prevent OOM DoS
    let max_hex_len = crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE * 2;
    if request.raw_tx.len() > max_hex_len {
        return Ok(HttpResponse::BadRequest()
            .json(ApiError::bad_request("Transaction exceeds maximum allowed size")));
    }

    // Parse the raw transaction
    let tx_data = match hex::decode(&request.raw_tx) {
        Ok(data) => data,
        Err(_) => {
            return Ok(HttpResponse::BadRequest()
                .json(ApiError::bad_request("Invalid transaction format")))
        }
    };

    // Bounded deserialization
    let tx = match crate::network::message::bincode_deserialize_bounded::<
        supernova_core::types::transaction::Transaction,
    >(
        &tx_data,
        crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE,
    ) {
        Ok(tx) => tx,
        Err(_) => {
            return Ok(HttpResponse::BadRequest()
                .json(ApiError::bad_request("Invalid transaction format")))
        }
    };

    let txid = hex::encode(tx.hash());

    // SECURITY (W2-08): Verify cryptographic authorization against the UTXO set,
    // reject reserved soft-fork witness versions, and compute the real UTXO-backed
    // fee rate before admitting to the mempool (fail-closed, matching sendrawtransaction).
    let fee_rate = {
        let chain_arc = node.chain_state();
        let chain = match chain_arc.read() {
            Ok(guard) => guard,
            Err(_) => {
                return Ok(HttpResponse::InternalServerError()
                    .json(ApiError::internal_error("Chain state lock unavailable")))
            }
        };
        if chain.spends_reserved_soft_fork(&tx) {
            return Ok(HttpResponse::BadRequest().json(ApiError::bad_request(
                "Non-standard transaction: spends reserved soft-fork witness version (v4..v15)",
            )));
        }
        if let Err(e) = chain.verify_transaction_authorization(&tx) {
            return Ok(HttpResponse::BadRequest().json(ApiError::bad_request(format!(
                "Transaction authorization failed: {}",
                e
            ))));
        }
        match chain.calculate_transaction_fee_rate(&tx) {
            Some(rate) => rate,
            None => {
                return Ok(HttpResponse::BadRequest()
                    .json(ApiError::bad_request("Transaction inputs missing or fee invalid")))
            }
        }
    };

    // Add to mempool with the real UTXO-backed fee rate
    match node.mempool().add_transaction(tx.clone(), fee_rate) {
        Ok(()) => {
            // Broadcast directly to the P2P network (tx is already in mempool)
            node.network().broadcast_transaction(&tx);

            Ok(
                HttpResponse::Ok().json(MempoolTransactionSubmissionResponse {
                    txid,
                    accepted: true,
                }),
            )
        }
        Err(e) => match e {
            crate::mempool::MempoolError::TransactionExists(_) => Ok(HttpResponse::BadRequest()
                .json(ApiError::bad_request(
                    "Transaction already exists in mempool",
                ))),
            crate::mempool::MempoolError::InvalidTransaction(msg) => Ok(HttpResponse::BadRequest()
                .json(ApiError::bad_request(format!(
                    "Invalid transaction: {}",
                    msg
                )))),
            crate::mempool::MempoolError::FeeTooLow { .. } => Ok(HttpResponse::BadRequest()
                .json(ApiError::bad_request("Insufficient transaction fee"))),
            _ => Ok(
                HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                    "Failed to add transaction to mempool: {}",
                    e
                ))),
            ),
        },
    }
}

/// Validate a transaction
///
/// Validates a transaction without adding it to the mempool.
#[utoipa::path(
    post,
    path = "/api/v1/mempool/validate",
    request_body = SubmitTxRequest,
    responses(
        (status = 200, description = "Transaction validated successfully", body = TransactionValidationResult),
        (status = 400, description = "Invalid transaction", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn validate_transaction(
    request: web::Json<SubmitTxRequest>,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    let max_hex_len = crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE * 2;
    if request.raw_tx.len() > max_hex_len {
        return Ok(HttpResponse::BadRequest()
            .json(ApiError::bad_request("Transaction exceeds maximum allowed size")));
    }

    // Parse the raw transaction
    let tx_data = match hex::decode(&request.raw_tx) {
        Ok(data) => data,
        Err(_) => {
            return Ok(HttpResponse::BadRequest()
                .json(ApiError::bad_request("Invalid transaction format")))
        }
    };

    // P0-6: Bounded deserialization + full consensus authorization check (never trust unvalidated stub)
    let tx: supernova_core::types::transaction::Transaction =
        match crate::network::message::bincode_deserialize_bounded(
            &tx_data,
            crate::network::message::MessageSizeLimits::MAX_TRANSACTION_SIZE,
        ) {
            Ok(tx) => tx,
            Err(e) => {
                return Ok(HttpResponse::Ok().json(serde_json::json!({
                    "valid": false,
                    "error": format!("Invalid transaction encoding: {}", e),
                })));
            }
        };

    let validation_err: Option<String> = match node.chain_state().read() {
        Ok(chain) => {
            if chain.spends_reserved_soft_fork(&tx) {
                Some("Transaction spends reserved soft-fork witness version (v4..v15)".to_string())
            } else if let Err(e) = chain.verify_transaction_authorization(&tx) {
                Some(format!("Authorization failed: {}", e))
            } else if chain.calculate_transaction_fee_rate(&tx).is_none() {
                Some("Missing prevouts or negative fee".to_string())
            } else {
                None
            }
        }
        Err(_) => Some("Chain state lock poisoned".to_string()),
    };

    if let Some(err_msg) = validation_err {
        return Ok(HttpResponse::Ok().json(serde_json::json!({
            "valid": false,
            "txid": hex::encode(tx.hash()),
            "error": err_msg,
        })));
    }

    Ok(HttpResponse::Ok().json(serde_json::json!({
        "valid": true,
        "txid": hex::encode(tx.hash()),
        "vsize": tx.vbytes(),
        "weight": tx.weight().value(),
    })))
}

/// Estimate transaction fee based on current mempool state
///
/// Estimates the fee required for a transaction to be confirmed within a certain number of blocks.
#[derive(Debug, Deserialize, IntoParams)]
struct EstimateFeeParams {
    /// Target confirmation in number of blocks (default: 6)
    #[param(default = "6")]
    target_conf: Option<u32>,
}

/// Get transaction fee estimates
///
/// Returns current fee estimates for different confirmation targets.
#[derive(Debug, Deserialize, IntoParams)]
pub struct GetFeeEstimatesParams {
    /// Target number of blocks for confirmation (default: 6)
    #[param(default = "6")]
    target_blocks: Option<u32>,
}

#[utoipa::path(
    get,
    path = "/api/v1/mempool/fees",
    params(
        GetFeeEstimatesParams
    ),
    responses(
        (status = 200, description = "Fee estimates retrieved successfully", body = TransactionFees),
        (status = 400, description = "Invalid request parameters", body = ApiError),
        (status = 500, description = "Internal server error", body = ApiError)
    )
)]
pub async fn get_fee_estimates(
    params: web::Query<GetFeeEstimatesParams>,
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    let target_blocks = params.target_blocks.unwrap_or(6);

    match node.mempool().estimate_fee(target_blocks) {
        Ok(fees) => Ok(HttpResponse::Ok().json(fees)),
        Err(e) => Ok(
            HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                "Failed to get fee estimates: {}",
                e
            ))),
        ),
    }
}
