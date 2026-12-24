//! Resolve both address families and race only transport handshakes.
use std::collections::{HashSet, VecDeque};
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::task::JoinSet;

use crate::CONTROL_PORT;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const STAGGER: Duration = Duration::from_millis(250);
const MAX_CANDIDATES: usize = 8;

pub fn resolve(host: &str) -> Result<SocketAddr> {
    Ok(resolve_candidates(host)?[0])
}

pub(super) fn resolve_candidates(host: &str) -> Result<Vec<SocketAddr>> {
    let (name, port) = if let Some(bracketed) = host.strip_prefix('[') {
        let (literal, suffix) = bracketed
            .split_once(']')
            .context("missing closing IPv6 bracket")?;
        let port = if suffix.is_empty() {
            CONTROL_PORT
        } else {
            suffix
                .strip_prefix(':')
                .context("invalid IPv6 port")?
                .parse()
                .context("invalid IPv6 port")?
        };
        (literal, port)
    } else if host.bytes().filter(|&b| b == b':').count() == 1 {
        let (name, port) = host.rsplit_once(':').unwrap();
        (name, port.parse().context("invalid host port")?)
    } else {
        (host, CONTROL_PORT)
    };
    ensure!(!name.is_empty() && port != 0, "empty host or invalid port");
    #[cfg(target_vendor = "apple")]
    if name.parse::<std::net::Ipv4Addr>().is_ok() {
        return darwin_ipv4_literal(name, port);
    }
    // Preserve a named or numeric IPv6 scope by letting getaddrinfo see the
    // literal without its brackets. (str, u16) also supports ordinary DNS.
    let addresses: Vec<_> = (name, port).to_socket_addrs()?.collect();
    ensure!(!addresses.is_empty(), "can't resolve {host}");
    Ok(addresses)
}

/// Use Darwin's resolver for IPv4 literals too. The Rust socket-address
/// parser would otherwise bypass DNS64/NAT64 address synthesis.
#[cfg(target_vendor = "apple")]
fn darwin_ipv4_literal(name: &str, port: u16) -> Result<Vec<SocketAddr>> {
    use std::ffi::{CStr, CString};
    use std::{io, mem, ptr};

    struct Addresses(*mut libc::addrinfo);
    impl Drop for Addresses {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { libc::freeaddrinfo(self.0) }
            }
        }
    }

    let node = CString::new(name)?;
    let service = CString::new(port.to_string())?;
    let mut hints: libc::addrinfo = unsafe { mem::zeroed() };
    hints.ai_family = libc::AF_UNSPEC;
    hints.ai_socktype = libc::SOCK_DGRAM;
    hints.ai_protocol = libc::IPPROTO_UDP;
    hints.ai_flags = libc::AI_DEFAULT;
    let mut head = ptr::null_mut();
    let rc = unsafe { libc::getaddrinfo(node.as_ptr(), service.as_ptr(), &hints, &mut head) };
    if rc != 0 {
        let detail = unsafe { CStr::from_ptr(libc::gai_strerror(rc)) };
        anyhow::bail!("can't resolve {name}: {}", detail.to_string_lossy());
    }
    let entries = Addresses(head);
    let mut candidates = Vec::new();
    let mut item = entries.0;
    while let Some(address) = unsafe { item.as_ref() } {
        item = address.ai_next;
        let expected = match address.ai_family {
            libc::AF_INET => mem::size_of::<libc::sockaddr_in>(),
            libc::AF_INET6 => mem::size_of::<libc::sockaddr_in6>(),
            _ => continue,
        };
        // getaddrinfo owns this buffer until Addresses is dropped. Copy only
        // the validated length into socket2's aligned, zeroed storage.
        let (_, raw) = unsafe {
            socket2::SockAddr::try_init(|output, length| {
                if address.ai_addr.is_null() || address.ai_addrlen as usize != expected {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid resolver address",
                    ));
                }
                ptr::copy_nonoverlapping(
                    address.ai_addr.cast::<u8>(),
                    output.cast::<u8>(),
                    expected,
                );
                *length = address.ai_addrlen;
                Ok(())
            })?
        };
        if let Some(candidate) = raw.as_socket() {
            candidates.push(candidate);
        }
    }
    ensure!(!candidates.is_empty(), "can't resolve {name}");
    Ok(candidates)
}

