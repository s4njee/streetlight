//! The desktop host service shared by native hosts.
//!
//! [`Service`] runs Streetlight's QUIC control, pairing, device trust, per-session permissions,
//! adaptive bitrate and encrypted media. A platform captures, encodes and injects input through
//! [`DesktopPlatform`]: Rust backends implement the trait directly, and native apps use the C ABI
//! in `desktop_ffi.rs` (feature `desktop-ffi`), which wraps the same trait.
use std::{collections::BTreeMap, path::PathBuf,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}}, time::{Duration, Instant}};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use streetlight_proto::control::{AppInfo, ClientCaps, Codec, ColorSpace, DesktopCapabilities, DisplayInfo, Feedback, InputEvent, Permissions, StreamInfo, StreamRequest};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::control::{
    ChatAuthor, ChatReply, ChatRequest, ClipboardAction, ClipboardReply, ClipboardRequest,
    SESSION_CHAT, TEXT_CLIPBOARD, valid_clipboard_text,
};
use tokio::sync::watch;

use crate::{adaptive::Controller, control::{self, Host, PairPrompt, PairedClient, Pairing}, media::{MediaMsg, MediaServer, SessionKeys}};
use crate::chat::{ChatRoom, LocalRequest as LocalChat};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use crate::transfer::SessionFiles;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub use files_unavailable::SessionFiles;
use streetlight_proto::transfer::{self, Direction as FileDirection, Failure as FileFailure};

#[cfg(feature = "desktop-ffi")]
#[path = "desktop_ffi.rs"]
mod ffi;

/// What the platform does for a [`Service`].
///
/// Methods may be called on any thread. `start` and `stop` run under the service's lifecycle
/// lock: never call [`Service::halt`] or drop the service from inside a callback. `input` and
/// `clipboard` run with no service lock held.
pub trait DesktopPlatform: Send + Sync + 'static {
    /// Begin capturing for `epoch` in `format`. Encoded video goes to [`Service::video`] and
    /// stereo 48 kHz PCM (when `format.audio`) to [`Service::pcm`], both with this epoch.
    /// An error ends the stream; its text is shown to the viewer.
    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String>;
    /// Stop capturing for `epoch` and release any input still held.
    fn stop(&self, epoch: u64);
    /// A keyboard, mouse or scroll event for the active epoch, already permission-checked.
    /// Absolute positions are normalised to 0..=65535 over the streamed displays.
    fn input(&self, epoch: u64, event: InputEvent);
    /// Whether this platform can read and write plain-text clipboard contents.
    fn clipboard_available(&self) -> bool { false }
    /// Read or write the clipboard for `epoch`, already permission-checked. Written text has
    /// passed `valid_clipboard_text`; text read back is checked again by the service.
    fn clipboard(&self, _epoch: u64, _action: ClipboardAction) -> ClipboardReply { ClipboardReply::Unavailable }
}

/// The service's settings. Native apps send this as JSON to `sl_host_open`.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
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
}

/// Session file transfer needs `file-io` (Linux and macOS). Elsewhere every session's room is
/// empty and closed, `Config::files` is ignored, and viewers are not offered file transfer.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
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
    }
}

const FILES_SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));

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
        Self { name: name.into(), data_dir: data_dir.into(), width, height, displays: Vec::new(), audio: true,
            hevc: false, codecs: Vec::new(), control: true, files: false, loopback_only: false, loopback_ipv6: false,
            control_port: streetlight_proto::control::CONTROL_PORT, media_port: streetlight_proto::control::MEDIA_PORT,
            max_width: default_max_width(), max_height: default_max_height(), max_fps: default_max_fps(),
            max_bitrate_kbps: default_max_bitrate(), advertise: true, mdns_service: default_mdns_service(),
            mdns_txt: BTreeMap::new(), new_device_permissions: default_new_device() }
    }
}

/// What the platform is asked to capture and encode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFormat {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: Codec,
    pub audio: bool,
    /// Ids of the selected displays; empty for the single unnamed source.
    pub displays: Vec<String>,
}

/// What the platform should do with the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoControls {
    pub bitrate_kbps: u32,
    /// Encode the next frame as a keyframe. Reading this clears the request.
    pub keyframe: bool,
}

