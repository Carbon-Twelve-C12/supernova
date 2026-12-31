use crate::adapters::{
    TransactionPoolNodeMethods,
};
use crate::api::types::{LoadAverage, LogEntry, NodeInfo, NodeMetrics, SystemInfo, VersionInfo};
use crate::api::ApiConfig;
use crate::config::NodeConfig;
use crate::mempool::TransactionPool;
use crate::metrics::performance::PerformanceMonitor;
use crate::network::{NetworkCommand, NetworkProxy, P2PNetwork};
use crate::storage::{
    BlockchainDB, ChainState, DatabaseShutdownHandler, StorageError, WriteAheadLog,
};
use crate::testnet::NodeTestnetManager;
use crate::testnet::TestnetNodeConfig;
use supernova_core::consensus::capabilities::NetworkProfile;
use supernova_core::consensus::chain_params::ChainParams;
use supernova_core::crypto::quantum::QuantumScheme;
use supernova_core::lightning::manager::{LightningEvent, LightningManager};
use supernova_core::lightning::wallet::LightningWallet;
use supernova_core::lightning::LightningConfig;
use supernova_core::types::block::Block;
use supernova_core::types::transaction::Transaction;
use hex;
use libp2p::PeerId;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use crate::sync_tracker::{self, Delivery, ServeBudget, Step, SyncStatus, SyncTracker};
use std::time::Instant;
use sysinfo::System;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};
use uuid;

/// Node status information for internal use
#[derive(Debug, Serialize, Deserialize)]
pub struct NodeStatusInfo {
    pub version: String,
    pub network: String,
    pub chain_id: String,
    pub chain_height: u64,
    pub mempool_size: usize,
    pub peer_count: usize,
    pub is_syncing: bool,
    pub is_testnet: bool,
}

/// Node operation errors
#[derive(Debug, Error)]
pub enum NodeError {
    #[error("Storage error: {0}")]
    StorageError(#[from] StorageError),
    #[error("Network error: {0}")]
    NetworkError(String),
    #[error("Configuration error: {0}")]
    ConfigError(String),
    #[error("Lightning Network error: {0}")]
    LightningError(String),
    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),
    #[error("General error: {0}")]
    General(String),
    #[error("Mempool error: {0}")]
    MempoolError(#[from] crate::mempool::MempoolError),
    #[error("Testnet error: {0}")]
    TestnetError(String),
}

impl From<Box<dyn std::error::Error>> for NodeError {
    fn from(err: Box<dyn std::error::Error>) -> Self {
        NodeError::General(err.to_string())
    }
}

impl From<supernova_core::lightning::LightningError> for NodeError {
    fn from(err: supernova_core::lightning::LightningError) -> Self {
        NodeError::General(format!("Lightning error: {:?}", err))
    }
}

impl From<supernova_core::lightning::wallet::WalletError> for NodeError {
    fn from(err: supernova_core::lightning::wallet::WalletError) -> Self {
        NodeError::LightningError(err.to_string())
    }
}

// Placeholder types for missing imports
type NetworkManager = P2PNetwork;
type BlockValidator = ();
type TransactionValidator = ();
type RpcServer = ();
type MemPool = TransactionPool;

/// Lightning event handler that can be shared across threads
#[derive(Clone)]
pub struct LightningEventHandler {
    /// Channel to send events for processing
    event_sender: mpsc::UnboundedSender<LightningEvent>,
}

impl LightningEventHandler {
    /// Create a new event handler
    pub fn new() -> (Self, mpsc::UnboundedReceiver<LightningEvent>) {
        let (event_sender, event_receiver) = mpsc::unbounded_channel();
        (Self { event_sender }, event_receiver)
    }

    /// Send an event
    pub fn send_event(
        &self,
        event: LightningEvent,
    ) -> Result<(), mpsc::error::SendError<LightningEvent>> {
        self.event_sender.send(event)
    }
}

/// Main node structure
pub struct Node {
    /// Node configuration
    config: Arc<RwLock<NodeConfig>>,
    /// Blockchain database
    db: Arc<BlockchainDB>,
    /// Chain state
    chain_state: Arc<RwLock<ChainState>>,
    /// Transaction mempool
    mempool: Arc<TransactionPool>,
    /// P2P network
    network: Arc<P2PNetwork>,
    /// Thread-safe network proxy for API access
    network_proxy: Arc<NetworkProxy>,
    /// Network command sender
    network_command_tx: mpsc::Sender<NetworkCommand>,
    /// Testnet manager (if enabled)
    testnet_manager: Option<Arc<NodeTestnetManager>>,
    /// Lightning Network manager
    lightning_manager: Option<Arc<RwLock<LightningManager>>>,
    /// Wallet manager (quantum-resistant wallet)
    wallet_manager: Option<Arc<RwLock<crate::wallet_manager::WalletManager>>>,
    pub api_config: ApiConfig,
    pub peer_id: PeerId,
    pub start_time: Instant,
    pub performance_monitor: Arc<PerformanceMonitor>,
    pub blockchain: Arc<RwLock<ChainState>>,
    pub wallet: Arc<()>,
    pub db_shutdown_handler: Option<Arc<DatabaseShutdownHandler>>,
    pub wal: Option<Arc<RwLock<WriteAheadLog>>>,
    /// The task that backs up keys, and how to stop it.
    key_backups: tokio::sync::Mutex<Option<(oneshot::Sender<()>, JoinHandle<()>)>>,
}

impl Node {
    /// Create a new node instance
    pub async fn new(config: NodeConfig) -> Result<Self, NodeError> {
        // Validate configuration
        config
            .validate()
            .map_err(|e| NodeError::ConfigError(e.to_string()))?;

        // Align global checkpoint manager with the active network before
        // initializing genesis or validating blocks.
        crate::blockchain::checkpoint::configure_checkpoint_manager_for_network(
            &config.node.chain_id,
        );

        // Initialize database
        let db = Arc::new(BlockchainDB::new(&config.storage.db_path)?);

        // Consensus parameters of the configured network, including the network that
        // signatures commit to.
        let chain_params = match NetworkProfile::from_chain_id(&config.node.chain_id) {
            Some(NetworkProfile::Mainnet) => ChainParams {
                mining_activation_timestamp:
                    crate::blockchain::genesis::MAINNET_MINING_ACTIVATION_TIMESTAMP,
                ..ChainParams::mainnet()
            },
            Some(network) => ChainParams::for_network(network),
            // A private chain: testnet rules, but its signatures must not be valid on a
            // public network.
            None => ChainParams {
                network: NetworkProfile::Regtest,
                ..ChainParams::testnet()
            },
        };

        // Initialize chain state
        let chain_state = Arc::new(RwLock::new(ChainState::with_params(
            Arc::clone(&db),
            chain_params,
        )?));

        // Initialize genesis block only when the database has no persisted genesis yet.
        // At height 0 after first boot, `get_height() == 0` still holds while
        // `get_best_block_hash()` and `get_genesis_hash()` are already populated.
        let needs_genesis = {
            let state = chain_state
                .read()
                .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?;
            state.get_height() == 0
                && state.get_best_block_hash() == [0u8; 32]
                && state.get_genesis_hash() == [0u8; 32]
        };

        if needs_genesis {
            tracing::info!("Creating genesis block for chain: {}", config.node.chain_id);

            // Create genesis block
            let genesis_block = crate::blockchain::create_genesis_block(&config.node.chain_id)
                .map_err(|e| NodeError::General(format!("Genesis creation failed: {}", e)))?;

            chain_state
                .write()
                .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?
                .initialize_with_genesis(genesis_block)
                .map_err(NodeError::StorageError)?;

            tracing::info!("Genesis block initialized successfully");
        } else {
            let expected_genesis = crate::blockchain::create_genesis_block(&config.node.chain_id)
                .map_err(|e| NodeError::General(format!("Genesis verification failed: {}", e)))?;
            let (stored_genesis, stored_height) = {
                let state = chain_state
                    .read()
                    .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?;
                (state.get_genesis_hash(), state.get_height())
            };
            if stored_genesis != [0u8; 32] && stored_genesis != expected_genesis.hash() {
                return Err(NodeError::StorageError(
                    crate::storage::StorageError::DatabaseError(format!(
                        "Stored genesis hash {} does not match chain '{}' genesis {}",
                        hex::encode(stored_genesis),
                        config.node.chain_id,
                        hex::encode(expected_genesis.hash()),
                    )),
                ));
            }
            tracing::info!(
                "Loaded existing chain state (genesis={}, height={})",
                hex::encode(&stored_genesis[..8]),
                stored_height
            );
        }
        
        // Initialize mempool
        let mempool_config = crate::mempool::MempoolConfig::from(config.mempool.clone());
        let mempool = Arc::new(TransactionPool::new(mempool_config));

        // Initialize network with persistent peer ID stored alongside configured DB path
        let data_dir = config.storage.db_path.clone();
        
        // Ensure data directory exists
        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            warn!("Failed to create data directory {:?}: {}", data_dir, e);
        }
        
        info!("Initializing peer identity from directory: {:?}", data_dir);
        
        let keypair = crate::network::peer_identity::load_or_generate_keypair(&data_dir)
            .map_err(|e| {
                error!("CRITICAL: Failed to load peer identity: {}", e);
                NodeError::General(format!("Failed to load peer identity: {}", e))
            })?;
        let pq_identity = crate::network::peer_identity::load_or_generate_pq_identity(&data_dir)
            .map_err(|e| {
                error!("CRITICAL: Failed to load PQ peer identity: {}", e);
                NodeError::General(format!("Failed to load PQ peer identity: {}", e))
            })?;
        
        info!("Peer identity loaded successfully");
        let lightning_seed = keypair
            .derive_secret(b"supernova lightning wallet v1")
            .map(|seed| seed.to_vec());
        
        let genesis_hash = chain_state
            .read()
            .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?
            .get_genesis_hash();
        let (mut network, command_tx, event_rx) =
            P2PNetwork::new(
                Some(keypair),
                genesis_hash,
                &config.node.chain_id,
                Some(config.network.listen_addr.clone()), // Pass configured listen address
                Some(config.network.pubsub_config.validation_mode.clone()), // Gossipsub validation mode
            ).await?;
        network.set_quantum_p2p_config(pq_identity);
        
        // Wire configured mDNS preference and built-in Mainnet DNS seed fallback
        network.set_enable_mdns(config.network.enable_mdns);
        let diversity = &config.network.peer_diversity;
        network.set_connection_limits(
            config.network.max_peers,
            config.network.max_inbound_connections,
            if diversity.enabled { diversity.max_peers_per_subnet } else { usize::MAX },
        );

        let effective_bootstrap_nodes: Vec<String> = if !config.network.bootstrap_nodes.is_empty() {
            config.network.bootstrap_nodes.clone()
        } else if matches!(config.node.chain_id.as_str(), "mainnet" | "supernova-mainnet") {
            info!("No bootstrap_nodes configured; falling back to built-in Mainnet DNS seeds");
            vec![
                "/dns4/seed1.supernovanetwork.xyz/tcp/8333/p2p/12D3KooWQ19rctiE4wuh2Wud6XZ8iGnkHtUVB8WP9vGGDMhLFoSb".to_string(),
                "/dns4/seed2.supernovanetwork.xyz/tcp/8333/p2p/12D3KooWS58oLeYumgbLKpwe8WL7NCiovMHYaH5piJAWDeCJnT3o".to_string(),
                "/dns4/seed3.supernovanetwork.xyz/tcp/8333/p2p/12D3KooWBx5Q4j3abFdGcyJCKMoYxCEatipmJYoKwZCfCMmMrdaz".to_string(),
            ]
        } else {
            Vec::new()
        };

