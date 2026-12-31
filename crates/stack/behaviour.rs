use std::convert::Infallible;
use std::num::NonZeroUsize;
use std::time::Duration;

use libp2p::allow_block_list::{self, AllowedPeers, BlockedPeers};
use libp2p::autonat;
use libp2p::connection_limits;
use libp2p::dcutr;
use libp2p::identify;
use libp2p::kad;
use libp2p::ping;
use libp2p::request_response::{self, json::codec::Codec as JsonCodec, ProtocolSupport};
use libp2p::swarm::behaviour::toggle::Toggle;
use libp2p::swarm::NetworkBehaviour;
use libp2p::{PeerId, StreamProtocol};
use libp2p_gossipsub as gossipsub;
use libp2p_relay as relay;
use libp2p_rendezvous as rendezvous;
use libp2p_webrtc_websys::browser as webrtc_browser;

use crate::connectivity::discovery::DiscoveryConfig;
use crate::connectivity::ip_filter::IpFilter;
use crate::connectivity::limits::ConnectionLimitsConfig;
use crate::connectivity::relay::{RelayAccess, RelayServiceConfig};
use crate::connectivity::turn::{
    CredentialRequest, CredentialResponse, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES,
    TURN_CREDENTIALS_PROTOCOL,
};
use crate::ResolvedNodeConfig;

use super::{DcutrBehaviour, ExternalAddressCandidates, IpFilterBehaviour};

const KADEMLIA_QUERY_TIMEOUT: Duration = Duration::from_secs(20);
const TURN_CREDENTIALS_TIMEOUT: Duration = Duration::from_secs(10);
const TURN_CREDENTIALS_MAX_STREAMS: usize = 16;

/// TURN credential broker protocol (see `connectivity::turn`).
pub type TurnCredentialsBehaviour =
    request_response::json::Behaviour<CredentialRequest, CredentialResponse>;
pub type TurnCredentialsEvent = request_response::Event<CredentialRequest, CredentialResponse>;

#[derive(NetworkBehaviour)]
#[behaviour(to_swarm = "MeshEvent")]
pub struct MeshBehaviour {
    /// First, so a refused address never uses up a connection slot.
    pub ip_filter: IpFilterBehaviour,
    pub connection_limits: connection_limits::Behaviour,
    pub relay_acl_blocked: Toggle<allow_block_list::Behaviour<BlockedPeers>>,
    pub relay_acl_allowed: Toggle<allow_block_list::Behaviour<AllowedPeers>>,
    pub gossipsub: gossipsub::Behaviour,
    pub kademlia: kad::Behaviour<kad::store::MemoryStore>,
    pub autonat: autonat::Behaviour,
    pub dcutr: Toggle<DcutrBehaviour>,
    pub external_address_candidates: ExternalAddressCandidates,
    pub relay_client: relay::client::Behaviour,
    pub relay_server: Toggle<relay::Behaviour>,
    pub rendezvous_client: Toggle<rendezvous::client::Behaviour>,
    pub rendezvous_server: Toggle<rendezvous::server::Behaviour>,
    pub identify: identify::Behaviour,
    pub ping: ping::Behaviour,
    /// Browser-only relay-assisted direct WebRTC upgrade (off on native,
    /// where DCUtR performs the direct upgrade).
    pub webrtc_signaling: Toggle<webrtc_browser::Behaviour>,
    /// TURN credential broker: inbound on broker nodes, outbound on browsers.
    pub turn_credentials: Toggle<TurnCredentialsBehaviour>,
}

#[derive(Debug)]
pub enum MeshEvent {
    Gossipsub(gossipsub::Event),
    Kademlia(Box<kad::Event>),
    AutoNat(autonat::Event),
    Dcutr(dcutr::Event),
    RelayClient(relay::client::Event),
    RelayServer(relay::Event),
    RendezvousClient(Box<rendezvous::client::Event>),
    RendezvousServer(Box<rendezvous::server::Event>),
    Identify(Box<identify::Event>),
    Ping(ping::Event),
    WebrtcSignaling(webrtc_browser::SignalingEvent),
    TurnCredentials(Box<TurnCredentialsEvent>),
}

impl From<Infallible> for MeshEvent {
    fn from(v: Infallible) -> Self {
        match v {}
    }
}

