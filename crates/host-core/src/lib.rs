//! Shared Streetlight host protocol and UDP media. No desktop or encoder SDKs.
pub mod adaptive;
pub mod chat;
pub mod control;
pub mod history;
pub mod media;
pub mod storage;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub mod transfer;
#[cfg(feature = "desktop")]
pub mod desktop;

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

fn bind_wildcard_udp(port: u16) -> std::io::Result<UdpSocket> {
    let dual_stack = || -> std::io::Result<UdpSocket> {
        let socket = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
        // The default is IPv6-only on Windows. Set this before binding so the
        // same listener can actually receive packets from both address families.
        socket.set_only_v6(false)?;
        socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
        Ok(socket.into())
    };
    dual_stack().or_else(|_| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)))
}
