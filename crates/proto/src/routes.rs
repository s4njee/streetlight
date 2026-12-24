//! The addresses a computer can be reached at (REACH-2): on its own network, or through a VPN such
//! as Tailscale or WireGuard.
use std::net::{IpAddr, Ipv6Addr};

use crate::control::HostRoute;

/// The most routes a host tells.
pub const MAX_ROUTES: usize = 16;

/// Interfaces for containers and virtual machines, which no other computer can reach.
const INSIDE: [&str; 11] = ["docker", "br-", "veth", "virbr", "vmnet", "vnet", "bridge", "podman", "cni", "awdl", "llw"];
/// Interfaces a VPN makes. On a Mac, any of them is a `utun`.
const VPN: [&str; 7] = ["tailscale", "wg", "tun", "utun", "zt", "ppp", "nebula"];

/// Tailscale gives its computers these, whatever its interface is called.
fn tailscale(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => { let [a, b, ..] = v4.octets(); a == 100 && (64..128).contains(&b) }
        IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn link_local(v6: Ipv6Addr) -> bool { v6.segments()[0] & 0xffc0 == 0xfe80 }

/// Whether another computer could use it: a link-local address needs the viewer's own interface.
pub fn usable(address: IpAddr) -> bool {
    !address.is_unspecified() && !address.is_loopback() && !address.is_multicast() && match address {
        IpAddr::V4(v4) => !v4.is_link_local() && !v4.is_broadcast(),
        IpAddr::V6(v6) => !link_local(v6) && v6.to_ipv4_mapped().is_none(),
    }
}

/// The route an interface's address makes, if other computers could use it.
fn route(name: &str, address: IpAddr) -> Option<HostRoute> {
    if !usable(address) || INSIDE.iter().any(|prefix| name.starts_with(prefix)) { return None; }
    Some(HostRoute { address, vpn: tailscale(address) || VPN.iter().any(|prefix| name.starts_with(prefix)) })
}

/// This computer's own, those on its network first.
#[cfg(feature = "net")]
pub fn own() -> std::io::Result<Vec<HostRoute>> {
    let mut routes: Vec<_> = if_addrs::get_if_addrs()?.into_iter().filter_map(|i| route(&i.name, i.ip())).collect();
    // IPv4 first within each: an IPv6 address may be a temporary one.
    routes.sort_by_key(|r| (r.vpn, r.address.is_ipv6()));
    routes.dedup();
    routes.truncate(MAX_ROUTES);
    Ok(routes)
}

/// Whether this computer reaches `peer` through a VPN.
#[cfg(feature = "net")]
pub fn through_vpn(peer: IpAddr) -> bool {
    let peer = peer.to_canonical();
    if tailscale(peer) { return true; }
    // The system picks the source address by route; nothing is sent.
    let bind: std::net::SocketAddr = if peer.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
    let Some(local) = std::net::UdpSocket::bind(bind).ok()
        .and_then(|socket| { socket.connect((peer, 9)).ok()?; Some(socket.local_addr().ok()?.ip()) }) else { return false };
    own().is_ok_and(|routes| routes.iter().any(|r| r.address == local && r.vpn))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_vpns_and_leaves_out_what_no_one_else_can_reach() {
        let vpn = |name: &str, address: &str| route(name, address.parse().unwrap()).map(|r| r.vpn);
        assert_eq!(vpn("enp18s0", "192.168.1.96"), Some(false));
        assert_eq!(vpn("en0", "2001:db8::5"), Some(false));
        assert_eq!(vpn("tailscale0", "100.101.102.103"), Some(true));
        assert_eq!(vpn("utun4", "100.64.0.1"), Some(true));
        assert_eq!(vpn("Tailscale", "fd7a:115c:a1e0::1"), Some(true));
        assert_eq!(vpn("wg0", "10.8.0.1"), Some(true));
        assert_eq!(vpn("eth0", "100.128.0.1"), Some(false), "just past Tailscale's range");
        for (name, address) in [("docker0", "172.17.0.1"), ("lo", "127.0.0.1"), ("en0", "fe80::1"), ("en0", "169.254.3.4"), ("br-12ab", "172.18.0.1")] {
            assert_eq!(vpn(name, address), None, "{name} {address}");
        }
    }

    #[test]
    #[cfg(feature = "net")]
    fn its_own_loopback_is_no_vpn() { assert!(!through_vpn("127.0.0.1".parse().unwrap())); }
}
