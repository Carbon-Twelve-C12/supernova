//! Secret Rotation Manager
//!
//! Handles automatic rotation of secrets with configurable policies.

use super::provider::{SecretsError, SecretsManager};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::time::{interval, Instant};

/// Rotation policy for a secret
#[derive(Clone)]
pub struct RotationPolicy {
    /// Secret key pattern (supports wildcards)
    pub key_pattern: String,
    /// Rotation interval
    pub interval: Duration,
    /// Callback to generate new secret value
    pub generator: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// Whether rotation is enabled
    pub enabled: bool,
}

impl std::fmt::Debug for RotationPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotationPolicy")
            .field("key_pattern", &self.key_pattern)
            .field("interval", &self.interval)
            .field("generator", &self.generator.as_ref().map(|_| "<fn>"))
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl RotationPolicy {
    /// Create a new rotation policy
    pub fn new(key_pattern: &str, interval: Duration) -> Self {
        Self {
            key_pattern: key_pattern.to_string(),
            interval,
            generator: None,
            enabled: true,
        }
    }

    /// Set a custom generator function
    pub fn with_generator<F>(mut self, f: F) -> Self
    where
        F: Fn() -> String + Send + Sync + 'static,
    {
        self.generator = Some(Arc::new(f));
        self
    }

    /// Disable the policy
    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    /// Check if a key matches this policy
    pub fn matches(&self, key: &str) -> bool {
        if self.key_pattern.contains('*') {
            // Simple glob matching
            let pattern = self.key_pattern.replace('*', "");
            if self.key_pattern.starts_with('*') && self.key_pattern.ends_with('*') {
                key.contains(&pattern)
            } else if self.key_pattern.starts_with('*') {
                key.ends_with(&pattern)
            } else if self.key_pattern.ends_with('*') {
                key.starts_with(&pattern)
            } else {
                key == self.key_pattern
            }
        } else {
            key == self.key_pattern
        }
    }
}

/// Rotation state for a secret
#[derive(Debug, Clone)]
struct RotationState {
    /// Last rotation time
    last_rotated: Option<Instant>,
    /// Number of successful rotations
    rotation_count: u64,
    /// Last error if any
    last_error: Option<String>,
}

impl Default for RotationState {
    fn default() -> Self {
        Self {
            last_rotated: None,
            rotation_count: 0,
            last_error: None,
        }
    }
}

/// Manages automatic secret rotation
pub struct SecretRotationManager {
    /// Reference to the secrets manager
    secrets: Arc<SecretsManager>,
    /// Rotation policies
    policies: RwLock<Vec<RotationPolicy>>,
    /// Rotation state per secret
    state: RwLock<HashMap<String, RotationState>>,
    /// Whether the rotation loop is running
    running: RwLock<bool>,
}

impl SecretRotationManager {
    /// Create a new rotation manager
    pub fn new(secrets: Arc<SecretsManager>) -> Self {
        Self {
            secrets,
            policies: RwLock::new(Vec::new()),
            state: RwLock::new(HashMap::new()),
            running: RwLock::new(false),
        }
    }

    /// Add a rotation policy
    pub async fn add_policy(&self, policy: RotationPolicy) {
        let mut policies = self.policies.write().await;
        policies.push(policy);
    }

    /// Remove a policy by key pattern
    pub async fn remove_policy(&self, key_pattern: &str) {
        let mut policies = self.policies.write().await;
        policies.retain(|p| p.key_pattern != key_pattern);
    }

    /// Start the rotation loop
    pub async fn start(&self, check_interval: Duration) {
        let mut running = self.running.write().await;
        if *running {
            tracing::warn!("Rotation manager already running");
            return;
        }
        *running = true;
        drop(running);

        tracing::info!(
            "Starting secret rotation manager with {:?} check interval",
            check_interval
        );

        let mut ticker = interval(check_interval);

        loop {
            ticker.tick().await;

            let running = self.running.read().await;
            if !*running {
                break;
            }
            drop(running);

            if let Err(e) = self.check_and_rotate().await {
                tracing::error!("Rotation check failed: {}", e);
            }
        }

        tracing::info!("Secret rotation manager stopped");
    }

    /// Stop the rotation loop
    pub async fn stop(&self) {
        let mut running = self.running.write().await;
        *running = false;
    }

    /// Manually trigger rotation for a specific secret
    pub async fn rotate_secret(&self, key: &str) -> Result<(), SecretsError> {
        let policies = self.policies.read().await;

        let policy = policies.iter().find(|p| p.matches(key)).cloned();

        drop(policies);

        match policy {
            Some(p) => self.perform_rotation(key, &p).await,
            None => Err(SecretsError::ConfigurationError(format!(
                "No rotation policy found for '{}'",
                key
            ))),
        }
    }