        info!("Checking bootstrap_nodes config: {} entries", effective_bootstrap_nodes.len());

        if !effective_bootstrap_nodes.is_empty() {
            info!(
                "Loading {} bootstrap nodes from config: {:?}",
                effective_bootstrap_nodes.len(),
                effective_bootstrap_nodes
            );

            for bootstrap_str in &effective_bootstrap_nodes {
                info!("Parsing bootstrap node: {}", bootstrap_str);

                // Parse multiaddr (supports /dns4, /ip4, peer_id@host:port, and host:port)
                match crate::network::parse_bootstrap_address(bootstrap_str) {
                    Ok(multiaddr) => {
                        let peer_id = multiaddr
                            .iter()
                            .find_map(|proto| {
                                if let libp2p::multiaddr::Protocol::P2p(id) = proto {
                                    Some(id)
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_else(libp2p::PeerId::random);

                        network.add_bootstrap_node(peer_id, multiaddr.clone());
                        info!("✓ Bootstrap node added to network: {}", multiaddr);
                    }
                    Err(e) => {
                        warn!("✗ Failed to parse bootstrap node {}: {}", bootstrap_str, e);
                    }
                }
            }

            info!("Bootstrap loading complete - {} nodes in network", network.bootstrap_count());
        } else {
            info!("No bootstrap nodes in config");
        }

        // Create thread-safe network proxy for API access BEFORE wrapping in Arc,
        // and attach `cached_stats` so sync readiness/metrics queries reflect live peers.
        let (network_proxy, proxy_request_rx, cached_stats) = NetworkProxy::new(
            network.local_peer_id(),
            network.network_id().to_string(),
            command_tx.clone(),
        );
        network.set_proxy_cached_stats(cached_stats);
        let network_proxy = Arc::new(network_proxy);

        // Start network with proxy request processing integrated
        // This must be done BEFORE wrapping network in Arc since start() takes &self
        network.start(Some(proxy_request_rx)).await
            .map_err(|e| NodeError::NetworkError(e.to_string()))?;

        info!("P2P network started with integrated proxy request processing");

        let peer_id = network.local_peer_id();
        let network = Arc::new(network);

        // Initialize testnet manager if enabled
        let testnet_manager = if config.testnet.enabled {
            // Convert TestnetConfig to TestnetNodeConfig
            let testnet_node_config = TestnetNodeConfig {
                enabled: config.testnet.enabled,
                network_id: config.testnet.network_id.clone(),
                enable_faucet: config.testnet.enable_faucet,
                faucet_amount: config.testnet.faucet_amount,
                faucet_cooldown: config.testnet.faucet_cooldown,
                faucet_max_balance: config.testnet.faucet_max_balance,
                enable_test_mining: config.testnet.enable_test_mining,
                test_mining_difficulty: config.testnet.test_mining_difficulty,
                enable_network_simulation: config.testnet.enable_network_simulation,
                simulated_latency_ms: config.testnet.simulated_latency_ms,
                simulated_packet_loss: config.testnet.simulated_packet_loss,
            };

            Some(Arc::new(
                NodeTestnetManager::new(testnet_node_config).map_err(NodeError::TestnetError)?,
            ))
        } else {
            None
        };

        // `peer_id` is captured from `network.local_peer_id()` above so
        // `/api/v1/node/info` and `getlocalpeerid` report the exact same identity.

        // Initialize Lightning Network if enabled
        let lightning_manager = if config.node.enable_lightning {
            // Create Lightning configuration
            let lightning_config = LightningConfig {
                default_channel_capacity: 1_000_000, // 0.01 NOVA in attaNova
                min_channel_capacity: 10_000,        // 0.0001 NOVA minimum
                max_channel_capacity: 16_777_215,    // ~0.16 NOVA maximum
                cltv_expiry_delta: 40,
                fee_base_mnova: 1000,
                fee_proportional_millionths: 1,
                use_quantum_signatures: config.node.enable_quantum_security,
                quantum_scheme: if config.node.enable_quantum_security {
                    Some(QuantumScheme::Dilithium)
                } else {
                    None
                },
                quantum_security_level: 1,
            };

            // Derived from the node's private identity key. It was once taken from the peer id,
            // which is public, so anyone could compute the wallet's keys.
            let lightning_seed = lightning_seed.ok_or_else(|| {
                NodeError::LightningError("identity key cannot derive a wallet seed".to_string())
            })?;

            // Create Lightning wallet
            let lightning_wallet = LightningWallet::new(
                lightning_seed,
                config.node.enable_quantum_security,
                if config.node.enable_quantum_security {
                    Some(QuantumScheme::Dilithium)
                } else {
                    None
                },
            )
            .map_err(|e| NodeError::LightningError(e.to_string()))?;

            // Create Lightning manager
            let (lightning_manager, event_receiver) =
                LightningManager::new(lightning_config, lightning_wallet)
                    .map_err(|e| NodeError::General(format!("Lightning manager error: {}", e)))?;

            // Create event handler and spawn processing task in the background
            let manager_clone = Arc::new(RwLock::new(lightning_manager));
            let manager_for_task = Arc::clone(&manager_clone);

            // Spawn event processing task in the background
            tokio::spawn(async move {
                Self::process_lightning_events(manager_for_task, event_receiver).await;
            });

            Some(manager_clone)
        } else {
            None
        };

        // Initialize wallet manager for testnet.
        //
        // Wallet storage is derived from the configured `storage.db_path` so
        // that the operator has a single directory to back up and a single
        // directory to wipe for a clean restart. Earlier revisions used
        // `dirs::data_dir().join("supernova").join("wallet")` (e.g.
        // `~/Library/Application Support/supernova/wallet/` on macOS), which
        // meant `rm -rf ./data` left the wallet keys + UTXO index orphaned in
        // the user's home directory — operators had no way to discover the
        // location without reading source, and "fresh start" workflows were
        // silently broken across runs.
        //
        // Migration note: existing testnet wallets at the legacy
        // `dirs::data_dir()/supernova/wallet/` location are NOT moved
        // automatically. Operators upgrading from RC3 or earlier should copy
        // the contents into their new `<data_dir>/wallet/` directory if they
        // want to preserve addresses.
        let wallet_path = config.storage.db_path.join("wallet");

        std::fs::create_dir_all(&wallet_path).ok();

        // Resolve the keystore passphrase. Errors here surface as a missing
        // wallet manager (the inner `match` below logs and returns `None`),
        // which is the right behaviour for a Production node booted without
        // SUPERNOVA_WALLET_PASSPHRASE — the node continues to serve P2P /
        // consensus duties without a wallet, rather than auto-unlocking
        // with a published default.
        let wallet_passphrase = match crate::wallet_manager::resolve_wallet_passphrase(&config) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::error!("Wallet keystore disabled: {}", e);
                None
            }
        };

        let wallet_manager = match wallet_passphrase.as_deref().map(|pass| {
            crate::wallet_manager::WalletManager::new(
                wallet_path,
                pass,
                Arc::clone(&db),
                Arc::clone(&chain_state),
                Arc::clone(&mempool),
                Arc::clone(&network_proxy),
            )
        }) {
            Some(Ok(wm)) => Ok(wm),
            Some(Err(e)) => Err(e),
            None => Err(crate::wallet_manager::WalletManagerError::KeystoreError(
                "wallet passphrase unavailable".to_string(),
            )),
        };
        let wallet_manager = match wallet_manager {
            Ok(wm) => {
                tracing::info!("Wallet manager initialized successfully");
                Some(Arc::new(RwLock::new(wm)))
            }
            Err(e) => {
                tracing::warn!("Failed to initialize wallet manager: {}", e);
                None
            }
        };

        // Spawn network event processing task (handles tx/block relay, IBD sync, and wallet scanning)
        let mempool_clone = Arc::clone(&mempool);
        let chain_state_clone = Arc::clone(&chain_state);
        let sync_command_tx = command_tx.clone();
        let wallet_manager_clone = wallet_manager.clone();
        let sync_status = Arc::clone(network_proxy.sync_status());
        tokio::spawn(async move {
            Self::process_network_events(
                event_rx,
                mempool_clone,
                chain_state_clone,
                sync_command_tx,
                wallet_manager_clone,
                sync_status,
            )
            .await;
        });

        Ok(Self {
            config: Arc::new(RwLock::new(config)),
            db,
            chain_state: Arc::clone(&chain_state),
            mempool,
            network,
            network_proxy,
            network_command_tx: command_tx,
            testnet_manager,
            lightning_manager,
            wallet_manager,
            api_config: ApiConfig::default(),
            peer_id,
            start_time: Instant::now(),
            performance_monitor: Arc::new(PerformanceMonitor::new(1000)),
            blockchain: chain_state,
            wallet: Arc::new(()),
            db_shutdown_handler: None,
            wal: None,
            key_backups: tokio::sync::Mutex::new(None),
        })
    }

    /// Start the node
    pub async fn start(&self) -> Result<(), NodeError> {
        tracing::info!("Starting Supernova node...");

        // Network already started in constructor with proxy request processing

        // Start testnet manager if enabled
        if let Some(testnet) = &self.testnet_manager {
            testnet.start().await.map_err(NodeError::TestnetError)?;
        }

        // Note: API server must be started separately after node creation
        // due to circular dependency (API server needs Arc<Node>)

        let backup = {
            let config = self
                .config
                .read()
                .map_err(|e| NodeError::ConfigError(format!("Config lock poisoned: {}", e)))?;
            config.backup.clone()
        };
        if backup.enable_automated_backups {
            let manager = crate::storage::backup::BackupManager::new(
                Arc::clone(&self.db),
                backup.backup_dir,
                backup.max_backups,
                backup.backup_interval,
            );
            self.stop_key_backups().await;
            let (stop, stopped) = oneshot::channel();
            let task = tokio::spawn(async move { manager.run_key_backups(stopped).await });
            *self.key_backups.lock().await = Some((stop, task));
        }

        tracing::info!("Node started successfully");
        Ok(())
    }

    /// Stop backing up keys, after finishing a backup in progress.
    async fn stop_key_backups(&self) {
        let Some((stop, mut task)) = self.key_backups.lock().await.take() else {
            return;
        };
        let _ = stop.send(());
        // The files are small, so this takes longer only if the disk hangs.
        if tokio::time::timeout(std::time::Duration::from_secs(3), &mut task).await.is_err() {
            tracing::warn!("Backup of the keys did not finish in time");
            task.abort();
        }
    }

    /// Stop the node
    pub async fn stop(&self) -> Result<(), NodeError> {
        tracing::info!("Stopping Supernova node...");

        // Before anything that can fail: the task reads files of the database, which is closed
        // after this.
        self.stop_key_backups().await;

        // Stop network
        self.network
            .stop()
            .await
            .map_err(|e| NodeError::NetworkError(e.to_string()))?;

        // Stop testnet manager if enabled
        if let Some(testnet) = &self.testnet_manager {
            testnet.stop().map_err(NodeError::TestnetError)?;
        }

        tracing::info!("Node stopped successfully");
        Ok(())
    }

    /// Get node configuration
    pub fn config(&self) -> Arc<RwLock<NodeConfig>> {
        Arc::clone(&self.config)
    }

    /// Get blockchain database
    pub fn db(&self) -> Arc<BlockchainDB> {
        Arc::clone(&self.db)
    }

    /// Get chain state
    pub fn chain_state(&self) -> Arc<RwLock<ChainState>> {
        Arc::clone(&self.chain_state)
    }

    /// Get mempool
    pub fn mempool(&self) -> Arc<TransactionPool> {
        Arc::clone(&self.mempool)
    }
    
