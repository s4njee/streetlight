//! Measuring the network to a host before streaming (REACH-4). The host sends test traffic at
//! doubling rates until some doesn't arrive, and what did says which settings the network takes.
use std::{path::Path, time::Duration};

use anyhow::{Result, bail, ensure};
use serde::Serialize;

use crate::{Client, ClientCaps, ConnectOptions};

/// In kbit/s. The last is as much as any stream needs.
const RATES: [u32; 6] = [5_000, 10_000, 20_000, 40_000, 80_000, 160_000];
/// What a stream may use of a rate that arrived, for its repair data and for the network's worse moments
const SHARE: u32 = 60;

/// One rate the host sent at, and what came of it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Run {
    pub kbps: u32,
    pub received_kbps: u32,
    pub loss_percent: f32,
    /// The longest round trip during it
    pub rtt_ms: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NetworkTest {
    /// The fastest rate that arrived, or more when `at_least`
    pub kbps: u32,
    pub at_least: bool,
    /// Loss at a rate the network takes, so not from asking too much
    pub loss_percent: f32,
    pub rtt_ms: f32,
    /// How much the round trip grew under load
    pub extra_ms: f32,
    pub vpn: bool,
    pub address: String,
    pub advice: Advice,
}

/// The settings the network takes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Advice {
    pub bitrate_kbps: u32,
    pub fec_percent: u16,
    /// The largest picture worth asking for at that bitrate, by its height
    pub height: u32,
    pub fps: u32,
    /// For the person, in a sentence or two
    pub text: String,
}

/// Whether a stream could run at this rate.
fn good(run: &Run, idle_ms: f32) -> bool {
    run.loss_percent <= 3.0 && run.received_kbps >= run.kbps / 10 * 8 && run.rtt_ms < idle_ms + 60.0
}

fn advise(kbps: u32, loss: f32, rtt_ms: f32, extra_ms: f32) -> Advice {
    let bitrate_kbps = (kbps / 100 * SHARE).clamp(1_000, 80_000) / 500 * 500;
    let fec_percent = if loss >= 1.0 { 35 } else { 20 };
    let (height, fps) = match bitrate_kbps {
        40_000.. => (2160, 60),
        20_000.. => (1440, 60),
        10_000.. => (1080, 60),
        5_000.. => (1080, 30),
        _ => (720, 30),
    };
    let speed = format!("{} Mbit/s fits this network, enough for {height}p at {fps} frames a second.", bitrate_kbps as f32 / 1000.0);
    let warning = if kbps < 5_000 { " It is slow, so text may blur while things move." }
        else if loss >= 1.0 { " It loses some packets, which repair data covers. A cable or 5 GHz Wi-Fi would help." }
        else if rtt_ms >= 60.0 { " The delay is high, so games will feel slow to answer." }
        else if extra_ms >= 30.0 { " The delay grows when it is busy, so a lower bitrate will feel quicker." }
        else { "" };
    Advice { bitrate_kbps, fec_percent, height, fps, text: speed + warning }
}

fn sum_up(runs: &[Run], idle_ms: f32, vpn: bool, address: String) -> Result<NetworkTest> {
    ensure!(!runs.is_empty(), "the test was cut short");
    let best = runs.iter().take_while(|run| good(run, idle_ms)).last();
    // Below the slowest rate, what arrived is all there is.
    let (kbps, run) = best.map_or((runs[0].received_kbps, &runs[0]), |run| (run.kbps, run));
    ensure!(kbps > 0, "no test traffic arrived. A firewall may let this device connect but not stream");
    let at_least = kbps == RATES[RATES.len() - 1];
    // When a rate failed, the network's own is somewhere up to what arrived of it.
    let kbps = runs.iter().find(|run| !good(run, idle_ms)).map_or(kbps, |over| kbps.max(over.received_kbps.min(over.kbps) / 10 * 9));
    let extra_ms = (run.rtt_ms - idle_ms).max(0.0);
    Ok(NetworkTest { kbps, at_least, loss_percent: run.loss_percent, rtt_ms: idle_ms, extra_ms, vpn, address,
        advice: advise(kbps, run.loss_percent, idle_ms, extra_ms) })
}

