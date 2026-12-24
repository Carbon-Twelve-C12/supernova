use libp2p::{
    connection_limits::{Behaviour as ConnectionLimits, ConnectionLimits as Limits},
    gossipsub::{Behaviour as Gossipsub, Event as GossipsubEvent},
    identify::{Behaviour as Identify, Event as IdentifyEvent},
    kad::{store::MemoryStore, Behaviour as Kademlia, Event as KademliaEvent},
    mdns::{tokio::Behaviour as Mdns, Event as MdnsEvent},
    swarm::{behaviour::toggle::Toggle, NetworkBehaviour},
    PeerId,
};

const MAX_CONNECTIONS_PER_PEER: u32 = 4;

/// Combined network behaviour for Supernova
#[derive(NetworkBehaviour)]
#[behaviour(to_swarm = "SupernovaBehaviourEvent")]
pub struct SupernovaBehaviour {
    pub gossipsub: Gossipsub,
    pub kademlia: Kademlia<MemoryStore>,
    pub mdns: Toggle<Mdns>,
    pub identify: Identify,
    pub connection_limits: ConnectionLimits,
}

/// Events produced by the Supernova behaviour
#[derive(Debug)]
pub enum SupernovaBehaviourEvent {
    Gossipsub(GossipsubEvent),
    Kademlia(KademliaEvent),
    Mdns(MdnsEvent),
    Identify(IdentifyEvent),
    // Note: keep_alive has no events
}

impl From<std::convert::Infallible> for SupernovaBehaviourEvent {
    fn from(event: std::convert::Infallible) -> Self {
        match event {}
    }
}

impl From<GossipsubEvent> for SupernovaBehaviourEvent {
    fn from(event: GossipsubEvent) -> Self {
        SupernovaBehaviourEvent::Gossipsub(event)
    }
}

impl From<KademliaEvent> for SupernovaBehaviourEvent {
    fn from(event: KademliaEvent) -> Self {
        SupernovaBehaviourEvent::Kademlia(event)
    }
}

impl From<MdnsEvent> for SupernovaBehaviourEvent {
    fn from(event: MdnsEvent) -> Self {
        SupernovaBehaviourEvent::Mdns(event)
    }
}

impl From<IdentifyEvent> for SupernovaBehaviourEvent {
    fn from(event: IdentifyEvent) -> Self {
        SupernovaBehaviourEvent::Identify(event)
    }
}

impl SupernovaBehaviour {
    pub fn new(
        _local_peer_id: PeerId,
        gossipsub: Gossipsub,
        kademlia: Kademlia<MemoryStore>,
        mdns: Option<Mdns>,
        identify: Identify,
    ) -> Self {
        Self {
            gossipsub,
            kademlia,
            mdns: Toggle::from(mdns),
            identify,
            // Bounds what the handshake phase can hold before a peer is known. The
            // per-network and inbound/outbound limits are applied once it connects.
            connection_limits: ConnectionLimits::new(
                Limits::default()
                    .with_max_pending_incoming(Some(128))
                    .with_max_pending_outgoing(Some(64))
                    .with_max_established_per_peer(Some(MAX_CONNECTIONS_PER_PEER)),
            ),
        }
    }

    /// Bound the inbound connections that are open at once, including those of peers
    /// about to be refused. Leaves room for `max_peers` peers with all the connections
    /// each may have, so it takes effect only when refusals cannot keep up.
    pub fn limit_inbound_connections(&mut self, max_peers: usize) {
        let max = u32::try_from(max_peers)
            .unwrap_or(u32::MAX)
            .saturating_mul(MAX_CONNECTIONS_PER_PEER);
        let limits = self.connection_limits.limits_mut();
        *limits = limits.clone().with_max_established_incoming(Some(max));
    }
}