    /// Set wallet manager (called by ApiFacade after Node creation)
    pub fn set_wallet_manager(&mut self, wallet_manager: Arc<RwLock<crate::wallet_manager::WalletManager>>) {
        self.wallet_manager = Some(wallet_manager);
        tracing::info!("Wallet manager integrated with node");
    }
    
    /// Get wallet manager reference
    pub fn get_wallet_manager(&self) -> Option<Arc<RwLock<crate::wallet_manager::WalletManager>>> {
        self.wallet_manager.as_ref().map(Arc::clone)
    }

    /// Get network
    pub fn network(&self) -> Arc<P2PNetwork> {
        Arc::clone(&self.network)
    }

    /// Get thread-safe network proxy for API access
    pub fn network_proxy(&self) -> Arc<NetworkProxy> {
        Arc::clone(&self.network_proxy)
    }

    /// Get testnet manager
    pub fn testnet_manager(&self) -> Option<Arc<NodeTestnetManager>> {
        self.testnet_manager.as_ref().map(Arc::clone)
    }

    /// Get faucet (if testnet is enabled)
    pub fn get_faucet(&self) -> Result<Option<Arc<NodeTestnetManager>>, NodeError> {
        Ok(self.testnet_manager.as_ref().map(Arc::clone))
    }

    /// Broadcast a transaction to the network
    pub fn broadcast_transaction(&self, tx: &Transaction) {
        let fee_rate = match self.chain_state.read() {
            Ok(chain) => {
                if chain.spends_reserved_soft_fork(tx) {
                    tracing::warn!(
                        "Refusing to relay transaction spending reserved soft-fork witness version (v4..v15)"
                    );
                    return;
                }
                if let Err(e) = chain.verify_transaction_authorization(tx) {
                    tracing::warn!("Refusing to broadcast unauthorized transaction: {}", e);
                    return;
                }
                match chain.calculate_transaction_fee_rate(tx) {
                    Some(rate) => rate,
                    None => {
                        tracing::warn!("Refusing to broadcast transaction with missing prevouts or negative fee");
                        return;
                    }
                }
            }
            Err(e) => {
                tracing::warn!("Cannot verify transaction for broadcast (chain lock poisoned): {}", e);
                return;
            }
        };

        // Add to mempool first
        if let Err(e) = self.mempool.add_transaction(tx.clone(), fee_rate) {
            tracing::warn!("Failed to add transaction to mempool: {}", e);
            return;
        }

        // Broadcast to network via real NetworkCommand channel (never placeholder no-op)
        if let Err(e) = self
            .network_command_tx
            .try_send(crate::network::NetworkCommand::AnnounceTransaction {
                transaction: tx.clone(),
                fee_rate,
            })
        {
            tracing::warn!("Failed to queue transaction broadcast: {}", e);
        } else {
            tracing::info!("Broadcasting transaction: {:?}", tx.hash());
        }
    }

    /// Whether the newest block is so old that this node has probably missed some.
    fn is_tip_old(chain: &ChainState) -> bool {
        const OLD: u64 = 3600;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        chain
            .get_header_at_height(chain.get_height())
            .is_none_or(|tip| tip.timestamp().saturating_add(OLD) < now)
    }

    /// Put a transaction from a peer into the mempool if it could be mined in the next block.
    /// Returns whether it was new and accepted.
    fn admit_transaction(
        transaction: Transaction,
        from_peer: Option<PeerId>,
        chain_state: &RwLock<ChainState>,
        mempool: &TransactionPool,
    ) -> bool {
        let tx_hash = transaction.hash();
        let id = hex::encode(&tx_hash[..8]);
        tracing::debug!("Processing received transaction {} from peer {:?}", id, from_peer);

        if mempool.holds_equivalent(&transaction) {
            tracing::trace!("Transaction already in mempool, ignoring");
            return false;
        }

        // Check the authorization against the current UTXO set and compute the true fee
        // rate. Fails closed if the lock is poisoned or an output is missing.
        let fee_rate = match chain_state.read() {
            Ok(chain) => {
                if chain.spends_reserved_soft_fork(&transaction) {
                    tracing::warn!(
                        "Rejecting non-standard transaction {} from peer {:?}: spends reserved soft-fork witness version (v4..v15)",
                        id,
                        from_peer
                    );
                    return false;
                }
                if let Err(e) = chain.verify_transaction_authorization(&transaction) {
                    tracing::warn!(
                        "Rejecting unauthorized transaction {} from peer {:?}: {}",
                        id,
                        from_peer,
                        e
                    );
                    return false;
                }
                chain.calculate_transaction_fee_rate(&transaction)
            }
            Err(e) => {
                tracing::warn!("Cannot verify transaction {} (chain lock poisoned): {}", id, e);
                return false;
            }
        };
        let Some(fee_rate) = fee_rate else {
            tracing::warn!(
                "Rejecting transaction {} from peer {:?}: missing prevout or invalid fee",
                id,
                from_peer
            );
            return false;
        };

        // Per-peer DoS rate limiting applies here.
        let peer = from_peer.map(|p| p.to_string());
        match mempool.add_transaction_from_peer(transaction, fee_rate, peer.as_deref()) {
            Ok(()) => {
                tracing::info!("Added received transaction {} to mempool", id);
                true
            }
            Err(e) => {
                tracing::warn!("Failed to add received transaction to mempool: {}", e);
                false
            }
        }
    }

