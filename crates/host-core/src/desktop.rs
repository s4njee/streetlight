//! The desktop host service shared by native hosts.
//!
//! [`Service`] runs Streetlight's QUIC control, pairing, device trust, per-session permissions,
//! adaptive bitrate and encrypted media. A platform captures, encodes and injects input through
//! [`DesktopPlatform`]: Rust backends implement the trait directly, and native apps use the C ABI
//! in `desktop_ffi.rs` (feature `desktop-ffi`), which wraps the same trait.
use std::{collections::{BTreeMap, BTreeSet}, net::{IpAddr, SocketAddr}, path::PathBuf,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}}, time::{Duration, Instant}};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use streetlight_proto::{control::AUTOMATIC_PACING, fec::FecConfig};
use streetlight_proto::control::{APP_DETAILS, AppDetails, AppInfo, ClientCaps, Codec, ColorSpace, DesktopCapabilities, DisplayInfo, DisplayList, Feedback, InputEvent, Permissions, StreamInfo, StreamRequest, WakeTarget, WAKE_TARGETS};
use streetlight_proto::control::{WAKE_RELAY, WakeRelayReply};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::display_layout::{DisplayLayout, VirtualMonitor};
use streetlight_proto::control::{CurtainMode, DisplayTarget, CURTAIN, INPUT_ONLY, MATCH_DISPLAY_LAYOUT};
use streetlight_proto::control::{
    ChatAuthor, ChatReply, ChatRequest, ClipboardAction, ClipboardReply, ClipboardRequest,
    RICH_CLIPBOARD, SESSION_CHAT, TEXT_CLIPBOARD,
};
use streetlight_proto::control::{MAX_WATCHERS, MULTI_VIEWER, RoomViewer, ViewerAsk, ViewerRoom};
use tokio::sync::{oneshot, watch};

use crate::{adaptive::{Controller, Link}, control::{self, Host, PairPrompt, PairedClient, Pairing}, media::{MediaMsg, MediaServer, SessionKeys, shard_for_path}};
use crate::chat::{ChatRoom, LocalRequest as LocalChat};
use crate::history::{History, Visit, VisitKind};
pub use crate::control::Approval;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub use crate::transfer::SessionFiles;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub use files_unavailable::SessionFiles;
use streetlight_proto::transfer::{self, Direction as FileDirection, Failure as FileFailure};

#[path = "desktop_lock.rs"]
mod lock;
#[path = "desktop_play.rs"]
mod play;
#[path = "desktop_microphone.rs"]
mod microphone;
pub use lock::{LockKey, types_character};

#[cfg(feature = "desktop-ffi")]
#[path = "desktop_ffi.rs"]
mod ffi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    Stopped,
    Disconnected,
    /// The connection timed out or was reset: a dropout, which the viewer may come back from.
    Lost,
    Replaced,
    Shutdown,
}

/// What the platform does for a [`Service`].
///
/// Methods may be called on any thread. `start` and `stop` run under the service's lifecycle
/// lock: never call [`Service::halt`] or drop the service from inside a callback. `input` and
/// `clipboard` run with no lock held that another call of the service needs, except that a
/// controller's `input` calls come one at a time.
pub trait DesktopPlatform: Send + Sync + 'static {
    /// The desktop is behind its lock screen, or might be. Viewers then start and quit no apps, and
    /// reach neither the clipboard nor new files (DESK-13). Asked at each of those.
    fn locked(&self) -> bool { false }
    /// Whether a viewer can type on the lock screen. After a change of [`Self::locked`], such a
    /// platform calls [`Service::lock_changed`].
    fn supports_unlock(&self) -> bool { false }
    /// Types on the lock screen. False when the PC's keyboard layout doesn't have the character.
    /// Never log or keep what is typed: it is a password.
    fn type_on_lock(&self, _key: LockKey) -> Result<bool, String> { Ok(true) }
    /// The PC has been unlocked, by this viewer if by one.
    fn opened(&self, _viewer: Option<&str>) {}
    /// This viewer has handed in as many wrong passwords as it may for now.
    fn tries_used_up(&self, _viewer: &str) {}
    /// How long after the device that unlocked the PC has left, or dropped out (`lost`), the PC locks
    /// again; `None` leaves it open.
    fn locks_after(&self, _lost: bool) -> Option<Duration> { None }
    /// Locks the PC.
    fn lock(&self) {}
    /// Begin capturing for `epoch` in `format`. Encoded video goes to [`Service::video`] and
    /// 48 kHz PCM in `format.audio_channels` (when `format.audio`) to [`Service::pcm`],
    /// both with this epoch.
    /// An error ends the stream; its text is shown to the viewer.
    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String>;
    /// Replace the encoded video while keeping the selected source. A failed size request
    /// may restore the old size at the new epoch and return false.
    /// Whether [`Self::resize_display`] can give a stream's own monitor a new size (DESK-2).
    fn resizes_displays(&self) -> bool { false }
    /// Gives stream `old_epoch`'s own monitor `format`'s size, keeping its windows, and goes on
    /// as `epoch`. Like [`Self::resize_play_video`], false when it went back to `previous`.
    fn resize_display(&self, _old_epoch: u64, _epoch: u64, _format: &StreamFormat, _previous: &StreamFormat) -> Result<bool, String> {
        Err("this host can't resize its displays".into())
    }
    fn resize_play_video(&self, old_epoch: u64, epoch: u64, format: &StreamFormat, previous: &StreamFormat) -> Result<bool, String> {
        self.stop(old_epoch);
        match self.start(epoch, format) {
            Ok(()) => Ok(true),
            Err(error) => self.start(epoch, previous).map(|()| false)
                .map_err(|restore| format!("resize failed ({error}); restoring the previous size failed ({restore})")),
        }
    }
    fn supports_apps(&self) -> bool { false }
    /// The platform lists its own displays, read for every request, in place of
    /// [`Config::displays`]. For desktops whose monitors come and go.
    fn supports_display_selection(&self) -> bool { false }
    /// The displays a viewer may select now, when `supports_display_selection`. The service caps
    /// the list's maximum size at the configured one.
    fn display_list(&self) -> Result<DisplayList, String> { Err("display selection is not supported".into()) }
    /// The size the selected displays are captured at, when that isn't their logical size: a
    /// scaled monitor captures at its pixel size. Streams fit within it.
    fn source_size(&self, _selected: &[&DisplayInfo]) -> Option<(u32, u32)> { None }
    fn supports_wake_relay(&self) -> bool { false }
    /// Whether [`Self::wake_targets`] is asked, in place of [`Config::wake_targets`].
    fn tells_wake_targets(&self) -> bool { false }
    /// The addresses that wake this PC from sleep now (REACH-1). At most 16.
    fn wake_targets(&self) -> Vec<WakeTarget> { Vec::new() }
    fn supports_curtain(&self) -> bool { false }
    /// Whether [`Self::recording`] shows the host's user that a viewer records (DESK-15).
    fn shows_recording(&self) -> bool { false }
    /// Viewer `viewer` started or stopped saving the stream: say so on the host's desktop.
    fn recording(&self, _viewer: &str, _on: bool) {}
    /// Viewer `viewer` is here, with the keyboard and mouse if `control`: say so on the host's
    /// desktop (TRUST-3). Not called for one back from a dropout.
    fn joined(&self, _viewer: &str, _kind: VisitKind, _control: bool) {}
    /// Whether this computer can have a microphone that plays a viewer's (GAME-10).
    fn supports_microphone(&self) -> bool { false }
    /// Makes that microphone, for `viewer`, and shows the host's user that it's on.
    fn start_microphone(&self, _viewer: &str) -> Result<(), String> { Err("this host has no microphone for viewers".into()) }
    /// Its next sound: mono, 48 kHz. Returns at once.
    fn microphone(&self, _pcm: &[f32]) {}
    fn stop_microphone(&self, _viewer: &str) {}
    fn supports_input_only(&self) -> bool { false }
    fn start_input_only(&self, _epoch: u64, _fingerprint: &str) -> Result<(), String> { Err("input-only sessions are not supported".into()) }
    fn input_only(&self, _epoch: u64, _event: InputEvent) {}
    fn stop_input_only(&self, _epoch: u64) {}
    /// Sends Wake-on-LAN on a matching local link. A successful send does not prove the target woke.
    fn send_wake(&self, _targets: &[WakeTarget]) -> Result<bool, String> { Ok(false) }
    fn app_details(&self) -> Vec<AppDetails> { Vec::new() }
    /// The game running for viewers: (app id, on a stream now, how long it is kept otherwise).
    fn app_session(&self) -> Option<(String, bool, Option<std::time::Duration>)> { None }
    /// Quits the game with this app id, live or kept. Whether there was one.
    fn quit_app(&self, _id: &str) -> bool { false }
    /// The size a kept game was started at, so resuming it asks for the same picture.
    fn resume_size(&self, _id: &str) -> Option<(u32, u32)> { None }
    /// The most frames a second this stream's capture delivers, once it has started, if known.
    /// A stream asked for more runs at this and tells the viewer so.
    fn capture_fps(&self, _epoch: u64) -> Option<u32> { None }
    /// A JPEG or PNG for an entry from `app_details`, read from files on this computer.
    fn app_artwork(&self, _app: &AppDetails) -> Option<Vec<u8>> { None }
    /// Limits of an app's independent capture surface, when the backend provides one.
    fn app_capture_limits(&self, _app: &AppDetails) -> Option<(u32, u32)> { None }
    fn app_capture_supports_color(&self, _app: &AppDetails, color: ColorSpace) -> bool {
        color == ColorSpace::Sdr709
    }
    fn capture_path(&self) -> Option<&'static str> { None }
    fn start_app(&self, epoch: u64, format: &StreamFormat, app: &AppDetails, allowed: &dyn Fn() -> bool) -> Result<(), String> {
        self.start(epoch, format)?;
        if !allowed() { return Err("this device is not allowed to launch apps".into()); }
        self.launch_app(app)
    }
    /// Launch a validated catalog entry after capture starts.
    fn launch_app(&self, _app: &AppDetails) -> Result<(), String> { Err("app launch is unavailable".into()) }
    /// Stop capturing for `epoch` and release any input still held.
    fn stop(&self, epoch: u64);
    /// Like [`Self::stop`], for a stream whose connection dropped: the platform may keep its
    /// place (DESK-1) for `format.viewer` to come back to with a stream in the same format.
    fn stop_lost(&self, epoch: u64) { self.stop(epoch) }
    /// A capture started successfully for this authenticated control peer.
    fn session_ready(&self, _epoch: u64, _peer: SocketAddr) {}
    /// A previously ready capture has stopped. Both hooks run under the lifecycle lock.
    fn session_ended(&self, _epoch: u64, _reason: SessionEnd) {}
    /// A keyboard, mouse or scroll event for the active epoch, already permission-checked.
    /// Absolute positions are normalised to 0..=65535 over the streamed displays.
    fn input(&self, epoch: u64, event: InputEvent);
    /// Receive controller snapshots and disconnects through `input` on this platform.
    fn accepts_gamepads(&self) -> bool { false }
    /// Can present a viewer's controller as a DualSense (`PAD_DUALSENSE`).
    fn presents_dualsense(&self) -> bool { false }
    /// Viewers may send touch (`InputEvent::Touch`), for a touchscreen on the host.
    fn supports_touch(&self) -> bool { false }
    /// Types any text (`InputEvent::Text`), not only what its keyboard has.
    fn supports_text(&self) -> bool { false }
    /// Takes a pen as a drawing tablet (`InputEvent::Pen`).
    fn supports_pen(&self) -> bool { false }
    /// Channel count of the current audio source, bounded by supported layouts.
    fn audio_channels(&self) -> u8 { 2 }
    /// Why this host streams apps alone, when it has no desktop to share.
    fn no_desktop(&self) -> Option<&'static str> { None }
    /// The maximum size of the captured region for a virtual-monitor session.
    fn virtual_display_limit(&self) -> Option<(u32, u32)> { None }
    fn supports_h264_444(&self) -> bool { false }
    /// Whether this platform can leave the cursor out of the video and report it through
    /// [`Service::cursor`] instead, so the viewer draws it without the video's delay. Streams
    /// with it set have [`StreamFormat::cursor_metadata`].
    fn supports_cursor_metadata(&self) -> bool { false }
    /// Whether streams of apps with their own capture ([`Self::app_capture_limits`]), which
    /// have no pointer of their own, still send one for viewers to draw.
    fn draws_app_pointer(&self) -> bool { false }
    /// Whether this backend can offer a file from a remote-controlled drag.
    fn supports_dragged_file(&self) -> bool { false }
    /// Consumes the current eligible drag for this epoch. Platforms must bind it to input
    /// delivered by this session and discard drag data on release, stop, and takeover.
    fn take_dragged_file(&self, _epoch: u64) -> Option<PathBuf> { None }
    /// Whether this platform can read and write plain-text clipboard contents.
    fn clipboard_available(&self) -> bool { false }
    fn rich_clipboard_available(&self) -> bool { false }
    /// Read or write the clipboard for `epoch`, already permission-checked. Written text has
    /// passed `valid_clipboard_text`; text read back is checked again by the service.
    fn clipboard(&self, _epoch: u64, _action: ClipboardAction) -> ClipboardReply { ClipboardReply::Unavailable }
}

/// The service's settings. Native apps send this as JSON to `sl_host_open`.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub wake_targets: Vec<WakeTarget>,
    /// Name shown to viewers and advertised over mDNS.
    pub name: String,
    /// Identity and trusted devices (`clients.json`) live here.
    pub data_dir: PathBuf,
    /// Source size when `displays` is empty.
    pub width: u32,
    pub height: u32,
    /// Displays a viewer may select. Empty: one unnamed source of `width` × `height`.
    #[serde(default)]
    pub displays: Vec<DisplayInfo>,
    pub audio: bool,
    /// Offer HEVC as well as H.264. Ignored when `codecs` is not empty.
    #[serde(default)]
    pub hevc: bool,
    /// Codecs the platform can encode. Empty: H.264, plus HEVC when `hevc` is set.
    #[serde(default)]
    pub codecs: Vec<Codec>,
    /// Profiles this desktop backend can stream with a hardware encoder.
    #[serde(default)]
    pub hardware_video: Option<Vec<streetlight_proto::video_caps::VideoProfile>>,
    /// Explicit mastering metadata for this backend's HDR10 capture.
    #[serde(default)]
    pub hdr_metadata: Option<streetlight_proto::hdr::Metadata>,
    /// Allow keyboard and mouse control (still subject to each device's grant).
    #[serde(default)]
    pub control: bool,
    #[serde(default)]
    pub files: bool,
    #[serde(default)]
    pub loopback_only: bool,
    #[serde(default)]
    pub loopback_ipv6: bool,
    pub control_port: u16,
    pub media_port: u16,
    /// Largest stream the service will start, whatever the viewer asks for.
    #[serde(default = "default_max_width")]
    pub max_width: u32,
    #[serde(default = "default_max_height")]
    pub max_height: u32,
    #[serde(default = "default_max_fps")]
    pub max_fps: u32,
    #[serde(default = "default_max_bitrate")]
    pub max_bitrate_kbps: u32,
    /// The capture platform implements changes to the active frame cadence.
    #[serde(default)]
    pub live_video_quality: bool,
    /// Lower the bitrate when the viewer reports loss or growing delay, and raise it again when
    /// clean. Off: the viewer's requested bitrate holds.
    #[serde(default = "default_true")]
    pub adaptive_bitrate: bool,
    /// Advertise over mDNS (never when `loopback_only`).
    #[serde(default = "default_true")]
    pub advertise: bool,
    /// mDNS service type, such as `_streetlight._udp.local.`.
    #[serde(default = "default_mdns_service")]
    pub mdns_service: String,
    /// Extra mDNS TXT records.
    #[serde(default)]
    pub mdns_txt: BTreeMap<String, String>,
    /// What a newly paired device may do. Default: view and audio, no control.
    #[serde(default = "default_new_device")]
    pub new_device_permissions: Permissions,
    /// Newly paired devices that may control also get the controller and app grants, as on
    /// the KDE host, where control has always included both.
    #[serde(default)]
    pub new_device_controllers_and_apps: bool,
}

