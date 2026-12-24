use crate::api::ApiConfig;
use config::{Config, ConfigError, Environment, File};
use notify::{self, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;
use tracing::{error, info, warn};

#[derive(Debug, Error)]
pub enum NodeConfigValidationError {
    #[error("Invalid port: {0}")]
    InvalidPort(String),

    #[error("Port conflict: {0}")]
    PortConflict(String),

    #[error("Invalid value: {0}")]
    InvalidValue(String),

    #[error("Invalid path: {0}")]
    InvalidPath(String),

    #[error("Missing required field: {0}")]
    MissingField(String),
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct NodeConfig {
    pub network: NetworkConfig,
    pub storage: StorageConfig,
    pub mempool: MempoolConfig,
    pub backup: BackupConfig,
    pub node: GeneralConfig,
    pub checkpoint: CheckpointConfig,
    pub api: ApiConfig,
    pub testnet: TestnetConfig,

    /// Filesystem path this configuration was actually loaded from.
    ///
    /// Recorded by `load()` so that `reload()` and `watch_config()` operate on
    /// the operator's real config file rather than re-running the legacy
    /// multi-path search (which could silently swap in a different file or
    /// freshly-generated defaults). `#[serde(skip)]` keeps it off-disk, so the
    /// on-disk TOML shape is unchanged; it is populated at load time only.
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct NetworkConfig {
    pub listen_addr: String,
    pub max_peers: usize,
    pub bootstrap_nodes: Vec<String>,
    #[serde(with = "duration_serde")]
    pub peer_ping_interval: Duration,
    pub max_outbound_connections: usize,
    pub max_inbound_connections: usize,
    pub ban_threshold: u32,
    #[serde(with = "duration_serde")]
    pub ban_duration: Duration,

    // Added network configuration options
    pub key_path: Option<PathBuf>,
    pub network_id: String,
    pub enable_mdns: bool,
    pub enable_upnp: bool,
    pub enable_peer_exchange: bool,
    pub enable_nat_traversal: bool,
    #[serde(with = "duration_serde")]
    pub connection_timeout: Duration,
    #[serde(with = "duration_serde")]
    pub reconnect_interval: Duration,
    #[serde(with = "duration_serde")]
    pub status_broadcast_interval: Duration,
    pub trusted_peers: Vec<String>,
    pub min_outbound_connections: usize,
    pub peer_diversity: PeerDiversityConfig,
    pub pubsub_config: PubSubConfig,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct StorageConfig {
    pub db_path: PathBuf,
    pub enable_compression: bool,
    pub cache_size: usize,
    pub max_open_files: i32,
    pub block_cache_size: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MempoolConfig {
    pub max_size: usize,
    #[serde(with = "duration_serde")]
    pub transaction_timeout: Duration,
    pub min_fee_rate: f64,
    /// Maximum fee rate in sats/byte (prevents fee sniping attacks)
    /// SECURITY (P1-002): Protects users from accidentally paying excessive fees
    pub max_fee_rate: f64,
    pub max_per_address: usize,
    pub max_orphan_transactions: usize,
    pub enable_rbf: bool,
    pub min_rbf_fee_increase: f64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BackupConfig {
    pub backup_dir: PathBuf,
    pub max_backups: usize,
    #[serde(with = "duration_serde")]
    pub backup_interval: Duration,
    pub enable_automated_backups: bool,
    pub compress_backups: bool,
    pub verify_on_startup: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GeneralConfig {
    pub chain_id: String,
    pub environment: NetworkEnvironment,
    pub metrics_enabled: bool,
    pub metrics_port: u16,
    pub log_level: String,
    pub network_name: String,
    pub enable_lightning: bool,
    pub enable_quantum_security: bool,
    pub enable_mining: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum NetworkEnvironment {
    Development,
    Testnet,
    Production,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CheckpointConfig {
    pub checkpoints_enabled: bool,
    #[serde(with = "duration_serde")]
    pub checkpoint_interval: Duration,
    pub checkpoint_type: String,
    pub data_dir: PathBuf,
    pub max_checkpoints: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TestnetConfig {
    pub enabled: bool,
    pub network_id: String,
    pub enable_faucet: bool,
    pub faucet_amount: u64,
    pub faucet_cooldown: u64,
    pub faucet_max_balance: u64,
    pub enable_test_mining: bool,
    pub test_mining_difficulty: u64,
    pub enable_network_simulation: bool,
    pub simulated_latency_ms: u64,
    pub simulated_packet_loss: f64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PeerDiversityConfig {
    pub enabled: bool,
    pub min_diversity_score: f64,
    pub connection_strategy: String,
    #[serde(with = "duration_serde")]
    pub rotation_interval: Duration,
    pub max_peers_per_subnet: usize,
    pub max_peers_per_asn: usize,
    pub max_peers_per_region: usize,
    pub max_inbound_ratio: f64,
    pub max_connection_attempts_per_min: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PubSubConfig {
    pub history_length: usize,
    pub history_gossip: usize,
    pub duplicate_cache_size: usize,
    #[serde(with = "duration_serde")]
    pub duplicate_cache_ttl: Duration,
    #[serde(with = "duration_serde")]
    pub heartbeat_interval: Duration,
    pub validation_mode: String,
    pub max_transmit_size: usize,
    pub explicit_relays: usize,
}

fn parse_libp2p_listen_port(listen_addr: &str) -> Result<u16, NodeConfigValidationError> {
    // Expected pattern contains "/tcp/<port>"
    let port_str = listen_addr
        .split("/tcp/")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .ok_or_else(|| {
            NodeConfigValidationError::InvalidValue(format!(
                "network.listen_addr must contain '/tcp/<port>': got '{listen_addr}'"
            ))
        })?;

    let port: u16 = port_str.parse().map_err(|_| {
        NodeConfigValidationError::InvalidPort(format!(
            "network.listen_addr has invalid TCP port '{port_str}'"
        ))
    })?;

    if port == 0 {
        return Err(NodeConfigValidationError::InvalidPort(
            "network.listen_addr TCP port cannot be 0".to_string(),
        ));
    }

    Ok(port)
}

impl NetworkConfig {
    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        let _listen_port = parse_libp2p_listen_port(&self.listen_addr)?;

        if self.max_peers < 8 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.max_peers must be >= 8".to_string(),
            ));
        }
        if self.max_inbound_connections > self.max_peers {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.max_inbound_connections cannot exceed network.max_peers".to_string(),
            ));
        }
        if self.max_outbound_connections > self.max_peers {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.max_outbound_connections cannot exceed network.max_peers".to_string(),
            ));
        }
        if self.max_inbound_connections == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.max_inbound_connections must be > 0".to_string(),
            ));
        }
        if self.max_outbound_connections == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.max_outbound_connections must be > 0".to_string(),
            ));
        }
        if self.min_outbound_connections < 8 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.min_outbound_connections must be >= 8".to_string(),
            ));
        }
        if self.min_outbound_connections > self.max_outbound_connections {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.min_outbound_connections cannot exceed network.max_outbound_connections"
                    .to_string(),
            ));
        }
        if self.peer_ping_interval.as_secs() < 1 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.peer_ping_interval must be >= 1 second".to_string(),
            ));
        }
        if self.connection_timeout.as_secs() < 1 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.connection_timeout must be >= 1 second".to_string(),
            ));
        }
        if self.reconnect_interval.as_secs() < 1 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.reconnect_interval must be >= 1 second".to_string(),
            ));
        }
        if self.status_broadcast_interval.as_secs() < 1 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.status_broadcast_interval must be >= 1 second".to_string(),
            ));
        }
        if self.ban_threshold == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.ban_threshold must be > 0".to_string(),
            ));
        }
        if self.ban_duration.as_secs() < 60 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.ban_duration must be >= 60 seconds".to_string(),
            ));
        }
        if self.network_id.trim().is_empty() {
            return Err(NodeConfigValidationError::MissingField(
                "network.network_id cannot be empty".to_string(),
            ));
        }

        self.peer_diversity.validate()?;
        self.pubsub_config.validate()?;
        Ok(())
    }
}