    /// Process network events (transactions, blocks, peer status, and IBD sync)
    async fn process_network_events(
        mut event_rx: mpsc::Receiver<crate::network::NetworkEvent>,
        mempool: Arc<TransactionPool>,
        chain_state: Arc<RwLock<ChainState>>,
        mut command_tx: mpsc::Sender<crate::network::NetworkCommand>,
        wallet_manager: Option<Arc<RwLock<crate::wallet_manager::WalletManager>>>,
        sync_status: Arc<SyncStatus>,
    ) {
        tracing::info!("Network event processing task started");

        // The network waits for room in our event queue, so we must never wait for room in
        // its command queue, which others fill too. Both would wait forever. This queue is
        // only ours, and holds more than all waiting events can produce.
        let (outbox, mut outgoing) = mpsc::channel(1024);
        let network_tx = std::mem::replace(&mut command_tx, outbox);
        let forwarder = tokio::spawn(async move {
            while let Some(command) = outgoing.recv().await {
                if network_tx.send(command).await.is_err() {
                    break;
                }
            }
        });
        
        // What peers claim about their chains, and the sync in progress with one of them.
        let mut sync = SyncTracker::default();
        let mut serve_budget = ServeBudget::default();
        // Status goes to every peer, so new connections share one announcement.
        let mut last_status: Option<Instant> = None;
        let mut status_due = false;
        const STATUS_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
        const STATUS_MAX_INTERVAL: std::time::Duration = std::time::Duration::from_secs(120);
        const SYNC_MAX_HEADERS_SERVED: u64 = sync_tracker::MAX_HEADERS;
        const SYNC_MAX_BLOCKS_SERVED: usize = sync_tracker::MAX_BLOCKS;
        const SYNC_MAX_RESPONSE_BYTES: usize = sync_tracker::MAX_RESPONSE_BYTES;
        // Difficulty last reported to the network layer.
        let mut relay_bits = None;
        let mut sync_retry_ticker = tokio::time::interval(std::time::Duration::from_secs(5));
        sync_retry_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut mempool_expiry_ticker = tokio::time::interval(std::time::Duration::from_secs(60));
        mempool_expiry_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first round waits for peers to connect.
        let mut wallet_resend_ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + std::time::Duration::from_secs(120),
            std::time::Duration::from_secs(30 * 60),
        );
        wallet_resend_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            // If the chain is busy, the next round reports.
            if let Ok(chain) = chain_state.try_read() {
                sync_status.set(chain.get_height(), sync.lag(|| Self::is_tip_old(&chain)));
            }
            let event = tokio::select! {
                maybe_event = event_rx.recv() => {
                    match maybe_event {
                        Some(ev) => ev,
                        None => break,
                    }
                }
                _ = mempool_expiry_ticker.tick() => {
                    let removed = mempool.clear_expired();
                    if removed > 0 {
                        tracing::info!("Evicted {} expired transaction(s) from mempool", removed);
                    }
                    let stale =
                        crate::block_acceptance::evict_unspendable(&chain_state, &mempool);
                    if stale > 0 {
                        tracing::info!("Evicted {} unspendable transaction(s) from mempool", stale);
                    }
                    continue;
                }
                _ = wallet_resend_ticker.tick() => {
                    if let Some(wallet) = wallet_manager.clone() {
                        // Signature checks and disk reads: keep them off the event loop.
                        tokio::spawn(async move {
                            let _ = tokio::task::spawn_blocking(move || {
                                let Ok(wallet) = wallet.read() else { return };
                                match wallet.rebroadcast_unconfirmed() {
                                    Ok(0) => {}
                                    Ok(n) => tracing::info!("Sent {} unconfirmed payment(s) again", n),
                                    Err(e) => tracing::warn!("Failed to resend payments: {}", e),
                                }
                            })
                            .await;
                        });
                    }
                    continue;
                }
                _ = sync_retry_ticker.tick() => {
                    let now = Instant::now();
                    let tip = match chain_state.read() {
                        Ok(chain) => (
                            chain.get_height(),
                            chain.get_best_block_hash(),
                            chain.get_total_difficulty(),
                            chain.get_difficulty_target(),
                        ),
                        Err(_) => continue,
                    };
                    let (our_height, best_hash, total_difficulty, bits) = tip;
                    if relay_bits != Some(bits) {
                        relay_bits = Some(bits);
                        let _ = command_tx
                            .send(crate::network::NetworkCommand::SetRelayDifficulty { bits })
                            .await;
                    }
                    let since_status = last_status.map(|t| now.duration_since(t));
                    let wait = if status_due { STATUS_MIN_INTERVAL } else { STATUS_MAX_INTERVAL };
                    if last_status.is_some() && since_status.is_some_and(|t| t >= wait) {
                        last_status = Some(now);
                        status_due = false;
                        let _ = command_tx
                            .send(crate::network::NetworkCommand::AnnounceStatus {
                                version: 1,
                                height: our_height,
                                best_hash,
                                total_difficulty,
                            })
                            .await;
                    }
                    let step =
                        chain_state.read().ok().and_then(|chain| sync.tick(&*chain, now));
                    Self::run_sync_step(
                        step,
                        &mut sync,
                        &chain_state,
                        &mempool,
                        &wallet_manager,
                        &command_tx,
                    )
                    .await;
                    continue;
                }
            };
            match event {
                crate::network::NetworkEvent::NewTransaction { transaction, from_peer, receipt, .. } => {
                    let relay =
                        Self::admit_transaction(transaction, from_peer, &chain_state, &mempool);
                    // Only what we would mine ourselves is passed on. Otherwise one node could
                    // flood all others with transactions that never cost it a fee.
                    if let Some(receipt) = receipt {
                        let _ = command_tx
                            .send(crate::network::NetworkCommand::JudgeTransaction { receipt, relay })
                            .await;
                    }
                }
                crate::network::NetworkEvent::NewBlock { block, from_peer, total_difficulty, .. } => {
                    let block_hash = block.hash();
                    tracing::info!("Processing received block at height {} (hash: {}) from peer {:?}",
                        block.height(), hex::encode(&block_hash[..8]), from_peer);
                    
                    // Check if already have this block
                    if let Ok(chain) = chain_state.read() {
                        if chain.has_block(&block_hash) {
                            tracing::trace!("Block already in chain, ignoring");
                            continue;
                        }
                    }
                    
                    // Validate block
                    if !block.validate() {
                        tracing::warn!("Received invalid block from peer: failed validation");
                        continue;
                    }

                    // Only a claim, see `accept_block`.
                    let claimed_height = block.height();
                    // A valid block with an unknown parent means its sender has history we
                    // lack. Nothing else would tell us, so fetch it instead of only
                    // logging the failure and staying on a stale tip.
                    let is_orphan = chain_state
                        .read()
                        .is_ok_and(|chain| !chain.has_block(block.prev_block_hash()));
                    if let (true, Some(peer)) = (is_orphan, from_peer) {
                        if !block.header.meets_target() || claimed_height == 0 {
                            continue;
                        }
                        tracing::info!(
                            "Block {} from {} has an unknown parent",
                            hex::encode(&block_hash[..8]),
                            peer
                        );
                        sync.saw_block(peer, claimed_height, total_difficulty);
                        let step = chain_state
                            .read()
                            .ok()
                            .and_then(|chain| sync.start(&*chain, Instant::now()));
                        Self::run_sync_step(
                            step,
                            &mut sync,
                            &chain_state,
                            &mempool,
                            &wallet_manager,
                            &command_tx,
                        )
                        .await;
                        continue;
                    }
                    match crate::block_acceptance::accept_block(
                        block,
                        crate::block_acceptance::BlockOrigin::Unrequested,
                        Arc::clone(&chain_state),
                        Arc::clone(&mempool),
                        wallet_manager.clone(),
                    )
                    .await
                    {
                        Ok(Some(block)) => {
                            tracing::info!("Successfully added received block {} at height {} to active chain",
                                hex::encode(&block_hash[..8]), block.height());
                        }
                        Ok(None) => {
                            tracing::debug!(
                                "Stored side-branch/duplicate block {} (active chain unchanged)",
                                hex::encode(&block_hash[..8]),
                            );
                        }
                        Err(e) => {
                            tracing::warn!("Failed to add received block to chain: {}", e);
                        }
                    }
                }
                crate::network::NetworkEvent::NewPeer(_)
                | crate::network::NetworkEvent::PeerConnected(_) => {
                    let peer_id = match event {
                        crate::network::NetworkEvent::PeerConnected(info) => info.peer_id,
                        crate::network::NetworkEvent::NewPeer(peer_id) => peer_id,
                        _ => continue,
                    };
                    let recently = last_status.is_some_and(|t| t.elapsed() < STATUS_MIN_INTERVAL);
                    if recently {
                        // The ticker sends one for everybody who connected meanwhile.
                        status_due = true;
                    } else {
                        let status = match chain_state.read() {
                            Ok(chain) => Some((
                                chain.get_height(),
                                chain.get_best_block_hash(),
                                chain.get_total_difficulty(),
                            )),
                            Err(_) => None,
                        };
                        if let Some((height, best_hash, total_difficulty)) = status {
                            last_status = Some(Instant::now());
                            let _ = command_tx
                                .send(crate::network::NetworkCommand::AnnounceStatus {
                                    version: 1,
                                    height,
                                    best_hash,
                                    total_difficulty,
                                })
                                .await;
                        }
                    }
                    let _ = command_tx
                        .send(crate::network::NetworkCommand::SendToPeer {
                            peer_id,
                            message: crate::network::protocol::Message::GetStatus,
                        })
                        .await;
                }
                crate::network::NetworkEvent::PeerDisconnected(peer_id) => {
                    sync.remove(&peer_id);
                    serve_budget.remove(&peer_id);
                }
                crate::network::NetworkEvent::DirectedSendFailed { peer_id, .. } => {
                    // No answer will come, so ask somebody else.
                    let step = chain_state
                        .read()
                        .ok()
                        .and_then(|chain| sync.unsent(peer_id, &*chain, Instant::now()));
                    Self::run_sync_step(
                        step,
                        &mut sync,
                        &chain_state,
                        &mempool,
                        &wallet_manager,
                        &command_tx,
                    )
                    .await;
                }
                crate::network::NetworkEvent::PeerStatus {
                    peer_id,
                    height: peer_height,
                    total_difficulty: peer_difficulty,
                    ..
                } => {
                    sync.set_status(peer_id, peer_height, peer_difficulty);
                    let our_status = match chain_state.read() {
                        Ok(chain) => Some((
                            chain.get_height(),
                            chain.get_best_block_hash(),
                            chain.get_total_difficulty(),
                        )),
                        Err(_) => None,
                    };
                    if let Some((our_height, best_hash, total_difficulty)) = our_status {
                        // One order for both sides, so that two nodes never keep answering
                        // each other.
                        if (total_difficulty, our_height) > (peer_difficulty, peer_height) {
                            // Inform the lagging peer directly of our higher tip so it can start IBD.
                            let _ = command_tx
                                .send(crate::network::NetworkCommand::SendToPeer {
                                    peer_id,
                                    message: crate::network::protocol::Message::Status {
                                        version: 1,
                                        height: our_height,
                                        best_hash,
                                        total_difficulty,
                                        head_timestamp: std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .unwrap_or_default()
                                            .as_secs(),
                                    },
                                })
                                .await;
                        }
                    }
                    let step = chain_state
                        .read()
                        .ok()
                        .and_then(|chain| sync.start(&*chain, Instant::now()));
                    Self::run_sync_step(
                        step,
                        &mut sync,
                        &chain_state,
                        &mempool,
                        &wallet_manager,
                        &command_tx,
                    )
                    .await;
                }
                crate::network::NetworkEvent::BlockHeaders {
                    headers,
                    from_peer,
                    ..
                } => {
                    let Some(peer) = from_peer else { continue };
                    let step = chain_state.read().ok().and_then(|chain| {
                        sync.on_headers(peer, &headers, &*chain, Instant::now())
                    });
                    Self::run_sync_step(
                        step,
                        &mut sync,
                        &chain_state,
                        &mempool,
                        &wallet_manager,
                        &command_tx,
                    )
                    .await;
                }
                crate::network::NetworkEvent::BlocksReceived { blocks, from_peer, .. } => {
                    let Some(peer) = from_peer.filter(|p| sync.awaits_blocks_from(p)) else {
                        tracing::debug!("Ignoring blocks we did not ask {:?} for", from_peer);
                        continue;
                    };
                    let mut delivery = Delivery::default();
                    for block in blocks {
                        let block_hash = block.hash();
                        delivery.bad = !sync.asked_for(&block_hash) || !block.validate();
                        if delivery.bad {
                            break;
                        }
                        let size = bincode::serialized_size(&block).unwrap_or_default();
                        let result = crate::block_acceptance::accept_block(
                            block,
                            crate::block_acceptance::BlockOrigin::Requested,
                            Arc::clone(&chain_state),
                            Arc::clone(&mempool),
                            wallet_manager.clone(),
                        )
                        .await;
                        if let Err(e) = result {
                            tracing::warn!(
                                "Failed to apply sync block {}: {}",
                                hex::encode(&block_hash[..8]),
                                e
                            );
                            delivery.bad = true;
                            break;
                        }
                        delivery.blocks += 1;
                        delivery.bytes += usize::try_from(size).unwrap_or(usize::MAX);
                    }
                    let step = chain_state.read().ok().and_then(|chain| {
                        sync.on_blocks(peer, delivery, &*chain, Instant::now())
                    });
                    if step.is_none() && delivery.blocks > 0 {
                        // Caught up. The ticker tells everybody.
                        status_due = true;
                    }
                    Self::run_sync_step(
                        step,
                        &mut sync,
                        &chain_state,
                        &mempool,
                        &wallet_manager,
                        &command_tx,
                    )
                    .await;
                }
                crate::network::NetworkEvent::MessageReceived { peer_id, message } => {
                    // Server-side P2P sync responders (P0-1): serve Status, Headers, and Blocks
                    // directly to requesting peers so fresh nodes can IBD-sync from height 0!
                    match message {
                        crate::network::protocol::Message::GetStatus => {
                            let status = match chain_state.read() {
                                Ok(chain) => Some((
                                    chain.get_height(),
                                    chain.get_best_block_hash(),
                                    chain.get_total_difficulty(),
                                )),
                                Err(_) => None,
                            };
                            if let Some((height, best_hash, total_difficulty)) = status {
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::SendToPeer {
                                        peer_id,
                                        message: crate::network::protocol::Message::Status {
                                            version: 1,
                                            height,
                                            best_hash,
                                            total_difficulty,
                                            head_timestamp: std::time::SystemTime::now()
                                                .duration_since(std::time::UNIX_EPOCH)
                                                .unwrap_or_default()
                                                .as_secs(),
                                        },
                                    })
                                    .await;
                            }
                        }
                        crate::network::protocol::Message::Ping(nonce) => {
                            let _ = command_tx
                                .send(crate::network::NetworkCommand::SendToPeer {
                                    peer_id,
                                    message: crate::network::protocol::Message::Pong(nonce),
                                })
                                .await;
                        }
                        crate::network::protocol::Message::Pong(nonce) => {
                            serve_budget.confirm(&peer_id, nonce);
                        }
                        crate::network::protocol::Message::GetHeaders {
                            start_height,
                            end_height,
                        } => {
                            let response = match chain_state.read() {
                                Ok(chain) => {
                                    let tip_h = chain.get_height();
                                    let clamped_end = end_height
                                        .min(tip_h)
                                        .min(start_height.saturating_add(SYNC_MAX_HEADERS_SERVED - 1));
                                    let mut raw_headers = Vec::new();
                                    if start_height <= clamped_end {
                                        for h in start_height..=clamped_end {
                                            if let Some(header) = chain.get_header_at_height(h) {
                                                if let Ok(bytes) = bincode::serialize(&header) {
                                                    raw_headers.push(bytes);
                                                }
                                            }
                                        }
                                    }
                                    Some((raw_headers, chain.get_total_difficulty()))
                                }
                                Err(_) => None,
                            };
                            if let Some((headers, total_difficulty)) = response {
                                if !headers.is_empty() {
                                    tracing::debug!(
                                        "IBD server: serving {} header(s) ({}..={}) to {}",
                                        headers.len(),
                                        start_height,
                                        end_height,
                                        peer_id
                                    );
                                    let _ = command_tx
                                        .send(crate::network::NetworkCommand::SendToPeer {
                                            peer_id,
                                            message: crate::network::protocol::Message::Headers {
                                                headers,
                                                total_difficulty,
                                            },
                                        })
                                        .await;
                                }
                            }
                        }
                        crate::network::protocol::Message::GetBlocksByHash { .. }
                        | crate::network::protocol::Message::GetBlocksByHeight { .. }
                            if !serve_budget.allows(peer_id, Instant::now()) =>
                        {
                            tracing::debug!("Block serving budget of {} used up", peer_id);
                            if let Some(nonce) = serve_budget.last_unconfirmed(&peer_id) {
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::SendToPeer {
                                        peer_id,
                                        message: crate::network::protocol::Message::Ping(nonce),
                                    })
                                    .await;
                            }
                        }
                        crate::network::protocol::Message::GetBlocksByHash { block_hashes } => {
                            let raw_blocks: Vec<Vec<u8>> = match chain_state.read() {
                                Ok(chain) => {
                                    let mut out = Vec::new();
                                    let mut total_bytes = 0usize;
                                    for hash in block_hashes.iter().take(SYNC_MAX_BLOCKS_SERVED) {
                                        if let Some(blk) = chain.get_block(hash) {
                                            if let Ok(bytes) = bincode::serialize(&blk) {
                                                if total_bytes.saturating_add(bytes.len())
                                                    > SYNC_MAX_RESPONSE_BYTES
                                                    && !out.is_empty()
                                                {
                                                    break;
                                                }
                                                total_bytes = total_bytes.saturating_add(bytes.len());
                                                out.push(bytes);
                                            }
                                        }
                                    }
                                    out
                                }
                                Err(_) => Vec::new(),
                            };
                            if !raw_blocks.is_empty() {
                                let nonce = serve_budget
                                    .charge(peer_id, raw_blocks.iter().map(Vec::len).sum());
                                tracing::debug!(
                                    "IBD server: serving {} block(s) by hash to {}",
                                    raw_blocks.len(),
                                    peer_id
                                );
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::SendToPeer {
                                        peer_id,
                                        message: crate::network::protocol::Message::Blocks {
                                            blocks: raw_blocks,
                                        },
                                    })
                                    .await;
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::SendToPeer {
                                        peer_id,
                                        message: crate::network::protocol::Message::Ping(nonce),
                                    })
                                    .await;
                            }
                        }
                        crate::network::protocol::Message::GetBlocksByHeight {
                            start_height,
                            end_height,
                        } => {
                            let raw_blocks: Vec<Vec<u8>> = match chain_state.read() {
                                Ok(chain) => {
                                    let tip_h = chain.get_height();
                                    let clamped_end = end_height.min(tip_h).min(
                                        start_height
                                            .saturating_add((SYNC_MAX_BLOCKS_SERVED as u64) - 1),
                                    );
                                    let mut out = Vec::new();
                                    let mut total_bytes = 0usize;
                                    if start_height <= clamped_end {
                                        for h in start_height..=clamped_end {
                                            if let Ok(blk) = chain.get_block_at_height(h) {
                                                if let Ok(bytes) = bincode::serialize(&blk) {
                                                    if total_bytes.saturating_add(bytes.len())
                                                        > SYNC_MAX_RESPONSE_BYTES
                                                        && !out.is_empty()
                                                    {
                                                        break;
                                                    }
                                                    total_bytes =
                                                        total_bytes.saturating_add(bytes.len());
                                                    out.push(bytes);
                                                }
                                            }
                                        }
                                    }
                                    out
                                }
                                Err(_) => Vec::new(),
                            };
                            if !raw_blocks.is_empty() {
                                let nonce = serve_budget
                                    .charge(peer_id, raw_blocks.iter().map(Vec::len).sum());
                                tracing::debug!(
                                    "IBD server: serving {} block(s) ({}..={}) to {}",
                                    raw_blocks.len(),
                                    start_height,
                                    end_height,
                                    peer_id
                                );
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::SendToPeer {
                                        peer_id,
                                        message: crate::network::protocol::Message::Blocks {
                                            blocks: raw_blocks,
                                        },
                                    })
                                    .await;
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::SendToPeer {
                                        peer_id,
                                        message: crate::network::protocol::Message::Ping(nonce),
                                    })
                                    .await;
                            }
                        }
                        _ => {}
                    }
                }
                _ => {
                    // Other events handled elsewhere or not needed
                }
            }
        }
        
        drop(command_tx);
        let _ = forwarder.await;
        tracing::info!("Network event processing task stopped");
    }

    /// Carry out what the sync decided.
    async fn run_sync_step(
        mut next: Option<Step>,
        sync: &mut SyncTracker,
        chain_state: &Arc<RwLock<ChainState>>,
        mempool: &Arc<TransactionPool>,
        wallet_manager: &Option<Arc<RwLock<crate::wallet_manager::WalletManager>>>,
        command_tx: &mpsc::Sender<crate::network::NetworkCommand>,
    ) {
        while let Some(step) = next.take() {
            match step {
                Step::AskHeaders(peer, start_height, end_height) => {
                    tracing::info!("Sync: asking {} for headers {}..={}", peer, start_height, end_height);
                    let _ = command_tx
                        .send(crate::network::NetworkCommand::RequestHeaders {
                            start_height,
                            end_height,
                            preferred_peer: Some(peer),
                        })
                        .await;
                }
                Step::AskBlocks(peer, block_hashes) => {
                    tracing::info!("Sync: asking {} for {} block(s)", peer, block_hashes.len());
                    let _ = command_tx
                        .send(crate::network::NetworkCommand::RequestBlocks {
                            block_hashes,
                            preferred_peer: Some(peer),
                        })
                        .await;
                }
                Step::Activate(peer, hash) => {
                    let block = chain_state.read().ok().and_then(|chain| chain.get_block(&hash));
                    let ok = match block {
                        Some(block) => crate::block_acceptance::accept_block(
                            block,
                            crate::block_acceptance::BlockOrigin::Requested,
                            Arc::clone(chain_state),
                            Arc::clone(mempool),
                            wallet_manager.clone(),
                        )
                        .await
                        .is_ok(),
                        None => false,
                    };
                    next = chain_state
                        .read()
                        .ok()
                        .and_then(|chain| sync.activated(peer, ok, &*chain, Instant::now()));
                }
            }
        }
    }

    /// Process a new block
    pub async fn process_block(&self, block: Block) -> Result<(), NodeError> {
        tracing::info!("Processing block at height: {}", block.header.height);

        // Validate block
        if !block.validate() {
            return Err(NodeError::General("Block validation failed".to_string()));
        }

        let accepted = crate::block_acceptance::accept_block(
            block,
            crate::block_acceptance::BlockOrigin::Unrequested,
            Arc::clone(&self.chain_state),
            Arc::clone(&self.mempool),
            self.wallet_manager.clone(),
        )
        .await
        .map_err(NodeError::StorageError)?;

        if let Some(block) = accepted {
            // Broadcast to network via NetworkCommand channel (not no-op P2PNetwork stub)
            let _ = self
                .network_command_tx
                .send(crate::network::NetworkCommand::AnnounceBlock {
                    height: block.height(),
                    block,
                    total_difficulty: self
                        .chain_state
                        .read()
                        .map(|c| c.get_total_difficulty())
                        .unwrap_or(0),
                })
                .await;
        }

        Ok(())
    }

    /// Get storage (blockchain database)
    pub fn storage(&self) -> Arc<BlockchainDB> {
        Arc::clone(&self.db)
    }

    /// Get node status
    pub async fn get_status(&self) -> NodeStatusInfo {
        let config = match self.config.read() {
            Ok(c) => c,
            Err(_) => {
                error!("Config lock poisoned in get_status");
                return NodeStatusInfo {
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    network: "unknown".to_string(),
                    chain_id: "unknown".to_string(),
                    chain_height: 0,
                    mempool_size: 0,
                    peer_count: 0,
                    is_syncing: false,
                    is_testnet: false,
                };
            }
        };
        let chain_height = self
            .chain_state
            .read()
            .map(|cs| cs.get_height())
            .unwrap_or(0);
        let peer_count = self.network.peer_count().await;
        let is_syncing = self.network_proxy.is_syncing();

        NodeStatusInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            network: config.node.network_name.clone(),
            chain_id: config.node.chain_id.clone(),
            chain_height,
            mempool_size: self.mempool.size(),
            peer_count,
            is_syncing,
            is_testnet: config.testnet.enabled,
        }
    }

    /// Get node info
    pub fn get_info(&self) -> Result<NodeInfo, NodeError> {
        let config = self
            .config
            .read()
            .map_err(|_| NodeError::General("Config lock poisoned".to_string()))?;
        let chain_height = self
            .chain_state
            .read()
            .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?
            .get_height();
        let best_block_hash = self
            .chain_state
            .read()
            .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?
            .get_best_block_hash();
        let connections = self.network.peer_count_sync() as u32;
        let synced = !self.network_proxy.is_syncing();

        Ok(NodeInfo {
            node_id: self.peer_id.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: 1,
            network: config.node.network_name.clone(),
            height: chain_height,
            best_block_hash: hex::encode(best_block_hash),
            connections,
            synced,
            uptime: self.start_time.elapsed().as_secs(),
        })
    }

    /// Get system info
    pub fn get_system_info(&self) -> Result<SystemInfo, NodeError> {
        let sys = System::new_all();

        let load_avg = System::load_average();

        Ok(SystemInfo {
            os: System::long_os_version().unwrap_or_else(|| "Unknown".to_string()),
            arch: std::env::consts::ARCH.to_string(),
            cpu_count: sys.cpus().len() as u32,
            total_memory: sys.total_memory(),
            used_memory: sys.used_memory(),
            total_swap: sys.total_swap(),
            used_swap: sys.used_swap(),
            uptime: System::uptime(),
            load_average: LoadAverage {
                one: load_avg.one,
                five: load_avg.five,
                fifteen: load_avg.fifteen,
            },
        })
    }

    /// Get logs
    pub fn get_logs(
        &self,
        level: &str,
        component: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<LogEntry>, NodeError> {
        // Get logs from the logging system
        let logs = crate::logging::get_recent_logs(level, component, limit, offset);
        Ok(logs)
    }

    /// Get version info
    pub fn get_version(&self) -> Result<VersionInfo, NodeError> {
        Ok(VersionInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: 1,
            git_commit: env!("VERGEN_GIT_SHA").to_string(),
            build_date: env!("VERGEN_BUILD_TIMESTAMP").to_string(),
            rust_version: env!("VERGEN_RUSTC_SEMVER").to_string(),
        })
    }

    /// Get metrics
    pub fn get_metrics(&self, _period: u64) -> Result<NodeMetrics, NodeError> {
        use sysinfo::{Disks, System};
        let mut sys = System::new_all();
        sys.refresh_all();

        // Calculate CPU usage
        let cpu_usage = sys.global_cpu_info().cpu_usage() as f64;

        // Calculate memory usage
        let memory_usage = sys.used_memory();

        // Calculate disk usage (simplified - just get first disk)
        let disks = Disks::new_with_refreshed_list();
        let disk_usage = disks
            .list()
            .first()
            .map(|disk| disk.total_space() - disk.available_space())
            .unwrap_or(0);

        // Get mempool size in bytes
        let mempool_bytes = self.mempool.get_memory_usage();

        // Get sync progress
        let sync_progress = self.network_proxy.get_sync_progress();

        // Get network traffic
        let (bytes_sent, bytes_received) = {
            let stats = self.network.get_stats_sync();
            (stats.bytes_sent, stats.bytes_received)
        };

        Ok(NodeMetrics {
            uptime: self.start_time.elapsed().as_secs(),
            peer_count: self.network.peer_count_sync(),
            block_height: self
                .chain_state
                .read()
                .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?
                .get_height(),
            mempool_size: self.mempool.size(),
            mempool_bytes,
            sync_progress,
            network_bytes_sent: bytes_sent,
            network_bytes_received: bytes_received,
            cpu_usage,
            memory_usage,
            disk_usage,
        })
    }

    /// Get config
    pub fn get_config(&self) -> Result<serde_json::Value, NodeError> {
        let config = self
            .config
            .read()
            .map_err(|_| NodeError::General("Config lock poisoned".to_string()))?;
        serde_json::to_value(&*config).map_err(|e| NodeError::ConfigError(e.to_string()))
    }

    /// Update config
    pub fn update_config(
        &self,
        new_config: serde_json::Value,
    ) -> Result<serde_json::Value, NodeError> {
        crate::api_facade::update_running_config(&self.config, new_config)
    }

    /// Create backup (async, strictly confined to configured `backup.backup_dir` with 0o700 permissions)
    pub async fn create_backup(
        &self,
        destination: Option<&str>,
        include_wallet: bool,
        encrypt: bool,
    ) -> Result<crate::api::types::BackupInfo, NodeError> {
        crate::api_facade::create_backup(
            &self.db,
            &self.config,
            destination,
            include_wallet,
            encrypt,
        )
        .await
    }

    /// Get backup info
    pub fn get_backup_info(&self) -> Result<Vec<crate::api::types::BackupInfo>, NodeError> {
        let config = self
            .config
            .read()
            .map_err(|_| NodeError::General("Config lock poisoned".to_string()))?;
        crate::api_facade::enumerate_backups(&config.backup.backup_dir)
    }

    /// Restart node
    pub fn restart(&self) -> Result<(), NodeError> {
        // Signal restart to the main process
        std::process::Command::new(std::env::current_exe()?)
            .args(std::env::args().skip(1))
            .spawn()
            .map_err(NodeError::IoError)?;

        // Shutdown current instance
        self.shutdown()?;

        Ok(())
    }

    /// Shutdown node
    pub fn shutdown(&self) -> Result<(), NodeError> {
        tracing::info!("Initiating node shutdown...");

        // Stop all services
        tokio::runtime::Handle::current().block_on(async { self.stop().await })?;

        // Exit process
        std::process::exit(0);
    }

    /// Get debug info
    pub fn get_debug_info(&self) -> Result<crate::api::types::DebugInfo, NodeError> {
        // Get node info
        let node_info = self.get_info()?;

        // Get system info
        let system_info = self.get_system_info()?;

        // Get performance metrics
        let performance_metrics = self.get_performance_metrics();

        // Get network stats (placeholder for now)
        let network_stats = serde_json::json!({
            "connected_peers": 0,
            "inbound_connections": 0,
            "outbound_connections": 0,
            "bytes_sent": 0,
            "bytes_received": 0
        });

        // Get mempool stats
        let mempool_stats = serde_json::json!({
            "size": self.mempool.size(),
            "bytes": 0,
            "total_fee": 0
        });

        // Get blockchain stats
        let blockchain_stats = serde_json::json!({
            "height": self.chain_state.read()
                .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?
                .get_height(),
            "total_blocks": self.chain_state.read()
                .map_err(|_| NodeError::General("Chain state lock poisoned".to_string()))?
                .get_height(),
            "total_transactions": 0,
            "utxo_set_size": 0
        });

        // Get lightning stats
        let lightning_stats = if self.lightning_manager.is_some() {
            serde_json::json!({
                        "enabled": true,
                "channels": 0,
                "peers": 0,
                "balance_msat": 0
            })
        } else {
            serde_json::json!({
                "enabled": false
            })
        };

        Ok(crate::api::types::DebugInfo {
            node_info,
            system_info,
            performance_metrics,
            network_stats,
            mempool_stats,
            blockchain_stats,
            lightning_stats,
        })
    }

    /// Get performance metrics
    pub fn get_performance_metrics(&self) -> serde_json::Value {
        self.performance_monitor.get_report()
    }

    /// Get Lightning Network manager
    pub fn lightning(&self) -> Option<Arc<RwLock<LightningManager>>> {
        self.lightning_manager.as_ref().map(Arc::clone)
    }

    /// Process Lightning Network events
    async fn process_lightning_events(
        manager: Arc<RwLock<LightningManager>>,
        mut event_receiver: mpsc::UnboundedReceiver<LightningEvent>,
    ) {
        while let Some(event) = event_receiver.recv().await {
            match event {
                LightningEvent::ChannelOpened(channel_id) => {
                    info!("Lightning channel opened: {}", channel_id.to_hex());
                }
                LightningEvent::ChannelClosed(channel_id) => {
                    info!("Lightning channel closed: {}", channel_id.to_hex());
                }
                LightningEvent::PaymentReceived(payment_hash, amount_mnova) => {
                    info!(
                        "Lightning payment received: {} ({} mnova)",
                        payment_hash.to_hex(),
                        amount_mnova
                    );
                }
                LightningEvent::PaymentSent(payment_hash, amount_mnova) => {
                    info!(
                        "Lightning payment sent: {} ({} mnova)",
                        payment_hash.to_hex(),
                        amount_mnova
                    );
                }
                LightningEvent::InvoiceCreated(payment_hash) => {
                    debug!("Lightning invoice created: {}", payment_hash.to_hex());
                }
                LightningEvent::PeerConnected(peer_id) => {
                    info!("Lightning peer connected: {}", peer_id);
                }
                LightningEvent::PeerDisconnected(peer_id) => {
                    info!("Lightning peer disconnected: {}", peer_id);
                }
            }
        }
    }
}