fn interleave(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let prefer_v6 = addresses.first().is_some_and(SocketAddr::is_ipv6);
    let mut seen = HashSet::new();
    let (mut preferred, mut other) = (VecDeque::new(), VecDeque::new());
    for address in addresses {
        if !seen.insert(address) {
            continue;
        }
        if address.is_ipv6() == prefer_v6 {
            preferred.push_back(address);
        } else {
            other.push_back(address);
        }
    }
    let mut out = Vec::new();
    while out.len() < MAX_CANDIDATES {
        let Some(next) = preferred.pop_front().or_else(|| other.pop_front()) else {
            break;
        };
        out.push(next);
        std::mem::swap(&mut preferred, &mut other);
    }
    out
}

/// The addresses a saved host is known by, besides those in `first`: where it last was, then those
/// on a network this device is on, then the rest.
pub(super) fn known_routes(host: &crate::store::KnownHost, first: &[SocketAddr]) -> Vec<SocketAddr> {
    let networks = streetlight_proto::wake::local_networks().unwrap_or_default();
    known_routes_on(host, first, &networks)
}

fn known_routes_on(host: &crate::store::KnownHost, first: &[SocketAddr], networks: &[streetlight_proto::wake::LocalNetwork]) -> Vec<SocketAddr> {
    let last: Option<SocketAddr> = host.last_addr.parse().ok();
    // The host listens on one port at all its addresses.
    let port = first.first().or(last.as_ref()).map_or(CONTROL_PORT, SocketAddr::port);
    let near = |address: std::net::IpAddr| matches!(address, std::net::IpAddr::V4(v4) if networks.iter().any(|n| n.holds(v4)));
    let mut routes: Vec<_> = host.routes.iter().map(|route| (!near(route.address), route.vpn, SocketAddr::new(route.address, port))).collect();
    routes.sort_by_key(|&(far, vpn, _)| (far, vpn));
    let mut seen: HashSet<_> = first.iter().copied().collect();
    last.into_iter().chain(routes.into_iter().map(|(.., address)| address)).filter(|address| seen.insert(*address)).collect()
}

/// Connects to whichever address answers first. `others` are tried after `addresses`, and count
/// only when the host there is `wanted`: someone else's network may have another at the same one.
pub(super) async fn connect_transport(
    addresses: Vec<SocketAddr>,
    others: Vec<SocketAddr>,
    wanted: Option<&str>,
    config: quinn::ClientConfig,
) -> Result<(quinn::Endpoint, quinn::Connection, SocketAddr)> {
    let mut attempts = JoinSet::new();
    let mut candidates = interleave(addresses);
    // Each waits for those before it, so more than this would take longer than is worth waiting.
    candidates.truncate(MAX_CANDIDATES - others.len().min(MAX_CANDIDATES / 2));
    let named = candidates.len();
    candidates.extend(others);
    candidates.truncate(MAX_CANDIDATES);
    for (index, address) in candidates.into_iter().enumerate() {
        let config = config.clone();
        attempts.spawn(async move {
            if index != 0 {
                tokio::time::sleep(STAGGER * index as u32).await;
            }
            let bind = if address.is_ipv6() {
                "[::]:0"
            } else {
                "0.0.0.0:0"
            };
            let mut endpoint = quinn::Endpoint::client(bind.parse()?)?;
            endpoint.set_default_client_config(config);
            let conn = endpoint.connect(address, "streetlight")?.await?;
            Ok::<_, anyhow::Error>((endpoint, conn, address, index < named))
        });
    }
    // Drop the other handshakes as soon as one route responds. The caller
    // checks its certificate before sending Hello or considering pairing.
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let (mut last_error, mut stranger) = (None, None);
        while let Some(attempt) = attempts.join_next().await {
            match attempt? {
                Ok((endpoint, conn, address, named)) => {
                    let right = wanted.is_none_or(|wanted| streetlight_proto::net::peer_fingerprint(&conn)
                        .is_some_and(|fp| streetlight_proto::pair::fingerprint_hex(&fp) == wanted));
                    if right { return Ok((endpoint, conn, address)); }
                    // At the address the person chose, a different host is for the caller to
                    // report, unless the right one answers elsewhere.
                    if named { stranger.get_or_insert((endpoint, conn, address)); }
                    else { conn.close(0u32.into(), PROBE_CLOSE); }
                }
                Err(error) => last_error = Some(error),
            }
        }
        if let Some(stranger) = stranger { return Ok(stranger); }
        if last_error.as_ref().is_some_and(crate::versions::incompatible) { anyhow::bail!(crate::versions::INCOMPATIBLE); }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no addresses to connect to")))
    })
    .await
    .context("connection timed out")?
}