impl PeerDiversityConfig {
    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        if !self.enabled {
            return Ok(());
        }
        if !(0.0..=1.0).contains(&self.min_diversity_score) {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.peer_diversity.min_diversity_score must be between 0.0 and 1.0"
                    .to_string(),
            ));
        }
        if self.rotation_interval.as_secs() < 60 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.peer_diversity.rotation_interval must be >= 60 seconds".to_string(),
            ));
        }
        if self.max_peers_per_subnet == 0
            || self.max_peers_per_asn == 0
            || self.max_peers_per_region == 0
        {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.peer_diversity max_peers_per_* values must be > 0".to_string(),
            ));
        }
        if self.max_inbound_ratio <= 0.0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.peer_diversity.max_inbound_ratio must be > 0".to_string(),
            ));
        }
        if self.max_connection_attempts_per_min == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.peer_diversity.max_connection_attempts_per_min must be > 0".to_string(),
            ));
        }
        Ok(())
    }
}

impl PubSubConfig {
    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        if self.history_length == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.pubsub_config.history_length must be > 0".to_string(),
            ));
        }
        if self.duplicate_cache_size == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.pubsub_config.duplicate_cache_size must be > 0".to_string(),
            ));
        }
        if self.max_transmit_size == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.pubsub_config.max_transmit_size must be > 0".to_string(),
            ));
        }
        if self.heartbeat_interval.as_secs() < 1 {
            return Err(NodeConfigValidationError::InvalidValue(
                "network.pubsub_config.heartbeat_interval must be >= 1 second".to_string(),
            ));
        }
        Ok(())
    }
}

impl StorageConfig {
    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        if self.cache_size < 64 * 1024 * 1024 {
            return Err(NodeConfigValidationError::InvalidValue(
                "storage.cache_size must be >= 64MB".to_string(),
            ));
        }
        if self.max_open_files <= 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "storage.max_open_files must be > 0".to_string(),
            ));
        }
        if self.block_cache_size < 8 * 1024 * 1024 {
            return Err(NodeConfigValidationError::InvalidValue(
                "storage.block_cache_size must be >= 8MB".to_string(),
            ));
        }
        fs::create_dir_all(&self.db_path).map_err(|e| {
            NodeConfigValidationError::InvalidPath(format!(
                "Cannot create storage.db_path {:?}: {e}",
                self.db_path
            ))
        })?;
        Ok(())
    }
}

impl BackupConfig {
    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        if self.max_backups == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "backup.max_backups must be > 0".to_string(),
            ));
        }
        if self.backup_interval.as_secs() < 60 {
            return Err(NodeConfigValidationError::InvalidValue(
                "backup.backup_interval must be >= 60 seconds".to_string(),
            ));
        }
        fs::create_dir_all(&self.backup_dir).map_err(|e| {
            NodeConfigValidationError::InvalidPath(format!(
                "Cannot create backup.backup_dir {:?}: {e}",
                self.backup_dir
            ))
        })?;
        Ok(())
    }
}

