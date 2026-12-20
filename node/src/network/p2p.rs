// This file intentionally left blank to be rewritten from scratch

use crate::{
    api::types::{BandwidthUsage, ConnectionCount, NetworkInfo, PeerAddResponse},
    network::{
        behaviour::{SupernovaBehaviour, SupernovaBehaviourEvent},
        discovery::PeerDiscovery,
        eclipse_prevention::EclipseRiskLevel,
        identity_verification::IdentityVerificationSystem,
        peer::{self, PeerInfo, PeerState},
        peer_manager::{ConnectionLimits, PeerManager},
        protocol::Message,
        rate_limiter::{
            MessageType, NetworkRateLimiter as RateLimiter, RateLimitConfig, RateLimitError,
            RateLimitMetrics,
        },
    },
};
use supernova_core::{Block, BlockHeader, Transaction};
use futures::StreamExt;
use libp2p::{
    core::transport::Transport as CoreTransport,
    gossipsub::{self, Behaviour as Gossipsub, TopicHash},
    identify::{self, Behaviour as Identify},
    identity,
    kad::{store::MemoryStore, Behaviour as Kademlia},
    mdns::{self, tokio::Behaviour as Mdns},
    noise,
    swarm::{Swarm, SwarmEvent},
    tcp, yamux, Multiaddr, PeerId,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, trace, warn};

// Constants for network behavior
const MIN_PEERS: usize = 3;
const BAN_DURATION: Duration = Duration::from_secs(3600); // 1 hour
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(60);
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(300);
const STATUS_BROADCAST_INTERVAL: Duration = Duration::from_secs(180);

/// Challenge difficulty for Sybil protection (number of leading zero bits)
const DEFAULT_CHALLENGE_DIFFICULTY: u8 = 16;

/// Challenge timeout in seconds
const CHALLENGE_TIMEOUT_SECS: u64 = 30;

/// Identity verification challenge
#[derive(Debug, Clone)]
pub struct IdentityChallenge {
    /// Random challenge data
    pub challenge: Vec<u8>,
    /// Required difficulty (leading zero bits)
    pub difficulty: u8,
    /// When the challenge was issued
    pub issued_at: Instant,
    /// Timeout duration
    pub timeout: Duration,
}

/// Status of peer identity verification
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityVerificationStatus {
    /// Peer has not been challenged
    NotVerified,
    /// Challenge has been issued but not completed
    ChallengeIssued(Instant),
    /// Peer has successfully completed a challenge
    Verified(Instant),
    /// Peer has failed a challenge
    VerificationFailed(String),
}

/// Network commands received from other components
#[derive(Debug, Clone)]
pub enum NetworkCommand {
    /// Start listening on a multiaddress
    StartListening(Multiaddr),

    /// Dial a specific peer address
    Dial(PeerId, Multiaddr),

    /// Connect to a peer by address string
    ConnectToPeer(String),

    /// Broadcast a message to all peers
    Broadcast(Message),

    /// Send a message to a specific peer
    SendToPeer { peer_id: PeerId, message: Message },

    /// Disconnect from a peer
    DisconnectPeer(PeerId),

    /// Announce a block to the network
    AnnounceBlock {
        block: Block,
        height: u64,
        total_difficulty: u64,
    },

    /// Announce a transaction to the network
    AnnounceTransaction {
        transaction: Transaction,
        fee_rate: u64,
    },

    /// Request headers within a height range
    RequestHeaders {
        start_height: u64,
        end_height: u64,
        preferred_peer: Option<PeerId>,
    },

    /// Request blocks by their hashes
    RequestBlocks {
        block_hashes: Vec<[u8; 32]>,
        preferred_peer: Option<PeerId>,
    },

    /// Request blocks by height range
    RequestBlocksByHeight {
        start_height: u64,
        end_height: u64,
        preferred_peer: Option<PeerId>,
    },

    /// Announce node status
    AnnounceStatus {
        version: u32,
        height: u64,
        best_hash: [u8; 32],
        total_difficulty: u64,
    },

    /// Ban a peer for misbehavior
    BanPeer {
        peer_id: PeerId,
        reason: String,
        duration: Option<Duration>,
    },

    /// Add a peer to the trusted peers list
    AddTrustedPeer(PeerId),

    /// Remove a peer from the trusted peers list
    RemoveTrustedPeer(PeerId),

    /// Start the network
    Start,

    /// Stop the network
    Stop,
}

/// Network events sent to other components
#[derive(Debug, Clone)]
pub enum NetworkEvent {
    /// New peer connected
    NewPeer(PeerId),

    /// Peer disconnected
    PeerLeft(PeerId),

    /// Peer connected with info
    PeerConnected(PeerInfo),

    /// Peer disconnected
    PeerDisconnected(PeerId),

    /// Message received from peer
    MessageReceived { peer_id: PeerId, message: Message },

    /// Message sent to peer
    MessageSent { peer_id: PeerId, message: Message },

    /// Network error
    Error {
        peer_id: Option<PeerId>,
        error: String,
    },

    /// Received a new block
    NewBlock {
        block: Block,
        height: u64,
        total_difficulty: u64,
        from_peer: Option<PeerId>,
    },

    /// Received a new transaction
    NewTransaction {
        transaction: Transaction,
        fee_rate: u64,
        from_peer: Option<PeerId>,
    },

    /// Received block headers
    BlockHeaders {
        headers: Vec<BlockHeader>,
        total_difficulty: u64,
        from_peer: Option<PeerId>,
    },

    /// Received blocks in response to a request
    BlocksReceived {
        blocks: Vec<Block>,
        total_difficulty: u64,
        from_peer: Option<PeerId>,
    },

    /// Received peer status update
    PeerStatus {
        peer_id: PeerId,
        version: u32,
        height: u64,
        best_hash: [u8; 32],
        total_difficulty: u64,
    },

    /// Received checkpoint information
    CheckpointsReceived {
        checkpoints: Vec<crate::network::protocol::Checkpoint>,
        from_peer: Option<PeerId>,
    },

    /// Network started
    Started,

    /// Network stopped
    Stopped,

    /// Listening on address
    Listening(Multiaddr),

    /// General network error
    NetworkError(String),

    /// Peer banned
    PeerBanned(PeerId),

    /// Peer added to trusted list
    PeerAddedToTrusted(PeerId),

    /// Peer removed from trusted list
    PeerRemovedFromTrusted(PeerId),

    /// Peers received in response to GetPeers
    PeersReceived(Vec<PeerId>),
}

/// Commands that can be sent to the swarm thread
#[derive(Debug)]
enum SwarmCommand {
    Dial(Multiaddr),
    Publish(TopicHash, Vec<u8>),
    /// Forcibly disconnect a peer (e.g. when the peer cap is exceeded)
    Disconnect(PeerId),
    Stop,
}

/// Wrapper for swarm events that can be sent across threads
/// Shared Hybrid X25519 + ML-KEM-1024 handshake state and ban table passed into the
/// P2P event loop so connections automatically negotiate forward-secret PQ sessions
/// and immediately reject actively banned peers.
struct PqAndSecurityCtx {
    local_peer_id: PeerId,
    topic_prefix: String,
    quantum_p2p: Arc<supernova_core::network::quantum_p2p::QuantumP2PConfig>,
    pq_sessions: Arc<RwLock<HashMap<PeerId, supernova_core::network::quantum_p2p::HybridPqSession>>>,
    pending_pq_handshakes:
        Arc<RwLock<HashMap<PeerId, supernova_core::network::quantum_p2p::HybridHandshakePending>>>,
    banned_peers: Arc<RwLock<HashMap<PeerId, Instant>>>,
}

fn scoped_topic_name(prefix: &str, name: &str) -> String {
    format!("{}/{}", prefix, name)
}

fn scoped_topic_hash(prefix: &str, name: &str) -> TopicHash {
    TopicHash::from_raw(scoped_topic_name(prefix, name))
}

#[derive(Debug)]
enum SwarmEventWrapper {
    ConnectionEstablished {
        peer_id: PeerId,
        endpoint: String,
        is_inbound: bool,
    },
    ConnectionClosed {
        peer_id: PeerId,
    },
    IncomingConnection {
        local_addr: Multiaddr,
    },
    Message {
        peer_id: PeerId,
        source_peer: Option<PeerId>,
        topic: String,
        data: Vec<u8>,
    },
    PqTopicSubscribed {
        peer_id: PeerId,
    },
    Discovered {
        peers: Vec<PeerId>,
    },
}

impl SwarmEventWrapper {
    /// Convert a SwarmEvent to a wrapper that can be sent across threads
    fn from_event(
        event: SwarmEvent<SupernovaBehaviourEvent>,
    ) -> Result<Self, Box<dyn Error>> {
        match event {
            SwarmEvent::ConnectionEstablished {
                peer_id, endpoint, ..
            } => Ok(SwarmEventWrapper::ConnectionEstablished {
                peer_id,
                endpoint: endpoint.get_remote_address().to_string(),
                is_inbound: !endpoint.is_dialer(),
            }),
            SwarmEvent::ConnectionClosed { peer_id, .. } => {
                Ok(SwarmEventWrapper::ConnectionClosed { peer_id })
            }
            SwarmEvent::IncomingConnection { local_addr, .. } => {
                Ok(SwarmEventWrapper::IncomingConnection { local_addr })
            }
            SwarmEvent::Behaviour(behaviour_event) => {
                // Handle behaviour-specific events
                match behaviour_event {
                    SupernovaBehaviourEvent::Gossipsub(gossipsub_event) => match gossipsub_event {
                        gossipsub::Event::Message {
                            propagation_source,
                            message,
                            ..
                        } => Ok(SwarmEventWrapper::Message {
                            peer_id: propagation_source,
                            source_peer: message.source,
                            topic: message.topic.to_string(),
                            data: message.data,
                        }),
                        gossipsub::Event::Subscribed { peer_id, topic }
                            if topic.as_str() == "pq-handshake"
                                || topic.as_str().ends_with("/pq-handshake") =>
                        {
                            Ok(SwarmEventWrapper::PqTopicSubscribed { peer_id })
                        }
                        _ => Err("Unhandled gossipsub event".into()),
                    },
                    SupernovaBehaviourEvent::Mdns(mdns_event) => match mdns_event {
                        mdns::Event::Discovered(list) => {
                            let peers: Vec<PeerId> =
                                list.into_iter().map(|(peer_id, _)| peer_id).collect();
                            Ok(SwarmEventWrapper::Discovered { peers })
                        }
                        _ => Err("Unhandled mdns event".into()),
                    },
                    _ => Err("Unhandled behaviour event".into()),
                }
            }
            _ => Err("Unhandled swarm event".into()),
        }
    }
}

/// P2P network implementation
pub struct P2PNetwork {
    /// Local peer ID
    local_peer_id: PeerId,
    /// Persistent keypair for this node
    keypair: identity::Keypair,
    /// The libp2p swarm
    swarm: Arc<RwLock<Option<Swarm<SupernovaBehaviour>>>>,
    /// Channel to send commands to the swarm thread
    swarm_cmd_tx: Arc<RwLock<Option<mpsc::Sender<SwarmCommand>>>>,
    /// Bootstrap nodes
    bootstrap_nodes: Vec<Multiaddr>,
    /// Network event sender
    event_sender: mpsc::Sender<NetworkEvent>,
    /// Command receiver
    command_receiver: Arc<RwLock<Option<mpsc::Receiver<NetworkCommand>>>>,
    /// Network statistics
    stats: Arc<RwLock<NetworkStats>>,
    /// Running flag
    running: Arc<RwLock<bool>>,
    /// Connected peers
    connected_peers: Arc<RwLock<HashMap<PeerId, PeerInfo>>>,
    /// Peer discovery
    discovery: Arc<RwLock<Option<PeerDiscovery>>>,
    /// Configured listen address (e.g., "0.0.0.0:8333")
    listen_address: String,
    /// Network task handle
    network_task: Arc<RwLock<Option<JoinHandle<()>>>>,
    /// Bandwidth tracker
    bandwidth_tracker: Arc<Mutex<BandwidthTracker>>,
    /// Rate limiter
    rate_limiter: Arc<RateLimiter>,
    /// Banned peers
    banned_peers: Arc<RwLock<HashMap<PeerId, Instant>>>,
    /// Trusted peers
    trusted_peers: Arc<RwLock<HashSet<PeerId>>>,
    /// Network ID
    network_id: String,
    /// Chain genesis hash (used to namespace gossipsub topics and prevent cross-network talk)
    genesis_hash: [u8; 32],
    /// Whether mDNS local peer discovery is enabled
    enable_mdns: bool,
    /// Optional shared cached stats mirrored for NetworkProxy synchronous queries
    proxy_cached_stats: Option<Arc<RwLock<NetworkStats>>>,
    /// Gossipsub validation mode (Strict, Permissive, Anonymous)
    gossipsub_validation_mode: gossipsub::ValidationMode,
    /// Peer manager
    peer_manager: Arc<PeerManager>,
    /// Challenge difficulty for identity verification
    challenge_difficulty: u8,
    /// Whether identity verification is required
    require_identity_verification: bool,
    /// Identity verification system
    identity_system: Arc<IdentityVerificationSystem>,
    /// Post-quantum hybrid (X25519 + NIST FIPS 203 ML-KEM-768 + FIPS 204 ML-DSA) P2P config
    quantum_p2p: Arc<supernova_core::network::quantum_p2p::QuantumP2PConfig>,
    /// Active post-quantum hybrid AEAD sessions indexed by peer
    pq_sessions: Arc<RwLock<HashMap<PeerId, supernova_core::network::quantum_p2p::HybridPqSession>>>,
    /// Storage backend
    storage: Arc<dyn crate::storage::Storage>,
}

/// Network statistics for monitoring
#[derive(Debug, Clone, Default)]
pub struct NetworkStats {
    // Connections
    pub peers_connected: usize,
    pub inbound_connections: usize,
    pub outbound_connections: usize,
    pub connection_attempts: usize,

    // Messages
    pub messages_sent: u64,
    pub messages_received: u64,
    pub blocks_announced: u64,
    pub transactions_announced: u64,

    // Sync
    pub headers_received: u64,
    pub blocks_received: u64,
    pub invalid_messages: u64,

    // Bans
    pub peers_banned: u64,

    // Performance
    pub avg_latency_ms: f64,
    pub message_throughput: f64,

    // Bandwidth
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

/// Bandwidth tracking for network monitoring
#[derive(Debug, Default)]
pub struct BandwidthTracker {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub messages_sent: u64,
    pub messages_received: u64,
    pub start_time: Option<Instant>,
}

impl BandwidthTracker {
    pub fn new() -> Self {
        Self {
            start_time: Some(Instant::now()),
            ..Default::default()
        }
    }

    pub fn record_sent(&mut self, bytes: u64) {
        self.bytes_sent += bytes;
        self.messages_sent += 1;
    }

    pub fn record_received(&mut self, bytes: u64) {
        self.bytes_received += bytes;
        self.messages_received += 1;
    }

    pub fn get_rates(&self, period_secs: u64) -> (f64, f64) {
        if let Some(start) = self.start_time {
            let elapsed = start.elapsed().as_secs().max(1);
            let actual_period = period_secs.min(elapsed);

            let send_rate = self.bytes_sent as f64 / actual_period as f64;
            let recv_rate = self.bytes_received as f64 / actual_period as f64;

            (send_rate, recv_rate)
        } else {
            (0.0, 0.0)
        }
    }
}

impl P2PNetwork {
    /// Create a new P2P network instance
    pub async fn new(
        keypair: Option<identity::Keypair>,
        genesis_hash: [u8; 32],
        network_id: &str,
        listen_addr: Option<String>,
        gossipsub_validation_mode: Option<String>,
    ) -> Result<
        (
            Self,
            mpsc::Sender<NetworkCommand>,
            mpsc::Receiver<NetworkEvent>,
        ),
        Box<dyn Error>,
    > {
        // Generate keypair if not provided
        let id_keys = keypair.unwrap_or_else(identity::Keypair::generate_ed25519);
        let local_peer_id = PeerId::from(id_keys.public());
        info!("Local peer id: {}", local_peer_id);

        // Create communication channels
        let (command_sender, command_receiver) = mpsc::channel(128);
        let (event_sender, event_receiver) = mpsc::channel(128);
        
        // Log channel creation for debugging
        info!("Created NetworkCommand channel with capacity 128");
        info!("  command_sender address: {:p}", &command_sender);
        info!("  command_receiver address: {:p}", &command_receiver);

        // Create storage backend
        let storage: Arc<dyn crate::storage::Storage> =
            Arc::new(crate::storage::MemoryStorage::new());

        // Parse gossipsub validation mode from config (default to Strict for security)
        let validation_mode = match gossipsub_validation_mode.as_deref() {
            Some("Permissive") => {
                warn!("Gossipsub using Permissive validation mode - NOT recommended for production");
                gossipsub::ValidationMode::Permissive
            }
            Some("Anonymous") => {
                warn!("Gossipsub using Anonymous validation mode - NOT recommended for production");
                gossipsub::ValidationMode::Anonymous
            }
            Some("Strict") | None => {
                info!("Gossipsub using Strict validation mode (recommended)");
                gossipsub::ValidationMode::Strict
            }
            Some(other) => {
                warn!("Unknown gossipsub validation mode '{}', defaulting to Strict", other);
                gossipsub::ValidationMode::Strict
            }
        };

        let quantum_p2p = Arc::new(
            supernova_core::network::quantum_p2p::QuantumP2PConfig::new(5)
                .map_err(|e| format!("Failed to initialize hybrid PQ P2P config: {}", e))?,
        );

        Ok((
            Self {
                local_peer_id,
                keypair: id_keys, // Store persistent keypair
                swarm: Arc::new(RwLock::new(None)),
                swarm_cmd_tx: Arc::new(RwLock::new(None)),
                bootstrap_nodes: Vec::new(),
                event_sender,
                command_receiver: Arc::new(RwLock::new(Some(command_receiver))),
                stats: Arc::new(RwLock::new(NetworkStats::default())),
                running: Arc::new(RwLock::new(false)),
                connected_peers: Arc::new(RwLock::new(HashMap::new())),
                discovery: Arc::new(RwLock::new(None)),
                listen_address: listen_addr.unwrap_or_else(|| "0.0.0.0:8333".to_string()),
                network_task: Arc::new(RwLock::new(None)),
                bandwidth_tracker: Arc::new(Mutex::new(BandwidthTracker::new())),
                rate_limiter: Arc::new(RateLimiter::new(RateLimitConfig::default())),
                banned_peers: Arc::new(RwLock::new(HashMap::new())),
                trusted_peers: Arc::new(RwLock::new(HashSet::new())),
                network_id: network_id.to_string(),
                genesis_hash,
                enable_mdns: false,
                proxy_cached_stats: None,
                gossipsub_validation_mode: validation_mode,
                peer_manager: Arc::new(PeerManager::new(
                    storage.clone(),
                    ConnectionLimits::default(),
                )),
                challenge_difficulty: DEFAULT_CHALLENGE_DIFFICULTY,
                require_identity_verification: true,
                identity_system: Arc::new(IdentityVerificationSystem::new(
                    DEFAULT_CHALLENGE_DIFFICULTY,
                    true,
                )),
                quantum_p2p,
                pq_sessions: Arc::new(RwLock::new(HashMap::new())),
                storage,
            },
            command_sender,
            event_receiver,
        ))
    }