#[cfg(test)]
mod p0_ibd_tests {
    use super::*;
    use supernova_core::consensus::difficulty_retarget::RetargetParams;
    use supernova_core::types::block::BlockHeader;
    use supernova_core::types::transaction::{Transaction, TransactionInput, TransactionOutput};
    use tempfile::tempdir;

    /// Node A holds 150 regtest blocks (several sync batches), node B only the genesis block.
    /// B has to get to A's tip through `GetStatus -> Status -> GetHeaders -> Headers ->
    /// GetBlocksByHash -> Blocks`.
    #[tokio::test]
    async fn test_continuous_multi_batch_ibd_from_genesis_to_150() {
        sync_to_150(0).await;
    }

    /// Most work wins, however far back the chains split. After a long partition, or when a
    /// new node was first given a private chain, B must still give up its own blocks.
    #[tokio::test]
    async fn node_switches_from_its_own_long_chain_to_the_one_with_more_work() {
        sync_to_150(110).await;
    }

    /// `own`: blocks that B has built on the genesis block by itself.
    async fn sync_to_150(own: u64) {
        let dir_a = tempdir().unwrap();
        let dir_b = tempdir().unwrap();
        let db_a = Arc::new(BlockchainDB::new(dir_a.path()).unwrap());
        let db_b = Arc::new(BlockchainDB::new(dir_b.path()).unwrap());

        let chain_a = Arc::new(RwLock::new(
            ChainState::with_params(Arc::clone(&db_a), ChainParams::regtest()).unwrap(),
        ));
        let chain_b = Arc::new(RwLock::new(
            ChainState::with_params(Arc::clone(&db_b), ChainParams::regtest()).unwrap(),
        ));

        let base_bits = RetargetParams::regtest().pow_limit_bits;
        let base_ts = 1_750_000_000u64;
        let mine = |height: u64, prev: [u8; 32], ts: u64, bits: u32| -> Block {
            let cb_script = if height > 0 {
                supernova_core::types::coinbase::encode_height(height)
            } else {
                height.to_le_bytes().to_vec()
            };
            let cb_reward = if height == 0 {
                supernova_core::types::block_subsidy(1)
            } else {
                supernova_core::types::block_subsidy(height)
            };
            let cb = Transaction::new(
                2,
                vec![TransactionInput::new_coinbase(cb_script)],
                vec![TransactionOutput::new(cb_reward, vec![0x11; 34])],
                0,
            );
            let mut b = Block::new(BlockHeader::new(1, prev, [0u8; 32], ts, bits, 0), vec![cb]);
            b.set_height(height);
            b.header.merkle_root = b.calculate_merkle_root();
            for nonce in 0u32..=u32::MAX {
                b.header.nonce = nonce;
                if b.header.meets_target() {
                    return b;
                }
            }
            panic!("failed to mine regtest block");
        };

        let genesis = mine(0, [0u8; 32], base_ts, base_bits);
        chain_a.write().unwrap().initialize_with_genesis(genesis.clone()).unwrap();
        chain_b.write().unwrap().initialize_with_genesis(genesis.clone()).unwrap();

        let mut prev = genesis.hash();
        for h in 1..=150u64 {
            let bits = chain_a.read().unwrap().get_difficulty_target();
            let blk = mine(h, prev, base_ts + h * 30, bits);
            prev = blk.hash();
            assert!(chain_a.write().unwrap().add_block_checked(&blk).await.unwrap());
        }
        let mut prev = genesis.hash();
        for h in 1..=own {
            let bits = chain_b.read().unwrap().get_difficulty_target();
            let blk = mine(h, prev, base_ts + h * 30 + 1, bits);
            prev = blk.hash();
            assert!(chain_b.write().unwrap().add_block_checked(&blk).await.unwrap());
        }
        let status_b = Arc::new(SyncStatus::default());
        let target_tip = chain_a.read().unwrap().get_best_block_hash();
        assert_eq!(chain_a.read().unwrap().get_height(), 150);
        assert_eq!(chain_b.read().unwrap().get_height(), own);

        let peer_a = PeerId::random();
        let peer_b = PeerId::random();

        let (ev_a_tx, ev_a_rx) = mpsc::channel(256);
        let (cmd_a_tx, mut cmd_a_rx) = mpsc::channel(256);
        let (ev_b_tx, ev_b_rx) = mpsc::channel(256);
        let (cmd_b_tx, mut cmd_b_rx) = mpsc::channel(256);

        let mempool_a = Arc::new(TransactionPool::new(crate::mempool::MempoolConfig::default()));
        let mempool_b = Arc::new(TransactionPool::new(crate::mempool::MempoolConfig::default()));

        let task_a = tokio::spawn(Node::process_network_events(
            ev_a_rx,
            mempool_a,
            Arc::clone(&chain_a),
            cmd_a_tx,
            None,
            Arc::default(),
        ));
        let task_b = tokio::spawn(Node::process_network_events(
            ev_b_rx,
            mempool_b,
            Arc::clone(&chain_b),
            cmd_b_tx,
            None,
            Arc::clone(&status_b),
        ));

        // Helper converting a node's outbound NetworkCommand into the peer's inbound NetworkEvent
        async fn deliver(
            from: PeerId,
            cmd: crate::network::NetworkCommand,
            dst: &mpsc::Sender<crate::network::NetworkEvent>,
        ) {
            use crate::network::protocol::Message;
            use crate::network::{NetworkCommand, NetworkEvent};
            match cmd {
                NetworkCommand::AnnounceStatus {
                    version,
                    height,
                    best_hash,
                    total_difficulty,
                } => {
                    let _ = dst
                        .send(NetworkEvent::PeerStatus {
                            peer_id: from,
                            version,
                            height,
                            best_hash,
                            total_difficulty,
                        })
                        .await;
                }
                NetworkCommand::RequestHeaders {
                    start_height,
                    end_height,
                    ..
                } => {
                    let _ = dst
                        .send(NetworkEvent::MessageReceived {
                            peer_id: from,
                            message: Message::GetHeaders {
                                start_height,
                                end_height,
                            },
                        })
                        .await;
                }
                NetworkCommand::RequestBlocks { block_hashes, .. } => {
                    let _ = dst
                        .send(NetworkEvent::MessageReceived {
                            peer_id: from,
                            message: Message::GetBlocksByHash { block_hashes },
                        })
                        .await;
                }
                NetworkCommand::RequestBlocksByHeight {
                    start_height,
                    end_height,
                    ..
                } => {
                    let _ = dst
                        .send(NetworkEvent::MessageReceived {
                            peer_id: from,
                            message: Message::GetBlocksByHeight {
                                start_height,
                                end_height,
                            },
                        })
                        .await;
                }
                NetworkCommand::SendToPeer { message, .. } => match message {
                    Message::Status {
                        version,
                        height,
                        best_hash,
                        total_difficulty,
                        ..
                    } => {
                        let _ = dst
                            .send(NetworkEvent::PeerStatus {
                                peer_id: from,
                                version,
                                height,
                                best_hash,
                                total_difficulty,
                            })
                            .await;
                    }
                    Message::Headers {
                        headers,
                        total_difficulty,
                    } => {
                        let decoded = headers
                            .into_iter()
                            .filter_map(|raw| bincode::deserialize(&raw).ok())
                            .collect();
                        let _ = dst
                            .send(NetworkEvent::BlockHeaders {
                                headers: decoded,
                                total_difficulty,
                                from_peer: Some(from),
                            })
                            .await;
                    }
                    Message::Blocks { blocks } => {
                        let decoded = blocks
                            .into_iter()
                            .filter_map(|raw| bincode::deserialize(&raw).ok())
                            .collect();
                        let _ = dst
                            .send(NetworkEvent::BlocksReceived {
                                blocks: decoded,
                                total_difficulty: 0,
                                from_peer: Some(from),
                            })
                            .await;
                    }
                    other => {
                        let _ = dst
                            .send(NetworkEvent::MessageReceived {
                                peer_id: from,
                                message: other,
                            })
                            .await;
                    }
                },
                _ => {}
            }
        }

        // Trigger Node B connecting to Node A
        ev_b_tx
            .send(crate::network::NetworkEvent::NewPeer(peer_a))
            .await
            .unwrap();

        // Pump bidirectional network commands until Node B reaches height 150
        let mut most_behind = 0.0f64;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while chain_b.read().unwrap().get_height() < 150 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "IBD timed out at height {}",
                chain_b.read().unwrap().get_height()
            );
            most_behind = most_behind.max(1.0 - status_b.progress());
            tokio::select! {
                Some(cmd) = cmd_a_rx.recv() => deliver(peer_a, cmd, &ev_b_tx).await,
                Some(cmd) = cmd_b_rx.recv() => deliver(peer_b, cmd, &ev_a_tx).await,
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
            }
        }

        assert_eq!(chain_b.read().unwrap().get_height(), 150);
        assert_eq!(chain_b.read().unwrap().get_best_block_hash(), target_tip);

        assert!(most_behind > 0.2, "sync was not reported: {most_behind}");

        drop(ev_a_tx);
        drop(ev_b_tx);
        let _ = task_a.await;
        let _ = task_b.await;
    }
}

