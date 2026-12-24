//! API authentication middleware
//!
//! This module provides API key authentication for the Supernova API.
//!
//! SECURITY: Authentication is MANDATORY. Empty API key lists are rejected to prevent bypass.

use actix_web::{
    dev::{forward_ready, Service, ServiceRequest, ServiceResponse, Transform},
    error::ErrorUnauthorized,
    http::header,
    web, Error,
};
use std::future::{ready, Ready};
use std::rc::Rc;
use std::sync::Arc;
use subtle::{ConditionallySelectable, ConstantTimeEq};
use tracing::{error, warn};

use crate::api::client_ip::{client_ip, TrustedProxies};
use super::auth_rate_limiter::{AuthBlockedError, AuthRateLimiter, AuthRateLimiterConfig};

/// API authentication middleware
pub struct ApiAuth {
    api_keys: Rc<Vec<String>>,
    rate_limiter: Arc<AuthRateLimiter>,
    enabled: bool,
}

impl ApiAuth {
    /// Create a new authentication middleware with the given API keys
    ///
    /// # Security
    /// Requires at least one API key to prevent authentication bypass
    pub fn new(api_keys: Vec<String>) -> Result<Self, &'static str> {
        if api_keys.is_empty() {
            error!("SECURITY: Attempted to create ApiAuth with empty API key list");
            return Err("At least one API key must be configured for security");
        }

        // Validate API keys are not empty strings
        for key in &api_keys {
            if key.trim().is_empty() {
                error!("SECURITY: Attempted to use empty/whitespace API key");
                return Err("API keys cannot be empty or whitespace");
            }
        }

        Ok(Self {
            api_keys: Rc::new(api_keys),
            rate_limiter: Arc::new(AuthRateLimiter::new(AuthRateLimiterConfig::default())),
            enabled: true,
        })
    }

    /// Create authentication middleware from already-validated keys.
    ///
    /// # Safety invariant
    /// The caller must have already rejected empty / whitespace / placeholder
    /// keys (see `ApiServer::start`). This constructor exists to avoid the
    /// `Result` return type of [`ApiAuth::new`] on a per-worker hot path where
    /// the panic-free lint policy (`#![deny(clippy::expect_used)]`) forbids
    /// `.expect()` on values the compiler cannot prove infallible.
    ///
    /// Each invocation allocates a fresh [`AuthRateLimiter`]. For the
    /// per-worker `HttpServer` factory, prefer
    /// [`ApiAuth::from_validated_keys_with_rate_limiter`] with a single
    /// `Arc<AuthRateLimiter>` built outside the closure — otherwise every
    /// worker thread keeps its own `failed_attempts` map and the effective
    /// brute-force ceiling becomes `N_workers × max_failed_attempts`.
    pub fn from_validated_keys(api_keys: Vec<String>) -> Self {
        Self::from_validated_keys_with_rate_limiter(
            api_keys,
            Arc::new(AuthRateLimiter::new(AuthRateLimiterConfig::default())),
        )
    }

    /// Create authentication middleware from already-validated keys, reusing
    /// the supplied rate limiter. Pass the same `Arc` to every per-worker
    /// instance so the failed-attempt map is shared across workers.
    pub fn from_validated_keys_with_rate_limiter(
        api_keys: Vec<String>,
        rate_limiter: Arc<AuthRateLimiter>,
    ) -> Self {
        Self {
            api_keys: Rc::new(api_keys),
            rate_limiter,
            enabled: true,
        }
    }

    /// Disabled pass-through variant. Used when `ApiConfig::enable_auth` is
    /// `false` so the middleware stack keeps a uniform type across the two
    /// configurations without conditional `.wrap()` calls.
    pub fn disabled() -> Self {
        Self::disabled_with_rate_limiter(Arc::new(AuthRateLimiter::new(
            AuthRateLimiterConfig::default(),
        )))
    }

    /// Disabled variant that accepts a shared rate limiter. Kept symmetric
    /// with [`ApiAuth::from_validated_keys_with_rate_limiter`] so the
    /// per-worker factory can unconditionally clone one `Arc` regardless of
    /// whether auth is enabled.
    pub fn disabled_with_rate_limiter(rate_limiter: Arc<AuthRateLimiter>) -> Self {
        Self {
            api_keys: Rc::new(Vec::new()),
            rate_limiter,
            enabled: false,
        }
    }
}

