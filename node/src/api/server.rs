//! API server implementation
//!
//! This module implements the HTTP server for the supernova API,
//! handling requests, routing, and middleware.

use actix_cors::Cors;
use actix_web::{dev::Server, middleware, web, App, HttpServer};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::Arc;
use tracing::{error, info, warn};
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use super::client_ip::TrustedProxies;
use super::docs::ApiDoc;
use super::middleware::auth::ApiAuth;
use super::middleware::auth_rate_limiter::{AuthRateLimiter, AuthRateLimiterConfig};
use super::middleware::rate_limiting;
use super::routes;
use crate::api::rate_limiter::ApiRateLimiter;
use crate::api_facade::ApiFacade;
use crate::metrics::ApiMetrics;
use crate::node::Node;

/// Minimum acceptable API key length. Short keys are both guessable and
/// indicative of placeholder/test configuration that must not reach prod.
const MIN_API_KEY_LEN: usize = 32;
/// Lowercase substrings that mark a key as an obvious placeholder and must
/// be rejected. The input is lowercased before comparison, so case variants
/// like `Change-Me-…` / `REPLACE-ME-…` / `Example-…` are caught too — a
/// byte-exact check was trivially bypassed by case-swapping README strings.
pub(crate) const PLACEHOLDER_KEY_MARKERS: &[&str] = &[
    "change-me",
    "changeme",
    "replace-me",
    "replaceme",
    "replace_with",
    "replace",
    "placeholder",
    "example",
    "default",
    "test",
    "secret",
    "demo",
    // Written by earlier versions of the MCP server's config generator.
    "before_start",
];

/// Configuration options for the API server.
///
/// `deny_unknown_fields` is set deliberately. The `config` crate otherwise
/// silently drops unknown TOML keys, which previously let operators believe
/// their `authentication_required = false` / `rate_limit_per_minute = 60`
/// entries were taking effect when in fact `ApiConfig::default()` (with
/// `enable_auth = true`) was. Failing loud on field-name drift surfaces the
/// problem at startup instead of after auth has silently re-enabled.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiConfig {
    /// Bind address for the API server
    pub bind_address: String,
    /// Port for the API server
    pub port: u16,
    /// Enable OpenAPI documentation
    pub enable_docs: bool,
    /// CORS allowed origins
    pub cors_allowed_origins: Vec<String>,
    /// Rate limiting settings (requests per minute)
    pub rate_limit: Option<u32>,
    /// Enable authentication
    pub enable_auth: bool,
    /// API keys (only used if enable_auth is true; never serialized in responses)
    #[serde(default, skip_serializing)]
    pub api_keys: Option<Vec<String>>,
    /// Reverse proxies (addresses or ranges such as `172.18.0.0/16`) whose `X-Real-IP`
    /// header gives the client's address. Loopback is always trusted. Without this, all
    /// clients of a proxy in another container share one rate limit.
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    /// Detailed logging
    pub detailed_logging: bool,
    /// Maximum JSON payload size in megabytes
    pub max_json_payload_size: usize,
    /// Request timeout in seconds
    pub request_timeout: u64,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            // SECURITY: loopback-only by default; operators must explicitly
            // opt into public exposure via configuration. Binding on 0.0.0.0
            // by default previously combined with absent authentication to
            // expose privileged RPC to the LAN.
            bind_address: "127.0.0.1".to_string(),
            port: 8080,
            enable_docs: true,
            // SECURITY: no cross-origin access by default. Previously
            // defaulted to `["*"]` and the middleware also hard-coded
            // `allow_any_origin()`, which let any website in a browser
            // talk to the RPC. Operators must explicitly list trusted
            // origins (e.g. their dashboard / explorer domain).
            cors_allowed_origins: Vec::new(),
            rate_limit: Some(100),
            enable_auth: true,
            // SECURITY: no default API key. Earlier revisions shipped a
            // hard-coded `CHANGE-ME-IN-PRODUCTION-*` placeholder key that
            // only warned on startup — operators who skipped the warning
            // ran production with a known credential. The server now
            // refuses to start unless the operator supplies a real key.
            api_keys: None,
            trusted_proxies: Vec::new(),
            detailed_logging: true,
            // `submitblock` carries a block of up to 16 MiB as hex (32 MiB). A lower limit
            // refuses the miner's own full blocks.
            max_json_payload_size: 36,
            request_timeout: 30,      // 30 seconds
        }
    }
}