/// Mempool / template / chain-tip interaction regressions, driven through the real
/// P2P event loop so they cover exactly what a remote peer can reach.
#[cfg(test)]
pub(crate) mod mempool_chain_regressions {
    use super::*;
    use crate::mining::template::BlockTemplate;
    use crate::network::{NetworkCommand, NetworkEvent};
    use supernova_core::consensus::difficulty_retarget::RetargetParams;
    use supernova_core::crypto::quantum::{QuantumKeyPair, QuantumParameters, QuantumScheme};
    use supernova_core::types::block::BlockHeader;
    use supernova_core::types::weight::MAX_BLOCK_WEIGHT;
    use supernova_core::types::transaction::{
        SignatureSchemeType, TransactionInput, TransactionOutput, TransactionSignatureData,
    };
    use supernova_core::types::witness_program::OutputDescriptor;
    use tempfile::TempDir;

    pub(crate) const FUNDING: u64 = 100_000_000;

    pub(crate) struct Harness {
        pub db: Arc<BlockchainDB>,
        pub chain: Arc<RwLock<ChainState>>,
        pub mempool: Arc<TransactionPool>,
        owner: QuantumKeyPair,
        pub genesis: Block,
        _dir: TempDir,
    }

    fn funding_output(owner: &QuantumKeyPair) -> TransactionOutput {
        let script = OutputDescriptor::p2pq_mldsa65(&owner.public_key).unwrap().to_script_pubkey();
        TransactionOutput::new(FUNDING, script)
    }