/// Paths served publicly (no API key required). Liveness / readiness probes
/// and minimal chain-state read endpoints must be reachable by external
/// monitoring without shipping secrets.
const PUBLIC_PATH_PREFIXES: &[&str] = &[
    "/health",
    "/dashboard",
    "/api/v1/node/version",
    "/api/v1/blockchain/info",
    "/api/v1/blockchain/height",
];

fn is_public_path(path: &str) -> bool {
    PUBLIC_PATH_PREFIXES
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{}/", prefix)))
}

/// Constant-time search for `presented` among the configured API keys. Returns its index.
///
/// # Security
/// Uses `subtle` to compare with every key and to select the index, so that neither the per-byte match length nor the index of the
/// matching key leaks through timing / early-exit behaviour. A plain
/// `Vec<String>::contains` (`String ==`) short-circuits on the first differing
/// byte, giving an attacker a prefix-length timing oracle for incremental key
/// recovery; this function does not.
fn matching_api_key(keys: &[String], presented: &str) -> Option<usize> {
    let presented_bytes = presented.as_bytes();
    let mut matched = u64::MAX;
    for (index, key) in (0u64..).zip(keys) {
        matched.conditional_assign(&index, key.as_bytes().ct_eq(presented_bytes));
    }
    usize::try_from(matched).ok().filter(|index| *index < keys.len())
}

impl<S, B> Transform<S, ServiceRequest> for ApiAuth
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error>,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Transform = ApiAuthMiddleware<S>;
    type InitError = ();
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ready(Ok(ApiAuthMiddleware {
            service,
            api_keys: self.api_keys.clone(),
            rate_limiter: self.rate_limiter.clone(),
            enabled: self.enabled,
        }))
    }
}

/// API authentication middleware service
pub struct ApiAuthMiddleware<S> {
    service: S,
    api_keys: Rc<Vec<String>>,
    rate_limiter: Arc<AuthRateLimiter>,
    enabled: bool,
}