/// A snapshot for a local status display. Native apps get it as JSON from `sl_host_status`.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub port: u16,
    pub pending: Option<PairPrompt>,
    pub client: Option<String>,
    pub format: Option<StreamFormat>,
    pub audio_packets: u64,
    pub video_frames: u64,
    pub access: Option<Permissions>,
    pub devices: Vec<PairedClient>,
    pub clipboard_available: bool,
    pub chat_room: Option<String>,
    pub files_available: bool,
    pub files_room: Option<String>,
}

struct Session { owner: u64, epoch: u64, scoped: bool, client: String, fingerprint: String, format: StreamFormat, access: Permissions, adaptive: Controller, chat: ChatRoom, files: Arc<SessionFiles> }

struct Pcm {
    encoder: opus::Encoder,
    pending: Vec<f32>,
    next_us: u32,
}

struct State {
    platform: Arc<dyn DesktopPlatform>,
    config: Config,
    identity: Identity,
    pairing: Pairing,
    trust: Mutex<Vec<PairedClient>>,
    media: MediaServer,
    session: Mutex<Option<Session>>,
    lifecycle: Mutex<()>,
    audio: Mutex<Option<Pcm>>,
    closed: AtomicBool,
    control_enabled: AtomicBool,
    epoch: AtomicU64,
    bitrate: AtomicU32,
    force_idr: AtomicBool,
    video_frames: AtomicU64,
    audio_packets: AtomicU64,
}

