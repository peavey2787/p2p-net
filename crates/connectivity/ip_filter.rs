//! IP block and allow lists for the node's libp2p connections.
//!
//! Rules match the address a connection really uses, never addresses a peer
//! merely claims. A relayed connection carries no IP for the far peer, so the
//! block list cannot see one there and the inbound allow list refuses it.

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

use libp2p::multiaddr::Protocol;
use libp2p::Multiaddr;
use serde::{Deserialize, Serialize};

use crate::common::error::{config_error, NetError};

/// `NodeConfig.ip_filter`: single addresses (`203.0.113.9`) or CIDR ranges
/// (`10.0.0.0/8`, `fd00::/8`). Both lists are empty, and inactive, by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IpFilterConfig {
    /// Never connect to, or accept a connection from, these addresses.
    pub blocked: Vec<String>,
    /// When not empty, accept incoming connections only from these addresses.
    /// Outgoing connections are unaffected. `blocked` wins over this list.
    pub allowed_inbound: Vec<String>,
}

impl IpFilterConfig {
    pub fn is_active(&self) -> bool {
        !self.blocked.is_empty() || !self.allowed_inbound.is_empty()
    }

    pub fn validate(&self) -> Result<(), NetError> {
        IpFilter::new(self).map(|_| ())
    }
}

/// One parsed address or CIDR range. Parse with `str::parse` to check user
/// input before it reaches a node config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpRule {
    network: IpAddr,
    prefix: u8,
}

/// Text that is neither an IP address nor a CIDR range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidIpRule(String);

impl fmt::Display for InvalidIpRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not an IP address or CIDR range", self.0)
    }
}

impl std::error::Error for InvalidIpRule {}

impl FromStr for IpRule {
    type Err = InvalidIpRule;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse_rule(text.trim()).ok_or_else(|| InvalidIpRule(text.to_string()))
    }
}

fn parse_rule(text: &str) -> Option<IpRule> {
    let (address, prefix) = match text.split_once('/') {
        Some((address, prefix)) => (address, Some(prefix.parse::<u8>().ok()?)),
        None => (text, None),
    };
    let network: IpAddr = address.parse().ok()?;
    let width = address_width(network);
    let prefix = prefix.unwrap_or(width);
    (prefix <= width).then_some(IpRule { network, prefix })
}

fn address_width(ip: IpAddr) -> u8 {
    if ip.is_ipv4() {
        32
    } else {
        128
    }
}

impl IpRule {
    /// Whether `ip` is in this range. An IPv4-mapped IPv6 address also counts
    /// as the IPv4 address it carries.
    pub fn contains(&self, ip: IpAddr) -> bool {
        self.contains_exact(ip) || self.contains_exact(ip.to_canonical())
    }

    fn contains_exact(&self, ip: IpAddr) -> bool {
        match (self.network, ip) {
            (IpAddr::V4(network), IpAddr::V4(ip)) => {
                self.same_network(u32::from(network).into(), u32::from(ip).into())
            }
            (IpAddr::V6(network), IpAddr::V6(ip)) => self.same_network(network.into(), ip.into()),
            _ => false,
        }
    }

    fn same_network(&self, network: u128, ip: u128) -> bool {
        let host_bits = u32::from(address_width(self.network) - self.prefix);
        (network ^ ip).checked_shr(host_bits).unwrap_or(0) == 0
    }
}

/// `IpFilterConfig` with its rules parsed, as the running node enforces it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IpFilter {
    blocked: Vec<IpRule>,
    allowed_inbound: Vec<IpRule>,
}

impl IpFilter {
    pub fn new(cfg: &IpFilterConfig) -> Result<Self, NetError> {
        Ok(Self {
            blocked: parse_rules("ip_filter.blocked", &cfg.blocked)?,
            allowed_inbound: parse_rules("ip_filter.allowed_inbound", &cfg.allowed_inbound)?,
        })
    }

    /// Whether the node may dial `address`. A hostname has no IP to check yet;
    /// the transport asks again with the resolved address.
    pub fn admits_outbound(&self, address: &Multiaddr) -> bool {
        multiaddr_ip(address).is_none_or(|ip| !matches_any(&self.blocked, ip))
    }

