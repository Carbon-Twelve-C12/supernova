//! AWS Secrets Manager Provider

use super::provider::{AwsConfig, SecretProvider, SecretValue, SecretsError};
use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

/// AWS Secrets Manager provider implementation
pub struct AwsSecretsProvider {
    config: AwsConfig,
    client: Client,
}

#[derive(Debug, Serialize)]
struct GetSecretValueRequest {
    #[serde(rename = "SecretId")]
    secret_id: String,
    #[serde(rename = "VersionStage", skip_serializing_if = "Option::is_none")]
    version_stage: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GetSecretValueResponse {
    #[serde(rename = "SecretString")]
    secret_string: Option<String>,
    #[serde(rename = "SecretBinary")]
    secret_binary: Option<String>,
    #[serde(rename = "VersionId")]
    version_id: Option<String>,
    #[serde(rename = "ARN")]
    arn: Option<String>,
    #[serde(rename = "CreatedDate")]
    created_date: Option<f64>,
}

#[derive(Debug, Serialize)]
struct CreateSecretRequest {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "SecretString")]
    secret_string: String,
}

#[derive(Debug, Serialize)]
struct PutSecretValueRequest {
    #[serde(rename = "SecretId")]
    secret_id: String,
    #[serde(rename = "SecretString")]
    secret_string: String,
}

#[derive(Debug, Serialize)]
struct DeleteSecretRequest {
    #[serde(rename = "SecretId")]
    secret_id: String,
    #[serde(rename = "ForceDeleteWithoutRecovery")]
    force_delete: bool,
}

#[derive(Debug, Serialize)]
struct ListSecretsRequest {
    #[serde(rename = "MaxResults")]
    max_results: u32,
    #[serde(rename = "NextToken", skip_serializing_if = "Option::is_none")]
    next_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListSecretsResponse {
    #[serde(rename = "SecretList")]
    secret_list: Option<Vec<SecretListEntry>>,
    #[serde(rename = "NextToken")]
    next_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SecretListEntry {
    #[serde(rename = "Name")]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AwsErrorResponse {
    #[serde(rename = "__type")]
    error_type: Option<String>,
    message: Option<String>,
    #[serde(rename = "Message")]
    message_alt: Option<String>,
}

impl AwsSecretsProvider {
    /// Create a new AWS Secrets Manager provider
    pub fn new(config: AwsConfig) -> Result<Self, SecretsError> {
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| SecretsError::ConfigurationError(format!("HTTP client error: {}", e)))?;

        Ok(Self { config, client })
    }

    /// Get the endpoint URL
    fn endpoint(&self) -> String {
        self.config.endpoint_url.clone().unwrap_or_else(|| {
            format!(
                "https://secretsmanager.{}.amazonaws.com",
                self.config.region
            )
        })
    }

    /// Build the full secret name with prefix
    fn full_secret_name(&self, key: &str) -> String {
        match &self.config.prefix {
            Some(prefix) => format!("{}/{}", prefix, key),
            None => key.to_string(),
        }
    }

    /// Sign and send an AWS request
    async fn send_request<T: Serialize, R: for<'de> Deserialize<'de>>(
        &self,
        target: &str,
        body: &T,
    ) -> Result<R, SecretsError> {
        let endpoint = self.endpoint();

        // For a production implementation, you would use AWS SigV4 signing
        // This simplified version uses static credentials if provided
        let mut request = self
            .client
            .post(&endpoint)
            .header("Content-Type", "application/x-amz-json-1.1")
            .header("X-Amz-Target", target);

        if let (Some(ref access_key), Some(ref secret_key)) =
            (&self.config.access_key_id, &self.config.secret_access_key)
        {
            // Simplified auth - in production use SigV4
            request = request
                .header("X-Amz-Access-Key", access_key)
                .header("X-Amz-Secret-Key", secret_key);
        }

        let response = request
            .json(body)
            .send()
            .await
            .map_err(|e| SecretsError::ConnectionError(format!("AWS request failed: {}", e)))?;

        let status = response.status();
        let response_text = response.text().await.map_err(|e| {
            SecretsError::InvalidFormat(format!("Failed to read response: {}", e))
        })?;

        if !status.is_success() {
            // Try to parse error response
            if let Ok(error) = serde_json::from_str::<AwsErrorResponse>(&response_text) {
                let error_type = error.error_type.unwrap_or_default();
                let message = error
                    .message
                    .or(error.message_alt)
                    .unwrap_or_else(|| "Unknown error".to_string());

                return match error_type.as_str() {
                    "ResourceNotFoundException" => Err(SecretsError::NotFound(message)),
                    "AccessDeniedException" => Err(SecretsError::PermissionDenied(message)),
                    "InvalidRequestException" => Err(SecretsError::InvalidFormat(message)),
                    _ => Err(SecretsError::ProviderUnavailable(format!(
                        "{}: {}",
                        error_type, message
                    ))),
                };
            }

            return Err(SecretsError::ProviderUnavailable(format!(
                "AWS returned status {}: {}",
                status, response_text
            )));
        }

        serde_json::from_str(&response_text)
            .map_err(|e| SecretsError::InvalidFormat(format!("Invalid response: {}", e)))
    }
}

#[async_trait]
impl SecretProvider for AwsSecretsProvider {
    async fn get_secret(&self, key: &str) -> Result<SecretValue, SecretsError> {
        let request = GetSecretValueRequest {
            secret_id: self.full_secret_name(key),
            version_stage: Some("AWSCURRENT".to_string()),
        };

        let response: GetSecretValueResponse = self
            .send_request("secretsmanager.GetSecretValue", &request)
            .await?;

        let value = response
            .secret_string
            .or(response.secret_binary)
            .ok_or_else(|| SecretsError::InvalidFormat("No secret value in response".to_string()))?;

        let mut secret = SecretValue::new(value);

        if let Some(version) = response.version_id {
            secret.version = Some(version);
        }

        if let Some(created) = response.created_date {
            secret.created_at = Some(created as u64);
        }

        if let Some(arn) = response.arn {
            secret.metadata.insert("arn".to_string(), arn);
        }

        Ok(secret)
    }

