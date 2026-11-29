//! Secrets Management Module
//!
//! Provides secure secrets management with support for multiple backends:
//! - HashiCorp Vault
//! - AWS Secrets Manager
//! - Environment variables (fallback)
//!
//! Implements automatic secret rotation and caching.

mod provider;
mod vault;
mod aws;
mod env;
mod rotation;

pub use provider::{SecretProvider, SecretValue, SecretsManager, SecretsConfig, SecretsError};
pub use vault::VaultProvider;
pub use aws::AwsSecretsProvider;
pub use env::EnvProvider;
pub use rotation::SecretRotationManager;
