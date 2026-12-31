//! Enforces `NodeConfig.ip_filter` on the swarm: incoming connections are
//! refused before their handshake, and dials are refused in the transport,
//! where hostnames are already resolved and each address is tried on its own.

use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use libp2p::core::transport::{
    Boxed, DialOpts, ListenerId, PortUse, Transport, TransportError, TransportEvent,
};
use libp2p::core::Endpoint;
use libp2p::swarm::{
    dummy, ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm,
};
use libp2p::{Multiaddr, PeerId};

use crate::connectivity::ip_filter::IpFilter;

fn refused(address: &Multiaddr) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{address} is refused by ip_filter"),
    )
}

/// Refuses filtered addresses at the earliest point the swarm offers.
pub struct IpFilterBehaviour {
    filter: IpFilter,
}

impl IpFilterBehaviour {
    pub(super) fn new(filter: IpFilter) -> Self {
        Self { filter }
    }
}

impl NetworkBehaviour for IpFilterBehaviour {
    type ConnectionHandler = dummy::ConnectionHandler;
    type ToSwarm = Infallible;

    fn handle_pending_inbound_connection(
        &mut self,
        _: ConnectionId,
        _: &Multiaddr,
        remote_addr: &Multiaddr,
    ) -> Result<(), ConnectionDenied> {
        if self.filter.admits_inbound(remote_addr) {
            Ok(())
        } else {
            Err(ConnectionDenied::new(refused(remote_addr)))
        }
    }

    fn handle_established_inbound_connection(
        &mut self,
        _: ConnectionId,
        _: PeerId,
        _: &Multiaddr,
        _: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        Ok(dummy::ConnectionHandler)
    }

    /// Fails a dial at once when every address it names is blocked, so callers
    /// get an error instead of a later event. Mixed dials go ahead; the
    /// transport refuses their blocked addresses.
    fn handle_pending_outbound_connection(
        &mut self,
        _: ConnectionId,
        _: Option<PeerId>,
        addresses: &[Multiaddr],
        _: Endpoint,
    ) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        match addresses.first() {
            Some(first) if !addresses.iter().any(|a| self.filter.admits_outbound(a)) => {
                Err(ConnectionDenied::new(refused(first)))
            }
            _ => Ok(Vec::new()),
        }
    }

    fn handle_established_outbound_connection(
        &mut self,
        _: ConnectionId,
        _: PeerId,
        _: &Multiaddr,
        _: Endpoint,
        _: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        Ok(dummy::ConnectionHandler)
    }

    fn on_swarm_event(&mut self, _: FromSwarm) {}

    fn on_connection_handler_event(
        &mut self,
        _: PeerId,
        _: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        libp2p::core::util::unreachable(event)
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        Poll::Pending
    }
}

/// Transport wrapper that never dials a blocked address.
pub(super) struct IpFilterTransport<O> {
    inner: Boxed<O>,
    filter: IpFilter,
}

impl<O> IpFilterTransport<O> {
    pub(super) fn new(inner: Boxed<O>, filter: &IpFilter) -> Self {
        Self {
            inner,
            filter: filter.clone(),
        }
    }
}

impl<O: 'static> Transport for IpFilterTransport<O> {
    type Output = O;
    type Error = io::Error;
    type ListenerUpgrade = <Boxed<O> as Transport>::ListenerUpgrade;
    type Dial = <Boxed<O> as Transport>::Dial;

    fn listen_on(
        &mut self,
        id: ListenerId,
        addr: Multiaddr,
    ) -> Result<(), TransportError<Self::Error>> {
        self.inner.listen_on(id, addr)
    }

    fn remove_listener(&mut self, id: ListenerId) -> bool {
        self.inner.remove_listener(id)
    }

    fn dial(
        &mut self,
        addr: Multiaddr,
        opts: DialOpts,
    ) -> Result<Self::Dial, TransportError<Self::Error>> {
        if !self.filter.admits_outbound(&addr) {
            return Err(TransportError::Other(refused(&addr)));
        }
        self.inner.dial(addr, opts)
    }

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<TransportEvent<Self::ListenerUpgrade, Self::Error>> {
        Pin::new(&mut self.inner).poll(cx)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::connectivity::ip_filter::IpFilterConfig;
    use crate::stack::dns_transport::OsDnsTransport;
    use libp2p::tcp;

    /// Addresses found by discovery can still hold a hostname when dialed.
    #[tokio::test]
    async fn a_name_resolved_inside_the_transport_is_still_filtered() {
        let filter = IpFilter::new(&IpFilterConfig {
            blocked: vec!["127.0.0.0/8".into()],
            ..IpFilterConfig::default()
        })
        .expect("filter");
        let tcp = tcp::tokio::Transport::new(tcp::Config::default());
        let mut transport = OsDnsTransport::new(IpFilterTransport::new(tcp.boxed(), &filter));
        let opts = DialOpts {
            role: Endpoint::Dialer,
            port_use: PortUse::Reuse,
        };
        let dial = transport
            .dial("/dns4/localhost/tcp/9".parse().unwrap(), opts)
            .expect("a name has no address to refuse yet");
        let error = dial.await.expect_err("blocked address");
        assert!(error.to_string().contains("ip_filter"), "{error}");
    }
}