/// Session file transfer needs `file-io` (Linux, macOS and Windows). Elsewhere every session's room is
/// empty and closed, `Config::files` is ignored, and viewers are not offered file transfer.
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod files_unavailable {
    use streetlight_proto::control::Permissions;
    use streetlight_proto::transfer::{Action, Direction, Failure, Reply};

    pub struct SessionFiles;

    impl SessionFiles {
        pub fn new(_: Permissions) -> Self { Self }
        pub fn id(&self) -> Option<String> { None }
        pub fn allows(&self, _: Direction) -> bool { false }
        pub fn revoke(&self, _: Direction) {}
        pub fn close(&self) {}
        pub fn exchange(&self, _: Action) -> Reply { Reply::Failed(Failure::Denied) }
        pub fn claim_dragged_file(&self, _: impl FnOnce() -> Option<std::path::PathBuf>) -> Reply { Reply::Failed(Failure::Denied) }
        pub fn busy(&self) -> bool { false }
        pub fn regrant(&self, _: Permissions) {}
    }
}

const FILES_SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos", target_os = "windows"));

fn default_max_width() -> u32 { 1920 }
fn default_max_height() -> u32 { 1080 }
fn default_max_fps() -> u32 { 60 }
fn default_max_bitrate() -> u32 { 40_000 }
fn default_true() -> bool { true }
fn default_new_device() -> Permissions { Permissions::basic(true, false, true) }
fn default_mdns_service() -> String { streetlight_proto::control::MDNS_SERVICE.into() }

impl Config {
    /// A config with Streetlight's ports and limits, audio and control on, files off.
    pub fn new(name: impl Into<String>, data_dir: impl Into<PathBuf>, width: u32, height: u32) -> Self {
        Self { name: name.into(), data_dir: data_dir.into(), width, height, displays: Vec::new(), audio: true, wake_targets: Vec::new(),
            hevc: false, codecs: Vec::new(), hardware_video: None, hdr_metadata: None, control: true, files: false, loopback_only: false, loopback_ipv6: false,
            control_port: streetlight_proto::control::CONTROL_PORT, media_port: streetlight_proto::control::MEDIA_PORT,
            max_width: default_max_width(), max_height: default_max_height(), max_fps: default_max_fps(),
            max_bitrate_kbps: default_max_bitrate(), live_video_quality: false, adaptive_bitrate: true, advertise: true, mdns_service: default_mdns_service(),
            mdns_txt: BTreeMap::new(), new_device_permissions: default_new_device(), new_device_controllers_and_apps: false }
    }
}

/// What the platform is asked to capture and encode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFormat {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: Codec,
    #[serde(default)]
    pub color: ColorSpace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_metadata: Option<streetlight_proto::hdr::Metadata>,
    #[serde(default)]
    pub hardware_required: bool,
    pub audio: bool,
    #[serde(default)]
    pub audio_channels: u8,
    /// Ids of the selected displays; empty for the single unnamed source.
    pub displays: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<DisplayLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curtain: Option<CurtainMode>,
    /// Leave the cursor out of the video and report it with [`Service::cursor`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cursor_metadata: bool,
    /// The paired viewer's fingerprint: whose stream this is, to give a kept place back to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub viewer: String,
}

/// What the platform should do with the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoControls {
    pub bitrate_kbps: u32,
    pub fps: u32,
    /// Encode the next frame as a keyframe. Reading this clears the request.
    pub keyframe: bool,
}

/// A snapshot for a local status display. Native apps get it as JSON from `sl_host_status`.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub port: u16,
    /// False while paused with [`Service::set_sharing`].
    pub sharing: bool,
    pub pending: Option<PairPrompt>,
    pub client: Option<String>,
    /// Viewers watching the stream the viewer in control has (DESK-6)
    pub watchers: Vec<String>,
    /// Viewers saving the stream (DESK-15)
    pub recording: Vec<String>,
    /// The viewer whose microphone is on (GAME-10)
    pub microphone: Option<String>,
    /// The streaming viewer's certificate fingerprint, as hex.
    pub client_fingerprint: Option<String>,
    pub format: Option<StreamFormat>,
    pub audio_packets: u64,
    pub video_frames: u64,
    /// The encoder's current target while streaming
    pub bitrate_kbps: Option<u32>,
    /// The streaming viewer's latest report: frames lost and recovered, decode time, delay
    pub feedback: Option<Feedback>,
    pub access: Option<Permissions>,
    pub devices: Vec<PairedClient>,
    pub clipboard_available: bool,
    pub chat_room: Option<String>,
    pub files_available: bool,
    pub files_room: Option<String>,
}

struct Session {
    owner: u64, epoch: u64, ready: bool, scoped: bool, client: String, fingerprint: String, video: Option<VideoSession>, access: Permissions, chat: ChatRoom, files: Arc<SessionFiles>,
    /// What the viewer in control may have from this host, before this stream's grants: what it
    /// gets back if it is ever a watcher, or in control again
    offered: Permissions,
    /// The viewer in control, as a watcher would need it (DESK-6); none for input only
    seat: Option<Seat>,
    /// Viewers watching, the longest first
    watchers: Vec<Watcher>,
    /// Viewers asking the one in control to watch, or for control
    asks: Vec<Ask>,
    /// Watchers that play, and whose each controller is (GAME-13)
    play: play::Play,
}

/// What a viewer of a stream brings: where it is and what it can play (DESK-6).
#[derive(Clone)]
struct Seat { ip: IpAddr, caps: ClientCaps, full_chroma: bool, request: StreamRequest }

impl Seat {
    fn new(peer: SocketAddr, caps: &ClientCaps, full_chroma: bool, request: &StreamRequest) -> Self {
        Self { ip: peer.ip(), caps: caps.clone(), full_chroma, request: request.clone() }
    }
}

/// A viewer watching the stream another controls (DESK-6).
struct Watcher {
    owner: u64, client: String, fingerprint: String, keys: SessionKeys, offered: Permissions, seat: Seat, audio: bool,
    /// Its input names the stream's epoch, as a watcher's always does; one that started the
    /// stream without choosing a display may not
    scoped: bool,
}

impl Watcher {
    /// What it may do: watch, hear, and chat, as its device allows.
    fn access(&self) -> Permissions {
        Permissions { view: true, audio: self.audio, chat: self.offered.chat, ..Permissions::default() }
    }
}

/// A viewer asking to watch, or a watcher asking for control.
struct Ask { owner: u64, client: String, fingerprint: String, control: bool, offered: Permissions, seat: Option<Seat>, reply: Option<oneshot::Sender<control::WatchAnswer>> }

/// Keys for one more viewer of a stream: its own key, in the stream's epoch, with its own network
/// settings.
fn watcher_keys(stream: &SessionKeys, request: &StreamRequest) -> SessionKeys {
    let mut keys = SessionKeys::new(request);
    // Its reports don't steer the stream, so spread packets a little and leave it at that.
    if request.pace_mbps == AUTOMATIC_PACING { keys.pace_mbps = (request.bitrate_kbps / 100).max(20); }
    keys.token[..8].copy_from_slice(&stream.token[..8]);
    keys
}

/// Why a viewer can't play `format`, if it can't.
fn unplayable(format: &StreamFormat, caps: &ClientCaps, full_chroma: bool) -> Option<String> {
    let codec = match format.codec {
        Codec::H264444 => full_chroma && caps.codecs.contains(&Codec::H264),
        codec => caps.codecs.contains(&codec),
    };
    let (long, short) = (format.width.max(format.height), format.width.min(format.height));
    if !codec { Some(format!("this viewer can't decode the stream's {:?}", format.codec)) }
    else if format.color == ColorSpace::Hdr10 && !caps.hdr { Some("this viewer can't show the stream's HDR".into()) }
    else if long > caps.max_width.max(caps.max_height) || short > caps.max_width.min(caps.max_height) {
        Some(format!("this viewer can't show the stream's {}x{}", format.width, format.height))
    }
    else if format.fps > caps.max_fps { Some(format!("this viewer can't show the stream's {} frames a second", format.fps)) }
    else if format.cursor_metadata && !caps.cursor_metadata { Some("this viewer can't draw the host's pointer".into()) }
    else { None }
}

/// Fits a viewer's packets to its path; returns whether that changed their size.
fn fit_path(keys: &mut SessionKeys, asked: u16, mtu: u16) -> bool {
    let shard = shard_for_path(asked.clamp(256, 1400), mtu);
    std::mem::replace(&mut keys.fec.max_shard_bytes, shard) != shard
}

struct VideoSession {
    format: StreamFormat,
    native_size: (u32, u32),
    keys: SessionKeys,
    adaptive: Controller,
    /// Pacing and repair that follow the network, when the viewer leaves them to the host
    link: Option<Link>,
    /// The bitrate `adaptive` chose. The encoder's differs from it by what `link` spends on repair.
    kbps: u32,
    play_quality: bool,
}

impl VideoSession {
    /// Takes a new bitrate, and returns the encoder's.
    fn rate(&mut self, kbps: u32) -> u32 {
        self.kbps = kbps;
        self.link.as_ref().filter(|_| !self.play_quality).map_or(kbps, |link| link.encoder_kbps(kbps))
    }
}

struct Pcm {
    encoder: opus::MSEncoder,
    channels: usize,
    pending: Vec<f32>,
    next_us: u32,
}

/// The bitrate a stream through a VPN begins at (REACH-2)
const VPN_START_KBPS: u32 = 15_000;

/// How long a dropped viewer's transfers wait for it: as long as a transfer may sit idle.
const KEEP_FILES: Duration = Duration::from_secs(120);

/// Sharp text (H.264 4:4:4) encodes on the CPU. A Ryzen 9 7950X keeps up with 1440p at about 85
/// frames a second and 4K at about 45 while a whole page scrolls (DESK-5), so a stream gets at most
/// this many pixels a second: 4K at 30, 1440p at 60, 1080p at 120.
pub const FULL_CHROMA_PIXEL_RATE: u64 = 3840 * 2160 * 30;

/// The frame rate a Sharp text stream of `width` by `height` gets, asking for `fps`.
pub fn full_chroma_fps(width: u32, height: u32, fps: u32) -> u32 {
    let most = FULL_CHROMA_PIXEL_RATE / (u64::from(width) * u64::from(height)).max(1);
    fps.min(most.clamp(1, u64::from(u32::MAX)) as u32).max(1)
}

struct KeptFiles { viewer: String, files: Arc<SessionFiles>, since: Instant }

struct State {
    lock: lock::Locking,
    /// Held while a controller event goes to the platform. Take it before the session's lock.
    pad_gate: Mutex<()>,
    /// Connections that asked to be told who plays
    play_followers: Mutex<BTreeSet<u64>>,
    platform: Arc<dyn DesktopPlatform>,
    config: Config,
    identity: Identity,
    pairing: Pairing,
    trust: Mutex<Vec<PairedClient>>,
    history: History,
    /// `clients.json` was written by the KDE host (`{"clients": [...]}`); keep that form.
    trust_wrapped: bool,
    wake_sent: Mutex<BTreeMap<String, Instant>>,
    media: MediaServer,
    session: Mutex<Option<Session>>,
    /// Connections that are sent the room as it changes (DESK-6)
    followers: Mutex<BTreeSet<u64>>,
    /// Connections saving the stream, and their viewers' names (DESK-15)
    recording: Mutex<BTreeMap<u64, String>>,
    /// The viewer's microphone that is on. Take it before the session's lock.
    microphone: Mutex<Option<microphone::Microphone>>,
    /// A dropped viewer's file transfers, kept for its next stream (DESK-4).
    kept_files: Arc<Mutex<Option<KeptFiles>>>,
    lifecycle: Mutex<()>,
    audio: Mutex<Option<Pcm>>,
    closed: AtomicBool,
    /// Sharing paused from the host: no pairing or streams, but the listener stays open.
    paused: AtomicBool,
    control_enabled: AtomicBool,
    epoch: AtomicU64,
    bitrate: AtomicU32,
    fps: AtomicU32,
    force_idr: AtomicBool,
    rumble_serial: AtomicU32,
    /// The streaming viewer's latest report, for the host's status display
    feedback: Mutex<Option<Feedback>>,
    /// The latest cursor from the platform, with its stream's epoch
    cursor: Mutex<Option<(u64, streetlight_proto::cursor::Snapshot)>>,
    video_frames: AtomicU64,
    audio_packets: AtomicU64,
}