    async fn set_secret(&self, key: &str, value: &str) -> Result<(), SecretsError> {
        let secret_name = self.full_secret_name(key);

        // Try to update existing secret first
        let put_request = PutSecretValueRequest {
            secret_id: secret_name.clone(),
            secret_string: value.to_string(),
        };

        let result: Result<serde_json::Value, SecretsError> = self
            .send_request("secretsmanager.PutSecretValue", &put_request)
            .await;

        match result {
            Ok(_) => Ok(()),
            Err(SecretsError::NotFound(_)) => {
                // Secret doesn't exist, create it
                let create_request = CreateSecretRequest {
                    name: secret_name,
                    secret_string: value.to_string(),
                };

                let _: serde_json::Value = self
                    .send_request("secretsmanager.CreateSecret", &create_request)
                    .await?;

                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    async fn delete_secret(&self, key: &str) -> Result<(), SecretsError> {
        let request = DeleteSecretRequest {
            secret_id: self.full_secret_name(key),
            force_delete: true,
        };

        let _: serde_json::Value = self
            .send_request("secretsmanager.DeleteSecret", &request)
            .await?;

        Ok(())
    }

    async fn list_secrets(&self) -> Result<Vec<String>, SecretsError> {
        let mut secrets = Vec::new();
        let mut next_token: Option<String> = None;

        loop {
            let request = ListSecretsRequest {
                max_results: 100,
                next_token: next_token.clone(),
            };

            let response: ListSecretsResponse = self
                .send_request("secretsmanager.ListSecrets", &request)
                .await?;

            if let Some(list) = response.secret_list {
                for entry in list {
                    if let Some(name) = entry.name {
                        // Strip prefix if configured
                        let key = match &self.config.prefix {
                            Some(prefix) => {
                                if name.starts_with(prefix) {
                                    name[prefix.len()..].trim_start_matches('/').to_string()
                                } else {
                                    name
                                }
                            }
                            None => name,
                        };
                        secrets.push(key);
                    }
                }
            }

            next_token = response.next_token;
            if next_token.is_none() {
                break;
            }
        }

        Ok(secrets)
    }

    async fn health_check(&self) -> Result<bool, SecretsError> {
        // Try to list secrets with max_results=1 as a health check
        let request = ListSecretsRequest {
            max_results: 1,
            next_token: None,
        };

        let result: Result<ListSecretsResponse, SecretsError> = self
            .send_request("secretsmanager.ListSecrets", &request)
            .await;

        match result {
            Ok(_) => Ok(true),
            Err(SecretsError::PermissionDenied(_)) => {
                // Permission denied means we can connect but don't have list permission
                // This is still a healthy connection
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }

    fn provider_name(&self) -> &str {
        "aws-secrets-manager"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_aws_config_default() {
        let config = AwsConfig::default();
        assert_eq!(config.region, "us-east-1");
        assert!(config.access_key_id.is_none());
    }

    #[test]
    fn test_aws_provider_creation() {
        let config = AwsConfig::default();
        let provider = AwsSecretsProvider::new(config);
        assert!(provider.is_ok());
    }

    #[test]
    fn test_full_secret_name() {
        let mut config = AwsConfig::default();
        config.prefix = Some("supernova/prod".to_string());

        let provider = AwsSecretsProvider::new(config).unwrap();
        assert_eq!(
            provider.full_secret_name("api_key"),
            "supernova/prod/api_key"
        );
    }

    #[test]
    fn test_full_secret_name_no_prefix() {
        let config = AwsConfig::default();
        let provider = AwsSecretsProvider::new(config).unwrap();
        assert_eq!(provider.full_secret_name("api_key"), "api_key");
    }
}