    /// Whether the node may accept a connection from `address`.
    pub fn admits_inbound(&self, address: &Multiaddr) -> bool {
        match multiaddr_ip(address) {
            Some(ip) => {
                !matches_any(&self.blocked, ip)
                    && (self.allowed_inbound.is_empty() || matches_any(&self.allowed_inbound, ip))
            }
            None => self.allowed_inbound.is_empty(),
        }
    }
}

fn parse_rules(field: &str, rules: &[String]) -> Result<Vec<IpRule>, NetError> {
    rules
        .iter()
        .map(|rule| {
            rule.parse()
                .map_err(|err| config_error(format!("{field}: {err}")))
        })
        .collect()
}

fn matches_any(rules: &[IpRule], ip: IpAddr) -> bool {
    rules.iter().any(|rule| rule.contains(ip))
}

fn multiaddr_ip(address: &Multiaddr) -> Option<IpAddr> {
    address.iter().find_map(|protocol| match protocol {
        Protocol::Ip4(ip) => Some(ip.into()),
        Protocol::Ip6(ip) => Some(ip.into()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(blocked: &[&str], allowed_inbound: &[&str]) -> IpFilter {
        let owned = |rules: &[&str]| rules.iter().map(|rule| rule.to_string()).collect();
        IpFilter::new(&IpFilterConfig {
            blocked: owned(blocked),
            allowed_inbound: owned(allowed_inbound),
        })
        .expect("valid rules")
    }

    fn addr(text: &str) -> Multiaddr {
        text.parse().expect("multiaddr")
    }

    #[test]
    fn rules_accept_addresses_and_ranges_only() {
        for good in [
            "10.0.0.1",
            " 10.0.0.0/8 ",
            "0.0.0.0/0",
            "::1",
            "fd00::/8",
            "::/0",
        ] {
            assert!(good.parse::<IpRule>().is_ok(), "{good}");
        }
        for bad in [
            "",
            "host",
            "10.0.0.1/",
            "10.0.0.0/33",
            "::/129",
            "10.0.0.1/x",
            "10.0.0/8",
        ] {
            assert!(bad.parse::<IpRule>().is_err(), "{bad}");
        }
    }

    #[test]
    fn ranges_match_on_their_prefix() {
        let contains = |rule: &str, ip: &str| {
            rule.parse::<IpRule>()
                .unwrap()
                .contains(ip.parse().unwrap())
        };
        assert!(contains("10.1.0.0/16", "10.1.255.255"));
        assert!(!contains("10.1.0.0/16", "10.2.0.0"));
        assert!(contains("0.0.0.0/0", "203.0.113.9"));
        assert!(contains("::/0", "fd00::1"));
        assert!(!contains("0.0.0.0/0", "fd00::1"));
        assert!(contains("203.0.113.0/24", "::ffff:203.0.113.9"));
        assert!(!contains("fd00::1", "fd00::2"));
    }

    #[test]
    fn blocked_addresses_are_refused_both_ways() {
        let filter = filter(&["203.0.113.0/24"], &["203.0.113.9"]);
        let blocked = addr("/ip4/203.0.113.9/udp/1/quic-v1");
        assert!(!filter.admits_outbound(&blocked));
        assert!(
            !filter.admits_inbound(&blocked),
            "blocked wins over allowed"
        );
        assert!(filter.admits_outbound(&addr("/ip4/198.51.100.1/tcp/1")));
        assert!(filter.admits_outbound(&addr("/dns4/relay.example/tcp/443/wss")));
    }

    #[test]
    fn allow_list_limits_inbound_only() {
        let filter = filter(&[], &["192.168.1.0/24"]);
        assert!(filter.admits_inbound(&addr("/ip4/192.168.1.20/tcp/1")));
        assert!(!filter.admits_inbound(&addr("/ip4/10.0.0.2/tcp/1")));
        assert!(!filter.admits_inbound(&Multiaddr::empty()), "no visible IP");
        assert!(filter.admits_outbound(&addr("/ip4/10.0.0.2/tcp/1")));
    }

    #[test]
    fn empty_lists_admit_everything_and_bad_rules_name_their_field() {
        assert!(!IpFilterConfig::default().is_active());
        assert!(IpFilter::default().admits_inbound(&Multiaddr::empty()));
        let err = IpFilterConfig {
            blocked: vec!["nope".into()],
            ..IpFilterConfig::default()
        }
        .validate()
        .expect_err("invalid rule");
        assert!(err.to_string().contains("ip_filter.blocked"), "{err}");
    }
}