    impl Harness {
        /// Regtest chain at genesis with `n` confirmed UTXOs (`[i + 1; 32]:0`) owned by `owner`.
        pub(crate) fn new(n: u8) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(BlockchainDB::new(dir.path()).unwrap());
            let mut chain =
                ChainState::with_params(Arc::clone(&db), ChainParams::regtest()).unwrap();
            let genesis = mine([0u8; 32], 0, 1_750_000_000, 0, vec![]);
            chain.initialize_with_genesis(genesis.clone()).unwrap();
            let owner = QuantumKeyPair::generate(QuantumParameters {
                scheme: QuantumScheme::Dilithium,
                security_level: 3,
            })
            .unwrap();
            for i in 0..n {
                let out = funding_output(&owner);
                db.store_utxo(&[i + 1; 32], 0, &bincode::serialize(&out).unwrap()).unwrap();
            }
            Self {
                db,
                chain: Arc::new(RwLock::new(chain)),
                mempool: Arc::new(TransactionPool::new(crate::mempool::MempoolConfig::default())),
                owner,
                genesis,
                _dir: dir,
            }
        }

        pub(crate) fn spend(&self, utxos: &[u8], outputs: Vec<TransactionOutput>) -> Transaction {
            let inputs = utxos
                .iter()
                .map(|u| TransactionInput::new([*u; 32], 0, vec![], u32::MAX))
                .collect();
            let mut tx = Transaction::new(2, inputs, outputs, 0);
            let spent = vec![funding_output(&self.owner); utxos.len()];
            let sighash = tx.signature_hash(NetworkProfile::Regtest, &spent).unwrap();
            tx.set_signature_data(TransactionSignatureData {
                scheme: SignatureSchemeType::Dilithium,
                security_level: self.owner.parameters.security_level,
                data: self.owner.sign(&sighash).unwrap(),
                public_key: self.owner.public_key.clone(),
            });
            tx
        }

        /// Feed events through the production event loop and wait until it drains.
        async fn deliver(&self, events: Vec<NetworkEvent>) {
            let (event_tx, event_rx) = mpsc::channel(64);
            let (command_tx, mut command_rx) = mpsc::channel(256);
            let drain = tokio::spawn(async move { while command_rx.recv().await.is_some() {} });
            for event in events {
                event_tx.send(event).await.unwrap();
            }
            drop(event_tx);
            Node::process_network_events(
                event_rx,
                Arc::clone(&self.mempool),
                Arc::clone(&self.chain),
                command_tx,
                None,
                Arc::default(),
            )
            .await;
            drain.await.unwrap();
        }

        /// Like `deliver`, but returns the commands the node issued.
        async fn commands_for(&self, events: Vec<NetworkEvent>) -> Vec<NetworkCommand> {
            let (event_tx, event_rx) = mpsc::channel(events.len().max(1));
            let (command_tx, mut command_rx) = mpsc::channel(1024);
            for event in events {
                event_tx.send(event).await.unwrap();
            }
            drop(event_tx);
            Node::process_network_events(
                event_rx,
                Arc::clone(&self.mempool),
                Arc::clone(&self.chain),
                command_tx,
                None,
                Arc::default(),
            )
            .await;
            let mut out = Vec::new();
            while let Ok(cmd) = command_rx.try_recv() {
                out.push(cmd);
            }
            out
        }