impl State {
    fn replace_device(&self, fingerprint: &str, permissions: Option<Permissions>, gamepad: Option<bool>, apps: Option<bool>, wake: Option<bool>, curtain: Option<bool>) -> Result<()> {
        let mut guard = self.trust.lock().unwrap();
        let mut next = guard.clone();
        let index = next.iter().position(|c| c.fingerprint == fingerprint).context("paired device not found")?;
        let previous = next[index].permissions;
        let mut auxiliary_only = None;
        let mut removed_curtain = false;
        let mut permissions_changed = permissions.is_none();
        if let Some(permissions) = permissions {
            let effective = permissions.supported().with_clipboard(permissions, self.platform.clipboard_available())
                .with_files(permissions, self.config.files);
            let previous_gamepad = next[index].gamepad;
            let gamepad = gamepad.unwrap_or(previous_gamepad) && effective.view;
            let apps = apps.unwrap_or(next[index].apps) && effective.view && self.platform.supports_apps();
            let wake = wake.unwrap_or(next[index].wake) && effective.view && self.platform.supports_wake_relay();
            let curtain = curtain.unwrap_or(next[index].curtain) && effective.view && self.platform.supports_curtain();
            removed_curtain = next[index].curtain && !curtain;
            permissions_changed = effective != previous;
            if !permissions_changed && gamepad == previous_gamepad && !removed_curtain {
                if apps != next[index].apps || wake != next[index].wake || curtain != next[index].curtain {
                    next[index].apps = apps;
                    next[index].wake = wake;
                    next[index].curtain = curtain;
                    self.save_trust(&next)?;
                    *guard = next;
                    drop(guard);
                    self.pairing.notify();
                }
                return Ok(());
            }
            if gamepad == previous_gamepad && (Permissions { chat: previous.chat, file_send: previous.file_send, file_receive: previous.file_receive, ..effective }) == previous {
                auxiliary_only = Some(effective);
            }
            next[index].permissions = effective;
            next[index].unlock &= effective.view && effective.control;
            next[index].microphone &= effective.view;
            next[index].gamepad = gamepad;
            next[index].apps = apps;
            next[index].wake = wake;
            next[index].curtain = curtain;
        }
        else { next.remove(index); }
        self.save_trust(&next)?;
        *guard = next;
        drop(guard);
        let mut streaming = false;
        if let Some(session) = self.session.lock().unwrap().as_mut().filter(|s| s.fingerprint == fingerprint) {
            if removed_curtain && session.video.as_ref().is_some_and(|video| video.format.curtain.is_some()) {
                auxiliary_only = None;
            }
            streaming = true;
            if auxiliary_only.is_none_or(|p| !p.chat) {
                session.chat.close();
                session.access.chat = false;
            }
            if let Some(policy) = auxiliary_only {
                for direction in [FileDirection::ToHost, FileDirection::ToViewer] {
                    if !direction.allowed(policy) { session.files.revoke(direction); }
                }
            } else {
                session.files.close();
                if session.video.is_some() { self.media.end(); }
            }
            // Removing grants takes effect now. New grants require a new stream.
            session.access.file_receive = session.files.allows(FileDirection::ToHost);
            session.access.file_send = session.files.allows(FileDirection::ToViewer);
        }
        if let Some(watcher) = self.session.lock().unwrap().as_mut()
            .and_then(|s| s.watchers.iter_mut().find(|w| w.fingerprint == fingerprint)) {
            match auxiliary_only {
                Some(policy) => watcher.offered.chat = watcher.offered.chat && policy.chat,
                None => streaming = true,
            }
        }
        if auxiliary_only.is_none() && (streaming || permissions_changed) {
            self.pairing.disconnect_peer(fingerprint, if permissions.is_some() { b"access changed" } else { b"access revoked" });
        }
        self.pairing.notify();
        Ok(())
    }

    fn save_trust(&self, trust: &[PairedClient]) -> Result<()> {
        crate::storage::write_private(&self.config.data_dir.join("clients.json"), &TrustFile::encode(trust, self.trust_wrapped)?)?;
        Ok(())
    }

    fn curtain_allowed(&self, fingerprint: &str) -> bool {
        self.trust.lock().unwrap().iter().any(|client|
            client.fingerprint == fingerprint && client.permissions.view && client.curtain)
    }

    fn apps_allowed(trust: &[PairedClient], fingerprint: &str) -> bool {
        trust.iter().any(|c| c.fingerprint == fingerprint && c.permissions.view && c.apps)
    }

    /// Keeps a dropped viewer's transfers for its return, for as long as a transfer may sit idle.
    fn keep_files(&self, s: &Session) {
        let kept = KeptFiles { viewer: s.fingerprint.clone(), files: s.files.clone(), since: Instant::now() };
        if let Some(old) = self.kept_files.lock().unwrap().replace(kept) { old.files.close(); }
        let slot = Arc::downgrade(&self.kept_files);
        let files = Arc::downgrade(&s.files);
        let _ = std::thread::Builder::new().name("sl-kept-files".into()).spawn(move || {
            std::thread::sleep(KEEP_FILES);
            let (Some(slot), Some(files)) = (slot.upgrade(), files.upgrade()) else { return };
            let mut slot = slot.lock().unwrap();
            if slot.as_ref().is_some_and(|kept| Arc::ptr_eq(&kept.files, &files)) {
                slot.take();
                files.close();
            }
        });
    }

    /// A new stream's file room: the one its viewer dropped out of, if that's still kept.
    fn files_for(&self, fingerprint: &str, grants: Permissions) -> Arc<SessionFiles> {
        match self.kept_files.lock().unwrap().take() {
            Some(kept) if kept.viewer == fingerprint && kept.since.elapsed() < KEEP_FILES => {
                kept.files.regrant(grants);
                kept.files
            }
            Some(kept) => {
                kept.files.close();
                Arc::new(SessionFiles::new(grants))
            }
            None => Arc::new(SessionFiles::new(grants)),
        }
    }

    /// Unpairs the devices whose time is over, which ends their connections (TRUST-4).
    fn forget_expired(&self) {
        let expired: Vec<_> = self.trust.lock().unwrap().iter().filter(|c| c.expired()).cloned().collect();
        for device in expired {
            tracing::info!(device = %device.name, "its access has expired");
            if let Err(error) = self.replace_device(&device.fingerprint, None, None, None, None, None) {
                tracing::warn!(device = %device.name, "could not forget the device: {error:#}");
            }
        }
    }

    /// Notes that connection `owner` is here (TRUST-3).
    fn visits(&self, owner: u64, device: &str, fingerprint: &str, kind: VisitKind, control: bool, app: Option<&str>) {
        let visit = Visit { device: device.into(), fingerprint: fingerprint.into(), kind, control, app: app.map(str::to_owned),
            started: crate::history::now(), ended: None };
        if self.history.began(owner, visit) { self.platform.joined(device, kind, control); }
    }

    /// Ends the visits of the viewers no longer in the room.
    fn end_visits(&self) {
        let here: Vec<u64> = self.session.lock().unwrap().iter()
            .flat_map(|s| std::iter::once(s.owner).chain(s.watchers.iter().map(|w| w.owner))).collect();
        self.history.ended_except(&here);
    }

    fn stop_locked(&self, owner: Option<u64>, reason: SessionEnd) {
        self.end_stream(owner, reason);
        self.end_visits();
    }

    fn end_stream(&self, owner: Option<u64>, reason: SessionEnd) {
        if let Some(owner) = owner && self.leave_room(owner, reason) { return; }
        let session = {
            let mut s = self.session.lock().unwrap();
            if !s.as_ref().is_some_and(|s| owner.is_none_or(|owner| s.owner == owner)) { return; }
            self.epoch.store(0, Ordering::Release);
            self.feedback.lock().unwrap().take();
            self.cursor.lock().unwrap().take();
            s.take()
        };
        if let Some(s) = session {
            if reason == SessionEnd::Lost && s.files.busy() { self.keep_files(&s) } else { s.files.close() }
            for ask in s.asks { if let Some(reply) = ask.reply { let _ = reply.send(Err("the stream ended".into())); } }
            if s.video.is_some() {
                self.media.end();
                self.audio.lock().unwrap().take();
                if reason == SessionEnd::Lost { self.platform.stop_lost(s.epoch) } else { self.platform.stop(s.epoch) }
            } else {
                self.platform.stop_input_only(s.epoch);
            }
            if s.ready { self.platform.session_ended(s.epoch, reason); }
            self.settle_microphone();
            self.pairing.notify();
        }
    }

    fn handle_input(&self, owner: u64, event: InputEvent) {
        let gamepad = match &event {
            InputEvent::Scoped { body, .. } => streetlight_proto::control::decode::<InputEvent>(body).is_ok_and(|event| event.is_gamepad()),
            event => event.is_gamepad(),
        };
        if gamepad { return self.handle_gamepad(owner, event); }
        let session = self.session.lock().unwrap();
        let Some(s) = session.as_ref().filter(|s| s.owner == owner && s.ready && s.access.control
            && !self.closed.load(Ordering::Acquire) && self.control_enabled.load(Ordering::Acquire))
        else { return };
        let (epoch, scoped, input_only) = (s.epoch, s.scoped, s.video.is_none());
        let (fingerprint, client) = (s.fingerprint.clone(), s.client.clone());
        let control = self.trust.lock().unwrap().iter().any(|device| device.fingerprint == s.fingerprint && device.permissions.control);
        drop(session);
        if !control { return };
        let Some(event) = event.for_epoch(scoped.then_some(epoch)) else { return };
        if self.platform.locked() { return self.type_password(&fingerprint, &client, &event); }
        let keyboard_or_mouse = matches!(event, InputEvent::Key { .. } | InputEvent::MouseAbs { .. } | InputEvent::MouseMove { .. }
            | InputEvent::MouseButton { .. } | InputEvent::Scroll { .. })
            || matches!(&event, InputEvent::Text(text) if self.platform.supports_text() && streetlight_proto::control::valid_typed_text(text));
        if input_only {
            if keyboard_or_mouse { self.platform.input_only(epoch, event); }
        } else if keyboard_or_mouse
            || (matches!(event, InputEvent::Touch { .. }) && self.platform.supports_touch())
            || (matches!(event, InputEvent::Pen(_)) && self.platform.supports_pen()) {
            self.platform.input(epoch, event);
        }
    }

    fn clipboard_allowed(&self, epoch: u64, writing: bool) -> bool {
        let right = |p: Permissions| p.view && if writing { p.clipboard_write } else { p.clipboard_read };
        !self.closed.load(Ordering::Acquire) && self.session.lock().unwrap().as_ref().is_some_and(|session|
            session.epoch == epoch && right(session.access)
                && self.device_permissions(&session.fingerprint).is_some_and(right))
    }
}

impl Host for State {
    fn identity(&self) -> &Identity { &self.identity }
    fn name(&self) -> String { self.config.name.clone() }
    fn pairing(&self) -> &Pairing { &self.pairing }
    fn is_trusted(&self, fp: &str) -> bool { self.trust.lock().unwrap().iter().any(|p| p.fingerprint == fp && !p.expired()) }
    fn device_permissions(&self, fp: &str) -> Option<Permissions> {
        self.trust.lock().unwrap().iter().find(|c| c.fingerprint == fp && !c.expired()).map(|c| c.permissions)
    }
    fn new_device_permissions(&self) -> Permissions { self.config.new_device_permissions }
    fn sharing_allowed(&self) -> bool { !self.paused.load(Ordering::Acquire) }
    fn capabilities(&self) -> DesktopCapabilities {
        let selection = !self.config.displays.is_empty() || self.platform.supports_display_selection();
        let mut extensions = if selection { vec![streetlight_proto::control::DISPLAY_SELECTION] } else { vec![] };
        extensions.extend([SESSION_CHAT, streetlight_proto::control::SEALED_PROBE, streetlight_proto::control::ROUTES, streetlight_proto::control::NETWORK_TEST,
            streetlight_proto::control::ADAPTIVE_SENDING, streetlight_proto::control::INVITATIONS]);
        if self.config.hardware_video.is_some() { extensions.push(streetlight_proto::control::VIDEO_CAPABILITIES); }
        if self.config.hdr_metadata.is_some() { extensions.push(streetlight_proto::control::HDR10_CAPTURE); }
        if self.platform.supports_apps() {
            extensions.extend([APP_DETAILS, streetlight_proto::control::APP_ARTWORK, streetlight_proto::control::APP_SESSION]);
        }
        if self.platform.tells_wake_targets() || !self.config.wake_targets.is_empty() { extensions.push(WAKE_TARGETS); }
        if self.platform.supports_wake_relay() { extensions.push(WAKE_RELAY); }
        if self.platform.supports_curtain() { extensions.push(CURTAIN); }
        if self.platform.supports_input_only() { extensions.push(INPUT_ONLY); }
        if self.config.live_video_quality {
            extensions.push(streetlight_proto::control::LIVE_VIDEO_QUALITY);
            extensions.push(streetlight_proto::control::PLAY_VIDEO_QUALITY);
        }
        if self.platform.clipboard_available() {
            extensions.push(TEXT_CLIPBOARD);
            if self.platform.rich_clipboard_available() { extensions.push(RICH_CLIPBOARD); }
        }
        if self.config.files { extensions.push(transfer::FILE_TRANSFER); }
        if self.config.files && self.platform.supports_dragged_file() { extensions.push(transfer::DRAGGED_FILE); }
        if self.platform.accepts_gamepads() { extensions.push(streetlight_proto::control::GAMEPAD_GRANT); }
        if self.platform.accepts_gamepads() && self.platform.presents_dualsense() { extensions.push(streetlight_proto::control::PAD_DUALSENSE); }
        let virtual_display = self.platform.virtual_display_limit().is_some();
        if virtual_display { extensions.push(MATCH_DISPLAY_LAYOUT); }
        if virtual_display && self.platform.resizes_displays() { extensions.push(streetlight_proto::control::RESIZE_DISPLAY); }
        if self.platform.supports_h264_444() { extensions.push(streetlight_proto::control::H264_444); }
        extensions.push(MULTI_VIEWER);
        if self.platform.accepts_gamepads() { extensions.push(streetlight_proto::control::CO_OP); }
        if self.platform.supports_text() { extensions.push(streetlight_proto::control::TEXT_INPUT); }
        if self.platform.supports_pen() { extensions.push(streetlight_proto::control::PEN_INPUT); }
        if self.platform.supports_unlock() { extensions.push(streetlight_proto::control::LOCK_NOTICE); }
        if self.platform.supports_microphone() { extensions.push(streetlight_proto::control::MICROPHONE); }
        if self.platform.shows_recording() { extensions.push(streetlight_proto::control::RECORDING_NOTICE); }
        DesktopCapabilities { codecs: self.codecs().iter().copied().filter(|c| *c != Codec::H264444).collect(), mirror: true, virtual_display,
            keyboard_mouse: true, touch: self.platform.supports_touch(), gamepad: self.platform.accepts_gamepads(), audio: self.config.audio, extensions }
    }
    fn hardware_video_profiles(&self) -> Option<&[streetlight_proto::video_caps::VideoProfile]> {
        self.config.hardware_video.as_deref()
    }

    fn wake_targets(&self) -> Vec<WakeTarget> {
        if self.platform.tells_wake_targets() { self.platform.wake_targets() } else { self.config.wake_targets.clone() }
    }
    fn streaming(&self) -> bool { self.session.lock().unwrap().is_some() }
    fn relay_wake(&self, fingerprint: &str, targets: &[WakeTarget]) -> WakeRelayReply {
        // Hold the grant across the local send so a concurrent deny is serialized with it.
        let trust = self.trust.lock().unwrap();
        if self.closed.load(Ordering::Acquire) || !self.platform.supports_wake_relay()
            || !trust.iter().any(|device| device.fingerprint == fingerprint && device.permissions.view && device.wake) {
            return WakeRelayReply::Denied;
        }
        if targets.is_empty() || targets.len() > 16 || !targets.iter().all(WakeTarget::valid) {
            return WakeRelayReply::Failed;
        }
        let now = Instant::now();
        let mut sent = self.wake_sent.lock().unwrap();
        sent.retain(|_, when| now.duration_since(*when) < Duration::from_secs(2));
        if sent.contains_key(fingerprint) {
            return WakeRelayReply::RateLimited;
        }
        sent.insert(fingerprint.to_string(), now);
        match self.platform.send_wake(targets) {
            Ok(true) => WakeRelayReply::Sent,
            Ok(false) => WakeRelayReply::NoMatchingLan,
            Err(error) => {
                tracing::warn!(%error, "relay could not send Wake-on-LAN");
                WakeRelayReply::Failed
            }
        }
    }
    fn remember(&self, mut client: PairedClient) -> Result<()> {
        if self.config.new_device_controllers_and_apps && client.permissions.control {
            (client.gamepad, client.apps) = (true, true);
        }
        let mut guard = self.trust.lock().unwrap();
        let mut trust = guard.clone();
        trust.retain(|p| p.fingerprint != client.fingerprint);
        trust.push(client);
        self.save_trust(&trust)?;
        *guard = trust;
        drop(guard);
        self.pairing.notify();
        Ok(())
    }

