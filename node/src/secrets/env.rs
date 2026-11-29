//! Environment Variable Secret Provider
//!
//! Provides secrets from environment variables with optional prefix support.
//! This is the fallback provider and is always available.

use super::provider::{SecretProvider, SecretValue, SecretsError};
use async_trait::async_trait;
use std::collections::HashMap;
use std::env;
use std::sync::RwLock;

/// Environment variable secret provider
pub struct EnvProvider {
    /// Optional prefix for environment variable names
    prefix: Option<String>,
    /// Optional local overrides (for testing)
    overrides: RwLock<HashMap<String, String>>,
}

impl EnvProvider {
    /// Create a new environment provider
    pub fn new() -> Self {
        Self {
            prefix: None,
            overrides: RwLock::new(HashMap::new()),
        }
    }

    /// Create with a prefix
    pub fn with_prefix(prefix: &str) -> Self {
        Self {
            prefix: Some(prefix.to_string()),
            overrides: RwLock::new(HashMap::new()),
        }
    }

    /// Get the environment variable name for a key
    fn env_var_name(&self, key: &str) -> String {
        // Convert key to uppercase and replace special characters
        let normalized = key.to_uppercase().replace(['-', '.', '/'], "_");

        match &self.prefix {
            Some(prefix) => format!("{}_{}", prefix.to_uppercase(), normalized),
            None => normalized,
        }
    }

    /// Add a local override (useful for testing)
    pub fn set_override(&self, key: &str, value: &str) {
        if let Ok(mut overrides) = self.overrides.write() {
            overrides.insert(key.to_string(), value.to_string());
        }
    }

    /// Remove a local override
    pub fn remove_override(&self, key: &str) {
        if let Ok(mut overrides) = self.overrides.write() {
            overrides.remove(key);
        }
    }

    /// Clear all local overrides
    pub fn clear_overrides(&self) {
        if let Ok(mut overrides) = self.overrides.write() {
            overrides.clear();
        }
    }
}

impl Default for EnvProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl SecretProvider for EnvProvider {
    async fn get_secret(&self, key: &str) -> Result<SecretValue, SecretsError> {
        // Check overrides first
        if let Ok(overrides) = self.overrides.read() {
            if let Some(value) = overrides.get(key) {
                return Ok(SecretValue::new(value.clone()));
            }
        }

        // Then check environment variables
        let env_var = self.env_var_name(key);

        match env::var(&env_var) {
            Ok(value) => {
                tracing::debug!("Secret '{}' loaded from env var '{}'", key, env_var);
                Ok(SecretValue::new(value))
            }
            Err(env::VarError::NotPresent) => {
                Err(SecretsError::NotFound(format!(
                    "Environment variable '{}' not set",
                    env_var
                )))
            }
            Err(env::VarError::NotUnicode(_)) => {
                Err(SecretsError::InvalidFormat(format!(
                    "Environment variable '{}' contains invalid UTF-8",
                    env_var
                )))
            }
        }
    }

    async fn set_secret(&self, key: &str, value: &str) -> Result<(), SecretsError> {
        // We can only set local overrides, not actual environment variables
        // For actual env vars, users must set them externally
        if let Ok(mut overrides) = self.overrides.write() {
            overrides.insert(key.to_string(), value.to_string());
            Ok(())
        } else {
            Err(SecretsError::ProviderUnavailable(
                "Failed to acquire write lock".to_string(),
            ))
        }
    }

    async fn delete_secret(&self, key: &str) -> Result<(), SecretsError> {
        // We can only delete local overrides
        if let Ok(mut overrides) = self.overrides.write() {
            overrides.remove(key);
            Ok(())
        } else {
            Err(SecretsError::ProviderUnavailable(
                "Failed to acquire write lock".to_string(),
            ))
        }
    }