/// [`test`] for a saved host, at whichever of its addresses answers.
pub fn test_saved(data_dir: &Path, fingerprint: &str, client_name: &str) -> Result<NetworkTest> {
    let known = crate::store::KnownHosts::load(data_dir);
    let Some(host) = known.get(fingerprint) else { bail!("that computer isn't saved on this device") };
    test(data_dir, host.preferred_addr.as_ref().unwrap_or(&host.last_addr), fingerprint, client_name)
}

/// Measures the network to a paired host, `host` being its address. Takes about four seconds.
pub fn test(data_dir: &Path, host: &str, fingerprint: &str, client_name: &str) -> Result<NetworkTest> {
    // It streams nothing.
    let caps = ClientCaps { codecs: Vec::new(), hdr: false, max_width: 0, max_height: 0, max_fps: 0, cursor_metadata: false, audio_channels: 0 };
    let options = ConnectOptions { host: host.into(), client_name: client_name.into(), data_dir: data_dir.into(), caps };
    let (client, welcome) = Client::connect_pinned(options, Some(fingerprint))?;
    let result = if welcome.paired { measure(&client) } else { bail!("pair with this host first") };
    client.disconnect();
    result
}

fn measure(client: &Client) -> Result<NetworkTest> {
    ensure!(client.supports_network_test(), "this host is too old to test the network with. Update Streetlight on it");
    let idle_ms = client.quietest_rtt(Duration::from_millis(400)).as_secs_f32() * 1000.0;
    let mut runs = Vec::new();
    for (number, kbps) in RATES.into_iter().enumerate() {
        let run = client.network_test_run(number as u32, kbps)?;
        runs.push(run);
        if !good(&run, idle_ms) { break; }
    }
    let address = client.host_addr();
    sum_up(&runs, idle_ms, streetlight_proto::routes::through_vpn(address.ip()), address.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(kbps: u32, received_kbps: u32, loss_percent: f32, rtt_ms: f32) -> Run { Run { kbps, received_kbps, loss_percent, rtt_ms } }

    #[test]
    fn a_fast_network_takes_everything() {
        let runs: Vec<_> = RATES.iter().map(|&kbps| run(kbps, kbps, 0.0, 1.0)).collect();
        let test = sum_up(&runs, 0.5, false, String::new()).unwrap();
        assert!(test.at_least && test.kbps == 160_000);
        assert_eq!((test.advice.bitrate_kbps, test.advice.fec_percent, test.advice.height), (80_000, 20, 2160));
    }

    #[test]
    fn the_rate_that_fails_bounds_the_advice() {
        let test = sum_up(&[run(5_000, 5_000, 0.0, 30.0), run(10_000, 10_000, 0.0, 32.0), run(20_000, 14_000, 30.0, 90.0)], 28.0, true, String::new()).unwrap();
        assert_eq!((test.kbps, test.at_least, test.loss_percent), (12_600, false, 0.0));
        assert_eq!((test.advice.bitrate_kbps, test.advice.height, test.advice.fps), (7_500, 1080, 30));
        // Loss at every rate is the network's, not from asking too much.
        let lossy = sum_up(&[run(5_000, 4_900, 2.0, 9.0), run(10_000, 9_800, 2.0, 9.0), run(20_000, 10_000, 50.0, 9.0)], 8.0, false, String::new()).unwrap();
        assert_eq!(lossy.advice.fec_percent, 35);
        assert!(lossy.advice.text.contains("loses some packets"));
    }

    #[test]
    fn a_network_below_the_slowest_rate_or_with_nothing() {
        let test = sum_up(&[run(5_000, 2_000, 60.0, 200.0)], 40.0, true, String::new()).unwrap();
        assert_eq!((test.kbps, test.advice.bitrate_kbps, test.advice.height), (2_000, 1_000, 720));
        assert!(sum_up(&[run(5_000, 0, 100.0, 40.0)], 40.0, false, String::new()).unwrap_err().to_string().contains("firewall"));
    }
}
