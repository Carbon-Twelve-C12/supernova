//! Secret Provider Trait and Core Types

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::RwLock;

/// Errors that can occur during secrets operations
#[derive(Debug, Error)]
pub enum SecretsError {
    #[error("Secret not found: {0}")]
    NotFound(String),

    #[error("Provider unavailable: {0}")]
    ProviderUnavailable(String),

    #[error("Authentication failed: {0}")]
    AuthenticationFailed(String),

    #[error("Permission denied: {0}")]
    PermissionDenied(String),

    #[error("Invalid secret format: {0}")]
    InvalidFormat(String),

    #[error("Connection error: {0}")]
    ConnectionError(String),

    #[error("Rotation failed: {0}")]
    RotationFailed(String),

    #[error("Configuration error: {0}")]
    ConfigurationError(String),

    #[error("Cache error: {0}")]
    CacheError(String),
}

/// A secret value with metadata
#[derive(Debug, Clone)]
pub struct SecretValue {
    /// The actual secret value
    pub value: String,
    /// Version identifier
    pub version: Option<String>,
    /// When the secret was created
    pub created_at: Option<u64>,
    /// When the secret expires (if applicable)
    pub expires_at: Option<u64>,
    /// Additional metadata
    pub metadata: HashMap<String, String>,
}

impl SecretValue {
    /// Create a new secret value
    pub fn new(value: String) -> Self {
        Self {
            value,
            version: None,
            created_at: None,
            expires_at: None,
            metadata: HashMap::new(),
        }
    }

    /// Create with version
    pub fn with_version(mut self, version: String) -> Self {
        self.version = Some(version);
        self
    }

    /// Check if the secret is expired
    pub fn is_expired(&self) -> bool {
        if let Some(expires_at) = self.expires_at {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            now >= expires_at
        } else {
            false
        }
    }
}

/// Configuration for secrets management
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretsConfig {
    /// Primary provider type
    pub primary_provider: ProviderType,
    /// Fallback provider type
    pub fallback_provider: Option<ProviderType>,
    /// Cache TTL in seconds
    pub cache_ttl_seconds: u64,
    /// Enable automatic rotation
    pub auto_rotation: bool,
    /// Rotation interval in seconds
    pub rotation_interval_seconds: u64,
    /// Vault configuration (if using Vault)
    pub vault: Option<VaultConfig>,
    /// AWS configuration (if using AWS)
    pub aws: Option<AwsConfig>,
}

impl Default for SecretsConfig {
    fn default() -> Self {
        Self {
            primary_provider: ProviderType::Environment,
            fallback_provider: None,
            cache_ttl_seconds: 300, // 5 minutes
            auto_rotation: false,
            rotation_interval_seconds: 86400, // 24 hours
            vault: None,
            aws: None,
        }
    }
}

/// Provider type enumeration
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderType {
    Vault,
    Aws,
    Environment,
}

/// HashiCorp Vault configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultConfig {
    /// Vault server address
    pub address: String,
    /// Authentication token (or path to token file)
    pub token: Option<String>,
    /// Token file path
    pub token_file: Option<String>,
    /// AppRole role ID
    pub role_id: Option<String>,
    /// AppRole secret ID
    pub secret_id: Option<String>,
    /// Kubernetes auth role
    pub kubernetes_role: Option<String>,
    /// Secret engine mount path
    pub mount_path: String,
    /// Namespace (for Vault Enterprise)
    pub namespace: Option<String>,
    /// TLS verification
    pub tls_verify: bool,
    /// CA certificate path
    pub ca_cert: Option<String>,
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            address: "http://127.0.0.1:8200".to_string(),
            token: None,
            token_file: None,
            role_id: None,
            secret_id: None,
            kubernetes_role: None,
            mount_path: "secret".to_string(),
            namespace: None,
            tls_verify: true,
            ca_cert: None,
        }
    }
}

/// AWS Secrets Manager configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AwsConfig {
    /// AWS region
    pub region: String,
    /// Access key ID (optional, uses default credential chain if not set)
    pub access_key_id: Option<String>,
    /// Secret access key
    pub secret_access_key: Option<String>,
    /// IAM role ARN to assume
    pub role_arn: Option<String>,
    /// Secret name prefix
    pub prefix: Option<String>,
    /// Endpoint URL (for LocalStack testing)
    pub endpoint_url: Option<String>,
}