    /// Check all secrets and rotate if needed
    async fn check_and_rotate(&self) -> Result<(), SecretsError> {
        let policies = self.policies.read().await;
        let enabled_policies: Vec<_> = policies.iter().filter(|p| p.enabled).cloned().collect();
        drop(policies);

        for policy in enabled_policies {
            // Get all secrets that match this policy
            let secrets = match self.secrets.config().primary_provider {
                super::provider::ProviderType::Environment => {
                    // For env provider, we track what we've seen
                    let state = self.state.read().await;
                    state
                        .keys()
                        .filter(|k| policy.matches(k))
                        .cloned()
                        .collect::<Vec<_>>()
                }
                _ => {
                    // Try to list from provider
                    vec![] // Listing not always available
                }
            };

            for key in secrets {
                if self.needs_rotation(&key, &policy).await {
                    if let Err(e) = self.perform_rotation(&key, &policy).await {
                        tracing::error!("Failed to rotate secret '{}': {}", key, e);

                        // Update state with error
                        let mut state = self.state.write().await;
                        if let Some(s) = state.get_mut(&key) {
                            s.last_error = Some(e.to_string());
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Check if a secret needs rotation
    async fn needs_rotation(&self, key: &str, policy: &RotationPolicy) -> bool {
        let state = self.state.read().await;

        match state.get(key) {
            Some(s) => match s.last_rotated {
                Some(last) => last.elapsed() >= policy.interval,
                None => true,
            },
            None => true,
        }
    }

    /// Perform rotation for a secret
    async fn perform_rotation(&self, key: &str, policy: &RotationPolicy) -> Result<(), SecretsError> {
        tracing::info!("Rotating secret '{}'", key);

        let new_value = match &policy.generator {
            Some(generator) => generator(),
            None => {
                // Generate a random value
                use rand::Rng;
                let mut rng = rand::thread_rng();
                let bytes: [u8; 32] = rng.gen();
                hex::encode(bytes)
            }
        };

        // Set the new value
        self.secrets.set(key, &new_value).await?;

        // Invalidate cache
        self.secrets.invalidate(key).await;

        // Update rotation state
        let mut state = self.state.write().await;
        let entry = state.entry(key.to_string()).or_default();
        entry.last_rotated = Some(Instant::now());
        entry.rotation_count += 1;
        entry.last_error = None;

        tracing::info!(
            "Successfully rotated secret '{}' (rotation #{})",
            key,
            entry.rotation_count
        );

        Ok(())
    }

    /// Register a secret for tracking (without immediate rotation)
    pub async fn track_secret(&self, key: &str) {
        let mut state = self.state.write().await;
        state.entry(key.to_string()).or_default();
    }

    /// Get rotation statistics
    pub async fn get_stats(&self) -> RotationStats {
        let state = self.state.read().await;
        let policies = self.policies.read().await;

        let total_rotations: u64 = state.values().map(|s| s.rotation_count).sum();
        let secrets_with_errors = state.values().filter(|s| s.last_error.is_some()).count();

        RotationStats {
            tracked_secrets: state.len(),
            active_policies: policies.iter().filter(|p| p.enabled).count(),
            total_rotations,
            secrets_with_errors,
        }
    }
}

/// Rotation statistics
#[derive(Debug, Clone)]
pub struct RotationStats {
    /// Number of tracked secrets
    pub tracked_secrets: usize,
    /// Number of active policies
    pub active_policies: usize,
    /// Total number of rotations performed
    pub total_rotations: u64,
    /// Number of secrets with rotation errors
    pub secrets_with_errors: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_policy_matches_exact() {
        let policy = RotationPolicy::new("api-key", Duration::from_secs(3600));
        assert!(policy.matches("api-key"));
        assert!(!policy.matches("api-key-2"));
    }

    #[test]
    fn test_policy_matches_prefix() {
        let policy = RotationPolicy::new("db/*", Duration::from_secs(3600));
        assert!(policy.matches("db/password"));
        assert!(policy.matches("db/user"));
        assert!(!policy.matches("api/key"));
    }

    #[test]
    fn test_policy_matches_suffix() {
        let policy = RotationPolicy::new("*-key", Duration::from_secs(3600));
        assert!(policy.matches("api-key"));
        assert!(policy.matches("secret-key"));
        assert!(!policy.matches("api-secret"));
    }

    #[test]
    fn test_policy_matches_contains() {
        let policy = RotationPolicy::new("*password*", Duration::from_secs(3600));
        assert!(policy.matches("db-password-prod"));
        assert!(policy.matches("password"));
        assert!(!policy.matches("secret"));
    }

    #[test]
    fn test_rotation_state_default() {
        let state = RotationState::default();
        assert!(state.last_rotated.is_none());
        assert_eq!(state.rotation_count, 0);
        assert!(state.last_error.is_none());
    }
}
