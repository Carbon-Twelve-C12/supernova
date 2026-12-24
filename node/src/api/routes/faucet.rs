use actix_web::{web, HttpRequest, HttpResponse};
use chrono::{DateTime, Utc};
use metrics::counter;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::debug;
use utoipa::ToSchema;

use crate::api::error::ApiError;
use crate::api_facade::ApiFacade;
use supernova_core::testnet::faucet::FaucetError;

/// Address that faucet requests are counted under.
fn client_ip(req: &HttpRequest) -> Option<String> {
    crate::api::client_ip::client_ip(
        req.peer_addr().map(|addr| addr.ip()),
        req.headers(),
        req.app_data::<web::Data<crate::api::client_ip::TrustedProxies>>(),
    )
    .map(|ip| ip.to_string())
}

/// Faucet status response
#[derive(Debug, Serialize, ToSchema)]
pub struct FaucetStatusResponse {
    /// Whether the faucet is online
    pub is_online: bool,
    /// Current faucet balance
    pub balance: u64,
    /// Number of transactions today
    pub transactions_today: u32,
    /// Timestamp of last distribution
    pub last_distribution: Option<DateTime<Utc>>,
    /// Cooldown period in seconds
    pub cooldown_secs: u64,
    /// Maximum distribution amount
    pub distribution_amount: u64,
}

/// Request structure for requesting test tokens
#[derive(Debug, Deserialize, ToSchema)]
pub struct FaucetRequest {
    /// Recipient address
    pub address: String,
}

/// Response structure for successful faucet requests
#[derive(Debug, Serialize, ToSchema)]
pub struct FaucetResponse {
    /// Transaction ID of the distribution
    pub txid: String,
    /// Amount sent
    pub amount: u64,
    /// Recipient address
    pub recipient: String,
    /// Timestamp of the distribution
    pub timestamp: DateTime<Utc>,
}

/// Structure for a recent transaction
#[derive(Debug, Serialize, ToSchema)]
pub struct FaucetTransaction {
    /// Transaction ID
    pub txid: String,
    /// Recipient address
    pub recipient: String,
    /// Amount sent
    pub amount: u64,
    /// Timestamp of the distribution
    pub timestamp: DateTime<Utc>,
}

/// Response structure for recent transactions
#[derive(Debug, Serialize, ToSchema)]
pub struct RecentTransactionsResponse {
    /// List of recent transactions
    pub transactions: Vec<FaucetTransaction>,
}

/// Configure faucet API routes
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/status", web::get().to(get_faucet_status))
        .route("/send", web::post().to(request_tokens))
        .route("/transactions", web::get().to(get_recent_transactions));
}

/// Get faucet status
#[utoipa::path(
    get,
    path = "/api/v1/faucet/status",
    responses(
        (status = 200, description = "Faucet status retrieved successfully", body = FaucetStatusResponse),
        (status = 503, description = "Faucet not enabled", body = ApiError)
    ),
    tag = "faucet"
)]
pub async fn get_faucet_status(
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    debug!("Getting faucet status");

    // Get faucet from node
    let faucet = match node.get_faucet() {
        Ok(Some(f)) => f,
        Ok(None) => {
            return Ok(
                HttpResponse::ServiceUnavailable().json(ApiError::service_unavailable(
                    "Faucet is not enabled on this node",
                )),
            )
        }
        Err(e) => {
            return Ok(
                HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                    "Failed to get faucet: {}",
                    e
                ))),
            )
        }
    };

    // Get faucet status
    match faucet.get_faucet_status().await {
        Ok(status) => Ok(HttpResponse::Ok().json(FaucetStatusResponse {
            is_online: status.is_active,
            balance: status.balance,
            transactions_today: status.transactions_today,
            last_distribution: status.last_distribution,
            cooldown_secs: status.cooldown_secs,
            distribution_amount: status.distribution_amount,
        })),
        Err(e) => Ok(
            HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                "Failed to get faucet status: {}",
                e
            ))),
        ),
    }
}