    async fn list_secrets(&self) -> Result<Vec<String>, SecretsError> {
        // List environment variables that match our prefix
        let prefix_upper = self
            .prefix
            .as_ref()
            .map(|p| format!("{}_", p.to_uppercase()));

        let secrets: Vec<String> = env::vars()
            .filter_map(|(k, _)| {
                if let Some(ref prefix) = prefix_upper {
                    if k.starts_with(prefix) {
                        Some(k[prefix.len()..].to_lowercase().replace('_', "-"))
                    } else {
                        None
                    }
                } else {
                    // Without a prefix, we can't reliably list secrets
                    None
                }
            })
            .collect();

        // Also include overrides
        if let Ok(overrides) = self.overrides.read() {
            let mut all_secrets = secrets;
            for key in overrides.keys() {
                if !all_secrets.contains(key) {
                    all_secrets.push(key.clone());
                }
            }
            Ok(all_secrets)
        } else {
            Ok(secrets)
        }
    }

    async fn health_check(&self) -> Result<bool, SecretsError> {
        // Environment provider is always healthy
        Ok(true)
    }

    fn provider_name(&self) -> &str {
        "environment"
    }
}

/// Helper functions for common secret patterns
impl EnvProvider {
    /// Get a secret, falling back to a default value
    pub async fn get_or_default(&self, key: &str, default: &str) -> String {
        self.get_secret(key)
            .await
            .map(|s| s.value)
            .unwrap_or_else(|_| default.to_string())
    }

    /// Get a secret as an integer
    pub async fn get_int(&self, key: &str) -> Result<i64, SecretsError> {
        let value = self.get_secret(key).await?;
        value.value.parse::<i64>().map_err(|e| {
            SecretsError::InvalidFormat(format!("Cannot parse '{}' as integer: {}", key, e))
        })
    }

    /// Get a secret as a boolean
    pub async fn get_bool(&self, key: &str) -> Result<bool, SecretsError> {
        let value = self.get_secret(key).await?;
        match value.value.to_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            _ => Err(SecretsError::InvalidFormat(format!(
                "Cannot parse '{}' as boolean",
                key
            ))),
        }
    }

    /// Get a secret as a list (comma-separated)
    pub async fn get_list(&self, key: &str) -> Result<Vec<String>, SecretsError> {
        let value = self.get_secret(key).await?;
        Ok(value
            .value
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_env_var_name_no_prefix() {
        let provider = EnvProvider::new();
        assert_eq!(provider.env_var_name("api-key"), "API_KEY");
        assert_eq!(provider.env_var_name("database.password"), "DATABASE_PASSWORD");
        assert_eq!(provider.env_var_name("secret/key"), "SECRET_KEY");
    }

    #[test]
    fn test_env_var_name_with_prefix() {
        let provider = EnvProvider::with_prefix("SUPERNOVA");
        assert_eq!(provider.env_var_name("api-key"), "SUPERNOVA_API_KEY");
    }

    #[tokio::test]
    async fn test_override_secret() {
        let provider = EnvProvider::new();
        provider.set_override("test_key", "test_value");

        let secret = provider.get_secret("test_key").await.unwrap();
        assert_eq!(secret.value, "test_value");
    }

    #[tokio::test]
    async fn test_get_or_default() {
        let provider = EnvProvider::new();

        let value = provider.get_or_default("nonexistent_key_12345", "default").await;
        assert_eq!(value, "default");

        provider.set_override("existing_key", "actual_value");
        let value = provider.get_or_default("existing_key", "default").await;
        assert_eq!(value, "actual_value");
    }

    #[tokio::test]
    async fn test_get_int() {
        let provider = EnvProvider::new();
        provider.set_override("int_key", "42");

        let value = provider.get_int("int_key").await.unwrap();
        assert_eq!(value, 42);
    }

    #[tokio::test]
    async fn test_get_bool() {
        let provider = EnvProvider::new();

        provider.set_override("bool_true", "true");
        assert!(provider.get_bool("bool_true").await.unwrap());

        provider.set_override("bool_false", "false");
        assert!(!provider.get_bool("bool_false").await.unwrap());

        provider.set_override("bool_yes", "yes");
        assert!(provider.get_bool("bool_yes").await.unwrap());
    }

    #[tokio::test]
    async fn test_get_list() {
        let provider = EnvProvider::new();
        provider.set_override("list_key", "a, b, c, d");

        let list = provider.get_list("list_key").await.unwrap();
        assert_eq!(list, vec!["a", "b", "c", "d"]);
    }

    #[tokio::test]
    async fn test_health_check() {
        let provider = EnvProvider::new();
        assert!(provider.health_check().await.unwrap());
    }
}
