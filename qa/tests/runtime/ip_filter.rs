//! `NodeConfig.ip_filter` on real loopback nodes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use p2p_net::{
    start_node, IpFilterConfig, Multiaddr, NodeConfig, NodeHandle, PeerId, PublicFallbackMode,
};
use tokio::time::{sleep, timeout, Instant};

const TIMEOUT: Duration = Duration::from_secs(20);
const TCP: &str = "/ip4/127.0.0.1/tcp/0";
const QUIC: &str = "/ip4/127.0.0.1/udp/0/quic-v1";
const WEBSOCKET: &str = "/ip4/127.0.0.1/tcp/0/ws";
const WEBRTC: &str = "/ip4/127.0.0.1/udp/0/webrtc-direct";

struct TestNode {
    handle: NodeHandle,
    dir: PathBuf,
}

impl TestNode {
    async fn start(listen: &str, ip_filter: IpFilterConfig) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-ip-filter-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("test node dir");
        let path = |name: &str| dir.join(name).display().to_string();
        let mut cfg = NodeConfig {
            network_id: 77_410,
            identity_key_path: path("identity.key"),
            webrtc_certificate_path: path("webrtc.pem"),
            listen_addresses: vec![listen.to_string()],
            ip_filter,
            ..NodeConfig::default()
        };
        cfg.discovery.peer_cache_path = path("peers.json");
        cfg.discovery.lan.enabled = false;
        cfg.discovery.dht.enabled = false;
        cfg.discovery.public_bootstrap.mode = PublicFallbackMode::Disabled;
        cfg.public_ip_probe.enabled = false;
        let handle = start_node(cfg).await.expect("start node");
        Self { handle, dir }
    }

    async fn address(&self) -> Multiaddr {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let snapshot = self.handle.snapshot.lock().await.clone();
            if let Some(address) = snapshot.local_listen_addresses.first() {
                let address: Multiaddr = address.to_string().parse().expect("listen address");
                return address.with_p2p(self.handle.peer_id).expect("own peer id");
            }
            assert!(Instant::now() < deadline, "node never listened");
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn is_connected_to(&self, peer: PeerId) -> bool {
        let peers = self.handle.get_peers().await.expect("peers");
        let peer = peer.to_string();
        peers.iter().any(|p| p.connected && p.peer_id == peer)
    }

    /// Waits for `done`, up to `TIMEOUT`.
    async fn wait_until(&self, done: impl AsyncFn(&Self) -> bool) -> bool {
        timeout(TIMEOUT, async {
            while !done(self).await {
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok()
    }

    async fn connects_to(&self, peer: PeerId) -> bool {
        self.wait_until(async |node: &Self| node.is_connected_to(peer).await)
            .await
    }

    /// Waits for the node to report that its filter refused a connection.
    async fn reports_refusal(&self) -> bool {
        self.wait_until(async |node: &Self| {
            let snapshot = node.handle.snapshot.lock().await;
            snapshot.pulses.iter().any(|p| p.contains("ip_filter"))
        })
        .await
    }

    async fn stop(self) {
        self.handle.shutdown().await;
        let _ = std::fs::remove_dir_all(self.dir);
    }
}

fn blocked(rule: &str) -> IpFilterConfig {
    IpFilterConfig {
        blocked: vec![rule.to_string()],
        ..IpFilterConfig::default()
    }
}

fn allowed_inbound(rule: &str) -> IpFilterConfig {
    IpFilterConfig {
        allowed_inbound: vec![rule.to_string()],
        ..IpFilterConfig::default()
    }
}

/// `dialer`, which filters nothing, dials a node that does.
async fn check_inbound(dialer: &TestNode, listen: &str, ip_filter: IpFilterConfig, admitted: bool) {
    let listener = TestNode::start(listen, ip_filter).await;
    let address = listener.address().await;
    dialer.handle.connect_peer(address).await.expect("dial");
    if admitted {
        assert!(
            listener.connects_to(dialer.handle.peer_id).await,
            "{listen}"
        );
    } else {
        assert!(listener.reports_refusal().await, "{listen}");
        assert!(
            !listener.is_connected_to(dialer.handle.peer_id).await,
            "{listen}"
        );
    }
    listener.stop().await;
}

async fn check_inbound_on_every_transport(ip_filter: IpFilterConfig, admitted: bool) {
    // WebRTC can only dial from a node that also listens on it.
    let dialer = TestNode::start(WEBRTC, IpFilterConfig::default()).await;
    tokio::join!(
        check_inbound(&dialer, TCP, ip_filter.clone(), admitted),
        check_inbound(&dialer, QUIC, ip_filter.clone(), admitted),
        check_inbound(&dialer, WEBSOCKET, ip_filter.clone(), admitted),
        check_inbound(&dialer, WEBRTC, ip_filter, admitted),
    );
    dialer.stop().await;
}

#[tokio::test]
async fn an_allowed_address_can_connect() {
    check_inbound_on_every_transport(allowed_inbound("127.0.0.0/8"), true).await;
}

#[tokio::test]
async fn a_blocked_address_cannot_connect() {
    check_inbound_on_every_transport(blocked("127.0.0.1"), false).await;
}

#[tokio::test]
async fn an_unlisted_address_cannot_connect() {
    let dialer = TestNode::start(TCP, IpFilterConfig::default()).await;
    check_inbound(&dialer, TCP, allowed_inbound("192.0.2.0/24"), false).await;
    dialer.stop().await;
}

#[tokio::test]
async fn dialing_a_blocked_address_fails_immediately() {
    let target = TestNode::start(TCP, IpFilterConfig::default()).await;
    let dialer = TestNode::start(TCP, blocked("127.0.0.0/8")).await;
    let error = dialer
        .handle
        .connect_peer(target.address().await)
        .await
        .expect_err("blocked dial");
    assert!(error.to_string().contains("ip_filter"), "{error}");
    dialer.stop().await;
    target.stop().await;
}

#[tokio::test]
async fn an_allow_list_leaves_outbound_dials_alone() {
    let target = TestNode::start(TCP, IpFilterConfig::default()).await;
    let dialer = TestNode::start(TCP, allowed_inbound("192.0.2.0/24")).await;
    let address = target.address().await;
    dialer.handle.connect_peer(address).await.expect("dial");
    assert!(dialer.connects_to(target.handle.peer_id).await);
    dialer.stop().await;
    target.stop().await;
}

#[tokio::test]
async fn a_hostname_cannot_reach_a_blocked_address() {
    let target = TestNode::start(WEBSOCKET, IpFilterConfig::default()).await;
    let dialer = TestNode::start(TCP, blocked("127.0.0.0/8")).await;
    let named: Multiaddr = target
        .address()
        .await
        .to_string()
        .replace("/ip4/127.0.0.1/", "/dns4/localhost/")
        .parse()
        .expect("named address");
    let error = dialer
        .handle
        .connect_peer(named)
        .await
        .expect_err("blocked dial");
    assert!(error.to_string().contains("ip_filter"), "{error}");
    dialer.stop().await;
    target.stop().await;
}

#[tokio::test]
async fn an_invalid_rule_stops_the_node_from_starting() {
    let cfg = NodeConfig {
        ip_filter: blocked("not-an-ip"),
        ..NodeConfig::default()
    };
    assert!(cfg.validate().is_err());
}