/// Request tokens from the faucet
#[utoipa::path(
    post,
    path = "/api/v1/faucet/send",
    request_body = FaucetRequest,
    responses(
        (status = 200, description = "Tokens sent successfully", body = FaucetResponse),
        (status = 400, description = "Invalid request", body = ApiError),
        (status = 429, description = "Rate limited", body = ApiError),
        (status = 503, description = "Faucet unavailable", body = ApiError)
    ),
    tag = "faucet"
)]
pub async fn request_tokens(
    req: HttpRequest,
    node: web::Data<Arc<ApiFacade>>,
    request: web::Json<FaucetRequest>,
) -> Result<HttpResponse, actix_web::Error> {
    counter!("faucet_requests_total", 1);
    let ip = client_ip(&req);
    debug!(
        "Processing faucet request for address: {} (client_ip={:?})",
        request.address, ip
    );

    // Validate request
    if request.address.is_empty() {
        counter!("faucet_rejections_total", 1, "reason" => "empty_address");
        return Ok(HttpResponse::BadRequest()
            .json(ApiError::bad_request("Recipient address cannot be empty")));
    }

    // Get faucet from node
    let faucet = match node.get_faucet() {
        Ok(Some(f)) => f,
        Ok(None) => {
            counter!("faucet_rejections_total", 1, "reason" => "disabled");
            return Ok(
                HttpResponse::ServiceUnavailable().json(ApiError::service_unavailable(
                    "Faucet is not enabled on this node",
                )),
            );
        }
        Err(e) => {
            counter!("faucet_rejections_total", 1, "reason" => "lookup_error");
            return Ok(
                HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                    "Failed to get faucet: {}",
                    e
                ))),
            );
        }
    };

    // Request tokens with client IP context for per-IP rate limiting.
    match faucet
        .request_faucet_coins_with_client(&request.address, ip.as_deref())
        .await
    {
        Ok(result) => {
            counter!("faucet_claims_total", 1);
            Ok(HttpResponse::Ok().json(FaucetResponse {
                txid: result.txid,
                amount: result.amount,
                recipient: request.address.clone(),
                timestamp: result.timestamp,
            }))
        }
        Err(e) => match e {
            FaucetError::CooldownPeriod { remaining_time } => {
                counter!("faucet_rejections_total", 1, "reason" => "address_cooldown");
                Ok(HttpResponse::TooManyRequests().json(ApiError::rate_limited(format!(
                    "Please wait {} seconds before requesting again",
                    remaining_time
                ))))
            }
            FaucetError::IpRateLimitExceeded {
                limit,
                window,
                remaining_time,
            } => {
                counter!("faucet_rejections_total", 1, "reason" => "ip_limit");
                Ok(HttpResponse::TooManyRequests().json(ApiError::rate_limited(format!(
                    "Per-IP limit of {} claims per {}s reached; retry in {}s",
                    limit, window, remaining_time
                ))))
            }
            FaucetError::DailyLimitExceeded => {
                counter!("faucet_rejections_total", 1, "reason" => "daily_limit");
                Ok(HttpResponse::TooManyRequests().json(ApiError::rate_limited(
                    "Daily distribution limit reached for this address/IP",
                )))
            }
            FaucetError::InsufficientFunds => {
                counter!("faucet_rejections_total", 1, "reason" => "insufficient_funds");
                Ok(HttpResponse::ServiceUnavailable().json(ApiError::service_unavailable(
                    "Faucet has insufficient funds",
                )))
            }
            FaucetError::InvalidAddress(_) => {
                counter!("faucet_rejections_total", 1, "reason" => "invalid_address");
                Ok(HttpResponse::BadRequest()
                    .json(ApiError::bad_request("Invalid recipient address")))
            }
            FaucetError::PowChallengeInvalid => {
                counter!("faucet_rejections_total", 1, "reason" => "pow_invalid");
                Ok(HttpResponse::BadRequest()
                    .json(ApiError::bad_request("Invalid proof-of-work solution")))
            }
            _ => {
                counter!("faucet_rejections_total", 1, "reason" => "internal");
                Ok(
                    HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                        "Failed to distribute coins: {}",
                        e
                    ))),
                )
            }
        },
    }
}

/// Get recent transactions
#[utoipa::path(
    get,
    path = "/api/v1/faucet/transactions",
    responses(
        (status = 200, description = "Recent transactions retrieved successfully", body = RecentTransactionsResponse),
        (status = 503, description = "Faucet not enabled", body = ApiError)
    ),
    tag = "faucet"
)]
pub async fn get_recent_transactions(
    node: web::Data<Arc<ApiFacade>>,
) -> Result<HttpResponse, actix_web::Error> {
    debug!("Getting recent faucet transactions");

    // Get faucet from node
    let faucet = match node.get_faucet() {
        Ok(Some(f)) => f,
        Ok(None) => {
            return Ok(
                HttpResponse::ServiceUnavailable().json(ApiError::service_unavailable(
                    "Faucet is not enabled on this node",
                )),
            )
        }
        Err(e) => {
            return Ok(
                HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                    "Failed to get faucet: {}",
                    e
                ))),
            )
        }
    };

    // Get recent transactions
    match faucet.get_recent_faucet_transactions().await {
        Ok(transactions) => {
            // Convert to response format
            let tx_responses = transactions
                .into_iter()
                .map(|tx| FaucetTransaction {
                    txid: tx.txid,
                    recipient: tx.recipient,
                    amount: tx.amount,
                    timestamp: tx.timestamp,
                })
                .collect();

            Ok(HttpResponse::Ok().json(RecentTransactionsResponse {
                transactions: tx_responses,
            }))
        }
        Err(e) => Ok(
            HttpResponse::InternalServerError().json(ApiError::internal_error(format!(
                "Failed to get recent transactions: {}",
                e
            ))),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::client_ip::TrustedProxies;
    use actix_web::test::TestRequest;

    /// Behind a reverse proxy, all visitors would otherwise share one faucet limit.
    #[test]
    fn visitors_behind_a_trusted_proxy_are_told_apart() {
        let trusted = web::Data::new(TrustedProxies::parse(&["172.18.0.0/16".into()]).unwrap());
        let seen = |peer: &str, real_ip: &str| {
            let req = TestRequest::default()
                .app_data(trusted.clone())
                .peer_addr(format!("{peer}:1000").parse().unwrap())
                .insert_header(("x-real-ip", real_ip))
                .to_http_request();
            client_ip(&req).unwrap()
        };
        assert_eq!(seen("172.18.0.1", "203.0.113.9"), "203.0.113.9");
        assert_eq!(seen("172.18.0.1", "203.0.113.10"), "203.0.113.10");
        assert_eq!(seen("198.51.100.1", "203.0.113.9"), "198.51.100.1");
    }
}