impl State {
    fn replace_device(&self, fingerprint: &str, permissions: Option<Permissions>) -> Result<()> {
        let mut guard = self.trust.lock().unwrap();
        let mut next = guard.clone();
        let index = next.iter().position(|c| c.fingerprint == fingerprint).context("paired device not found")?;
        let previous = next[index].permissions;
        let mut auxiliary_only = None;
        if let Some(permissions) = permissions {
            let effective = permissions.supported().with_clipboard(permissions, self.platform.clipboard_available())
                .with_files(permissions, self.config.files);
            if effective == previous { return Ok(()); }
            if (Permissions { chat: previous.chat, file_send: previous.file_send, file_receive: previous.file_receive, ..effective }) == previous {
                auxiliary_only = Some(effective);
            }
            next[index].permissions = effective;
        }
        else { next.remove(index); }
        self.save_trust(&next)?;
        *guard = next;
        drop(guard);
        if let Some(session) = self.session.lock().unwrap().as_mut().filter(|s| s.fingerprint == fingerprint) {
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
                self.media.end();
            }
            // Removing grants takes effect now. New grants require a new stream.
            session.access.file_receive = session.files.allows(FileDirection::ToHost);
            session.access.file_send = session.files.allows(FileDirection::ToViewer);
        }
        if auxiliary_only.is_none() {
            self.pairing.disconnect_peer(fingerprint, if permissions.is_some() { b"access changed" } else { b"access revoked" });
        }
        self.pairing.notify();
        Ok(())
    }

    fn save_trust(&self, trust: &[PairedClient]) -> Result<()> {
        crate::storage::write_private(&self.config.data_dir.join("clients.json"), &serde_json::to_vec(trust)?)?;
        Ok(())
    }

    fn stop_locked(&self, owner: Option<u64>) {
        let session = {
            let mut s = self.session.lock().unwrap();
            if !s.as_ref().is_some_and(|s| owner.is_none_or(|owner| s.owner == owner)) { return; }
            self.epoch.store(0, Ordering::Release);
            s.take()
        };
        if let Some(s) = &session { s.files.close(); }
        self.media.end();
        self.audio.lock().unwrap().take();
        if let Some(s) = session {
            self.platform.stop(s.epoch);
            self.pairing.notify();
        }
    }

    fn handle_input(&self, owner: u64, event: InputEvent) {
        let epoch = self.session.lock().unwrap().as_ref().filter(|s| {
            s.owner == owner && s.access.control && self.device_permissions(&s.fingerprint).is_some_and(|p| p.control)
        }).map(|s| (s.epoch, s.scoped));
        let Some((epoch, scoped)) = epoch.filter(|_| !self.closed.load(Ordering::Acquire) && self.control_enabled.load(Ordering::Acquire)) else { return; };
        let Some(event) = event.for_epoch(scoped.then_some(epoch)) else { return };
        if matches!(event, InputEvent::Key { .. } | InputEvent::MouseAbs { .. } | InputEvent::MouseMove { .. }
            | InputEvent::MouseButton { .. } | InputEvent::Scroll { .. }) {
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
    fn is_trusted(&self, fp: &str) -> bool { self.trust.lock().unwrap().iter().any(|p| p.fingerprint == fp) }
    fn device_permissions(&self, fp: &str) -> Option<Permissions> {
        self.trust.lock().unwrap().iter().find(|c| c.fingerprint == fp).map(|c| c.permissions)
    }
    fn new_device_permissions(&self) -> Permissions { self.config.new_device_permissions }
    fn capabilities(&self) -> DesktopCapabilities {
        let mut extensions = if self.config.displays.is_empty() { vec![] } else { vec![streetlight_proto::control::DISPLAY_SELECTION] };
        extensions.push(SESSION_CHAT);
        if self.platform.clipboard_available() { extensions.push(TEXT_CLIPBOARD); }
        if self.config.files { extensions.push(transfer::FILE_TRANSFER); }
        DesktopCapabilities { codecs: self.codecs().to_vec(), mirror: true, virtual_display: false,
            keyboard_mouse: true, touch: false, gamepad: false, audio: self.config.audio, extensions }
    }
    fn remember(&self, client: PairedClient) -> Result<()> {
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

    fn apps(&self) -> Vec<AppInfo> { vec![AppInfo { id: "desktop".into(), name: "Desktop".into() }] }

    fn clipboard(&self, owner: u64, fingerprint: &str, request: ClipboardRequest) -> ClipboardReply {
        if !self.platform.clipboard_available() { return ClipboardReply::Unavailable; }
        {
            let running = self.session.lock().unwrap();
            if self.closed.load(Ordering::Acquire)
                || !running.as_ref().is_some_and(|s| s.owner == owner && s.epoch == request.epoch
                    && s.fingerprint == fingerprint && request.action.allowed(s.access))
                || !self.device_permissions(fingerprint).is_some_and(|p| request.action.allowed(p))
            { return ClipboardReply::Denied; }
        }
        if let ClipboardAction::Write(text) = &request.action && !valid_clipboard_text(text) {
            return ClipboardReply::InvalidText;
        }
        // Native adapters may dispatch to a UI thread and recheck the grant there
        // (`sl_host_clipboard_allowed`), so no lock is held across this call.
        match self.platform.clipboard(request.epoch, request.action) {
            ClipboardReply::Text(Some(text)) if !valid_clipboard_text(&text) => ClipboardReply::InvalidText,
            reply => reply,
        }
    }

    fn chat(&self, owner: u64, fingerprint: &str, guest_chat: bool, req: ChatRequest) -> ChatReply {
        if self.closed.load(Ordering::Acquire) { return ChatReply::Denied; }
        let mut running = self.session.lock().unwrap();
        let Some(session) = running.as_mut().filter(|s| s.owner == owner && s.epoch == req.epoch && s.fingerprint == fingerprint)
            else { return ChatReply::Denied; };
        let trust = self.trust.lock().unwrap();
        if !guest_chat && !trust.iter().any(|p| p.fingerprint == fingerprint && p.permissions.view && p.permissions.chat) {
            return ChatReply::Denied;
        }
        session.chat.exchange(ChatAuthor::Viewer, req.action)
    }

    fn active_access(&self, owner: u64) -> Option<Permissions> {
        self.session.lock().unwrap().as_ref().filter(|s| s.owner == owner).map(|s| s.access)
    }

    fn transfer(&self, owner: u64, fingerprint: &str, request: transfer::Request) -> transfer::Reply {
        let direction = request.action.direction();
        if !self.config.files || self.closed.load(Ordering::Acquire) || !self.device_permissions(fingerprint).is_some_and(|p| direction.allowed(p)) {
            return transfer::Reply::Failed(FileFailure::Denied);
        }
        let room = self.session.lock().unwrap().as_ref()
            .filter(|s| s.owner == owner && s.epoch == request.epoch && s.fingerprint == fingerprint)
            .map(|s| s.files.clone());
        room.map_or(transfer::Reply::Failed(FileFailure::Denied), |room| room.exchange(request.action))
    }

    fn start(&self, req: StreamRequest, owner: u64, client: String, fingerprint: &str, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        self.start_capture(req, None, owner, client, fingerprint, caps, access)
    }

    fn displays(&self) -> Result<streetlight_proto::control::DisplayList> {
        let displays = self.config.displays.clone();
        Ok(streetlight_proto::control::DisplayList { default_id: displays.first().map(|d| d.id.clone()),
            all: displays.len() > 1, displays, max_width: self.config.max_width, max_height: self.config.max_height })
    }

    fn start_display(&self, req: StreamRequest, target: streetlight_proto::control::DisplayTarget, owner: u64, client: String, fingerprint: &str, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        self.start_capture(req, Some(target), owner, client, fingerprint, caps, access)
    }

    fn stop(&self, owner: u64) { let _gate = self.lifecycle.lock().unwrap(); self.stop_locked(Some(owner)); }
    fn request_idr(&self, id: u64) {
        if self.session.lock().unwrap().as_ref().is_some_and(|s| s.owner == id) {
            self.media.record_idr_request();
            self.force_idr.store(true, Ordering::Release);
        }
    }
    fn set_bitrate(&self, id: u64, value: u32) {
        if let Some(s) = self.session.lock().unwrap().as_mut().filter(|s| s.owner == id) {
            self.bitrate.store(s.adaptive.set(value, Instant::now()), Ordering::Release);
        }
    }
    fn feedback(&self, id: u64, fb: Feedback) {
        if let Some(s) = self.session.lock().unwrap().as_mut().filter(|s| s.owner == id)
            && let Some(value) = s.adaptive.observe(fb, Instant::now()) {
            self.bitrate.store(value, Ordering::Release);
        }
    }
    fn spawn_platform_tasks(self: Arc<Self>, conn: quinn::Connection, owner: u64) {
        tokio::spawn(async move {
            // The stock viewer opens one reliable input stream per connection.
            if let Ok(mut input) = conn.accept_uni().await {
                while let Ok(Some(event)) = net::recv_msg(&mut input).await { self.handle_input(owner, event); }
            }
        });
    }
}

impl State {
    #[allow(clippy::too_many_arguments)]
    fn start_capture(&self, req: StreamRequest, target: Option<streetlight_proto::control::DisplayTarget>, owner: u64, client: String, fingerprint: &str, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        let _gate = self.lifecycle.lock().unwrap();
        ensure!(!self.closed.load(Ordering::Acquire), "sharing is stopped");
        ensure!(self.session.lock().unwrap().as_ref().is_none_or(|s| s.owner == owner), "host busy");
        ensure!(!req.display.virtual_display, "this host mirrors an existing display; turn off Virtual display or use --mirror");
        ensure!(req.app.as_deref().is_none_or(|id| id == "desktop"), "only Desktop is available");
        ensure!(req.color == ColorSpace::Sdr709, "this host supports BT.709 SDR only");
        let codec = control::negotiate_codec(req.codec, &caps.codecs, self.codecs())?;
        let cap_w = req.display.width.min(caps.max_width).min(self.config.max_width) & !1;
        let cap_h = req.display.height.min(caps.max_height).min(self.config.max_height) & !1;
        ensure!(cap_w >= 64 && cap_h >= 64, "bad display size");
        let list = self.displays()?;
        let selected = if list.displays.is_empty() && target.is_none() { Vec::new() }
            else { list.selection(target.as_ref()).context("selected display is not shared by the host")? };
        let (source_w, source_h) = if selected.is_empty() { (self.config.width, self.config.height) } else {
            let left = selected.iter().map(|d| i64::from(d.x)).min().unwrap();
            let top = selected.iter().map(|d| i64::from(d.y)).min().unwrap();
            let right = selected.iter().map(|d| i64::from(d.x) + i64::from(d.width)).max().unwrap();
            let bottom = selected.iter().map(|d| i64::from(d.y) + i64::from(d.height)).max().unwrap();
            ((right - left).clamp(1, u32::MAX as i64) as u32, (bottom - top).clamp(1, u32::MAX as i64) as u32)
        };
        let (width, height) = fit(source_w, source_h, cap_w, cap_h);
        ensure!(width >= 32 && height >= 32, "display does not fit the requested frame");
        let fps = req.display.fps.min(caps.max_fps).clamp(1, self.config.max_fps.max(1));
        let bitrate = req.bitrate_kbps.clamp(1_000, self.config.max_bitrate_kbps.max(1_000));
        let audio = if self.config.audio && access.audio && caps.audio_channels >= 2 {
            opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::LowDelay).ok().map(|mut encoder| {
                let _ = encoder.set_bitrate(opus::Bitrate::Bits(128_000));
                Pcm { encoder, pending: Vec::new(), next_us: 0 }
            })
        } else { None };
        let format = StreamFormat { width, height, fps, codec, audio: audio.is_some(), displays: selected.iter().map(|d| d.id.clone()).collect() };
        let audio_enabled = format.audio;
        self.stop_locked(Some(owner));
        let keys = SessionKeys::new(&req);
        let (key, token) = (keys.key, keys.token);
        let epoch = u64::from_le_bytes(token[..8].try_into().unwrap()).max(1);
        self.media.begin(keys);
        *self.audio.lock().unwrap() = audio;
        self.bitrate.store(bitrate, Ordering::Release);
        self.force_idr.store(true, Ordering::Release);
        self.video_frames.store(0, Ordering::Relaxed);
        self.audio_packets.store(0, Ordering::Relaxed);
        self.epoch.store(epoch, Ordering::Release);
        let started = self.platform.start(epoch, &format);
        let granted = Permissions::basic(true, access.control && self.control_enabled.load(Ordering::Acquire), audio_enabled)
            .with_clipboard(access, self.platform.clipboard_available()).with_chat(access, true).with_files(access, self.config.files);
        *self.session.lock().unwrap() = Some(Session { owner, epoch, scoped: target.is_some(), client, fingerprint: fingerprint.into(), format, access: granted, adaptive: Controller::new(bitrate, Instant::now()), chat: ChatRoom::new(granted.chat), files: Arc::new(SessionFiles::new(granted)) });
        if let Err(reason) = started {
            self.stop_locked(Some(owner));
            bail!("{reason}");
        }
        if self.closed.load(Ordering::Acquire) {
            self.stop_locked(Some(owner));
            bail!("sharing is stopped");
        }
        self.pairing.notify();
        Ok((StreamInfo { codec, color: ColorSpace::Sdr709, width, height, fps, media_port: self.media.port,
            key, token, cursor_metadata: false, audio_channels: if audio_enabled { 2 } else { 0 }, audio_sample_rate: 48_000 }, granted))
    }

    fn codecs(&self) -> &[Codec] {
        if !self.config.codecs.is_empty() { &self.config.codecs }
        else if self.config.hevc { &[Codec::H264, Codec::Hevc] } else { &[Codec::H264] }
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
        if config.files && !FILES_SUPPORTED {
            tracing::warn!("session file transfer is not available on this platform");
            config.files = false;
        }
        ensure!(config.width > 0 && config.height > 0 && !config.name.trim().is_empty(), "choose a display and host name");
        std::fs::create_dir_all(&config.data_dir)?;
        let identity = Identity::load_or_create(&config.data_dir, "host")?;
        let trust = match std::fs::read(config.data_dir.join("clients.json")) {
            Ok(data) => serde_json::from_slice(&data).context("invalid host trust store")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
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
        let state = Arc::new(State { config, platform, identity, trust: Mutex::new(trust), media,
            pairing: Pairing::new(watch::channel(0).0),
            session: Mutex::new(None), lifecycle: Mutex::new(()), audio: Mutex::new(None),
            closed: AtomicBool::new(false), control_enabled: AtomicBool::new(control), epoch: AtomicU64::new(0), bitrate: AtomicU32::new(0),
            force_idr: AtomicBool::new(false), video_frames: AtomicU64::new(0), audio_packets: AtomicU64::new(0),
        });
        runtime.spawn(control::serve(state.clone(), endpoint.clone()));
        Ok(Self { endpoint, state, runtime: Some(runtime), discovery })
    }

    /// Stops sharing: closes viewers and the listener and stops capture. Idempotent.
    pub fn halt(&self) {
        self.state.closed.store(true, Ordering::Release);
        self.endpoint.close(0u32.into(), b"sharing stopped on host");
        let _gate = self.state.lifecycle.lock().unwrap();
        self.state.stop_locked(None);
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
        let session = state.session.lock().unwrap();
        Status {
            port: self.port(),
            pending: state.pairing.pending(),
            client: session.as_ref().map(|s| s.client.clone()),
            format: session.as_ref().map(|s| s.format.clone()),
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

    /// Changes a trusted device's permissions, or with `None` revokes it. Narrowing chat or file
    /// grants applies at once; other changes end the device's connection.
    pub fn set_device_policy(&self, fingerprint: &str, permissions: Option<Permissions>) -> Result<()> {
        self.state.replace_device(fingerprint, permissions)
    }

    /// Ends the current viewer's connection without revoking its trust.
    pub fn disconnect_viewer(&self) {
        let fingerprint = self.state.session.lock().unwrap().as_ref().map(|s| s.fingerprint.clone());
        if let Some(fp) = fingerprint { self.state.pairing.disconnect_peer(&fp, b"host disconnected this viewer"); }
    }

    /// Turns keyboard and mouse control on or off for everyone. A change ends an affected session.
    pub fn enable_input(&self, enabled: bool) {
        let state = &self.state;
        let previous = state.control_enabled.swap(enabled, Ordering::AcqRel);
        if previous != enabled {
            let fp = state.session.lock().unwrap().as_ref().filter(|s| {
                s.access.control || enabled && state.device_permissions(&s.fingerprint).is_some_and(|p| p.control)
            }).map(|s| s.fingerprint.clone());
            if let Some(fp) = fp { state.pairing.disconnect_peer(&fp, b"access changed"); }
        }
    }

    /// The bitrate to encode at and whether a keyframe is due, or `None` if `epoch` has ended.
    pub fn video_controls(&self, epoch: u64) -> Option<VideoControls> {
        let state = &self.state;
        if state.epoch.load(Ordering::Acquire) != epoch || state.closed.load(Ordering::Acquire) { return None; }
        Some(VideoControls { bitrate_kbps: state.bitrate.load(Ordering::Acquire), keyframe: state.force_idr.swap(false, Ordering::AcqRel) })
    }

    /// Asks for a keyframe, for example after the encoder was reconfigured.
    pub fn force_keyframe(&self, epoch: u64) {
        if self.state.epoch.load(Ordering::Acquire) == epoch { self.state.force_idr.store(true, Ordering::Release); }
    }

    /// One encoded access unit (Annex B, or an AV1 temporal unit). `capture_us` is the low 32
    /// bits of `streetlight_proto::now_us()` when the frame was captured.
    pub fn video(&self, epoch: u64, data: Vec<u8>, keyframe: bool, capture_us: u32) {
        let state = &self.state;
        if state.closed.load(Ordering::Acquire) || state.epoch.load(Ordering::Acquire) != epoch || !(1..=4_000_000).contains(&data.len()) { return; }
        if state.media.send_if_epoch(epoch, MediaMsg::Video { data, keyframe, capture_us }) {
            state.video_frames.fetch_add(1, Ordering::Relaxed);
        } else { state.force_idr.store(true, Ordering::Release); }
    }

    /// Interleaved stereo 48 kHz samples, any whole number of frames up to 8192.
    pub fn pcm(&self, epoch: u64, samples: &[f32]) {
        let state = &self.state;
        let len = samples.len();
        if state.closed.load(Ordering::Acquire) || state.epoch.load(Ordering::Acquire) != epoch || !(2..=16384).contains(&len) || len % 2 != 0 { return; }
        let mut guard = state.audio.lock().unwrap();
        let Some(pcm) = guard.as_mut().filter(|_| state.epoch.load(Ordering::Acquire) == epoch) else { return; };
        if pcm.pending.is_empty() {
            pcm.next_us = (streetlight_proto::now_us() as u32).wrapping_sub((len as u64 / 2 * 1_000_000 / 48_000) as u32);
        }
        pcm.pending.extend_from_slice(samples);
        let frames = pcm.pending.len() / 480;
        let mut packet = [0; 2048];
        for frame in pcm.pending[..frames*480].chunks_exact(480) {
            if let Ok(count) = pcm.encoder.encode_float(frame, &mut packet)
                && state.media.send_if_epoch(epoch, MediaMsg::Audio { data: packet[..count].to_vec(), capture_us: pcm.next_us }) {
                state.audio_packets.fetch_add(1, Ordering::Relaxed);
            }
            pcm.next_us = pcm.next_us.wrapping_add(5_000);
        }
        pcm.pending.drain(..frames*480);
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
