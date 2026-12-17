//! The KDE host on host-core's shared desktop service (NOW-2, `plan-kde-host.md`).
//!
//! [`Kde`] is the platform: KWin capture, VA-API encoding, PipeWire audio and uinput or gamescope
//! input, from xv's Linux backend. The service runs sessions, pairing and permissions as it does
//! for the Mac host. `streetlight-host serve --service` runs this path; `serve` still runs the
//! KDE host's own session code in `server.rs` until the move is finished.
mod curtain;
mod held;
mod kde;
mod steam;
mod window;

use std::sync::Arc;

use anyhow::{Context, Result};
use streetlight_host_core::desktop::{Config, Service};
use streetlight_proto::control::Permissions;

use crate::config::{Settings, config_dir};
pub use kde::{Kde, hardware_encode_profiles};

/// The service, its platform and the settings it was opened with.
pub struct Host {
    pub service: Arc<Service>,
    pub kde: Arc<Kde>,
    pub settings: Settings,
}

impl Host {
    /// Opens the service on the KDE host's ports, identity and trusted devices
    /// (`~/.config/streetlight`). Must not run inside a Tokio runtime: the service has its own.
    pub fn open(settings: Settings) -> Result<Self> {
        let kde = Arc::new(Kde::probe(&settings.render_node).map(|kde| kde.configure(&settings))?);
        let config = config(&settings, &kde)?;
        let service = Arc::new(Service::open(config, kde.clone())?);
        kde.attach(&service);
        tracing::info!(control = service.port(), media = service.media_port(), output = kde.output(), "desktop service ready");
        Ok(Self { service, kde, settings })
    }
}

/// The service's settings from the KDE host's `settings.json`.
fn config(settings: &Settings, kde: &Kde) -> Result<Config> {
    let node = &settings.render_node;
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
    // Devices paired here have always been able to control (TRUST-1 decides whether that changes).
    config.new_device_permissions = Permissions::legacy();
    config.new_device_controllers_and_apps = true;
    config.mdns_txt.insert("v".into(), env!("CARGO_PKG_VERSION").into());
    Ok(config)
}
