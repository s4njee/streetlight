//! Client stream preferences (shared shape with the web UI's settings form).

use serde::{Deserialize, Serialize};
use streetlight_client_core::{Codec, ColorSpace, DisplayRequest, Pacing, StreamRequest};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "native" = match this display, otherwise "WxH".
    pub resolution: String,
    /// 0 = match display refresh.
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: Codec,
    pub hdr: bool,
    pub fec_percent: u16,
    pub pace_mbps: u32,
    pub virtual_display: bool,
    pub privacy: Privacy,
    pub pacing: Pacing,
    /// The viewer's own shortcuts that aren't the standard ones (UX-5)
    pub shortcuts: crate::shortcuts::Changed,
}

/// The privacy screen (DESK-8): the host's own monitors go dark during a stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Privacy {
    #[default]
    Off,
    Blank,
    /// The host's keyboard and mouse are blocked too
    Block,
}

impl Privacy {
    pub fn mode(self) -> Option<streetlight_client_core::CurtainMode> {
        (self != Self::Off).then_some(streetlight_client_core::CurtainMode { local_input: self == Self::Blank })
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            resolution: "native".into(),
            fps: 0,
            bitrate_kbps: 80_000,
            codec: Codec::Hevc,
            hdr: false,
            fec_percent: 20,
            pace_mbps: streetlight_client_core::AUTOMATIC_PACING,
            virtual_display: true,
            privacy: Privacy::Off,
            pacing: Pacing::Latency,
            shortcuts: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub size: Option<(u32, u32)>,
    pub fps: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub codec: Option<Codec>,
    pub hdr: Option<bool>,
    pub virtual_display: Option<bool>,
    pub privacy: Option<Privacy>,
    pub pacing: Option<Pacing>,
}

impl Overrides {
    /// What this leaves open, as this viewer has it for the game (GAME-12).
    pub fn or_game(self, game: &streetlight_client_core::games::GameProfile) -> Self {
        Self { size: self.size.or(game.size), fps: self.fps.or(game.fps), bitrate_kbps: self.bitrate_kbps.or(game.bitrate_kbps),
            codec: self.codec.or(game.codec), ..self }
    }
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read(crate::data_dir().join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(crate::data_dir())?;
        std::fs::write(crate::data_dir().join("settings.json"), serde_json::to_vec_pretty(self).unwrap())
    }

    /// Whether a stream on a monitor of its own follows the window's size: when it is asked at
    /// "this display's" size rather than a fixed one.
    pub fn follows_window(&self, o: &Overrides) -> bool {
        o.size.is_none() && self.resolution == "native" && o.virtual_display.unwrap_or(self.virtual_display)
    }

    pub fn request(&self, app: Option<String>, o: &Overrides, native: Option<(u32, u32, u32)>) -> StreamRequest {
        let (nw, nh, nhz) = native.unwrap_or((1920, 1080, 60));
        let size = o.size.unwrap_or_else(|| {
            self.resolution
                .split_once('x')
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                .unwrap_or((nw, nh))
        });
        let fps = o.fps.unwrap_or(if self.fps == 0 { nhz.max(30) } else { self.fps });
        StreamRequest {
            display: DisplayRequest { width: size.0, height: size.1, fps, scale: 1.0, virtual_display: o.virtual_display.unwrap_or(self.virtual_display) },
            codec: o.codec.unwrap_or(self.codec),
            color: if o.hdr.unwrap_or(self.hdr) { ColorSpace::Hdr10 } else if legacy_yuv() { ColorSpace::Sdr601Full } else { ColorSpace::Sdr709 },
            bitrate_kbps: o.bitrate_kbps.unwrap_or(self.bitrate_kbps),
            fec_percent: self.fec_percent,
            max_shard_bytes: 1400,
            pace_mbps: self.pace_mbps,
            app,
        }
    }
}

/// GTK <4.20 cannot express YUV matrices/ranges. The tested Pi/Cage stack presents
/// untagged NV12 as BT.601/full. Match it at the host instead of silently mis-tagging 709.
fn legacy_yuv() -> bool {
    std::env::var("SL_LEGACY_YUV").map(|v| v == "1")
        .unwrap_or_else(|_| crate::drm::has_request_decoder() && gtk4::minor_version() < 20)
}