/// One route to a host, learned from a transport handshake alone.
#[derive(Debug, Clone)]
pub struct Probe {
    pub addr: SocketAddr,
    /// The host certificate's fingerprint, as hex.
    pub fingerprint: String,
    /// Round trip measured by the handshake.
    pub rtt: Duration,
}

/// The reason a probe closes its connection; hosts log it quietly.
pub const PROBE_CLOSE: &[u8] = b"probe";

/// Handshakes with every address at once and closes each connection without saying Hello, so
/// the host starts no session. Returns when every address has answered or failed, `settle`
/// after the first answer, or at `timeout`. Addresses still pending then are left out.
pub fn probe(
    addresses: &[String],
    data_dir: &std::path::Path,
    settle: Duration,
    timeout: Duration,
) -> Result<Vec<(String, std::result::Result<Probe, String>)>> {
    use streetlight_proto::net::{self, Identity};
    let identity = Identity::load_or_create(data_dir, "client")?;
    let config = net::desktop_client_config(&identity)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(async move {
        let mut attempts = JoinSet::new();
        for text in addresses.iter().cloned() {
            let config = config.clone();
            attempts.spawn(async move {
                let query = text.clone();
                let result = async {
                    let address = tokio::task::spawn_blocking(move || {
                        resolve_candidates(&query)?.into_iter().next().context("no address")
                    }).await??;
                    let bind = if address.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
                    let mut endpoint = quinn::Endpoint::client(bind.parse()?)?;
                    endpoint.set_default_client_config(config);
                    let conn = endpoint.connect(address, "streetlight")?.await?;
                    let fingerprint = net::peer_fingerprint(&conn)
                        .map(|fp| streetlight_proto::pair::fingerprint_hex(&fp))
                        .context("host sent no certificate")?;
                    let rtt = conn.rtt();
                    conn.close(0u32.into(), PROBE_CLOSE);
                    // Let the close go out before the endpoint is dropped.
                    let _ = tokio::time::timeout(Duration::from_millis(20), endpoint.wait_idle()).await;
                    Ok::<_, anyhow::Error>(Probe { addr: address, fingerprint, rtt })
                }
                .await;
                (text, result.map_err(|e| format!("{e:#}")))
            });
        }
        let mut out = Vec::new();
        let mut deadline = tokio::time::Instant::now() + timeout;
        loop {
            let next = tokio::time::timeout_at(deadline, attempts.join_next()).await;
            let Ok(Some(joined)) = next else { break };
            let Ok((text, result)) = joined else { continue };
            if result.is_ok() {
                deadline = deadline.min(tokio::time::Instant::now() + settle);
            }
            out.push((text, result));
        }
        attempts.abort_all();
        Ok(out)
    });
    // An OS name lookup may outlast the probe. It must not keep the caller waiting after
    // the deadline or hold up the handshake with another numeric address.
    rt.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_default_and_explicit_ipv6_ports() {
        assert_eq!(
            resolve("[::1]").unwrap(),
            SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], CONTROL_PORT))
        );
        assert_eq!(resolve("::1").unwrap(), resolve("[::1]").unwrap());
        assert_eq!(resolve("[::1]:48984").unwrap().port(), 48984);
        assert!(resolve("[::1]junk").is_err());
        assert!(resolve("127.0.0.1:0").is_err());
    }

    #[test]
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    fn resolves_a_named_link_local_scope() {
        let literal = if cfg!(target_vendor = "apple") {
            "[fe80::1%lo0]:48984"
        } else {
            "[fe80::1%lo]:48984"
        };
        let SocketAddr::V6(route) = resolve(literal).unwrap() else {
            panic!("expected IPv6")
        };
        assert_eq!(route.port(), 48984);
        assert_ne!(route.scope_id(), 0);
    }

    #[test]
    #[cfg(target_vendor = "apple")]
    fn darwin_numeric_ipv4_keeps_the_requested_udp_port() {
        let routes = resolve_candidates("127.0.0.1:48984").unwrap();
        assert!(
            routes
                .iter()
                .any(|addr| addr.ip().to_canonical().is_loopback())
        );
        assert!(routes.iter().all(|addr| addr.port() == 48984));
    }

    #[test]
    fn alternates_families_and_deduplicates_without_reordering_each_family() {
        let a = "[::1]:1001".parse().unwrap();
        let b = "[::1]:1002".parse().unwrap();
        let c = "127.0.0.1:1001".parse().unwrap();
        let d = "127.0.0.1:1002".parse().unwrap();
        assert_eq!(interleave(vec![a, a, b, c, d]), [a, c, b, d]);
        assert_eq!(interleave(vec![c, d, a, b]), [c, a, d, b]);
    }

    #[tokio::test]
    async fn reachable_family_wins_without_waiting_for_dead_preferred_route() {
        use streetlight_proto::net::{self, Identity};
        let scratch = tempfile::tempdir().unwrap();
        let server_identity = Identity::load_or_create(scratch.path(), "host").unwrap();
        let viewer_identity = Identity::load_or_create(scratch.path(), "client").unwrap();
        let Ok(ignored) = std::net::UdpSocket::bind("[::1]:0") else {
            return;
        };
        let other = quinn::Endpoint::server(
            net::desktop_server_config(&server_identity).unwrap(),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let peer = other.local_addr().unwrap();
        let capture = tokio::spawn(async move { other.accept().await.unwrap().await.unwrap() });
        let client = connect_transport(
            vec![ignored.local_addr().unwrap(), peer],
            Vec::new(),
            None,
            net::desktop_client_config(&viewer_identity).unwrap(),
        );
        let (_endpoint, connection, selected) =
            tokio::time::timeout(Duration::from_secs(2), client)
                .await
                .expect("IPv4 must not wait through the IPv6 deadline")
                .unwrap();
        assert_eq!(selected, peer);
        assert_eq!(
            net::peer_fingerprint(&connection).unwrap(),
            server_identity.fingerprint()
        );
        capture.await.unwrap();
    }

    fn saved(routes: &[(&str, bool)]) -> crate::store::KnownHost {
        serde_json::from_value(serde_json::json!({ "fingerprint": "fp", "name": "PC", "last_addr": "192.168.1.96:47800",
            "routes": routes.iter().map(|(address, vpn)| serde_json::json!({ "address": address, "vpn": vpn })).collect::<Vec<_>>() })).unwrap()
    }

    #[test]
    fn a_saved_hosts_other_addresses_are_tried_nearest_first() {
        let host = saved(&[("192.168.1.96", false), ("10.1.0.5", false), ("100.64.0.8", true)]);
        let network = |address: &str| streetlight_proto::wake::LocalNetwork { address: address.parse().unwrap(), mask: "255.255.255.0".parse().unwrap() };
        let to = |first: &[&str], networks: &[streetlight_proto::wake::LocalNetwork]| {
            let first: Vec<SocketAddr> = first.iter().map(|a| a.parse().unwrap()).collect();
            known_routes_on(&host, &first, networks).into_iter().map(|a| a.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(to(&["100.64.0.8:47800"], &[network("10.1.0.20")]), ["192.168.1.96:47800", "10.1.0.5:47800"]);
        assert_eq!(to(&[], &[network("10.1.0.20")]), ["192.168.1.96:47800", "10.1.0.5:47800", "100.64.0.8:47800"]);
        assert_eq!(to(&["192.168.1.96:5000"], &[])[1], "10.1.0.5:5000", "the same port everywhere");
    }

    #[tokio::test]
    async fn only_the_wanted_host_counts_at_another_address() {
        use streetlight_proto::{net::{self, Identity}, pair::fingerprint_hex};
        let scratch = tempfile::tempdir().unwrap();
        let viewer = Identity::load_or_create(scratch.path(), "client").unwrap();
        let host = |name: &str| {
            let identity = Identity::load_or_create(scratch.path(), name).unwrap();
            let endpoint = quinn::Endpoint::server(net::desktop_server_config(&identity).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
            let address = endpoint.local_addr().unwrap();
            tokio::spawn(async move { while let Some(incoming) = endpoint.accept().await { tokio::spawn(async move { if let Ok(conn) = incoming.await { conn.closed().await; } }); } });
            (address, fingerprint_hex(&identity.fingerprint()))
        };
        let ((right, wanted), (stranger, _)) = (host("right"), host("stranger"));
        let connect = async |named: Vec<SocketAddr>, others: Vec<SocketAddr>| connect_transport(named, others, Some(&wanted), net::desktop_client_config(&viewer).unwrap()).await;
        assert_eq!(connect(vec![stranger], vec![right]).await.unwrap().2, right);
        assert_eq!(connect(vec![], vec![stranger, right]).await.unwrap().2, right);
        // Only the address the person chose may lead to a host they haven't met.
        assert_eq!(connect(vec![stranger], vec![]).await.unwrap().2, stranger);
        assert!(connect(vec![], vec![stranger]).await.is_err());
    }
}