impl MempoolConfig {
    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        if self.max_size == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "mempool.max_size must be > 0".to_string(),
            ));
        }
        if self.transaction_timeout.as_secs() < 60 {
            return Err(NodeConfigValidationError::InvalidValue(
                "mempool.transaction_timeout must be >= 60 seconds".to_string(),
            ));
        }
        if self.min_fee_rate < 0.0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "mempool.min_fee_rate must be non-negative".to_string(),
            ));
        }
        // SECURITY (P1-002): Validate max_fee_rate
        if self.max_fee_rate <= 0.0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "mempool.max_fee_rate must be positive".to_string(),
            ));
        }
        if self.max_fee_rate < self.min_fee_rate {
            return Err(NodeConfigValidationError::InvalidValue(
                "mempool.max_fee_rate must be >= mempool.min_fee_rate".to_string(),
            ));
        }
        if self.max_orphan_transactions == 0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "mempool.max_orphan_transactions must be > 0".to_string(),
            ));
        }
        if self.enable_rbf && self.min_rbf_fee_increase < 0.0 {
            return Err(NodeConfigValidationError::InvalidValue(
                "mempool.min_rbf_fee_increase must be non-negative".to_string(),
            ));
        }
        Ok(())
    }
}

impl GeneralConfig {
    /// Whether `chain_id` names the real network.
    pub fn is_mainnet(&self) -> bool {
        matches!(self.chain_id.as_str(), "mainnet" | "supernova-mainnet")
    }

    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        if self.chain_id.trim().is_empty() {
            return Err(NodeConfigValidationError::MissingField(
                "node.chain_id cannot be empty".to_string(),
            ));
        }
        if self.network_name.trim().is_empty() {
            return Err(NodeConfigValidationError::MissingField(
                "node.network_name cannot be empty".to_string(),
            ));
        }
        if self.metrics_enabled && self.metrics_port == 0 {
            return Err(NodeConfigValidationError::InvalidPort(
                "node.metrics_port cannot be 0 when metrics are enabled".to_string(),
            ));
        }
        Ok(())
    }
}

impl CheckpointConfig {
    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        if self.checkpoints_enabled {
            if self.checkpoint_interval.as_secs() < 60 {
                return Err(NodeConfigValidationError::InvalidValue(
                    "checkpoint.checkpoint_interval must be >= 60 seconds".to_string(),
                ));
            }
            if self.max_checkpoints == 0 {
                return Err(NodeConfigValidationError::InvalidValue(
                    "checkpoint.max_checkpoints must be > 0".to_string(),
                ));
            }
            fs::create_dir_all(&self.data_dir).map_err(|e| {
                NodeConfigValidationError::InvalidPath(format!(
                    "Cannot create checkpoint.data_dir {:?}: {e}",
                    self.data_dir
                ))
            })?;
        }
        Ok(())
    }
}

mod duration_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u64(duration.as_secs())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let secs = u64::deserialize(deserializer)?;
        Ok(Duration::from_secs(secs))
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            listen_addr: "/ip4/0.0.0.0/tcp/8000".to_string(),
            max_peers: 160,
            bootstrap_nodes: vec![],
            peer_ping_interval: Duration::from_secs(20), // Faster pings for 2.5-min blocks
            max_outbound_connections: 32,                // More connections for faster propagation
            max_inbound_connections: 128,
            ban_threshold: 100,
            ban_duration: Duration::from_secs(24 * 60 * 60),

            // New defaults
            key_path: None,
            network_id: "supernova-mainnet".to_string(),
            enable_mdns: true,
            enable_upnp: true,
            enable_peer_exchange: true,
            enable_nat_traversal: true,
            connection_timeout: Duration::from_secs(20), // Faster connection timeout
            reconnect_interval: Duration::from_secs(45), // Faster reconnection
            status_broadcast_interval: Duration::from_secs(120), // More frequent status updates
            trusted_peers: vec![],
            min_outbound_connections: 8,
            peer_diversity: PeerDiversityConfig::default(),
            pubsub_config: PubSubConfig::default(),
        }
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: PathBuf::from("./data"),
            enable_compression: true,
            cache_size: 512 * 1024 * 1024,
            max_open_files: 1000,
            block_cache_size: 32 * 1024 * 1024,
        }
    }
}

impl Default for MempoolConfig {
    fn default() -> Self {
        Self {
            max_size: 5000,
            transaction_timeout: Duration::from_secs(1800), // 30 minutes (reduced for faster blocks)
            min_fee_rate: 1.0,
            max_fee_rate: 100000.0, // SECURITY (P1-002): 100K novas/byte max prevents fee sniping
            max_per_address: 100,
            max_orphan_transactions: 100,
            enable_rbf: true,
            min_rbf_fee_increase: 10.0,
        }
    }
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            backup_dir: PathBuf::from("./backups"),
            max_backups: 5,
            backup_interval: Duration::from_secs(3600),
            enable_automated_backups: true,
            compress_backups: true,
            verify_on_startup: true,
        }
    }
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            chain_id: "supernova-dev".to_string(),
            environment: NetworkEnvironment::Development,
            metrics_enabled: true,
            metrics_port: 9000,
            log_level: "info".to_string(),
            network_name: "Supernova".to_string(),
            // Hard-gated off by default for Mainnet v1.0 (P0-5): L2 Lightning unlocks in v1.1 after audit.
            enable_lightning: false,
            enable_quantum_security: true,
            enable_mining: true,
        }
    }
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            checkpoints_enabled: true,
            checkpoint_interval: Duration::from_secs(3600 * 24), // Daily checkpoints
            checkpoint_type: "Full".to_string(),
            data_dir: PathBuf::from("./checkpoints"),
            max_checkpoints: 7, // Keep a week of checkpoints
        }
    }
}

impl Default for TestnetConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            network_id: "testnet".to_string(),
            enable_faucet: false,
            faucet_amount: 1000000000000000000, // 1 trillion nova units
            faucet_cooldown: 60,                // 1 minute
            faucet_max_balance: 1000000000000000000, // 1 trillion nova units
            enable_test_mining: false,
            test_mining_difficulty: 1,
            enable_network_simulation: false,
            simulated_latency_ms: 0,
            simulated_packet_loss: 0.0,
        }
    }
}