    fn remember_peer_certificate(&self, fingerprint: &str, certificate_der: &[u8]) -> Result<()> {
        let mut guard = self.trust.lock().unwrap();
        let Some(index) = guard.iter().position(|client| {
            client.fingerprint == fingerprint && client.certificate_der.as_slice() != certificate_der
        }) else { return Ok(()); };
        let mut trust = guard.clone();
        trust[index].certificate_der = certificate_der.to_vec();
        self.save_trust(&trust)?;
        *guard = trust;
        Ok(())
    }

    fn apps(&self) -> Vec<AppInfo> { vec![AppInfo { id: "desktop".into(), name: "Desktop".into() }] }

    fn app_details(&self, fingerprint: &str) -> Vec<AppDetails> {
        let mut apps: Vec<_> = self.apps().into_iter().map(AppDetails::from).collect();
        if Self::apps_allowed(&self.trust.lock().unwrap(), fingerprint) {
            let discovered = self.platform.app_details();
            if Self::apps_allowed(&self.trust.lock().unwrap(), fingerprint) {
                apps.extend(discovered);
            }
        }
        apps
    }

    fn app_session(&self, fingerprint: &str) -> Option<streetlight_proto::control::AppSession> {
        if !Self::apps_allowed(&self.trust.lock().unwrap(), fingerprint) { return None; }
        let (id, live, kept) = self.platform.app_session()?;
        let name = self.platform.app_details().into_iter().find(|app| app.id == id).map_or_else(|| id.clone(), |app| app.name);
        Some(streetlight_proto::control::AppSession { id, name, live,
            keep_seconds: kept.map(|left| left.as_secs().min(u64::from(u32::MAX)) as u32) })
    }

    fn quit_app(&self, fingerprint: &str, id: &str) -> Option<streetlight_proto::control::AppSession> {
        if !Self::apps_allowed(&self.trust.lock().unwrap(), fingerprint) { return None; }
        if !self.platform.locked() && self.platform.quit_app(id) { tracing::info!(app = id, "game quit by a viewer"); }
        self.app_session(fingerprint)
    }

    fn app_artwork(&self, fingerprint: &str, id: &str) -> Option<Vec<u8>> {
        if id == "desktop" || !Self::apps_allowed(&self.trust.lock().unwrap(), fingerprint) { return None; }
        let app = self.platform.app_details().into_iter().find(|app| app.id == id)?;
        self.platform.app_artwork(&app)
    }

    fn clipboard(&self, owner: u64, fingerprint: &str, request: ClipboardRequest) -> ClipboardReply {
        if !self.platform.clipboard_available() { return ClipboardReply::Unavailable; }
        if request.action.is_rich() && !self.platform.rich_clipboard_available() { return ClipboardReply::Unavailable; }
        {
            let running = self.session.lock().unwrap();
            if self.closed.load(Ordering::Acquire)
                || !running.as_ref().is_some_and(|s| s.owner == owner && s.epoch == request.epoch
                    && s.fingerprint == fingerprint && request.action.allowed(s.access))
                || !self.device_permissions(fingerprint).is_some_and(|p| request.action.allowed(p))
            { return ClipboardReply::Denied; }
        }
        if let Some(error) = request.action.validation_error() {
            return error;
        }
        if self.platform.locked() { return ClipboardReply::Denied; }
        // Native adapters may dispatch to a UI thread and recheck the grant there
        // (`sl_host_clipboard_allowed`), so no lock is held across this call.
        let writing = request.action.is_write();
        let reply = self.platform.clipboard(request.epoch, request.action).validated();
        if self.clipboard_allowed(request.epoch, writing) {
            reply
        } else {
            ClipboardReply::Denied
        }
    }

    fn chat(&self, owner: u64, fingerprint: &str, guest_chat: bool, req: ChatRequest) -> ChatReply {
        if self.closed.load(Ordering::Acquire) { return ChatReply::Denied; }
        let mut running = self.session.lock().unwrap();
        let Some(session) = running.as_mut().filter(|s| s.epoch == req.epoch && (s.owner == owner && s.fingerprint == fingerprint
            || s.watchers.iter().any(|w| w.owner == owner && w.fingerprint == fingerprint && w.offered.chat)))
            else { return ChatReply::Denied; };
        let trust = self.trust.lock().unwrap();
        if !guest_chat && !trust.iter().any(|p| p.fingerprint == fingerprint && p.permissions.view && p.permissions.chat) {
            return ChatReply::Denied;
        }
        session.chat.exchange(ChatAuthor::Viewer, req.action)
    }

    fn active_access(&self, owner: u64) -> Option<Permissions> {
        let session = self.session.lock().unwrap();
        let s = session.as_ref()?;
        if s.owner == owner { Some(s.access) } else { s.watchers.iter().find(|w| w.owner == owner).map(Watcher::access) }
    }

    fn transfer(&self, owner: u64, fingerprint: &str, request: transfer::Request) -> transfer::Reply {
        let direction = request.action.direction();
        if !self.config.files || self.closed.load(Ordering::Acquire) || !self.device_permissions(fingerprint).is_some_and(|p| direction.allowed(p)) {
            return transfer::Reply::Failed(FileFailure::Denied);
        }
        let drag = matches!(request.action, transfer::Action::ClaimDrag);
        let room = self.session.lock().unwrap().as_ref()
            .filter(|s| s.owner == owner && s.epoch == request.epoch && s.fingerprint == fingerprint)
            .filter(|s| s.video.is_some())
            .filter(|s| !drag || (s.access.control && self.control_enabled.load(Ordering::Acquire)))
            .map(|s| s.files.clone());
        let Some(room) = room else { return transfer::Reply::Failed(FileFailure::Denied); };
        // A transfer that someone approved before the lock goes on.
        if matches!(request.action, transfer::Action::ClaimDrag | transfer::Action::Offer(_)) && self.platform.locked() {
            return transfer::Reply::Failed(FileFailure::Denied);
        }
        if drag {
            if !self.platform.supports_dragged_file() {
                return transfer::Reply::Failed(FileFailure::Denied);
            }
            return room.claim_dragged_file(|| self.platform.take_dragged_file(request.epoch));
        }
        room.exchange(request.action)
    }

    fn start(&self, req: StreamRequest, owner: u64, client: String, fingerprint: &str, peer: SocketAddr, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        self.start_capture(req, None, None, owner, client, fingerprint, peer, caps, access)
    }

    fn displays(&self) -> Result<streetlight_proto::control::DisplayList> {
        if self.platform.supports_display_selection() {
            let mut list = self.platform.display_list().map_err(anyhow::Error::msg)?;
            list.max_width = list.max_width.min(self.config.max_width);
            list.max_height = list.max_height.min(self.config.max_height);
            return Ok(list);
        }
        let displays = self.config.displays.clone();
        Ok(streetlight_proto::control::DisplayList { default_id: displays.first().map(|d| d.id.clone()),
            all: displays.len() > 1, displays, max_width: self.config.max_width, max_height: self.config.max_height })
    }

    fn start_display(&self, req: StreamRequest, target: streetlight_proto::control::DisplayTarget, owner: u64, client: String, fingerprint: &str, peer: SocketAddr, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        self.start_capture(req, Some(target), None, owner, client, fingerprint, peer, caps, access)
    }

    fn start_curtain(&self, mut req: StreamRequest, target: Option<DisplayTarget>, mode: CurtainMode, owner: u64, client: String, fingerprint: &str, peer: SocketAddr, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        ensure!(self.platform.supports_curtain(), "this host has no privacy screen");
        ensure!(matches!(target, None | Some(DisplayTarget::Match(_))), "the privacy screen needs a monitor of the stream's own");
        req.display.virtual_display = true;
        self.start_capture(req, target, Some(mode), owner, client, fingerprint, peer, caps, access)
    }

    fn stop(&self, owner: u64) {
        let _gate = self.lifecycle.lock().unwrap();
        self.stop_locked(Some(owner), SessionEnd::Stopped);
        self.apply_if_locked();
        self.lock_after_leaving(false);
    }
    fn disconnected(&self, owner: u64) {
        self.followers.lock().unwrap().remove(&owner);
        self.play_followers.lock().unwrap().remove(&owner);
        self.recorded(owner, None);
        let _gate = self.lifecycle.lock().unwrap();
        self.stop_locked(Some(owner), SessionEnd::Disconnected);
        self.apply_if_locked();
        self.lock_after_leaving(false);
    }
    fn lost(&self, owner: u64) {
        self.followers.lock().unwrap().remove(&owner);
        self.play_followers.lock().unwrap().remove(&owner);
        self.recorded(owner, None);
        let _gate = self.lifecycle.lock().unwrap();
        self.stop_locked(Some(owner), SessionEnd::Lost);
        self.apply_if_locked();
        self.lock_after_leaving(true);
    }
    fn start_input_only(&self, owner: u64, client: String, fingerprint: &str, peer: SocketAddr) -> Result<(u64, Permissions)> {
        let _gate = self.lifecycle.lock().unwrap();
        ensure!(self.platform.supports_input_only(), "input-only sessions are not supported");
        ensure!(!self.paused.load(Ordering::Acquire), "sharing is paused on the host");
        let saved = self.input_only_access(fingerprint).context("this device is not allowed to control the desktop")?;
        self.ensure_unlocked_for(fingerprint)?;
        let access = Permissions::basic(true, true, false)
            .with_clipboard(saved, self.platform.clipboard_available());
        self.claim_session(owner, fingerprint)?;
        self.stop_locked(Some(owner), SessionEnd::Replaced);
        let epoch = rand::random::<u64>().max(1);
        self.platform.start_input_only(epoch, fingerprint).map_err(anyhow::Error::msg)?;
        self.bitrate.store(0, Ordering::Release);
        self.fps.store(0, Ordering::Release);
        self.video_frames.store(0, Ordering::Release);
        self.audio_packets.store(0, Ordering::Release);
        *self.session.lock().unwrap() = Some(Session {
            owner, epoch, ready: false, scoped: true, client, fingerprint: fingerprint.into(), video: None,
            access, chat: ChatRoom::new(false), files: self.files_for(fingerprint, access),
            offered: access, seat: None, watchers: Vec::new(), asks: Vec::new(), play: Default::default(),
        });
        if self.input_only_access(fingerprint).is_none() {
            self.stop_locked(Some(owner), SessionEnd::Replaced);
            bail!("this device is not allowed to control the desktop");
        }
        let client = {
            let mut session = self.session.lock().unwrap();
            let session = session.as_mut().unwrap();
            session.ready = true;
            session.client.clone()
        };
        self.platform.session_ready(epoch, peer);
        self.visits(owner, &client, fingerprint, VisitKind::Input, true, None);
        self.pairing.notify();
        Ok((epoch, access))
    }
    fn request_idr(&self, id: u64) {
        if self.session.lock().unwrap().as_ref().is_some_and(|s| s.video.is_some() && (s.owner == id || s.watchers.iter().any(|w| w.owner == id))) {
            self.media.record_idr_request();
            self.force_idr.store(true, Ordering::Release);
        }
    }
    fn set_bitrate(&self, id: u64, value: u32) {
        if let Some(video) = self.session.lock().unwrap().as_mut().filter(|s| s.owner == id).and_then(|s| s.video.as_mut()) {
            let kbps = video.adaptive.set(value, Instant::now());
            self.bitrate.store(video.rate(kbps), Ordering::Release);
        }
    }
    fn set_video_quality(&self, id: u64, epoch: u64, kbps: u32, fps: u32, play: bool) {
        if !self.config.live_video_quality {
            return;
        }
        if let Some(video) = self.session.lock().unwrap().as_mut()
            .filter(|s| s.owner == id && s.epoch == epoch).and_then(|s| s.video.as_mut()) {
            let ceiling = kbps.clamp(1_000, self.config.max_bitrate_kbps.max(1_000));
            let fps = fps.clamp(1, video.format.fps);
            let now = Instant::now();
            let bitrate = if play {
                ceiling
            } else {
                if video.play_quality {
                    let current = video.kbps.min(ceiling);
                    video.adaptive = Controller::new(current, now);
                }
                video.adaptive.set_ceiling(ceiling, now)
            };
            video.play_quality = play;
            self.bitrate.store(video.rate(bitrate), Ordering::Release);
            self.fps.store(fps, Ordering::Release);
            tracing::debug!(epoch, ceiling, fps, play, "live video quality");
        }
    }
    fn accepts_play_probe(&self, owner: u64) -> bool {
        self.config.live_video_quality && self.session.lock().unwrap().as_ref()
            .is_some_and(|s| s.owner == owner && s.ready && s.video.is_some())
    }
    fn resize_play_video(&self, owner: u64, old_epoch: u64, width: u32, height: u32, peer: SocketAddr) -> Result<StreamInfo> {
        let _gate = self.lifecycle.lock().unwrap();
        ensure!(self.config.live_video_quality && !self.closed.load(Ordering::Acquire), "play video resize is unavailable");
        ensure!(width >= 64 && height >= 64, "invalid play video size");
        self.restart_video(owner, old_epoch, peer, false, |video| {
            ensure!(video.play_quality, "play video adaptation is not active");
            let (native_width, native_height) = video.native_size;
            let (width, height) = fit(native_width, native_height, width.min(native_width), height.min(native_height));
            Ok(((width, height) != (video.format.width, video.format.height))
                .then(|| StreamFormat { width, height, ..video.format.clone() }))
        }, |old, new, format, previous| self.platform.resize_play_video(old, new, format, previous))
    }
    fn resize_display(&self, owner: u64, old_epoch: u64, width: u32, height: u32, peer: SocketAddr) -> Result<StreamInfo> {
        let _gate = self.lifecycle.lock().unwrap();
        ensure!(self.platform.resizes_displays() && !self.closed.load(Ordering::Acquire), "this host can't resize its displays");
        let limits = self.platform.virtual_display_limit().context("this host can't resize its displays")?;
        let (width, height) = (width & !1, height & !1);
        ensure!(width >= 64 && height >= 64 && width <= limits.0 && height <= limits.1, "a display of {width}x{height} can't be made");
        self.restart_video(owner, old_epoch, peer, true, |video| {
            let layout = video.format.layout.as_ref().filter(|layout| layout.monitors.len() == 1 && !video.play_quality)
                .context("only a stream on one monitor of its own can be resized")?;
            if (width, height) == (video.format.width, video.format.height) { return Ok(None); }
            let monitor = VirtualMonitor { pixel_width: width, pixel_height: height, ..layout.monitors[0] };
            let layout = DisplayLayout { monitors: vec![monitor] };
            ensure!(layout.frame_size() == Some((width, height)), "a display of {width}x{height} can't be made");
            let fps = if video.format.codec == Codec::H264444 { full_chroma_fps(width, height, video.format.fps) } else { video.format.fps };
            Ok(Some(StreamFormat { width, height, fps, layout: Some(layout), ..video.format.clone() }))
        }, |old, new, format, previous| self.platform.resize_display(old, new, format, previous))
    }
    fn feedback(&self, id: u64, fb: Feedback) {
        let path = self.pairing.path(id);
        let mut session = self.session.lock().unwrap();
        let Some(session) = session.as_mut() else { return };
        if let Some(watcher) = session.watchers.iter_mut().find(|w| w.owner == id) {
            if let Some((_, mtu)) = path && fit_path(&mut watcher.keys, watcher.seat.request.max_shard_bytes, mtu) {
                self.media.configure(id, watcher.keys.fec, watcher.keys.pace_mbps);
            }
            return;
        }
        let asked_shard = session.seat.as_ref().map(|seat| seat.request.max_shard_bytes);
        let Some(video) = Some(session).filter(|s| s.owner == id).and_then(|s| s.video.as_mut()) else { return };
        *self.feedback.lock().unwrap() = Some(fb.clone());
        let now = Instant::now();
        let mut changed = match (path, asked_shard) {
            (Some((_, mtu)), Some(asked)) => fit_path(&mut video.keys, asked, mtu),
            _ => false,
        };
        if video.play_quality {
            if changed { self.media.configure(id, video.keys.fec, video.keys.pace_mbps); }
            return;
        }
        let linked = video.link.as_mut().is_some_and(|link| link.observe(&fb, now));
        let value = if self.config.adaptive_bitrate { video.adaptive.observe(fb, now) } else { None };
        if linked || value.is_some() {
            let kbps = video.rate(value.unwrap_or(video.kbps));
            // The encoder starts over with a full picture to change its rate, so a few percent wait
            // until they add up.
            let now = self.bitrate.load(Ordering::Acquire);
            if value.is_some() || now.abs_diff(kbps) > now / 10 { self.bitrate.store(kbps, Ordering::Release); }
        }
        if let Some(link) = &video.link {
            let (fec, pace) = (link.fec_percent(), link.pace_mbps(video.kbps));
            changed |= (video.keys.fec.percent, video.keys.pace_mbps) != (fec, pace);
            (video.keys.fec.percent, video.keys.fec.min_parity, video.keys.pace_mbps) = (fec, 2, pace);
            if linked { tracing::info!("the link gets {fec} % repair data and {}", if pace == 0 { "no pacing".into() } else { format!("{pace} Mbit/s pacing") }); }
        }
        if changed { self.media.configure(id, video.keys.fec, video.keys.pace_mbps); }
    }
    fn follow_viewers(&self, owner: u64) { self.followers.lock().unwrap().insert(owner); }