    /// Access this node's Hybrid X25519 + NIST FIPS 203 ML-KEM-768 P2P configuration.
    pub fn quantum_p2p_config(&self) -> &Arc<supernova_core::network::quantum_p2p::QuantumP2PConfig> {
        &self.quantum_p2p
    }

    /// Register an established forward-secret Hybrid PQ AEAD session for `peer_id`.
    pub async fn register_pq_session(
        &self,
        peer_id: PeerId,
        session: supernova_core::network::quantum_p2p::HybridPqSession,
    ) {
        self.pq_sessions.write().await.insert(peer_id, session);
    }

    /// Encrypt a payload for `peer_id` using its active Hybrid X25519 + ML-KEM-768 session.
    pub async fn encrypt_for_peer(
        &self,
        peer_id: &PeerId,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, supernova_core::network::quantum_p2p::P2PError> {
        let mut sessions = self.pq_sessions.write().await;
        let session = sessions
            .get_mut(peer_id)
            .ok_or(supernova_core::network::quantum_p2p::P2PError::PeerNotFound)?;
        session.encrypt_frame(plaintext)
    }

    /// Decrypt and replay-check a frame from `peer_id` under its Hybrid PQ session.
    pub async fn decrypt_from_peer(
        &self,
        peer_id: &PeerId,
        frame: &[u8],
    ) -> Result<Vec<u8>, supernova_core::network::quantum_p2p::P2PError> {
        let mut sessions = self.pq_sessions.write().await;
        let session = sessions
            .get_mut(peer_id)
            .ok_or(supernova_core::network::quantum_p2p::P2PError::PeerNotFound)?;
        session.decrypt_frame(frame)
    }
    
    /// Configure whether local mDNS peer discovery is active (call before `start()`).
    pub fn set_enable_mdns(&mut self, enable: bool) {
        self.enable_mdns = enable;
    }

    /// Attach a `NetworkProxy` shared `cached_stats` buffer so sync metrics/readiness
    /// queries stay live without blocking on async proxy channels (call before `start()`).
    pub fn set_proxy_cached_stats(&mut self, cached_stats: Arc<RwLock<NetworkStats>>) {
        self.proxy_cached_stats = Some(cached_stats);
    }

    /// Deterministic genesis-scoped gossipsub topic prefix (`supernova/<8-byte-genesis-hex>`).
    fn topic_prefix(&self) -> String {
        format!("supernova/{}", hex::encode(&self.genesis_hash[..8]))
    }

    /// Build the libp2p listen Multiaddr honoring both configured IP and port.
    fn resolve_listen_multiaddr(&self) -> Result<Multiaddr, String> {
        let trimmed = self.listen_address.trim();
        if trimmed.starts_with('/') {
            return trimmed
                .parse::<Multiaddr>()
                .map_err(|e| format!("Failed to parse listen multiaddr '{}': {}", trimmed, e));
        }
        if let Some((host, port_str)) = trimmed.rsplit_once(':') {
            let port: u16 = port_str
                .parse()
                .map_err(|e| format!("Invalid listen port '{}': {}", port_str, e))?;
            let clean_host = host.trim_matches(|c| c == '[' || c == ']');
            if let Ok(v4) = clean_host.parse::<std::net::Ipv4Addr>() {
                return format!("/ip4/{}/tcp/{}", v4, port)
                    .parse::<Multiaddr>()
                    .map_err(|e| format!("Failed to build IPv4 listen multiaddr: {}", e));
            }
            if let Ok(v6) = clean_host.parse::<std::net::Ipv6Addr>() {
                return format!("/ip6/{}/tcp/{}", v6, port)
                    .parse::<Multiaddr>()
                    .map_err(|e| format!("Failed to build IPv6 listen multiaddr: {}", e));
            }
        }
        let listen_port = self.extract_port_from_config().unwrap_or(8333);
        format!("/ip4/0.0.0.0/tcp/{}", listen_port)
            .parse::<Multiaddr>()
            .map_err(|e| format!("Failed to parse fallback listen address: {}", e))
    }

    /// Extract port number from listen address configuration
    fn extract_port_from_config(&self) -> Option<u16> {
        // Handle formats: "/ip4/0.0.0.0/tcp/8333", "0.0.0.0:8333", "8333"
        if let Some((_, after_tcp)) = self.listen_address.rsplit_once("/tcp/") {
            let port_part = after_tcp.split('/').next().unwrap_or(after_tcp);
            port_part.parse::<u16>().ok()
        } else if let Some((_, port_str)) = self.listen_address.rsplit_once(':') {
            port_str.parse::<u16>().ok()
        } else {
            self.listen_address.parse::<u16>().ok()
        }
    }
    
    /// Parse bootstrap peer string to multiaddr.
    ///
    /// Supports formats:
    /// - "/dns4/seed1.supernovanetwork.xyz/tcp/8333/p2p/12D3KooW..."
    /// - "/ip4/178.62.236.18/tcp/8333/p2p/12D3KooW..."
    /// - "12D3KooW...@seed1.supernovanetwork.xyz:8333" or "12D3KooW...@178.62.236.18:8333"
    /// - "seed1.supernovanetwork.xyz:8333" or "178.62.236.18:8333"
    fn parse_bootstrap_peer(peer_str: &str) -> Result<Multiaddr, String> {
        // Try parsing as multiaddr first (handles /ip4, /ip6, /dns4, /dns6, /dnsaddr)
        if let Ok(addr) = peer_str.parse::<Multiaddr>() {
            return Ok(addr);
        }

        let host_to_proto = |host: &str| -> String {
            let clean = host.trim_matches(|c| c == '[' || c == ']');
            if clean.parse::<std::net::Ipv4Addr>().is_ok() {
                format!("/ip4/{}", clean)
            } else if clean.parse::<std::net::Ipv6Addr>().is_ok() {
                format!("/ip6/{}", clean)
            } else {
                format!("/dns4/{}", clean)
            }
        };

        // Try parsing as peer_id@host:port format
        if let Some((peer_id_str, socket_addr)) = peer_str.split_once('@') {
            let peer_id = peer_id_str
                .parse::<PeerId>()
                .map_err(|e| format!("Invalid peer ID: {}", e))?;

            if let Some((host, port)) = socket_addr.rsplit_once(':') {
                let multiaddr = format!("{}/tcp/{}/p2p/{}", host_to_proto(host), port, peer_id)
                    .parse::<Multiaddr>()
                    .map_err(|e| format!("Failed to build multiaddr: {}", e))?;
                return Ok(multiaddr);
            }
        }

        // Legacy format: host:port without peer ID
        if let Some((host, port)) = peer_str.rsplit_once(':') {
            let multiaddr = format!("{}/tcp/{}", host_to_proto(host), port)
                .parse::<Multiaddr>()
                .map_err(|e| format!("Failed to build multiaddr: {}", e))?;

            warn!(
                "Bootstrap peer {} has no peer ID - connection may be unreliable",
                peer_str
            );
            return Ok(multiaddr);
        }

        Err(format!("Invalid bootstrap peer format: {}", peer_str))
    }

    /// Get the local peer ID
    pub fn local_peer_id(&self) -> PeerId {
        self.local_peer_id
    }

    /// Get the network ID
    pub fn network_id(&self) -> &str {
        &self.network_id
    }

    /// Add a bootstrap node
    pub fn add_bootstrap_node(&mut self, _peer_id: PeerId, addr: Multiaddr) {
        self.bootstrap_nodes.push(addr);
    }

    /// Add multiple bootstrap nodes
    pub fn add_bootstrap_nodes(&mut self, nodes: Vec<(PeerId, Multiaddr)>) {
        self.bootstrap_nodes
            .extend(nodes.into_iter().map(|(_, addr)| addr));
    }
    
    /// Get number of configured bootstrap nodes
    pub fn bootstrap_count(&self) -> usize {
        self.bootstrap_nodes.len()
    }

    /// Add a trusted peer
    pub async fn add_trusted_peer(&self, peer_id: PeerId) {
        let mut trusted = self.trusted_peers.write().await;
        trusted.insert(peer_id);
    }

    /// Disconnect from a peer
    pub async fn disconnect_from_peer(&self, peer_id: &PeerId) -> Result<(), String> {
        if let Some(tx) = self.swarm_cmd_tx.read().await.as_ref() {
            debug!("Disconnecting from peer: {}", peer_id);

            // Actually close the underlying libp2p connection on the swarm thread
            if let Err(e) = tx.try_send(SwarmCommand::Disconnect(*peer_id)) {
                warn!("Failed to queue SwarmCommand::Disconnect for {}: {}", peer_id, e);
            }

            // Remove from connected peers
            self.connected_peers.write().await.remove(peer_id);

            // Update stats
            let mut stats = self.stats.write().await;
            stats.peers_connected = stats.peers_connected.saturating_sub(1);
            drop(stats);

            // Send event
            let _ = self
                .event_sender
                .send(NetworkEvent::PeerDisconnected(*peer_id))
                .await;

            Ok(())
        } else {
            Err("Network not running".to_string())
        }
    }

    /// Start the network
    pub async fn start(
        &self,
        proxy_request_rx: Option<mpsc::Receiver<crate::network::network_proxy::ProxyRequest>>,
    ) -> Result<(), Box<dyn Error>> {
        // Set running flag
        *self.running.write().await = true;

        // Initialize swarm if not already done
        if self.swarm.read().await.is_none() {
            // Use persistent keypair (DO NOT generate new one)
            let id_keys = self.keypair.clone();

            // Build transport
            let transport = build_transport(id_keys.clone())?;

            // Create individual behaviours with configured validation mode
            let gossipsub_config = gossipsub::ConfigBuilder::default()
                .validation_mode(self.gossipsub_validation_mode.clone())
                // Mesh parameters optimized for blockchain network scalability
                // Constraint: mesh_outbound_min <= mesh_n_low <= mesh_n <= mesh_n_high
                .mesh_n_low(1)      // Minimum 1 peer (allows 2-node testing)
                .mesh_n(8)          // Target 8 peers (Bitcoin-like redundancy)
                .mesh_n_high(12)    // Maximum 12 peers per topic
                .mesh_outbound_min(1) // Minimum outbound (must be <= mesh_n_low)
                .heartbeat_interval(Duration::from_secs(1)) // Fast mesh formation & maintenance
                // 16 MiB transmit limit (aligned with 16M WU PQ blocks & config/mainnet.toml)
                .max_transmit_size(16 * 1024 * 1024)
                .message_id_fn(|msg| {
                    use sha2::{Digest, Sha256};
                    let digest = Sha256::digest(&msg.data);
                    gossipsub::MessageId::from(digest.to_vec())
                })
                .build()
                .map_err(|e| format!("Failed to build gossipsub config: {}", e))?;

            let gossipsub = Gossipsub::new(
                gossipsub::MessageAuthenticity::Signed(id_keys.clone()),
                gossipsub_config,
            )
            .map_err(|e| format!("Failed to create gossipsub: {}", e))?;

            let store = MemoryStore::new(self.local_peer_id);
            let kademlia = Kademlia::new(self.local_peer_id, store);

            let mdns = if self.enable_mdns {
                info!("mDNS local peer discovery enabled");
                Some(Mdns::new(mdns::Config::default(), self.local_peer_id)?)
            } else {
                info!("mDNS local peer discovery disabled by config");
                None
            };

            // Configure Identify protocol advertising Hybrid X25519 + NIST FIPS 203 ML-KEM-1024 (L5)
            // scoped to this chain's genesis hash to isolate mainnet and testnet meshes.
            let protocol_version = format!(
                "{}/{}",
                supernova_core::network::quantum_p2p::HYBRID_PQ_P2P_PROTOCOL_VERSION,
                hex::encode(&self.genesis_hash[..4]),
            );
            info!("Configuring Identify protocol:");
            info!("  ├─ Protocol Version: {}", protocol_version);
            info!("  └─ Agent Version: supernova/1.0.0+fips203-mlkem1024");

            let identify = Identify::new(
                identify::Config::new(protocol_version, id_keys.public())
                    .with_agent_version("supernova/1.0.0+fips203-mlkem1024".to_string()),
            );

            // Create behaviour
            let behaviour =
                SupernovaBehaviour::new(self.local_peer_id, gossipsub, kademlia, mdns, identify);

            // Create swarm with extended 60s idle connection timeout
            info!("Configuring swarm with 60-second idle connection timeout");
            let swarm_config = libp2p::swarm::Config::with_tokio_executor()
                .with_idle_connection_timeout(Duration::from_secs(60));
            let mut swarm = Swarm::new(transport, behaviour, self.local_peer_id, swarm_config);

            // Subscribe to genesis-scoped gossipsub topics (prevents mainnet/testnet cross-talk)
            let topic_prefix = self.topic_prefix();
            info!(
                "Subscribing to genesis-scoped gossipsub topics (prefix={})...",
                topic_prefix
            );
            let base_topics = [
                "blocks",
                "transactions",
                "status",
                "headers",
                "mempool",
                "pq-handshake",
                "messages",
                "general",
            ];
            for base_name in &base_topics {
                let full_name = scoped_topic_name(&topic_prefix, base_name);
                let topic = gossipsub::IdentTopic::new(full_name.clone());
                if let Err(e) = swarm.behaviour_mut().gossipsub.subscribe(&topic) {
                    warn!("Failed to subscribe to topic {}: {}", full_name, e);
                } else {
                    info!("✓ Subscribed to topic: {}", full_name);
                }
            }
            info!("All gossipsub topics configured successfully");

            *self.swarm.write().await = Some(swarm);
        }

        // Start listening on configured address (honors both bind IP and port)
        let listen_addr = self
            .resolve_listen_multiaddr()
            .map_err(|e| format!("Failed to resolve listen address: {}", e))?;
        
        info!("Binding P2P network to {}", listen_addr);
        
        if let Some(swarm) = self.swarm.write().await.as_mut() {
            swarm.listen_on(listen_addr.clone())
                .map_err(|e| format!("Failed to listen on {}: {}", listen_addr, e))?;
        } else {
            return Err("Swarm not initialized".into());
        }

        // Start network event loop in a way that handles non-Send types
        self.start_network_loop_with_channels(proxy_request_rx).await?;

        // Send started event
        let _ = self.event_sender.send(NetworkEvent::Started).await;

        info!("P2P network started");
        
        // Dial bootstrap peers
        self.dial_bootstrap_peers().await?;
        
        Ok(())
    }
    
    /// Dial all configured bootstrap peers
    async fn dial_bootstrap_peers(&self) -> Result<(), Box<dyn Error>> {
        if self.bootstrap_nodes.is_empty() {
            info!("No bootstrap nodes configured");
            return Ok(());
        }
        
        info!("Dialing {} bootstrap peers", self.bootstrap_nodes.len());
        
        for multiaddr in &self.bootstrap_nodes {
            info!("Attempting to dial bootstrap peer: {}", multiaddr);
            
            if let Some(tx) = self.swarm_cmd_tx.read().await.as_ref() {
                if let Err(e) = tx.send(SwarmCommand::Dial(multiaddr.clone())).await {
                    warn!("Failed to send dial command for {}: {}", multiaddr, e);
                } else {
                    info!("Dial command sent for {}", multiaddr);
                }
            } else {
                warn!("Swarm command channel not initialized");
            }
        }
        
        Ok(())
    }

    /// Start network loop using channels to avoid Send trait issues
    async fn start_network_loop_with_channels(
        &self,
        mut proxy_request_rx: Option<mpsc::Receiver<crate::network::network_proxy::ProxyRequest>>,
    ) -> Result<(), Box<dyn Error>> {
        // Create larger channels and use non-blocking `try_send` from the swarm thread
        // to eliminate bidirectional bounded-channel deadlock under bursts (W2-05).
        let (swarm_cmd_tx, mut swarm_cmd_rx) = mpsc::channel::<SwarmCommand>(512);
        let (swarm_event_tx, mut swarm_event_rx) = mpsc::channel::<SwarmEventWrapper>(512);

        let event_sender = self.event_sender.clone();
        let stats = Arc::clone(&self.stats);
        let connected_peers = Arc::clone(&self.connected_peers);
        let bandwidth_tracker = Arc::clone(&self.bandwidth_tracker);
        let rate_limiter = Arc::clone(&self.rate_limiter);
        let banned_peers = Arc::clone(&self.banned_peers);
        let quantum_p2p = Arc::clone(&self.quantum_p2p);
        let pq_sessions = Arc::clone(&self.pq_sessions);
        let pending_pq_handshakes: Arc<
            RwLock<HashMap<PeerId, supernova_core::network::quantum_p2p::HybridHandshakePending>>,
        > = Arc::new(RwLock::new(HashMap::new()));
        let local_peer_id = self.local_peer_id;
        let running = Arc::clone(&self.running);
        let network_id = self.network_id.clone();
        let topic_prefix = self.topic_prefix();
        let pq_topic_for_swarm = scoped_topic_hash(&topic_prefix, "pq-handshake");
        let bootstrap_nodes_for_loop = self.bootstrap_nodes.clone();
        let proxy_cached_stats = self.proxy_cached_stats.clone();

        // Take ownership of the swarm
        let mut swarm = self
            .swarm
            .write()
            .await
            .take()
            .ok_or("Swarm not initialized")?;

        let mut local_listen_addrs: Vec<String> =
            swarm.listeners().map(|addr| addr.to_string()).collect();
        if local_listen_addrs.is_empty() && !self.listen_address.is_empty() {
            local_listen_addrs.push(self.listen_address.clone());
        }

        // Spawn the swarm handler in a dedicated thread
        std::thread::spawn(move || {
            // SECURITY FIX (P0-002): Handle runtime creation failure gracefully
            // If runtime creation fails, log error and return instead of panicking
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build() {
                Ok(rt) => rt,
                Err(e) => {
                    error!("CRITICAL: Failed to create runtime for swarm thread: {}", e);
                    error!("Network swarm handler thread cannot start - this is a fatal error");
                    return; // Exit thread gracefully instead of panicking
                }
            };

            runtime.block_on(async move {
                loop {
                    tokio::select! {
                        // Handle commands to the swarm
                        Some(cmd) = swarm_cmd_rx.recv() => {
                            match cmd {
                                SwarmCommand::Dial(addr) => {
                                    let _ = swarm.dial(addr);
                                }
                                SwarmCommand::Publish(topic, data) => {
                                    info!("Executing SwarmCommand::Publish to topic: {:?}, data len: {}", topic, data.len());
                                    match swarm.behaviour_mut().gossipsub.publish(topic.clone(), data) {
                                        Ok(msg_id) => {
                                            info!("Successfully published message, ID: {:?}", msg_id);
                                        }
                                        Err(e) => {
                                            error!("Failed to publish to gossipsub: {:?}", e);
                                        }
                                    }
                                }
                                SwarmCommand::Disconnect(peer_id) => {
                                    // Best-effort disconnect; Err simply means the peer
                                    // was already gone. This closes the underlying
                                    // connection(s), freeing the socket/file descriptor.
                                    if swarm.disconnect_peer_id(peer_id).is_err() {
                                        debug!("Disconnect requested for already-disconnected peer: {}", peer_id);
                                    }
                                }
                                SwarmCommand::Stop => {
                                    break;
                                }
                            }
                        }

                        // Handle swarm events
                        event = swarm.next() => {
                            if let Some(event) = event {
                                // Handle the event and create wrapper
                                match event {
                                    SwarmEvent::ConnectionEstablished { peer_id, endpoint, num_established, concurrent_dial_errors, .. } => {
                                        info!("✓ CONNECTION ESTABLISHED with peer: {}", peer_id);
                                        info!("  ├─ Remote Address: {}", endpoint.get_remote_address());
                                        info!("  ├─ Direction: {:?}", if endpoint.is_dialer() { "Outbound" } else { "Inbound" });
                                        info!("  ├─ Total connections to this peer: {}", num_established);
                                        if let Some(errors) = concurrent_dial_errors {
                                            if !errors.is_empty() {
                                                info!("  ├─ Concurrent dial errors: {} errors", errors.len());
                                                for (addr, error) in errors.iter().take(3) {
                                                    info!("  │  └─ {}: {:?}", addr, error);
                                                }
                                            }
                                        }
                                        info!("  └─ Waiting for Identify protocol exchange...");
                                        
                                        let wrapped = SwarmEventWrapper::ConnectionEstablished {
                                            peer_id,
                                            endpoint: endpoint.get_remote_address().to_string(),
                                            is_inbound: !endpoint.is_dialer(),
                                        };
                                        if let Err(e) = swarm_event_tx.try_send(wrapped) {
                                            warn!("Dropping ConnectionEstablished event (channel full): {}", e);
                                        }
                                    }
                                    SwarmEvent::ConnectionClosed { peer_id, endpoint, cause, num_established, .. } => {
                                        warn!("✗ CONNECTION CLOSED with peer: {}", peer_id);
                                        warn!("  ├─ Remote Address: {}", endpoint.get_remote_address());
                                        warn!("  ├─ Remaining connections to peer: {}", num_established);
                                        warn!("  ├─ Cause: {:?}", cause);
                                        
                                        // Analyze the cause
                                        match cause {
                                            Some(libp2p::swarm::ConnectionError::IO(ref io_err)) => {
                                                warn!("  └─ IO Error Details: {}", io_err);
                                                if io_err.to_string().contains("Closed") {
                                                    warn!("     ⚠ Connection closed by remote peer immediately after establishment");
                                                    warn!("     ⚠ Possible causes: protocol mismatch, authentication failure, or peer rejection");
                                                }
                                            }
                                            Some(libp2p::swarm::ConnectionError::KeepAliveTimeout) => {
                                                warn!("  └─ KeepAliveTimeout");
                                            }
                                            _ => {
                                                warn!("  └─ Other disconnection cause");
                                            }
                                        }
                                        
                                        let wrapped = SwarmEventWrapper::ConnectionClosed { peer_id };
                                        if let Err(e) = swarm_event_tx.try_send(wrapped) {
                                            warn!("Dropping ConnectionClosed event (channel full): {}", e);
                                        }
                                    }
                                    SwarmEvent::IncomingConnection { local_addr, send_back_addr, connection_id } => {
                                        info!("← INCOMING connection attempt");
                                        info!("  ├─ From: {}", send_back_addr);
                                        info!("  ├─ To: {}", local_addr);
                                        info!("  └─ Connection ID: {}", connection_id);
                                        
                                        let wrapped = SwarmEventWrapper::IncomingConnection { local_addr };
                                        if let Err(e) = swarm_event_tx.try_send(wrapped) {
                                            warn!("Dropping IncomingConnection event (channel full): {}", e);
                                        }
                                    }
                                    SwarmEvent::OutgoingConnectionError { peer_id, error, connection_id } => {
                                        error!("✗ OUTGOING connection FAILED");
                                        error!("  ├─ Target Peer: {:?}", peer_id);
                                        error!("  ├─ Connection ID: {}", connection_id);
                                        error!("  └─ Error: {}", error);
                                        
                                        // Detailed error analysis
                                        match error {
                                            libp2p::swarm::DialError::Transport(ref errors) => {
                                                error!("     Transport errors ({} attempts):", errors.len());
                                                for (addr, transport_error) in errors.iter().take(3) {
                                                    error!("       └─ {}: {:?}", addr, transport_error);
                                                }
                                            }
                                            libp2p::swarm::DialError::NoAddresses => {
                                                error!("     ⚠ No addresses available to dial!");
                                            }
                                            libp2p::swarm::DialError::DialPeerConditionFalse(_) => {
                                                error!("     ⚠ Dial condition not met (peer may be banned or limits reached)");
                                            }
                                            libp2p::swarm::DialError::WrongPeerId { obtained, address } => {
                                                error!("     ⚠ Peer ID mismatch!");
                                                error!("       Expected: {:?}", peer_id);
                                                error!("       Obtained: {}", obtained);
                                                error!("       Address: {}", address);
                                            }
                                            _ => {}
                                        }
                                    }
                                    SwarmEvent::IncomingConnectionError { local_addr, send_back_addr, error, connection_id, .. } => {
                                        error!("✗ INCOMING connection ERROR");
                                        error!("  ├─ From: {}", send_back_addr);
                                        error!("  ├─ To: {}", local_addr);
                                        error!("  ├─ Connection ID: {}", connection_id);
                                        error!("  └─ Error: {}", error);
                                        
                                        // Check for common issues
                                        if error.to_string().contains("protocol") {
                                            error!("     ⚠ Protocol negotiation failed - check protocol compatibility");
                                        } else if error.to_string().contains("timeout") {
                                            error!("     ⚠ Connection timeout - peer may be unresponsive");
                                        } else if error.to_string().contains("authentication") {
                                            error!("     ⚠ Authentication failed - check noise/security configuration");
                                        }
                                    }
                                    SwarmEvent::Behaviour(behaviour_event) => {
                                        match behaviour_event {
                                            SupernovaBehaviourEvent::Gossipsub(gossipsub_event) => {
                                                match gossipsub_event {
                                                    gossipsub::Event::Message { propagation_source, message, .. } => {
                                                        let wrapped = SwarmEventWrapper::Message {
                                                            peer_id: propagation_source,
                                                            source_peer: message.source,
                                                            topic: message.topic.to_string(),
                                                            data: message.data,
                                                        };
                                                        if let Err(e) = swarm_event_tx.try_send(wrapped) {
                                                            warn!("Dropping gossipsub Message event (channel full): {}", e);
                                                        }
                                                    }
                                                    gossipsub::Event::Subscribed { peer_id, topic } => {
                                                        info!("✓ Peer {} SUBSCRIBED to topic: {}", peer_id, topic);
                                                        if topic == pq_topic_for_swarm {
                                                            if let Err(e) = swarm_event_tx
                                                                .try_send(SwarmEventWrapper::PqTopicSubscribed { peer_id })
                                                            {
                                                                warn!("Dropping PqTopicSubscribed event (channel full): {}", e);
                                                            }
                                                        }
                                                    }
                                                    gossipsub::Event::Unsubscribed { peer_id, topic } => {
                                                        warn!("✗ Peer {} UNSUBSCRIBED from topic: {}", peer_id, topic);
                                                    }
                                                    gossipsub::Event::GossipsubNotSupported { peer_id } => {
                                                        warn!("✗ Peer {} does NOT support gossipsub!", peer_id);
                                                    }
                                                    // All other gossipsub events are already handled above
                                                    #[allow(unreachable_patterns)]
                                                    _ => {
                                                        trace!("Other gossipsub event: {:?}", gossipsub_event);
                                                    }
                                                }
                                            }
                                            SupernovaBehaviourEvent::Mdns(mdns_event) => {
                                                if let mdns::Event::Discovered(list) = mdns_event {
                                                    let peers: Vec<PeerId> = list.into_iter().map(|(peer_id, _)| peer_id).collect();
                                                    let wrapped = SwarmEventWrapper::Discovered { peers };
                                                    if let Err(e) = swarm_event_tx.try_send(wrapped) {
                                                        warn!("Dropping mDNS Discovered event (channel full): {}", e);
                                                    }
                                                }
                                            }
                                            SupernovaBehaviourEvent::Identify(identify_event) => {
                                                match identify_event {
                                                    identify::Event::Received { peer_id, info, .. } => {
                                                        info!("✓ IDENTIFY RECEIVED from peer: {}", peer_id);
                                                        info!("  ├─ Protocol Version: {}", info.protocol_version);
                                                        info!("  ├─ Agent Version: {}", info.agent_version);
                                                        info!("  ├─ Supported Protocols ({}):", info.protocols.len());
                                                        
                                                        // Check for critical protocols
                                                        let has_gossipsub = info.protocols.iter().any(|p| {
                                                            let s = p.as_ref();
                                                            s.contains("gossipsub") || s.contains("meshsub")
                                                        });
                                                        let has_identify = info.protocols.iter().any(|p| p.as_ref().contains("identify"));
                                                        
                                                        for proto in info.protocols.iter().take(10) {
                                                            let marker = if proto.as_ref().contains("gossipsub") || proto.as_ref().contains("meshsub") {
                                                                "✓"
                                                            } else {
                                                                " "
                                                            };
                                                            info!("  │  {} {}", marker, proto);
                                                        }
                                                        
                                                        if info.protocols.len() > 10 {
                                                            info!("  │  ... and {} more", info.protocols.len() - 10);
                                                        }
                                                        
                                                        info!("  ├─ Listen Addresses ({}):", info.listen_addrs.len());
                                                        for addr in info.listen_addrs.iter().take(3) {
                                                            info!("  │  └─ {}", addr);
                                                        }
                                                        
                                                        // Critical protocol checks
                                                        if !has_gossipsub {
                                                            error!("  └─ CRITICAL: Peer does NOT support gossipsub/meshsub!");
                                                            error!("     This peer cannot participate in message propagation");
                                                            error!("     Connection will likely be closed");
                                                        } else if !has_identify {
                                                            warn!("  └─ WARNING: Peer does not list identify protocol");
                                                        } else {
                                                            info!("  └─ ✓ Peer supports all required protocols");
                                                        }
                                                    }
                                                    identify::Event::Sent { peer_id, .. } => {
                                                        debug!("→ IDENTIFY sent to peer: {}", peer_id);
                                                        debug!("  └─ Shared our protocol capabilities");
                                                    }
                                                    identify::Event::Pushed { peer_id, .. } => {
                                                        debug!("→ IDENTIFY PUSHED to peer: {}", peer_id);
                                                        debug!("  └─ Updated peer with our current info");
                                                    }
                                                    identify::Event::Error { peer_id, error, .. } => {
                                                        error!("✗ IDENTIFY ERROR with peer {}", peer_id);
                                                        error!("  └─ Error: {:?}", error);
                                                        error!("     This indicates protocol negotiation failure");
                                                        error!("     Connection will likely be closed");
                                                    }
                                                }
                                            }
                                            SupernovaBehaviourEvent::Kademlia(kad_event) => {
                                                match kad_event {
                                                    libp2p::kad::Event::RoutingUpdated { peer, .. } => {
                                                        debug!("Kademlia routing updated: added peer {}", peer);
                                                    }
                                                    libp2p::kad::Event::RoutablePeer { peer, .. } => {
                                                        debug!("Kademlia: peer {} is routable", peer);
                                                    }
                                                    libp2p::kad::Event::PendingRoutablePeer { peer, .. } => {
                                                        debug!("Kademlia: peer {} is pending routable", peer);
                                                    }
                                                    libp2p::kad::Event::UnroutablePeer { peer } => {
                                                        debug!("Kademlia: peer {} is unroutable", peer);
                                                    }
                                                    _ => {
                                                        trace!("Other Kademlia event: {:?}", kad_event);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            });
        });

        // Store the command sender for other methods to use
        self.swarm_cmd_tx.write().await.replace(swarm_cmd_tx);

        // Handle events and commands in the main async context
        let command_receiver = Arc::clone(&self.command_receiver);
        let swarm_cmd_tx = self
            .swarm_cmd_tx
            .read()
            .await
            .clone()
            .ok_or_else(|| Box::<dyn Error>::from("Swarm command sender not initialized"))?;

        // Maximum number of simultaneously connected peers (DoS bound on the
        // connected_peers map). Captured by value so the event-loop task can
        // enforce the cap without holding a reference to `self`.
        let max_peers = self.peer_manager.max_peers();

        let pq_ctx = PqAndSecurityCtx {
            local_peer_id,
            topic_prefix: topic_prefix.clone(),
            quantum_p2p,
            pq_sessions,
            pending_pq_handshakes,
            banned_peers: Arc::clone(&banned_peers),
        };

        let task = tokio::spawn(async move {
            info!("Event loop task spawned, acquiring command_receiver...");
            
            // SECURITY FIX (P0-002): Handle command receiver acquisition failure gracefully
            // If receiver is not available, log error and return instead of panicking
            let mut command_rx = match command_receiver
                .write()
                .await
                .take() {
                Some(rx) => rx,
                None => {
                    error!("CRITICAL: Command receiver not available - network event loop cannot start");
                    error!("This indicates a serious initialization error - network will not function");
                    return; // Exit task gracefully instead of panicking
                }
            };
                
            info!("Command receiver acquired successfully - event loop ready");
            info!("  Receiver address in event loop: {:p}", &command_rx);
            
            let mut rate_limit_cleanup_interval = tokio::time::interval(Duration::from_secs(300));
            let mut ban_cleanup_interval = tokio::time::interval(Duration::from_secs(60));
            let mut bootstrap_reconnect_interval = tokio::time::interval(Duration::from_secs(30));
            bootstrap_reconnect_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut cached_stats_sync_interval = tokio::time::interval(Duration::from_secs(2));
            cached_stats_sync_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            info!("Network event loop STARTED - ready to process commands");

            loop {
                if !*running.read().await {
                    let _ = swarm_cmd_tx.send(SwarmCommand::Stop).await;
                    break;
                }

                tokio::select! {
                    // Use biased to ensure priority ordering
                    biased;
                    
                    // HIGHEST PRIORITY: Process network commands immediately
                    Some(cmd) = command_rx.recv() => {
                        info!("Received NetworkCommand in event loop");
                        Self::handle_command_with_channels(
                            cmd,
                            &swarm_cmd_tx,
                            &event_sender,
                            &stats,
                            &connected_peers,
                            &bandwidth_tracker,
                            &pq_ctx.banned_peers,
                            &topic_prefix,
                        ).await;
                        
                        // Process any additional pending commands before returning to select
                        while let Ok(cmd) = command_rx.try_recv() {
                            info!("Received NetworkCommand in event loop (batched)");
                            Self::handle_command_with_channels(
                                cmd,
                                &swarm_cmd_tx,
                                &event_sender,
                                &stats,
                                &connected_peers,
                                &bandwidth_tracker,
                                &pq_ctx.banned_peers,
                                &topic_prefix,
                            ).await;
                        }
                    }

                    // Process proxy requests with priority
                    Some(proxy_req) = async {
                        match &mut proxy_request_rx {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        Self::handle_proxy_request(
                            proxy_req,
                            &stats,
                            &connected_peers,
                            &bandwidth_tracker,
                            &swarm_cmd_tx,
                            (&network_id, &local_listen_addrs, &running),
                        ).await;
                    }

                    // Process swarm events with mandatory command checks to prevent starvation
                    Some(event) = swarm_event_rx.recv() => {
                        Self::handle_wrapped_swarm_event(
                            event,
                            &event_sender,
                            &stats,
                            &connected_peers,
                            &bandwidth_tracker,
                            &swarm_cmd_tx,
                            max_peers,
                            &rate_limiter,
                            &pq_ctx,
                        ).await;

                        // CRITICAL: Check for pending commands before processing more swarm events
                        // This ensures commands are never starved even with continuous heartbeats
                        while let Ok(cmd) = command_rx.try_recv() {
                            info!("Received NetworkCommand in event loop (during swarm processing)");
                            Self::handle_command_with_channels(
                                cmd,
                                &swarm_cmd_tx,
                                &event_sender,
                                &stats,
                                &connected_peers,
                                &bandwidth_tracker,
                                &pq_ctx.banned_peers,
                                &topic_prefix,
                            ).await;
                        }
                        
                        // Process up to 5 more swarm events, checking for commands between each
                        let mut batch_count = 1;
                        const MAX_SWARM_BATCH: usize = 5;
                        
                        while batch_count < MAX_SWARM_BATCH {
                            // Check commands first
                            if let Ok(cmd) = command_rx.try_recv() {
                                info!("Received NetworkCommand in event loop (interleaved)");
                                Self::handle_command_with_channels(
                                    cmd,
                                    &swarm_cmd_tx,
                                    &event_sender,
                                    &stats,
                                    &connected_peers,
                                    &bandwidth_tracker,
                                    &pq_ctx.banned_peers,
                                    &topic_prefix,
                                ).await;
                                continue; // Process more commands if available
                            }
                            
                            // Then process one swarm event if available
                            match swarm_event_rx.try_recv() {
                                Ok(event) => {
                                    Self::handle_wrapped_swarm_event(
                                        event,
                                        &event_sender,
                                        &stats,
                                        &connected_peers,
                                        &bandwidth_tracker,
                                        &swarm_cmd_tx,
                                        max_peers,
                                        &rate_limiter,
                                        &pq_ctx,
                                    ).await;
                                    batch_count += 1;
                                }
                                Err(_) => break, // No more swarm events, exit batch
                            }
                        }
                        
                        // Final command check before yielding
                        while let Ok(cmd) = command_rx.try_recv() {
                            info!("Received NetworkCommand in event loop (post-batch)");
                            Self::handle_command_with_channels(
                                cmd,
                                &swarm_cmd_tx,
                                &event_sender,
                                &stats,
                                &connected_peers,
                                &bandwidth_tracker,
                                &pq_ctx.banned_peers,
                                &topic_prefix,
                            ).await;
                        }
                        
                        // Yield to allow timers to be processed
                        tokio::task::yield_now().await;
                    }

                    // Keep NetworkProxy synchronous cached_stats fresh for /health/ready & /api/v1/node/info
                    _ = cached_stats_sync_interval.tick() => {
                        if let Some(ref cached) = proxy_cached_stats {
                            let snapshot = stats.read().await.clone();
                            *cached.write().await = snapshot;
                        }
                    }

                    // Periodic bootstrap peer reconnection if outbound/mesh peer count drops
                    _ = bootstrap_reconnect_interval.tick() => {
                        if !bootstrap_nodes_for_loop.is_empty() {
                            let current_peers = connected_peers.read().await.len();
                            let desired_min = bootstrap_nodes_for_loop.len().min(3);
                            if current_peers < desired_min {
                                debug!(
                                    "Connected peers ({}) below bootstrap floor ({}); redialing {} seed(s)",
                                    current_peers,
                                    desired_min,
                                    bootstrap_nodes_for_loop.len()
                                );
                                for addr in &bootstrap_nodes_for_loop {
                                    let _ = swarm_cmd_tx.try_send(SwarmCommand::Dial(addr.clone()));
                                }
                            }
                        }
                    }

                    // Periodic cleanups
                    _ = rate_limit_cleanup_interval.tick() => {
                        rate_limiter.cleanup();
                        let metrics = rate_limiter.metrics();
                        info!("Rate limiter metrics - Total: {}, Rejected: {}, Banned: {}",
                              metrics.total_requests, metrics.rejected_requests, metrics.banned_ips);
                    }

                    _ = ban_cleanup_interval.tick() => {
                        let now = Instant::now();
                        banned_peers.write().await.retain(|_, ban_time| *ban_time > now);
                    }
                }
            }

            info!("Network event loop stopped");
        });

        *self.network_task.write().await = Some(task);
        Ok(())
    }

    /// Handle commands using channels
    async fn handle_command_with_channels(
        cmd: NetworkCommand,
        swarm_cmd_tx: &mpsc::Sender<SwarmCommand>,
        event_sender: &mpsc::Sender<NetworkEvent>,
        stats: &Arc<RwLock<NetworkStats>>,
        connected_peers: &Arc<RwLock<HashMap<PeerId, PeerInfo>>>,
        bandwidth_tracker: &Arc<Mutex<BandwidthTracker>>,
        banned_peers: &Arc<RwLock<HashMap<PeerId, Instant>>>,
        topic_prefix: &str,
    ) {
        // Helper to broadcast a message
        async fn broadcast_message(
            message: &Message,
            swarm_cmd_tx: &mpsc::Sender<SwarmCommand>,
            stats: &Arc<RwLock<NetworkStats>>,
            bandwidth_tracker: &Arc<Mutex<BandwidthTracker>>,
            topic_prefix: &str,
        ) {
            let base_topic = match message {
                Message::Block { .. }
                | Message::NewBlock { .. }
                | Message::Blocks { .. }
                | Message::GetBlocksByHash { .. }
                | Message::GetBlocksByHeight { .. }
                | Message::CompactBlock(_)
                | Message::GetCompactBlockTxs { .. }
                | Message::CompactBlockTxs(_) => "blocks",
                Message::Transaction { .. } => "transactions",
                Message::Headers { .. } | Message::GetHeaders { .. } => "headers",
                Message::Status { .. } | Message::GetStatus => "status",
                Message::GetMempool { .. } | Message::Mempool { .. } => "mempool",
                _ => "general",
            };
            let topic = scoped_topic_hash(topic_prefix, base_topic);

            info!("📨 broadcast_message called for topic: {:?}", topic);

            if let Ok(data) = bincode::serialize(&message) {
                let data_len = data.len();
                info!("📦 Serialized message: {} bytes, sending to swarm", data_len);
                
                match swarm_cmd_tx.send(SwarmCommand::Publish(topic.clone(), data)).await {
                    Ok(_) => {
                        info!("✓ SwarmCommand::Publish sent successfully to topic: {:?}", topic);
                    }
                    Err(e) => {
                        error!("✗ Failed to send SwarmCommand::Publish: {}", e);
                    }
                }

                // Update stats
                let mut stats_guard = stats.write().await;
                stats_guard.messages_sent += 1;
                stats_guard.bytes_sent += data_len as u64;

                // Track bandwidth
                if let Ok(mut tracker) = bandwidth_tracker.lock() {
                    tracker.record_sent(data_len as u64);
                }
            } else {
                error!("✗ Failed to serialize message for broadcast");
            }
        }
        match cmd {
            NetworkCommand::ConnectToPeer(addr_str) => {
                // Parse bootstrap peer (supports peer_id@ip:port format)
                match Self::parse_bootstrap_peer(&addr_str) {
                    Ok(multiaddr) => {
                        info!("Dialing bootstrap peer: {}", multiaddr);
                        let swarm_guard = swarm_cmd_tx.send(SwarmCommand::Dial(multiaddr.clone())).await;
                        if swarm_guard.is_ok() {
                            let mut stats_guard = stats.write().await;
                            stats_guard.connection_attempts += 1;
                        } else {
                            warn!("Failed to send dial command to swarm for {}", multiaddr);
                        }
                    }
                    Err(e) => {
                        warn!("Invalid peer address format {}: {}", addr_str, e);
                        let _ = event_sender
                            .send(NetworkEvent::Error {
                                peer_id: None,
                                error: format!("Invalid address format: {}", addr_str),
                            })
                            .await;
                    }
                }
            }

            NetworkCommand::Broadcast(message) => {
                broadcast_message(&message, swarm_cmd_tx, stats, bandwidth_tracker, topic_prefix)
                    .await;
            }

            NetworkCommand::SendToPeer { peer_id, message } => {
                // Directed message envelope: `(target_peer_id_str, message)` published on scoped `"messages"`.
                // Receivers decode this tuple on `"messages"` and process it ONLY if target == local_peer_id.
                let topic = scoped_topic_hash(topic_prefix, "messages");
                if let Ok(data) = bincode::serialize(&(peer_id.to_string(), message)) {
                    let data_len = data.len() as u64;
                    let _ = swarm_cmd_tx.send(SwarmCommand::Publish(topic, data)).await;
                    let mut stats_guard = stats.write().await;
                    stats_guard.messages_sent += 1;
                    stats_guard.bytes_sent += data_len;
                    if let Ok(mut tracker) = bandwidth_tracker.lock() {
                        tracker.record_sent(data_len);
                    }
                }
            }

            NetworkCommand::AnnounceBlock {
                block,
                height,
                total_difficulty,
            } => {
                info!("📡 Received AnnounceBlock command for height {}, hash: {}", 
                    height, hex::encode(&block.hash()[..8]));
                    
                let message = Message::NewBlock {
                    block_data: bincode::serialize(&block).unwrap_or_default(),
                    height,
                    total_difficulty,
                };

                info!("📤 Broadcasting NewBlock message to gossipsub network");
                broadcast_message(&message, swarm_cmd_tx, stats, bandwidth_tracker, topic_prefix)
                    .await;
                info!("✓ Broadcast command completed");

                let mut stats_guard = stats.write().await;
                stats_guard.blocks_announced += 1;
            }

            NetworkCommand::AnnounceTransaction {
                transaction,
                fee_rate: _,
            } => {
                let message = Message::Transaction {
                    transaction: bincode::serialize(&transaction).unwrap_or_default(),
                };

                broadcast_message(&message, swarm_cmd_tx, stats, bandwidth_tracker, topic_prefix)
                    .await;

                let mut stats_guard = stats.write().await;
                stats_guard.transactions_announced += 1;
            }

            NetworkCommand::RequestHeaders {
                start_height,
                end_height,
                preferred_peer,
            } => {
                let message = Message::GetHeaders {
                    start_height,
                    end_height,
                };

                if let Some(peer_id) = preferred_peer {
                    // Handle SendToPeer directly without recursion
                    let topic = scoped_topic_hash(topic_prefix, "messages");
                    let data =
                        bincode::serialize(&(peer_id.to_string(), message)).unwrap_or_default();
                    let _ = swarm_cmd_tx.send(SwarmCommand::Publish(topic, data)).await;
                } else {
                    broadcast_message(
                        &message,
                        swarm_cmd_tx,
                        stats,
                        bandwidth_tracker,
                        topic_prefix,
                    )
                    .await;
                }
            }

            NetworkCommand::RequestBlocks {
                block_hashes,
                preferred_peer,
            } => {
                let message = Message::GetBlocksByHash { block_hashes };

                if let Some(peer_id) = preferred_peer {
                    // Handle SendToPeer directly without recursion
                    let topic = scoped_topic_hash(topic_prefix, "messages");
                    let data =
                        bincode::serialize(&(peer_id.to_string(), message)).unwrap_or_default();
                    let _ = swarm_cmd_tx.send(SwarmCommand::Publish(topic, data)).await;
                } else {
                    broadcast_message(
                        &message,
                        swarm_cmd_tx,
                        stats,
                        bandwidth_tracker,
                        topic_prefix,
                    )
                    .await;
                }
            }

            NetworkCommand::RequestBlocksByHeight {
                start_height,
                end_height,
                preferred_peer,
            } => {
                let message = Message::GetBlocksByHeight {
                    start_height,
                    end_height,
                };

                if let Some(peer_id) = preferred_peer {
                    // Handle SendToPeer directly without recursion
                    let topic = scoped_topic_hash(topic_prefix, "messages");
                    let data =
                        bincode::serialize(&(peer_id.to_string(), message)).unwrap_or_default();
                    let _ = swarm_cmd_tx.send(SwarmCommand::Publish(topic, data)).await;
                } else {
                    broadcast_message(
                        &message,
                        swarm_cmd_tx,
                        stats,
                        bandwidth_tracker,
                        topic_prefix,
                    )
                    .await;
                }
            }

            NetworkCommand::AnnounceStatus {
                version,
                height,
                best_hash,
                total_difficulty,
            } => {
                let message = Message::Status {
                    version,
                    height,
                    best_hash,
                    total_difficulty,
                    head_timestamp: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                };

                broadcast_message(
                    &message,
                    swarm_cmd_tx,
                    stats,
                    bandwidth_tracker,
                    topic_prefix,
                )
                .await;
            }

            NetworkCommand::BanPeer {
                peer_id,
                reason,
                duration,
            } => {
                let ban_duration = duration.unwrap_or(Duration::from_secs(3600));
                banned_peers
                    .write()
                    .await
                    .insert(peer_id, Instant::now() + ban_duration);
                connected_peers.write().await.remove(&peer_id);
                let _ = swarm_cmd_tx.try_send(SwarmCommand::Disconnect(peer_id));
                warn!(
                    "Banned and disconnected peer {} for {:?} (reason: {})",
                    peer_id, ban_duration, reason
                );
                let _ = event_sender.send(NetworkEvent::PeerBanned(peer_id)).await;
            }

            NetworkCommand::DisconnectPeer(peer_id) => {
                connected_peers.write().await.remove(&peer_id);
                let _ = swarm_cmd_tx.try_send(SwarmCommand::Disconnect(peer_id));
                let _ = event_sender
                    .send(NetworkEvent::PeerDisconnected(peer_id))
                    .await;
            }

            NetworkCommand::AddTrustedPeer(peer_id) => {
                let _ = event_sender
                    .send(NetworkEvent::PeerAddedToTrusted(peer_id))
                    .await;
            }

            NetworkCommand::RemoveTrustedPeer(peer_id) => {
                let _ = event_sender
                    .send(NetworkEvent::PeerRemovedFromTrusted(peer_id))
                    .await;
            }

            NetworkCommand::Start => {
                let _ = event_sender.send(NetworkEvent::Started).await;
            }

            NetworkCommand::Stop => {
                let _ = event_sender.send(NetworkEvent::Stopped).await;
            }

            _ => {
                // Handle other commands as needed
                debug!("Unhandled network command: {:?}", cmd);
            }
        }
    }

    /// Extract the IP address component from a libp2p `Multiaddr`, if present.
    ///
    /// Used to key the per-peer message rate limiter (which operates on
    /// `IpAddr`) off the remote address captured at connection time.
    fn multiaddr_to_ip(addr: &Multiaddr) -> Option<IpAddr> {
        use libp2p::multiaddr::Protocol;
        addr.iter().find_map(|proto| match proto {
            Protocol::Ip4(ip) => Some(IpAddr::V4(ip)),
            Protocol::Ip6(ip) => Some(IpAddr::V6(ip)),
            _ => None,
        })
    }

    /// Map an inbound protocol `Message` to its rate-limiting category.
    ///
    /// Outbound-resource-consuming requests (`GetBlocks`, `GetHeaders`, `GetData`) map to
    /// `BlockRequest` (tight cap), whereas inbound sync/relay responses (`Block`, `Blocks`,
    /// `BlockResponse`, `Headers`) map to `General` so honest IBD peers are never auto-banned.
    fn message_to_rate_type(message: &Message) -> MessageType {
        match message {
            Message::Transaction { .. }
            | Message::BroadcastTransaction(_)
            | Message::TransactionAnnouncement { .. } => MessageType::TransactionBroadcast,
            Message::GetBlocks(_)
            | Message::GetBlocksByHeight { .. }
            | Message::GetBlocksByHash { .. }
            | Message::GetHeaders { .. }
            | Message::GetData(_)
            | Message::GetCompactBlockTxs { .. } => MessageType::BlockRequest,
            Message::GetAddr
            | Message::Addr(_)
            | Message::GetStatus
            | Message::Status { .. }
            | Message::Version(_)
            | Message::Verack => MessageType::PeerDiscovery,
            _ => MessageType::General,
        }
    }

    /// Build deterministic bidirectional channel binding `sort(peer_a, peer_b)` so
    /// both initiator and responder bind the Hybrid X25519 + ML-KEM-1024 handshake
    /// transcript to the authenticated libp2p Noise PeerIds (defeats MitM).
    fn pq_channel_binding(a: &PeerId, b: &PeerId) -> Vec<u8> {
        let a_bytes = a.to_bytes();
        let b_bytes = b.to_bytes();
        let (first, second) = if a_bytes <= b_bytes {
            (a_bytes, b_bytes)
        } else {
            (b_bytes, a_bytes)
        };
        let mut out = Vec::with_capacity(first.len() + second.len() + 2);
        out.extend_from_slice(&first);
        out.push(b'|');
        out.extend_from_slice(&second);
        out
    }

    /// Handle wrapped swarm events
    async fn handle_wrapped_swarm_event(
        event: SwarmEventWrapper,
        event_sender: &mpsc::Sender<NetworkEvent>,
        stats: &Arc<RwLock<NetworkStats>>,
        connected_peers: &Arc<RwLock<HashMap<PeerId, PeerInfo>>>,
        bandwidth_tracker: &Arc<Mutex<BandwidthTracker>>,
        swarm_cmd_tx: &mpsc::Sender<SwarmCommand>,
        max_peers: usize,
        rate_limiter: &Arc<RateLimiter>,
        pq_ctx: &PqAndSecurityCtx,
    ) {
        match event {
            SwarmEventWrapper::ConnectionEstablished {
                peer_id,
                endpoint,
                is_inbound,
            } => {
                // W2-05: Enforce active peer bans immediately on connection
                {
                    let bans = pq_ctx.banned_peers.read().await;
                    if let Some(banned_until) = bans.get(&peer_id) {
                        if Instant::now() < *banned_until {
                            drop(bans);
                            warn!("Rejecting connection from actively banned peer {}", peer_id);
                            let _ = swarm_cmd_tx.try_send(SwarmCommand::Disconnect(peer_id));
                            return;
                        }
                    }
                }

                // DoS bound: enforce configured peer cap
                {
                    let peers = connected_peers.read().await;
                    if !peers.contains_key(&peer_id) && peers.len() >= max_peers {
                        drop(peers);
                        warn!(
                            "Peer cap reached ({} peers): rejecting new connection from {}",
                            max_peers, peer_id
                        );
                        let _ = swarm_cmd_tx.try_send(SwarmCommand::Disconnect(peer_id));
                        return;
                    }
                }

                let remote_addrs: Vec<Multiaddr> =
                    endpoint.parse::<Multiaddr>().ok().into_iter().collect();

                let peer_info = PeerInfo {
                    peer_id,
                    state: PeerState::Connected,
                    addresses: remote_addrs,
                    first_seen: Instant::now(),
                    last_seen: Instant::now(),
                    last_sent: None,
                    is_inbound,
                    protocol_version: None,
                    user_agent: None,
                    height: None,
                    best_hash: None,
                    total_difficulty: None,
                    network_info: None,
                    reputation: 0,
                    failed_attempts: 0,
                    ping_ms: None,
                    verified: false,
                    services: 0,
                    bytes_sent: 0,
                    bytes_received: 0,
                    metadata: peer::PeerMetadata::default(),
                };

                connected_peers
                    .write()
                    .await
                    .insert(peer_id, peer_info.clone());
                stats.write().await.peers_connected += 1;

                // W2-02: Automatically initiate Hybrid X25519 + NIST FIPS 203 ML-KEM-1024
                // handshake (outbound dialer initiates, bound to authenticated PeerIds).
                if !is_inbound {
                    let binding = Self::pq_channel_binding(&pq_ctx.local_peer_id, &peer_id);
                    match pq_ctx.quantum_p2p.initiate_hybrid_handshake_bound(&binding) {
                        Ok((init, pending)) => {
                            pq_ctx
                                .pending_pq_handshakes
                                .write()
                                .await
                                .insert(peer_id, pending);
                            let msg = Message::PqHandshakeInit {
                                target_peer: peer_id.to_bytes(),
                                init,
                            };
                            if let Ok(bytes) = bincode::serialize(&msg) {
                                let _ = swarm_cmd_tx.try_send(SwarmCommand::Publish(
                                    scoped_topic_hash(&pq_ctx.topic_prefix, "pq-handshake"),
                                    bytes,
                                ));
                            }
                        }
                        Err(e) => {
                            warn!(
                                "Failed to initiate Hybrid X25519+ML-KEM-1024 handshake with {}: {}",
                                peer_id, e
                            );
                        }
                    }
                }

                let _ = event_sender
                    .send(NetworkEvent::PeerConnected(peer_info))
                    .await;
                info!(
                    "Peer connected: {} at {} ({})",
                    peer_id,
                    endpoint,
                    if is_inbound { "inbound" } else { "outbound" }
                );
            }
            SwarmEventWrapper::ConnectionClosed { peer_id } => {
                connected_peers.write().await.remove(&peer_id);
                pq_ctx.pq_sessions.write().await.remove(&peer_id);
                pq_ctx.pending_pq_handshakes.write().await.remove(&peer_id);
                {
                    let mut s = stats.write().await;
                    s.peers_connected = s.peers_connected.saturating_sub(1);
                }

                let _ = event_sender
                    .send(NetworkEvent::PeerDisconnected(peer_id))
                    .await;
                info!("Peer disconnected: {}", peer_id);
            }
            SwarmEventWrapper::IncomingConnection { local_addr } => {
                debug!("Incoming connection on {}", local_addr);
            }
            SwarmEventWrapper::PqTopicSubscribed { peer_id } => {
                // Deterministic tie-breaker: lexicographically smaller PeerId initiates
                // once the peer has actually subscribed to `pq-handshake`, avoiding the
                // ConnectionEstablished pre-subscription race and duplicate inits.
                let already_active = pq_ctx.pq_sessions.read().await.contains_key(&peer_id)
                    || pq_ctx.pending_pq_handshakes.read().await.contains_key(&peer_id);
                if !already_active && pq_ctx.local_peer_id.to_bytes() < peer_id.to_bytes() {
                    let binding = Self::pq_channel_binding(&pq_ctx.local_peer_id, &peer_id);
                    match pq_ctx.quantum_p2p.initiate_hybrid_handshake_bound(&binding) {
                        Ok((init, pending)) => {
                            pq_ctx
                                .pending_pq_handshakes
                                .write()
                                .await
                                .insert(peer_id, pending);
                            let msg = Message::PqHandshakeInit {
                                target_peer: peer_id.to_bytes(),
                                init,
                            };
                            if let Ok(bytes) = bincode::serialize(&msg) {
                                let _ = swarm_cmd_tx.try_send(SwarmCommand::Publish(
                                    scoped_topic_hash(&pq_ctx.topic_prefix, "pq-handshake"),
                                    bytes,
                                ));
                            }
                        }
                        Err(e) => {
                            warn!(
                                "Failed to initiate Hybrid X25519+ML-KEM-1024 handshake with {}: {}",
                                peer_id, e
                            );
                        }
                    }
                }
            }
            SwarmEventWrapper::Message {
                peer_id,
                source_peer,
                topic,
                data,
            } => {
                // Check size BEFORE deserialization
                // Previous code deserialized first, allowing memory allocation attacks
                use crate::network::message::MessageSizeLimits;
                
                if data.len() > MessageSizeLimits::MAX_MESSAGE_SIZE {
                    warn!(
                        "Rejecting oversized message from peer {}: {} bytes > {} max",
                        peer_id,
                        data.len(),
                        MessageSizeLimits::MAX_MESSAGE_SIZE
                    );
                    
                    // Update stats for monitoring
                    stats.write().await.messages_received += 1;
                    
                    // Skip this message - return early (async function can't use continue)
                    return;
                }
                
                // Update stats (only for valid-sized messages)
                stats.write().await.messages_received += 1;
                stats.write().await.bytes_received += data.len() as u64;

                // Track bandwidth
                if let Ok(mut tracker) = bandwidth_tracker.lock() {
                    tracker.record_received(data.len() as u64);
                }

                // Prefer authenticated gossipsub author when available, falling back to relay hop.
                let origin_peer = source_peer.unwrap_or(peer_id);

                // Update peer info and capture the peer's IP for rate limiting.
                let mut peer_ip: Option<IpAddr> = None;
                if let Some(peer_info) = connected_peers.write().await.get_mut(&peer_id) {
                    peer_info.metadata.transactions_received += 1;
                    peer_info.last_seen = Instant::now();
                    peer_ip = peer_info.addresses.iter().find_map(Self::multiaddr_to_ip);
                }

                // Decode directed `(target_peer_id, Message)` envelopes on scoped `"messages"` topic
                let expected_messages_topic = scoped_topic_name(&pq_ctx.topic_prefix, "messages");
                let decoded_message: Option<Message> = if topic == expected_messages_topic {
                    match crate::network::message::bincode_deserialize_bounded::<(String, Message)>(
                        &data,
                        MessageSizeLimits::MAX_MESSAGE_SIZE,
                    ) {
                        Ok((target_peer_str, inner_msg)) => {
                            if target_peer_str == pq_ctx.local_peer_id.to_string() {
                                Some(inner_msg)
                            } else {
                                // Directed to another peer in the mesh; ignore cleanly.
                                None
                            }
                        }
                        Err(_) => crate::network::message::bincode_deserialize_bounded::<Message>(
                            &data,
                            MessageSizeLimits::MAX_MESSAGE_SIZE,
                        )
                        .ok(),
                    }
                } else {
                    crate::network::message::bincode_deserialize_bounded::<Message>(
                        &data,
                        MessageSizeLimits::MAX_MESSAGE_SIZE,
                    )
                    .ok()
                };

                // NOW SAFE: Bounded deserialization after size validation (W2-07)
                if let Some(message) = decoded_message {
                    // SECURITY FIX [R5-88]: Per-peer, per-message-type rate limiting.
                    if let Some(ip) = peer_ip {
                        let msg_type = Self::message_to_rate_type(&message);
                        if let Err(e) = rate_limiter.check_message(ip, msg_type) {
                            warn!(
                                "Dropping {:?} message from peer {} ({}): rate limited: {}",
                                msg_type, peer_id, ip, e
                            );
                            if matches!(e, RateLimitError::IpBanned(..)) {
                                let _ = swarm_cmd_tx.try_send(SwarmCommand::Disconnect(peer_id));
                            }
                            return;
                        }
                    }
                    match message {
                        Message::Transaction { transaction } => {
                            match crate::network::message::bincode_deserialize_bounded::<Transaction>(
                                &transaction,
                                MessageSizeLimits::MAX_TRANSACTION_SIZE,
                            ) {
                                Ok(tx) => {
                                    trace!("Dispatching transaction from peer {}", peer_id);
                                    let _ = event_sender.send(NetworkEvent::NewTransaction {
                                        transaction: tx,
                                        fee_rate: 1000, // Recomputed from UTXO set downstream
                                        from_peer: Some(peer_id),
                                    }).await;
                                }
                                Err(e) => {
                                    warn!("Failed to deserialize transaction from peer {}: {}", peer_id, e);
                                }
                            }
                        }
                        Message::Block(block) => {
                            trace!("Dispatching block from peer {}", peer_id);
                            let _ = event_sender.send(NetworkEvent::NewBlock {
                                block: block.clone(),
                                height: block.height(),
                                total_difficulty: 1, // Will be calculated by chain
                                from_peer: Some(peer_id),
                            }).await;
                        }
                        Message::NewBlock { block_data, height, total_difficulty } => {
                            match crate::network::message::bincode_deserialize_bounded::<Block>(
                                &block_data,
                                MessageSizeLimits::MAX_BLOCK_SIZE,
                            ) {
                                Ok(block) => {
                                    trace!("Dispatching new block announcement from peer {}", peer_id);
                                    let _ = event_sender.send(NetworkEvent::NewBlock {
                                        block,
                                        height,
                                        total_difficulty,
                                        from_peer: Some(peer_id),
                                    }).await;
                                }
                                Err(e) => {
                                    warn!("Failed to deserialize block from peer {}: {}", peer_id, e);
                                }
                            }
                        }
                        Message::CompactBlock(compact_block) => {
                            trace!("Received compact block from peer {}", peer_id);

                            // W2-01: Verify header Proof-of-Work BEFORE doing any
                            // compact-block decompression or full-block requests!
                            if !compact_block.header.meets_target() {
                                warn!(
                                    "Dropping CompactBlock from peer {}: header fails PoW target",
                                    peer_id
                                );
                                return;
                            }

                            let decoder =
                                crate::network::compact_block::CompactBlockDecoder::new(0, 0, &[]);
                            match decoder.decode(&compact_block, &[]) {
                                Ok(block) => {
                                    let height = block.height();
                                    trace!(
                                        "Reconstructed compact block from peer {} ({} txs, fully prefilled)",
                                        peer_id,
                                        block.transactions().len()
                                    );
                                    let _ = event_sender
                                        .send(NetworkEvent::NewBlock {
                                            block,
                                            height,
                                            total_difficulty: 1,
                                            from_peer: Some(peer_id),
                                        })
                                        .await;
                                }
                                Err(e) => {
                                    // Do NOT broadcast GetBlocksByHash to gossipsub (prevents
                                    // gossip amplification); only log and let sync request cleanly.
                                    debug!(
                                        "Compact block {} from peer {} could not be reconstructed locally ({})",
                                        hex::encode(&compact_block.header.hash()[..8]),
                                        peer_id,
                                        e,
                                    );
                                }
                            }
                        }
                        Message::GetCompactBlockTxs { short_ids } => {
                            trace!(
                                "Received request for {} missing transactions from peer {}",
                                short_ids.len(),
                                peer_id
                            );
                            // No mempool reference is available at this network layer.
                            // Forward to the event bus (same path used for GetData /
                            // GetMempool) so a higher layer with mempool access can
                            // respond, rather than silently discarding the request.
                            let _ = event_sender
                                .send(NetworkEvent::MessageReceived {
                                    peer_id,
                                    message: Message::GetCompactBlockTxs { short_ids },
                                })
                                .await;
                        }
                        Message::CompactBlockTxs(transactions) => {
                            trace!(
                                "Received {} missing transactions from peer {}",
                                transactions.len(),
                                peer_id
                            );
                            let _ = event_sender
                                .send(NetworkEvent::MessageReceived {
                                    peer_id,
                                    message: Message::CompactBlockTxs(transactions),
                                })
                                .await;
                        }
                        Message::PqHandshakeInit { target_peer, init } => {
                            if target_peer == pq_ctx.local_peer_id.to_bytes() {
                                // Use libp2p-authenticated message author (not gossipsub relay hop)
                                // so channel binding matches the initiator even over multi-hop mesh.
                                let author_peer = source_peer.unwrap_or(peer_id);
                                let binding =
                                    Self::pq_channel_binding(&pq_ctx.local_peer_id, &author_peer);
                                match pq_ctx
                                    .quantum_p2p
                                    .respond_hybrid_handshake_bound(&init, &binding)
                                {
                                    Ok((response, session)) => {
                                        pq_ctx.pq_sessions.write().await.insert(author_peer, session);
                                        let reply = Message::PqHandshakeResponse {
                                            target_peer: author_peer.to_bytes(),
                                            response,
                                        };
                                        if let Ok(bytes) = bincode::serialize(&reply) {
                                            let _ = swarm_cmd_tx.try_send(SwarmCommand::Publish(
                                                scoped_topic_hash(&pq_ctx.topic_prefix, "pq-handshake"),
                                                bytes,
                                            ));
                                        }
                                        info!(
                                            "Established Hybrid X25519+ML-KEM-1024 session with peer {} (responder)",
                                            author_peer
                                        );
                                    }
                                    Err(e) => {
                                        warn!(
                                            "Hybrid PQ handshake init from {} failed verification: {}",
                                            author_peer, e
                                        );
                                    }
                                }
                            }
                        }
                        Message::PqHandshakeResponse {
                            target_peer,
                            response,
                        } => {
                            if target_peer == pq_ctx.local_peer_id.to_bytes() {
                                let author_peer = source_peer.unwrap_or(peer_id);
                                let pending =
                                    pq_ctx.pending_pq_handshakes.write().await.remove(&author_peer);
                                if let Some(pending) = pending {
                                    let binding =
                                        Self::pq_channel_binding(&pq_ctx.local_peer_id, &author_peer);
                                    match pq_ctx.quantum_p2p.complete_hybrid_handshake_bound(
                                        pending, &response, &binding,
                                    ) {
                                        Ok(session) => {
                                            pq_ctx
                                                .pq_sessions
                                                .write()
                                                .await
                                                .insert(author_peer, session);
                                            info!(
                                                "Established Hybrid X25519+ML-KEM-1024 session with peer {} (initiator)",
                                                author_peer
                                            );
                                        }
                                        Err(e) => {
                                            warn!(
                                                "Hybrid PQ handshake response from {} failed verification: {}",
                                                author_peer, e
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        Message::PqEncryptedFrame { target_peer, frame } => {
                            if target_peer == pq_ctx.local_peer_id.to_bytes() {
                                let author_peer = source_peer.unwrap_or(peer_id);
                                let decrypted = {
                                    let mut sessions = pq_ctx.pq_sessions.write().await;
                                    sessions
                                        .get_mut(&author_peer)
                                        .map(|s| s.decrypt_frame(&frame))
                                };
                                match decrypted {
                                    Some(Ok(plaintext)) => {
                                        if let Ok(inner) =
                                            crate::network::message::bincode_deserialize_bounded::<Message>(
                                                &plaintext,
                                                MessageSizeLimits::MAX_MESSAGE_SIZE,
                                            )
                                        {
                                            let _ = event_sender
                                                .send(NetworkEvent::MessageReceived {
                                                    peer_id,
                                                    message: inner,
                                                })
                                                .await;
                                        }
                                    }
                                    Some(Err(e)) => {
                                        warn!(
                                            "Rejected invalid/replayed PQ encrypted frame from {}: {}",
                                            peer_id, e
                                        );
                                    }
                                    None => {
                                        debug!(
                                            "Ignoring PQ encrypted frame from {} (no active session)",
                                            peer_id
                                        );
                                    }
                                }
                            }
                        }
                        Message::Status {
                            version,
                            height,
                            best_hash,
                            total_difficulty,
                            head_timestamp: _,
                        } => {
                            let _ = event_sender
                                .send(NetworkEvent::PeerStatus {
                                    peer_id: origin_peer,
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
                            let mut decoded = Vec::with_capacity(headers.len());
                            for raw in headers {
                                if let Ok(h) =
                                    crate::network::message::bincode_deserialize_bounded::<
                                        supernova_core::types::block::BlockHeader,
                                    >(&raw, 1024)
                                {
                                    decoded.push(h);
                                }
                            }
                            if !decoded.is_empty() {
                                let _ = event_sender
                                    .send(NetworkEvent::BlockHeaders {
                                        headers: decoded,
                                        total_difficulty,
                                        from_peer: Some(origin_peer),
                                    })
                                    .await;
                            }
                        }
                        Message::Blocks { blocks } => {
                            let mut decoded = Vec::with_capacity(blocks.len());
                            for raw in blocks {
                                if let Ok(b) =
                                    crate::network::message::bincode_deserialize_bounded::<Block>(
                                        &raw,
                                        MessageSizeLimits::MAX_BLOCK_SIZE,
                                    )
                                {
                                    decoded.push(b);
                                }
                            }
                            if !decoded.is_empty() {
                                let _ = event_sender
                                    .send(NetworkEvent::BlocksReceived {
                                        blocks: decoded,
                                        total_difficulty: 0,
                                        from_peer: Some(origin_peer),
                                    })
                                    .await;
                            }
                        }
                        _ => {
                            // For other message types (GetHeaders, GetBlocksByHash,
                            // GetBlocksByHeight, GetStatus), route with authentic origin_peer.
                            let _ = event_sender
                                .send(NetworkEvent::MessageReceived {
                                    peer_id: origin_peer,
                                    message,
                                })
                                .await;
                        }
                    }
                }
            }
            SwarmEventWrapper::Discovered { peers } => {
                for peer_id in peers {
                    debug!("Discovered peer: {}", peer_id);
                }
            }
        }
    }

    /// Handle proxy requests from the API layer
    async fn handle_proxy_request(
        request: crate::network::network_proxy::ProxyRequest,
        stats: &Arc<RwLock<NetworkStats>>,
        connected_peers: &Arc<RwLock<HashMap<PeerId, PeerInfo>>>,
        bandwidth_tracker: &Arc<Mutex<BandwidthTracker>>,
        swarm_cmd_tx: &mpsc::Sender<SwarmCommand>,
        local_meta: (&str, &[String], &Arc<RwLock<bool>>),
    ) {
        use crate::network::network_proxy::ProxyRequest;

        let (network_id, local_listen_addrs, running) = local_meta;

        match request {
            ProxyRequest::GetNetworkInfo(tx) => {
                let ((upload_rate, download_rate), bytes_sent, bytes_received) = bandwidth_tracker
                    .lock()
                    .map(|tracker| {
                        (
                            tracker.get_rates(60),
                            tracker.bytes_sent,
                            tracker.bytes_received,
                        )
                    })
                    .unwrap_or(((0.0, 0.0), 0, 0));

                let peers_guard = connected_peers.read().await;
                let peer_count = peers_guard.len();
                let inbound_count = peers_guard.values().filter(|peer| peer.is_inbound).count();
                let outbound_count = peer_count.saturating_sub(inbound_count);

                let ping_times: Vec<f64> = peers_guard
                    .values()
                    .filter_map(|peer| peer.ping_ms.map(|ms| ms as f64))
                    .collect();
                let avg_ping_time = if !ping_times.is_empty() {
                    ping_times.iter().sum::<f64>() / ping_times.len() as f64
                } else {
                    0.0
                };
                drop(peers_guard);

                let is_listening = *running.read().await;
                let local_addresses = local_listen_addrs
                    .iter()
                    .map(|addr| crate::api::types::NetworkAddress {
                        address: addr.clone(),
                        port: 0,
                        score: 0,
                    })
                    .collect();

                let info = NetworkInfo {
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    protocol_version: 1,
                    connections: peer_count as u32,
                    inbound_connections: inbound_count as u32,
                    outbound_connections: outbound_count as u32,
                    network: network_id.to_string(),
                    is_listening,
                    accepts_incoming: is_listening,
                    local_addresses,
                    external_ip: None,
                    network_stats: crate::api::types::NetworkStats {
                        total_bytes_sent: bytes_sent,
                        total_bytes_received: bytes_received,
                        upload_rate,
                        download_rate,
                        ping_time: avg_ping_time,
                    },
                };

                let _ = tx.send(Ok(info));
            }
            ProxyRequest::GetConnectionCount(tx) => {
                let peers_guard = connected_peers.read().await;
                let total = peers_guard.len();
                let inbound = peers_guard.values().filter(|peer| peer.is_inbound).count();
                let outbound = total.saturating_sub(inbound);
                let _ = tx.send(Ok(ConnectionCount {
                    total: total as u32,
                    inbound: inbound as u32,
                    outbound: outbound as u32,
                }));
            }
            ProxyRequest::GetStats(tx) => {
                let stats_copy = stats.read().await.clone();
                let _ = tx.send(stats_copy);
            }
            ProxyRequest::PeerCount(tx) => {
                let count = connected_peers.read().await.len();
                let _ = tx.send(count);
            }
            ProxyRequest::GetPeers(tx) => {
                let peers: Vec<crate::api::types::PeerInfo> = connected_peers
                    .read()
                    .await
                    .iter()
                    .enumerate()
                    .map(|(idx, (peer_id, info))| crate::api::types::PeerInfo {
                        id: idx as u64,
                        address: peer_id.to_string(),
                        direction: if info.is_inbound { "inbound".to_string() } else { "outbound".to_string() },
                        connected_time: info.last_seen.elapsed().as_secs(),
                        last_send: info.last_sent.map(|t| t.elapsed().as_secs()).unwrap_or(0),
                        last_recv: info.last_seen.elapsed().as_secs(),
                        bytes_sent: info.bytes_sent,
                        bytes_received: info.bytes_received,
                        ping_time: info.ping_ms.map(|ms| ms as f64),
                        version: info.protocol_version.unwrap_or(0).to_string(),
                        user_agent: info.user_agent.clone().unwrap_or_else(|| "unknown".to_string()),
                        height: info.height.unwrap_or(0),
                        services: "1".to_string(),
                        banned: false, // Would check banned_peers if needed
                        reputation_score: 1.0, // Default good reputation
                    })
                    .collect();

                let _ = tx.send(Ok(peers));
            }
            ProxyRequest::GetPeer(peer_id_str, tx) => {
                let found = connected_peers
                    .read()
                    .await
                    .iter()
                    .enumerate()
                    .find(|(_, (peer_id, _))| peer_id.to_string() == peer_id_str)
                    .map(|(idx, (peer_id, info))| crate::api::types::PeerInfo {
                        id: idx as u64,
                        address: peer_id.to_string(),
                        direction: if info.is_inbound {
                            "inbound".to_string()
                        } else {
                            "outbound".to_string()
                        },
                        connected_time: info.last_seen.elapsed().as_secs(),
                        last_send: info.last_sent.map(|t| t.elapsed().as_secs()).unwrap_or(0),
                        last_recv: info.last_seen.elapsed().as_secs(),
                        bytes_sent: info.bytes_sent,
                        bytes_received: info.bytes_received,
                        ping_time: info.ping_ms.map(|ms| ms as f64),
                        version: info.protocol_version.unwrap_or(0).to_string(),
                        user_agent: info
                            .user_agent
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string()),
                        height: info.height.unwrap_or(0),
                        services: "1".to_string(),
                        banned: false,
                        reputation_score: 1.0,
                    });

                let _ = tx.send(Ok(found));
            }
            ProxyRequest::AddPeer(address, _permanent, tx) => match address.parse::<Multiaddr>() {
                Ok(addr) => match swarm_cmd_tx.send(SwarmCommand::Dial(addr)).await {
                    Ok(()) => {
                        let _ = tx.send(Ok(PeerAddResponse {
                            success: true,
                            peer_id: None,
                            error: None,
                        }));
                    }
                    Err(e) => {
                        let _ = tx.send(Ok(PeerAddResponse {
                            success: false,
                            peer_id: None,
                            error: Some(format!("Failed to queue dial command: {}", e)),
                        }));
                    }
                },
                Err(e) => {
                    let _ = tx.send(Ok(PeerAddResponse {
                        success: false,
                        peer_id: None,
                        error: Some(format!("Invalid multiaddress '{}': {}", address, e)),
                    }));
                }
            },
            ProxyRequest::RemovePeer(peer_id_str, tx) => match peer_id_str.parse::<PeerId>() {
                Ok(peer_id) => {
                    let _ = swarm_cmd_tx.send(SwarmCommand::Disconnect(peer_id)).await;
                    let removed = connected_peers.write().await.remove(&peer_id).is_some();
                    let _ = tx.send(Ok(removed));
                }
                Err(e) => {
                    let err: Box<dyn Error + Send> = Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("Invalid peer ID '{}': {}", peer_id_str, e),
                    ));
                    let _ = tx.send(Err(err));
                }
            },
            ProxyRequest::GetBandwidthUsage(_period, tx) => {
                let (upload_rate, download_rate) = bandwidth_tracker
                    .lock()
                    .map(|tracker| tracker.get_rates(60))
                    .unwrap_or((0.0, 0.0));

                let usage = crate::api::types::BandwidthUsage {
                    total_sent: stats.read().await.bytes_sent,
                    total_received: stats.read().await.bytes_received,
                    upload_rate,
                    download_rate,
                    peak_upload_rate: upload_rate, // Simplified: use current as peak
                    peak_download_rate: download_rate,
                };

                let _ = tx.send(Ok(usage));
            }
            ProxyRequest::UpdateStats(new_stats) => {
                *stats.write().await = new_stats;
            }
            ProxyRequest::IsSyncing(tx) => {
                // Simple implementation - could be enhanced with actual sync state
                let _ = tx.send(false);
            }
        }
    }

    /// Get network statistics
    pub async fn get_stats(&self) -> NetworkStats {
        self.stats.read().await.clone()
    }

    /// Get peer count
    pub async fn get_peer_count(&self) -> usize {
        self.connected_peers.read().await.len()
    }

    /// Get peer count (alias for get_peer_count)
    pub async fn peer_count(&self) -> usize {
        self.get_peer_count().await
    }

    /// Stop the network cleanly, including signalling the OS swarm thread to exit (SM-NODE-06)
    pub async fn stop(&self) -> Result<(), Box<dyn Error>> {
        let mut running = self.running.write().await;
        *running = false;
        drop(running);

        // Signal the dedicated OS swarm thread to exit and release its listening TCP socket
        if let Some(tx) = self.swarm_cmd_tx.write().await.take() {
            let _ = tx.try_send(SwarmCommand::Stop);
        }

        // Stop the network task
        if let Some(task) = self.network_task.write().await.take() {
            task.abort();
        }

        // Clear the swarm & PQ sessions
        *self.swarm.write().await = None;
        self.pq_sessions.write().await.clear();

        // Send stopped event
        let _ = self.event_sender.send(NetworkEvent::Stopped).await;

        info!("P2P network stopped");
        Ok(())
    }

    /// Set challenge difficulty for Sybil protection
    pub fn set_challenge_difficulty(&mut self, difficulty: u8) {
        if difficulty > 0 && difficulty <= 24 {
            self.challenge_difficulty = difficulty;
            info!(
                "Identity verification challenge difficulty set to {}",
                difficulty
            );
        } else {
            warn!(
                "Invalid challenge difficulty: {}, keeping current setting: {}",
                difficulty, self.challenge_difficulty
            );
        }
    }

    /// Enable or disable identity verification requirement
    pub fn set_require_verification(&mut self, require: bool) {
        self.require_identity_verification = require;
        info!(
            "Identity verification requirement {}",
            if require { "enabled" } else { "disabled" }
        );
    }

    /// Generate a new identity verification challenge for a peer
    pub async fn generate_challenge(&self, peer_id: &PeerId) -> IdentityChallenge {
        // Use the identity verification system to create a challenge
        let challenge = self.identity_system.create_challenge(peer_id).await;

        // Convert to our IdentityChallenge type
        IdentityChallenge {
            challenge: challenge.nonce.to_vec(),
            difficulty: challenge.difficulty,
            issued_at: challenge.created_at,
            timeout: challenge.expires_in,
        }
    }

    /// Verify a challenge response
    pub async fn verify_challenge(&self, peer_id: &PeerId, solution: &[u8]) -> bool {
        // Use the identity verification system to verify the challenge
        self.identity_system
            .verify_challenge(peer_id, solution)
            .await
    }

    /// Check if a peer has been verified
    pub async fn is_peer_verified(&self, peer_id: &PeerId) -> bool {
        self.identity_system.is_verified(peer_id).await
    }

    /// Get network info for API
    pub async fn get_network_info(&self) -> Result<NetworkInfo, Box<dyn Error>> {
        let stats = self.get_stats().await;
        let bandwidth = self.bandwidth_tracker.lock().map_err(|e| {
            Box::<dyn Error>::from(format!("Bandwidth tracker lock poisoned: {}", e))
        })?;
        let rates = bandwidth.get_rates(60);
        let (bytes_sent, bytes_received) = (bandwidth.bytes_sent, bandwidth.bytes_received);

        // Collect information from connected peers
        let connected_peers = self.connected_peers.read().await;
        let peer_count = connected_peers.len();

        // Determine if we're listening
        let swarm_guard = self.swarm.read().await;
        let listening = if let Some(swarm) = swarm_guard.as_ref() {
            !swarm.listeners().collect::<Vec<_>>().is_empty()
        } else {
            false
        };

        // Lock swarm to collect local addresses
        let swarm_guard = self.swarm.read().await;
        let local_addresses = if let Some(swarm) = swarm_guard.as_ref() {
            swarm
                .listeners()
                .map(|addr| crate::api::types::NetworkAddress {
                    address: addr.to_string(),
                    port: 0, // Port will be extracted from the address string in practice
                    score: 0,
                })
                .collect()
        } else {
            vec![]
        };
        drop(swarm_guard);

        // Try to detect external IP from connected peers
        let external_ip = self.detect_external_ip(&connected_peers).await;

        // Calculate average ping time from connected peers
        let ping_times: Vec<f64> = connected_peers
            .values()
            .filter_map(|peer| peer.ping_ms.map(|ms| ms as f64))
            .collect();

        let avg_ping_time = if !ping_times.is_empty() {
            ping_times.iter().sum::<f64>() / ping_times.len() as f64
        } else {
            0.0
        };

        // Count connections by direction
        let inbound_count = connected_peers
            .values()
            .filter(|peer| peer.is_inbound)
            .count();
        let outbound_count = peer_count - inbound_count;

        Ok(NetworkInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: 1,
            connections: peer_count as u32,
            inbound_connections: inbound_count as u32,
            outbound_connections: outbound_count as u32,
            network: self.network_id.clone(),
            is_listening: listening,
            accepts_incoming: listening,
            local_addresses,
            external_ip,
            network_stats: crate::api::types::NetworkStats {
                total_bytes_sent: bytes_sent,
                total_bytes_received: bytes_received,
                upload_rate: rates.0,
                download_rate: rates.1,
                ping_time: avg_ping_time,
            },
        })
    }

    /// Detect external IP from connected peers
    async fn detect_external_ip(
        &self,
        connected_peers: &HashMap<PeerId, PeerInfo>,
    ) -> Option<String> {
        // Try to infer external IP from peer connections
        // In a real P2P network, peers often report what IP they see us as
        for peer in connected_peers.values() {
            // If we have inbound connections, use the first valid IP we find
            if peer.is_inbound {
                for addr in &peer.addresses {
                    if let Some(ip) = extract_ip_from_multiaddr(addr) {
                        // Filter out local/private IPs
                        match ip {
                            IpAddr::V4(ipv4) => {
                                if !ipv4.is_private() && !ipv4.is_loopback() {
                                    return Some(ip.to_string());
                                }
                            }
                            IpAddr::V6(ipv6) => {
                                if !ipv6.is_loopback() && !ipv6.is_unspecified() {
                                    return Some(ip.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// Get connection count for API
    pub async fn get_connection_count(&self) -> Result<ConnectionCount, Box<dyn Error>> {
        let stats = self.get_stats().await;

        Ok(ConnectionCount {
            total: (stats.inbound_connections + stats.outbound_connections) as u32,
            inbound: stats.inbound_connections as u32,
            outbound: stats.outbound_connections as u32,
        })
    }

    /// Get peers for API
    pub async fn get_peers(&self) -> Result<Vec<crate::api::types::PeerInfo>, Box<dyn Error>> {
        let peers = self.peer_manager.get_connected_peers().await;

        let mut api_peers = Vec::new();
        for (idx, peer_info) in peers.into_iter().enumerate() {
            let api_peer = crate::api::types::PeerInfo {
                id: idx as u64, // Use index as numeric ID
                address: if let Some(addr) = peer_info.addresses.first() {
                    addr.to_string()
                } else {
                    peer_info.peer_id.to_string()
                },
                direction: if peer_info.is_inbound {
                    "inbound".to_string()
                } else {
                    "outbound".to_string()
                },
                connected_time: peer_info.first_seen.elapsed().as_secs(),
                last_send: peer_info
                    .last_sent
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0),
                last_recv: peer_info.last_seen.elapsed().as_secs(),
                bytes_sent: peer_info.bytes_sent,
                bytes_received: peer_info.bytes_received,
                ping_time: peer_info.ping_ms.map(|ms| ms as f64),
                version: peer_info.protocol_version.unwrap_or(0).to_string(),
                user_agent: peer_info
                    .user_agent
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                height: peer_info.height.unwrap_or(0),
                services: self.format_service_flags(peer_info.services),
                banned: matches!(peer_info.state, PeerState::Banned),
                reputation_score: peer_info.reputation as f64,
            };
            api_peers.push(api_peer);
        }

        Ok(api_peers)
    }

    /// Get specific peer for API
    pub async fn get_peer(
        &self,
        peer_id: &str,
    ) -> Result<Option<crate::api::types::PeerInfo>, Box<dyn Error>> {
        // Parse peer ID
        let peer_id = peer_id
            .parse::<PeerId>()
            .map_err(|e| format!("Invalid peer ID: {}", e))?;

        let connected_peers = self.connected_peers.read().await;
        if let Some(peer_info) = connected_peers.get(&peer_id) {
            // Generate a numeric ID based on peer_id hash
            let id = {
                let hash = &peer_info.peer_id.to_bytes()[..8];
                u64::from_be_bytes(hash.try_into().unwrap_or([0; 8]))
            };

            let api_peer = crate::api::types::PeerInfo {
                id,
                address: if let Some(addr) = peer_info.addresses.first() {
                    addr.to_string()
                } else {
                    peer_info.peer_id.to_string()
                },
                direction: if peer_info.is_inbound {
                    "inbound".to_string()
                } else {
                    "outbound".to_string()
                },
                connected_time: peer_info.first_seen.elapsed().as_secs(),
                last_send: peer_info
                    .last_sent
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0),
                last_recv: peer_info.last_seen.elapsed().as_secs(),
                bytes_sent: peer_info.bytes_sent,
                bytes_received: peer_info.bytes_received,
                ping_time: peer_info.ping_ms.map(|ms| ms as f64),
                version: peer_info.protocol_version.unwrap_or(0).to_string(),
                user_agent: peer_info
                    .user_agent
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                height: peer_info.height.unwrap_or(0),
                services: self.format_service_flags(peer_info.services),
                banned: matches!(peer_info.state, PeerState::Banned),
                reputation_score: peer_info.reputation as f64,
            };

            Ok(Some(api_peer))
        } else {
            Ok(None)
        }
    }

    /// Format service flags for display
    fn format_service_flags(&self, services: u64) -> String {
        let mut flags = Vec::new();

        // Common Bitcoin-style service flags
        if services & 0x01 != 0 {
            flags.push("NETWORK");
        }
        if services & 0x02 != 0 {
            flags.push("GETUTXO");
        }
        if services & 0x04 != 0 {
            flags.push("BLOOM");
        }
        if services & 0x08 != 0 {
            flags.push("WITNESS");
        }
        if services & 0x400 != 0 {
            flags.push("NETWORK_LIMITED");
        }

        // Supernova-specific flags
        if services & 0x1000 != 0 {
            flags.push("QUANTUM");
        }
        if services & 0x2000 != 0 {
            flags.push("LIGHTNING");
        }
        if services & 0x4000 != 0 {
            flags.push("ENVIRONMENTAL");
        }

        flags.join(",")
    }

    /// Add peer for API
    pub async fn add_peer(
        &self,
        address: &str,
        _permanent: bool,
    ) -> Result<PeerAddResponse, Box<dyn Error>> {
        // Parse the multiaddress
        let addr: Multiaddr = address
            .parse()
            .map_err(|e| format!("Invalid address format: {}", e))?;

        // Attempt to dial the peer
        let mut swarm_guard = self.swarm.write().await;
        if let Some(swarm) = swarm_guard.as_mut() {
            match swarm.dial(addr.clone()) {
                Ok(_) => {
                    debug!("Initiated connection to {}", address);

                    // Update stats
                    let mut stats = self.stats.write().await;
                    stats.connection_attempts += 1;

                    Ok(PeerAddResponse {
                        success: true,
                        error: None,
                        peer_id: None, // Will be filled when connection is established
                    })
                }
                Err(e) => {
                    warn!("Failed to dial {}: {}", address, e);
                    Ok(PeerAddResponse {
                        success: false,
                        error: Some(format!("Failed to initiate connection: {}", e)),
                        peer_id: None,
                    })
                }
            }
        } else {
            Ok(PeerAddResponse {
                success: false,
                error: Some("Network not initialized".to_string()),
                peer_id: None,
            })
        }
    }

    /// Remove peer for API
    pub async fn remove_peer(&self, peer_id: &str) -> Result<bool, Box<dyn Error>> {
        // Parse peer ID
        let peer_id = peer_id
            .parse::<PeerId>()
            .map_err(|e| format!("Invalid peer ID: {}", e))?;

        // Check if peer exists
        let peer_exists = self.connected_peers.read().await.contains_key(&peer_id);

        if peer_exists {
            // Disconnect from the peer
            let mut swarm_guard = self.swarm.write().await;
            if let Some(_swarm) = swarm_guard.as_mut() {
                // In a full implementation, we would have a way to disconnect specific peers
                // For now, we'll just remove them from our tracking
                debug!("Disconnecting from peer {}", peer_id);
            }

            // Remove from connected peers
            self.connected_peers.write().await.remove(&peer_id);

            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Get bandwidth usage for API
    pub async fn get_bandwidth_usage(&self, period: u64) -> Result<BandwidthUsage, Box<dyn Error>> {
        let bandwidth = self.bandwidth_tracker.lock().map_err(|e| {
            Box::<dyn Error>::from(format!("Bandwidth tracker lock poisoned: {}", e))
        })?;
        let (upload_rate, download_rate) = bandwidth.get_rates(period);

        Ok(BandwidthUsage {
            total_sent: bandwidth.bytes_sent,
            total_received: bandwidth.bytes_received,
            upload_rate,
            download_rate,
            peak_upload_rate: upload_rate, // For now, use current rate as peak
            peak_download_rate: download_rate, // For now, use current rate as peak
        })
    }

    /// Ban a peer for misbehavior
    pub async fn ban_peer(&self, peer_id: &PeerId, reason: &str, duration: Option<Duration>) {
        let ban_until = Instant::now() + duration.unwrap_or(BAN_DURATION);

        // Add to banned peers
        self.banned_peers.write().await.insert(*peer_id, ban_until);

        // Remove from connected peers
        self.connected_peers.write().await.remove(peer_id);

        // Update stats
        let mut stats = self.stats.write().await;
        stats.peers_banned += 1;

        warn!(
            "Banned peer {} for {}: duration {:?}",
            peer_id, reason, duration
        );
    }

    /// Check if a peer is banned
    pub async fn is_peer_banned(&self, peer_id: &PeerId) -> bool {
        let banned_peers = self.banned_peers.read().await;
        if let Some(ban_until) = banned_peers.get(peer_id) {
            Instant::now() < *ban_until
        } else {
            false
        }
    }

    /// Clean up expired bans
    pub async fn cleanup_expired_bans(&self) {
        let now = Instant::now();
        let mut banned_peers = self.banned_peers.write().await;
        banned_peers.retain(|_, ban_until| now < *ban_until);
    }

    /// Get connected peer IDs
    pub async fn get_connected_peer_ids(&self) -> Vec<PeerId> {
        self.connected_peers.read().await.keys().cloned().collect()
    }

    /// Update peer information
    pub async fn update_peer_info(&self, peer_id: &PeerId, height: u64, best_hash: [u8; 32]) {
        let mut connected_peers = self.connected_peers.write().await;
        if let Some(peer_info) = connected_peers.get_mut(peer_id) {
            peer_info.height = Some(height);
            peer_info.best_hash = Some(best_hash);
            peer_info.last_seen = Instant::now();
        }
    }

    /// Send ping to all connected peers
    pub async fn ping_peers(&self) {
        let peer_ids: Vec<PeerId> = self.connected_peers.read().await.keys().cloned().collect();

        for peer_id in peer_ids {
            let ping_message = Message::Ping(rand::random::<u64>());

            // Send ping message
            Self::send_to_peer_static(
                peer_id,
                ping_message,
                &self.swarm,
                &self.stats,
                &self.bandwidth_tracker,
            )
            .await;
        }
    }

    /// Handle incoming ping
    pub async fn handle_ping(&self, peer_id: &PeerId, nonce: u64) {
        let pong_message = Message::Pong(nonce);

        // Send pong response
        Self::send_to_peer_static(
            *peer_id,
            pong_message,
            &self.swarm,
            &self.stats,
            &self.bandwidth_tracker,
        )
        .await;
    }

    /// Handle incoming pong
    pub async fn handle_pong(&self, peer_id: &PeerId, nonce: u64) {
        // Update peer latency
        if let Some(peer_info) = self.connected_peers.write().await.get_mut(peer_id) {
            // In a real implementation, we'd calculate latency based on ping timestamp
            peer_info.ping_ms = Some(50); // Placeholder
            peer_info.last_seen = Instant::now();
        }

        debug!("Received pong from {} with nonce {}", peer_id, nonce);
    }

    /// Static method to broadcast a message
    async fn broadcast_message_static(
        message: Message,
        _swarm: &Arc<RwLock<Option<Swarm<SupernovaBehaviour>>>>,
        stats: &Arc<RwLock<NetworkStats>>,
        bandwidth_tracker: &Arc<Mutex<BandwidthTracker>>,
    ) {
        // In the channel-based architecture, we can't directly access the swarm
        // This is a placeholder implementation
        debug!("Broadcasting message: {:?}", message);

        // Update stats
        if let Ok(data) = bincode::serialize(&message) {
            stats.write().await.messages_sent += 1;
            stats.write().await.bytes_sent += data.len() as u64;
            if let Ok(mut tracker) = bandwidth_tracker.lock() {
                tracker.record_sent(data.len() as u64);
            }
        }
    }

    /// Static method to send a message to a specific peer
    async fn send_to_peer_static(
        peer_id: PeerId,
        message: Message,
        _swarm: &Arc<RwLock<Option<Swarm<SupernovaBehaviour>>>>,
        stats: &Arc<RwLock<NetworkStats>>,
        bandwidth_tracker: &Arc<Mutex<BandwidthTracker>>,
    ) {
        // In the channel-based architecture, we can't directly access the swarm
        // This is a placeholder implementation
        debug!("Sending message to {}: {:?}", peer_id, message);

        // Update stats
        if let Ok(data) = bincode::serialize(&message) {
            stats.write().await.messages_sent += 1;
            stats.write().await.bytes_sent += data.len() as u64;
            if let Ok(mut tracker) = bandwidth_tracker.lock() {
                tracker.record_sent(data.len() as u64);
            }
        }
    }

    /// Request blocks from peers
    pub async fn request_blocks(
        &self,
        block_hashes: Vec<[u8; 32]>,
        preferred_peer: Option<PeerId>,
    ) {
        let message = Message::GetBlocksByHash { block_hashes };

        if let Some(peer_id) = preferred_peer {
            // Send to specific peer
            Self::send_to_peer_static(
                peer_id,
                message,
                &self.swarm,
                &self.stats,
                &self.bandwidth_tracker,
            )
            .await;
        } else {
            // Broadcast to all peers
            Self::broadcast_message_static(
                message,
                &self.swarm,
                &self.stats,
                &self.bandwidth_tracker,
            )
            .await;
        }
    }

    /// Request headers from peers
    pub async fn request_headers(
        &self,
        start_height: u64,
        end_height: u64,
        preferred_peer: Option<PeerId>,
    ) {
        let message = Message::GetHeaders {
            start_height,
            end_height,
        };

        if let Some(peer_id) = preferred_peer {
            // Send to specific peer
            Self::send_to_peer_static(
                peer_id,
                message,
                &self.swarm,
                &self.stats,
                &self.bandwidth_tracker,
            )
            .await;
        } else {
            // Broadcast to all peers
            Self::broadcast_message_static(
                message,
                &self.swarm,
                &self.stats,
                &self.bandwidth_tracker,
            )
            .await;
        }
    }

    /// Announce our status to the network
    pub async fn announce_status(
        &self,
        version: u32,
        height: u64,
        best_hash: [u8; 32],
        total_difficulty: u64,
    ) {
        let message = Message::Status {
            version,
            height,
            best_hash,
            total_difficulty,
            head_timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        };

        Self::broadcast_message_static(message, &self.swarm, &self.stats, &self.bandwidth_tracker)
            .await;
    }

    /// Get network health metrics
    pub async fn get_network_health(&self) -> NetworkHealth {
        let stats = self.get_stats().await;
        let connected_peers = self.connected_peers.read().await;
        let banned_peers = self.banned_peers.read().await;

        NetworkHealth {
            connected_peers: stats.peers_connected,
            banned_peers: banned_peers.len(),
            message_success_rate: if stats.messages_sent > 0 {
                (stats.messages_received as f64) / (stats.messages_sent as f64)
            } else {
                0.0
            },
            average_latency_ms: stats.avg_latency_ms,
            network_diversity: self.calculate_network_diversity(&connected_peers).await,
        }
    }

    /// Calculate network diversity score
    async fn calculate_network_diversity(&self, peers: &HashMap<PeerId, PeerInfo>) -> f64 {
        // Simple diversity calculation based on unique IP subnets
        let mut subnets = HashSet::new();

        for peer in peers.values() {
            for addr in &peer.addresses {
                if let Ok(socket_addr) = addr.to_string().parse::<std::net::SocketAddr>() {
                    let ip = socket_addr.ip();
                    match ip {
                        std::net::IpAddr::V4(ipv4) => {
                            // Use /24 subnet for IPv4
                            let subnet = ipv4.octets()[0..3].to_vec();
                            subnets.insert(subnet);
                        }
                        std::net::IpAddr::V6(ipv6) => {
                            // Use /64 subnet for IPv6
                            let subnet = ipv6.octets()[0..8].to_vec();
                            subnets.insert(subnet);
                        }
                    }
                }
            }
        }

        if peers.is_empty() {
            0.0
        } else {
            subnets.len() as f64 / peers.len() as f64
        }
    }

    /// Perform peer rotation for eclipse attack prevention
    pub async fn perform_peer_rotation(&self) -> Result<(), Box<dyn Error>> {
        info!("Starting peer rotation for eclipse prevention");

        // Get current peer count
        let peer_count = self.get_peer_count().await;

        // Simple rotation logic: if we have too many peers, disconnect some
        if peer_count > 50 {
            // Get peers to disconnect (lowest scores)
            let peers_to_disconnect = self.peer_manager.get_peers_to_disconnect(5).await;

            info!("Rotating {} peers", peers_to_disconnect.len());

            // Disconnect selected peers
            for peer_id in peers_to_disconnect {
                info!("Disconnecting peer {} for rotation", peer_id);
                if let Err(e) = self.disconnect_from_peer(&peer_id).await {
                    warn!("Failed to disconnect peer {}: {}", peer_id, e);
                }
            }
        }

        Ok(())
    }

    /// Get eclipse attack risk level
    pub async fn get_eclipse_risk_level(&self) -> EclipseRiskLevel {
        // Simple risk assessment based on network diversity
        let connected_peers = self.connected_peers.read().await;
        let diversity = self.calculate_network_diversity(&connected_peers).await;

        if diversity < 0.3 {
            EclipseRiskLevel::High
        } else if diversity < 0.6 {
            EclipseRiskLevel::Medium
        } else {
            EclipseRiskLevel::Low
        }
    }

    /// Handle identity challenge response
    pub async fn handle_identity_challenge_response(
        &self,
        peer_id: &PeerId,
        solution: &[u8],
    ) -> bool {
        self.identity_system
            .verify_challenge(peer_id, solution)
            .await
    }

    /// Update peer behavior score based on actions
    pub async fn update_peer_behavior(&self, peer_id: &PeerId, delta: f64) {
        if let Err(e) = self.peer_manager.update_peer_score(peer_id, delta).await {
            warn!("Failed to update peer score: {}", e);
        }
    }

    /// Record peer advertisements for eclipse detection
    pub async fn record_peer_advertisements(
        &self,
        from_peer: PeerId,
        advertised_peers: Vec<PeerId>,
    ) {
        // Simple implementation: just log for now
        debug!(
            "Peer {} advertised {} peers",
            from_peer,
            advertised_peers.len()
        );
    }

    /// Check if an incoming connection should be allowed
    pub async fn should_allow_connection(&self, socket_addr: std::net::SocketAddr) -> bool {
        // Check rate limiting
        match self.rate_limiter.check_connection(socket_addr).await {
            Ok(permit) => {
                // Connection allowed by rate limiter
                debug!("Connection from {} passed rate limiting", socket_addr);
                // Record success
                permit.record_success();
                true
            }
            Err(e) => {
                // Connection rejected by rate limiter
                warn!(
                    "Connection from {} rejected by rate limiter: {}",
                    socket_addr, e
                );
                self.rate_limiter.record_failure();
                false
            }
        }
    }

    /// Get rate limiter metrics
    pub fn get_rate_limiter_metrics(&self) -> RateLimitMetrics {
        self.rate_limiter.metrics()
    }

    /// Configure rate limiting
    pub async fn configure_rate_limiting(&mut self, config: RateLimitConfig) {
        self.rate_limiter = Arc::new(RateLimiter::new(config));
    }

    /// Create P2P network instance for compatibility
    pub fn new_simple() -> Self {
        let (event_sender, _) = mpsc::channel(1);
        let storage: Arc<dyn crate::storage::Storage> =
            Arc::new(crate::storage::MemoryStorage::new());

        let keypair = identity::Keypair::generate_ed25519();
        let local_peer_id = PeerId::from(keypair.public());
        
        // Use CSPRNG-seeded Level 5 (ML-DSA-87 + ML-KEM-1024) identity (never derive secret
        // key material from public `local_peer_id` bytes!).
        let quantum_p2p = Arc::new(
            supernova_core::network::quantum_p2p::QuantumP2PConfig::new(5).unwrap_or_else(|_| {
                use rand::{rngs::OsRng, RngCore};
                let mut seed = [0u8; 32];
                OsRng.fill_bytes(&mut seed);
                supernova_core::network::quantum_p2p::QuantumP2PConfig::from_seed(seed)
            }),
        );

        Self {
            local_peer_id,
            keypair,
            swarm: Arc::new(RwLock::new(None)),
            swarm_cmd_tx: Arc::new(RwLock::new(None)),
            bootstrap_nodes: Vec::new(),
            event_sender,
            command_receiver: Arc::new(RwLock::new(None)),
            stats: Arc::new(RwLock::new(NetworkStats::default())),
            running: Arc::new(RwLock::new(false)),
            connected_peers: Arc::new(RwLock::new(HashMap::new())),
            discovery: Arc::new(RwLock::new(None)),
            listen_address: "0.0.0.0:8333".to_string(),
            network_task: Arc::new(RwLock::new(None)),
            bandwidth_tracker: Arc::new(Mutex::new(BandwidthTracker::new())),
            rate_limiter: Arc::new(RateLimiter::new(RateLimitConfig::default())),
            banned_peers: Arc::new(RwLock::new(HashMap::new())),
            trusted_peers: Arc::new(RwLock::new(HashSet::new())),
            network_id: "supernova".to_string(),
            genesis_hash: [0u8; 32],
            enable_mdns: false,
            proxy_cached_stats: None,
            gossipsub_validation_mode: gossipsub::ValidationMode::Strict,
            peer_manager: Arc::new(PeerManager::new(
                storage.clone(),
                ConnectionLimits::default(),
            )),
            challenge_difficulty: DEFAULT_CHALLENGE_DIFFICULTY,
            require_identity_verification: true,
            identity_system: Arc::new(IdentityVerificationSystem::new(
                DEFAULT_CHALLENGE_DIFFICULTY,
                true,
            )),
            quantum_p2p,
            pq_sessions: Arc::new(RwLock::new(HashMap::new())),
            storage,
        }
    }

    /// Get peer count synchronously (blocking)
    pub fn peer_count_sync(&self) -> usize {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async { self.get_peer_count().await })
        })
    }

    /// Check if the node is currently syncing
    pub fn is_syncing(&self) -> bool {
        // Check if we have peers and if our height is significantly behind
        // This is a simplified implementation
        let stats = self.get_stats_sync();

        // Consider syncing if we have peers but low block count
        stats.peers_connected > 0 && stats.blocks_received < 100
    }

    /// Get sync progress (0.0 to 1.0)
    pub fn get_sync_progress(&self) -> f64 {
        // This is a simplified implementation
        // In a real implementation, this would check actual sync state
        if self.is_syncing() {
            let stats = self.get_stats_sync();

            // Simple progress based on blocks received
            (stats.blocks_received as f64 / 1000.0).min(0.99)
        } else {
            1.0
        }
    }

    /// Broadcast a transaction to all peers
    pub fn broadcast_transaction(&self, tx: &Transaction) {
        let tx_bytes = bincode::serialize(tx).unwrap_or_default();
        let message = Message::Transaction {
            transaction: tx_bytes,
        };

        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                Self::broadcast_message_static(
                    message,
                    &self.swarm,
                    &self.stats,
                    &self.bandwidth_tracker,
                )
                .await;
            })
        });
    }

    /// Broadcast a block to all peers
    pub fn broadcast_block(&self, block: &Block) {
        let message = Message::Block(block.clone());

        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                Self::broadcast_message_static(
                    message,
                    &self.swarm,
                    &self.stats,
                    &self.bandwidth_tracker,
                )
                .await;
            })
        });
    }

    /// Get network statistics synchronously
    pub fn get_stats_sync(&self) -> NetworkStats {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async { self.get_stats().await })
        })
    }
}

/// Network health metrics
#[derive(Debug, Clone)]
pub struct NetworkHealth {
    pub connected_peers: usize,
    pub banned_peers: usize,
    pub message_success_rate: f64,
    pub average_latency_ms: f64,
    pub network_diversity: f64,
}

/// Build the libp2p transport stack (TCP + system DNS resolution for `/dns4/` seeds + Noise + Yamux)
fn build_transport(
    id_keys: identity::Keypair,
) -> Result<
    libp2p::core::transport::Boxed<(PeerId, libp2p::core::muxing::StreamMuxerBox)>,
    Box<dyn Error>,
> {
    use libp2p::core::upgrade;

    let noise = noise::Config::new(&id_keys)?;
    let yamux_config = yamux::Config::default();

    let tcp_transport = tcp::tokio::Transport::new(tcp::Config::default().nodelay(true));
    let dns_transport = libp2p::dns::tokio::Transport::system(tcp_transport)?;

    let transport = dns_transport
        .upgrade(upgrade::Version::V1)
        .authenticate(noise)
        .multiplex(yamux_config)
        .timeout(Duration::from_secs(20))
        .boxed();

    Ok(transport)
}

/// Count the number of leading zero bits in a hash
fn count_leading_zero_bits(hash: &[u8]) -> u8 {
    let mut count = 0;
    for byte in hash {
        if *byte == 0 {
            count += 8;
        } else {
            count += byte.leading_zeros() as u8;
            break;
        }
    }
    count
}

/// Extract IP address from multiaddr
fn extract_ip_from_multiaddr(addr: &Multiaddr) -> Option<IpAddr> {
    use libp2p::multiaddr::Protocol;

    for proto in addr.iter() {
        match proto {
            Protocol::Ip4(ip) => return Some(IpAddr::V4(ip)),
            Protocol::Ip6(ip) => return Some(IpAddr::V6(ip)),
            _ => {}
        }
    }
    None
}

/// Extract socket address from multiaddr
fn extract_socket_addr_from_multiaddr(addr: &Multiaddr) -> Option<std::net::SocketAddr> {
    use libp2p::multiaddr::Protocol;

    let mut ip_addr = None;
    let mut port = None;

    for proto in addr.iter() {
        match proto {
            Protocol::Ip4(ip) => ip_addr = Some(IpAddr::V4(ip)),
            Protocol::Ip6(ip) => ip_addr = Some(IpAddr::V6(ip)),
            Protocol::Tcp(p) => port = Some(p),
            _ => {}
        }
    }

    match (ip_addr, port) {
        (Some(ip), Some(p)) => Some(std::net::SocketAddr::new(ip, p)),
        _ => None,
    }
}

/// Solve a proof-of-work challenge with required difficulty
fn solve_pow_challenge(challenge: &[u8], difficulty: u8) -> Vec<u8> {
    let mut nonce = 0u64;
    let mut solution = Vec::new();

    loop {
        // Convert nonce to bytes
        let nonce_bytes = nonce.to_be_bytes();

        // Hash challenge + nonce
        let mut hasher = Sha256::new();
        hasher.update(challenge);
        hasher.update(nonce_bytes);
        let hash = hasher.finalize();

        // Check if it meets difficulty
        if count_leading_zero_bits(&hash) >= difficulty {
            solution = nonce_bytes.to_vec();
            break;
        }

        nonce += 1;
    }

    solution
}

#[cfg(test)]
mod tests {
    use super::*;

    // A basic test for network creation
    #[tokio::test]
    async fn test_network_creation() {
        let (network, _, _) = P2PNetwork::new(None, [0u8; 32], "supernova-test", None, None)
            .await
            .unwrap();

        let stats = network.get_stats().await;
        assert_eq!(stats.peers_connected, 0);
    }

    #[test]
    fn test_leading_zero_bits() {
        // All zeros should have 8 leading zero bits
        assert_eq!(count_leading_zero_bits(&[0]), 8);

        // 0x80 should have 0 leading zero bits
        assert_eq!(count_leading_zero_bits(&[0x80]), 0);

        // 0x40 should have 1 leading zero bit
        assert_eq!(count_leading_zero_bits(&[0x40]), 1);

        // 0x20 should have 2 leading zero bits
        assert_eq!(count_leading_zero_bits(&[0x20]), 2);

        // 0x01 should have 7 leading zero bits
        assert_eq!(count_leading_zero_bits(&[0x01]), 7);

        // 0x00, 0x80 should have 8 leading zero bits
        assert_eq!(count_leading_zero_bits(&[0x00, 0x80]), 8);

        // 0x00, 0x00, 0x00, 0x01 should have 31 leading zero bits
        assert_eq!(count_leading_zero_bits(&[0x00, 0x00, 0x00, 0x01]), 31);
    }

    #[test]
    fn test_solve_pow_challenge() {
        // Test with a low difficulty for quick testing
        let challenge = b"test challenge";
        let difficulty = 8; // Require 8 leading zero bits

        let solution = solve_pow_challenge(challenge, difficulty);

        // Verify solution
        let mut hasher = Sha256::new();
        hasher.update(challenge);
        hasher.update(&solution);
        let hash = hasher.finalize();

        let leading_zeros = count_leading_zero_bits(&hash);
        assert!(
            leading_zeros >= difficulty,
            "Solution doesn't meet difficulty: got {} bits, required {}",
            leading_zeros,
            difficulty
        );
    }

    #[tokio::test]
    async fn test_peer_management() {
        let (network, _, _) = P2PNetwork::new(None, [0u8; 32], "supernova-test", None, None)
            .await
            .unwrap();

        let peer_id = PeerId::random();

        // Test peer banning
        network
            .ban_peer(&peer_id, "test ban", Some(Duration::from_secs(60)))
            .await;
        assert!(network.is_peer_banned(&peer_id).await);

        // Test trusted peer management
        network.add_trusted_peer(peer_id.clone()).await;
        let trusted = network.trusted_peers.read().await;
        assert!(trusted.contains(&peer_id));
    }

    #[tokio::test]
    async fn test_bandwidth_tracking() {
        let mut tracker = BandwidthTracker::new();

        tracker.record_sent(1024);
        tracker.record_received(2048);

        assert_eq!(tracker.bytes_sent, 1024);
        assert_eq!(tracker.bytes_received, 2048);
        assert_eq!(tracker.messages_sent, 1);
        assert_eq!(tracker.messages_received, 1);

        let (send_rate, recv_rate) = tracker.get_rates(1);
        assert!(send_rate > 0.0);
        assert!(recv_rate > 0.0);
    }

    /// Build a minimal PeerInfo for connection-cap tests.
    fn dummy_peer_info(peer_id: PeerId) -> PeerInfo {
        PeerInfo {
            peer_id,
            state: PeerState::Connected,
            addresses: vec![],
            first_seen: Instant::now(),
            last_seen: Instant::now(),
            last_sent: None,
            is_inbound: true,
            protocol_version: None,
            user_agent: None,
            height: None,
            best_hash: None,
            total_difficulty: None,
            network_info: None,
            reputation: 0,
            failed_attempts: 0,
            ping_ms: None,
            verified: false,
            services: 0,
            bytes_sent: 0,
            bytes_received: 0,
            metadata: peer::PeerMetadata::default(),
        }
    }

    /// A new inbound connection beyond the peer cap must be rejected: the
    /// connected_peers map must not grow, and a Disconnect command must be
    /// issued to close the offending connection (DoS bound, finding R3-55).
    #[tokio::test]
    async fn test_connection_cap_rejects_over_limit() {
        let max_peers = 3usize;
        let connected_peers: Arc<RwLock<HashMap<PeerId, PeerInfo>>> =
            Arc::new(RwLock::new(HashMap::new()));

        // Fill the map to capacity with distinct peers.
        {
            let mut peers = connected_peers.write().await;
            for _ in 0..max_peers {
                let id = PeerId::random();
                peers.insert(id, dummy_peer_info(id));
            }
        }

        let stats = Arc::new(RwLock::new(NetworkStats::default()));
        let bandwidth_tracker = Arc::new(Mutex::new(BandwidthTracker::new()));
        let (event_tx, _event_rx) = mpsc::channel::<NetworkEvent>(16);
        let (swarm_cmd_tx, mut swarm_cmd_rx) = mpsc::channel::<SwarmCommand>(16);
        let rate_limiter = Arc::new(RateLimiter::new(RateLimitConfig::default()));

        let new_peer = PeerId::random();
        let pq_ctx = PqAndSecurityCtx {
            local_peer_id: PeerId::random(),
            topic_prefix: "supernova/0000000000000000".to_string(),
            quantum_p2p: Arc::new(supernova_core::network::quantum_p2p::QuantumP2PConfig::new(5).unwrap()),
            pq_sessions: Arc::new(RwLock::new(HashMap::new())),
            pending_pq_handshakes: Arc::new(RwLock::new(HashMap::new())),
            banned_peers: Arc::new(RwLock::new(HashMap::new())),
        };
        let event = SwarmEventWrapper::ConnectionEstablished {
            peer_id: new_peer,
            endpoint: "/ip4/127.0.0.1/tcp/1".to_string(),
            is_inbound: true,
        };

        P2PNetwork::handle_wrapped_swarm_event(
            event,
            &event_tx,
            &stats,
            &connected_peers,
            &bandwidth_tracker,
            &swarm_cmd_tx,
            max_peers,
            &rate_limiter,
            &pq_ctx,
        )
        .await;

        // The over-cap peer must NOT have been inserted.
        assert_eq!(connected_peers.read().await.len(), max_peers);
        assert!(!connected_peers.read().await.contains_key(&new_peer));

        // A Disconnect command for the rejected peer must have been queued.
        match swarm_cmd_rx.try_recv() {
            Ok(SwarmCommand::Disconnect(id)) => assert_eq!(id, new_peer),
            other => panic!("expected Disconnect command, got {:?}", other),
        }
    }

    /// A new inbound connection under the peer cap must be accepted: the map
    /// grows and no Disconnect command is issued.
    #[tokio::test]
    async fn test_connection_cap_accepts_under_limit() {
        let max_peers = 5usize;
        let connected_peers: Arc<RwLock<HashMap<PeerId, PeerInfo>>> =
            Arc::new(RwLock::new(HashMap::new()));

        let stats = Arc::new(RwLock::new(NetworkStats::default()));
        let bandwidth_tracker = Arc::new(Mutex::new(BandwidthTracker::new()));
        let (event_tx, _event_rx) = mpsc::channel::<NetworkEvent>(16);
        let (swarm_cmd_tx, mut swarm_cmd_rx) = mpsc::channel::<SwarmCommand>(16);
        let rate_limiter = Arc::new(RateLimiter::new(RateLimitConfig::default()));

        let new_peer = PeerId::random();
        let pq_ctx = PqAndSecurityCtx {
            local_peer_id: PeerId::random(),
            topic_prefix: "supernova/0000000000000000".to_string(),
            quantum_p2p: Arc::new(supernova_core::network::quantum_p2p::QuantumP2PConfig::new(5).unwrap()),
            pq_sessions: Arc::new(RwLock::new(HashMap::new())),
            pending_pq_handshakes: Arc::new(RwLock::new(HashMap::new())),
            banned_peers: Arc::new(RwLock::new(HashMap::new())),
        };
        let event = SwarmEventWrapper::ConnectionEstablished {
            peer_id: new_peer,
            endpoint: "/ip4/127.0.0.1/tcp/1".to_string(),
            is_inbound: true,
        };

        P2PNetwork::handle_wrapped_swarm_event(
            event,
            &event_tx,
            &stats,
            &connected_peers,
            &bandwidth_tracker,
            &swarm_cmd_tx,
            max_peers,
            &rate_limiter,
            &pq_ctx,
        )
        .await;

        assert!(connected_peers.read().await.contains_key(&new_peer));
        assert_eq!(connected_peers.read().await.len(), 1);
        assert!(
            swarm_cmd_rx.try_recv().is_err(),
            "no Disconnect command should be issued under the cap"
        );
    }

    /// Inbound gossipsub messages from a single peer must be throttled by the
    /// per-message-type rate limiter (finding R5-88). With a block-request
    /// limit of 2/min, the third `GetData` from the same peer IP must be
    /// dropped (not forwarded to the event bus) instead of being deserialized
    /// and dispatched unbounded.
    #[tokio::test]
    async fn test_inbound_message_rate_limited_per_peer() {
        let max_peers = 8usize;
        let peer_id = PeerId::random();

        // Register the peer with a resolvable remote address so the limiter can
        // key on its IP (mirrors what ConnectionEstablished now populates).
        let mut info = dummy_peer_info(peer_id);
        info.addresses = vec!["/ip4/9.9.9.9/tcp/1"
            .parse::<Multiaddr>()
            .expect("valid multiaddr")];
        let connected_peers: Arc<RwLock<HashMap<PeerId, PeerInfo>>> =
            Arc::new(RwLock::new(HashMap::new()));
        connected_peers.write().await.insert(peer_id, info);

        let stats = Arc::new(RwLock::new(NetworkStats::default()));
        let bandwidth_tracker = Arc::new(Mutex::new(BandwidthTracker::new()));
        let (event_tx, mut event_rx) = mpsc::channel::<NetworkEvent>(16);
        let (swarm_cmd_tx, _swarm_cmd_rx) = mpsc::channel::<SwarmCommand>(16);

        let config = RateLimitConfig {
            block_request_limit: 2,
            ..RateLimitConfig::default()
        };
        let rate_limiter = Arc::new(RateLimiter::new(config));

        // GetData maps to the BlockRequest bucket.
        let data = bincode::serialize(&Message::GetData(vec![[0u8; 32]]))
            .expect("serialize GetData");

        let pq_ctx = PqAndSecurityCtx {
            local_peer_id: PeerId::random(),
            topic_prefix: "supernova/0000000000000000".to_string(),
            quantum_p2p: Arc::new(supernova_core::network::quantum_p2p::QuantumP2PConfig::new(5).unwrap()),
            pq_sessions: Arc::new(RwLock::new(HashMap::new())),
            pending_pq_handshakes: Arc::new(RwLock::new(HashMap::new())),
            banned_peers: Arc::new(RwLock::new(HashMap::new())),
        };
        for _ in 0..3 {
            let event = SwarmEventWrapper::Message {
                peer_id,
                source_peer: Some(peer_id),
                topic: "blocks".to_string(),
                data: data.clone(),
            };
            P2PNetwork::handle_wrapped_swarm_event(
                event,
                &event_tx,
                &stats,
                &connected_peers,
                &bandwidth_tracker,
                &swarm_cmd_tx,
                max_peers,
                &rate_limiter,
                &pq_ctx,
            )
            .await;
        }

        // Exactly two messages should have been forwarded; the third throttled.
        let mut forwarded = 0usize;
        while event_rx.try_recv().is_ok() {
            forwarded += 1;
        }
        assert_eq!(
            forwarded, 2,
            "third message from the same peer must be rate-limited"
        );
    }

    /// `disconnect_from_peer` must complete and decrement the connected-peer
    /// count exactly once. A prior double `stats.write().await` in a single
    /// statement self-deadlocked the caller forever (finding R5-79); this test
    /// wraps the call in a timeout so a regression fails fast instead of hanging.
    #[tokio::test]
    async fn test_disconnect_from_peer_no_self_deadlock() {
        let (network, _, _) = P2PNetwork::new(None, [0u8; 32], "supernova-test", None, None)
            .await
            .unwrap();

        // Arm the swarm command channel so disconnect_from_peer enters its body.
        let (swarm_cmd_tx, _swarm_cmd_rx) = mpsc::channel::<SwarmCommand>(16);
        network.swarm_cmd_tx.write().await.replace(swarm_cmd_tx);

        // Seed a connected peer and a non-zero peer count.
        let peer_id = PeerId::random();
        network
            .connected_peers
            .write()
            .await
            .insert(peer_id, dummy_peer_info(peer_id));
        network.stats.write().await.peers_connected = 1;

        // Must not deadlock: bound the call so a regression fails instead of hanging.
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            network.disconnect_from_peer(&peer_id),
        )
        .await;

        assert!(
            result.is_ok(),
            "disconnect_from_peer deadlocked (double stats.write().await)"
        );
        assert!(result.unwrap().is_ok());
        assert_eq!(network.stats.read().await.peers_connected, 0);
        assert!(!network.connected_peers.read().await.contains_key(&peer_id));
    }

    /// P0-1 regression: directed `(target_peer, Message)` envelopes published on
    /// topic `"messages"` MUST be decoded and delivered ONLY to the target peer,
    /// preserving the authentic origin peer ID.
    #[tokio::test]
    async fn test_directed_messages_topic_routes_only_to_target_peer() {
        let local_peer = PeerId::random();
        let other_peer = PeerId::random();
        let sender_peer = PeerId::random();

        let (event_tx, mut event_rx) = mpsc::channel(16);
        let (swarm_cmd_tx, _swarm_cmd_rx) = mpsc::channel(16);
        let stats = Arc::new(RwLock::new(NetworkStats::default()));
        let connected_peers = Arc::new(RwLock::new(HashMap::new()));
        let bandwidth_tracker = Arc::new(Mutex::new(BandwidthTracker::new()));
        let rate_limiter = Arc::new(RateLimiter::new(RateLimitConfig::default()));

        let pq_ctx = PqAndSecurityCtx {
            local_peer_id: local_peer,
            topic_prefix: "supernova/0000000000000000".to_string(),
            quantum_p2p: Arc::new(
                supernova_core::network::quantum_p2p::QuantumP2PConfig::new(5).unwrap(),
            ),
            pq_sessions: Arc::new(RwLock::new(HashMap::new())),
            pending_pq_handshakes: Arc::new(RwLock::new(HashMap::new())),
            banned_peers: Arc::new(RwLock::new(HashMap::new())),
        };

        // 1. Envelope addressed to `other_peer` MUST be ignored by `local_peer`.
        let other_data = bincode::serialize(&(
            other_peer.to_string(),
            Message::GetHeaders {
                start_height: 1,
                end_height: 64,
            },
        ))
        .unwrap();
        P2PNetwork::handle_wrapped_swarm_event(
            SwarmEventWrapper::Message {
                peer_id: sender_peer,
                source_peer: Some(sender_peer),
                topic: scoped_topic_name(&pq_ctx.topic_prefix, "messages"),
                data: other_data,
            },
            &event_tx,
            &stats,
            &connected_peers,
            &bandwidth_tracker,
            &swarm_cmd_tx,
            50,
            &rate_limiter,
            &pq_ctx,
        )
        .await;
        assert!(
            event_rx.try_recv().is_err(),
            "directed message for another peer must be ignored"
        );

        // 2. Envelope addressed to `local_peer` MUST be decoded and delivered with origin peer.
        let local_data = bincode::serialize(&(
            local_peer.to_string(),
            Message::GetHeaders {
                start_height: 1,
                end_height: 64,
            },
        ))
        .unwrap();
        P2PNetwork::handle_wrapped_swarm_event(
            SwarmEventWrapper::Message {
                peer_id: PeerId::random(), // relay hop
                source_peer: Some(sender_peer),
                topic: scoped_topic_name(&pq_ctx.topic_prefix, "messages"),
                data: local_data,
            },
            &event_tx,
            &stats,
            &connected_peers,
            &bandwidth_tracker,
            &swarm_cmd_tx,
            50,
            &rate_limiter,
            &pq_ctx,
        )
        .await;

        match event_rx.try_recv().expect("expected decoded GetHeaders event") {
            NetworkEvent::MessageReceived {
                peer_id,
                message:
                    Message::GetHeaders {
                        start_height,
                        end_height,
                    },
            } => {
                assert_eq!(peer_id, sender_peer);
                assert_eq!(start_height, 1);
                assert_eq!(end_height, 64);
            }
            other => panic!("unexpected event: {:?}", other),
        }
    }
}