impl Default for PeerDiversityConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_diversity_score: 0.7,
            connection_strategy: "BalancedDiversity".to_string(),
            rotation_interval: Duration::from_secs(3600 * 6), // 6 hours
            max_peers_per_subnet: 3,
            max_peers_per_asn: 5,
            max_peers_per_region: 10,
            max_inbound_ratio: 3.0,
            max_connection_attempts_per_min: 5,
        }
    }
}

impl Default for PubSubConfig {
    fn default() -> Self {
        Self {
            history_length: 5,
            history_gossip: 3,
            duplicate_cache_size: 1000,
            duplicate_cache_ttl: Duration::from_secs(120),
            heartbeat_interval: Duration::from_secs(10),
            validation_mode: "Strict".to_string(),
            max_transmit_size: 1024 * 1024 * 5, // 5 MB
            explicit_relays: 3,
        }
    }
}

impl NodeConfig {
    /// Load configuration.
    ///
    /// * `explicit_path = Some(p)` — load *only* `p`. If the file is missing,
    ///   return an error (no silent fallback). This is what an operator gets
    ///   when they pass `--config <path>` on the command line, and is also
    ///   the right behavior for systemd units / containers that bake the
    ///   path into their service definition.
    /// * `explicit_path = None` — search the legacy default locations
    ///   (`config.toml`, `config/node.toml`, `.supernova/node.toml`). This
    ///   path also auto-creates `config.toml` if nothing is found, preserving
    ///   the historical "just works" zero-config bootstrap.
    ///
    /// Prior revisions ignored the operator's `--config` flag entirely and
    /// always searched the legacy locations — `-c /etc/supernova.toml`
    /// silently loaded `./config.toml` instead. The explicit-path branch
    /// here closes that foot-gun.
    pub fn load(explicit_path: Option<&str>) -> Result<Self, ConfigError> {
        let mut config = Config::builder();
        config = config.add_source(Config::try_from(&Self::default())?);

        // Remember the file we actually loaded from so `reload()` /
        // `watch_config()` can operate on it instead of re-searching.
        let resolved_source: Option<PathBuf>;

        if let Some(path) = explicit_path {
            let pb = PathBuf::from(path);
            if !pb.exists() {
                return Err(ConfigError::Message(format!(
                    "Configuration file not found: {} (working dir: {})",
                    path,
                    std::env::current_dir()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| "<unknown>".into())
                )));
            }
            info!("Loading configuration from: {:?}", pb);
            // The `config` crate's `File::with_name` strips the extension
            // and probes for any supported format. Trim the trailing `.toml`
            // so an explicit path like `foo.toml` resolves to `foo` (matching
            // the historical search behavior below).
            let stem = path.trim_end_matches(".toml");
            config = config.add_source(File::with_name(stem));
            resolved_source = Some(pb);
        } else {
            // Try multiple config file locations
            let config_paths = vec![
                PathBuf::from("config.toml"),           // Root directory
                PathBuf::from("config/node.toml"),      // Legacy location
                PathBuf::from(".supernova/node.toml"),  // User directory
            ];

            let mut config_loaded = None;
            for config_path in &config_paths {
                if config_path.exists() {
                    info!("Loading configuration from: {:?}", config_path);
                    if let Some(config_str) = config_path.to_str() {
                        config = config.add_source(File::with_name(config_str.trim_end_matches(".toml")));
                        config_loaded = Some(config_path.clone());
                        break;
                    }
                }
            }

            if config_loaded.is_none() {
                warn!("No configuration file found, using defaults");
                let default_path = PathBuf::from("config.toml");
                if let Err(e) = Self::create_default_config(&default_path) {
                    warn!("Failed to create default config file: {}", e);
                }
            }
            resolved_source = config_loaded;
        }

        // Environment overrides.
        //
        // Every top-level `NodeConfig` field is a nested struct, and the leaf
        // field names themselves contain underscores (`max_peers`,
        // `listen_addr`, `db_path`, `bootstrap_nodes`, ...). A single `_`
        // separator therefore cannot both strip the `SUPERNOVA` prefix AND
        // address a nested leaf: `SUPERNOVA_NETWORK_MAX_PEERS` would split into
        // the non-existent path `network.max.peers` and be silently discarded.
        //
        // Use a distinct nested separator so the two roles never collide:
        //   * `prefix_separator("_")` strips the `SUPERNOVA_` prefix.
        //   * `separator("__")` delimits nested path segments.
        // Thus `SUPERNOVA_NETWORK__MAX_PEERS` maps to `network.max_peers` and
        // `SUPERNOVA_STORAGE__DB_PATH` maps to `storage.db_path`.
        config = config.add_source(
            Environment::with_prefix("SUPERNOVA")
                .prefix_separator("_")
                .separator("__")
                .try_parsing(true),
        );

        let mut config: NodeConfig = config.build()?.try_deserialize()?;
        // `source_path` is `#[serde(skip)]`, so it is always `None` after
        // deserialization; record the file we resolved above.
        config.source_path = resolved_source;
        Self::ensure_directories(&config)?;
        if let Err(e) = config.validate() {
            return Err(ConfigError::Message(format!("Configuration validation error: {e}")));
        }

        // Log loaded configuration for debugging
        info!("Configuration loaded:");
        info!("  Network listen_addr: {}", config.network.listen_addr);
        info!("  Bootstrap nodes: {} configured", config.network.bootstrap_nodes.len());
        for (i, node) in config.network.bootstrap_nodes.iter().enumerate() {
            info!("    [{}] {}", i, node);
        }