    fn viewer_room(&self, owner: u64) -> ViewerRoom {
        let recording = self.recording.lock().unwrap().clone();
        self.session.lock().unwrap().as_ref().filter(|s| s.video.is_some()).map(|s| Self::room(s, owner, &recording)).unwrap_or_default()
    }

    fn recording(&self, owner: u64, viewer: &str, on: bool) {
        self.recorded(owner, on.then(|| viewer.to_owned()));
    }

    fn follow_players(&self, owner: u64) { self.play_followers.lock().unwrap().insert(owner); }
    fn players(&self, owner: u64) -> streetlight_proto::control::Players { self.players_as_seen_by(owner) }
    fn ask_to_play(&self, owner: u64) -> Result<()> { self.ask_to_play_with(owner) }
    fn let_play(&self, owner: u64, id: u64, play: bool) -> Result<()> { self.set_playing(owner, id, play) }

    fn set_microphone(&self, owner: u64, on: bool) -> Result<bool> { State::set_microphone(self, owner, on) }
    fn has_microphone(&self, owner: u64) -> bool { State::has_microphone(self, owner) }
    fn microphone(&self, owner: u64, number: u32, opus: &[u8]) { self.play_microphone(owner, number, opus); }

    fn pc_lock(&self, owner: u64) -> streetlight_proto::control::PcLock { self.lock_as_seen_by(owner) }

    fn viewer_stream(&self, owner: u64) -> Option<StreamInfo> {
        let session = self.session.lock().unwrap();
        let s = session.as_ref().filter(|s| s.ready)?;
        let video = s.video.as_ref()?;
        if s.owner == owner { return Some(self.info_for(&video.format, &video.keys, s.access.audio)); }
        s.watchers.iter().find(|w| w.owner == owner).map(|w| self.info_for(&video.format, &w.keys, w.audio))
    }

    fn ask_to_watch(&self, ask: control::WatchAsk) -> Result<oneshot::Receiver<control::WatchAnswer>> {
        ensure!(!self.closed.load(Ordering::Acquire), "sharing is stopped");
        ensure!(!self.paused.load(Ordering::Acquire), "sharing is paused on the host");
        let (reply, answer) = oneshot::channel();
        let stale = {
            let mut session = self.session.lock().unwrap();
            let s = session.as_mut().filter(|s| s.ready && s.video.is_some()).context("there is no stream to watch")?;
            ensure!(s.owner != ask.owner && !s.watchers.iter().any(|w| w.owner == ask.owner), "this viewer already views the stream");
            ensure!(s.fingerprint != ask.fingerprint, "this device already has the stream");
            ensure!(!s.asks.iter().any(|a| a.owner == ask.owner), "this viewer is already asking");
            ensure!(self.followers.lock().unwrap().contains(&s.owner), "the viewer in control can't be asked: it needs a newer Streetlight");
            let stale: Vec<u64> = s.watchers.iter().filter(|w| w.fingerprint == ask.fingerprint).map(|w| w.owner).collect();
            let joining = s.watchers.len() - stale.len() + s.asks.iter().filter(|a| !a.control).count();
            ensure!(joining < MAX_WATCHERS, "the stream has as many viewers as it can take");
            if let Some(reason) = unplayable(&s.video.as_ref().unwrap().format, &ask.caps, ask.full_chroma) { bail!(reason); }
            s.asks.push(Ask { owner: ask.owner, client: ask.client, fingerprint: ask.fingerprint, control: false, offered: ask.access,
                seat: Some(Seat::new(ask.peer, &ask.caps, ask.full_chroma, &ask.request)), reply: Some(reply) });
            stale
        };
        // The same device connecting again replaces its old connection.
        for old in stale {
            self.pairing.disconnect_id(old, b"the same viewer connected again");
            self.stop_locked(Some(old), SessionEnd::Replaced);
        }
        self.pairing.notify();
        Ok(answer)
    }

    fn withdraw(&self, owner: u64) {
        let withdrew = self.session.lock().unwrap().as_mut().is_some_and(|s| {
            let before = s.asks.len();
            s.asks.retain(|a| a.owner != owner);
            s.asks.len() != before
        });
        if withdrew { self.pairing.notify(); }
    }

    fn ask_control(&self, owner: u64) -> Result<()> {
        {
            let mut session = self.session.lock().unwrap();
            let s = session.as_mut().context("there is no stream")?;
            let watcher = s.watchers.iter().find(|w| w.owner == owner).context("only a viewer watching the stream can ask for control")?;
            ensure!(!s.asks.iter().any(|a| a.owner == owner), "this viewer is already asking");
            ensure!(self.followers.lock().unwrap().contains(&s.owner), "the viewer in control can't be asked: it needs a newer Streetlight");
            let ask = Ask { owner, client: watcher.client.clone(), fingerprint: watcher.fingerprint.clone(), control: true,
                offered: watcher.offered, seat: None, reply: None };
            s.asks.push(ask);
        }
        self.pairing.notify();
        Ok(())
    }

    fn answer_viewer(&self, owner: u64, asker: u64, allow: bool) -> Result<()> {
        let _gate = self.lifecycle.lock().unwrap();
        let mut joined = None;
        {
            let mut session = self.session.lock().unwrap();
            let s = session.as_mut().filter(|s| s.owner == owner).context("only the viewer in control can answer")?;
            let index = s.asks.iter().position(|a| a.owner == asker).context("that viewer isn't asking")?;
            let mut ask = s.asks.remove(index);
            let reply = ask.reply.take();
            if !allow {
                if let Some(reply) = reply { let _ = reply.send(Err("the viewer in control said no".into())); }
            } else if ask.control {
                self.hand_off(s, asker)?;
            } else if let Some(reply) = reply {
                let seat = ask.seat.context("that viewer can't watch")?;
                let video = s.video.as_ref().context("this stream has no video")?;
                let keys = watcher_keys(&video.keys, &seat.request);
                let audio = video.format.audio && ask.offered.audio && self.config.audio && seat.caps.audio_channels >= video.format.audio_channels;
                let answer = match unplayable(&video.format, &seat.caps, seat.full_chroma) {
                    Some(reason) => Err(reason),
                    None if !self.media.watch(asker, keys.clone(), seat.ip, audio) => Err("the stream changed".into()),
                    None => {
                        let info = self.info_for(&video.format, &keys, audio);
                        let watcher = Watcher { owner: asker, client: ask.client, fingerprint: ask.fingerprint, keys, offered: ask.offered, seat, audio, scoped: true };
                        let access = watcher.access();
                        s.watchers.push(watcher);
                        self.force_idr.store(true, Ordering::Release);
                        Ok((info, access))
                    }
                };
                if reply.send(answer).is_err() {
                    s.watchers.retain(|w| w.owner != asker);
                    self.media.unwatch(asker);
                }
                joined = s.watchers.iter().find(|w| w.owner == asker).map(|w| (w.client.clone(), w.fingerprint.clone()));
            }
        }
        if let Some((client, fingerprint)) = joined { self.visits(asker, &client, &fingerprint, VisitKind::Watch, false, None); }
        self.settle_pads();
        self.settle_microphone();
        self.apply_if_locked();
        self.pairing.notify();
        Ok(())
    }

    fn give_control(&self, owner: u64, to: u64) -> Result<()> {
        let _gate = self.lifecycle.lock().unwrap();
        {
            let mut session = self.session.lock().unwrap();
            let s = session.as_mut().filter(|s| s.owner == owner).context("only the viewer in control can give control")?;
            self.hand_off(s, to)?;
        }
        self.settle_pads();
        self.settle_microphone();
        self.apply_if_locked();
        self.pairing.notify();
        Ok(())
    }

    fn spawn_platform_tasks(self: Arc<Self>, conn: quinn::Connection, owner: u64) {
        if self.platform.supports_cursor_metadata() {
            tokio::spawn(cursor_task(self.clone(), conn.clone(), owner));
        }
        tokio::spawn(async move {
            // The stock viewer opens one reliable input stream per connection.
            if let Ok(mut input) = conn.accept_uni().await {
                while let Ok(Some(event)) = net::recv_msg(&mut input).await { self.handle_input(owner, event); }
            }
        });
    }
}

/// Sends this connection's cursor while it owns a stream with cursor metadata: positions as
/// datagrams when they change (and every 250 ms, as a lost one is not resent), each new shape
/// once on a reliable stream.
async fn cursor_task(state: Arc<State>, conn: quinn::Connection, owner: u64) {
    use streetlight_proto::cursor::Datagram;
    let mut tick = tokio::time::interval(Duration::from_millis(4));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (mut stream, mut sent_serial, mut sent_shape, mut sent_epoch, mut sent_at) = (None, None, None, 0, Instant::now());
    loop {
        tokio::select! { _ = conn.closed() => return, _ = tick.tick() => {} }
        let current = {
            let session = state.session.lock().unwrap();
            let epoch = session.as_ref().filter(|s| (s.owner == owner || s.watchers.iter().any(|w| w.owner == owner)) && s.ready
                && s.video.as_ref().is_some_and(|video| video.format.cursor_metadata)).map(|s| s.epoch);
            epoch.and_then(|epoch| state.cursor.lock().unwrap().clone().filter(|(e, _)| *e == epoch))
        };
        let Some((epoch, mut snapshot)) = current else { continue };
        if epoch != sent_epoch { (sent_serial, sent_shape, sent_epoch) = (None, None, epoch); }
        snapshot.position.epoch = epoch;
        if let Some(bitmap) = snapshot.bitmap.as_ref().filter(|b| sent_shape != Some(b.id)) {
            if stream.is_none() {
                match conn.open_uni().await { Ok(s) => stream = Some(s), Err(_) => return }
            }
            let mut bitmap = bitmap.as_ref().clone();
            bitmap.epoch = epoch;
            if net::send_msg(stream.as_mut().unwrap(), &bitmap).await.is_err() { return; }
            sent_shape = Some(bitmap.id);
        }
        let serial = snapshot.position.serial;
        if sent_serial != Some(serial) || sent_at.elapsed() >= Duration::from_millis(250) {
            let datagram = streetlight_proto::control::encode(&Datagram::Cursor(snapshot.position));
            if conn.send_datagram(datagram[4..].to_vec().into()).is_ok() {
                (sent_serial, sent_at) = (Some(serial), Instant::now());
            }
        }
    }
}