impl<S, B> Service<ServiceRequest> for ApiAuthMiddleware<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error>,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Future =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>>>>;

    forward_ready!(service);

    fn call(&self, req: ServiceRequest) -> Self::Future {
        // Pass-through when auth is explicitly disabled. Operators that opt
        // into this path must also have pinned the server to a trusted
        // interface (the server's default is loopback-only).
        if !self.enabled {
            let fut = self.service.call(req);
            return Box::pin(async move {
                let res = fut.await?;
                Ok(res)
            });
        }

        // Skip authentication for OPTIONS requests (pre-flight CORS)
        if req.method() == actix_web::http::Method::OPTIONS {
            let fut = self.service.call(req);
            return Box::pin(async move {
                let res = fut.await?;
                Ok(res)
            });
        }

        // Skip authentication for documentation routes
        if req.path().starts_with("/swagger-ui") || req.path().starts_with("/api-docs") {
            let fut = self.service.call(req);
            return Box::pin(async move {
                let res = fut.await?;
                Ok(res)
            });
        }

        // Skip authentication for the public-by-design endpoints (liveness /
        // readiness probes and minimal read-only chain state). These must be
        // reachable without credentials for external monitoring.
        if is_public_path(req.path()) {
            let fut = self.service.call(req);
            return Box::pin(async move {
                let res = fut.await?;
                Ok(res)
            });
        }

        let client_ip = client_ip(
            req.peer_addr().map(|a| a.ip()),
            req.headers(),
            req.app_data::<web::Data<TrustedProxies>>(),
        )
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string());

        // Extract API key from Authorization header
        let auth_header = req.headers().get(header::AUTHORIZATION);

        let has_credentials = auth_header.is_some();

        let is_blocked = self.rate_limiter.is_blocked(&client_ip);

        // Which API key was presented, if it is a valid one
        let matching_key = match auth_header {
            // Nobody has used a key from this address, so do not even compare.
            _ if is_blocked && !self.rate_limiter.knows_any_key(&client_ip) => None,
            Some(auth) => {
                if let Ok(auth_str) = auth.to_str() {
                    // Support "Bearer <token>" format for API keys
                    let api_key = if auth_str.starts_with("Bearer ") {
                        auth_str.strip_prefix("Bearer ").unwrap_or(auth_str)
                    } else {
                        auth_str
                    };

                    // SECURITY: Authentication is mandatory - no bypass allowed.
                    // Constant-time comparison across all keys (no timing oracle).
                    matching_api_key(&self.api_keys, api_key)
                } else {
                    None
                }
            }
            None => None,
        };

        // Clients behind one proxy or NAT share an address, and strangers there must not be
        // able to lock key holders out. So a blocked address can still use a key that worked
        // there before the block. Any other key gets the same answer whether it is right or
        // wrong, so that guessing on is pointless.
        if let Some(key) = matching_key {
            if !is_blocked || self.rate_limiter.knows_key(&client_ip, key) {
                self.rate_limiter.remember_key(&client_ip, key);
                let fut = self.service.call(req);
                return Box::pin(fut);
            }
        }

        if is_blocked {
            warn!(
                "SECURITY: Blocked IP {} attempted authentication",
                client_ip
            );
            return Box::pin(async move {
                Err(AuthBlockedError {
                    block_duration_secs: 3600, // 1 hour default
                }
                .into())
            });
        }

        // Only a wrong key is a guess. Counting requests without a key would let anyone who
        // can reach the port block an address with five plain requests.
        if has_credentials {
            self.rate_limiter.record_failed_attempt(&client_ip);
        }
        warn!("Unauthorized API access attempt from {}", client_ip);
        Box::pin(async move { Err(ErrorUnauthorized("Invalid API key")) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{
        http::StatusCode,
        test::{call_service, init_service, try_call_service, TestRequest},
        App, HttpResponse,
    };

    async fn test_handler() -> HttpResponse {
        HttpResponse::Ok().body("success")
    }

    #[actix_web::test]
    async fn test_auth_middleware_valid_key() {
        let app = init_service(
            App::new()
                .wrap(ApiAuth::from_validated_keys(vec!["test-key".to_string()]))
                .route("/", web::get().to(test_handler)),
        )
        .await;

        let req = TestRequest::get()
            .uri("/")
            .insert_header((header::AUTHORIZATION, "Bearer test-key"))
            .to_request();

        let resp = call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[actix_web::test]
    async fn test_auth_middleware_invalid_key() {
        let app = init_service(
            App::new()
                .wrap(ApiAuth::from_validated_keys(vec!["test-key".to_string()]))
                .route("/", web::get().to(test_handler)),
        )
        .await;

        let req = TestRequest::get()
            .uri("/")
            .insert_header((header::AUTHORIZATION, "Bearer invalid-key"))
            .to_request();

        let status = match try_call_service(&app, req).await {
            Ok(resp) => resp.status(),
            Err(err) => err.error_response().status(),
        };
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[actix_web::test]
    async fn test_auth_middleware_swagger_no_key() {
        let app = init_service(
            App::new()
                .wrap(ApiAuth::from_validated_keys(vec!["test-key".to_string()]))
                .route("/swagger-ui/index.html", web::get().to(test_handler)),
        )
        .await;

        let req = TestRequest::get()
            .uri("/swagger-ui/index.html")
            .to_request();

        let resp = call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[actix_web::test]
    async fn test_auth_middleware_rejects_empty_keys() {
        // Test that empty API key list is rejected
        let result = ApiAuth::new(vec![]);
        assert!(result.is_err());
        assert_eq!(
            result.err().unwrap(),
            "At least one API key must be configured for security"
        );

        // Test that empty string keys are rejected
        let result = ApiAuth::new(vec!["".to_string()]);
        assert!(result.is_err());

        // Test that whitespace keys are rejected
        let result = ApiAuth::new(vec!["   ".to_string()]);
        assert!(result.is_err());
    }

    #[test]
    fn test_api_key_matches_constant_time_helper() {
        let keys = vec!["alpha-key".to_string(), "beta-key".to_string()];

        // Exact match against any configured key.
        assert_eq!(matching_api_key(&keys, "alpha-key"), Some(0));
        assert_eq!(matching_api_key(&keys, "beta-key"), Some(1));

        // Non-matches: wrong value, a prefix, and an extension of a key.
        assert_eq!(matching_api_key(&keys, "gamma-key"), None);
        assert_eq!(matching_api_key(&keys, "alpha"), None); // prefix must not match
        assert_eq!(matching_api_key(&keys, "alpha-key-extra"), None);
        assert_eq!(matching_api_key(&keys, ""), None);

        // Empty key set never authorizes.
        assert_eq!(matching_api_key(&[], "alpha-key"), None);
    }

    /// Clients behind one proxy or NAT share an address. Strangers must not be able to
    /// lock out key holders there, and guessing keys must still be limited.
    #[actix_web::test]
    async fn strangers_cannot_lock_out_key_holders() {
        let app = init_service(
            App::new()
                .wrap(ApiAuth::from_validated_keys(vec![
                    "test-key".to_string(),
                    "other-key".to_string(),
                ]))
                .route("/", web::get().to(test_handler))
                .route("/health", web::get().to(test_handler)),
        )
        .await;
        let status = |path: &'static str, key: Option<&'static str>| {
            let mut req = TestRequest::get()
                .uri(path)
                .peer_addr("203.0.113.9:1000".parse().unwrap());
            if let Some(key) = key {
                req = req.insert_header((header::AUTHORIZATION, format!("Bearer {key}")));
            }
            let call = try_call_service(&app, req.to_request());
            async move {
                match call.await {
                    Ok(resp) => resp.status(),
                    Err(err) => err.error_response().status(),
                }
            }
        };
        assert_eq!(status("/", Some("test-key")).await, StatusCode::OK);
        for _ in 0..20 {
            assert_eq!(status("/", None).await, StatusCode::UNAUTHORIZED);
        }
        for _ in 0..5 {
            assert_eq!(status("/", Some("guess")).await, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(status("/", Some("guess")).await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(status("/health", None).await, StatusCode::OK);
        assert_eq!(status("/", Some("test-key")).await, StatusCode::OK);
        // Never used from here before the block: a right guess must look like a wrong one.
        assert_eq!(status("/", Some("other-key")).await, StatusCode::TOO_MANY_REQUESTS);
        // A valid key does not clear the block for the guesser.
        assert_eq!(status("/", Some("guess")).await, StatusCode::TOO_MANY_REQUESTS);
    }

    #[actix_web::test]
    async fn test_no_auth_bypass() {
        // Ensure authentication cannot be bypassed
        let auth = ApiAuth::from_validated_keys(vec!["secure-key".to_string()]);

        let app = init_service(
            App::new()
                .wrap(auth)
                .route("/secure", web::get().to(test_handler)),
        )
        .await;

        // Request without auth header should fail
        let req = TestRequest::get().uri("/secure").to_request();

        let status = match try_call_service(&app, req).await {
            Ok(resp) => resp.status(),
            Err(err) => err.error_response().status(),
        };
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Request with wrong key should fail
        let req = TestRequest::get()
            .uri("/secure")
            .insert_header((header::AUTHORIZATION, "Bearer wrong-key"))
            .to_request();

        let status = match try_call_service(&app, req).await {
            Ok(resp) => resp.status(),
            Err(err) => err.error_response().status(),
        };
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}