impl From<gossipsub::Event> for MeshEvent {
    fn from(v: gossipsub::Event) -> Self {
        Self::Gossipsub(v)
    }
}
impl From<kad::Event> for MeshEvent {
    fn from(v: kad::Event) -> Self {
        Self::Kademlia(Box::new(v))
    }
}
impl From<autonat::Event> for MeshEvent {
    fn from(v: autonat::Event) -> Self {
        Self::AutoNat(v)
    }
}
impl From<dcutr::Event> for MeshEvent {
    fn from(v: dcutr::Event) -> Self {
        Self::Dcutr(v)
    }
}
impl From<relay::client::Event> for MeshEvent {
    fn from(v: relay::client::Event) -> Self {
        Self::RelayClient(v)
    }
}
impl From<relay::Event> for MeshEvent {
    fn from(v: relay::Event) -> Self {
        Self::RelayServer(v)
    }
}
impl From<rendezvous::client::Event> for MeshEvent {
    fn from(v: rendezvous::client::Event) -> Self {
        Self::RendezvousClient(Box::new(v))
    }
}
impl From<rendezvous::server::Event> for MeshEvent {
    fn from(v: rendezvous::server::Event) -> Self {
        Self::RendezvousServer(Box::new(v))
    }
}
impl From<identify::Event> for MeshEvent {
    fn from(v: identify::Event) -> Self {
        Self::Identify(Box::new(v))
    }
}
impl From<webrtc_browser::SignalingEvent> for MeshEvent {
    fn from(v: webrtc_browser::SignalingEvent) -> Self {
        Self::WebrtcSignaling(v)
    }
}
impl From<TurnCredentialsEvent> for MeshEvent {
    fn from(v: TurnCredentialsEvent) -> Self {
        Self::TurnCredentials(Box::new(v))
    }
}
impl From<ping::Event> for MeshEvent {
    fn from(v: ping::Event) -> Self {
        Self::Ping(v)
    }
}

pub struct BehaviourBuildContext<'a> {
    pub local_key: &'a libp2p::identity::Keypair,
    pub local_peer: PeerId,
    pub relay_behaviour: relay::client::Behaviour,
    pub network_id: u32,
    pub gossipsub_heartbeat_interval_secs: u64,
    pub ping_interval_secs: u64,
    pub relay_cfg: &'a RelayServiceConfig,
    pub connection_limits_cfg: &'a ConnectionLimitsConfig,
    pub ip_filter: IpFilter,
    pub discovery_cfg: &'a DiscoveryConfig,
    pub resolved_cfg: &'a ResolvedNodeConfig,
    pub webrtc_signaling: Option<webrtc_browser::Behaviour>,
}