impl Default for AwsConfig {
    fn default() -> Self {
        Self {
            region: "us-east-1".to_string(),
            access_key_id: None,
            secret_access_key: None,
            role_arn: None,
            prefix: None,
            endpoint_url: None,
        }
    }
}

/// Trait for secret providers
#[async_trait]
pub trait SecretProvider: Send + Sync {
    /// Get a secret by key
    async fn get_secret(&self, key: &str) -> Result<SecretValue, SecretsError>;

    /// Set a secret (if supported)
    async fn set_secret(&self, key: &str, value: &str) -> Result<(), SecretsError>;

    /// Delete a secret (if supported)
    async fn delete_secret(&self, key: &str) -> Result<(), SecretsError>;

    /// List available secrets (if supported)
    async fn list_secrets(&self) -> Result<Vec<String>, SecretsError>;

    /// Check if provider is healthy
    async fn health_check(&self) -> Result<bool, SecretsError>;

    /// Get provider name
    fn provider_name(&self) -> &str;
}

/// Cached secret entry
struct CachedSecret {
    value: SecretValue,
    cached_at: Instant,
    ttl: Duration,
}

impl CachedSecret {
    fn is_valid(&self) -> bool {
        self.cached_at.elapsed() < self.ttl
    }
}

/// Main secrets manager that handles provider selection and caching
pub struct SecretsManager {
    config: SecretsConfig,
    primary: Arc<dyn SecretProvider>,
    fallback: Option<Arc<dyn SecretProvider>>,
    cache: Arc<RwLock<HashMap<String, CachedSecret>>>,
    cache_ttl: Duration,
}

impl SecretsManager {
    /// Create a new secrets manager with the given providers
    pub fn new(
        config: SecretsConfig,
        primary: Arc<dyn SecretProvider>,
        fallback: Option<Arc<dyn SecretProvider>>,
    ) -> Self {
        let cache_ttl = Duration::from_secs(config.cache_ttl_seconds);
        Self {
            config,
            primary,
            fallback,
            cache: Arc::new(RwLock::new(HashMap::new())),
            cache_ttl,
        }
    }

