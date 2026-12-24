//! Turns a paired PC on (REACH-1): from here when it is on this network, and otherwise through
//! another paired PC that is on and next to it.
use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use streetlight_proto::{control::{WakeRelayReply, WakeTarget}, wake};

use crate::{Client, ClientCaps, ConnectOptions, routes, store::KnownHosts};

/// How the packet went out. Nothing answers it: only the PC coming up shows that it worked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Sent {
    /// On this computer's own network
    Here,
    /// By this other PC, for the asleep one
    Through(String),
}

/// Sends Wake-on-LAN to the saved host with this fingerprint. Blocks for up to some seconds.
pub fn wake(data_dir: &Path, fingerprint: &str, client_name: &str) -> Result<Sent> {
    let known = KnownHosts::load(data_dir);
    let host = known.get(fingerprint).context("this computer isn't saved here")?;
    if host.wake_targets.is_empty() {
        bail!("this computer hasn't said how to wake it: connect to it once while it is on");
    }
    let here = wake::send(&host.wake_targets);
    if matches!(here, Ok(true)) { return Ok(Sent::Here); }
    // Elsewhere, or a system that lets apps broadcast nothing (iOS): ask the other paired PCs.
    let others: Vec<_> = known.hosts.iter().filter(|other| other.fingerprint != fingerprint).collect();
    let addresses: Vec<String> = others.iter().flat_map(|other| other.preferred_addr.iter().chain([&other.last_addr])).cloned().collect();
    let mut refused = None;
    if !addresses.is_empty() {
        let mut awake: Vec<_> = routes::probe(&addresses, data_dir, Duration::from_millis(500), Duration::from_secs(3))
            .unwrap_or_default().into_iter().filter_map(|(_, probe)| probe.ok()).collect();
        awake.sort_by_key(|probe| probe.rtt);
        let mut asked = std::collections::HashSet::new();
        for probe in awake {
            let Some(other) = others.iter().find(|other| other.fingerprint == probe.fingerprint) else { continue };
            if !asked.insert(probe.fingerprint.clone()) { continue; }
            let name = other.display_name.as_ref().unwrap_or(&other.name);
            match relay(data_dir, &probe, client_name, &host.wake_targets) {
                Ok(Some(WakeRelayReply::Sent)) => return Ok(Sent::Through(name.clone())),
                Ok(Some(WakeRelayReply::Denied)) => refused = Some(format!("{name} is on, but doesn't let this device wake other computers")),
                Ok(_) => {}
                Err(error) => tracing::debug!(%name, "could not ask it to wake another: {error:#}"),
            }
        }
    }
    if let Some(refused) = refused { bail!(refused); }
    match here {
        Err(error) => Err(error).context("the wake packet could not be sent"),
        _ => bail!("this device isn't on that computer's network, and no other paired computer there is on"),
    }
}

fn relay(data_dir: &Path, probe: &routes::Probe, client_name: &str, targets: &[WakeTarget]) -> Result<Option<WakeRelayReply>> {
    // It streams nothing.
    let caps = ClientCaps { codecs: Vec::new(), hdr: false, max_width: 0, max_height: 0, max_fps: 0, cursor_metadata: false, audio_channels: 0 };
    let options = ConnectOptions { host: probe.addr.to_string(), client_name: client_name.into(), data_dir: data_dir.into(), caps };
    let (client, welcome) = Client::connect_pinned(options, Some(&probe.fingerprint))?;
    let reply = if welcome.paired { client.relay_wake(targets.to_vec()) } else { Ok(None) };
    client.disconnect();
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(wake(dir.path(), "fp", "test").unwrap_err().to_string().contains("isn't saved"));
        let mut known = KnownHosts::default();
        known.insert("fp".into(), "PC".into(), "192.0.2.1:47800".into());
        known.save(dir.path()).unwrap();
        assert!(wake(dir.path(), "fp", "test").unwrap_err().to_string().contains("connect to it once"));
        // 203.0.113.0/24 is nobody's network.
        assert!(known.set_wake_targets("fp", vec![WakeTarget { address: "203.0.113.9".parse().unwrap(), mac: [2, 0, 0, 0, 0, 1] }]));
        known.save(dir.path()).unwrap();
        assert!(wake(dir.path(), "fp", "test").unwrap_err().to_string().contains("isn't on that computer's network"));
    }
}