        fn has(&self, tx: &Transaction) -> bool {
            self.mempool.get_transaction(&tx.hash()).is_some()
        }
    }

    fn pay(amount: u64) -> TransactionOutput {
        TransactionOutput::new(amount, vec![0xab; 34])
    }

    pub(crate) fn mine(prev: [u8; 32], height: u64, timestamp: u64, tag: u64, txs: Vec<Transaction>) -> Block {
        let bits = RetargetParams::regtest().pow_limit_bits;
        let mut cb_script = supernova_core::types::coinbase::encode_height(height);
        cb_script.extend_from_slice(&tag.to_le_bytes());
        let mut input = TransactionInput::new_coinbase(cb_script);
        let cb_reward = if height == 0 {
            supernova_core::types::block_subsidy(1)
        } else {
            supernova_core::types::block_subsidy(height)
        };
        let mut outputs = vec![TransactionOutput::new(cb_reward, vec![0x11; 34])];
        if !txs.is_empty() {
            input.set_witness(vec![vec![0u8; 32]]);
            let bare = Transaction::new(2, vec![input.clone()], outputs.clone(), 0);
            let mut all = vec![bare];
            all.extend(txs.clone());
            let draft = Block::new(BlockHeader::new(2, prev, [0; 32], timestamp, bits, 0), all);
            outputs.push(TransactionOutput::new(0, draft.witness_commitment_script(&[0u8; 32])));
        }
        let mut all = vec![Transaction::new(2, vec![input], outputs, 0)];
        all.extend(txs);
        let mut block = Block::new(BlockHeader::new(2, prev, [0; 32], timestamp, bits, 0), all);
        block.set_height(height);
        block.header.merkle_root = block.calculate_merkle_root();
        while !block.header.meets_target() {
            block.header.nonce += 1;
        }
        block
    }

    fn tx_event(tx: &Transaction) -> NetworkEvent {
        NetworkEvent::NewTransaction {
            transaction: tx.clone(),
            fee_rate: 0,
            from_peer: Some(PeerId::random()),
            receipt: None,
        }
    }

    fn block_event(block: &Block) -> NetworkEvent {
        NetworkEvent::NewBlock {
            block: block.clone(),
            height: block.height(),
            total_difficulty: 0,
            from_peer: Some(PeerId::random()),
        }
    }

    /// Relays `build`'s transaction next to an honest one, and requires that the node still
    /// mines a block that its own chain accepts, with the honest transaction in it.
    async fn assert_cannot_poison_templates(build: impl Fn(&Harness) -> Transaction) {
        let h = Harness::new(2);
        let poison = build(&h);
        let honest = h.spend(&[2], vec![pay(FUNDING - 1_000_000)]);
        h.deliver(vec![tx_event(&poison), tx_event(&honest)]).await;
        assert!(h.has(&honest), "honest transaction must be relayed");
        // Template construction must be safe even if a bad entry is already pooled.
        let _ = h.mempool.add_transaction(poison.clone(), 50_000);

        let template = template(&h);
        let mut nonce = 0;
        let block = loop {
            let candidate = template.to_block(nonce);
            if candidate.header.meets_target() {
                break candidate;
            }
            nonce += 1;
        };
        assert!(
            block.transactions().iter().any(|tx| tx.hash() == honest.hash()),
            "honest transaction must still be mined"
        );
        let accepted = h.chain.write().unwrap().add_block_checked(&block).await;
        assert!(
            block.validate() && matches!(accepted, Ok(true)),
            "our own chain rejected the block our template produced: {accepted:?}"
        );
    }

    /// If a sync request could not even be sent, the next peer must get its turn without
    /// waiting for the timeout.
    #[tokio::test(flavor = "multi_thread")]
    async fn unsent_sync_request_frees_the_way_for_the_next_peer() {
        let (first, second) = (PeerId::random(), PeerId::random());
        let status = |peer_id| NetworkEvent::PeerStatus {
            peer_id,
            version: 1,
            height: 50,
            best_hash: [0; 32],
            total_difficulty: 1,
        };
        let failed = NetworkEvent::DirectedSendFailed {
            peer_id: first,
            error: "not connected".to_string(),
        };
        let asked: Vec<PeerId> = Harness::new(0)
            .commands_for(vec![status(first), failed, status(second)])
            .await
            .into_iter()
            .filter_map(|cmd| match cmd {
                NetworkCommand::RequestHeaders { preferred_peer, .. } => preferred_peer,
                _ => None,
            })
            .collect();
        assert_eq!(asked, [first, second]);
    }

    /// Transactions that consensus rejects must never reach a block
    /// template. Otherwise one relayed transaction makes every template built by
    /// every miner unmineable until it expires (72h).
    #[tokio::test(flavor = "multi_thread")]
    async fn relayed_transaction_cannot_poison_block_templates() {
        // Same outpoint listed twice: the input sum is double-counted.
        assert_cannot_poison_templates(|h| h.spend(&[1, 1], vec![pay(FUNDING)])).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn oversized_op_return_cannot_poison_block_templates() {
        // Zero-value OP_RETURN above the 83-byte consensus limit.
        assert_cannot_poison_templates(|h| {
            let mut script = vec![0x6a];
            script.extend_from_slice(&[0u8; 120]);
            h.spend(&[1], vec![pay(FUNDING / 2), TransactionOutput::new(0, script)])
        })
        .await;
    }

    fn template(h: &Harness) -> BlockTemplate {
        let address = wallet::quantum_wallet::Address::from_public_key(&h.owner.public_key).unwrap();
        BlockTemplate::generate(Arc::clone(&h.chain), Arc::clone(&h.mempool), &address, &address)
            .unwrap()
    }

    /// Transactions that can no longer be mined must not use up the block's weight budget.
    #[test]
    fn unminable_transactions_do_not_crowd_out_the_template() {
        let h = Harness::new(1);
        // Transactions whose inputs do not exist fill the block until not even the smallest
        // payment fits.
        let weight = |outputs| h.spend(&[99], vec![pay(10_000); outputs]).weight().value() as usize;
        let per_output = weight(2) - weight(1);
        let mut room = MAX_BLOCK_WEIGHT as usize - 4_000; // the builder reserves 4,000 for the coinbase
        let mut input = 100;
        while room >= weight(1) {
            let outputs = (1 + (room - weight(1)) / per_output).min(18_000);
            let stale = h.spend(&[input], vec![pay(10_000); outputs]);
            room -= stale.weight().value() as usize;
            h.mempool.add_transaction(stale, 50_000).unwrap();
            input += 1;
        }
        let honest = h.spend(&[1], vec![pay(FUNDING - 1_000_000)]);
        h.mempool.add_transaction(honest.clone(), 100).unwrap();
        let mined: Vec<_> = template(&h).transactions.iter().map(|tx| tx.hash()).collect();
        assert!(mined.contains(&honest.hash()), "the only minable transaction was left out");
    }

    /// Every block must commit to the coinbase witness, or a relayer can pad it with junk.
    #[test]
    fn empty_template_commits_to_the_coinbase_witness() {
        let h = Harness::new(0);
        let mut block = template(&h).to_block(0);
        assert!(block.verify_witness_commitment());
        let mut coinbase = block.transactions()[0].clone();
        for input in coinbase.inputs_mut() {
            input.set_witness(vec![vec![0u8; 32], vec![7u8; 1_000]]);
        }
        block = Block::new(block.header.clone(), vec![coinbase]);
        assert!(block.verify_merkle_root(), "padding does not change the block hash");
        assert!(!block.verify_witness_commitment(), "padded coinbase must be refused");
    }

    /// Templates must satisfy median-time-past and the retarget-boundary time rule even
    /// when the parent is dated ahead of the local clock.
    #[tokio::test]
    async fn template_time_satisfies_consensus() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        // Not the regtest floor, so the strict mainnet/testnet time rules apply.
        let params = RetargetParams { target_block_time: 30, interval: 2, pow_limit_bits: 0x207f_fffe, lwma_window: 0 };
        let at = |prev, height, time| {
            let mut block = mine(prev, height, time, height, vec![]);
            block.header = BlockHeader::new_with_height(
                2, prev, block.header.merkle_root, time, params.pow_limit_bits, 0, height,
            );
            while !block.header.meets_target() {
                block.header.nonce += 1;
            }
            block
        };
        // (genesis time, block 1 time): boundary rule at height 2, then median-time-past.
        for (genesis_time, tip_time) in [(now - 1_000, now + 7_000), (now + 100, now + 101)] {
            let mut h = Harness::new(0);
            let dir = tempfile::tempdir().unwrap();
            h.db = Arc::new(BlockchainDB::new(dir.path()).unwrap());
            let mut chain = ChainState::with_params(
                Arc::clone(&h.db),
                ChainParams { retarget: params, ..ChainParams::regtest() },
            )
            .unwrap();
            let genesis = at([0; 32], 0, genesis_time);
            chain.initialize_with_genesis(genesis.clone()).unwrap();
            assert!(chain.process_block(at(genesis.hash(), 1, tip_time)).await.unwrap());
            h.chain = Arc::new(RwLock::new(chain));

            let template = template(&h);
            assert!(
                template.timestamp > genesis_time.max(tip_time.min(now + 200))
                    && template.timestamp >= tip_time - 600,
                "template time {} breaks a consensus rule (parent {tip_time}, now {now})",
                template.timestamp
            );
        }
    }

    /// When a block confirms one spend of an outpoint, every other
    /// pooled spend of it is dead and must leave the mempool, or conflicting
    /// high-fee transactions fill it for 72h at no cost.
    #[tokio::test(flavor = "multi_thread")]
    async fn confirmed_block_evicts_conflicting_mempool_transactions() {
        let h = Harness::new(2);
        let pooled = h.spend(&[1], vec![pay(FUNDING / 2)]);
        let unrelated = h.spend(&[2], vec![pay(FUNDING / 2)]);
        let confirmed = h.spend(&[1], vec![pay(FUNDING - 1_000_000)]);
        h.deliver(vec![tx_event(&pooled), tx_event(&unrelated)]).await;
        assert!(h.has(&pooled) && h.has(&unrelated));

        let block = mine(h.genesis.hash(), 1, 1_750_000_030, 1, vec![confirmed]);
        h.deliver(vec![block_event(&block)]).await;
        assert_eq!(h.chain.read().unwrap().get_height(), 1);
        assert!(!h.has(&pooled), "conflicting spend survived confirmation");
        assert!(h.has(&unrelated), "unrelated transaction must be kept");
    }

    /// A reorg must return disconnected transactions to the mempool
    /// and evict those confirmed in ANY newly connected block, not only the tip.
    #[tokio::test(flavor = "multi_thread")]
    async fn reorg_restores_and_evicts_mempool_transactions() {
        let h = Harness::new(2);
        let in_a1 = h.spend(&[1], vec![pay(FUNDING - 1_000_000)]);
        let in_b1 = h.spend(&[2], vec![pay(FUNDING - 1_000_000)]);
        h.deliver(vec![tx_event(&in_a1), tx_event(&in_b1)]).await;

        let g = h.genesis.hash();
        let a1 = mine(g, 1, 1_750_000_030, 1, vec![in_a1.clone()]);
        h.deliver(vec![block_event(&a1)]).await;
        assert!(!h.has(&in_a1) && h.has(&in_b1));

        let b1 = mine(g, 1, 1_750_000_031, 2, vec![in_b1.clone()]);
        let b2 = mine(b1.hash(), 2, 1_750_000_060, 3, vec![]);
        h.deliver(vec![block_event(&b1), block_event(&b2)]).await;
        assert_eq!(h.chain.read().unwrap().get_best_block_hash(), b2.hash());
        assert!(h.has(&in_a1), "transaction from the disconnected block was lost");
        assert!(!h.has(&in_b1), "transaction confirmed below the new tip stayed pooled");
    }

    /// Status is broadcast to every peer, so one per connection would let anyone who
    /// reconnects in a loop make this node flood, and be banned by, its own peers.
    #[tokio::test]
    async fn connection_churn_does_not_flood_status() {
        let h = Harness::new(0);
        let events = (0..30).map(|_| NetworkEvent::NewPeer(PeerId::random())).collect();
        let announced = h
            .commands_for(events)
            .await
            .iter()
            .filter(|c| matches!(c, NetworkCommand::AnnounceStatus { .. }))
            .count();
        assert!(announced <= 2, "{announced} Status broadcasts for 30 connections");
    }

    /// Missing one block must not leave the node stuck: a block with an unknown parent
    /// means its sender has history we lack.
    #[tokio::test]
    async fn orphan_block_starts_a_sync_with_its_sender() {
        let h = Harness::new(0);
        let peer = PeerId::random();
        let missing = mine(h.genesis.hash(), 1, 1_750_000_030, 0, vec![]);
        let orphan = mine(missing.hash(), 2, 1_750_000_060, 0, vec![]);
        let commands = h
            .commands_for(vec![NetworkEvent::NewBlock {
                block: orphan,
                height: 2,
                total_difficulty: 1,
                from_peer: Some(peer),
            }])
            .await;
        assert!(
            commands.iter().any(|c| matches!(
                c,
                NetworkCommand::SendToPeer { peer_id, .. } if *peer_id == peer
            ) || matches!(
                c,
                NetworkCommand::RequestHeaders { preferred_peer: Some(p), .. }
                | NetworkCommand::RequestBlocksByHeight { preferred_peer: Some(p), .. } if *p == peer
            )),
            "no sync request after an orphan block: {commands:?}"
        );
    }

    /// Double spends cost their author nothing. The peer they come through needs its
    /// allowance for the payments of others.
    #[tokio::test(flavor = "multi_thread")]
    async fn relayed_double_spends_do_not_use_up_the_relays_allowance() {
        let h = Harness::new(2);
        let relay = PeerId::random();
        let from_relay = |tx: &Transaction| {
            let mut event = tx_event(tx);
            if let NetworkEvent::NewTransaction { from_peer, .. } = &mut event {
                *from_peer = Some(relay);
            }
            event
        };
        let mut events: Vec<_> = (0..150)
            .map(|n| from_relay(&h.spend(&[1], vec![pay(FUNDING - 1_000_000 - n)])))
            .collect();
        let honest = h.spend(&[2], vec![pay(FUNDING - 1_000_000)]);
        events.push(from_relay(&honest));
        for batch in events.chunks(50) {
            h.deliver(batch.to_vec()).await;
        }
        assert!(h.has(&honest), "the honest payment was refused");
    }

    /// The network and this loop wait for each other's queues.
    #[tokio::test(flavor = "multi_thread")]
    async fn full_queues_do_not_stop_the_network() {
        let h = Harness::new(0);
        let (event_tx, event_rx) = mpsc::channel(2);
        let (command_tx, mut command_rx) = mpsc::channel(1);
        // Somebody else, such as the wallet, has filled the command queue.
        command_tx.send(NetworkCommand::Start).await.unwrap();
        // Like the network loop: reads commands only when all its events are delivered.
        let network = tokio::spawn(async move {
            for _ in 0..50 {
                let event = NetworkEvent::MessageReceived {
                    peer_id: PeerId::random(),
                    message: crate::network::protocol::Message::GetStatus,
                };
                event_tx.send(event).await.unwrap();
            }
            drop(event_tx);
            let mut commands = 0;
            while command_rx.recv().await.is_some() {
                commands += 1;
            }
            commands
        });
        let node = Node::process_network_events(
            event_rx,
            Arc::clone(&h.mempool),
            Arc::clone(&h.chain),
            command_tx,
            None,
            Arc::default(),
        );
        let limit = std::time::Duration::from_secs(20);
        assert!(tokio::time::timeout(limit, node).await.is_ok(), "both wait for ever");
        assert!(network.await.unwrap() >= 51);
    }

    /// Requests are answered only as long as the peer reads the answers.
    #[tokio::test]
    async fn block_answers_wait_for_the_peer_to_confirm_the_last_ones() {
        use crate::network::protocol::Message;
        let h = Harness::new(0);
        let peer_id = PeerId::random();
        let ask = NetworkEvent::MessageReceived {
            peer_id,
            message: Message::GetBlocksByHash { block_hashes: vec![h.genesis.hash()] },
        };
        let commands = h.commands_for(vec![ask]).await;
        let sent: Vec<_> = commands
            .iter()
            .filter_map(|c| match c {
                NetworkCommand::SendToPeer { message, .. } => Some(message),
                _ => None,
            })
            .collect();
        assert!(
            matches!(sent[..], [Message::Blocks { .. }, Message::Ping(_)]),
            "{commands:?}"
        );
        let ping = NetworkEvent::MessageReceived { peer_id, message: Message::Ping(7) };
        assert!(h.commands_for(vec![ping]).await.iter().any(|c| matches!(
            c,
            NetworkCommand::SendToPeer { message: Message::Pong(7), .. }
        )));
    }
}
