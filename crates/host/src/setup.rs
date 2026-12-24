//! What this PC needs before it can stream, and how to get what is missing (UX-1). Only looks:
//! each fix is a command for the person to run.
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Serialize;
use streetlight_proto::control::{CONTROL_PORT, Codec, MEDIA_PORT};

/// The rule that lets the person signed in make virtual keyboards, mice and controllers
pub const UDEV_RULES: &str = include_str!("../../../packaging/60-streetlight-uinput.rules");
const ALLOW_INPUT: &str = "streetlight-host udev-rules | sudo tee /etc/udev/rules.d/60-streetlight-uinput.rules > /dev/null && sudo modprobe -a uinput uhid && sudo udevadm control --reload && sudo udevadm trigger";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Good,
    /// Streams work, with something missing or unknown
    Note,
    /// No stream works, or none that is any use
    Bad,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub state: State,
    pub detail: String,
    /// A command to run
    pub command: Option<String>,
}

fn check(name: &'static str, state: State, detail: impl Into<String>) -> Check { Check { name, state, detail: detail.into(), command: None } }

impl Check {
    fn fix(mut self, command: impl Into<String>) -> Self { self.command = Some(command.into()); self }
}

/// What the checks look at, so that tests can give another PC's answers.
#[derive(Debug, Clone, Default)]
struct Facts {
    wayland: bool,
    desktop: String,
    kscreen: bool,
    /// Name, and whether it encodes
    gpu: Option<(String, bool)>,
    uinput: Device,
    uhid: Device,
    sound: bool,
    clipboard: bool,
    firewall: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Device { #[default] Missing, Refused, Usable }

pub fn checks() -> Vec<Check> { judge(&facts()) }

fn facts() -> Facts {
    let env = |name| std::env::var(name).unwrap_or_default();
    let active = |unit: &str| Command::new("systemctl").args(["is-active", "--quiet", unit]).stdin(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    Facts {
        wayland: wayland_client::Connection::connect_to_env().is_ok(),
        desktop: env("XDG_CURRENT_DESKTOP"),
        kscreen: on_path("kscreen-doctor"),
        gpu: crate::gpu::choose::gpus().into_iter().next().map(|gpu| (gpu.name, gpu.codecs.iter().any(|c| matches!(c, Codec::H264 | Codec::Hevc | Codec::Av1)))),
        uinput: device("/dev/uinput"),
        uhid: device("/dev/uhid"),
        sound: Path::new(&env("XDG_RUNTIME_DIR")).join("pipewire-0").exists(),
        clipboard: on_path("wl-copy") && on_path("wl-paste"),
        firewall: ["firewalld", "ufw"].into_iter().find(|unit| active(unit)),
    }
}

fn device(path: &str) -> Device {
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(_) => Device::Usable,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Device::Refused,
        Err(_) => Device::Missing,
    }
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

fn judge(facts: &Facts) -> Vec<Check> {
    use State::*;
    let kde = facts.desktop.split(':').any(|name| name.eq_ignore_ascii_case("KDE"));
    vec![
        if !facts.wayland { check("Desktop", Bad, "No Wayland desktop answers. Sign in to Plasma (Wayland) and start the host there, as yourself.") }
        else if !kde { check("Desktop", Bad, format!("This is {}. Only KDE Plasma 6 has everything; elsewhere, `serve --portal` shares one existing monitor.",
            if facts.desktop.is_empty() { "a desktop Streetlight doesn't know" } else { &facts.desktop })) }
        else if !facts.kscreen { check("Desktop", Note, "KDE Plasma, without kscreen-doctor, which the privacy screen needs. Install libkscreen.") }
        else { check("Desktop", Good, "KDE Plasma on Wayland") },
        match &facts.gpu {
            None => check("GPU", Bad, "No GPU to stream with. Is its driver installed, and are you allowed to use /dev/dri?"),
            Some((name, false)) => check("GPU", Bad, format!("{name} can't encode video here. Install its VA-API driver; Mesa's is for AMD and may be a package of its own.")),
            Some((name, true)) => check("GPU", Good, name.clone()),
        },
        match (facts.uinput, facts.uhid) {
            (Device::Usable, Device::Usable) => check("Keyboard, mouse and controllers", Good, "Viewers you allow can use this PC"),
            (Device::Usable, _) => check("Keyboard, mouse and controllers", Note, "All but a DualSense as a DualSense: /dev/uhid can't be used.").fix(ALLOW_INPUT),
            _ => check("Keyboard, mouse and controllers", Bad, "Viewers can only watch: /dev/uinput can't be used. This lets the person signed in to this PC make virtual devices:").fix(ALLOW_INPUT),
        },
        if facts.sound { check("Sound", Good, "PipeWire") } else { check("Sound", Bad, "PipeWire isn't running for you, and it also carries the picture. Install and start pipewire and wireplumber.") },
        if facts.clipboard { check("Clipboard", Good, "Shared with viewers you allow") } else { check("Clipboard", Note, "Not shared until wl-clipboard is installed.") },
        match facts.firewall {
            None => check("Firewall", Good, "ufw and firewalld are off"),
            Some(name) => check("Firewall", Note, format!("{name} is on. If viewers can't find or reach this PC, let your own network in:")).fix(
                if name == "ufw" { format!("sudo ufw allow {CONTROL_PORT},{MEDIA_PORT},5353/udp") }
                else { format!("sudo firewall-cmd --permanent --add-port={CONTROL_PORT}/udp --add-port={MEDIA_PORT}/udp --add-service=mdns && sudo firewall-cmd --reload") }),
        },
    ]
}

/// For `streetlight-host check`; whether nothing is in the way of a stream.
pub fn print() -> bool {
    let checks = checks();
    for check in &checks {
        println!("{}  {}: {}", match check.state { State::Good => "ok     ", State::Note => "note   ", State::Bad => "problem" }, check.name, check.detail);
        if let Some(command) = &check.command { println!("           {command}"); }
    }
    checks.iter().all(|check| check.state != State::Bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Facts {
        Facts { wayland: true, desktop: "KDE".into(), kscreen: true, gpu: Some(("Radeon".into(), true)), uinput: Device::Usable, uhid: Device::Usable,
            sound: true, clipboard: true, firewall: None }
    }
    fn bad(facts: &Facts) -> Vec<&'static str> { judge(facts).into_iter().filter(|c| c.state == State::Bad).map(|c| c.name).collect() }

    #[test]
    fn a_ready_pc_has_nothing_to_do() { assert!(judge(&ready()).iter().all(|c| c.state == State::Good && c.command.is_none())); }

    #[test]
    fn each_gap_is_named_with_its_fix() {
        assert_eq!(bad(&Facts::default()), ["Desktop", "GPU", "Keyboard, mouse and controllers", "Sound"]);
        assert_eq!(bad(&Facts { desktop: "GNOME".into(), ..ready() }), ["Desktop"]);
        assert_eq!(bad(&Facts { gpu: Some(("GeForce".into(), false)), ..ready() }), ["GPU"]);
        let refused = judge(&Facts { uinput: Device::Refused, ..ready() });
        assert!(refused[2].state == State::Bad && refused[2].command.as_deref().unwrap().contains("udev-rules"));
        let blocked = judge(&Facts { firewall: Some("ufw"), ..ready() });
        assert!(blocked[5].state == State::Note && blocked[5].command.as_deref() == Some("sudo ufw allow 47800,47801,5353/udp"));
    }
}