        Ok(config)
    }

    pub async fn reload(&mut self) -> Result<(), ConfigError> {
        info!("Reloading configuration");
        // Reload from the exact file this config was loaded from, rather than
        // re-running the legacy multi-path search (which could silently swap in
        // a different file or freshly-generated defaults). If we never recorded
        // a source path (e.g. the process started from pure defaults with no
        // config file on disk), refuse to guess.
        let source = self.source_path.clone().ok_or_else(|| {
            ConfigError::Message(
                "Cannot reload configuration: no source file path was recorded at load time \
                 (node was started without a config file). Restart the node to change config."
                    .to_string(),
            )
        })?;
        let source_str = source.to_str().ok_or_else(|| {
            ConfigError::Message(format!(
                "Cannot reload configuration: source path {source:?} is not valid UTF-8"
            ))
        })?;
        match Self::load(Some(source_str)) {
            Ok(new_config) => {
                if let Err(e) = new_config.validate() {
                    error!("Invalid configuration: {}", e);
                    return Err(ConfigError::Message(format!(
                        "Invalid configuration: {}",
                        e
                    )));
                }
                *self = new_config;
                info!("Configuration reloaded successfully");
                Ok(())
            }
            Err(e) => {
                error!("Failed to reload configuration: {}", e);
                Err(e)
            }
        }
    }

    pub async fn watch_config(&self) -> Result<tokio::sync::mpsc::Receiver<()>, ConfigError> {
        // Watch the file this config was actually loaded from, not a hardcoded
        // legacy location. Without a recorded source path there is nothing
        // meaningful to watch, so surface an error rather than silently
        // watching the wrong file.
        let config_path = self.source_path.clone().ok_or_else(|| {
            ConfigError::Message(
                "Cannot watch configuration: no source file path was recorded at load time \
                 (node was started without a config file)."
                    .to_string(),
            )
        })?;
        let (tx, rx) = tokio::sync::mpsc::channel(1);

        let watcher_result = RecommendedWatcher::new(
            move |res: Result<notify::Event, notify::Error>| match res {
                Ok(event) => {
                    if event.kind.is_modify() {
                        if let Err(e) = tx.try_send(()) {
                            match e {
                                tokio::sync::mpsc::error::TrySendError::Full(_) => {
                                    error!("Config reload channel full");
                                }
                                tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                                    error!("Config reload channel closed");
                                }
                            }
                        }
                    }
                }
                Err(e) => error!("Config watch error: {}", e),
            },
            notify::Config::default(),
        );

        let mut watcher = match watcher_result {
            Ok(w) => w,
            Err(e) => return Err(ConfigError::Foreign(Box::new(NotifyError(e)))),
        };

        let watch_result = watcher.watch(&config_path, RecursiveMode::NonRecursive);
        if let Err(e) = watch_result {
            return Err(ConfigError::Foreign(Box::new(NotifyError(e))));
        }

        Ok(rx)
    }

    fn create_default_config(path: &PathBuf) -> std::io::Result<()> {
        let default_config = Self::default();
        let toml = toml::to_string_pretty(&default_config)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        fs::write(path, toml)?;
        info!("Created default configuration file at {:?}", path);
        Ok(())
    }

    fn ensure_directories(config: &NodeConfig) -> Result<(), ConfigError> {
        // Create storage directory
        if let Err(e) = fs::create_dir_all(&config.storage.db_path) {
            return Err(ConfigError::Foreign(Box::new(IoError(e))));
        }
        info!(
            "Ensured storage directory exists at {:?}",
            config.storage.db_path
        );

        // Create backup directory
        if let Err(e) = fs::create_dir_all(&config.backup.backup_dir) {
            return Err(ConfigError::Foreign(Box::new(IoError(e))));
        }
        info!(
            "Ensured backup directory exists at {:?}",
            config.backup.backup_dir
        );

        Ok(())
    }

    /// Whether mainnet safeguards apply.
    pub fn is_production_or_mainnet(&self) -> bool {
        matches!(self.node.environment, NetworkEnvironment::Production) || self.node.is_mainnet()
    }

    pub fn validate(&self) -> Result<(), NodeConfigValidationError> {
        // Validate per-module config first
        self.network.validate()?;
        self.storage.validate()?;
        self.mempool.validate()?;
        self.backup.validate()?;
        self.node.validate()?;
        self.checkpoint.validate()?;

        // Cross-field validation
        let p2p_port = parse_libp2p_listen_port(&self.network.listen_addr)?;
        if self.api.port == 0 {
            return Err(NodeConfigValidationError::InvalidPort(
                "api.port cannot be 0".to_string(),
            ));
        }
        if p2p_port == self.api.port {
            return Err(NodeConfigValidationError::PortConflict(format!(
                "network.listen_addr TCP port ({p2p_port}) must differ from api.port ({})",
                self.api.port
            )));
        }

        // Defense-in-depth: when metrics are served, the metrics port must not
        // collide with either the API port or the P2P listen port, otherwise the
        // metrics server would fail to bind at runtime instead of at config time.
        if self.node.metrics_enabled {
            let metrics_port = self.node.metrics_port;
            if metrics_port == self.api.port {
                return Err(NodeConfigValidationError::PortConflict(format!(
                    "node.metrics_port ({metrics_port}) must differ from api.port ({})",
                    self.api.port
                )));
            }
            if metrics_port == p2p_port {
                return Err(NodeConfigValidationError::PortConflict(format!(
                    "node.metrics_port ({metrics_port}) must differ from \
                     network.listen_addr TCP port ({p2p_port})"
                )));
            }
        }

        // P0-5 & P0-6: Hard-gate Lightning and Testnet/Faucet off in Production / Mainnet.
        let is_production_or_mainnet = self.is_production_or_mainnet();
        // `environment` and `chain_id` are separate settings that must agree. An unknown
        // chain id starts a private chain with testnet rules, so a misspelled mainnet id
        // would leave the operator on the wrong chain without the mainnet safeguards.
        let is_mainnet_id = self.node.is_mainnet();
        let is_production = matches!(self.node.environment, NetworkEnvironment::Production);
        if is_production != is_mainnet_id
            || (!is_mainnet_id && self.node.chain_id.to_ascii_lowercase().contains("mainnet"))
        {
            return Err(NodeConfigValidationError::InvalidValue(format!(
                "node.chain_id '{}' and node.environment {:?} do not match: mainnet needs \
                 chain_id \"supernova-mainnet\" and environment \"Production\", and no other \
                 network may use either",
                self.node.chain_id, self.node.environment
            )));
        }
        if is_production_or_mainnet && !self.api.enable_auth {
            return Err(NodeConfigValidationError::InvalidValue(
                "api.enable_auth must be true on mainnet: any local program could spend from \
                 the node's wallet"
                    .to_string(),
            ));
        }
        if let Err(e) = crate::api::client_ip::TrustedProxies::parse(&self.api.trusted_proxies) {
            return Err(NodeConfigValidationError::InvalidValue(format!(
                "api.trusted_proxies: {e}"
            )));
        }
        if is_production_or_mainnet && self.node.enable_lightning {
            return Err(NodeConfigValidationError::InvalidValue(
                "node.enable_lightning must be false in Production/mainnet v1.0 \
                 (Lightning L2 unlocks in v1.1 after dedicated audit)"
                    .to_string(),
            ));
        }
        if is_production_or_mainnet && (self.testnet.enabled || self.testnet.enable_faucet) {
            return Err(NodeConfigValidationError::InvalidValue(
                "testnet.enabled and testnet.enable_faucet must be false in Production/mainnet"
                    .to_string(),
            ));
        }

        // Security: refuse to start with empty, short, or placeholder API keys in
        // non-development environments when authentication is enabled.
        let is_non_dev = matches!(
            self.node.environment,
            NetworkEnvironment::Production | NetworkEnvironment::Testnet
        );
        let has_invalid_or_missing_keys = match self.api.api_keys.as_ref() {
            None => true,
            Some(keys) if keys.is_empty() => true,
            Some(keys) => keys.iter().any(|k| {
                let trimmed = k.trim();
                let lowered = trimmed.to_ascii_lowercase();
                trimmed.len() < 32
                    || crate::api::PLACEHOLDER_KEY_MARKERS.iter().any(|m| lowered.contains(m))
            }),
        };

        if is_non_dev && self.api.enable_auth && has_invalid_or_missing_keys {
            let env_name = match self.node.environment {
                NetworkEnvironment::Production => "production",
                NetworkEnvironment::Testnet => "testnet",
                NetworkEnvironment::Development => "development",
            };
            return Err(NodeConfigValidationError::InvalidValue(format!(
                "api.enable_auth is true in {}, but api.api_keys is empty, too short (<32 chars), \
                 or contains a placeholder value. Generate a secure key with: \
                 supernova-node generate-api-key",
                env_name
            )));
        }

        Ok(())
    }
}