impl State {
    /// Goes on with stream `old_epoch` under new keys in the format `change` gives (`None`: no
    /// change). `restart` makes the video anew in it and may fall back to the old one (false).
    /// With `native`, the new size is also the one play video adapts down from.
    #[allow(clippy::too_many_arguments)]
    fn restart_video(
        &self, owner: u64, old_epoch: u64, peer: SocketAddr, native: bool,
        change: impl FnOnce(&VideoSession) -> Result<Option<StreamFormat>>,
        restart: impl FnOnce(u64, u64, &StreamFormat, &StreamFormat) -> Result<bool, String>,
    ) -> Result<StreamInfo> {
        let (keys, previous, format, audio, followers) = {
            let mut session = self.session.lock().unwrap();
            let active = session.as_mut().filter(|s| s.owner == owner && s.epoch == old_epoch && s.ready)
                .context("desktop session changed")?;
            let video = active.video.as_ref().context("this stream has no video")?;
            let Some(format) = change(video)? else {
                return Ok(self.info_for(&video.format, &video.keys, active.access.audio));
            };
            let previous = video.format.clone();
            let keys = video.keys.rekey();
            // Watchers go on under new keys in the new epoch, those that can show the new format.
            let followers: Vec<(u64, SessionKeys)> = active.watchers.iter()
                .filter(|w| unplayable(&format, &w.seat.caps, w.seat.full_chroma).is_none())
                .map(|w| (w.owner, watcher_keys(&keys, &w.seat.request))).collect();
            active.ready = false;
            (keys, previous, format, active.access.audio, followers)
        };
        let epoch = u64::from_le_bytes(keys.token[..8].try_into().unwrap()).max(1);
        self.media.begin_for(owner, keys.clone(), peer.ip(), audio);
        {
            let session = self.session.lock().unwrap();
            for watcher in session.as_ref().map(|s| &s.watchers[..]).unwrap_or_default() {
                if let Some((_, keys)) = followers.iter().find(|(id, _)| *id == watcher.owner) {
                    self.media.watch(watcher.owner, keys.clone(), watcher.seat.ip, watcher.audio);
                }
            }
        }
        self.force_idr.store(true, Ordering::Release);
        self.epoch.store(epoch, Ordering::Release);
        if let Some(audio) = self.audio.lock().unwrap().as_mut() {
            audio.pending.clear();
            audio.next_us = 0;
        }
        let result = restart(old_epoch, epoch, &format, &previous);
        let info = {
            let mut session = self.session.lock().unwrap();
            let active = session.as_mut().unwrap();
            active.epoch = epoch;
            active.scoped = true;
            active.watchers.retain_mut(|watcher| {
                let Some((_, keys)) = followers.iter().find(|(id, _)| *id == watcher.owner) else { return false };
                watcher.keys = keys.clone();
                true
            });
            let audio = active.access.audio;
            let video = active.video.as_mut().unwrap();
            video.keys = keys;
            match result {
                Ok(changed) => {
                    if changed {
                        if native { video.native_size = (format.width, format.height); }
                        video.format = format;
                    }
                    let info = self.info_for(&video.format, &video.keys, audio);
                    active.ready = true;
                    Ok(info)
                }
                Err(error) => Err(error),
            }
        };
        self.platform.session_ended(old_epoch, SessionEnd::Replaced);
        match info {
            Ok(info) => {
                self.platform.session_ready(epoch, peer);
                self.pairing.notify();
                Ok(info)
            }
            Err(error) => {
                self.stop_locked(Some(owner), SessionEnd::Replaced);
                bail!("{error}");
            }
        }
    }

    fn input_only_access(&self, fingerprint: &str) -> Option<Permissions> {
        if self.closed.load(Ordering::Acquire) || !self.control_enabled.load(Ordering::Acquire) {
            return None;
        }
        self.device_permissions(fingerprint).filter(|p| p.view && p.control)
            .map(|p| Permissions::basic(true, true, false).with_clipboard(p, self.platform.clipboard_available()))
    }

    fn claim_session(&self, owner: u64, fingerprint: &str) -> Result<()> {
        // The same device coming back can replace a connection that hasn't timed out.
        let stale = self.session.lock().unwrap().as_ref().filter(|s| s.owner != owner && s.fingerprint == fingerprint).map(|s| s.owner);
        if let Some(old) = stale {
            self.pairing.disconnect_id(old, b"the same viewer connected again");
            self.stop_locked(Some(old), SessionEnd::Replaced);
        }
        ensure!(self.session.lock().unwrap().as_ref().is_none_or(|s| s.owner == owner), "host busy");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_capture(&self, req: StreamRequest, target: Option<DisplayTarget>, curtain: Option<CurtainMode>, owner: u64, client: String, fingerprint: &str, peer: SocketAddr, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        let _gate = self.lifecycle.lock().unwrap();
        ensure!(!self.closed.load(Ordering::Acquire), "sharing is stopped");
        ensure!(!self.paused.load(Ordering::Acquire), "sharing is paused on the host");
        ensure!(curtain.is_none() || self.curtain_allowed(fingerprint), "this device is not allowed to use the privacy screen; allow it for the device on the host's page");
        let app = if let Some(id) = req.app.as_deref().filter(|&id| id != "desktop") {
            ensure!(Self::apps_allowed(&self.trust.lock().unwrap(), fingerprint), "this device is not allowed to launch apps");
            ensure!(!self.platform.locked(), "the PC is locked; unlock it before starting an app");
            Some(self.platform.app_details().into_iter().find(|app| app.id == id)
                .with_context(|| format!("app {id:?} is not installed or available"))?)
        } else { None };
        if app.is_none() && let Some(reason) = self.platform.no_desktop() { bail!("{reason}"); }
        self.ensure_unlocked_for(fingerprint)?;
        let app_limits = app.as_ref().and_then(|app| self.platform.app_capture_limits(app));
        if app_limits.is_some() {
            ensure!(app.as_ref().is_some_and(|app| self.platform.app_capture_supports_color(app, req.color)),
                "this game's independent display supports 8-bit SDR");
            ensure!(target.is_none(), "this game uses its own display; omit display selection and layout matching");
        }
        self.claim_session(owner, fingerprint)?;
        let hdr_metadata = match req.color {
            ColorSpace::Sdr709 | ColorSpace::Sdr70910 => None,
            ColorSpace::Hdr10 => {
                ensure!(caps.hdr, "this viewer did not advertise HDR support");
                Some(self.config.hdr_metadata.clone().context("this server has no configured HDR mastering metadata")?)
            }
            ColorSpace::Sdr601Full => bail!("this host does not offer BT.601 capture"),
        };
        let codec = if req.color.bit_depth() == 10 {
            let codecs: Vec<_> = self.config.hardware_video.as_deref().unwrap_or_default().iter()
                .filter(|profile| profile.bit_depth() == 10)
                .map(|profile| profile.codec()).collect();
            ensure!(!codecs.is_empty(), "this host has no 10-bit encoder");
            control::negotiate_codec(req.codec, &caps.codecs, &codecs)?
        } else if req.codec == Codec::H264444 {
            ensure!(self.platform.supports_h264_444() && caps.codecs.contains(&Codec::H264), "no shared H.264 4:4:4 codec");
            Codec::H264444
        } else {
            control::negotiate_codec(req.codec, &caps.codecs, self.codecs())?
        };
        let (layout, limits) = if let Some(limits) = app_limits { (None, limits) } else { match (&target, req.display.virtual_display) {
            (Some(DisplayTarget::Match(layout)), true) => (Some(layout.clone()), self.platform.virtual_display_limit().context("this host does not support matching the viewer's display layout")?),
            (Some(DisplayTarget::Match(_)), false) => bail!("matching the viewer's layout requires virtual displays"),
            (Some(_), true) => bail!("cannot create virtual displays while selecting an existing display"),
            (None, true) => {
                let limits = self.platform.virtual_display_limit().context("this host mirrors an existing display; turn off Virtual display or use --mirror")?;
                ensure!(req.display.scale.is_finite() && (0.5..=4.0).contains(&req.display.scale), "bad display scale");
                let monitor = VirtualMonitor {
                    x: 0, y: 0, pixel_width: req.display.width & !1, pixel_height: req.display.height & !1,
                    scale_120: (req.display.scale * 120.0).round() as u16,
                };
                (Some(DisplayLayout { monitors: vec![monitor] }), limits)
            }
            (.., false) => (None, (self.config.max_width, self.config.max_height)),
        } };
        let decoder_w = caps.max_width.min(limits.0) & !1;
        let decoder_h = caps.max_height.min(limits.1) & !1;
        let cap_w = req.display.width.min(decoder_w) & !1;
        let cap_h = req.display.height.min(decoder_h) & !1;
        ensure!(cap_w >= 64 && cap_h >= 64, "bad display size");
        let list = self.displays()?;
        let selected = if app_limits.is_some() || layout.is_some() || (list.displays.is_empty() && target.is_none()) { Vec::new() }
            else { list.selection(target.as_ref()).context("selected display is not shared by the host")? };
        let (source_w, source_h) = if selected.is_empty() { (self.config.width, self.config.height) }
            else if let Some(size) = self.platform.source_size(&selected) { size } else {
            let left = selected.iter().map(|d| i64::from(d.x)).min().unwrap();
            let top = selected.iter().map(|d| i64::from(d.y)).min().unwrap();
            let right = selected.iter().map(|d| i64::from(d.x) + i64::from(d.width)).max().unwrap();
            let bottom = selected.iter().map(|d| i64::from(d.y) + i64::from(d.height)).max().unwrap();
            ((right - left).clamp(1, u32::MAX as i64) as u32, (bottom - top).clamp(1, u32::MAX as i64) as u32)
        };
        let (width, height) = if let Some(layout) = &layout {
            let (width, height) = layout.frame_size().context("invalid or oversized virtual display layout")?;
            ensure!(width <= decoder_w && height <= decoder_h, "virtual display layout needs a {width}x{height} capture; this connection allows {decoder_w}x{decoder_h}");
            if matches!(target, Some(DisplayTarget::Match(_))) {
                ensure!(width <= cap_w && height <= cap_h, "virtual display layout exceeds the requested frame size");
            }
            (width, height)
        } else if app_limits.is_some() {
            // A kept game resumes at the size it was started at, if this viewer can take it.
            app.as_ref().and_then(|app| self.platform.resume_size(&app.id))
                .filter(|&(w, h)| w <= decoder_w && h <= decoder_h).unwrap_or((cap_w, cap_h))
        }
        else { fit(source_w, source_h, cap_w, cap_h) };
        ensure!(width >= 32 && height >= 32, "display does not fit the requested frame");
        let mut fps = req.display.fps.min(caps.max_fps).clamp(1, self.config.max_fps.max(1));
        if codec == Codec::H264444 { fps = full_chroma_fps(width, height, fps); }
        let bitrate = req.bitrate_kbps.clamp(1_000, self.config.max_bitrate_kbps.max(1_000));
        let audio = if self.config.audio && access.audio && caps.audio_channels >= 2 {
            let capacity = if caps.audio_channels > 2 { self.platform.audio_channels().min(caps.audio_channels) } else { 2 };
            streetlight_proto::audio::Layout::within_capacity(capacity).and_then(|layout| {
                let (streams, coupled, map) = layout.opus();
                let channels = usize::from(layout.channels());
                opus::MSEncoder::new(48_000, streams, coupled, map, opus::Application::LowDelay).ok().map(|mut encoder| {
                    let _ = encoder.set_bitrate(opus::Bitrate::Bits(64_000 * i32::from(layout.channels())));
                    Pcm { encoder, channels, pending: Vec::new(), next_us: 0 }
                })
            })
        } else { None };
        let audio_channels = audio.as_ref().map_or(0, |audio| audio.channels as u8);
        // A game's own display draws its cursor into the picture, unless the platform draws one.
        let cursor_metadata = caps.cursor_metadata && self.platform.supports_cursor_metadata()
            && (app_limits.is_none() || self.platform.draws_app_pointer());
        let format = StreamFormat { width, height, fps, codec, color: req.color, hdr_metadata, hardware_required: req.codec == Codec::Auto && self.config.hardware_video.is_some(), audio: audio.is_some(), audio_channels, displays: selected.iter().map(|d| d.id.clone()).collect(), layout, curtain, cursor_metadata, viewer: fingerprint.to_owned() };
        let audio_enabled = format.audio;
        self.stop_locked(Some(owner), SessionEnd::Replaced);
        let mut keys = SessionKeys::new(&req);
        let (rtt, mtu) = self.pairing.path(owner).unwrap_or((Duration::ZERO, 1200));
        fit_path(&mut keys, req.max_shard_bytes, mtu);
        let now = Instant::now();
        // A VPN is mostly someone's home upload or a phone: begin low and let clean seconds raise it.
        let start = if self.config.adaptive_bitrate && streetlight_proto::routes::through_vpn(peer.ip()) { bitrate.min(VPN_START_KBPS) } else { bitrate };
        let link = (req.pace_mbps == AUTOMATIC_PACING).then(|| Link::new(req.fec_percent, rtt, now));
        if let Some(link) = &link {
            keys.fec = FecConfig { percent: link.fec_percent(), min_parity: 2, ..keys.fec };
            keys.pace_mbps = link.pace_mbps(start);
        }
        let encoder_kbps = link.as_ref().map_or(start, |link| link.encoder_kbps(start));
        let (key, token) = (keys.key, keys.token);
        let epoch = u64::from_le_bytes(token[..8].try_into().unwrap()).max(1);
        self.media.begin_for(owner, keys.clone(), peer.ip(), true);
        *self.audio.lock().unwrap() = audio;
        self.bitrate.store(encoder_kbps, Ordering::Release);
        self.fps.store(fps, Ordering::Release);
        self.force_idr.store(true, Ordering::Release);
        self.video_frames.store(0, Ordering::Relaxed);
        self.audio_packets.store(0, Ordering::Relaxed);
        self.epoch.store(epoch, Ordering::Release);
        let started = match app.as_ref() {
            Some(app) => {
                let allowed = || !self.closed.load(Ordering::Acquire) && Self::apps_allowed(&self.trust.lock().unwrap(), fingerprint);
                self.platform.start_app(epoch, &format, app, &allowed).and_then(|()| {
                    if allowed() { Ok(()) } else { Err("this device is not allowed to launch apps".into()) }
                })
            }
            None => self.platform.start(epoch, &format),
        };
        let granted = self.grant(access, audio_enabled);
        let seat = Seat::new(peer, caps, codec == Codec::H264444, &req);
        *self.session.lock().unwrap() = Some(Session { owner, epoch, ready: false, scoped: target.is_some(), client, fingerprint: fingerprint.into(), video: Some(VideoSession { format, native_size: (width, height), keys, adaptive: Controller::starting_at(bitrate, start, now), link, kbps: start, play_quality: false }), access: granted, chat: ChatRoom::new(granted.chat), files: self.files_for(fingerprint, granted),
            offered: access, seat: Some(seat), watchers: Vec::new(), asks: Vec::new(), play: Default::default() });
        if let Err(reason) = started {
            self.stop_locked(Some(owner), SessionEnd::Replaced);
            bail!("{reason}");
        }
        if curtain.is_some() && !self.curtain_allowed(fingerprint) {
            self.stop_locked(Some(owner), SessionEnd::Replaced);
            bail!("this device is not allowed to use the privacy screen; allow it for the device on the host's page");
        }
        if self.closed.load(Ordering::Acquire) {
            self.stop_locked(Some(owner), SessionEnd::Shutdown);
            bail!("sharing is stopped");
        }
        // Report the rate the picture really comes at, when the capture can't give the one asked for.
        let asked = fps;
        let fps = self.platform.capture_fps(epoch).filter(|&actual| actual > 0 && actual < asked).unwrap_or(asked);
        if fps != asked {
            tracing::warn!(asked, fps, "the capture gives fewer frames a second than asked for");
            self.fps.store(fps, Ordering::Release);
        }
        let client = {
            let mut session = self.session.lock().unwrap();
            let session = session.as_mut().unwrap();
            if let Some(video) = session.video.as_mut() { video.format.fps = fps; }
            session.ready = true;
            session.client.clone()
        };
        self.platform.session_ready(epoch, peer);
        self.visits(owner, &client, fingerprint, VisitKind::Stream, granted.control, app.as_ref().map(|app| app.name.as_str()));
        self.apply_if_locked();
        self.pairing.notify();
        Ok((StreamInfo { codec, color: req.color, width, height, fps, media_port: self.media.port,
            key, token, cursor_metadata, audio_channels, audio_sample_rate: 48_000 }, granted))
    }

    /// The stream as one viewer gets it: without sound when it may not hear it.
    fn info_for(&self, format: &StreamFormat, keys: &SessionKeys, audio: bool) -> StreamInfo {
        let mut info = self.stream_info(format, keys);
        if !audio { info.audio_channels = 0; }
        info
    }

    /// What a viewer in control may do, from what its device may.
    fn grant(&self, offered: Permissions, audio: bool) -> Permissions {
        Permissions::basic(true, offered.control && self.control_enabled.load(Ordering::Acquire), audio)
            .with_clipboard(offered, self.platform.clipboard_available()).with_chat(offered, true).with_files(offered, self.config.files)
    }

    /// Notes whether connection `owner` saves the stream, as `viewer`, and says so on the
    /// host's desktop and in the room (DESK-15).
    fn recorded(&self, owner: u64, viewer: Option<String>) {
        let mut recording = self.recording.lock().unwrap();
        let before = match &viewer {
            Some(name) => recording.insert(owner, name.clone()),
            None => recording.remove(&owner),
        };
        drop(recording);
        match (before, viewer) {
            (None, Some(name)) => self.platform.recording(&name, true),
            (Some(name), None) => self.platform.recording(&name, false),
            _ => return,
        }
        self.pairing.notify();
    }

    /// The room as connection `owner` sees it.
    fn room(s: &Session, owner: u64, recording: &BTreeMap<u64, String>) -> ViewerRoom {
        let viewer = |id: u64, name: &str, control: bool| RoomViewer {
            id, name: name.to_owned(), control, you: id == owner, recording: recording.contains_key(&id),
        };
        let mut viewers = vec![viewer(s.owner, &s.client, true)];
        viewers.extend(s.watchers.iter().map(|w| viewer(w.owner, &w.client, false)));
        let asking = if s.owner == owner {
            s.asks.iter().map(|a| ViewerAsk { id: a.owner, name: a.client.clone(), control: a.control }).collect()
        } else { Vec::new() };
        ViewerRoom { viewers, asking, waiting: s.asks.iter().any(|a| a.owner == owner && a.control) }
    }

    /// Gives control of `s` to watcher `to`; the viewer in control watches instead. The stream
    /// and its epoch go on: each keeps its own keys. The clipboard and files are the controller's,
    /// so the old one's file room closes.
    fn hand_off(&self, s: &mut Session, to: u64) -> Result<()> {
        let index = s.watchers.iter().position(|w| w.owner == to).context("that viewer isn't watching")?;
        let seat = s.seat.clone().context("this stream can't be handed over")?;
        let video = s.video.as_mut().context("this stream has no video")?;
        let new = s.watchers.remove(index);
        let old = Watcher {
            owner: s.owner, client: std::mem::replace(&mut s.client, new.client),
            fingerprint: std::mem::replace(&mut s.fingerprint, new.fingerprint),
            keys: std::mem::replace(&mut video.keys, new.keys), offered: std::mem::replace(&mut s.offered, new.offered),
            seat, audio: s.access.audio, scoped: std::mem::replace(&mut s.scoped, new.scoped),
        };
        s.owner = new.owner;
        s.play_after_handoff(old.owner, self.play_followers.lock().unwrap().contains(&old.owner));
        s.seat = Some(new.seat);
        s.files.close();
        s.access = self.grant(s.offered, new.audio);
        s.access.chat = s.access.chat && s.chat.is_open();
        s.files = Arc::new(SessionFiles::new(s.access));
        s.asks.retain(|a| a.owner != new.owner);
        s.watchers.push(old);
        self.feedback.lock().unwrap().take();
        if s.access.control { self.history.controls(s.owner); }
        tracing::info!(viewer = %s.client, "control handed over");
        Ok(())
    }

    /// A viewer that isn't the only one leaves: a watcher or one asking goes, and the stream goes
    /// on for the others; when the viewer in control leaves, the longest watcher with the right
    /// to control gets it. False when the stream ends with it.
    fn leave_room(&self, owner: u64, reason: SessionEnd) -> bool {
        let mut session = self.session.lock().unwrap();
        let Some(s) = session.as_mut() else { return false };
        if s.owner != owner {
            let before = (s.watchers.len(), s.asks.len());
            s.asks.retain(|a| a.owner != owner);
            s.watchers.retain(|w| w.owner != owner);
            if (s.watchers.len(), s.asks.len()) != before {
                self.media.unwatch(owner);
                drop(session);
                self.settle_pads();
                self.settle_microphone();
                self.pairing.notify();
            }
            return true;
        }
        if reason == SessionEnd::Replaced || !s.ready || s.watchers.is_empty() || s.video.is_none() { return false; }
        let control = self.control_enabled.load(Ordering::Acquire);
        let index = s.watchers.iter().position(|w| control && self.device_permissions(&w.fingerprint).is_some_and(|p| p.control)).unwrap_or(0);
        let to = s.watchers[index].owner;
        if reason == SessionEnd::Lost && s.files.busy() {
            self.keep_files(s);
            s.files = Arc::new(SessionFiles::new(Permissions::default()));
        }
        if self.hand_off(s, to).is_err() { return false; }
        s.watchers.retain(|w| w.owner != owner);
        self.media.unwatch(owner);
        drop(session);
        self.settle_pads();
        self.settle_microphone();
        self.pairing.notify();
        true
    }

    fn stream_info(&self, format: &StreamFormat, keys: &SessionKeys) -> StreamInfo {
        StreamInfo { codec: format.codec, color: format.color, width: format.width, height: format.height,
            fps: format.fps, media_port: self.media.port, key: keys.key, token: keys.token,
            cursor_metadata: format.cursor_metadata, audio_channels: format.audio_channels, audio_sample_rate: 48_000 }
    }

    fn codecs(&self) -> &[Codec] {
        if !self.config.codecs.is_empty() { &self.config.codecs }
        else if self.config.hevc { &[Codec::H264, Codec::Hevc] } else { &[Codec::H264] }
    }
}

/// `clients.json`: the service's list, or the KDE host's `{"clients": [...]}`.
#[derive(Deserialize)]
#[serde(untagged)]
enum TrustFile {
    List(Vec<PairedClient>),
    Wrapped {
        clients: Vec<PairedClient>,
        #[serde(default)]
        grants_migrated: bool,
    },
}

impl TrustFile {
    /// The devices, whether the file was the KDE host's, and whether this changed them.
    ///
    /// The KDE host let any device with control use controllers and launch apps. The service has
    /// a grant for each, so the first read of a KDE file grants both to those devices, once.
    /// An older KDE host rewriting the file drops the mark, and the next read grants them again.
    fn decode(data: &[u8]) -> Result<(Vec<PairedClient>, bool, bool)> {
        Ok(match serde_json::from_slice(data).context("invalid host trust store")? {
            TrustFile::List(clients) => (clients, false, false),
            TrustFile::Wrapped { clients, grants_migrated: true } => (clients, true, false),
            TrustFile::Wrapped { mut clients, grants_migrated: false } => {
                for client in clients.iter_mut().filter(|c| c.permissions.view && c.permissions.control) {
                    (client.gamepad, client.apps) = (true, true);
                }
                (clients, true, true)
            }
        })
    }

