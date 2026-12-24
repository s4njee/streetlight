//! The KDE host on host-core's shared desktop service (NOW-2, `plan-kde-host.md`).
//!
//! [`Kde`] is the platform: KWin capture, VA-API encoding, PipeWire audio and uinput or gamescope
//! input, from xv's Linux backend. The service runs sessions, pairing and permissions as it does
//! for the Mac host. `streetlight-host serve` runs this; `serve --portal` still runs the older
//! session code in `server.rs`.
mod awake;
mod curtain;
mod held;
mod kde;
pub(crate) mod library;
mod lock;
pub(crate) mod network;
mod notice;
pub(crate) mod steam;
pub mod tray;
mod window;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use streetlight_host_core::desktop::{Config, Service};
use streetlight_proto::control::Permissions;

use crate::config::{Settings, config_dir};
use streetlight_proto::transfer::Failure;
pub use kde::{Kde, hardware_encode_profiles};
pub use lock::SignIn;

/// The service, its platform and the host's settings.
pub struct Host {
    pub service: Arc<Service>,
    pub kde: Arc<Kde>,
    settings: Mutex<Settings>,
    /// What the service was opened with: changes to these apply after a restart.
    opened: serde_json::Value,
}

impl Host {
    /// Opens the service on the KDE host's ports, identity and trusted devices
    /// (`~/.config/streetlight`). Must not run inside a Tokio runtime: the service has its own.
    pub fn open(settings: Settings) -> Result<Self> { Self::open_as(settings, false) }

    /// As [`Self::open`], or a host of games alone, which needs no KDE desktop (HOST-3).
    pub fn open_as(settings: Settings, games_only: bool) -> Result<Self> {
        let node = crate::gpu::choose::resolve(&settings.render_node)?;
        let kde = if games_only { Kde::games(&node)? } else { Kde::probe(&node)? };
        let kde = Arc::new(kde.configure(&settings));
        if !games_only { lock::lock_at_start(settings.start_locked, settings.lock_after_remote)?; }
        let config = config(&settings, &node, &kde)?;
        let service = Arc::new(Service::open(config, kde.clone())?);
        // With the ports ours, no other host of this user is streaming.
        crate::audio::AudioCapture::recover_default();
        kde.attach(&service);
        tracing::info!(control = service.port(), media = service.media_port(), output = kde.output(), "desktop service ready");
        let opened = restart_settings(&settings);
        Ok(Self { service, kde, settings: Mutex::new(settings), opened })
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// Saves the settings. Apps, the cursor and the rate control apply from the next stream;
    /// returns whether the rest needs the host restarted.
    pub fn save_settings(&self, next: Settings) -> std::io::Result<bool> {
        let mut current = self.settings.lock().unwrap();
        if next.start_locked != current.start_locked {
            lock::set_start_locked(next.start_locked).map_err(std::io::Error::other)?;
        }
        next.save()?;
        self.kde.apply(&next);
        let restart = restart_settings(&next) != self.opened;
        *current = next;
        Ok(restart)
    }
}

/// The settings the service is opened with.
fn restart_settings(settings: &Settings) -> serde_json::Value {
    serde_json::json!([settings.host_name, settings.render_node, settings.max_bitrate_kbps,
        settings.adaptive_bitrate, settings.hdr_metadata])
}

impl crate::files::LocalFiles for Host {
    fn host_files(&self, room: &str) -> Option<Arc<streetlight_host_core::transfer::SessionFiles>> {
        self.service.session_files(room)
    }

    fn host_file_room(&self) -> Option<String> {
        self.service.status().files_room
    }

    async fn hold_input_for_picker(self: Arc<Self>) -> crate::files::PickerHold {
        let kde = self.kde.clone();
        let hold = tokio::task::spawn_blocking(move || kde.hold_input()).await.map_err(|_| Failure::Io)?;
        hold.map(|hold| Box::new(hold) as Box<dyn Send>).ok_or(Failure::Busy)
    }
}

/// The service's settings from the KDE host's `settings.json`.
fn config(settings: &Settings, node: &str, kde: &Kde) -> Result<Config> {
    let profiles = hardware_encode_profiles(node).with_context(|| format!("cannot probe encoders on {node}"))?;
    anyhow::ensure!(!profiles.is_empty(), "no hardware H.264, HEVC or AV1 encoder on {node}");
    let mut config = Config::new(&settings.host_name, config_dir(), kde.size.0, kde.size.1);
    config.codecs = profiles.iter().map(|profile| profile.codec()).collect();
    config.codecs.dedup();
    // HDR10 needs a 10-bit encoder as well as the mastering metadata.
    if profiles.iter().any(|profile| profile.bit_depth() == 10) {
        config.hdr_metadata = settings.hdr_metadata.clone();
    }
    config.hardware_video = Some(profiles);
    config.max_fps = 240;
    // A stream fits the selected displays; the old host allowed up to 8192 on a side.
    config.max_width = 8192;
    config.max_height = 8192;
    config.max_bitrate_kbps = settings.max_bitrate_kbps;
    config.adaptive_bitrate = settings.adaptive_bitrate;
    config.live_video_quality = true;
    // Control is given in the answer to the pairing request (TRUST-1); without it a device sees and
    // hears.
    config.new_device_permissions = Permissions::basic(true, false, true);
    config.new_device_controllers_and_apps = true;
    config.mdns_txt.insert("v".into(), env!("CARGO_PKG_VERSION").into());
    config.files = true;
    Ok(config)
}