/// Custom error wrapper that converts to ConfigError
#[derive(Debug)]
pub struct IoError(std::io::Error);

impl From<std::io::Error> for IoError {
    fn from(err: std::io::Error) -> Self {
        IoError(err)
    }
}

impl From<IoError> for ConfigError {
    fn from(err: IoError) -> Self {
        ConfigError::NotFound(err.0.to_string())
    }
}

impl std::fmt::Display for IoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IO Error: {}", self.0)
    }
}

impl std::error::Error for IoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Custom error wrapper that converts to ConfigError
#[derive(Debug)]
pub struct NotifyError(notify::Error);

impl From<notify::Error> for NotifyError {
    fn from(err: notify::Error) -> Self {
        NotifyError(err)
    }
}

impl From<NotifyError> for ConfigError {
    fn from(err: NotifyError) -> Self {
        ConfigError::Foreign(Box::new(err.0))
    }
}

impl std::fmt::Display for NotifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Notify Error: {}", self.0)
    }
}

impl std::error::Error for NotifyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[cfg(test)]
mod env_override_tests {
    use super::*;
    use config::{Config, Environment, File, FileFormat, Source};

    fn env_source() -> Environment {
        Environment::with_prefix("SUPERNOVA")
            .prefix_separator("_")
            .separator("__")
            .try_parsing(true)
    }

    /// Regression test for the env-override separator collision.
    ///
    /// Every top-level `NodeConfig` field is a nested struct whose leaf names
    /// contain underscores, so the old single-`_` separator turned
    /// `SUPERNOVA_NETWORK_MAX_PEERS` into the non-existent path
    /// `network.max.peers` and silently discarded it. This asserts that the
    /// `prefix_separator("_")` + `separator("__")` scheme both (a) maps env
    /// vars to the correct dotted leaf paths and (b) that those overrides
    /// actually reach the typed `NodeConfig` when merged over defaults —
    /// mirroring the production `File` + `Environment` layering in `load`.
    ///
    /// The two env vars are unique to this test, and the assertions run in a
    /// single test so there is no cross-test race on the process-global
    /// environment.
    #[test]
    fn nested_env_override_maps_and_applies() {
        std::env::set_var("SUPERNOVA_NETWORK__MAX_PEERS", "123");
        std::env::set_var("SUPERNOVA_STORAGE__DB_PATH", "/tmp/supernova-env-test-db");

        // (a) The env source collapses to the correct dotted leaf paths, and
        // NOT the broken `network.max.peers` the single-`_` separator produced.
        let collected = env_source().collect().expect("collect env");
        assert!(
            collected.contains_key("network.max_peers"),
            "expected key network.max_peers, got: {:?}",
            collected.keys().collect::<Vec<_>>()
        );
        assert!(
            collected.contains_key("storage.db_path"),
            "expected key storage.db_path, got: {:?}",
            collected.keys().collect::<Vec<_>>()
        );
        assert!(!collected.contains_key("network.max.peers"));

        // (b) End-to-end: the override reaches the typed leaf after merging
        // over the serialized defaults (same TOML the node writes/reads).
        let defaults_toml = toml::to_string_pretty(&NodeConfig::default())
            .expect("serialize default config to toml");
        let built = Config::builder()
            .add_source(File::from_str(&defaults_toml, FileFormat::Toml))
            .add_source(env_source())
            .build()
            .expect("build config");
        let cfg: NodeConfig = built.try_deserialize().expect("deserialize NodeConfig");

        std::env::remove_var("SUPERNOVA_NETWORK__MAX_PEERS");
        std::env::remove_var("SUPERNOVA_STORAGE__DB_PATH");

        assert_eq!(cfg.network.max_peers, 123);
        assert_eq!(
            cfg.storage.db_path,
            std::path::PathBuf::from("/tmp/supernova-env-test-db")
        );
    }
}

