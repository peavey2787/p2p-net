# IP block and allow lists

`ip_filter` controls which IP addresses a node connects with. Both lists are empty by
default, which filters nothing.

```json
{
  "ip_filter": {
    "blocked": ["203.0.113.9", "198.51.100.0/24"],
    "allowed_inbound": ["192.168.1.0/24", "fd00::/8"]
  }
}
```

Entries are single addresses or CIDR ranges, IPv4 or IPv6. A config with an invalid
entry is rejected. Apps can check user input with `text.parse::<p2p_net::IpRule>()`.

| List | Effect |
| --- | --- |
| `blocked` | Never dial these addresses and never accept a connection from them. Wins over `allowed_inbound`. |
| `allowed_inbound` | When not empty, accept incoming connections only from these addresses. The node can still dial anyone. |

## How it is enforced

- Incoming connections are refused before the handshake, from the address the
  connection really comes from.
- Dials are refused before a connection attempt is made. Hostnames are checked again
  after they resolve, so a DNS name cannot reach a blocked address.
- `connect_peer` returns an error naming `ip_filter` when the address it is given, or
  the address its hostname resolves to, is blocked.

## What it cannot see

- **Relayed connections** show the relay's address, not the far peer's. A blocked host
  can still reach the node through a relay that is not blocked. With `allowed_inbound`
  set, incoming relayed connections are always refused.
- **Browsers** resolve hostnames themselves, so a browser node can only filter
  addresses written as IPs. Incoming browser connections have no visible IP, so
  `allowed_inbound` refuses them all.
- The built-in TURN server is not a libp2p connection and is not covered. Use a
  firewall for it.