pub fn build_behaviour(ctx: BehaviourBuildContext<'_>) -> MeshBehaviour {
    let BehaviourBuildContext {
        local_key,
        local_peer,
        relay_behaviour,
        network_id,
        gossipsub_heartbeat_interval_secs,
        ping_interval_secs,
        relay_cfg,
        connection_limits_cfg,
        ip_filter,
        discovery_cfg,
        resolved_cfg,
        webrtc_signaling,
    } = ctx;
    let message_id_fn = |msg: &gossipsub::Message| {
        // Bind duplicate suppression to the signed author and outer topic as
        // well as payload bytes. Hashing only `data` lets a different signer
        // replay/copy bytes first and poison the legitimate author's message ID.
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"p2p-net/gossipsub-message-id/v2\0");
        match &msg.source {
            Some(source) => {
                hasher.update(&[1]);
                let source_bytes = source.to_bytes();
                hasher.update(&(source_bytes.len() as u64).to_be_bytes());
                hasher.update(&source_bytes);
            }
            None => {
                hasher.update(&[0]);
            }
        }
        let topic_bytes = msg.topic.as_str().as_bytes();
        hasher.update(&(topic_bytes.len() as u64).to_be_bytes());
        hasher.update(topic_bytes);
        hasher.update(&(msg.data.len() as u64).to_be_bytes());
        hasher.update(&msg.data);
        let hash = hasher.finalize();
        gossipsub::MessageId::from(hash.as_bytes().to_vec())
    };
    let gossip_cfg = gossipsub::ConfigBuilder::default()
        .validation_mode(gossipsub::ValidationMode::Strict)
        .validate_messages()
        .heartbeat_interval(Duration::from_secs(gossipsub_heartbeat_interval_secs))
        .message_id_fn(message_id_fn)
        .build()
        .expect("gossipsub config");
    let gossipsub = gossipsub::Behaviour::new(
        gossipsub::MessageAuthenticity::Signed(local_key.clone()),
        gossip_cfg,
    )
    .expect("gossipsub behaviour");

    let behaviour_policy = &resolved_cfg.enabled_behaviours;

    let store = kad::store::MemoryStore::new(local_peer);
    let mut kad_config = kad::Config::default();
    kad_config.set_query_timeout(KADEMLIA_QUERY_TIMEOUT);
    kad_config.set_periodic_bootstrap_interval(
        discovery_cfg
            .dht
            .periodic_bootstrap_interval_secs
            .map(Duration::from_secs),
    );
    kad_config.set_parallelism(
        NonZeroUsize::new(discovery_cfg.dht.query_parallelism)
            .expect("validated DHT query parallelism"),
    );
    let mut kademlia = kad::Behaviour::with_config(local_peer, store, kad_config);
    let kad_mode = if behaviour_policy.kademlia_server {
        Some(kad::Mode::Server)
    } else if behaviour_policy.kademlia_client {
        Some(kad::Mode::Client)
    } else {
        None
    };
    kademlia.set_mode(kad_mode);

    let identify_protocol = discovery_cfg
        .application_protocol_version(network_id)
        .expect("validated discovery namespace configuration");
    let identify =
        identify::Behaviour::new(identify::Config::new(identify_protocol, local_key.public()));

    let relay_server_active = behaviour_policy.relay_server && relay_cfg.enabled;
    let relay_server = relay_server_active
        .then(|| {
            let mut relay = relay::Behaviour::new(local_peer, relay_cfg.to_libp2p_config());
            // libp2p-relay 0.22 hides the HOP protocol until the node has a
            // confirmed external address. Relay service here is an explicit
            // operator decision (including LAN/private relays that never get a
            // public address), so advertise HOP whenever the relay is enabled.
            relay.set_status(Some(relay::Status::Enable));
            relay
        })
        .into();

    let relay_acl_blocked = relay_server_active
        .then(|| {
            let mut blocked = allow_block_list::Behaviour::<BlockedPeers>::default();
            for peer in relay_cfg.denied_peer_ids() {
                blocked.block_peer(peer);
            }
            blocked
        })
        .into();

    let relay_acl_allowed =
        if relay_server_active && matches!(relay_cfg.access, RelayAccess::AllowList) {
            let mut allowed = allow_block_list::Behaviour::<AllowedPeers>::default();
            for peer in relay_cfg.allowed_peer_ids() {
                if relay_cfg.allows_peer(&peer) {
                    allowed.allow_peer(peer);
                }
            }
            Some(allowed)
        } else {
            None
        }
        .into();

    let connection_limits =
        connection_limits::Behaviour::new(connection_limits_cfg.to_libp2p_limits());

    let rendezvous_client = (behaviour_policy.rendezvous_client
        && discovery_cfg.rendezvous.client_enabled)
        .then(|| rendezvous::client::Behaviour::new(local_key.clone()))
        .into();
    let rendezvous_server = (behaviour_policy.rendezvous_server
        && discovery_cfg.rendezvous.server_enabled)
        .then(|| rendezvous::server::Behaviour::new(discovery_cfg.rendezvous.server_config()))
        .into();

    MeshBehaviour {
        ip_filter: IpFilterBehaviour::new(ip_filter),
        connection_limits,
        relay_acl_blocked,
        relay_acl_allowed,
        gossipsub,
        kademlia,
        autonat: autonat::Behaviour::new(local_peer, Default::default()),
        dcutr: behaviour_policy
            .dcutr
            .then(|| {
                DcutrBehaviour::new(
                    local_peer,
                    resolved_cfg.dcutr_retry_interval_secs,
                    resolved_cfg.dcutr_max_attempts_per_peer,
                )
            })
            .into(),
        external_address_candidates: ExternalAddressCandidates::new(),
        relay_client: relay_behaviour,
        relay_server,
        rendezvous_client,
        rendezvous_server,
        identify,
        ping: ping::Behaviour::new(
            ping::Config::new().with_interval(Duration::from_secs(ping_interval_secs)),
        ),
        webrtc_signaling: webrtc_signaling.into(),
        turn_credentials: build_turn_credentials(
            resolved_cfg.turn_broker_enabled,
            resolved_cfg.turn_network_client_enabled,
        )
        .into(),
    }
}

fn build_turn_credentials(serve: bool, ask: bool) -> Option<TurnCredentialsBehaviour> {
    let support = match (serve, ask) {
        (true, true) => ProtocolSupport::Full,
        (true, false) => ProtocolSupport::Inbound,
        (false, true) => ProtocolSupport::Outbound,
        (false, false) => return None,
    };
    let codec = JsonCodec::default()
        .set_request_size_maximum(MAX_REQUEST_BYTES)
        .set_response_size_maximum(MAX_RESPONSE_BYTES);
    Some(TurnCredentialsBehaviour::with_codec(
        codec,
        [(StreamProtocol::new(TURN_CREDENTIALS_PROTOCOL), support)],
        request_response::Config::default()
            .with_request_timeout(TURN_CREDENTIALS_TIMEOUT)
            .with_max_concurrent_streams(TURN_CREDENTIALS_MAX_STREAMS),
    ))
}