    fn encode(clients: &[PairedClient], wrapped: bool) -> Result<Vec<u8>> {
        Ok(if wrapped {
            serde_json::to_vec_pretty(&serde_json::json!({ "clients": clients, "grants_migrated": true }))?
        } else { serde_json::to_vec(clients)? })
    }
}

fn fit(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(max_w), u64::from(max_h));
    if mw * h <= mh * w { (max_w, (mw * h / w) as u32 & !1) }
    else { ((mh * w / h) as u32 & !1, max_h) }
}

/// A running desktop host. Dropping it stops sharing, closes the listeners and joins every task.
///
/// `open` creates its own Tokio runtime: open and drop the service outside any async context.
pub struct Service {
    endpoint: quinn::Endpoint,
    state: Arc<State>,
    runtime: Option<tokio::runtime::Runtime>,
    discovery: Option<mdns_sd::ServiceDaemon>,
}

impl Service {
    pub fn open(mut config: Config, platform: Arc<dyn DesktopPlatform>) -> Result<Self> {
        if let Some(metadata) = &config.hdr_metadata {
            metadata.validate().context("invalid HDR mastering metadata")?;
            ensure!(config.hardware_video.as_deref().unwrap_or_default().iter().any(|profile| profile.bit_depth() == 10),
                "HDR capture requires a 10-bit hardware encoder");
        }
        if config.files && !FILES_SUPPORTED {
            tracing::warn!("session file transfer is not available on this platform");
            config.files = false;
        }
        ensure!(config.width > 0 && config.height > 0 && !config.name.trim().is_empty(), "choose a display and host name");
        std::fs::create_dir_all(&config.data_dir)?;
        let identity = Identity::load_or_create(&config.data_dir, "host")?;
        let trust_path = config.data_dir.join("clients.json");
        let (trust, trust_wrapped) = match std::fs::read(&trust_path) {
            Ok(data) => {
                let (trust, wrapped, migrated) = TrustFile::decode(&data)?;
                if migrated { crate::storage::write_private(&trust_path, &TrustFile::encode(&trust, wrapped)?)?; }
                (trust, wrapped)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), false),
            Err(e) => return Err(e.into()),
        };
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let loopback = config.loopback_only.then(|| {
            if config.loopback_ipv6 { std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST) }
            else { std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) }
        });
        let endpoint = {
            let _ctx = runtime.enter();
            if let Some(ip) = loopback {
                quinn::Endpoint::server(net::desktop_server_config(&identity)?, (ip, config.control_port).into())?
            } else { control::bind(&identity, config.control_port)? }
        };
        let actual_port = endpoint.local_addr()?.port();
        let media = match loopback {
            Some(ip) => MediaServer::bind_at((ip, config.media_port).into()),
            None => MediaServer::bind(config.media_port),
        }.context("bind UDP media socket")?;
        let discovery = (config.advertise && !config.loopback_only)
            .then(|| advertise(&config.mdns_service, &config.name, actual_port, &config.mdns_txt)
                .map_err(|e| tracing::warn!("mDNS advertisement failed: {e:#}")).ok())
            .flatten();
        let control = config.control;
        let state = Arc::new(State { lock: Default::default(), pad_gate: Mutex::new(()), play_followers: Mutex::default(), history: History::open(&config.data_dir), config, platform, identity, trust: Mutex::new(trust), trust_wrapped, media,
            wake_sent: Mutex::default(),
            pairing: Pairing::new(watch::channel(0).0),
            session: Mutex::new(None), followers: Mutex::default(), recording: Mutex::default(), microphone: Mutex::default(), kept_files: Arc::default(), lifecycle: Mutex::new(()), audio: Mutex::new(None),
            closed: AtomicBool::new(false), paused: AtomicBool::new(false), control_enabled: AtomicBool::new(control), epoch: AtomicU64::new(0), bitrate: AtomicU32::new(0), fps: AtomicU32::new(0),
            force_idr: AtomicBool::new(false), rumble_serial: AtomicU32::new(0), feedback: Mutex::new(None), cursor: Mutex::new(None), video_frames: AtomicU64::new(0), audio_packets: AtomicU64::new(0),
        });
        let _ = state.lock.service.set(Arc::downgrade(&state));
        state.apply_lock();
        runtime.spawn(control::serve(state.clone(), endpoint.clone()));
        let expiring = Arc::downgrade(&state);
        runtime.spawn(async move {
            // Short steps of the wall clock, as a timer stands still while the PC sleeps.
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            loop {
                tick.tick().await;
                let Some(state) = expiring.upgrade() else { return };
                if state.trust.lock().unwrap().iter().any(PairedClient::expired) {
                    let _ = tokio::task::spawn_blocking(move || state.forget_expired()).await;
                }
            }
        });
        Ok(Self { endpoint, state, runtime: Some(runtime), discovery })
    }

    /// Stops sharing: closes viewers and the listener and stops capture. Idempotent.
    pub fn halt(&self) {
        self.state.closed.store(true, Ordering::Release);
        self.endpoint.close(0u32.into(), b"sharing stopped on host");
        let _gate = self.state.lifecycle.lock().unwrap();
        self.state.stop_locked(None, SessionEnd::Shutdown);
        self.state.lock_before_stopping();
    }

    /// Pauses or resumes sharing. Pausing ends every connection and stream, and refuses pairing
    /// and new streams until resumed; unlike [`Service::halt`], the listener stays open.
    pub fn set_sharing(&self, enabled: bool) {
        let state = &self.state;
        if state.paused.swap(!enabled, Ordering::AcqRel) == !enabled { return; }
        if !enabled {
            state.pairing.disconnect_all(b"sharing paused on host");
            let _gate = state.lifecycle.lock().unwrap();
            state.stop_locked(None, SessionEnd::Stopped);
            state.lock_after_leaving(false);
        }
        state.pairing.notify();
    }

    /// Runs an action while there is no stream or capture in transition. A start or stop
    /// already in progress makes this return immediately. The action must not re-enter it.
    pub fn try_while_idle(&self, action: impl FnOnce()) {
        let Ok(_gate) = self.state.lifecycle.try_lock() else { return };
        if self.state.session.lock().unwrap().is_none() { action(); }
    }

    /// The UDP port the QUIC control endpoint listens on.
    pub fn port(&self) -> u16 { self.endpoint.local_addr().map_or(0, |addr| addr.port()) }

    /// The UDP port media is sent from.
    pub fn media_port(&self) -> u16 { self.state.media.port }

    /// This host's certificate fingerprint, as viewers pin it.
    pub fn fingerprint(&self) -> String {
        streetlight_proto::pair::fingerprint_hex(&self.state.identity.fingerprint())
    }

    /// Ticks whenever a pairing request arrives or is answered, a session starts or stops, or the
    /// trusted devices change. Read [`Service::status`] after each tick.
    pub fn changes(&self) -> watch::Receiver<u64> { self.state.pairing.subscribe() }

    pub fn status(&self) -> Status {
        let state = &self.state;
        let microphone = state.microphone_viewer();
        let session = state.session.lock().unwrap();
        Status {
            port: self.port(),
            sharing: !state.paused.load(Ordering::Acquire),
            pending: state.pairing.pending(),
            client: session.as_ref().map(|s| s.client.clone()),
            watchers: session.as_ref().map(|s| s.watchers.iter().map(|w| w.client.clone()).collect()).unwrap_or_default(),
            recording: state.recording.lock().unwrap().values().cloned().collect(),
            microphone,
            client_fingerprint: session.as_ref().map(|s| s.fingerprint.clone()),
            format: session.as_ref().and_then(|s| s.video.as_ref()).map(|video| {
                let mut format = video.format.clone();
                format.fps = state.fps.load(Ordering::Acquire);
                format
            }),
            bitrate_kbps: session.as_ref().filter(|s| s.video.is_some()).map(|_| state.bitrate.load(Ordering::Acquire)),
            feedback: state.feedback.lock().unwrap().clone(),
            audio_packets: state.audio_packets.load(Ordering::Relaxed),
            video_frames: state.video_frames.load(Ordering::Relaxed),
            access: session.as_ref().map(|s| s.access),
            devices: state.trust.lock().unwrap().clone(),
            clipboard_available: state.platform.clipboard_available(),
            chat_room: session.as_ref().filter(|s| s.chat.is_open()).map(|s| s.chat.id().to_string()),
            files_available: state.config.files,
            files_room: session.as_ref().and_then(|s| s.files.id()),
        }
    }

    /// Answers the pending pairing request from `owner`: `Some(pin)` approves it with the PIN the
    /// viewer shows, `None` refuses it. `remember: false` grants this connection only;
    /// `guest_chat` then also allows chat. False if there is no such request or the PIN is not
    /// four digits.
    pub fn respond(&self, owner: u64, pin: Option<&str>, remember: bool, guest_chat: bool) -> bool {
        self.state.pairing.respond_with_chat(Some(owner), pin.map(str::to_owned), remember, guest_chat)
    }

    /// [`Self::respond`] with what the device may do and for how long.
    pub fn approve(&self, owner: u64, approval: Approval) -> bool {
        self.state.pairing.answer(Some(owner), Some(approval))
    }

    /// A link for one device to pair with, as a QR code, without a PIN (TRUST-2). It replaces the
    /// last one and works for [`crate::control::INVITATION_TIME`].
    pub fn invite(&self, approval: Approval) -> Result<String> {
        let port = self.port();
        let addresses: Vec<String> = if self.state.config.loopback_only { vec![format!("127.0.0.1:{port}")] }
            else { streetlight_proto::routes::own()?.into_iter().map(|r| SocketAddr::new(r.address, port).to_string()).collect() };
        ensure!(!addresses.is_empty(), "this computer has no network address");
        let secret = self.state.pairing.invite(approval);
        Ok(streetlight_proto::invite::Invitation { fingerprint: self.fingerprint(), secret, addresses, name: self.state.config.name.clone() }.link())
    }

    pub fn withdraw_invitation(&self) { self.state.pairing.withdraw_invitation(); }

    pub fn invitation_left(&self) -> Option<Duration> { self.state.pairing.invitation_left() }

    /// Keeps a trusted device for `keep_secs` from now, or until it is unpaired (TRUST-4).
    pub fn set_device_expiry(&self, fingerprint: &str, keep_secs: Option<u64>) -> Result<()> {
        let state = &self.state;
        {
            let mut guard = state.trust.lock().unwrap();
            let mut next = guard.clone();
            let device = next.iter_mut().find(|c| c.fingerprint == fingerprint && !c.expired()).context("paired device not found")?;
            device.expires_at = keep_secs.map(|secs| crate::history::now().saturating_add(secs));
            state.save_trust(&next)?;
            *guard = next;
        }
        state.pairing.notify();
        Ok(())
    }

    /// Who has connected, the newest first, and whether each still is (TRUST-3).
    pub fn history(&self) -> Vec<(Visit, bool)> { self.state.history.visits() }

    pub fn clear_history(&self) -> std::io::Result<()> { self.state.history.clear() }

    /// Changes a trusted device's permissions, or with `None` revokes it. Narrowing chat or file
    /// grants applies at once; other changes end the device's connection.
    pub fn set_device_policy(&self, fingerprint: &str, permissions: Option<Permissions>) -> Result<()> {
        self.state.replace_device(fingerprint, permissions, None, None, None, None)
    }

    pub fn set_device_policy_with_gamepad(&self, fingerprint: &str, permissions: Permissions, gamepad: bool) -> Result<()> {
        self.state.replace_device(fingerprint, Some(permissions), Some(gamepad), None, None, None)
    }

    pub fn set_device_grants(&self, fingerprint: &str, permissions: Permissions, gamepad: bool, apps: bool) -> Result<()> {
        self.state.replace_device(fingerprint, Some(permissions), Some(gamepad), Some(apps), None, None)
    }

    pub fn set_device_grants_with_wake(&self, fingerprint: &str, permissions: Permissions, gamepad: bool, apps: bool, wake: bool) -> Result<()> {
        self.state.replace_device(fingerprint, Some(permissions), Some(gamepad), Some(apps), Some(wake), None)
    }

    pub fn set_device_extended_grants(&self, fingerprint: &str, permissions: Permissions, gamepad: bool, apps: bool, wake: bool, curtain: bool) -> Result<()> {
        self.state.replace_device(fingerprint, Some(permissions), Some(gamepad), Some(apps), Some(wake), Some(curtain))
    }

    /// Ends the current viewer's connection without revoking its trust.
    pub fn disconnect_viewer(&self) {
        let fingerprint = self.state.session.lock().unwrap().as_ref().map(|s| s.fingerprint.clone());
        if let Some(fp) = fingerprint { self.state.pairing.disconnect_peer(&fp, b"host disconnected this viewer"); }
    }

    /// Ends an active capture after a platform worker fails. An old worker must
    /// never close a newer connection, including one from the same device.
    pub fn disconnect_viewer_epoch(&self, epoch: u64, reason: &'static [u8]) -> bool {
        let session = self.state.session.lock().unwrap();
        if let Some(active) = session.as_ref().filter(|active| active.epoch == epoch) {
            self.state.pairing.disconnect_id(active.owner, reason);
            return true;
        }
        false
    }

    /// Turns keyboard and mouse control on or off for everyone. A change ends an affected session.
    pub fn enable_input(&self, enabled: bool) {
        let state = &self.state;
        let previous = state.control_enabled.swap(enabled, Ordering::AcqRel);
        if previous != enabled {
            let fp = state.session.lock().unwrap().as_ref().filter(|s| {
                s.access.control || enabled && state.device_permissions(&s.fingerprint).is_some_and(|p| p.control)
            }).map(|s| s.fingerprint.clone());
            if !enabled { state.stop_players(); }
            state.pairing.notify();
            if let Some(fp) = fp { state.pairing.disconnect_peer(&fp, b"access changed"); }
        }
    }

    /// The active bitrate, frame-rate limit and keyframe request, or `None` if `epoch` has ended.
    pub fn video_controls(&self, epoch: u64) -> Option<VideoControls> {
        let state = &self.state;
        if state.epoch.load(Ordering::Acquire) != epoch || state.closed.load(Ordering::Acquire) { return None; }
        Some(VideoControls { bitrate_kbps: state.bitrate.load(Ordering::Acquire), fps: state.fps.load(Ordering::Acquire), keyframe: state.force_idr.swap(false, Ordering::AcqRel) })
    }

    /// Force feedback for the PC's controller `id`, to the viewer that has it.
    pub fn gamepad_rumble(&self, epoch: u64, id: u8, low: u16, high: u16, duration_ms: u16) -> bool {
        use streetlight_proto::cursor::{Datagram, GamepadRumble};
        let serial = self.state.rumble_serial.fetch_add(1, Ordering::Relaxed);
        self.gamepad_datagram(epoch, id, |id| Datagram::GamepadRumble(GamepadRumble { epoch, id, low, high, duration_ms: duration_ms.min(5000), serial }))
    }

    /// The light bar and player lights a game set on a DualSense, to the viewer that has it.
    pub fn gamepad_light(&self, epoch: u64, id: u8, rgb: [u8; 3], player: u8) -> bool {
        use streetlight_proto::cursor::{Datagram, GamepadLight};
        let serial = self.state.rumble_serial.fetch_add(1, Ordering::Relaxed);
        self.state.platform.presents_dualsense()
            && self.gamepad_datagram(epoch, id, |id| Datagram::GamepadLight(GamepadLight { epoch, id, rgb, player, serial }))
    }

    fn gamepad_datagram(&self, epoch: u64, id: u8, message: impl FnOnce(u8) -> streetlight_proto::cursor::Datagram) -> bool {
        let Some((owner, id)) = self.state.pad_holder(epoch, id) else { return false };
        self.state.pairing.send_datagram(owner, streetlight_proto::control::encode(&message(id))[4..].to_vec())
    }

    /// The cursor of a stream with [`StreamFormat::cursor_metadata`]: its position and, when the
    /// shape changed, a new bitmap with a new id. Call it whenever either changes; a copy of the
    /// same snapshot costs nothing. The service sends positions as datagrams and each shape once.
    pub fn cursor(&self, epoch: u64, snapshot: streetlight_proto::cursor::Snapshot) {
        let state = &self.state;
        let session = state.session.lock().unwrap();
        if session.as_ref().is_some_and(|s| s.epoch == epoch
            && s.video.as_ref().is_some_and(|video| video.format.cursor_metadata)) {
            *state.cursor.lock().unwrap() = Some((epoch, snapshot));
        }
    }

    /// Asks for a keyframe, for example after the encoder was reconfigured.
    pub fn force_keyframe(&self, epoch: u64) {
        if self.state.epoch.load(Ordering::Acquire) == epoch { self.state.force_idr.store(true, Ordering::Release); }
    }

    /// One encoded access unit (Annex B, or an AV1 temporal unit). `capture_us` is the low 32
    /// bits of `streetlight_proto::now_us()` when the frame was captured.
    pub fn video(&self, epoch: u64, data: Vec<u8>, keyframe: bool, capture_us: u32) {
        self.video_with_origin(epoch, data, keyframe, capture_us, Default::default());
    }

    /// Like `video`, with the source of the encoded frame for gap diagnostics.
    pub fn video_with_origin(&self, epoch: u64, data: Vec<u8>, keyframe: bool, capture_us: u32, origin: streetlight_proto::media::FrameOrigin) {
        let state = &self.state;
        if state.closed.load(Ordering::Acquire) || state.epoch.load(Ordering::Acquire) != epoch || !(1..=4_000_000).contains(&data.len()) { return; }
        if state.media.send_if_epoch(epoch, MediaMsg::TaggedVideo { data, keyframe, capture_us, origin }) {
            state.video_frames.fetch_add(1, Ordering::Relaxed);
        } else { state.force_idr.store(true, Ordering::Release); }
    }

    /// Interleaved 48 kHz samples in the session's PCM order, up to 8192 whole frames.
    pub fn pcm(&self, epoch: u64, samples: &[f32]) {
        let state = &self.state;
        let len = samples.len();
        if state.closed.load(Ordering::Acquire) || state.epoch.load(Ordering::Acquire) != epoch { return; }
        let mut guard = state.audio.lock().unwrap();
        let Some(pcm) = guard.as_mut().filter(|_| state.epoch.load(Ordering::Acquire) == epoch) else { return; };
        let channels = pcm.channels;
        if !(channels..=8192 * channels).contains(&len) || len % channels != 0 { return; }
        if pcm.pending.is_empty() {
            pcm.next_us = (streetlight_proto::now_us() as u32).wrapping_sub((len as u64 / channels as u64 * 1_000_000 / 48_000) as u32);
        }
        pcm.pending.extend_from_slice(samples);
        let frame_samples = 240 * channels;
        let frames = pcm.pending.len() / frame_samples;
        let mut packet = [0; 2048];
        for frame in pcm.pending[..frames*frame_samples].chunks_exact(frame_samples) {
            if let Ok(count) = pcm.encoder.encode_float(frame, &mut packet)
                && state.media.send_if_epoch(epoch, MediaMsg::Audio { data: packet[..count].to_vec(), capture_us: pcm.next_us }) {
                state.audio_packets.fetch_add(1, Ordering::Relaxed);
            }
            pcm.next_us = pcm.next_us.wrapping_add(5_000);
        }
        pcm.pending.drain(..frames*frame_samples);
    }

    /// Whether the active session may read (or, with `writing`, write) the clipboard now. For
    /// platforms that move the clipboard call to another thread and recheck there.
    pub fn clipboard_allowed(&self, epoch: u64, writing: bool) -> bool { self.state.clipboard_allowed(epoch, writing) }

    /// A chat message or poll from the person at the host.
    pub fn local_chat(&self, request: LocalChat) -> ChatReply {
        let state = &self.state;
        if state.closed.load(Ordering::Acquire) { return ChatReply::Denied; }
        let mut running = state.session.lock().unwrap();
        running.as_mut().map_or(ChatReply::Denied, |session| {
            let reply = session.chat.local(request);
            if matches!(&reply, ChatReply::Closed) { session.access.chat = false; }
            reply
        })
    }

    /// The active session's file room, if its id is `room`. Stop and revoke invalidate it.
    pub fn session_files(&self, room: &str) -> Option<Arc<SessionFiles>> {
        let state = &self.state;
        if !state.config.files || state.closed.load(Ordering::Acquire) { return None; }
        state.session.lock().unwrap().as_ref().filter(|s| s.files.id().as_deref() == Some(room)).map(|s| s.files.clone())
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.halt();
        if let Some(d) = self.discovery.take() { let _ = d.shutdown(); }
        if let Some(rt) = self.runtime.take() {
            rt.block_on(async { let _ = tokio::time::timeout(Duration::from_millis(400), self.endpoint.wait_idle()).await; });
            // Join all tasks before the platform (or a native callback context) can be freed.
            drop(rt);
        }
    }
}

