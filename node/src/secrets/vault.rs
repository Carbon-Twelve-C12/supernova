//! HashiCorp Vault Secret Provider

use super::provider::{SecretProvider, SecretValue, SecretsError, VaultConfig};
use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// HashiCorp Vault provider implementation
pub struct VaultProvider {
    config: VaultConfig,
    client: Client,
    token: Arc<RwLock<Option<String>>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct VaultResponse<T> {
    data: Option<T>,
    errors: Option<Vec<String>>,
    auth: Option<VaultAuth>,
}

#[derive(Debug, Serialize, Deserialize)]
struct VaultAuth {
    client_token: String,
    lease_duration: u64,
    renewable: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct VaultSecretData {
    data: HashMap<String, String>,
    metadata: Option<VaultMetadata>,
}

#[derive(Debug, Serialize, Deserialize)]
struct VaultMetadata {
    version: Option<u64>,
    created_time: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct VaultListResponse {
    keys: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AppRoleLoginRequest {
    role_id: String,
    secret_id: String,
}

impl VaultProvider {
    /// Create a new Vault provider
    pub fn new(config: VaultConfig) -> Result<Self, SecretsError> {
        let mut client_builder = Client::builder()
            .timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(10);

        if !config.tls_verify {
            client_builder = client_builder.danger_accept_invalid_certs(true);
        }

        let client = client_builder
            .build()
            .map_err(|e| SecretsError::ConfigurationError(format!("HTTP client error: {}", e)))?;

        Ok(Self {
            config,
            client,
            token: Arc::new(RwLock::new(None)),
        })
    }

    /// Initialize and authenticate with Vault
    pub async fn initialize(&self) -> Result<(), SecretsError> {
        // Try to get token from various sources
        let token = self.get_auth_token().await?;
        let mut token_guard = self.token.write().await;
        *token_guard = Some(token);
        Ok(())
    }

    /// Get authentication token from configured sources
    async fn get_auth_token(&self) -> Result<String, SecretsError> {
        // 1. Direct token
        if let Some(ref token) = self.config.token {
            return Ok(token.clone());
        }

        // 2. Token file
        if let Some(ref token_file) = self.config.token_file {
            let token = tokio::fs::read_to_string(token_file)
                .await
                .map_err(|e| {
                    SecretsError::ConfigurationError(format!(
                        "Failed to read token file '{}': {}",
                        token_file, e
                    ))
                })?;
            return Ok(token.trim().to_string());
        }

        // 3. AppRole authentication
        if let (Some(ref role_id), Some(ref secret_id)) =
            (&self.config.role_id, &self.config.secret_id)
        {
            return self.authenticate_approle(role_id, secret_id).await;
        }

        // 4. Kubernetes authentication
        if let Some(ref k8s_role) = self.config.kubernetes_role {
            return self.authenticate_kubernetes(k8s_role).await;
        }

        // 5. Environment variable
        if let Ok(token) = std::env::var("VAULT_TOKEN") {
            return Ok(token);
        }

        Err(SecretsError::AuthenticationFailed(
            "No authentication method configured for Vault".to_string(),
        ))
    }

    /// Authenticate using AppRole
    async fn authenticate_approle(
        &self,
        role_id: &str,
        secret_id: &str,
    ) -> Result<String, SecretsError> {
        let url = format!("{}/v1/auth/approle/login", self.config.address);

        let request = AppRoleLoginRequest {
            role_id: role_id.to_string(),
            secret_id: secret_id.to_string(),
        };

        let response = self
            .client
            .post(&url)
            .json(&request)
            .send()
            .await
            .map_err(|e| SecretsError::ConnectionError(format!("AppRole auth failed: {}", e)))?;

        let vault_response: VaultResponse<()> = response
            .json()
            .await
            .map_err(|e| SecretsError::InvalidFormat(format!("Invalid response: {}", e)))?;

        vault_response
            .auth
            .map(|a| a.client_token)
            .ok_or_else(|| SecretsError::AuthenticationFailed("No token in response".to_string()))
    }

    /// Authenticate using Kubernetes service account
    async fn authenticate_kubernetes(&self, role: &str) -> Result<String, SecretsError> {
        // Read service account token
        let jwt = tokio::fs::read_to_string("/var/run/secrets/kubernetes.io/serviceaccount/token")
            .await
            .map_err(|e| {
                SecretsError::AuthenticationFailed(format!(
                    "Failed to read K8s service account token: {}",
                    e
                ))
            })?;

        let url = format!("{}/v1/auth/kubernetes/login", self.config.address);

        let mut body = HashMap::new();
        body.insert("jwt", jwt);
        body.insert("role", role.to_string());

        let response = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| SecretsError::ConnectionError(format!("K8s auth failed: {}", e)))?;

        let vault_response: VaultResponse<()> = response
            .json()
            .await
            .map_err(|e| SecretsError::InvalidFormat(format!("Invalid response: {}", e)))?;

        vault_response
            .auth
            .map(|a| a.client_token)
            .ok_or_else(|| {
                SecretsError::AuthenticationFailed("No token in K8s auth response".to_string())
            })
    }

    /// Get current token
    async fn get_token(&self) -> Result<String, SecretsError> {
        let token_guard = self.token.read().await;
        token_guard
            .clone()
            .ok_or_else(|| SecretsError::AuthenticationFailed("Not authenticated".to_string()))
    }

    /// Build request with common headers
    fn build_request(&self, url: &str, token: &str) -> reqwest::RequestBuilder {
        let mut builder = self.client.get(url).header("X-Vault-Token", token);

        if let Some(ref namespace) = self.config.namespace {
            builder = builder.header("X-Vault-Namespace", namespace);
        }

        builder
    }
}

#[async_trait]
impl SecretProvider for VaultProvider {
    async fn get_secret(&self, key: &str) -> Result<SecretValue, SecretsError> {
        let token = self.get_token().await?;

        // KV v2 path format
        let url = format!(
            "{}/v1/{}/data/{}",
            self.config.address, self.config.mount_path, key
        );

        let response = self
            .build_request(&url, &token)
            .send()
            .await
            .map_err(|e| SecretsError::ConnectionError(format!("Failed to fetch secret: {}", e)))?;

        let status = response.status();
        if status.as_u16() == 404 {
            return Err(SecretsError::NotFound(key.to_string()));
        }

        if status.as_u16() == 403 {
            return Err(SecretsError::PermissionDenied(key.to_string()));
        }

        if !status.is_success() {
            return Err(SecretsError::ProviderUnavailable(format!(
                "Vault returned status {}",
                status
            )));
        }

        let vault_response: VaultResponse<VaultSecretData> = response
            .json()
            .await
            .map_err(|e| SecretsError::InvalidFormat(format!("Invalid response: {}", e)))?;

        if let Some(errors) = vault_response.errors {
            if !errors.is_empty() {
                return Err(SecretsError::ProviderUnavailable(errors.join(", ")));
            }
        }

        let data = vault_response
            .data
            .ok_or_else(|| SecretsError::InvalidFormat("No data in response".to_string()))?;

        // Get the "value" key from the secret data, or the first key if not present
        let value = data
            .data
            .get("value")
            .or_else(|| data.data.values().next())
            .cloned()
            .ok_or_else(|| SecretsError::InvalidFormat("No value in secret".to_string()))?;

        let mut secret = SecretValue::new(value);

        if let Some(metadata) = data.metadata {
            if let Some(version) = metadata.version {
                secret.version = Some(version.to_string());
            }
        }

        secret.metadata = data
            .data
            .into_iter()
            .filter(|(k, _)| k != "value")
            .collect();

        Ok(secret)
    }

