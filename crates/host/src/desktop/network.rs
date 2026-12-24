//! The PC's own network cards, for waking it from sleep (REACH-1).
use std::path::Path;

use serde::Serialize;
use streetlight_proto::control::WakeTarget;

const CARDS: &str = "/sys/class/net";

/// A wired card that a packet could wake the PC through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub name: String,
    #[serde(skip)]
    pub mac: [u8; 6],
    /// Whether the system lets the card wake the PC; None when its driver doesn't say.
    pub wakes: Option<bool>,
}

/// Wired cards with hardware behind them: no bridge, VPN or container, and no Wi-Fi, which rarely
/// wakes a PC.
pub fn cards() -> Vec<Card> { cards_in(Path::new(CARDS)) }

fn cards_in(root: &Path) -> Vec<Card> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut cards: Vec<_> = entries.flatten().filter_map(|entry| {
        let path = entry.path();
        if !path.join("device").exists() || path.join("wireless").exists() { return None; }
        let read = |name: &str| std::fs::read_to_string(path.join(name)).ok().map(|text| text.trim().to_owned());
        // 1 is Ethernet.
        if read("type")? != "1" { return None; }
        Some(Card { name: entry.file_name().into_string().ok()?, mac: parse_mac(&read("address")?)?,
            wakes: read("device/power/wakeup").filter(|state| !state.is_empty()).map(|state| state == "enabled") })
    }).collect();
    cards.sort_by(|a, b| a.name.cmp(&b.name));
    cards
}

fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let mut mac = [0; 6];
    let mut parts = text.split(':');
    for byte in &mut mac { *byte = u8::from_str_radix(parts.next().filter(|part| part.len() == 2)?, 16).ok()?; }
    parts.next().is_none().then_some(mac)
}

/// The addresses those cards have now, for paired viewers to keep.
pub fn wake_targets() -> Vec<WakeTarget> {
    let cards = cards();
    let addresses = match streetlight_proto::wake::interface_addresses() {
        Ok(addresses) => addresses,
        Err(error) => { tracing::warn!("could not read this PC's addresses: {error}"); return Vec::new(); }
    };
    let mut targets: Vec<_> = addresses.into_iter()
        .filter_map(|(name, address)| Some(WakeTarget { address, mac: cards.iter().find(|card| card.name == name)?.mac }))
        .filter(WakeTarget::valid).collect();
    targets.truncate(16);
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_wired_cards_with_hardware_count() {
        let root = tempfile::tempdir().unwrap();
        let card = |name: &str, files: &[(&str, &str)]| for (file, text) in files {
            let path = root.path().join(name).join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        card("enp1", &[("type", "1\n"), ("address", "34:5a:60:4a:27:74\n"), ("device/power/wakeup", "disabled\n")]);
        card("enp2", &[("type", "1\n"), ("address", "00:e0:4c:68:00:0f\n"), ("device/id", "")]);
        card("wlan0", &[("type", "1\n"), ("address", "04:68:74:9e:a6:43\n"), ("device/id", ""), ("wireless/x", "")]);
        card("docker0", &[("type", "1\n"), ("address", "ae:2c:3b:d5:e4:54\n")]);
        card("odd", &[("type", "1\n"), ("address", "nonsense\n"), ("device/id", "")]);
        let found = cards_in(root.path());
        assert_eq!(found.iter().map(|c| (c.name.as_str(), c.wakes)).collect::<Vec<_>>(), [("enp1", Some(false)), ("enp2", None)]);
        assert_eq!(found[0].mac, [0x34, 0x5a, 0x60, 0x4a, 0x27, 0x74]);
        assert_eq!(parse_mac("1:2:3:4:5:6"), None);
        assert_eq!(parse_mac("00:00:00:00:00:00:00"), None);
    }
}