/// Validate an API-key list. Returns an `io::Error` describing the first
/// offending key so misconfigurations surface at startup rather than serve
/// requests with weak or placeholder credentials.
fn validate_api_keys(keys: &[String]) -> std::io::Result<()> {
    if keys.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "API authentication is enabled but no API keys are configured. \
             Set api_keys to one or more operator-generated secrets of at \
             least 32 characters before starting.",
        ));
    }
    for key in keys {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "API key is empty or whitespace-only",
            ));
        }
        // Reject keys with surrounding whitespace. Validation operates on
        // the trimmed form but the stored key — the one `ApiAuth` compares
        // against the Bearer-stripped header — is the raw form. A padded
        // key would pass every check here and then silently 401 every
        // client request (clients don't send padded Authorization values).
        // Failing loud at startup is strictly better than the silent
        // auth-always-fails mode.
        if key.len() != trimmed.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "API key has surrounding whitespace. Remove leading/trailing \
                 spaces or newlines — the raw TOML value is compared byte-\
                 for-byte against client Authorization headers.",
            ));
        }
        if trimmed.len() < MIN_API_KEY_LEN {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "API key must be at least {} characters long (found {})",
                    MIN_API_KEY_LEN,
                    trimmed.len()
                ),
            ));
        }
        let lowered = trimmed.to_ascii_lowercase();
        if PLACEHOLDER_KEY_MARKERS
            .iter()
            .any(|marker| lowered.contains(marker))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "API key appears to be a placeholder (contains one of {:?}). \
                     Generate a real operator secret before starting.",
                    PLACEHOLDER_KEY_MARKERS
                ),
            ));
        }
    }
    Ok(())
}

/// Build a CORS middleware from the configured allow-list.
///
/// * empty list — returns the `Cors::default()` layer, which has no allowed
///   origins / methods / headers and therefore blocks all cross-origin
///   requests (browsers enforce same-origin when no permissive CORS headers
///   come back). Same-origin requests still work.
/// * contains `"*"` — any origin is allowed but credentials are *not* sent
///   along, per the CORS spec (`Access-Control-Allow-Credentials` must be
///   `false` whenever the origin is `*`). A loud warning is emitted.
/// * explicit origins — each is registered individually.
fn build_cors(allowed_origins: &[String]) -> Cors {
    if allowed_origins.is_empty() {
        return Cors::default();
    }
    let mut cors = Cors::default()
        .allowed_methods(vec!["GET", "POST", "PUT", "DELETE", "OPTIONS"])
        .allowed_headers(vec!["Content-Type", "Authorization", "Accept", "X-Requested-With"])
        .max_age(3600);

    if allowed_origins.iter().any(|origin| origin == "*") {
        warn!(
            "API CORS is configured to allow ANY origin (`*`). Credentials \
             are disabled for safety; prefer an explicit allow-list."
        );
        // actix-cors semantics: `send_wildcard()` alone is a no-op because
        // `Cors::default()` starts with `allowed_origins = Some(empty_set)`.
        // Promoting to the `All` arm requires `allow_any_origin()`; without
        // it every cross-origin request is rejected with `OriginNotAllowed`,
        // silently breaking the documented `["*"]` escape hatch.
        cors = cors.allow_any_origin().send_wildcard();
    } else {
        for origin in allowed_origins {
            cors = cors.allowed_origin(origin);
        }
    }
    cors
}

/// API server
pub struct ApiServer {
    /// Node facade (thread-safe)
    node_facade: Arc<ApiFacade>,
    /// Server configuration
    config: ApiConfig,
    /// Bind address
    bind_address: String,
    /// Port
    port: u16,
    /// API metrics
    metrics: Arc<ApiMetrics>,
}