#[cfg(test)]
mod shipped_config_tests {
    use super::*;
    use config::{Config, File};

    fn load(path: &std::path::Path) -> NodeConfig {
        Config::builder()
            .add_source(Config::try_from(&NodeConfig::default()).unwrap())
            .add_source(File::from(path))
            .build()
            .unwrap()
            .try_deserialize()
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// Every configuration we ship must start and accept a full block from a miner.
    #[test]
    fn shipped_configs_are_usable() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let tmp = tempfile::tempdir().unwrap();
        let mut problems = Vec::new();
        for file in [
            "config/mainnet.toml",
            "config/mainnet.docker.toml",
            "config/node.toml",
            "config/testnet.toml",
            "deployments/exchange-kit/node.mainnet.toml",
            "deployments/exchange-kit/node.testnet.toml",
            "deployments/testnet/config/bootstrap-node.toml",
            "deployments/testnet/config/faucet-node.toml",
            "deployments/testnet/config/miner-node.toml",
            "deployments/testnet/config/seed-node-1.toml",
            "deployments/testnet/config/seed-node-2.toml",
        ] {
            let mut cfg = load(&root.join(file));
            // submitblock carries the block as hex: two characters per byte.
            if cfg.api.max_json_payload_size * 1024 * 1024
                <= 2 * supernova_core::types::block::MAX_BLOCK_SIZE
            {
                problems.push(format!("{file}: max_json_payload_size refuses full blocks"));
            }
            if cfg.node.enable_lightning {
                problems.push(format!("{file}: enables unaudited Lightning"));
            }
            cfg.storage.db_path = tmp.path().join("data");
            cfg.backup.backup_dir = tmp.path().join("backups");
            cfg.checkpoint.data_dir = tmp.path().join("checkpoints");
            cfg.api.api_keys = Some(vec!["0123456789abcdef".repeat(3)]);
            if let Err(e) = cfg.validate() {
                problems.push(format!("{file}: {e}"));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        assert!(
            NodeConfig::default().api.max_json_payload_size * 1024 * 1024
                > 2 * supernova_core::types::block::MAX_BLOCK_SIZE
        );
    }

    #[test]
    fn unsafe_mainnet_settings_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let mut mainnet = NodeConfig::default();
        mainnet.network.max_peers = 500;
        mainnet.storage.db_path = tmp.path().join("data");
        mainnet.backup.backup_dir = tmp.path().join("backups");
        mainnet.node.chain_id = "supernova-mainnet".to_string();
        mainnet.node.environment = NetworkEnvironment::Production;
        mainnet.testnet.enabled = false;
        mainnet.testnet.enable_faucet = false;
        mainnet.api.api_keys = Some(vec!["0123456789abcdef".repeat(3)]);
        mainnet.validate().expect("baseline mainnet config");

        type Change = fn(&mut NodeConfig);
        let cases: [(&str, Change); 4] = [
            // A typo would silently start a private chain with testnet rules.
            ("misspelled chain id", |c| c.node.chain_id = "Mainnet".to_string()),
            ("production on another chain", |c| c.node.chain_id = "supernova-testnet".to_string()),
            ("mainnet marked as development", |c| c.node.environment = NetworkEnvironment::Development),
            ("no authentication", |c| c.api.enable_auth = false),
        ];
        for (name, change) in cases {
            let mut cfg = mainnet.clone();
            change(&mut cfg);
            assert!(cfg.validate().is_err(), "{name} was accepted");
        }
    }
}

#[cfg(test)]
mod source_path_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Build a unique temp directory for a single test, isolated so directory
    /// creation side-effects from `ensure_directories` stay out of the repo.
    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "supernova-cfg-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// A full config TOML (the same shape the node itself writes) built from
    /// defaults with only the asserted field overridden, and storage/backup
    /// dirs pointed into the temp dir so load()'s directory creation stays
    /// contained.
    fn config_toml(dir: &std::path::Path, max_peers: usize) -> String {
        let mut cfg = NodeConfig::default();
        cfg.network.max_peers = max_peers;
        cfg.storage.db_path = dir.join("db");
        cfg.backup.backup_dir = dir.join("backup");
        toml::to_string_pretty(&cfg).expect("serialize config to toml")
    }

    /// Default config records no source path, so it cannot reload — the guard
    /// must refuse to guess rather than fall back to the legacy search.
    #[tokio::test]
    async fn reload_without_source_path_errors() {
        let mut cfg = NodeConfig::default();
        assert!(cfg.source_path.is_none());
        let err = cfg.reload().await.expect_err("reload must error without a source path");
        assert!(
            err.to_string().contains("no source file path"),
            "unexpected error: {err}"
        );
    }

    /// Same guard for the file watcher: no recorded path -> explicit error, not
    /// a hardcoded legacy location.
    #[tokio::test]
    async fn watch_without_source_path_errors() {
        let cfg = NodeConfig::default();
        let err = cfg
            .watch_config()
            .await
            .expect_err("watch_config must error without a source path");
        assert!(
            err.to_string().contains("no source file path"),
            "unexpected error: {err}"
        );
    }

