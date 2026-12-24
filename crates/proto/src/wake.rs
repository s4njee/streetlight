//! Wake-on-LAN (REACH-1): the packet that turns a sleeping PC on, sent on every local network the
//! PC may be on. Nothing answers it, so sending says nothing about whether the PC woke.
use std::{io, net::{Ipv4Addr, SocketAddrV4, UdpSocket}};

use crate::control::WakeTarget;

/// The discard port, which a sleeping PC's network card doesn't look at.
const PORT: u16 = 9;

/// Six bytes of ones, then the card's address sixteen times.
pub fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0xff; 102];
    for copy in packet[6..].chunks_exact_mut(6) { copy.copy_from_slice(&mac); }
    packet
}

/// An IPv4 network this computer is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalNetwork { pub address: Ipv4Addr, pub mask: Ipv4Addr }

impl LocalNetwork {
    pub fn holds(&self, address: Ipv4Addr) -> bool {
        let mask = u32::from(self.mask);
        mask != 0 && u32::from(self.address) & mask == u32::from(address) & mask
    }

    /// None for a link to a single other computer, such as a VPN's, where nothing is broadcast.
    pub fn broadcast(&self) -> Option<Ipv4Addr> {
        let mask = u32::from(self.mask);
        (mask.count_ones() < 31).then(|| Ipv4Addr::from(u32::from(self.address) | !mask))
    }
}

/// This computer's IPv4 addresses, with their interfaces' names.
pub fn interface_addresses() -> io::Result<Vec<(String, Ipv4Addr)>> {
    Ok(if_addrs::get_if_addrs()?.into_iter().filter(|i| !i.is_loopback()).filter_map(|i| match i.addr {
        if_addrs::IfAddr::V4(v4) => Some((i.name, v4.ip)),
        if_addrs::IfAddr::V6(_) => None,
    }).collect())
}

pub fn local_networks() -> io::Result<Vec<LocalNetwork>> {
    Ok(if_addrs::get_if_addrs()?.into_iter().filter(|i| !i.is_loopback()).filter_map(|i| match i.addr {
        if_addrs::IfAddr::V4(v4) => Some(LocalNetwork { address: v4.ip, mask: v4.netmask }),
        if_addrs::IfAddr::V6(_) => None,
    }).collect())
}

/// Where to send from and to for `target`: its own network's broadcast address, from this
/// computer's address there.
fn routes(target: &WakeTarget, networks: &[LocalNetwork]) -> Vec<(Ipv4Addr, Ipv4Addr)> {
    networks.iter().filter(|network| network.holds(target.address))
        .filter_map(|network| Some((network.address, network.broadcast()?))).collect()
}

/// Wakes the PC these targets belong to. False when this computer is on none of its networks.
pub fn send(targets: &[WakeTarget]) -> io::Result<bool> {
    let networks = local_networks()?;
    let (mut sent, mut failed) = (false, None);
    for target in targets.iter().filter(|target| target.valid()) {
        for (from, to) in routes(target, &networks) {
            match send_from(from, to, target.mac) {
                Ok(()) => sent = true,
                Err(error) => failed = Some(error),
            }
        }
    }
    match failed { Some(error) if !sent => Err(error), _ => Ok(sent) }
}

fn send_from(from: Ipv4Addr, to: Ipv4Addr, mac: [u8; 6]) -> io::Result<()> {
    let socket = UdpSocket::bind((from, 0))?;
    socket.set_broadcast(true)?;
    // A few, as one on Wi-Fi can be lost and nothing says so.
    for _ in 0..3 { socket.send_to(&magic_packet(mac), SocketAddrV4::new(to, PORT))?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_packet_is_ones_and_the_address_sixteen_times() {
        let packet = magic_packet([1, 2, 3, 4, 5, 6]);
        assert_eq!(packet[..6], [0xff; 6]);
        assert!(packet[6..].chunks(6).all(|copy| copy == [1, 2, 3, 4, 5, 6]) && packet[6..].len() == 96);
    }

    #[test]
    fn only_the_pcs_own_network_gets_it() {
        let network = |address: &str, mask: &str| LocalNetwork { address: address.parse().unwrap(), mask: mask.parse().unwrap() };
        let networks = [network("192.168.1.20", "255.255.255.0"), network("10.8.0.2", "255.255.255.255"), network("10.1.2.3", "255.255.0.0")];
        let target = |address: &str| WakeTarget { address: address.parse().unwrap(), mac: [2, 0, 0, 0, 0, 1] };
        let to = |address: &str| routes(&target(address), &networks).into_iter().map(|(_, to)| to.to_string()).collect::<Vec<_>>();
        assert_eq!(to("192.168.1.9"), ["192.168.1.255"]);
        assert_eq!(to("10.1.9.9"), ["10.1.255.255"]);
        assert!(to("192.168.2.9").is_empty());
        assert!(to("10.8.0.2").is_empty(), "a VPN's link has no broadcast");
        assert!(!send(&[WakeTarget { address: "203.0.113.7".parse().unwrap(), mac: [2, 0, 0, 0, 0, 1] }]).unwrap());
    }
}
