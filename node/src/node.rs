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
use std::time::Instant;
use sysinfo::System;
use thiserror::Error;
use tokio::sync::mpsc;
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

        // Select network-appropriate consensus retarget parameters (never hardcode testnet!)
        let retarget_params = match config.node.chain_id.as_str() {
            "mainnet" | "supernova-mainnet" => {
                supernova_core::consensus::difficulty_retarget::RetargetParams::mainnet()
            }
            "regtest" | "supernova-regtest" | "devnet" | "supernova-devnet" => {
                supernova_core::consensus::difficulty_retarget::RetargetParams::regtest()
            }
            _ => supernova_core::consensus::difficulty_retarget::RetargetParams::testnet(),
        };

        // Initialize chain state
        let chain_state = Arc::new(RwLock::new(ChainState::with_params(
            Arc::clone(&db),
            retarget_params,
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
        
        info!("Peer identity loaded successfully");
        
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
        
        // Wire configured mDNS preference and built-in Mainnet DNS seed fallback
        network.set_enable_mdns(config.network.enable_mdns);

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

            // Create Lightning wallet
            let lightning_wallet = LightningWallet::new(
                {
                    // Generate a deterministic seed from the peer ID
                    let mut seed = vec![0u8; 32];
                    let peer_id_bytes = peer_id.to_bytes();
                    for (i, &byte) in peer_id_bytes.iter().enumerate() {
                        if i < 32 {
                            seed[i] = byte;
                        }
                    }
                    seed
                },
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
        tokio::spawn(async move {
            Self::process_network_events(
                event_rx,
                mempool_clone,
                chain_state_clone,
                sync_command_tx,
                wallet_manager_clone,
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

        tracing::info!("Node started successfully");
        Ok(())
    }

    /// Stop the node
    pub async fn stop(&self) -> Result<(), NodeError> {
        tracing::info!("Stopping Supernova node...");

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

    /// Process network events (transactions, blocks, peer status, and IBD sync)
    async fn process_network_events(
        mut event_rx: mpsc::Receiver<crate::network::NetworkEvent>,
        mempool: Arc<TransactionPool>,
        chain_state: Arc<RwLock<ChainState>>,
        command_tx: mpsc::Sender<crate::network::NetworkCommand>,
        wallet_manager: Option<Arc<RwLock<crate::wallet_manager::WalletManager>>>,
    ) {
        tracing::info!("Network event processing task started");
        
        // Track peer heights and in-flight IBD sync state for continuous multi-batch sync.
        let mut peer_heights: std::collections::HashMap<PeerId, u64> =
            std::collections::HashMap::new();
        let mut in_flight_sync: Option<(PeerId, Instant)> = None;
        const SYNC_BATCH_BLOCKS: u64 = 128;
        const SYNC_MAX_HEADERS_SERVED: u64 = 256;
        const SYNC_MAX_BLOCKS_SERVED: usize = 128;
        const SYNC_MAX_RESPONSE_BYTES: usize = 12 * 1024 * 1024; // 12 MiB (< 16 MiB gossip cap)
        const SYNC_IN_FLIGHT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
        let mut sync_retry_ticker = tokio::time::interval(std::time::Duration::from_secs(5));
        sync_retry_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut mempool_expiry_ticker = tokio::time::interval(std::time::Duration::from_secs(60));
        mempool_expiry_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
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
                    continue;
                }
                _ = sync_retry_ticker.tick() => {
                    let timed_out_peer = match in_flight_sync {
                        Some((p, started)) if started.elapsed() >= SYNC_IN_FLIGHT_TIMEOUT => {
                            in_flight_sync = None;
                            Some(p)
                        }
                        Some(_) => continue,
                        None => None,
                    };
                    let our_height = match chain_state.read() {
                        Ok(chain) => chain.get_height(),
                        Err(_) => continue,
                    };
                    let ahead_peers: Vec<(PeerId, u64)> = peer_heights
                        .iter()
                        .filter(|(_, h)| **h > our_height)
                        .map(|(p, h)| (*p, *h))
                        .collect();
                    if ahead_peers.is_empty() {
                        continue;
                    }
                    // Prefer a different ahead peer after a timeout so we route around
                    // stalled/rate-limited peers and bypass gossipsub's duplicate cache.
                    let chosen = ahead_peers
                        .iter()
                        .filter(|(p, _)| Some(*p) != timed_out_peer)
                        .max_by_key(|(_, h)| *h)
                        .copied()
                        .or_else(|| ahead_peers.iter().max_by_key(|(_, h)| *h).copied());
                    if let Some((target_peer, target_height)) = chosen {
                        let start_height = our_height.saturating_add(1);
                        let end_height = our_height
                            .saturating_add(SYNC_BATCH_BLOCKS)
                            .min(target_height);
                        in_flight_sync = Some((target_peer, Instant::now()));
                        if Some(target_peer) == timed_out_peer {
                            tracing::warn!(
                                "IBD: Retry timeout on {} (local={}, target={}); requesting blocks {}..={} directly",
                                target_peer,
                                our_height,
                                target_height,
                                start_height,
                                end_height
                            );
                            let _ = command_tx
                                .send(crate::network::NetworkCommand::RequestBlocksByHeight {
                                    start_height,
                                    end_height,
                                    preferred_peer: Some(target_peer),
                                })
                                .await;
                        } else {
                            tracing::info!(
                                "IBD: Periodic sync dispatch to {} (local={}, target={}): headers {}..={}",
                                target_peer,
                                our_height,
                                target_height,
                                start_height,
                                end_height
                            );
                            let _ = command_tx
                                .send(crate::network::NetworkCommand::RequestHeaders {
                                    start_height,
                                    end_height,
                                    preferred_peer: Some(target_peer),
                                })
                                .await;
                        }
                    }
                    continue;
                }
            };
            match event {
                crate::network::NetworkEvent::NewTransaction { transaction, fee_rate: _claimed_fee_rate, from_peer } => {
                    let tx_hash = transaction.hash();
                    tracing::debug!("Processing received transaction {} from peer {:?}", 
                        hex::encode(&tx_hash[..8]), from_peer);
                    
                    // Check if already in mempool
                    if mempool.get_transaction(&tx_hash).is_some() {
                        tracing::trace!("Transaction already in mempool, ignoring");
                        continue;
                    }
                    
                    // Verify the transaction is authorized against the current
                    // UTXO set and compute its true UTXO-backed fee rate before
                    // relaying it into the mempool (fail-closed on lock poison or missing UTXOs).
                    let computed_fee_rate = match chain_state.read() {
                        Ok(chain) => {
                            if chain.spends_reserved_soft_fork(&transaction) {
                                tracing::warn!(
                                    "Rejecting non-standard transaction {} from peer {:?}: spends reserved soft-fork witness version (v4..v15)",
                                    hex::encode(&tx_hash[..8]),
                                    from_peer
                                );
                                continue;
                            }
                            if let Err(e) = chain.verify_transaction_authorization(&transaction) {
                                tracing::warn!(
                                    "Rejecting unauthorized transaction {} from peer {:?}: {}",
                                    hex::encode(&tx_hash[..8]),
                                    from_peer,
                                    e
                                );
                                continue;
                            }
                            match chain.calculate_transaction_fee_rate(&transaction) {
                                Some(rate) => rate,
                                None => {
                                    tracing::warn!(
                                        "Rejecting transaction {} from peer {:?}: missing prevout or invalid fee",
                                        hex::encode(&tx_hash[..8]),
                                        from_peer
                                    );
                                    continue;
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Cannot verify transaction {} (chain lock poisoned): {}",
                                hex::encode(&tx_hash[..8]),
                                e
                            );
                            continue;
                        }
                    };

                    // Add to mempool with per-peer DoS rate limiting
                    let peer_id_str = from_peer.map(|p| p.to_string());
                    match mempool.add_transaction_from_peer(
                        transaction,
                        computed_fee_rate,
                        peer_id_str.as_deref(),
                    ) {
                        Ok(_) => {
                            tracing::info!("Added received transaction {} to mempool", hex::encode(&tx_hash[..8]));
                        }
                        Err(e) => {
                            tracing::warn!("Failed to add received transaction to mempool: {}", e);
                        }
                    }
                }
                crate::network::NetworkEvent::NewBlock { block, from_peer, .. } => {
                    let block_hash = block.hash();
                    tracing::info!("Processing received block at height {} (hash: {}) from peer {:?}",
                        block.height(), hex::encode(&block_hash[..8]), from_peer);
                    
                    // Check if already have this block
                    if let Ok(chain) = chain_state.read() {
                        if chain.get_block(&block_hash).is_some() {
                            tracing::trace!("Block already in chain, ignoring");
                            continue;
                        }
                    }
                    
                    // Validate block
                    if !block.validate() {
                        tracing::warn!("Received invalid block from peer: failed validation");
                        continue;
                    }
                    
                    // Add to chain using spawn_blocking for thread safety
                    let chain_clone = Arc::clone(&chain_state);
                    let block_clone = block.clone();
                    let block_hash_clone = block_hash;
                    let block_height = block.height();
                    
                    match tokio::task::spawn_blocking(move || {
                        tokio::runtime::Handle::current().block_on(async move {
                            match chain_clone.write() {
                                Ok(mut chain) => chain.add_block_checked(&block_clone).await,
                                Err(e) => Err(crate::storage::StorageError::DatabaseError(
                                    format!("Lock poisoned: {}", e)
                                )),
                            }
                        })
                    }).await {
                        Ok(Ok(true)) => {
                            // Evict confirmed transactions from the mempool ONLY when this block
                            // became part of the active canonical chain (never for losing forks).
                            for tx in block.transactions() {
                                mempool.remove_transaction(&tx.hash());
                            }
                            // Scan confirmed peer block for wallet UTXOs & height updates
                            if let Some(ref wm) = wallet_manager {
                                if let Ok(wallet) = wm.write() {
                                    if let Err(e) = wallet.scan_block(&block) {
                                        tracing::warn!("Failed to scan peer block for wallet: {}", e);
                                    }
                                }
                            }
                            tracing::info!("Successfully added received block {} at height {} to active chain",
                                hex::encode(&block_hash_clone[..8]), block_height);
                        }
                        Ok(Ok(false)) => {
                            tracing::debug!(
                                "Stored side-branch/duplicate block {} at height {} (active chain unchanged)",
                                hex::encode(&block_hash_clone[..8]),
                                block_height
                            );
                        }
                        Ok(Err(e)) => {
                            tracing::warn!("Failed to add received block to chain: {}", e);
                        }
                        Err(e) => {
                            tracing::error!("Task join error processing block: {}", e);
                        }
                    }
                }
                crate::network::NetworkEvent::NewPeer(peer_id) => {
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
                            .send(crate::network::NetworkCommand::AnnounceStatus {
                                version: 1,
                                height,
                                best_hash,
                                total_difficulty,
                            })
                            .await;
                        let _ = command_tx
                            .send(crate::network::NetworkCommand::SendToPeer {
                                peer_id,
                                message: crate::network::protocol::Message::GetStatus,
                            })
                            .await;
                    }
                }
                crate::network::NetworkEvent::PeerConnected(peer_info) => {
                    let peer_id = peer_info.peer_id;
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
                            .send(crate::network::NetworkCommand::AnnounceStatus {
                                version: 1,
                                height,
                                best_hash,
                                total_difficulty,
                            })
                            .await;
                        let _ = command_tx
                            .send(crate::network::NetworkCommand::SendToPeer {
                                peer_id,
                                message: crate::network::protocol::Message::GetStatus,
                            })
                            .await;
                    }
                }
                crate::network::NetworkEvent::PeerDisconnected(peer_id) => {
                    peer_heights.remove(&peer_id);
                    if let Some((sync_peer, _)) = in_flight_sync {
                        if sync_peer == peer_id {
                            in_flight_sync = None;
                        }
                    }
                }
                crate::network::NetworkEvent::PeerStatus {
                    peer_id,
                    height: peer_height,
                    ..
                } => {
                    peer_heights.insert(peer_id, peer_height);
                    let our_status = match chain_state.read() {
                        Ok(chain) => Some((
                            chain.get_height(),
                            chain.get_best_block_hash(),
                            chain.get_total_difficulty(),
                        )),
                        Err(_) => None,
                    };
                    if let Some((our_height, best_hash, total_difficulty)) = our_status {
                        if peer_height > our_height {
                            let busy = in_flight_sync
                                .map(|(_, started)| started.elapsed() < SYNC_IN_FLIGHT_TIMEOUT)
                                .unwrap_or(false);
                            if !busy {
                                let start_height = our_height.saturating_add(1);
                                let end_height = our_height
                                    .saturating_add(SYNC_BATCH_BLOCKS)
                                    .min(peer_height);
                                tracing::info!(
                                    "IBD: Peer {} ahead (peer={}, local={}); requesting headers {}..={}",
                                    peer_id,
                                    peer_height,
                                    our_height,
                                    start_height,
                                    end_height
                                );
                                in_flight_sync = Some((peer_id, Instant::now()));
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::RequestHeaders {
                                        start_height,
                                        end_height,
                                        preferred_peer: Some(peer_id),
                                    })
                                    .await;
                            }
                        } else if our_height > peer_height {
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
                }
                crate::network::NetworkEvent::BlockHeaders {
                    headers,
                    from_peer,
                    ..
                } => {
                    let needed_hashes: Vec<[u8; 32]> = {
                        let mut hashes = Vec::new();
                        let chain_guard = chain_state.read();
                        for header in &headers {
                            if !header.meets_target() {
                                tracing::warn!(
                                    "Rejecting header batch from peer {:?}: header at height {} fails PoW",
                                    from_peer,
                                    header.height
                                );
                                hashes.clear();
                                break;
                            }
                            let hash = header.hash();
                            let already_have = match &chain_guard {
                                Ok(chain) => chain.get_block(&hash).is_some(),
                                Err(_) => true,
                            };
                            if !already_have {
                                hashes.push(hash);
                                if hashes.len() >= SYNC_MAX_BLOCKS_SERVED {
                                    break;
                                }
                            }
                        }
                        hashes
                    };

                    if !needed_hashes.is_empty() {
                        if let Some(p) = from_peer {
                            in_flight_sync = Some((p, Instant::now()));
                        }
                        tracing::info!(
                            "IBD: Requesting {} missing block(s) from peer {:?}",
                            needed_hashes.len(),
                            from_peer
                        );
                        let _ = command_tx
                            .send(crate::network::NetworkCommand::RequestBlocks {
                                block_hashes: needed_hashes,
                                preferred_peer: from_peer,
                            })
                            .await;
                    } else {
                        in_flight_sync = None;
                    }
                }
                crate::network::NetworkEvent::BlocksReceived {
                    mut blocks,
                    from_peer,
                    ..
                } => {
                    blocks.sort_by_key(|b| b.height());
                    let mut applied_any = false;
                    let mut missing_parent_height: Option<u64> = None;

                    for block in blocks {
                        let block_hash = block.hash();
                        let already_have = match chain_state.read() {
                            Ok(chain) => chain.get_block(&block_hash).is_some(),
                            Err(_) => true,
                        };
                        if already_have {
                            continue;
                        }
                        if !block.validate() {
                            tracing::warn!(
                                "Received invalid sync block {} from peer {:?}",
                                hex::encode(&block_hash[..8]),
                                from_peer
                            );
                            break;
                        }
                        // Check if parent exists before calling add_block_checked so we detect
                        // minority-fork disconnects and step back to find the common ancestor.
                        let parent_known = match chain_state.read() {
                            Ok(chain) => {
                                block.height() == 0
                                    || chain.get_block(block.prev_block_hash()).is_some()
                            }
                            Err(_) => false,
                        };
                        if !parent_known {
                            missing_parent_height = Some(block.height());
                            break;
                        }

                        let chain_clone = Arc::clone(&chain_state);
                        let block_clone = block.clone();
                        match tokio::task::spawn_blocking(move || {
                            tokio::runtime::Handle::current().block_on(async move {
                                match chain_clone.write() {
                                    Ok(mut chain) => chain.add_block_checked(&block_clone).await,
                                    Err(e) => Err(crate::storage::StorageError::DatabaseError(
                                        format!("Lock poisoned: {}", e),
                                    )),
                                }
                            })
                        })
                        .await
                        {
                            Ok(Ok(became_active)) => {
                                applied_any = true;
                                if became_active {
                                    for tx in block.transactions() {
                                        mempool.remove_transaction(&tx.hash());
                                    }
                                    // Scan active IBD-synced blocks into wallet so synced nodes
                                    // never miss historical transactions!
                                    if let Some(ref wm) = wallet_manager {
                                        if let Ok(wallet) = wm.write() {
                                            if let Err(e) = wallet.scan_block(&block) {
                                                tracing::warn!(
                                                    "Failed to scan IBD block {} for wallet: {}",
                                                    block.height(),
                                                    e
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(Err(e)) => {
                                tracing::warn!(
                                    "Failed to apply sync block {} at height {}: {}",
                                    hex::encode(&block_hash[..8]),
                                    block.height(),
                                    e
                                );
                                break;
                            }
                            Err(e) => {
                                tracing::error!("Task join error applying sync block: {}", e);
                                break;
                            }
                        }
                    }

                    // Clear in-flight latch and either step back for fork recovery or
                    // immediately request the next continuous IBD batch until caught up!
                    in_flight_sync = None;
                    let our_status = match chain_state.read() {
                        Ok(chain) => Some((
                            chain.get_height(),
                            chain.get_best_block_hash(),
                            chain.get_total_difficulty(),
                        )),
                        Err(_) => None,
                    };

                    if let Some((our_height, best_hash, total_difficulty)) = our_status {
                        if let Some(orphan_h) = missing_parent_height {
                            if let Some(peer) = from_peer {
                                let step_back = orphan_h.saturating_sub(16).max(1);
                                tracing::info!(
                                    "IBD: Missing parent for block {}; stepping back to request blocks {}..={} from {}",
                                    orphan_h,
                                    step_back,
                                    orphan_h,
                                    peer
                                );
                                in_flight_sync = Some((peer, Instant::now()));
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::RequestBlocksByHeight {
                                        start_height: step_back,
                                        end_height: orphan_h,
                                        preferred_peer: Some(peer),
                                    })
                                    .await;
                            }
                        } else if let Some((best_peer, best_peer_height)) = peer_heights
                            .iter()
                            .max_by_key(|(_, h)| *h)
                            .map(|(p, h)| (*p, *h))
                        {
                            if best_peer_height > our_height && applied_any {
                                let next_start = our_height.saturating_add(1);
                                let next_end = our_height
                                    .saturating_add(SYNC_BATCH_BLOCKS)
                                    .min(best_peer_height);
                                tracing::info!(
                                    "IBD: Continuing sync to {} (local={}, target={}): headers {}..={}",
                                    best_peer,
                                    our_height,
                                    best_peer_height,
                                    next_start,
                                    next_end
                                );
                                in_flight_sync = Some((best_peer, Instant::now()));
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::RequestHeaders {
                                        start_height: next_start,
                                        end_height: next_end,
                                        preferred_peer: Some(best_peer),
                                    })
                                    .await;
                            } else if applied_any {
                                tracing::info!("IBD: Caught up to height {}", our_height);
                                let _ = command_tx
                                    .send(crate::network::NetworkCommand::AnnounceStatus {
                                        version: 1,
                                        height: our_height,
                                        best_hash,
                                        total_difficulty,
                                    })
                                    .await;
                            }
                        }
                    }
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
                                            if let Ok(blk) = chain.get_block_at_height(h) {
                                                if let Ok(bytes) = bincode::serialize(blk.header()) {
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
        
        tracing::info!("Network event processing task stopped");
    }

    /// Process a new block
    pub async fn process_block(&self, block: Block) -> Result<(), NodeError> {
        tracing::info!("Processing block at height: {}", block.header.height);

        // Validate block
        if !block.validate() {
            return Err(NodeError::General("Block validation failed".to_string()));
        }

        // Add to chain state using spawn_blocking to avoid holding the
        // std::sync::RwLock write guard across the `.await`. The guard is
        // !Send and holding it across storage I/O would block all
        // chain_state readers/writers (same safe pattern used above at the
        // NewBlock network-event handler).
        let chain_clone = Arc::clone(&self.chain_state);
        let block_for_add = block.clone();
        // The write guard is held only inside a dedicated blocking thread's
        // isolated runtime, so it never blocks the async executor. Clippy's
        // await_holding_lock lint cannot see through spawn_blocking.
        #[allow(clippy::await_holding_lock)]
        let add_result = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(async move {
                match chain_clone.write() {
                    Ok(mut chain) => chain.add_block_checked(&block_for_add).await,
                    Err(e) => Err(crate::storage::StorageError::DatabaseError(
                        format!("Lock poisoned: {}", e),
                    )),
                }
            })
        })
        .await;
        let became_active = add_result
            .map_err(|e| NodeError::General(format!("Task join error adding block: {}", e)))?
            .map_err(NodeError::StorageError)?;

        if became_active {
            // Scan block for wallet transactions ONLY when it extended/reorged active chain
            if let Some(wallet_manager) = &self.wallet_manager {
                if let Err(e) = wallet_manager
                    .write()
                    .map_err(|_| NodeError::General("Wallet lock poisoned".to_string()))?
                    .scan_block(&block)
                {
                    tracing::warn!("Failed to scan block for wallet transactions: {}", e);
                }
            }

            // Remove transactions from mempool
            for tx in block.transactions() {
                self.mempool.remove_transaction(&tx.hash());
            }

            // Broadcast to network via NetworkCommand channel (not no-op P2PNetwork stub)
            let _ = self
                .network_command_tx
                .send(crate::network::NetworkCommand::AnnounceBlock {
                    block: block.clone(),
                    height: block.height(),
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
        let is_syncing = self.network.is_syncing();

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
        let synced = !self.network.is_syncing();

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
        let sync_progress = if self.network.is_syncing() {
            // Calculate actual sync progress
            // For now, return 0.5 as a placeholder
            0.5
        } else {
            1.0
        };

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
        // Parse new config
        let updated_config: NodeConfig = serde_json::from_value(new_config)
            .map_err(|e| NodeError::ConfigError(format!("Invalid config: {}", e)))?;

        // Validate new config
        updated_config
            .validate()
            .map_err(|e| NodeError::ConfigError(e.to_string()))?;

        // Update config
        let mut config = self
            .config
            .write()
            .map_err(|_| NodeError::General("Config lock poisoned".to_string()))?;
        *config = updated_config;

        // Return updated config
        serde_json::to_value(&*config).map_err(|e| NodeError::ConfigError(e.to_string()))
    }

    /// Create backup (async, strictly confined to configured `backup.backup_dir` with 0o700 permissions)
    pub async fn create_backup(
        &self,
        destination: Option<&str>,
        include_wallet: bool,
        encrypt: bool,
    ) -> Result<crate::api::types::BackupInfo, NodeError> {
        use crate::storage::backup::BackupManager;
        use std::time::Duration;

        if encrypt {
            return Err(NodeError::General(
                "backup encryption not yet supported: refusing to create an \
                 unencrypted backup while encrypt=true was requested"
                    .to_string(),
            ));
        }

        let base_dir = self
            .config
            .read()
            .map_err(|e| NodeError::ConfigError(format!("Config lock poisoned: {}", e)))?
            .backup
            .backup_dir
            .clone();

        let backup_dir = match destination.map(str::trim).filter(|s| !s.is_empty()) {
            None => base_dir,
            Some(label) => {
                let valid = label != "."
                    && label != ".."
                    && label.len() <= 64
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
                if !valid {
                    return Err(NodeError::ConfigError(
                        "Invalid backup destination: only a relative alphanumeric subdirectory label is permitted"
                            .to_string(),
                    ));
                }
                base_dir.join(label)
            }
        };

        std::fs::create_dir_all(&backup_dir).map_err(NodeError::IoError)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&backup_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(NodeError::IoError)?;
        }

        let backup_manager = BackupManager::new(
            self.db.clone(),
            backup_dir,
            10,                        // max_backups
            Duration::from_secs(3600), // backup_interval: 1 hour
        );

        let backup_path = backup_manager
            .create_backup()
            .await
            .map_err(NodeError::StorageError)?;

        // Get file metadata for size
        let metadata = std::fs::metadata(&backup_path).map_err(NodeError::IoError)?;

        Ok(crate::api::types::BackupInfo {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            size: metadata.len(),
            backup_type: if include_wallet { "full" } else { "blockchain" }.to_string(),
            status: "completed".to_string(),
            file_path: backup_path.to_string_lossy().to_string(),
            verified: true,
        })
    }

    /// Get backup info
    pub fn get_backup_info(&self) -> Result<Vec<crate::api::types::BackupInfo>, NodeError> {
        // List existing backups from the backup directory
        Ok(Vec::new())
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

    /// P0-1 end-to-end multi-batch continuous IBD test:
    /// Node A holds 150 regtest blocks (> 2 full 64-block sync batches).
    /// Node B starts at height 0 (genesis only) and connects to Node A.
    /// Verifies that Node B drives `GetStatus -> Status -> GetHeaders -> Headers ->
    /// GetBlocksByHash -> Blocks` across 3 consecutive batches until Node B matches
    /// Node A's exact height (150) and best block hash.
    #[tokio::test]
    async fn test_continuous_multi_batch_ibd_from_genesis_to_150() {
        let dir_a = tempdir().unwrap();
        let dir_b = tempdir().unwrap();
        let db_a = Arc::new(BlockchainDB::new(dir_a.path()).unwrap());
        let db_b = Arc::new(BlockchainDB::new(dir_b.path()).unwrap());

        let chain_a = Arc::new(RwLock::new(
            ChainState::with_params(Arc::clone(&db_a), RetargetParams::regtest()).unwrap(),
        ));
        let chain_b = Arc::new(RwLock::new(
            ChainState::with_params(Arc::clone(&db_b), RetargetParams::regtest()).unwrap(),
        ));

        let base_bits = RetargetParams::regtest().pow_limit_bits;
        let base_ts = 1_750_000_000u64;
        let mine = |height: u64, prev: [u8; 32], ts: u64, bits: u32| -> Block {
            let cb = Transaction::new(
                2,
                vec![TransactionInput::new_coinbase(height.to_le_bytes().to_vec())],
                vec![TransactionOutput::new(5_000_000_000, vec![0x11; 32])],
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
        let target_tip = chain_a.read().unwrap().get_best_block_hash();
        assert_eq!(chain_a.read().unwrap().get_height(), 150);
        assert_eq!(chain_b.read().unwrap().get_height(), 0);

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
        ));
        let task_b = tokio::spawn(Node::process_network_events(
            ev_b_rx,
            mempool_b,
            Arc::clone(&chain_b),
            cmd_b_tx,
            None,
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
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while chain_b.read().unwrap().get_height() < 150 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "IBD timed out at height {}",
                chain_b.read().unwrap().get_height()
            );
            tokio::select! {
                Some(cmd) = cmd_a_rx.recv() => deliver(peer_a, cmd, &ev_b_tx).await,
                Some(cmd) = cmd_b_rx.recv() => deliver(peer_b, cmd, &ev_a_tx).await,
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
            }
        }

        assert_eq!(chain_b.read().unwrap().get_height(), 150);
        assert_eq!(chain_b.read().unwrap().get_best_block_hash(), target_tip);

        drop(ev_a_tx);
        drop(ev_b_tx);
        let _ = task_a.await;
        let _ = task_b.await;
    }
}