    /// `source_path` is `#[serde(skip)]`: it must never appear in the on-disk
    /// TOML, keeping the persisted config shape unchanged.
    #[test]
    fn source_path_is_not_serialized() {
        let mut cfg = NodeConfig::default();
        cfg.source_path = Some(PathBuf::from("/etc/supernova/prod.toml"));
        let toml = toml::to_string_pretty(&cfg).expect("serialize");
        assert!(
            !toml.contains("source_path") && !toml.contains("prod.toml"),
            "source_path leaked into serialized toml:\n{toml}"
        );
    }

    /// End-to-end: `load(Some(path))` records that exact path, and a subsequent
    /// `reload()` re-reads the same file (picking up an edit) instead of the
    /// legacy search. This is the core of the fix.
    #[tokio::test]
    async fn load_records_path_and_reload_rereads_same_file() {
        let dir = unique_tmp_dir("reload");
        let cfg_file = dir.join("prod.toml");
        fs::write(&cfg_file, config_toml(&dir, 128)).expect("write config");
        let path_str = cfg_file.to_str().unwrap().to_string();

        let mut cfg = NodeConfig::load(Some(&path_str)).expect("initial load");
        assert_eq!(cfg.source_path.as_deref(), Some(cfg_file.as_path()));
        assert_eq!(cfg.network.max_peers, 128);

        // Mutate the very file we loaded from; reload must observe the change.
        fs::write(&cfg_file, config_toml(&dir, 200)).expect("rewrite config");
        cfg.reload().await.expect("reload from recorded path");
        assert_eq!(cfg.network.max_peers, 200);
        // The recorded source path survives the reload.
        assert_eq!(cfg.source_path.as_deref(), Some(cfg_file.as_path()));

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod port_conflict_tests {
    use super::*;

    /// Build a `NodeConfig` whose cross-field validation is reachable without
    /// filesystem side effects: checkpoints disabled (no dir creation) and the
    /// default `Development` environment (so the API-key guard is inert).
    fn base_config() -> NodeConfig {
        let mut cfg = NodeConfig::default();
        cfg.checkpoint.checkpoints_enabled = false;
        // The default network caps (inbound 128 / outbound 32) exceed the
        // default max_peers (50), which fails an unrelated network check before
        // cross-field port validation is reached. Raise max_peers so these
        // tests exercise the port logic, not the peer-cap logic.
        cfg.network.max_peers = 200;
        cfg
    }

    /// Baseline sanity: NetworkConfig::default() must pass its own
    /// validation without requiring manual max_peers overrides.
    #[test]
    fn default_network_config_validates() {
        NetworkConfig::default()
            .validate()
            .expect("NetworkConfig::default() must pass validate()");
    }

    /// Baseline sanity: the default distinct ports (p2p 8000, api 8080,
    /// metrics 9000) validate cleanly.
    #[test]
    fn distinct_ports_validate() {
        base_config().validate().expect("distinct ports must validate");
    }

    /// When metrics are enabled, a metrics port equal to the API port is a
    /// cross-field conflict caught at config time, not left to fail at bind.
    #[test]
    fn metrics_port_equal_to_api_port_is_rejected() {
        let mut cfg = base_config();
        cfg.node.metrics_enabled = true;
        cfg.node.metrics_port = cfg.api.port;
        let err = cfg
            .validate()
            .expect_err("metrics_port == api.port must be rejected");
        assert!(
            matches!(err, NodeConfigValidationError::PortConflict(_)),
            "unexpected error variant: {err:?}"
        );
    }

    /// Same guard against colliding with the P2P listen port.
    #[test]
    fn metrics_port_equal_to_p2p_port_is_rejected() {
        let mut cfg = base_config();
        let p2p_port = parse_libp2p_listen_port(&cfg.network.listen_addr).unwrap();
        cfg.node.metrics_enabled = true;
        cfg.node.metrics_port = p2p_port;
        let err = cfg
            .validate()
            .expect_err("metrics_port == p2p_port must be rejected");
        assert!(
            matches!(err, NodeConfigValidationError::PortConflict(_)),
            "unexpected error variant: {err:?}"
        );
    }

    /// The metrics cross-field check is gated on `metrics_enabled`: a disabled
    /// metrics server may nominally share a port without failing validation.
    #[test]
    fn metrics_port_collision_ignored_when_disabled() {
        let mut cfg = base_config();
        cfg.node.metrics_enabled = false;
        cfg.node.metrics_port = cfg.api.port;
        cfg.validate()
            .expect("disabled metrics must not trigger a port conflict");
    }

    #[test]
    fn production_rejects_lightning_testnet_and_faucet() {
        // Default config has Lightning disabled.
        assert!(!GeneralConfig::default().enable_lightning);

        let mut prod = base_config();
        prod.node.environment = NetworkEnvironment::Production;
        prod.node.chain_id = "supernova-mainnet".to_string();
        prod.node.enable_lightning = false;
        prod.testnet.enabled = false;
        prod.testnet.enable_faucet = false;
        prod.api.api_keys = Some(vec!["sn_prod_secure_key_0123456789abcdef".to_string()]);
        prod.validate()
            .expect("clean production config must validate");

        // P0-5: Production + enable_lightning=true must be rejected.
        let mut with_ln = prod.clone();
        with_ln.node.enable_lightning = true;
        assert!(with_ln.validate().is_err());

        // P0-6: Production + testnet.enabled=true must be rejected.
        let mut with_testnet = prod.clone();
        with_testnet.testnet.enabled = true;
        assert!(with_testnet.validate().is_err());

        // P0-6: Production + testnet.enable_faucet=true must be rejected.
        let mut with_faucet = prod.clone();
        with_faucet.testnet.enable_faucet = true;
        assert!(with_faucet.validate().is_err());
    }
}