impl ApiServer {
    /// Create a new API server instance from the operator's configuration.
    ///
    /// Takes the full [`ApiConfig`] so callers cannot forget to wire
    /// bind address, auth, or CORS settings — a previous signature that
    /// accepted only `&str` / `u16` combined with `ApiServer::new` storing
    /// `ApiConfig::default()` meant the operator's `[api]` TOML was
    /// silently dropped: with the secure default (`api_keys = None,
    /// enable_auth = true`), startup always failed closed with no keys
    /// configured, and every deployment lost its API on upgrade.
    ///
    /// Returns an error if the underlying `ApiFacade` cannot be constructed
    /// (e.g. a missing wallet manager whose fallback initialization fails).
    pub fn new(node: Arc<Node>, config: ApiConfig) -> Result<Self, crate::node::NodeError> {
        let node_facade = Arc::new(ApiFacade::new(&node)?);
        let bind_address = config.bind_address.clone();
        let port = config.port;

        Ok(Self {
            node_facade,
            config,
            bind_address,
            port,
            metrics: Arc::new(ApiMetrics::new()),
        })
    }

    /// Override the API configuration after construction.
    ///
    /// Rarely needed now that [`ApiServer::new`] accepts the full
    /// [`ApiConfig`]; kept for callers that construct the server and then
    /// adjust settings (e.g. test harnesses).
    pub fn with_config(mut self, config: ApiConfig) -> Self {
        self.bind_address = config.bind_address.clone();
        self.port = config.port;
        self.config = config;
        self
    }

