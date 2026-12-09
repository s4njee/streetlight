//! mDNS discovery of hosts on the LAN.

use std::{collections::BTreeMap, time::{Duration, Instant}};

use serde::Serialize;
use streetlight_proto::control::MDNS_SERVICE;

#[derive(Debug, Clone, Serialize)]
pub struct Discovered {
    pub name: String,
    pub addr: String,
    /// The host's TXT records, such as its implementation and version.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub txt: BTreeMap<String, String>,
}

/// Browse for Streetlight hosts for `timeout` and return every host seen.
pub fn browse(timeout: Duration) -> Vec<Discovered> {
    browse_service(MDNS_SERVICE, timeout)
}

/// Browse for hosts advertising `service` (such as `_streetlight._udp.local.`) for `timeout`.
pub fn browse_service(service: &str, timeout: Duration) -> Vec<Discovered> {
    let Ok(d) = mdns_sd::ServiceDaemon::new() else { return vec![] };
    let Ok(rx) = d.browse(service) else { return vec![] };
    let deadline = Instant::now() + timeout;
    let mut out: Vec<Discovered> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) => {
                let name = info.get_fullname().trim_end_matches(service).trim_end_matches('.').to_string();
                let txt = info.get_properties().iter().map(|p| (p.key().to_string(), p.val_str().to_string())).collect();
                let port = info.get_port();
                // Prefer IPv4 for predictability on home LANs.
                let mut addrs: Vec<_> = info.get_addresses().iter().map(|a| a.to_ip_addr()).collect();
                addrs.sort_by_key(|a| !a.is_ipv4());
                if let Some(ip) = addrs.first() {
                    let addr = std::net::SocketAddr::new(*ip, port).to_string();
                    if !out.iter().any(|h| h.addr == addr) {
                        out.push(Discovered { name, addr, txt });
                    }
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let _ = d.shutdown();
    out
}