fn advertise(service: &str, name: &str, port: u16, txt: &BTreeMap<String, String>) -> Result<mdns_sd::ServiceDaemon> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let label = service.trim_start_matches('_').split('.').next().unwrap_or("host");
    let id = format!("{label}-{:08x}.local.", rand::random::<u32>());
    let short: String = name.chars().scan(0, |len, c| { *len += c.len_utf8(); (*len <= 60).then_some(c) }).collect();
    let properties: Vec<(&str, &str)> = txt.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    daemon.register(mdns_sd::ServiceInfo::new(service, &short, &id, "", port, &properties[..])?.enable_addr_auto())?;
    Ok(daemon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_json_defaults_match_the_mac_host() {
        let config: Config = serde_json::from_str(r#"{"name":"Mac","data_dir":"/tmp/x","width":3024,"height":1964,
            "audio":true,"control_port":47800,"media_port":47801}"#).unwrap();
        assert_eq!((config.max_width, config.max_height, config.max_fps, config.max_bitrate_kbps), (1920, 1080, 60, 40_000));
        assert_eq!(config.mdns_service, "_streetlight._udp.local.");
        assert!(config.advertise && config.codecs.is_empty() && config.mdns_txt.is_empty());
        assert_eq!(config.new_device_permissions, Permissions::basic(true, false, true));
    }

    #[test]
    fn fit_keeps_aspect_and_even_sizes() {
        assert_eq!(fit(3024, 1964, 1920, 1080), (1662, 1080));
        assert_eq!(fit(2560, 1440, 1920, 1080), (1920, 1080));
    }
}