    /// Start the API server
    pub async fn start(self) -> std::io::Result<Server> {
        let node_data = web::Data::new(self.node_facade);
        let metrics_data = web::Data::new(self.metrics.clone());
        let config = self.config.clone();
        let rate_limit = config.rate_limit.unwrap_or(100);

        // Validate API key configuration fail-closed. An enable_auth=true
        // config with missing or placeholder keys is a production foot-gun
        // and must refuse to start.
        let validated_keys: Option<Vec<String>> = if config.enable_auth {
            let keys = config.api_keys.clone().unwrap_or_default();
            if let Err(err) = validate_api_keys(&keys) {
                error!("SECURITY: refusing to start API server: {}", err);
                return Err(err);
            }
            Some(keys)
        } else {
            warn!(
                "API authentication is DISABLED. This is only acceptable on \
                 trusted, loopback-only deployments."
            );
            None
        };

        let trusted_proxies = web::Data::new(
            TrustedProxies::parse(&config.trusted_proxies).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("api.trusted_proxies: {e}"),
                )
            })?,
        );
        let allowed_origins = config.cors_allowed_origins.clone();
        let enable_docs = config.enable_docs;
        let max_json_payload_bytes = config
            .max_json_payload_size
            .max(1)
            .saturating_mul(1024 * 1024);

        // Create OpenAPI documentation
        let openapi = ApiDoc::openapi();

        // Calculate socket address. A malformed bind_address falls back to
        // loopback — the safer choice — but still emits a warning so the
        // misconfig is visible in logs.
        let socket_addr = SocketAddr::new(
            IpAddr::from_str(&self.bind_address).unwrap_or_else(|e| {
                warn!(
                    "Failed to parse bind_address '{}': {}. Falling back to 127.0.0.1",
                    self.bind_address, e
                );
                IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 1))
            }),
            self.port,
        );

        // SECURITY: refuse to expose an unauthenticated API server on a
        // non-loopback network interface.
        if !config.enable_auth && !socket_addr.ip().is_loopback() {
            let err = std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "Refusing to start unauthenticated API server on non-loopback address {}",
                    socket_addr.ip()
                ),
            );
            error!("SECURITY: {}", err);
            return Err(err);
        }

        info!("Starting API server on {}", socket_addr);
        if validated_keys.is_some() {
            info!("API authentication is ENABLED");
        }
        if allowed_origins.is_empty() {
            info!("CORS disabled — same-origin requests only");
        } else {
            info!("CORS allowed origins: {:?}", allowed_origins);
        }

        // A single shared rate limiter across all workers. Built outside the
        // factory closure because actix-web spawns the closure once per
        // worker, and each call to `AuthRateLimiter::new` allocates a fresh
        // `failed_attempts` map — per-worker isolation would multiply the
        // brute-force ceiling by the worker count.
        let auth_rate_limiter =
            Arc::new(AuthRateLimiter::new(AuthRateLimiterConfig::default()));

        // A single shared JSON-RPC rate limiter across all workers, for the
        // same reason as `auth_rate_limiter` above: the factory closure runs
        // once per worker, and a per-worker limiter would multiply every
        // per-IP / per-endpoint / concurrency ceiling by the worker count.
        // The `handle_jsonrpc` / `handle_jsonrpc_batch` handlers extract this
        // as `web::Data<Arc<ApiRateLimiter>>`; without registering it here,
        // actix data extraction fails and every POST to `/` returns 500.
        let api_rate_limiter_inner = Arc::new(ApiRateLimiter::new());
        let _api_rl_cleanup = api_rate_limiter_inner.spawn_cleanup_task();
        let api_rate_limiter = web::Data::new(api_rate_limiter_inner);

        // SECURITY (W2-08): Periodically evict expired AuthRateLimiter entries
        // so credential-stuffing sweeps cannot grow `failed_attempts` unboundedly.
        {
            let auth_rl_cleanup = Arc::clone(&auth_rate_limiter);
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
                interval.tick().await;
                loop {
                    interval.tick().await;
                    auth_rl_cleanup.cleanup();
                }
            });
        }

        // SECURITY (W2-08): Construct a single shared REST `RateLimiter` outside
        // `HttpServer::new` so all Actix workers share one `Arc<RateLimiterState>`
        // instead of multiplying the per-IP limit by the worker count.
        let rest_rate_limiter = rate_limiting::RateLimiter::new(rate_limit);

        let env_data = web::Data::new(node_data.environmental());

        // Set up the HTTP server. The factory closure is invoked per worker;
        // middleware values must be freshly constructed each call because
        // actix-cors' `Cors` and our `ApiAuth` are not `Clone`. The
        // middleware stack has a fixed shape across both `enable_auth`
        // states (we install `ApiAuth::disabled()` when auth is off) so
        // the App type stays homogeneous and avoids conditional `.boxed()`.
        let server = HttpServer::new(move || {
            let auth = match &validated_keys {
                Some(keys) => ApiAuth::from_validated_keys_with_rate_limiter(
                    keys.clone(),
                    auth_rate_limiter.clone(),
                ),
                None => ApiAuth::disabled_with_rate_limiter(auth_rate_limiter.clone()),
            };

            let app = App::new()
                .app_data(node_data.clone())
                .app_data(trusted_proxies.clone())
                .app_data(env_data.clone())
                .app_data(metrics_data.clone())
                .app_data(api_rate_limiter.clone())
                // Configure JSON extractor limits from ApiConfig (supports PQC txs & submitblock)
                .app_data(web::JsonConfig::default().limit(max_json_payload_bytes))
                .wrap(middleware::Compress::default())
                .wrap(
                    middleware::DefaultHeaders::new()
                        .add(("X-Version", "1.0"))
                        .add(("X-Frame-Options", "DENY"))
                        .add(("X-Content-Type-Options", "nosniff"))
                        .add(("X-XSS-Protection", "1; mode=block")),
                )
                .wrap(middleware::NormalizePath::new(
                    middleware::TrailingSlash::Trim,
                ))
                // Auth sits inside CORS so that 401 responses still carry
                // the CORS headers a browser needs to interpret the
                // failure. ApiAuth internally bypasses OPTIONS preflights
                // and the public-path allow-list.
                .wrap(auth)
                .wrap(build_cors(&allowed_origins))
                .wrap(middleware::Logger::default())
                .wrap(rest_rate_limiter.clone())
                .configure(routes::configure);

            if enable_docs {
                app.service(
                    SwaggerUi::new("/swagger-ui/{_:.*}")
                        .url("/api-docs/openapi.json", openapi.clone())
                        .config(utoipa_swagger_ui::Config::default()),
                )
            } else {
                app
            }
        })
        .client_request_timeout(std::time::Duration::from_secs(config.request_timeout))
        .bind(socket_addr)?
        .run();

        info!("API server started on {}", socket_addr);

        Ok(server)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_api_config_default_is_safe() {
        let config = ApiConfig::default();
        assert_eq!(config.bind_address, "127.0.0.1");
        assert_eq!(config.port, 8080);
        assert!(config.enable_docs);
        assert!(
            config.cors_allowed_origins.is_empty(),
            "Default CORS must be empty — operators must opt into origins"
        );
        assert_eq!(config.rate_limit, Some(100));
        assert!(config.enable_auth, "Authentication must default to on");
        assert!(
            config.api_keys.is_none(),
            "No default API key may be shipped — operators must configure one"
        );
    }

    #[test]
    fn test_validate_api_keys_rejects_empty() {
        assert!(validate_api_keys(&[]).is_err());
    }

    #[test]
    fn test_validate_api_keys_rejects_whitespace() {
        assert!(validate_api_keys(&["   ".to_string()]).is_err());
    }

    #[test]
    fn test_validate_api_keys_rejects_short() {
        // 31-char key — one below the minimum.
        assert!(validate_api_keys(&["a".repeat(31)]).is_err());
    }

    #[test]
    fn test_validate_api_keys_rejects_surrounding_whitespace() {
        // A key whose trimmed form passes every other check is still
        // rejected if it has padding — the stored raw form would never
        // match the Bearer-stripped header and auth would silently fail.
        let core: String = (0..40).map(|i| ((b'a' + (i as u8 % 26)) as char)).collect();
        for padded in [
            format!(" {}", core),
            format!("{} ", core),
            format!("  {}  ", core),
            format!("\t{}", core),
            format!("{}\n", core),
        ] {
            assert!(
                validate_api_keys(&[padded.clone()]).is_err(),
                "padded key {:?} must be rejected",
                padded
            );
        }
    }

    #[test]
    fn test_validate_api_keys_rejects_placeholder() {
        // Case variants of every marker must all be rejected — the prior
        // byte-exact check only caught `CHANGE-ME` and `changeme`, so a
        // simple case-swap of any other placeholder slipped through.
        let placeholder_prefixes = [
            "SET_32_BYTE_HEX_API_KEY_BEFORE_START",
            "CHANGE-ME-",
            "change-me-",
            "Change-Me-",
            "REPLACE-ME-",
            "ReplaceMe-",
            "CHANGEME-",
            "Example-",
            "EXAMPLE-",
            "Default-",
            "TEST-",
            "Secret-",
            "DEMO-",
        ];
        for prefix in &placeholder_prefixes {
            let k = format!("{}{}", prefix, "x".repeat(40));
            assert!(
                validate_api_keys(&[k.clone()]).is_err(),
                "placeholder `{}` should be rejected",
                k
            );
        }
    }

    #[test]
    fn test_validate_api_keys_accepts_real_key() {
        // 64-char non-placeholder key.
        let k: String = (0..64).map(|i| ((b'a' + (i as u8 % 26)) as char)).collect();
        assert!(validate_api_keys(&[k]).is_ok());
    }

    #[test]
    fn test_api_config_serialization_omits_api_keys() {
        let mut config = ApiConfig::default();
        let secret_key = "super_real_high_entropy_key_0123456789abcdef".to_string();
        config.api_keys = Some(vec![secret_key.clone()]);
        let serialized = serde_json::to_string(&config).expect("serialize ApiConfig");
        assert!(
            !serialized.contains(&secret_key) && !serialized.contains("api_keys"),
            "ApiConfig serialization must never leak api_keys: {}",
            serialized
        );
    }
}