    async fn set_secret(&self, key: &str, value: &str) -> Result<(), SecretsError> {
        let token = self.get_token().await?;

        let url = format!(
            "{}/v1/{}/data/{}",
            self.config.address, self.config.mount_path, key
        );

        let mut data = HashMap::new();
        data.insert("value", value);

        let mut body = HashMap::new();
        body.insert("data", data);

        let response = self
            .client
            .post(&url)
            .header("X-Vault-Token", &token)
            .json(&body)
            .send()
            .await
            .map_err(|e| SecretsError::ConnectionError(format!("Failed to set secret: {}", e)))?;

        if !response.status().is_success() {
            return Err(SecretsError::ProviderUnavailable(format!(
                "Vault returned status {}",
                response.status()
            )));
        }

        Ok(())
    }

    async fn delete_secret(&self, key: &str) -> Result<(), SecretsError> {
        let token = self.get_token().await?;

        // KV v2 delete metadata (permanently)
        let url = format!(
            "{}/v1/{}/metadata/{}",
            self.config.address, self.config.mount_path, key
        );

        let response = self
            .client
            .delete(&url)
            .header("X-Vault-Token", &token)
            .send()
            .await
            .map_err(|e| {
                SecretsError::ConnectionError(format!("Failed to delete secret: {}", e))
            })?;

        if !response.status().is_success() && response.status().as_u16() != 404 {
            return Err(SecretsError::ProviderUnavailable(format!(
                "Vault returned status {}",
                response.status()
            )));
        }

        Ok(())
    }

    async fn list_secrets(&self) -> Result<Vec<String>, SecretsError> {
        let token = self.get_token().await?;

        let url = format!(
            "{}/v1/{}/metadata/?list=true",
            self.config.address, self.config.mount_path
        );

        let response = self
            .build_request(&url, &token)
            .send()
            .await
            .map_err(|e| SecretsError::ConnectionError(format!("Failed to list secrets: {}", e)))?;

        if !response.status().is_success() {
            return Err(SecretsError::ProviderUnavailable(format!(
                "Vault returned status {}",
                response.status()
            )));
        }

        let vault_response: VaultResponse<VaultListResponse> = response
            .json()
            .await
            .map_err(|e| SecretsError::InvalidFormat(format!("Invalid response: {}", e)))?;

        Ok(vault_response
            .data
            .map(|d| d.keys)
            .unwrap_or_default())
    }

    async fn health_check(&self) -> Result<bool, SecretsError> {
        let url = format!("{}/v1/sys/health", self.config.address);

        let response = self.client.get(&url).send().await.map_err(|e| {
            SecretsError::ConnectionError(format!("Health check failed: {}", e))
        })?;

        // Vault returns 200 for initialized+unsealed+active
        // 429 for unsealed+standby, 472/473 for sealed/etc
        Ok(response.status().is_success() || response.status().as_u16() == 429)
    }

    fn provider_name(&self) -> &str {
        "vault"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vault_config_default() {
        let config = VaultConfig::default();
        assert_eq!(config.address, "http://127.0.0.1:8200");
        assert_eq!(config.mount_path, "secret");
        assert!(config.tls_verify);
    }

    #[test]
    fn test_vault_provider_creation() {
        let config = VaultConfig::default();
        let provider = VaultProvider::new(config);
        assert!(provider.is_ok());
    }
}
