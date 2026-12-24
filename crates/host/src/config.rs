use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("streetlight")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub host_name: String,
    /// The GPU that captures and encodes; empty chooses the one that draws the desktop (HOST-2)
    pub render_node: String,
    /// Upper bound applied to client bitrate requests.
    pub max_bitrate_kbps: u32,
    /// "CBR" | "VBR" | "QVBR"
    pub rc_mode: String,
    /// Draw the cursor into the video (true) or hide it.
    pub embed_cursor: bool,
    /// Reduce encoder bitrate on sustained loss/RTT growth, recover when clean.
    pub adaptive_bitrate: bool,
    /// Required before allowing HDR10. Values must describe the streamed content/mastering.
    pub hdr_metadata: Option<crate::hdr::Metadata>,
    pub apps: Vec<App>,
    /// How long a game keeps running after its stream stops, for its viewer to come back to.
    /// Zero quits it with the stream.
    pub game_keepalive_secs: u32,
    /// Imported games (`steam:<id>`) left out of the app list.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_apps: Vec<String>,
    /// For a viewer with 5.1 or 7.1 speakers when the PC's sink has fewer: a temporary sink with
    /// the viewer's channels becomes the PC's default while it streams (GAME-9).
    pub surround_sink: bool,
    /// Sound plays on the viewer only while it streams, not at the PC too (DESK-9).
    pub private_audio: bool,
    /// How long a desktop stream's own monitors, and their windows, wait for a viewer whose
    /// connection dropped (DESK-1). Zero lets them go at once.
    pub reconnect_grace_secs: u32,
    /// Lock the PC again when the device that unlocked it leaves (DESK-13).
    pub lock_after_remote: bool,
    /// The desktop starts locked, for a PC that signs in by itself: Plasma's `LockOnStart`. The
    /// host lets no device in before it has seen the lock.
    pub start_locked: bool,
    /// A notification here when a device connects (TRUST-3)
    pub notify_connections: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    /// Shell command run (detached) when a client launches this app.
    pub command: Option<String>,
    /// Stop the process group we launched when its stream ends. False preserves detached behavior.
    #[serde(default)]
    pub stop_on_disconnect: bool,
    /// Where the app runs: on a KWin virtual output (the default) or inside its
    /// own headless gamescope sized to the stream (docs/GAMESCOPE.md).
    #[serde(default, skip_serializing_if = "Compositor::is_kwin")]
    pub compositor: Compositor,
    /// Extra gamescope flags (e.g. `--framerate-limit 60`, `-F fsr`), before `--`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gamescope_args: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compositor {
    #[default]
    Kwin,
    Gamescope,
}

impl Compositor {
    pub fn is_kwin(&self) -> bool {
        *self == Self::Kwin
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            host_name: hostname(),
            render_node: String::new(),
            max_bitrate_kbps: 300_000,
            rc_mode: "VBR".into(),
            embed_cursor: true,
            adaptive_bitrate: true,
            hdr_metadata: None,
            apps: vec![
                App { id: "desktop".into(), name: "Desktop".into(), command: None, stop_on_disconnect: false, compositor: Compositor::Kwin, gamescope_args: vec![] },
                App { id: "steam".into(), name: "Steam Big Picture".into(), command: Some("steam steam://open/bigpicture".into()), stop_on_disconnect: false, compositor: Compositor::Kwin, gamescope_args: vec![] },
            ],
            game_keepalive_secs: 300,
            hidden_apps: Vec::new(),
            surround_sink: true,
            private_audio: false,
            reconnect_grace_secs: 90,
            lock_after_remote: true,
            start_locked: false,
            notify_connections: true,
        }
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| "streetlight-host".into())
}

impl Settings {
    pub fn load() -> Self {
        let p = config_dir().join("settings.json");
        match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::warn!("{}: {e}; using defaults", p.display());
                Self::default()
            }),
            Err(_) => {
                let s = Self::default();
                let _ = s.save();
                s
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(config_dir())?;
        std::fs::write(config_dir().join("settings.json"), serde_json::to_vec_pretty(self).unwrap())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Trust {
    pub clients: Vec<PairedClient>,
}

pub use streetlight_host_core::control::PairedClient;

impl Trust {
    pub fn load() -> Self {
        std::fs::read(config_dir().join("clients.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        streetlight_host_core::storage::write_private(&config_dir().join("clients.json"), &serde_json::to_vec_pretty(self)?)
    }

    pub fn is_trusted(&self, fp: &str) -> bool {
        self.clients.iter().any(|c| c.fingerprint == fp && !c.expired())
    }
}