    /// Get a secret, using cache if available
    pub async fn get(&self, key: &str) -> Result<SecretValue, SecretsError> {
        // Check cache first
        {
            let cache = self.cache.read().await;
            if let Some(cached) = cache.get(key) {
                if cached.is_valid() && !cached.value.is_expired() {
                    tracing::debug!("Secret '{}' retrieved from cache", key);
                    return Ok(cached.value.clone());
                }
            }
        }

        // Try primary provider
        let result = self.primary.get_secret(key).await;

        match result {
            Ok(secret) => {
                self.cache_secret(key, secret.clone()).await;
                Ok(secret)
            }
            Err(e) => {
                tracing::warn!(
                    "Primary provider ({}) failed for '{}': {}",
                    self.primary.provider_name(),
                    key,
                    e
                );

                // Try fallback if available
                if let Some(ref fallback) = self.fallback {
                    match fallback.get_secret(key).await {
                        Ok(secret) => {
                            tracing::info!(
                                "Fallback provider ({}) succeeded for '{}'",
                                fallback.provider_name(),
                                key
                            );
                            self.cache_secret(key, secret.clone()).await;
                            Ok(secret)
                        }
                        Err(fallback_err) => {
                            tracing::error!(
                                "Fallback provider ({}) also failed for '{}': {}",
                                fallback.provider_name(),
                                key,
                                fallback_err
                            );
                            Err(e) // Return original error
                        }
                    }
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Get a secret as a string, with a default value if not found
    pub async fn get_or_default(&self, key: &str, default: &str) -> String {
        self.get(key)
            .await
            .map(|s| s.value)
            .unwrap_or_else(|_| default.to_string())
    }

    /// Set a secret
    pub async fn set(&self, key: &str, value: &str) -> Result<(), SecretsError> {
        self.primary.set_secret(key, value).await?;

        // Invalidate cache
        let mut cache = self.cache.write().await;
        cache.remove(key);

        Ok(())
    }

    /// Delete a secret
    pub async fn delete(&self, key: &str) -> Result<(), SecretsError> {
        self.primary.delete_secret(key).await?;

        // Invalidate cache
        let mut cache = self.cache.write().await;
        cache.remove(key);

        Ok(())
    }

    /// Clear the cache
    pub async fn clear_cache(&self) {
        let mut cache = self.cache.write().await;
        cache.clear();
        tracing::debug!("Secrets cache cleared");
    }

    /// Invalidate a specific cached secret
    pub async fn invalidate(&self, key: &str) {
        let mut cache = self.cache.write().await;
        cache.remove(key);
    }

    /// Health check for all providers
    pub async fn health_check(&self) -> Result<bool, SecretsError> {
        let primary_healthy = self.primary.health_check().await?;

        if let Some(ref fallback) = self.fallback {
            let fallback_healthy = fallback.health_check().await.unwrap_or(false);
            Ok(primary_healthy || fallback_healthy)
        } else {
            Ok(primary_healthy)
        }
    }

    /// Get configuration
    pub fn config(&self) -> &SecretsConfig {
        &self.config
    }

    /// Cache a secret
    async fn cache_secret(&self, key: &str, value: SecretValue) {
        let mut cache = self.cache.write().await;
        cache.insert(
            key.to_string(),
            CachedSecret {
                value,
                cached_at: Instant::now(),
                ttl: self.cache_ttl,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockProvider {
        secrets: HashMap<String, String>,
    }

    impl MockProvider {
        fn new() -> Self {
            let mut secrets = HashMap::new();
            secrets.insert("test_key".to_string(), "test_value".to_string());
            Self { secrets }
        }
    }

    #[async_trait]
    impl SecretProvider for MockProvider {
        async fn get_secret(&self, key: &str) -> Result<SecretValue, SecretsError> {
            self.secrets
                .get(key)
                .map(|v| SecretValue::new(v.clone()))
                .ok_or_else(|| SecretsError::NotFound(key.to_string()))
        }

        async fn set_secret(&self, _key: &str, _value: &str) -> Result<(), SecretsError> {
            Ok(())
        }

        async fn delete_secret(&self, _key: &str) -> Result<(), SecretsError> {
            Ok(())
        }

        async fn list_secrets(&self) -> Result<Vec<String>, SecretsError> {
            Ok(self.secrets.keys().cloned().collect())
        }

        async fn health_check(&self) -> Result<bool, SecretsError> {
            Ok(true)
        }

        fn provider_name(&self) -> &str {
            "mock"
        }
    }

    #[tokio::test]
    async fn test_secrets_manager_get() {
        let config = SecretsConfig::default();
        let provider = Arc::new(MockProvider::new());
        let manager = SecretsManager::new(config, provider, None);

        let secret = manager.get("test_key").await.unwrap();
        assert_eq!(secret.value, "test_value");
    }

    #[tokio::test]
    async fn test_secrets_manager_cache() {
        let config = SecretsConfig::default();
        let provider = Arc::new(MockProvider::new());
        let manager = SecretsManager::new(config, provider, None);

        // First call - fetches from provider
        let _ = manager.get("test_key").await.unwrap();

        // Second call - should use cache
        let secret = manager.get("test_key").await.unwrap();
        assert_eq!(secret.value, "test_value");
    }

    #[tokio::test]
    async fn test_secrets_manager_not_found() {
        let config = SecretsConfig::default();
        let provider = Arc::new(MockProvider::new());
        let manager = SecretsManager::new(config, provider, None);

        let result = manager.get("nonexistent").await;
        assert!(matches!(result, Err(SecretsError::NotFound(_))));
    }

    #[tokio::test]
    async fn test_get_or_default() {
        let config = SecretsConfig::default();
        let provider = Arc::new(MockProvider::new());
        let manager = SecretsManager::new(config, provider, None);

        let value = manager.get_or_default("nonexistent", "default").await;
        assert_eq!(value, "default");

        let value = manager.get_or_default("test_key", "default").await;
        assert_eq!(value, "test_value");
    }
}
