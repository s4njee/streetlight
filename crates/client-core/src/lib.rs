//! Streetlight client transport, shared by every client (Linux/Pi natively, iPad via
//! the C ABI in `ffi`). Owns the QUIC control connection, pairing, the UDP media
//! receiver (decrypt + FEC + in-order reassembly + loss recovery), input and feedback.
//! Decoding and presentation are left to the platform.

mod impairment;
mod clock;
mod input_worker;
mod typing;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "windows", target_os = "ios"))]
mod file_exchange;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "windows", target_os = "ios"))]
pub use file_exchange::{FileJob, Interrupted, MOVING as FILE_MOVING, WAITING_FOR_HOST as FILE_WAITING_FOR_HOST,
    interrupted as file_interrupted};
pub mod audio;
pub mod latency;
pub mod discovery;
pub mod ffi;
pub mod store;
pub mod games;
pub mod touch;
pub mod network_test;
pub mod health;
pub mod versions;
pub mod support;
mod pacing;
pub use pacing::Pacing;

use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

/// How long an app must keep the host's pointer hidden before a viewer captures its own, so a
/// pointer that blinks out between two images doesn't lock it.
pub const POINTER_CAPTURE_DELAY: Duration = Duration::from_millis(100);
pub use typing::retype;
pub use clock::{ClockReport, MAX_ONE_WAY_ERROR_US};
pub use streetlight_proto::control::{
    AppDetails, AppInfo, ClientCaps, Codec, ColorSpace, DesktopCapabilities, DisplayInfo, DisplayList, DisplayRequest, DisplayTarget, GamepadState, InputEvent, MouseButton, PadKind, PadMotion, PenState, Permissions, StreamInfo, StreamRequest, TouchPhase, WakeTarget, AUTOMATIC_PACING, DISPLAY_SELECTION,
    pad_buttons,
};
pub use streetlight_proto::control::{ChatAction, ChatReply, ClipboardAction, ClipboardContent,
    RICH_CLIPBOARD, SESSION_CHAT, TEXT_CLIPBOARD};
use streetlight_proto::control::{ClipboardReply, ClipboardRequest, MAX_CLIPBOARD_MESSAGE,
    RICH_CLIPBOARD_TAG};
use streetlight_proto::control::{CHAT_TAG, ChatRequest, MAX_CHAT_PAGE, MAX_CHAT_REPLY, valid_chat_text};
use streetlight_proto::control::{self, ClientMsg, Feedback, HostMsg, MEDIA_PORT};
pub use streetlight_proto::control::{CurtainMode, PcLock, Players, RoomViewer, ViewerAsk, ViewerRoom};
pub use streetlight_proto::display_layout::{DisplayLayout, Tile, VirtualMonitor};
use streetlight_proto::crypto::MediaCipher;
use streetlight_proto::fec::{Assembled, Reassembler};
use streetlight_proto::media::{self, StreamKind};
pub use streetlight_proto::media::FrameOrigin;
pub use streetlight_proto::video_caps::VideoProfile;
pub use streetlight_proto::cursor::{GamepadLight, GamepadRumble};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::pair::{self, PairSide};
pub use streetlight_proto::transfer;
use tokio::sync::{mpsc, oneshot};

pub use streetlight_proto::control::CONTROL_PORT;
mod routes;
pub mod wake;
mod record;
mod microphone;
pub use record::RecordingStatus;

/// The most pixels across and down that H.264 hardware commonly encodes and decodes.
pub const H264_MAX_SIZE: (u32, u32) = (4096, 2304);

/// `req` for a stream of the viewer's own monitors (DESK-7), to send with
/// `DisplayTarget::Match(layout)`: the host makes a monitor for each of `layout`'s, in the same
/// places and sizes, and sends them as one frame of `layout.frame_size()`. The viewer shows each
/// monitor's `layout.tiles()` in a window of its own.
pub fn layout_request(mut req: StreamRequest, layout: &DisplayLayout) -> Result<StreamRequest> {
    let (width, height) = layout.frame_size().context("these monitors overlap, or are too many or too large to stream")?;
    if matches!(req.codec, Codec::H264 | Codec::H264444) {
        anyhow::ensure!(width <= H264_MAX_SIZE.0 && height <= H264_MAX_SIZE.1,
            "together these monitors are {width} × {height} pixels, more than H.264 takes; choose HEVC");
    }
    req.display.width = width;
    req.display.height = height;
    req.display.scale = f32::from(layout.scale_120().unwrap_or(120)) / 120.0;
    req.display.virtual_display = true;
    Ok(req)
}
pub use routes::{Probe, PROBE_CLOSE, probe, resolve};

/// One complete compressed video access unit (Annex B).
pub struct VideoFrame {
    pub data: Vec<u8>,
    pub frame_number: u32,
    pub keyframe: bool,
    /// Host capture time (low 32 bits of host monotonic µs).
    pub capture_us: u32,
    /// Local monotonic µs when the last needed packet arrived.
    pub received_us: u64,
    /// When to show it, in the same time, or 0 for as soon as it's decoded (GAME-8)
    pub show_us: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct VideoContext {
    pub origin: FrameOrigin,
    /// Media reassembly losses since the stream started.
    pub frames_lost: u64,
    /// How many times the decoder resumed at a keyframe after loss.
    pub keyframe_recoveries: u64,
}

/// Platform side of a stream. Called from the media thread.
impl MediaSink for Box<dyn MediaSink> {
    fn configure(&mut self, info: &StreamInfo) -> Result<()> { (**self).configure(info) }
    fn video(&mut self, frame: VideoFrame) { (**self).video(frame) }
    fn video_with_context(&mut self, frame: VideoFrame, context: VideoContext) { (**self).video_with_context(frame, context) }
    fn audio(&mut self, opus_packet: &[u8]) { (**self).audio(opus_packet) }
    fn audio_lost(&mut self) { (**self).audio_lost() }
}

/// The platform's sink inside the media thread, with the frames and sound also saved while
/// recording (DESK-15).
struct RecordingSink {
    inner: Box<dyn MediaSink>,
    shared: Arc<Shared>,
    info: StreamInfo,
}

impl MediaSink for RecordingSink {
    fn video(&mut self, frame: VideoFrame) { self.video_with_context(frame, VideoContext::default()) }
    fn video_with_context(&mut self, frame: VideoFrame, context: VideoContext) {
        if let Some(recording) = self.shared.recording.lock().unwrap().as_mut() {
            recording.video(&self.info, &frame, &context);
        }
        self.inner.video_with_context(frame, context)
    }
    fn audio(&mut self, opus_packet: &[u8]) {
        if let Some(recording) = self.shared.recording.lock().unwrap().as_mut() { recording.audio(opus_packet, now_us()); }
        self.inner.audio(opus_packet)
    }
    fn audio_lost(&mut self) {
        if let Some(recording) = self.shared.recording.lock().unwrap().as_mut() { recording.audio_lost(); }
        self.inner.audio_lost()
    }
}

pub trait MediaSink: Send + 'static {
    /// Before the first frame, and again when the stream goes on at a new size
    /// ([`Client::resize_display`]).
    fn configure(&mut self, _info: &StreamInfo) -> Result<()> { Ok(()) }
    fn video(&mut self, frame: VideoFrame);
    /// Sinks can opt in to diagnostics alongside the compressed frame.
    fn video_with_context(&mut self, frame: VideoFrame, _context: VideoContext) { self.video(frame); }
    fn audio(&mut self, opus_packet: &[u8]);
    /// One missing 5 ms Opus packet. Platforms with PLC should conceal it; the
    /// default leaves a short gap without blocking later audio (including C ABI clients).
    fn audio_lost(&mut self) {}
}

/// How a pairing attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairOutcome {
    Paired,
    /// The host declined before comparing PINs.
    Refused,
    /// The host answered, but its PIN did not match ours (or its proof failed).
    WrongPin,
}

/// A host presented a certificate other than the one pinned for it. The message is the one clients
/// already match on ("identity changed").
#[derive(Debug, Clone)]
pub struct IdentityChanged {
    /// The fingerprint pinned for this host or address, when one is known.
    pub expected: Option<String>,
    /// The fingerprint the host presented.
    pub actual: String,
}

impl std::fmt::Display for IdentityChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("host identity changed; verify the host before forgetting the saved identity")
    }
}

impl std::error::Error for IdentityChanged {}

#[derive(Debug, Clone)]
pub struct Welcome {
    pub host_name: String,
    /// Both sides trust each other (host knows our cert, we pinned the host's).
    pub paired: bool,
    pub host_version: String,
    pub host_fingerprint: String,
    pub capabilities: Option<DesktopCapabilities>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Stats {
    /// Complete video frames, including dependent frames skipped during recovery.
    pub frames: u64,
    pub last_frame: u32,
    pub frames_decoded: u64,
    pub decode_errors: u64,
    pub frames_presented: u64,
    pub cursor_positions: u64,
    pub cursor_bitmaps: u64,
    pub audio_underruns: u64,
    pub audio_output_errors: u64,
    pub frames_lost: u64,
    pub frames_recovered: u64,
    pub idr_requests: u64,
    pub keyframes: u64,
    pub audio_packets_lost: u64,
    pub test_packets_dropped: u64,
    /// Frames actually passed to the platform decoder/dump after keyframe gating.
    pub video_frames_delivered: u64,
    pub awaiting_keyframe: bool,
    /// Largest time between deliveries, including any ongoing stall (excludes startup).
    pub max_video_gap_ms: f32,
    /// Largest Lost-event to next keyframe time, including any outstanding loss.
    pub max_recovery_ms: f32,
    pub packets: u64,
    pub bad_packets: u64,
    /// Frames received per second, repeats of an unchanged picture included.
    pub fps: f32,
    /// New pictures per second: frames the host captured, without the repeats it sends to keep
    /// the stream alive. What the viewer actually sees move; at most `fps`. Hosts that don't
    /// mark their frames count every frame as new.
    pub capture_fps: f32,
    pub mbps: f32,
    /// Host capture → client frame-complete, using the clock offset from pings.
    pub network_latency_ms: f32,
    pub decode_ms: f32,
    pub queue_to_present_ms: f32,
    /// How unevenly frames show: the average difference between a frame's time on screen and the
    /// time between captures (GAME-8). 0 where the viewer can't tell when a frame showed.
    pub frame_jitter_ms: f32,
    /// Legacy platform timing (retained for C ABI compatibility).
    pub present_ms: f32,
    pub rtt_ms: f32,
    /// The numbers and the problem for the person (UX-3)
    pub health: health::Health,
}

enum Cmd {
    Pair { pin: String, invited: bool, client_name: String, reply: oneshot::Sender<Result<PairOutcome>> },
    ListApps { reply: oneshot::Sender<Result<Vec<AppInfo>>> },
    ListAppDetails { reply: oneshot::Sender<Result<Vec<AppDetails>>> },
    AppArtwork { id: String, reply: oneshot::Sender<Result<Option<Vec<u8>>>> },
    AppSession { quit: Option<String>, reply: oneshot::Sender<Result<Option<control::AppSession>>> },
    ListWakeTargets { reply: oneshot::Sender<Result<Vec<WakeTarget>>> },
    ListRoutes { reply: oneshot::Sender<Result<Vec<control::HostRoute>>> },
    TestNetwork { run: u32, kbps: u32, reply: oneshot::Sender<Result<(u32, u32)>> },
    RelayWake { targets: Vec<WakeTarget>, reply: oneshot::Sender<Result<control::WakeRelayReply>> },
    ListDisplays { reply: oneshot::Sender<Result<DisplayList>> },
    VideoCapabilities { decoder: Vec<VideoProfile>, reply: oneshot::Sender<Result<Vec<VideoProfile>>> },
    Start { req: StreamRequest, target: Option<DisplayTarget>, curtain: Option<control::CurtainMode>, reply: oneshot::Sender<Result<StreamInfo>> },
    /// `ClientMsg::ResizePlayVideo` or `ResizeDisplay`, answered with the stream as it goes on.
    Resize { msg: ClientMsg, reply: oneshot::Sender<Result<StreamInfo>> },
    StartInputOnly { reply: oneshot::Sender<Result<u64>> },
    /// `ClientMsg::Recording`: tell the host (DESK-15)
    Recording(bool),
    FollowLock,
    /// `ClientMsg::Watch`, answered once the viewer in control does (DESK-6).
    Watch { request: StreamRequest, full_chroma: bool, reply: oneshot::Sender<Result<StreamInfo>> },
    /// A message the host answers with the room (DESK-6).
    Room { msg: ClientMsg, reply: oneshot::Sender<Result<ViewerRoom>> },
    /// A message the host answers with who plays (GAME-13).
    Players { msg: ClientMsg, reply: oneshot::Sender<Result<Players>> },
    /// This viewer's microphone on or off (GAME-10)
    Microphone { on: bool, reply: oneshot::Sender<Result<()>> },
    Stop { reply: std::sync::mpsc::Sender<Result<()>> },
    RequestIdr,
    SetBitrate(u32),
    VideoQuality { epoch: u64, kbps: u32, fps: u32, play: bool },
}

/// A media worker can request recovery without owning a Client that would
/// otherwise have to join that same worker during teardown.
#[derive(Clone)]
pub struct KeyframeRequester(mpsc::UnboundedSender<Cmd>);

impl KeyframeRequester {
    pub fn request(&self) { let _ = self.0.send(Cmd::RequestIdr); }
}

#[derive(Debug, Clone, Copy, Default)]
struct TestCount { run: u32, datagrams: u32, first: Option<Instant>, last: Option<Instant> }

struct Shared {
    permissions: Mutex<Option<Permissions>>,
    streaming: AtomicBool,
    input_only: AtomicBool,
    local_input: AtomicBool,
    input_generation: AtomicU64,
    scoped_input: AtomicBool,
    cursor: Mutex<streetlight_proto::cursor::Snapshot>,
    cursor_epoch: AtomicU64,
    rumble: Mutex<[Option<RumbleSlot>; 4]>,
    /// Each controller's light bar from the host, and whether the viewer has yet to show it
    lights: Mutex<[Option<(GamepadLight, bool)>; 4]>,
    /// Since when an app on the host has kept the pointer hidden over the stream
    pointer_hidden_since: Mutex<Option<Instant>>,
    /// A pointer image that came before its stream's start reply, kept until that reply
    early_bitmap: Mutex<Option<Arc<streetlight_proto::cursor::Bitmap>>>,
    latency: Mutex<latency::Window>,
    stats: Mutex<Stats>,
    health: Mutex<health::Tracker>,
    /// The host's version and this viewer's, for the overlay
    versions: String,
    clock: Mutex<clock::Clock>,
    rtt_us: AtomicU32,
    play_delay: Mutex<Option<(u64, Duration)>>,
    decode_us: AtomicU32,
    smooth: AtomicBool,
    judder: Mutex<pacing::Judder>,
    present_us: AtomicU32,
    stopped: Mutex<Option<String>>,
    host_stopped: AtomicBool,
    /// Sealed probes sent on this connection. The host refuses one that doesn't count up.
    probes: AtomicU32,
    /// The viewers of the stream, as the host last told it (DESK-6)
    room: Mutex<Option<ViewerRoom>>,
    /// Who plays besides the viewer in control, once following (GAME-13)
    players: Mutex<Option<Players>>,
    /// The host takes this viewer's microphone (GAME-10)
    microphone: AtomicBool,
    microphone_sender: Mutex<Option<microphone::Sender>>,
    /// The PC's lock, as the host last told it (DESK-13)
    lock: Mutex<control::PcLock>,
    /// Saving the stream as it arrives (DESK-15)
    recording: Mutex<Option<record::Recording>>,
    /// The size of the stream being received; it changes when a watched stream goes on at another
    size: Mutex<(u32, u32)>,
    /// What has arrived of the network test that is running (REACH-4)
    network_test: Mutex<Option<TestCount>>,
}

struct RumbleSlot {
    message: GamepadRumble,
    received: Instant,
    pending: bool,
}

impl Shared {
    fn active_session(&self) -> bool {
        self.streaming.load(Ordering::Acquire) || self.input_only.load(Ordering::Acquire)
    }

    /// Whether the host takes such an event from this viewer: all kinds when in control, only a
    /// controller's when it watches and plays.
    fn may_send(&self, event: &InputEvent) -> bool {
        self.active_session() && (self.permissions.lock().unwrap().is_none_or(|p| p.view && p.control)
            || (event.is_gamepad() && self.players.lock().unwrap().as_ref().is_some_and(|p| p.you)))
    }
}

pub struct Client {
    rt: tokio::runtime::Runtime,
    conn: quinn::Connection,
    endpoint: quinn::Endpoint,
    cmd: mpsc::UnboundedSender<Cmd>,
    input: mpsc::UnboundedSender<input_worker::Command>,
    shared: Arc<Shared>,
    host_addr: SocketAddr,
    forwarded_media: Option<SocketAddr>,
    saved_address: String,
    our_fp: [u8; 32],
    host_name: String,
    client_name: String,
    capabilities: Option<DesktopCapabilities>,
    data_dir: PathBuf,
    media: Arc<Mutex<Option<MediaReceiver>>>,
    privacy: Mutex<Option<control::CurtainMode>>,
    host_fingerprint: String,
    /// The app of the latest stream, and how controllers reach it (GAME-12)
    game: Mutex<(Option<String>, games::PadLayout)>,
}

/// A privacy screen as the C and Android calls give it: 0 off, 1 the host's monitors go dark, and
/// anything else blocks its keyboard and mouse too.
pub fn privacy_mode(mode: u8) -> Option<control::CurtainMode> {
    (mode != 0).then_some(control::CurtainMode { local_input: mode == 1 })
}

/// What the control task needs to restart a watcher's media when the stream it watches goes on
/// under new keys (DESK-6).
#[derive(Clone)]
struct Follow {
    media: Arc<Mutex<Option<MediaReceiver>>>,
    /// Weak, so the control task ends when the Client goes
    cmd: mpsc::WeakUnboundedSender<Cmd>,
    shared: Arc<Shared>,
    host: SocketAddr,
    forwarded: Option<SocketAddr>,
    sealed: bool,
}

impl Follow {
    /// Goes on with the stream the host pushed, with the same sink. Its `configure` is called
    /// again, on a worker thread.
    fn restart(&self, info: StreamInfo) {
        let Some(cmd) = self.cmd.upgrade() else { return };
        let mut media = self.media.lock().unwrap();
        let Some(sink) = media.take().and_then(MediaReceiver::finish) else { return };
        self.shared.streaming.store(false, Ordering::Release);
        self.shared.scoped_input.store(true, Ordering::Release);
        match begin_media(self.host, self.forwarded, self.sealed, &info, sink, cmd, self.shared.clone()) {
            Ok(receiver) => {
                *media = Some(receiver);
                self.shared.streaming.store(true, Ordering::Release);
                tracing::info!("the stream goes on at {}x{}", info.width, info.height);
            }
            Err(error) => *self.shared.stopped.lock().unwrap() = Some(format!("{error:#}")),
        }
    }
}

/// Configures the sink for a stream and starts receiving it.
fn begin_media(host: SocketAddr, forwarded: Option<SocketAddr>, sealed: bool, info: &StreamInfo, mut sink: Box<dyn MediaSink>, cmd: mpsc::UnboundedSender<Cmd>, shared: Arc<Shared>) -> Result<MediaReceiver> {
    let mut address = host;
    address.set_port(if info.media_port != 0 { info.media_port } else { MEDIA_PORT });
    let address = forwarded.unwrap_or(address);
    let epoch = u64::from_le_bytes(info.token[..8].try_into().unwrap()).max(1);
    *shared.cursor.lock().unwrap() = Default::default();
    shared.cursor_epoch.store(epoch, Ordering::Relaxed);
    shared.adopt_early_bitmap(epoch);
    sink.configure(info)?;
    // A recording goes on into a new file when the stream changes.
    if let Some(recording) = shared.recording.lock().unwrap().as_mut() { recording.configure(info); }
    *shared.size.lock().unwrap() = (info.width, info.height);
    MediaReceiver::start(address, info, sealed, sink, cmd, shared)
}

pub struct ConnectOptions {
    pub host: String,
    pub client_name: String,
    /// Where the client certificate and known hosts live.
    pub data_dir: PathBuf,
    pub caps: ClientCaps,
}

/// Monotonic µs (same clock domain as the host on Linux; only differences matter here).
pub fn now_us() -> u64 {
    streetlight_proto::now_us()
}

pub fn random_pin() -> String {
    pair::random_pin()
}

impl Client {
    pub fn connect(opts: ConnectOptions) -> Result<(Self, Welcome)> {
        Self::connect_pinned(opts, None)
    }

    pub fn connect_pinned(opts: ConnectOptions, expected: Option<&str>) -> Result<(Self, Welcome)> {
        Self::connect_inner(opts, expected, None)
    }

    /// Pairs by a host's invitation, saves the host, and returns the address and fingerprint to connect
    /// to it with from now on (TRUST-2). Blocks until it is done.
    pub fn accept_invitation(link: &str, client_name: &str, data_dir: PathBuf) -> Result<(String, String)> {
        anyhow::ensure!(streetlight_proto::invite::is_link(link), "this isn't a Streetlight pairing link");
        let caps = ClientCaps { codecs: vec![Codec::H264], hdr: false, max_width: 1920, max_height: 1080, max_fps: 60, cursor_metadata: false, audio_channels: 2 };
        let (client, welcome) = Self::connect(ConnectOptions { host: link.to_owned(), client_name: client_name.to_owned(), data_dir, caps })?;
        let address = client.host_addr.to_string();
        client.disconnect();
        Ok((address, welcome.host_fingerprint))
    }

    /// Connect via a local transport carrying the control and media UDP sockets.
    /// `opts.host` remains the logical host address for the pairing store.
    pub fn connect_forwarded(
        opts: ConnectOptions,
        expected: Option<&str>,
        control: SocketAddr,
        media: SocketAddr,
    ) -> Result<(Self, Welcome)> {
        anyhow::ensure!(control.ip().is_loopback() && media.ip().is_loopback(), "forwarded sockets must be local");
        Self::connect_inner(opts, expected, Some((control, media)))
    }

    fn connect_inner(
        mut opts: ConnectOptions,
        expected: Option<&str>,
        forwarded: Option<(SocketAddr, SocketAddr)>,
    ) -> Result<(Self, Welcome)> {
        support::start();
        // A host's invitation, from its QR code, in place of an address (TRUST-2)
        let invitation = if streetlight_proto::invite::is_link(&opts.host) {
            let invitation = streetlight_proto::invite::Invitation::parse(&opts.host).context("this pairing link isn't complete")?;
            anyhow::ensure!(expected.is_none_or(|fp| fp == invitation.fingerprint), "this pairing link is for another computer");
            opts.host = invitation.addresses[0].clone();
            Some(invitation)
        } else { None };
        let expected = invitation.as_ref().map(|i| i.fingerprint.as_str()).or(expected);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("sl-net").build()?;
        let identity = Identity::load_or_create(&opts.data_dir, "client")?;
        let our_fp = identity.fingerprint();
        let addresses = match forwarded {
            Some((control, _)) => vec![control],
            None => match &invitation {
                Some(invitation) => invitation.addresses.iter().filter_map(|a| routes::resolve_candidates(a).ok()).flatten().collect(),
                None => routes::resolve_candidates(&opts.host).unwrap_or_default(),
            },
        };
        let mut known = store::KnownHosts::load(&opts.data_dir);
        // A saved host is tried at every address it is known by, wherever this device is now.
        let saved = known.hosts.iter().find(|h| match expected {
            Some(fp) => h.fingerprint == fp,
            None => h.preferred_addr.as_deref() == Some(opts.host.as_str()) || addresses.iter().any(|a| h.last_addr == a.to_string()),
        }).filter(|_| forwarded.is_none());
        let others = saved.map(|host| routes::known_routes(host, &addresses)).unwrap_or_default();
        if addresses.is_empty() && others.is_empty() { routes::resolve_candidates(&opts.host)?; }
        let wanted = saved.map(|host| host.fingerprint.clone()).or_else(|| invitation.as_ref().map(|i| i.fingerprint.clone()));
        let (endpoint, conn, host_addr, tx, rx, welcome_host, host_fp, host_fp_hex, pinned, host_cert) = rt.block_on(async {
            let (ep, conn, host_addr) = routes::connect_transport(addresses, others, wanted.as_deref(), net::desktop_client_config(&identity)?).await?;
            let resolved = host_addr.to_string();
            let pin_address = if forwarded.is_some() { &opts.host } else { &resolved };
            let host_cert = net::peer_certificate(&conn).context("host sent no certificate")?;
            let host_fp = pair::fingerprint(&host_cert);
            let host_fp_hex = pair::fingerprint_hex(&host_fp);
            let pinned = known.get(&host_fp_hex).is_some();
            let same_address = || known.hosts.iter().find(|h| {
                &h.last_addr == pin_address
                    || h.preferred_addr.as_deref() == Some(opts.host.as_str())
            });
            let mismatch = match expected {
                Some(fp) if fp != host_fp_hex => Some(Some(fp.to_string())),
                None if !pinned => same_address().map(|h| Some(h.fingerprint.clone())),
                _ => None,
            };
            if let Some(expected) = mismatch {
                conn.close(0u32.into(), b"host identity mismatch");
                return Err(IdentityChanged { expected, actual: host_fp_hex }.into());
            }
            let (mut tx, mut rx) = conn.open_bi().await?;
            net::send_msg(&mut tx, &ClientMsg::Hello { name: opts.client_name.clone(), caps: opts.caps.clone() }).await?;
            let Some(HostMsg::Welcome { host_name, paired, host_version }) = tokio::time::timeout(Duration::from_secs(5), net::recv_msg(&mut rx)).await.context("host did not finish the handshake")?? else { bail!("unexpected reply") };
            let caps = if net::is_desktop(&conn) {
                let Some(HostMsg::DesktopCapabilities(caps)) = tokio::time::timeout(Duration::from_secs(5), net::recv_msg(&mut rx)).await.context("host capabilities timed out")?? else { bail!("host did not send desktop capabilities") };
                Some(caps)
            } else { None };
            anyhow::Ok((ep, conn, host_addr, tx, rx, (host_name, paired, caps, host_version), host_fp, host_fp_hex, pinned, host_cert))
        })?;
        let mut welcome = Welcome { host_name: welcome_host.0.clone(), paired: welcome_host.1 && pinned, host_version: welcome_host.3, host_fingerprint: host_fp_hex, capabilities: welcome_host.2 };
        let saved_address = if forwarded.is_some() {
            known.get(&welcome.host_fingerprint).map_or_else(|| opts.host.clone(), |host| host.last_addr.clone())
        } else {
            host_addr.to_string()
        };
        if welcome.paired {
            known.insert_with_certificate(host_cert.to_vec(), welcome.host_name.clone(), saved_address.clone());
            known.save(&opts.data_dir)?;
        }

        let shared = Arc::new(Shared {
            versions: versions::line(&welcome.host_version),
            permissions: Mutex::new(None),
            streaming: AtomicBool::new(false),
            input_only: AtomicBool::new(false),
            local_input: AtomicBool::new(true),
            input_generation: AtomicU64::new(0),
            scoped_input: AtomicBool::new(false),
            cursor: Mutex::new(Default::default()),
            cursor_epoch: AtomicU64::new(0),
            rumble: Mutex::new(Default::default()),
            lights: Mutex::new(Default::default()),
            pointer_hidden_since: Mutex::new(None),
            early_bitmap: Mutex::new(None),
            latency: Mutex::new(latency::Window::default()),
            stats: Mutex::new(Stats::default()),
            health: Mutex::default(),
            clock: Mutex::new(clock::Clock::default()),
            rtt_us: AtomicU32::new(0),
            play_delay: Mutex::new(None),
            decode_us: AtomicU32::new(0),
            smooth: AtomicBool::new(false),
            judder: Default::default(),
            present_us: AtomicU32::new(0),
            stopped: Mutex::new(None),
            host_stopped: AtomicBool::new(false),
            probes: AtomicU32::new(0),
            room: Mutex::new(None),
            players: Mutex::new(None),
            microphone: AtomicBool::new(false),
            microphone_sender: Mutex::new(None),
            lock: Mutex::default(),
            size: Mutex::new((0, 0)),
            recording: Mutex::new(None),
            network_test: Mutex::new(None),
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let media = Arc::new(Mutex::new(None));
        let forwarded_media = forwarded.map(|(_, media)| media);
        let follow = Follow {
            media: media.clone(), cmd: cmd_tx.downgrade(), shared: shared.clone(),
            host: host_addr, forwarded: forwarded_media,
            sealed: welcome.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::SEALED_PROBE)),
        };
        rt.spawn(control_task(tx, rx, cmd_rx, shared.clone(), host_fp, our_fp, follow));
        rt.spawn(input_worker::run(conn.clone(), in_rx, shared.clone()));
        rt.spawn(feedback_task(conn.clone(), shared.clone()));
        rt.spawn(cursor_positions(conn.clone(),shared.clone()));
        rt.spawn(cursor_bitmaps(conn.clone(),shared.clone()));
        let client = Self {
            rt,
            conn,
            endpoint,
            cmd: cmd_tx,
            input: in_tx,
            shared,
            host_addr,
            forwarded_media,
            saved_address,
            our_fp,
            host_name: welcome.host_name.clone(),
            client_name: opts.client_name,
            capabilities: welcome.capabilities.clone(),
            data_dir: opts.data_dir,
            media,
            privacy: Mutex::new(None),
            host_fingerprint: welcome.host_fingerprint.clone(),
            game: Mutex::new((None, games::PadLayout::Standard)),
        };
        let _ = client.our_fp;
        if welcome.paired { client.remember_how_to_reach(); }
        else if let Some(invitation) = invitation {
            anyhow::ensure!(client.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::INVITATIONS)),
                "the host is too old to pair by a link. Update Streetlight on it, or pair with a PIN");
            anyhow::ensure!(client.pair_with(&invitation.secret, true)? == PairOutcome::Paired, "the host didn't accept this pairing link. Show a new one on it");
            welcome.paired = true;
        }
        Ok((client, welcome))
    }

    fn call<T>(&self, f: impl FnOnce(oneshot::Sender<Result<T>>) -> Cmd) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.cmd.send(f(tx)).ok().context("connection closed")?;
        rx.blocking_recv().context("connection closed")?
    }

    /// Show `pin` to the user, then call this; blocks until the host user types it (≤5 min).
    pub fn pair(&self, pin: &str) -> Result<bool> {
        Ok(self.pair_outcome(pin)? == PairOutcome::Paired)
    }

    /// Like [`pair`](Self::pair), saying whether a failure was a refusal or a wrong PIN.
    pub fn pair_outcome(&self, pin: &str) -> Result<PairOutcome> { self.pair_with(pin, false) }

    fn pair_with(&self, pin: &str, invited: bool) -> Result<PairOutcome> {
        let outcome = self.call(|reply| Cmd::Pair { pin: pin.to_string(), invited, client_name: self.client_name.clone(), reply })?;
        if outcome == PairOutcome::Paired {
            let mut k = store::KnownHosts::load(&self.data_dir);
            let certificate = net::peer_certificate(&self.conn).context("host sent no certificate")?;
            k.insert_with_certificate(certificate.to_vec(), self.host_name.clone(), self.saved_address.clone());
            k.save(&self.data_dir)?;
            self.remember_how_to_reach();
        }
        Ok(outcome)
    }

    /// Keeps the addresses that reach this host (REACH-2), and those that wake it (REACH-1), for
    /// when this device or the host is elsewhere, or asleep.
    fn remember_how_to_reach(&self) {
        // A guest isn't told, and an older host doesn't know.
        let targets = self.wake_targets().ok().flatten().unwrap_or_default();
        let routes = self.routes().unwrap_or_default();
        let mut known = store::KnownHosts::load(&self.data_dir);
        let changed = known.set_wake_targets(&self.host_fingerprint, targets) | known.set_routes(&self.host_fingerprint, routes);
        if changed && let Err(error) = known.save(&self.data_dir) {
            tracing::warn!("could not save how to reach the host: {error}");
        }
    }

    pub fn apps(&self) -> Result<Vec<AppInfo>> {
        self.call(|reply| Cmd::ListApps { reply })
    }

    pub fn app_details(&self) -> Result<Vec<AppDetails>> {
        if self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::APP_DETAILS)) {
            self.call(|reply| Cmd::ListAppDetails { reply })
        } else {
            Ok(self.apps()?.into_iter().map(AppDetails::from).collect())
        }
    }

    /// Whether the host sends pictures for its apps.
    pub fn supports_app_artwork(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::APP_ARTWORK))
    }

    /// The JPEG or PNG for an app from the app list, from the host itself. None when the host
    /// has no picture for it or doesn't send pictures.
    pub fn app_artwork(&self, id: &str) -> Result<Option<Vec<u8>>> {
        if !self.supports_app_artwork() { return Ok(None); }
        self.call(|reply| Cmd::AppArtwork { id: id.to_owned(), reply })
    }

    /// Whether the host keeps games running after their stream stops and reports them.
    pub fn supports_app_sessions(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::APP_SESSION))
    }

    /// The game the host is running for viewers: live on a stream, or kept to be resumed by
    /// starting the same app. None from hosts that don't keep games.
    pub fn app_session(&self) -> Result<Option<control::AppSession>> {
        if !self.supports_app_sessions() { return Ok(None); }
        self.call(|reply| Cmd::AppSession { quit: None, reply })
    }

    /// Quits that game. Stop this viewer's own stream of it first: quitting a live game ends
    /// its viewer's connection. Returns the game session as it is afterwards.
    pub fn quit_app(&self, id: &str) -> Result<Option<control::AppSession>> {
        anyhow::ensure!(self.supports_app_sessions(), "this host does not keep games running");
        self.call(|reply| Cmd::AppSession { quit: Some(id.to_owned()), reply })
    }

    pub fn wake_targets(&self) -> Result<Option<Vec<WakeTarget>>> {
        if self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::WAKE_TARGETS)) {
            self.call(|reply| Cmd::ListWakeTargets { reply }).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Every address the host says it can be reached at (REACH-2); none from an older host.
    pub fn routes(&self) -> Result<Vec<control::HostRoute>> {
        if self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::ROUTES)) {
            self.call(|reply| Cmd::ListRoutes { reply })
        } else {
            Ok(Vec::new())
        }
    }

    pub fn host_addr(&self) -> SocketAddr { self.host_addr }

    pub fn supports_network_test(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::NETWORK_TEST))
    }

    /// The shortest round trip seen over `time`.
    pub(crate) fn quietest_rtt(&self, time: Duration) -> Duration {
        let (start, mut best) = (Instant::now(), self.conn.rtt());
        while start.elapsed() < time {
            thread::sleep(Duration::from_millis(20));
            best = best.min(self.conn.rtt());
        }
        best
    }

    /// Has the host send test traffic at one rate, and counts what arrives (REACH-4).
    pub(crate) fn network_test_run(&self, run: u32, kbps: u32) -> Result<network_test::Run> {
        let count = || self.shared.network_test.lock().unwrap().unwrap_or_default();
        *self.shared.network_test.lock().unwrap() = Some(TestCount { run, ..Default::default() });
        let (sent, size) = self.call(|reply| Cmd::TestNetwork { run, kbps, reply })?;
        // The last of it may still be on its way.
        let mut rtt = self.conn.rtt();
        let deadline = Instant::now() + Duration::from_millis(300).max(rtt * 2);
        while Instant::now() < deadline && count().datagrams < sent {
            thread::sleep(Duration::from_millis(10));
            rtt = rtt.max(self.conn.rtt());
        }
        let count = count();
        *self.shared.network_test.lock().unwrap() = None;
        let time = count.first.zip(count.last).map_or(0.0, |(first, last)| (last - first).as_secs_f32())
            .max(control::NETWORK_TEST_TIME.as_secs_f32());
        Ok(network_test::Run { kbps, received_kbps: (count.datagrams as f32 * size as f32 * 8.0 / 1000.0 / time) as u32,
            loss_percent: sent.saturating_sub(count.datagrams) as f32 * 100.0 / sent.max(1) as f32, rtt_ms: rtt.as_secs_f32() * 1000.0 })
    }

    pub fn relay_wake(&self, targets: Vec<WakeTarget>) -> Result<Option<control::WakeRelayReply>> {
        if self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::WAKE_RELAY)) {
            self.call(|reply| Cmd::RelayWake { targets, reply }).map(Some)
        } else {
            Ok(None)
        }
    }

    pub fn displays(&self) -> Result<DisplayList> {
        anyhow::ensure!(self.supports_displays(), "host does not support display selection");
        self.call(|reply| Cmd::ListDisplays { reply })
    }

    pub fn video_capabilities(&self, decoder: Vec<VideoProfile>) -> Result<Vec<VideoProfile>> {
        anyhow::ensure!(self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::VIDEO_CAPABILITIES)),
            "host does not report hardware codec profiles");
        self.call(|reply| Cmd::VideoCapabilities { decoder, reply })
    }

    pub fn supports_displays(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&DISPLAY_SELECTION))
    }

    pub fn supports_display_layout(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|c| c.virtual_display && c.extensions.contains(&control::MATCH_DISPLAY_LAYOUT))
    }

    /// The host can present a controller as a DualSense: send `InputEvent::PadState` and the
    /// other pad events, and show what `take_gamepad_lights` returns.
    pub fn presents_dualsense(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.gamepad && caps.extensions.contains(&control::PAD_DUALSENSE))
    }

    pub fn supports_gamepad_grants(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.gamepad && caps.extensions.contains(&control::GAMEPAD_GRANT))
    }

    /// Perform an explicit action on its own QUIC stream. The application
    /// never polls for changes or touches its OS clipboard in this layer.
    pub fn clipboard(&self, action: ClipboardAction) -> Result<Option<String>> {
        self.clipboard_at(self.shared.cursor_epoch.load(Ordering::Acquire), action)
    }

    pub fn clipboard_at(&self, epoch: u64, action: ClipboardAction) -> Result<Option<String>> {
        anyhow::ensure!(!action.is_rich(), "use clipboard_content_at for rich clipboard");
        match self.exchange_clipboard(epoch, action)? {
            ClipboardReply::Text(text) => Ok(text),
            ClipboardReply::Written => Ok(None),
            _ => bail!("unexpected clipboard reply"),
        }
    }

    pub fn supports_rich_clipboard(&self) -> bool {
        self.supports_text_clipboard() && self.capabilities.as_ref()
            .is_some_and(|caps| caps.extensions.contains(&RICH_CLIPBOARD))
    }

    pub fn supports_chat(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&SESSION_CHAT))
    }

    /// The live stream's epoch. Snapshot it when a stream starts, so clipboard, chat and file
    /// requests can't reach a different desktop session started later on the same connection.
    pub fn session_epoch(&self) -> u64 {
        self.shared.cursor_epoch.load(Ordering::Acquire)
    }

    pub fn supports_text_clipboard(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&TEXT_CLIPBOARD))
    }

    pub fn clipboard_content_at(&self, epoch: u64, action: ClipboardAction) -> Result<ClipboardReply> {
        anyhow::ensure!(action.is_rich(), "use clipboard_at for plain text clipboard");
        self.exchange_clipboard(epoch, action)
    }

    /// What the host's clipboard holds: formatted text with its plain text, a PNG picture or
    /// plain text. None when it's empty or holds something else.
    pub fn clipboard_read_rich(&self, epoch: u64) -> Result<Option<ClipboardContent>> {
        match self.clipboard_content_at(epoch, ClipboardAction::ReadRich { known: None })? {
            ClipboardReply::Content(content) => Ok(content),
            _ => bail!("unexpected clipboard reply"),
        }
    }

    /// Puts formatted text or a picture on the host's clipboard, fitted to what the protocol
    /// carries first: see [`ClipboardContent::fitted`].
    pub fn clipboard_write_rich(&self, epoch: u64, content: ClipboardContent) -> Result<()> {
        let content = content.fitted().map_err(|why| anyhow!(why))?;
        self.clipboard_content_at(epoch, ClipboardAction::WriteRich(content)).map(|_| ())
    }

    fn exchange_clipboard(&self, epoch: u64, action: ClipboardAction) -> Result<ClipboardReply> {
        let rich = action.is_rich();
        anyhow::ensure!(if rich { self.supports_rich_clipboard() } else { self.supports_text_clipboard() },
            "host does not support the requested clipboard format");
        anyhow::ensure!(self.shared.active_session() &&
            self.permissions().is_some_and(|p| action.allowed(p)), "clipboard permission not granted");
        let writing = action.is_write();
        anyhow::ensure!(action.validation_error().is_none(), "clipboard content is invalid or too large");
        anyhow::ensure!(self.shared.cursor_epoch.load(Ordering::Acquire) == epoch, "desktop session changed");
        let reply = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(4), async {
                let (mut tx, mut rx) = self.conn.open_bi().await?;
                let request = ClipboardRequest { epoch, action };
                if rich {
                    net::send_tagged_msg(&mut tx, RICH_CLIPBOARD_TAG, &request).await?;
                } else {
                    net::send_msg(&mut tx, &request).await?;
                }
                tx.finish()?;
                let frame = net::recv_aux_frame(&mut rx, MAX_CLIPBOARD_MESSAGE, rich).await?
                    .context("host did not answer the clipboard request")?;
                let payload = if rich {
                    frame.strip_prefix(RICH_CLIPBOARD_TAG).context("rich clipboard reply missing its tag")?
                } else { &frame };
                Ok::<ClipboardReply, anyhow::Error>(streetlight_proto::control::decode(payload)?)
            }).await.context("clipboard request timed out")?
        })?;
        anyhow::ensure!(self.shared.active_session() &&
            self.shared.cursor_epoch.load(Ordering::Acquire) == epoch, "desktop session changed");
        anyhow::ensure!(self.permissions().is_some_and(|p| p.view &&
            if writing { p.clipboard_write } else { p.clipboard_read }), "clipboard permission not granted");
        match reply.validated() {
            reply @ ClipboardReply::Text(_) if !writing && !rich => Ok(reply),
            reply @ ClipboardReply::Content(_) if !writing && rich => Ok(reply),
            ClipboardReply::Unchanged if !writing && rich => Ok(ClipboardReply::Unchanged),
            ClipboardReply::Written if writing => Ok(ClipboardReply::Written),
            ClipboardReply::Denied => bail!("clipboard permission not granted"),
            ClipboardReply::InvalidText => bail!("clipboard text is not supported or exceeds 64 KiB"),
            ClipboardReply::InvalidContent => bail!("clipboard content is invalid or too large"),
            ClipboardReply::Unavailable => bail!("the host clipboard is unavailable"),
            _ => bail!("unexpected clipboard reply"),
        }
    }

    /// Chat is negotiated separately from input and scoped to one live stream.
    pub fn chat_at(&self, epoch: u64, action: ChatAction) -> Result<ChatReply> {
        anyhow::ensure!(self.supports_chat(), "host does not support session chat");
        anyhow::ensure!(self.shared.streaming.load(Ordering::Acquire) &&
            self.permissions().is_some_and(|p| p.view && p.chat), "chat permission not granted");
        anyhow::ensure!(self.shared.cursor_epoch.load(Ordering::Acquire) == epoch, "desktop session changed");
        let after = match &action {
            ChatAction::Since(after) => Some(*after),
            ChatAction::Post(text) => {
                anyhow::ensure!(valid_chat_text(text), "invalid chat text or more than 2 KiB");
                None
            }
        };
        let reply = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(4), async {
                let (mut tx, mut rx) = self.conn.open_bi().await?;
                net::send_tagged_msg(&mut tx, CHAT_TAG, &ChatRequest { epoch, action }).await?;
                tx.finish()?;
                net::recv_msg_bounded::<ChatReply>(&mut rx, MAX_CHAT_REPLY).await?
                    .context("host did not answer the chat request")
            }).await.context("chat request timed out")?
        })?;
        anyhow::ensure!(self.shared.streaming.load(Ordering::Acquire) &&
            self.shared.cursor_epoch.load(Ordering::Acquire) == epoch, "desktop session changed");
        if !self.permissions().is_some_and(|p| p.view && p.chat) { return Ok(ChatReply::Denied); }
        match (&reply, after) {
            (ChatReply::Page(page), Some(mut previous)) => {
                anyhow::ensure!(page.len() <= MAX_CHAT_PAGE, "invalid chat page");
                for line in page {
                    anyhow::ensure!(line.id > previous && valid_chat_text(&line.text), "invalid chat message from host");
                    previous = line.id;
                }
            }
            (ChatReply::Posted(id), None) if *id != 0 => {}
            (ChatReply::Denied | ChatReply::Closed | ChatReply::InvalidText | ChatReply::RateLimited, _) => {}
            _ => bail!("unexpected chat reply"),
        }
        Ok(reply)
    }

    /// One bounded, low-priority file request. Apps own the document
    /// handles and stream a chunk at a time instead of passing local paths.
    pub fn transfer_at(&self, epoch: u64, action: transfer::Action) -> Result<transfer::Reply> {
        use transfer::{Action, Reply};
        let direction = action.direction();
        anyhow::ensure!(self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&transfer::FILE_TRANSFER)),
            "host does not support file transfer");
        anyhow::ensure!(self.shared.streaming.load(Ordering::Acquire) &&
            self.permissions().is_some_and(|p| direction.allowed(p)), "file transfer permission not granted");
        anyhow::ensure!(self.shared.cursor_epoch.load(Ordering::Acquire) == epoch, "desktop session changed");
        let matches_reply: fn(&Reply) -> bool = match &action {
            Action::Offered => |r| matches!(r, Reply::Offered(_) | Reply::Failed(_)),
            Action::ClaimDrag => {
                anyhow::ensure!(self.supports_dragged_file() && self.permissions().is_some_and(|p| p.control),
                    "claiming a dragged file requires host support and control permission");
                |r| matches!(r, Reply::Offered(_) | Reply::Failed(_))
            }
            Action::Offer(manifest) => {
                manifest.validate().map_err(|reason| anyhow::anyhow!("invalid file offer: {reason:?}"))?;
                |r| matches!(r, Reply::Accepted(1..) | Reply::Failed(_))
            }
            Action::Pull { limit, .. } => {
                anyhow::ensure!((1..=transfer::CHUNK_BYTES as u32).contains(limit), "invalid file chunk size");
                |r| matches!(r, Reply::Chunk(_) | Reply::Failed(_))
            }
            Action::Push { bytes, .. } => {
                anyhow::ensure!((1..=transfer::CHUNK_BYTES).contains(&bytes.len()), "invalid file chunk size");
                |r| matches!(r, Reply::Progress { .. } | Reply::Failed(_))
            }
            _ => |r| matches!(r, Reply::Progress { .. } | Reply::Failed(_)),
        };
        let limit = if let Action::Pull { limit, .. } = &action { *limit as usize } else { 0 };
        let reply = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(8), async {
                let (mut tx, mut rx) = self.conn.open_bi().await?;
                tx.set_priority(-10)?;
                net::send_tagged_msg(&mut tx, transfer::FILE_TAG, &transfer::Request { epoch, action }).await?;
                tx.finish()?;
                net::recv_msg_bounded::<Reply>(&mut rx, transfer::MAX_FRAME).await?
                    .context("host did not answer the file request")
            }).await.context("file request timed out")?
        })?;
        anyhow::ensure!(self.shared.streaming.load(Ordering::Acquire) &&
            self.shared.cursor_epoch.load(Ordering::Acquire) == epoch, "desktop session changed");
        if !self.file_transfer_allowed(epoch, direction) { return Ok(Reply::Failed(transfer::Failure::Denied)); }
        anyhow::ensure!(matches_reply(&reply), "unexpected file transfer reply");
        match &reply {
            Reply::Chunk(data) => anyhow::ensure!((1..=limit).contains(&data.len()), "invalid file chunk from host"),
            Reply::Offered(Some(offer)) => anyhow::ensure!(offer.id != 0 && offer.manifest.validate().is_ok(), "invalid file offer from host"),
            Reply::Progress { done, .. } => anyhow::ensure!(*done <= transfer::MAX_BUNDLE_BYTES, "invalid file progress from host"),
            _ => {}
        }
        Ok(reply)
    }

    pub fn supports_file_transfer(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&transfer::FILE_TRANSFER))
    }

    pub fn supports_dragged_file(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&transfer::DRAGGED_FILE))
    }

    fn file_transfer_allowed(&self, epoch: u64, direction: transfer::Direction) -> bool {
        self.shared.streaming.load(Ordering::Acquire) && self.shared.cursor_epoch.load(Ordering::Acquire) == epoch
            && self.permissions().is_some_and(|p| direction.allowed(p))
    }

    pub fn start(&self, req: StreamRequest, sink: impl MediaSink) -> Result<StreamInfo> {
        self.start_display(req, None, sink)
    }

    pub fn start_display(&self, req: StreamRequest, target: Option<DisplayTarget>, sink: impl MediaSink) -> Result<StreamInfo> {
        self.start_session(req, target, None, sink)
    }

    /// Whether the host can blank its own monitors during a stream (DESK-8).
    pub fn supports_privacy_screen(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::CURTAIN))
    }

    /// The privacy screen for this connection's next streams (DESK-8): the host's own monitors go
    /// dark, and its keyboard and mouse are blocked unless `local_input`. A stream that can't have
    /// it doesn't start, rather than showing the desktop at the PC.
    pub fn set_privacy_screen(&self, mode: Option<control::CurtainMode>) {
        *self.privacy.lock().unwrap() = mode;
    }

    /// Starts a stream with an optional curtain request. The host must advertise and grant it.
    /// An older host doesn't choose its pacing, so it gets one that Wi-Fi takes.
    fn paced(&self, mut req: StreamRequest) -> StreamRequest {
        if req.pace_mbps == control::AUTOMATIC_PACING
            && !self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::ADAPTIVE_SENDING)) {
            req.pace_mbps = (req.bitrate_kbps / 125).max(40);
        }
        req
    }

    pub fn start_session(&self, req: StreamRequest, target: Option<DisplayTarget>, curtain: Option<control::CurtainMode>, sink: impl MediaSink) -> Result<StreamInfo> {
        let req = self.paced(req);
        let curtain = curtain.or(*self.privacy.lock().unwrap());
        if curtain.is_some() {
            anyhow::ensure!(self.supports_privacy_screen(), "this host has no privacy screen; turn it off to connect");
            anyhow::ensure!(matches!(target, None | Some(DisplayTarget::Match(_))),
                "the privacy screen needs a monitor of the stream's own, not one of the PC's");
        }
        let requested_444 = req.codec == Codec::H264444;
        anyhow::ensure!(!requested_444 || self.supports_h264_444(), "host does not support H.264 4:4:4");
        match &target {
            Some(DisplayTarget::Match(_)) => anyhow::ensure!(self.supports_display_layout(), "host does not support matching the viewer's display layout"),
            Some(_) => anyhow::ensure!(self.supports_displays(), "host does not support display selection"),
            None => {}
        }
        self.shared.streaming.store(false, Ordering::Release);
        self.shared.input_only.store(false, Ordering::Release);
        *self.shared.permissions.lock().unwrap() = None;
        self.stop_media();
        *self.shared.stopped.lock().unwrap() = None;
        self.shared.host_stopped.store(false, Ordering::Release);
        self.shared.scoped_input.store(target.is_some(), Ordering::Relaxed);
        let game = (req.app.clone(), req.app.as_deref().map(|app| self.game_profile(app).pads).unwrap_or_default());
        let info = self.call(|reply| Cmd::Start { req, target, curtain, reply })?;
        *self.game.lock().unwrap() = game;
        if (info.codec == Codec::H264444) != requested_444 {
            self.stop();
            anyhow::bail!("host returned an unexpected H.264 chroma format");
        }
        self.start_media(&info, sink)?;
        Ok(info)
    }

    /// Switch the media epoch without changing the paired session's selected capture source.
    pub fn resize_play_video(&self, width: u32, height: u32, sink: impl MediaSink) -> Result<StreamInfo> {
        anyhow::ensure!(self.supports_play_video_quality() && self.shared.streaming.load(Ordering::Acquire),
            "play video resize is not active");
        let epoch = self.shared.cursor_epoch.load(Ordering::Acquire);
        let info = self.call(|reply| Cmd::Resize { msg: ClientMsg::ResizePlayVideo { epoch, width, height }, reply })?;
        if u64::from_le_bytes(info.token[..8].try_into().unwrap()).max(1) != epoch {
            self.shared.streaming.store(false, Ordering::Release);
            self.stop_media();
            self.shared.scoped_input.store(true, Ordering::Release);
            self.start_media(&info, sink)?;
        }
        Ok(info)
    }

    /// Whether more than one viewer can see this host's stream (DESK-6, `MULTI_VIEWER`).
    /// The host's name, as it gave it.
    pub fn host_name(&self) -> &str { &self.host_name }

    /// Whether the host shows that this viewer records the stream (DESK-15).
    pub fn supports_recording_notice(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::RECORDING_NOTICE))
    }

    /// Saves the stream from its next keyframe into `path`, a Matroska file that must not be there
    /// yet, and tells the host. When the stream changes size the next file goes on beside it:
    /// "name (2).mkv". Stops with the stream, or with [`Self::stop_recording`].
    pub fn start_recording(&self, path: PathBuf) -> Result<()> {
        let mut recording = self.shared.recording.lock().unwrap();
        anyhow::ensure!(recording.is_none(), "already recording");
        anyhow::ensure!(self.shared.streaming.load(Ordering::Acquire), "there's no stream to record");
        *recording = Some(record::Recording::start(path)?);
        drop(recording);
        if self.supports_recording_notice() { let _ = self.cmd.send(Cmd::Recording(true)); }
        self.request_idr();
        Ok(())
    }

    /// Finishes the recording, if there is one, and says how it ended: its files, length and size.
    pub fn stop_recording(&self) -> Option<RecordingStatus> {
        let recording = self.shared.recording.lock().unwrap().take()?;
        if self.supports_recording_notice() { let _ = self.cmd.send(Cmd::Recording(false)); }
        Some(recording.finish())
    }

    /// The recording as it goes, if there is one.
    pub fn recording(&self) -> Option<RecordingStatus> {
        self.shared.recording.lock().unwrap().as_ref().map(record::Recording::status)
    }

    pub fn supports_viewers(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::MULTI_VIEWER))
    }

    /// Asks the host to say who is in the stream as that changes, and says now. A viewer in
    /// control must do this for others to be able to ask it to watch.
    pub fn follow_viewers(&self) -> Result<ViewerRoom> {
        anyhow::ensure!(self.supports_viewers(), "this host takes one viewer at a time");
        if self.supports_co_op() { self.call(|reply| Cmd::Players { msg: ClientMsg::FollowPlayers, reply })?; }
        self.call(|reply| Cmd::Room { msg: ClientMsg::FollowViewers, reply })
    }

    /// The viewers of the stream, as the host last said, once following.
    pub fn viewers(&self) -> Option<ViewerRoom> { self.shared.room.lock().unwrap().clone() }

    /// Whether the viewer in control can let watchers play with their own controllers (GAME-13).
    pub fn supports_co_op(&self) -> bool {
        self.supports_viewers() && self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::CO_OP))
    }

    /// Who plays besides the viewer in control, as the host last said, once following.
    pub fn players(&self) -> Option<Players> { self.shared.players.lock().unwrap().clone() }

    /// The room with who plays in it, as the viewers' interfaces take it: each viewer also has
    /// `playing` and `asks_to_play`, and the room says whether this one plays, waits, and may ask.
    pub fn room_json(&self) -> Option<serde_json::Value> {
        let mut room = serde_json::to_value(self.viewers()?).ok()?;
        let Some(players) = self.players().filter(|_| self.supports_co_op()) else { return Some(room) };
        for viewer in room["viewers"].as_array_mut()? {
            let id = viewer["id"].as_u64()?;
            viewer["playing"] = players.playing.contains(&id).into();
            viewer["asks_to_play"] = players.asking.contains(&id).into();
        }
        room["play"] = serde_json::json!({ "you": players.you, "waiting": players.waiting, "allowed": players.allowed });
        Some(room)
    }

    /// A watcher asks the viewer in control to play with this viewer's controllers.
    pub fn ask_to_play(&self) -> Result<Players> {
        anyhow::ensure!(self.supports_co_op(), "this host takes controllers from one viewer");
        self.call(|reply| Cmd::Players { msg: ClientMsg::AskToPlay, reply })
    }

    /// The viewer in control lets watcher `id` play, or stops it or refuses its ask. A watcher
    /// may stop itself.
    pub fn let_play(&self, id: u64, play: bool) -> Result<Players> {
        anyhow::ensure!(self.supports_co_op(), "this host takes controllers from one viewer");
        self.call(|reply| Cmd::Players { msg: ClientMsg::LetPlay { id, play }, reply })
    }

    /// Whether the PC can have this viewer's microphone (GAME-10). The host's page allows it for
    /// each device.
    pub fn supports_microphone(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::MICROPHONE))
    }

    /// Turns this viewer's microphone on or off on the PC. Record only once it's on, and stop when
    /// [`Self::microphone`] says it's off: the host turns it off when control moves or the PC locks.
    pub fn set_microphone(&self, on: bool) -> Result<()> {
        anyhow::ensure!(self.supports_microphone(), "this host has no microphone for viewers");
        if on { *self.shared.microphone_sender.lock().unwrap() = Some(microphone::Sender::new()?); }
        // No sound goes out from here on, whatever the host answers.
        else { self.shared.microphone.store(false, Ordering::Release); }
        self.call(|reply| Cmd::Microphone { on, reply })
    }

    pub fn microphone(&self) -> bool {
        self.shared.microphone.load(Ordering::Acquire) && self.shared.active_session() && self.conn.close_reason().is_none()
    }

    /// Sound from this viewer's microphone: mono, 48 kHz, in pieces of any length. Dropped while
    /// the microphone is off.
    pub fn push_microphone(&self, pcm: &[f32]) {
        if !self.microphone() { return; }
        if let Some(sender) = self.shared.microphone_sender.lock().unwrap().as_mut() {
            sender.push(pcm, |packet| { let _ = self.conn.send_datagram(packet.into()); });
        }
    }

    /// The size of the stream being received, which changes without a call when the stream this
    /// viewer watches goes on at another size.
    pub fn stream_size(&self) -> (u32, u32) { *self.shared.size.lock().unwrap() }

    /// Asks the viewer in control to let this viewer watch the stream, and waits for the answer,
    /// up to a minute. `request` gives this viewer's network settings; `full_chroma` says it can
    /// decode H.264 4:4:4. When the stream later goes on under new keys, the sink's `configure`
    /// is called again, on a worker thread.
    pub fn watch(&self, request: StreamRequest, full_chroma: bool, sink: impl MediaSink) -> Result<StreamInfo> {
        anyhow::ensure!(self.supports_viewers(), "this host takes one viewer at a time");
        let request = self.paced(request);
        self.shared.streaming.store(false, Ordering::Release);
        self.shared.input_only.store(false, Ordering::Release);
        *self.shared.permissions.lock().unwrap() = None;
        self.stop_media();
        *self.shared.stopped.lock().unwrap() = None;
        self.shared.host_stopped.store(false, Ordering::Release);
        self.shared.scoped_input.store(true, Ordering::Relaxed);
        if self.supports_co_op() { self.call(|reply| Cmd::Players { msg: ClientMsg::FollowPlayers, reply })?; }
        let info = self.call(|reply| Cmd::Watch { request, full_chroma, reply })?;
        self.start_media(&info, sink)?;
        Ok(info)
    }

    /// A watcher asks the viewer in control for control.
    pub fn ask_control(&self) -> Result<ViewerRoom> {
        self.call(|reply| Cmd::Room { msg: ClientMsg::AskControl, reply })
    }

    /// The viewer in control allows or refuses another's ask.
    pub fn answer_viewer(&self, id: u64, allow: bool) -> Result<ViewerRoom> {
        self.call(|reply| Cmd::Room { msg: ClientMsg::AnswerViewer { id, allow }, reply })
    }

    /// The viewer in control gives control to a watcher.
    pub fn give_control(&self, id: u64) -> Result<ViewerRoom> {
        self.call(|reply| Cmd::Room { msg: ClientMsg::GiveControl { id }, reply })
    }

    /// Whether the host can give this stream's own monitor a new size (`RESIZE_DISPLAY`).
    pub fn supports_resize_display(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::RESIZE_DISPLAY))
    }

    /// Gives the stream's own monitor a new size, in pixels, keeping its windows: for a viewer
    /// whose window or screen changed (DESK-2). The stream goes on with the same sink: its
    /// `configure` is called again, on this thread, before any frame at the new size. The size
    /// returned is the one the host could give, the old one if it could not.
    pub fn resize_display(&self, width: u32, height: u32) -> Result<StreamInfo> {
        anyhow::ensure!(self.supports_resize_display() && self.shared.streaming.load(Ordering::Acquire),
            "this stream can't be resized");
        let epoch = self.shared.cursor_epoch.load(Ordering::Acquire);
        let info = self.call(|reply| Cmd::Resize { msg: ClientMsg::ResizeDisplay { epoch, width, height }, reply })?;
        if u64::from_le_bytes(info.token[..8].try_into().unwrap()).max(1) != epoch {
            self.shared.streaming.store(false, Ordering::Release);
            let sink = self.media.lock().unwrap().take().and_then(MediaReceiver::finish)
                .context("the stream ended")?;
            self.shared.scoped_input.store(true, Ordering::Release);
            self.start_media(&info, sink)?;
        }
        Ok(info)
    }

    fn start_media(&self, info: &StreamInfo, sink: impl MediaSink) -> Result<()> {
        let sealed = self.capabilities.as_ref().is_some_and(|c| c.extensions.contains(&control::SEALED_PROBE));
        let rx = match begin_media(self.host_addr, self.forwarded_media, sealed, info, Box::new(sink), self.cmd.clone(), self.shared.clone()) {
            Ok(rx) => rx,
            Err(e) => { self.stop(); return Err(e); }
        };
        *self.media.lock().unwrap() = Some(rx);
        self.shared.health.lock().unwrap().reset();
        self.shared.streaming.store(true, Ordering::Release);
        self.follow_lock();
        Ok(())
    }

    fn follow_lock(&self) {
        if self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::LOCK_NOTICE)) {
            let _ = self.cmd.send(Cmd::FollowLock);
        }
    }

    /// Whether the PC is locked, and what this viewer may do then (DESK-13). Kept up to date while
    /// there's a stream or an input-only session.
    pub fn pc_lock(&self) -> control::PcLock { *self.shared.lock.lock().unwrap() }

    /// Reserve the paired desktop for input and granted clipboard exchange without media.
    /// The caller can arm input once its local input-capture source is active.
    pub fn start_input_only(&self) -> Result<u64> {
        anyhow::ensure!(
            self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::INPUT_ONLY)),
            "host does not support input-only sessions"
        );
        self.set_local_input_enabled(false);
        self.shared.streaming.store(false, Ordering::Release);
        self.shared.input_only.store(false, Ordering::Release);
        self.stop_media();
        *self.shared.permissions.lock().unwrap() = None;
        *self.shared.stopped.lock().unwrap() = None;
        self.shared.host_stopped.store(false, Ordering::Release);
        let epoch = self.call(|reply| Cmd::StartInputOnly { reply })?;
        if epoch == 0 || !self.permissions().is_some_and(|p| p.view && p.control) {
            self.stop();
            bail!("host did not grant input-only control");
        }
        self.shared.cursor_epoch.store(epoch, Ordering::Release);
        self.shared.scoped_input.store(true, Ordering::Release);
        self.shared.input_only.store(true, Ordering::Release);
        self.follow_lock();
        Ok(epoch)
    }

    /// Queue a stop without waiting on the UI thread. Session teardown still
    /// calls `stop` to join media and confirm that the host released capture.
    pub fn request_stop(&self) {
        self.shared.streaming.store(false, Ordering::Release);
        self.shared.input_only.store(false, Ordering::Release);
        let (reply, _) = std::sync::mpsc::channel();
        let _ = self.cmd.send(Cmd::Stop { reply });
    }

    pub fn stop(&self) {
        self.stop_recording();
        self.shared.streaming.store(false, Ordering::Release);
        self.shared.input_only.store(false, Ordering::Release);
        self.stop_media();
        let (reply, result) = std::sync::mpsc::channel();
        if self.cmd.send(Cmd::Stop { reply }).is_ok() {
            match result.recv_timeout(Duration::from_secs(3)) {
                Ok(Ok(())) => {},
                _ => self.conn.close(0u32.into(), b"stop timed out"),
            }
        }
    }

    fn stop_media(&self) {
        if let Some(m) = self.media.lock().unwrap().take() {
            drop(m);
        }
    }

    pub fn send_input(&self, ev: InputEvent) {
        let stamp = input_worker::Stamp::current(&self.shared);
        if !self.shared.local_input.load(Ordering::Acquire) || !self.shared.may_send(&ev)
            || matches!(ev, InputEvent::Scoped { .. }) { return; }
        if matches!(ev, InputEvent::Pen(_)) && !self.supports_pen() { return; }
        if let InputEvent::Text(text) = ev {
            if !self.supports_text() { return; }
            for piece in typing::pieces(&text) {
                let _ = self.input.send(input_worker::Command::Send(stamp, InputEvent::Text(piece)));
            }
            return;
        }
        let layout = if ev.is_gamepad() { self.game.lock().unwrap().1 } else { games::PadLayout::Standard };
        let _ = self.input.send(input_worker::Command::Send(stamp, layout.apply(ev)));
    }

    /// What this viewer remembers for one of the host's games (GAME-12). Its controller layout is
    /// used here; the rest is for the viewer to ask for when it starts the game.
    pub fn game_profile(&self, app: &str) -> games::GameProfile {
        games::Games::load(&self.data_dir).get(&self.host_fingerprint, app)
    }

    /// The layout changes at once for a game on screen; the rest from its next start.
    pub fn set_game_profile(&self, app: &str, profile: games::GameProfile) -> Result<()> {
        let mut saved = games::Games::load(&self.data_dir);
        let pads = profile.pads;
        saved.set(&self.host_fingerprint, app, profile);
        saved.save(&self.data_dir)?;
        let mut game = self.game.lock().unwrap();
        if game.0.as_deref() == Some(app) { game.1 = pads; }
        Ok(())
    }

    /// Where a game has its on-screen controls on this device (GAME-6)
    pub fn touch_layout(&self, app: &str) -> touch::TouchLayout {
        games::Games::load(&self.data_dir).touch(&self.host_fingerprint, app)
    }

    pub fn set_touch_layout(&self, app: &str, layout: touch::TouchLayout) -> Result<()> {
        let mut saved = games::Games::load(&self.data_dir);
        saved.set_touch(&self.host_fingerprint, app, layout);
        saved.save(&self.data_dir)?;
        Ok(())
    }

    /// The event for an on-screen controller: its buttons say what they do, so the layout this
    /// viewer's own controllers have in the game, which is its own reverse, is taken out again.
    pub fn touch_event(&self, state: streetlight_proto::control::GamepadState) -> InputEvent {
        self.game.lock().unwrap().1.apply(InputEvent::Gamepad(state))
    }

    /// Whether the host types any text (DESK-11): `InputEvent::Text`, of any length here, with
    /// `\n` for Enter and U+0008 for Backspace.
    pub fn supports_text(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::TEXT_INPUT))
    }

    /// Whether the host takes a pen as a drawing tablet (DESK-12): `InputEvent::Pen`.
    pub fn supports_pen(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::PEN_INPUT))
    }

    /// Types what makes `new` of `old`, typed just before: how a keyboard composes or corrects a word.
    pub fn retype(&self, old: &str, new: &str) {
        self.send_input(InputEvent::Text(retype(old, new)));
    }

    pub fn permissions(&self) -> Option<Permissions> { *self.shared.permissions.lock().unwrap() }

    pub fn set_local_input_enabled(&self, enabled: bool) {
        if self.shared.local_input.swap(enabled, Ordering::AcqRel) && !enabled {
            self.shared.input_generation.fetch_add(1, Ordering::AcqRel);
            let epoch = self.shared.cursor_epoch.load(Ordering::Acquire);
            let _ = self.input.send(input_worker::Command::Release(epoch));
        }
    }

    /// Apple viewers use explicit grants only; legacy sessions remain view-only. A watcher that
    /// plays arms its controllers, the only input the core then lets through.
    pub fn arm_viewer_input(&self) -> bool {
        if self.shared.active_session()
            && (self.permissions().is_some_and(|p| p.view && p.control) || self.players().is_some_and(|p| p.you)) {
            self.set_local_input_enabled(true);
            true
        } else {
            false
        }
    }

    pub fn reconnectable(&self) -> bool {
        !self.shared.host_stopped.load(Ordering::Acquire)
            && !self.permissions().is_some_and(|p| !p.view)
            && matches!(self.conn.close_reason(), Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset))
    }

    pub fn disconnect(&self) { self.conn.close(0u32.into(), b"viewer disconnected"); }

    pub fn compatible_request(&self, mut req: StreamRequest, viewer: &ClientCaps) -> StreamRequest {
        if req.codec == Codec::H264444 && !self.supports_h264_444() {
            req.codec = Codec::H264;
        }
        if let Some(caps) = &self.capabilities {
            if req.display.virtual_display && !caps.virtual_display && caps.mirror { req.display.virtual_display = false; }
            if !req.display.virtual_display && !caps.mirror && caps.virtual_display { req.display.virtual_display = true; }
            if !matches!(req.codec, Codec::Auto | Codec::H264444) && !caps.codecs.contains(&req.codec)
                && caps.codecs.iter().any(|codec| viewer.codecs.contains(codec)) { req.codec = Codec::Auto; }
        }
        req
    }

    pub fn supports_hdr10_capture(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::HDR10_CAPTURE))
    }

    pub fn supports_h264_444(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::H264_444))
    }

    pub fn request_idr(&self) {
        let _ = self.cmd.send(Cmd::RequestIdr);
    }

    pub fn keyframe_requester(&self) -> KeyframeRequester {
        KeyframeRequester(self.cmd.clone())
    }

    pub fn set_bitrate(&self, kbps: u32) {
        let _ = self.cmd.send(Cmd::SetBitrate(kbps));
    }

    pub fn supports_video_quality(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::LIVE_VIDEO_QUALITY))
    }

    pub fn set_video_quality(&self, kbps: u32, fps: u32) {
        self.video_quality(kbps, fps, false);
    }

    pub fn supports_play_video_quality(&self) -> bool {
        self.capabilities.as_ref().is_some_and(|caps| caps.extensions.contains(&control::PLAY_VIDEO_QUALITY))
    }

    pub fn set_play_video_quality(&self, kbps: u32, fps: u32) {
        if self.supports_play_video_quality() { self.video_quality(kbps, fps, true); }
    }

    fn video_quality(&self, kbps: u32, fps: u32, play: bool) {
        let epoch = self.shared.cursor_epoch.load(Ordering::Acquire);
        if epoch != 0 && self.supports_video_quality() {
            let _ = self.cmd.send(Cmd::VideoQuality { epoch, kbps, fps, play });
        }
    }

    /// A cheap application RTT sample on the stream's control path. A lost sample needs no retry.
    pub fn probe_play_delay(&self) {
        if !self.supports_play_video_quality() || !self.shared.streaming.load(Ordering::Acquire) { return; }
        let mut probe = Vec::with_capacity(control::PLAY_PROBE_TAG.len() + 8);
        probe.extend_from_slice(control::PLAY_PROBE_TAG);
        probe.extend_from_slice(&now_us().to_le_bytes());
        let _ = self.conn.send_datagram(probe.into());
    }

    /// The original send timestamp identifies each distinct response.
    pub fn play_delay(&self) -> Option<(u64, Duration)> {
        *self.shared.play_delay.lock().unwrap()
    }

    /// The transport's peer address. A forwarded connection reports its local bridge.
    pub fn host_address(&self) -> SocketAddr {
        self.host_addr
    }

    /// Platform reports how long decode / present took (rolling averages kept by caller or here).
    pub fn report_timing(&self, decode_us: u32, present_us: u32) {
        let avg = |a: &AtomicU32, v: u32| {
            let old = a.load(Ordering::Relaxed);
            a.store(if old == 0 { v } else { (old * 7 + v) / 8 }, Ordering::Relaxed);
        };
        avg(&self.shared.decode_us, decode_us);
        avg(&self.shared.present_us, present_us);
    }

    /// Record decoder work independently from the compositor queue.
    pub fn report_decode(&self, decode_us: u32) {
        let old = self.shared.decode_us.load(Ordering::Relaxed);
        self.shared.decode_us.store(if old == 0 { decode_us } else { (old * 7 + decode_us) / 8 }, Ordering::Relaxed);
        self.shared.stats.lock().unwrap().frames_decoded += 1;
        self.shared.latency.lock().unwrap().decoded(decode_us as u64);
    }

    pub fn report_audio_stats(&self, underruns: u64, errors: u64) {
        let mut stats = self.shared.stats.lock().unwrap();
        stats.audio_underruns = underruns;
        stats.audio_output_errors = errors;
    }

    /// How many pictures the platform's own player has taken so far, and how many it couldn't
    /// decode, where it doesn't say so picture by picture.
    pub fn report_playback(&self, decoded: u64, errors: u64) {
        let mut stats = self.shared.stats.lock().unwrap();
        (stats.frames_decoded, stats.decode_errors) = (decoded, errors);
    }

    pub fn report_decode_error(&self) { self.shared.stats.lock().unwrap().decode_errors += 1; }

    /// Whether frames show as soon as they can or as evenly as they can (GAME-8), from the next
    /// one on.
    pub fn set_pacing(&self, pacing: Pacing) { self.shared.smooth.store(pacing == Pacing::Smooth, Ordering::Relaxed); }

    /// `capture_us` is the frame's own, and `presented_us` the actual compositor timestamp
    /// translated to the local clock.
    pub fn report_presentation(&self, decoded_us: u64, capture_us: u32, presented_us: u64) {
        let capture_local_us = self.host_to_local_us(capture_us);
        let queue_us = presented_us.saturating_sub(decoded_us);
        self.shared.present_us.store(queue_us.min(u32::MAX as u64) as u32, Ordering::Relaxed);
        self.shared.stats.lock().unwrap().frames_presented += 1;
        let capture_to_present = self.clock_report().filter(|sample| sample.usable_for_one_way())
            .and_then(|_| presented_us.checked_sub(capture_local_us));
        let uneven_us = self.shared.judder.lock().unwrap().presented(capture_us, presented_us);
        self.shared.latency.lock().unwrap().presented(queue_us, capture_to_present, uneven_us);
    }

    pub fn latency_report(&self) -> latency::Report { self.shared.latency.lock().unwrap().drain() }

    pub fn cursor(&self) -> streetlight_proto::cursor::Snapshot { self.shared.cursor.lock().unwrap().clone() }

    /// Whether to take the viewer's pointer for the host (GAME-7): an app on the host has hidden
    /// the pointer over the stream for 100 ms, as a game does when it takes the mouse. Then send
    /// relative motion, from a locked pointer, until this turns false. Ask on every frame.
    pub fn pointer_captured(&self) -> bool { self.shared.pointer_captured() }

    pub fn take_gamepad_rumble(&self) -> Vec<GamepadRumble> {
        let epoch = self.shared.cursor_epoch.load(Ordering::Relaxed);
        self.shared.rumble.lock().unwrap().iter_mut().flatten().filter_map(|slot| {
            let pending = std::mem::take(&mut slot.pending);
            (pending && slot.message.epoch == epoch && slot.received.elapsed() < Duration::from_millis(100))
                .then_some(slot.message)
        }).collect()
    }

    /// Light bars a game changed since the last call, for this stream.
    pub fn take_gamepad_lights(&self) -> Vec<GamepadLight> {
        let epoch = self.shared.cursor_epoch.load(Ordering::Relaxed);
        self.shared.lights.lock().unwrap().iter_mut().flatten()
            .filter_map(|(light, pending)| (std::mem::take(pending) && light.epoch == epoch).then_some(*light))
            .collect()
    }

    pub fn stats(&self) -> Stats {
        let mut s = self.shared.stats.lock().unwrap().clone();
        s.decode_ms = self.shared.decode_us.load(Ordering::Relaxed) as f32 / 1000.0;
        s.frame_jitter_ms = self.shared.judder.lock().unwrap().average_ms();
        s.queue_to_present_ms = self.shared.present_us.load(Ordering::Relaxed) as f32 / 1000.0;
        s.present_ms = s.queue_to_present_ms;
        s.rtt_ms = self.shared.rtt_us.load(Ordering::Relaxed) as f32 / 1000.0;
        s.health = self.shared.health.lock().unwrap().note(Instant::now(), &s);
        s.health.lines.push(self.shared.versions.clone());
        support::note(&s);
        s
    }

    /// Some(reason) once the host ended the stream or the connection dropped.
    pub fn stopped_reason(&self) -> Option<String> {
        if let Some(r) = self.conn.close_reason() {
            return Some(format!("connection lost: {r}"));
        }
        self.shared.stopped.lock().unwrap().clone()
    }

    /// Host-clock µs (low 32 bits) → local µs, for latency estimates.
    pub fn host_to_local_us(&self, host_us32: u32) -> u64 {
        let now = now_us();
        let offset = self.shared.clock.lock().unwrap().report(now).map_or(0, |sample| sample.offset_us);
        clock::translate(host_us32, now, offset)
    }

    /// The current offset estimate and its uncertainty, once a recent pong is available.
    pub fn clock_report(&self) -> Option<ClockReport> {
        self.shared.clock.lock().unwrap().report(now_us())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let active = self.media.lock().unwrap().is_some();
        if active { self.stop(); } else { self.stop_media(); }
        self.conn.close(0u32.into(), b"bye");
        // Keep Quinn's driver alive until it flushes the close packet. Shutting
        // down the runtime immediately leaves the host waiting for idle timeout.
        let _ = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_millis(500), self.endpoint.wait_idle()).await
        });
        let rt = std::mem::replace(&mut self.rt, tokio::runtime::Builder::new_current_thread().build().unwrap());
        rt.shutdown_timeout(Duration::from_millis(200));
    }
}

/// What the host sends on the control stream, read on a task of its own: a read can't be
/// interrupted halfway by a command.
type Inbox = mpsc::Receiver<HostMsg>;

#[allow(clippy::too_many_arguments)]
async fn control_task(
    mut tx: quinn::SendStream,
    mut rx: quinn::RecvStream,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    shared: Arc<Shared>,
    host_fp: [u8; 32],
    our_fp: [u8; 32],
    follow: Follow,
) {
    let (inbox_tx, mut inbox) = mpsc::channel(16);
    let reader = tokio::spawn(async move {
        while let Ok(Some(msg)) = net::recv_msg::<HostMsg>(&mut rx).await {
            if inbox_tx.send(msg).await.is_err() { break; }
        }
    });
    let _reader = AbortOnDrop(reader);
    let mut ping = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            cmd = cmds.recv() => {
                let Some(cmd) = cmd else { return };
                if let Err(e) = handle_cmd(cmd, &mut tx, &mut inbox, &shared, &host_fp, &our_fp, &follow).await {
                    tracing::warn!("control: {e:#}");
                }
            }
            msg = inbox.recv() => match msg {
                Some(m) => pushed(m, &shared, &follow),
                None => {
                    *shared.stopped.lock().unwrap() = Some("control stream closed".into());
                    return;
                }
            },
            _ = ping.tick() => {
                let _ = net::send_msg(&mut tx, &ClientMsg::Ping { client_us: now_us() }).await;
            }
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) { self.0.abort(); }
}

/// A message the host sent without being asked, or a reply to no command (DESK-6 adds the room
/// and a watcher's stream going on under new keys).
fn pushed(m: HostMsg, shared: &Arc<Shared>, follow: &Follow) {
    match m {
        HostMsg::StreamStarted(info) => {
            let follow = follow.clone();
            // Joining the media thread blocks.
            tokio::task::spawn_blocking(move || follow.restart(info));
        }
        m => unsolicited(m, shared),
    }
}

fn unsolicited(m: HostMsg, shared: &Shared) {
    match m {
        HostMsg::Pong { client_us, host_us } => {
            let Some(rtt) = shared.clock.lock().unwrap().observe(client_us, host_us, now_us()) else { return };
            let old = shared.rtt_us.load(Ordering::Relaxed);
            let average = (u64::from(old) * 3 + u64::from(rtt)) / 4;
            shared.rtt_us.store(if old == 0 { rtt } else { average as u32 }, Ordering::Relaxed);
        }
        HostMsg::StreamStopped { reason } => {
            shared.host_stopped.store(true, Ordering::Release);
            shared.streaming.store(false, Ordering::Release);
            shared.input_only.store(false, Ordering::Release);
            *shared.stopped.lock().unwrap() = Some(reason);
        }
        HostMsg::SessionAccess(access) => *shared.permissions.lock().unwrap() = Some(access.supported()),
        HostMsg::Viewers(room) => *shared.room.lock().unwrap() = Some(room),
        HostMsg::Players(players) => *shared.players.lock().unwrap() = Some(players),
        // On only when it was just asked for: an answer that came late doesn't turn it on.
        HostMsg::Microphone(on) => if !on { shared.microphone.store(false, Ordering::Release) },
        HostMsg::Lock(lock) => *shared.lock.lock().unwrap() = lock,
        HostMsg::Error(e) => tracing::warn!("host error: {e}"),
        other => tracing::debug!("unsolicited {other:?}"),
    }
}

/// The reply a command waits for. The host may push the room, or a watcher's stream going on or
/// stopping (DESK-6), before it: those are handled as between commands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect { Other, Room, Players, Microphone, Started, Stopped }

/// Read a command reply, processing interleaved latency, grant and room updates.
async fn next_reply(rx: &mut Inbox, shared: &Arc<Shared>, follow: &Follow, expect: Expect) -> Result<HostMsg> {
    loop {
        match rx.recv().await.context("connection closed")? {
            m @ (HostMsg::Pong { .. } | HostMsg::SessionAccess(_) | HostMsg::Lock(_)) => unsolicited(m, shared),
            m @ HostMsg::Viewers(_) if expect != Expect::Room => unsolicited(m, shared),
            m @ HostMsg::Players(_) if expect != Expect::Players => unsolicited(m, shared),
            m @ HostMsg::Microphone(_) if expect != Expect::Microphone => unsolicited(m, shared),
            // Stopping anyway
            HostMsg::StreamStarted(_) if expect == Expect::Stopped => {}
            m @ HostMsg::StreamStarted(_) if expect != Expect::Started => pushed(m, shared, follow),
            m @ HostMsg::StreamStopped { .. } if expect != Expect::Stopped => pushed(m, shared, follow),
            m => return Ok(m),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_cmd(cmd: Cmd, tx: &mut quinn::SendStream, rx: &mut Inbox, shared: &Arc<Shared>, host_fp: &[u8; 32], our_fp: &[u8; 32], follow: &Follow) -> Result<()> {
    match cmd {
        Cmd::Pair { pin, invited, client_name, reply } => {
            let r = async {
                let (side, spake_a) = PairSide::client(&pin);
                net::send_msg(tx, &if invited { ClientMsg::PairInvited { client_name, spake: spake_a } } else { ClientMsg::PairStart { client_name, spake: spake_a } }).await?;
                loop {
                    match next_reply(rx, shared, follow, Expect::Other).await? {
                        HostMsg::PairAwaitingPin => continue,
                        HostMsg::PairSpake { spake } => {
                            let key = side.finish(&spake).context("SPAKE2 failed")?;
                            net::send_msg(tx, &ClientMsg::PairConfirm { mac: key.mac(pair::CLIENT_ID, our_fp, host_fp) }).await?;
                            let HostMsg::PairResult { ok, mac } = next_reply(rx, shared, follow, Expect::Other).await? else { bail!("expected PairResult") };
                            return Ok(if ok && key.verify(pair::HOST_ID, our_fp, host_fp, &mac) { PairOutcome::Paired } else { PairOutcome::WrongPin });
                        }
                        HostMsg::PairResult { ok: false, .. } => return Ok(PairOutcome::Refused),
                        HostMsg::Error(e) => bail!("{e}"),
                        other => bail!("unexpected {other:?}"),
                    }
                }
            }
            .await;
            let _ = reply.send(r);
        }
        Cmd::ListApps { reply } => {
            let r = async {
                net::send_msg(tx, &ClientMsg::ListApps).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::Apps(a) => Ok(a),
                    HostMsg::Error(e) => bail!("{e}"),
                    other => bail!("unexpected {other:?}"),
                }
            }
            .await;
            let _ = reply.send(r);
        }
        Cmd::ListDisplays { reply } => {
            let r = async {
                net::send_msg(tx, &ClientMsg::ListDisplays).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::Displays(list) => Ok(list),
                    HostMsg::Error(e) => bail!("{e}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(r);
        }
        Cmd::AppSession { quit, reply } => {
            let result = async {
                let msg = match quit { Some(id) => ClientMsg::QuitApp(id), None => ClientMsg::AppSession };
                net::send_msg(tx, &msg).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::AppSession(session) => Ok(session),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::AppArtwork { id, reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::AppArtwork(id.clone())).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::AppArtwork(artwork) if artwork.id == id => Ok(artwork.valid_image()),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::ListAppDetails { reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::ListAppDetails).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::AppDetails(apps) => Ok(apps),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::ListWakeTargets { reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::ListWakeTargets).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::WakeTargets(targets) if targets.len() <= 16 => {
                        Ok(targets.into_iter().filter(WakeTarget::valid).collect())
                    }
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::ListRoutes { reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::ListRoutes).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::Routes(routes) if routes.len() <= streetlight_proto::routes::MAX_ROUTES =>
                        Ok(routes.into_iter().filter(|route| streetlight_proto::routes::usable(route.address)).collect()),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::TestNetwork { run, kbps, reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::TestNetwork { run, kbps }).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::NetworkTest { sent, size } => Ok((sent, size)),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::RelayWake { targets, reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::RelayWake(targets)).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::WakeRelayResult(outcome) => Ok(outcome),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::VideoCapabilities { decoder, reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::VideoCapabilities(decoder)).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::VideoCapabilities(profiles) if profiles.len() <= VideoProfile::ALL.len() => Ok(profiles),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::Start { req, target, curtain, reply } => {
            let r = async {
                let msg = match (curtain, target) {
                    (Some(mode), target) => ClientMsg::StartCurtain(req, target, mode),
                    (None, Some(target)) => ClientMsg::StartDisplay(req, target),
                    (None, None) => ClientMsg::Start(req),
                };
                net::send_msg(tx, &msg).await?;
                loop {
                    match next_reply(rx, shared, follow, Expect::Started).await? {
                        HostMsg::StreamStarted(i) => return Ok(i),
                        HostMsg::StreamStopped { .. } => continue,
                        HostMsg::Error(e) => bail!("{e}"),
                        other => bail!("unexpected {other:?}"),
                    }
                }
            }
            .await;
            let _ = reply.send(r);
        }
        Cmd::Resize { msg, reply } => {
            let result = async {
                net::send_msg(tx, &msg).await?;
                match next_reply(rx, shared, follow, Expect::Started).await? {
                    HostMsg::StreamStarted(info) => Ok(info),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::StartInputOnly { reply } => {
            let result = async {
                net::send_msg(tx, &ClientMsg::StartInputOnly).await?;
                match next_reply(rx, shared, follow, Expect::Other).await? {
                    HostMsg::InputOnlyStarted { epoch } => Ok(epoch),
                    HostMsg::Error(error) => bail!("{error}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(result);
        }
        Cmd::Stop { reply } => {
            let result = tokio::time::timeout(Duration::from_secs(2), async {
                net::send_msg(tx, &ClientMsg::Stop).await?;
                match next_reply(rx, shared, follow, Expect::Stopped).await? {
                    HostMsg::StreamStopped { .. } => Ok(()),
                    HostMsg::Error(e) => bail!("{e}"),
                    other => bail!("unexpected stop reply {other:?}"),
                }
            }).await.context("stop acknowledgement timed out").and_then(|r| r);
            let _ = reply.send(result);
        },
        Cmd::Watch { request, full_chroma, reply } => {
            let r = async {
                net::send_msg(tx, &ClientMsg::Watch { request, full_chroma }).await?;
                match next_reply(rx, shared, follow, Expect::Started).await? {
                    HostMsg::StreamStarted(info) => Ok(info),
                    HostMsg::Error(e) => bail!("{e}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(r);
        }
        Cmd::Room { msg, reply } => {
            let r = async {
                net::send_msg(tx, &msg).await?;
                match next_reply(rx, shared, follow, Expect::Room).await? {
                    HostMsg::Viewers(room) => {
                        *shared.room.lock().unwrap() = Some(room.clone());
                        Ok(room)
                    }
                    HostMsg::Error(e) => bail!("{e}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(r);
        }
        Cmd::Players { msg, reply } => {
            let r = async {
                net::send_msg(tx, &msg).await?;
                match next_reply(rx, shared, follow, Expect::Players).await? {
                    HostMsg::Players(players) => {
                        *shared.players.lock().unwrap() = Some(players.clone());
                        Ok(players)
                    }
                    HostMsg::Error(e) => bail!("{e}"),
                    other => bail!("unexpected {other:?}"),
                }
            }.await;
            let _ = reply.send(r);
        }
        Cmd::Microphone { on, reply } => {
            let r = async {
                net::send_msg(tx, &ClientMsg::Microphone(on)).await?;
                loop {
                    match next_reply(rx, shared, follow, Expect::Microphone).await? {
                        // The host had just turned it off by itself; the answer comes next.
                        HostMsg::Microphone(false) if on => shared.microphone.store(false, Ordering::Release),
                        HostMsg::Microphone(on) => { shared.microphone.store(on, Ordering::Release); return Ok(()); }
                        HostMsg::Error(e) => bail!("{e}"),
                        other => bail!("unexpected {other:?}"),
                    }
                }
            }.await;
            let _ = reply.send(r);
        }
        Cmd::RequestIdr => {
            net::send_msg(tx, &ClientMsg::RequestIdr).await?;
            shared.stats.lock().unwrap().idr_requests += 1;
        },
        Cmd::SetBitrate(kbps) => net::send_msg(tx, &ClientMsg::SetBitrate { kbps }).await?,
        Cmd::FollowLock => net::send_msg(tx, &ClientMsg::FollowLock).await?,
        Cmd::Recording(on) => net::send_msg(tx, &ClientMsg::Recording(on)).await?,
        Cmd::VideoQuality { epoch, kbps, fps, play } => {
            let msg = if play { ClientMsg::SetPlayVideoQuality { epoch, bitrate_kbps: kbps, fps } }
                else { ClientMsg::SetVideoQuality { epoch, bitrate_kbps: kbps, fps } };
            net::send_msg(tx, &msg).await?;
        }
    }
    Ok(())
}

async fn cursor_positions(conn:quinn::Connection,shared:Arc<Shared>) {
    use streetlight_proto::cursor::Datagram;
    while let Ok(bytes)=conn.read_datagram().await {
        if let Some(sent) = control::play_probe(&bytes) {
            if let Some(elapsed) = now_us().checked_sub(sent).filter(|elapsed| *elapsed <= 2_000_000) {
                let mut sample = shared.play_delay.lock().unwrap();
                if sample.is_none_or(|(previous, _)| sent > previous) {
                    *sample = Some((sent, Duration::from_micros(elapsed)));
                }
            }
            continue;
        }
        if let Some((run, _)) = control::network_test_number(&bytes) {
            if let Some(count) = shared.network_test.lock().unwrap().as_mut().filter(|count| count.run == run) {
                let now = Instant::now();
                count.datagrams += 1;
                count.first.get_or_insert(now);
                count.last = Some(now);
            }
            continue;
        }
        let epoch = shared.cursor_epoch.load(Ordering::Relaxed);
        match control::decode(&bytes) {
            Ok(Datagram::Cursor(position)) if position.epoch == epoch => {
                let mut cursor=shared.cursor.lock().unwrap();
                if cursor.position.epoch==position.epoch && position.serial.wrapping_sub(cursor.position.serial) as i32 <=0 {continue;}
                cursor.position=position;
                shared.stats.lock().unwrap().cursor_positions+=1;
            }
            Ok(Datagram::GamepadRumble(message)) if message.epoch == epoch && shared.streaming.load(Ordering::Acquire) => {
                let mut rumble = shared.rumble.lock().unwrap();
                if let Some(slot) = rumble.get_mut(usize::from(message.id))
                    && slot.as_ref().is_none_or(|previous| previous.message.epoch != epoch
                        || message.serial.wrapping_sub(previous.message.serial) as i32 > 0)
                {
                    *slot = Some(RumbleSlot { message, received: Instant::now(), pending: true });
                }
            }
            Ok(Datagram::GamepadLight(light)) if light.epoch == epoch && shared.streaming.load(Ordering::Acquire) => {
                let mut lights = shared.lights.lock().unwrap();
                if let Some(slot) = lights.get_mut(usize::from(light.id)) {
                    match slot {
                        Some((previous, _)) if previous.epoch == epoch && light.serial.wrapping_sub(previous.serial) as i32 <= 0 => {}
                        // A renewal of what the viewer has keeps its pending flag as it was.
                        Some((previous, _)) if previous.epoch == epoch && (previous.rgb, previous.player) == (light.rgb, light.player) => {
                            *previous = light;
                        }
                        _ => *slot = Some((light, true)),
                    }
                }
            }
            _ => {}
        }
    }
}
async fn cursor_bitmaps(conn:quinn::Connection,shared:Arc<Shared>) {
    while let Ok(mut stream)=conn.accept_uni().await {
        while let Ok(Some(bitmap))=net::recv_msg::<streetlight_proto::cursor::Bitmap>(&mut stream).await {
            if !bitmap.valid() { continue; }
            if bitmap.epoch==shared.cursor_epoch.load(Ordering::Relaxed) {
                shared.cursor.lock().unwrap().bitmap=Some(Arc::new(bitmap));
                shared.stats.lock().unwrap().cursor_bitmaps+=1;
            } else {
                // The host sends an image it has from the stream's start, such as gamescope's
                // drawn pointer, without waiting for the start reply to reach us.
                *shared.early_bitmap.lock().unwrap()=Some(Arc::new(bitmap));
            }
        }
    }
}

async fn feedback_task(conn: quinn::Connection, shared: Arc<Shared>) {
    let mut t = tokio::time::interval(Duration::from_millis(500));
    loop {
        t.tick().await;
        let s = shared.stats.lock().unwrap().clone();
        let fb = Feedback {
            last_frame: s.last_frame,
            idr_requests: s.idr_requests as u32,
            frames_lost: s.frames_lost as u32,
            frames_recovered: s.frames_recovered as u32,
            decode_us_avg: shared.decode_us.load(Ordering::Relaxed),
            present_us_avg: shared.present_us.load(Ordering::Relaxed),
            rtt_us: shared.rtt_us.load(Ordering::Relaxed),
        };
        let body = postcard_body(&fb);
        if conn.send_datagram(body.into()).is_err() && conn.close_reason().is_some() {
            return;
        }
    }
}

fn postcard_body<T: serde::Serialize>(v: &T) -> Vec<u8> {
    control::encode(v)[4..].to_vec()
}

struct MediaReceiver {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Box<dyn MediaSink>>>,
}

impl Drop for MediaReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl MediaReceiver {
    /// Stops the thread and hands back its sink, for a stream that goes on at a new size.
    fn finish(mut self) -> Option<Box<dyn MediaSink>> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().and_then(|thread| thread.join().ok())
    }

    fn start(
        host: SocketAddr,
        info: &StreamInfo,
        sealed: bool,
        sink: Box<dyn MediaSink>,
        cmd: mpsc::UnboundedSender<Cmd>,
        shared: Arc<Shared>,
    ) -> Result<Self> {
        let mut impairment = impairment::Impairment::from_env()?;
        *shared.stats.lock().unwrap() = Stats::default();
        *shared.latency.lock().unwrap() = latency::Window::default();
        shared.decode_us.store(0, Ordering::Relaxed);
        *shared.judder.lock().unwrap() = Default::default();
        let mut pacer = pacing::Pacer::default();
        shared.present_us.store(0, Ordering::Relaxed);
        let sock = UdpSocket::bind(if host.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        })?;
        let _ = socket2::SockRef::from(&sock).set_recv_buffer_size(16 << 20);
        sock.set_read_timeout(Some(Duration::from_millis(1)))?;
        let stop = Arc::new(AtomicBool::new(false));
        let (key, token) = (info.key, info.token);
        let mut sink = RecordingSink { inner: sink, shared: shared.clone(), info: info.clone() };
        let stop2 = stop.clone();
        let thread = thread::Builder::new()
            .name("sl-media".into())
            .spawn(move || {
                let mut video = Reassembler::new(StreamKind::Video, MediaCipher::new(&key));
                let mut audio = Reassembler::new(StreamKind::Audio, MediaCipher::new(&key));
                // Tells the host where to send. A plain probe shows the token, so hosts that can
                // check a sealed one get that instead.
                let probe_cipher = MediaCipher::new(&key);
                let plain = media::plain_probe(&token);
                let mut last_probe = Instant::now() - Duration::from_secs(10);
                let mut buf = vec![0u8; 65536];
                let mut video_out = Vec::new();
                let mut audio_out = Vec::new();
                let mut packets = Vec::new();
                let mut last_video = None::<Instant>;
                let mut loss_since = None::<Instant>;
                let mut keyframes = 0u64;
                let mut delivered = 0u64;
                let mut last_frame = 0;
                let mut test_dropped = 0u64;
                let (mut max_gap, mut max_recovery) = (0f32, 0f32);
                // Loss handling: after a lost frame, wait for a keyframe (re-requesting periodically).
                let mut awaiting_key = true;
                let mut last_idr_req = Instant::now() - Duration::from_secs(10);
                let (mut win_frames, mut win_bytes, mut win_start) = (0u32, 0u64, Instant::now());
                let mut win_captures = 0u32;
                let mut lat_avg = 0f32;
                let mut keyframe_recoveries = 0u64;
                while !stop2.load(Ordering::Relaxed) {
                    if last_probe.elapsed() > Duration::from_millis(500) {
                        let _ = if sealed {
                            let counter = shared.probes.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                            sock.send_to(&media::sealed_probe(&probe_cipher, &token, counter), host)
                        } else {
                            sock.send_to(&plain, host)
                        };
                        last_probe = Instant::now();
                    }
                    if awaiting_key && last_idr_req.elapsed() > Duration::from_millis(250) {
                        let _ = cmd.send(Cmd::RequestIdr);
                        last_idr_req = Instant::now();
                    }
                    match sock.recv_from(&mut buf) {
                        Ok((n, from)) if from == host => {
                            win_bytes += n as u64;
                            if matches!(buf[..n].get(1), Some(0 | 1))
                                && impairment.push(&buf[..n], &mut packets)
                            {
                                test_dropped += 1;
                            }
                        }
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(e) => {
                            tracing::warn!("media receive: {e}");
                            break;
                        }
                    }
                    impairment.poll(&mut packets);
                    for mut packet in packets.drain(..) {
                        match packet.get(1).copied() {
                            Some(0) => video.push(&mut packet, &mut video_out),
                            Some(1) => audio.push(&mut packet, &mut audio_out),
                            _ => {}
                        }
                    }
                    video.poll(&mut video_out);
                    audio.poll(&mut audio_out);
                    for ev in video_out.drain(..) {
                        match ev {
                            Assembled::Frame {
                                data,
                                frame_number,
                                keyframe,
                                origin,
                                capture_us,
                                ..
                            } => {
                                if awaiting_key && !keyframe {
                                    continue;
                                }
                                if keyframe {
                                    keyframes += 1;
                                    if let Some(since) = loss_since.take() {
                                        keyframe_recoveries += 1;
                                        let ms = since.elapsed().as_secs_f32() * 1000.0;
                                        max_recovery = max_recovery.max(ms);
                                        tracing::info!(
                                            frame_number,
                                            recovery_ms = ms,
                                            "video recovered at keyframe"
                                        );
                                    }
                                }
                                let now = Instant::now();
                                if let Some(last) = last_video.replace(now) {
                                    max_gap = max_gap
                                        .max(now.duration_since(last).as_secs_f32() * 1000.0);
                                }
                                last_frame = frame_number;
                                awaiting_key = false;
                                win_frames += 1;
                                if origin != FrameOrigin::Refresh { win_captures += 1; }
                                delivered += 1;
                                let received_us = now_us();
                                let clock = shared.clock.lock().unwrap().report(received_us);
                                let transit = clock.filter(|sample| sample.usable_for_one_way())
                                    .and_then(|sample| received_us.checked_sub(sample.host_to_local(capture_us, received_us)));
                                if let Some(us) = transit.filter(|&us| us < 1_000_000) {
                                    shared.latency.lock().unwrap().received(us);
                                    let lat = us as f32 / 1000.0;
                                    lat_avg = if lat_avg == 0.0 {
                                        lat
                                    } else {
                                        lat_avg * 0.9 + lat * 0.1
                                    };
                                } else if clock.is_none_or(|sample| !sample.usable_for_one_way()) {
                                    lat_avg = 0.0;
                                }
                                // A repeat of the last picture says nothing about motion.
                                let show_us = if origin == FrameOrigin::Refresh || !shared.smooth.load(Ordering::Relaxed) { 0 } else {
                                    let decode = match shared.decode_us.load(Ordering::Relaxed) { 0 => 8_000, us => us + us / 2 };
                                    pacer.due(capture_us, received_us + u64::from(decode))
                                };
                                sink.video_with_context(VideoFrame {
                                    data,
                                    frame_number,
                                    keyframe,
                                    capture_us,
                                    received_us,
                                    show_us,
                                }, VideoContext {
                                    origin,
                                    frames_lost: video.stats.frames_lost,
                                    keyframe_recoveries,
                                });
                            }
                            Assembled::Lost { first, last } => {
                                tracing::info!(first, last, "lost video frames");
                                loss_since.get_or_insert_with(Instant::now);
                                awaiting_key = true;
                                last_idr_req = Instant::now() - Duration::from_secs(10);
                            }
                        }
                    }
                    for ev in audio_out.drain(..) {
                        match ev {
                            Assembled::Frame { data, .. } => sink.audio(&data),
                            Assembled::Lost { first, last } => {
                                // Bound concealment after a long outage to avoid a playback backlog.
                                for _ in 0..last.wrapping_sub(first).saturating_add(1).min(100) {
                                    sink.audio_lost();
                                }
                            }
                        }
                    }
                    // Update totals on every iteration, including when the socket is idle.
                    {
                        let mut s = shared.stats.lock().unwrap();
                        s.last_frame = last_frame;
                        s.frames = video.stats.frames;
                        s.frames_lost = video.stats.frames_lost;
                        s.frames_recovered = video.stats.frames_recovered;
                        s.keyframes = keyframes;
                        s.audio_packets_lost = audio.stats.frames_lost;
                        s.test_packets_dropped = test_dropped;
                        s.video_frames_delivered = delivered;
                        s.awaiting_keyframe = awaiting_key;
                        s.max_video_gap_ms = last_video.map_or(max_gap, |t| max_gap.max(t.elapsed().as_secs_f32() * 1000.0));
                        s.max_recovery_ms = loss_since.map_or(max_recovery, |t| max_recovery.max(t.elapsed().as_secs_f32() * 1000.0));
                        s.packets = video.stats.packets + audio.stats.packets;
                        s.bad_packets = video.stats.bad_packets + audio.stats.bad_packets;
                    }
                    if win_start.elapsed() >= Duration::from_secs(1) {
                        let secs = win_start.elapsed().as_secs_f32();
                        let mut s = shared.stats.lock().unwrap();
                        let vs = video.stats;
                        s.frames = vs.frames;
                        s.frames_lost = vs.frames_lost;
                        s.frames_recovered = vs.frames_recovered;
                        s.packets = vs.packets + audio.stats.packets;
                        s.bad_packets = vs.bad_packets + audio.stats.bad_packets;
                        s.fps = win_frames as f32 / secs;
                        s.capture_fps = win_captures as f32 / secs;
                        s.mbps = win_bytes as f32 * 8.0 / secs / 1e6;
                        s.network_latency_ms = lat_avg;
                        (win_frames, win_bytes, win_start) = (0, 0, Instant::now());
                        win_captures = 0;
                    }
                }
                sink.inner
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Shared {
    fn adopt_early_bitmap(&self, epoch: u64) {
        let early = self.early_bitmap.lock().unwrap().take().filter(|bitmap| bitmap.epoch == epoch);
        if let Some(bitmap) = early {
            self.cursor.lock().unwrap().bitmap = Some(bitmap);
            self.stats.lock().unwrap().cursor_bitmaps += 1;
        }
    }

    fn pointer_captured(&self) -> bool {
        let hidden = self.cursor.lock().unwrap().position.hidden_by_app();
        let mut since = self.pointer_hidden_since.lock().unwrap();
        if !hidden { *since = None; return false; }
        since.get_or_insert_with(Instant::now).elapsed() >= POINTER_CAPTURE_DELAY
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;
    use streetlight_proto::{
        fec::{FecConfig, Packetizer},
        media::flags,
    };

    struct Sink(Arc<Mutex<Vec<(bool, Vec<u8>)>>>);
    impl MediaSink for Sink {
        fn audio_lost(&mut self) { self.audio(&[]); }
        fn video(&mut self, f: VideoFrame) {
            self.0.lock().unwrap().push((true, f.data));
        }
        fn audio(&mut self, p: &[u8]) {
            self.0.lock().unwrap().push((false, p.to_vec()));
        }
    }

    fn test_shared() -> Arc<Shared> {
        Arc::new(Shared {
            versions: String::new(),
            permissions: Mutex::new(None),
            streaming: AtomicBool::new(false),
            input_only: AtomicBool::new(false),
            local_input: AtomicBool::new(true),
            input_generation: AtomicU64::new(0),
            scoped_input: AtomicBool::new(false),
            cursor: Mutex::new(Default::default()),
            cursor_epoch: AtomicU64::new(0),
            rumble: Mutex::new(Default::default()),
            lights: Mutex::new(Default::default()),
            pointer_hidden_since: Mutex::new(None),
            early_bitmap: Mutex::new(None),
            latency: Mutex::new(latency::Window::default()),
            stats: Mutex::new(Stats::default()),
            health: Mutex::default(),
            clock: Mutex::new(clock::Clock::default()),
            rtt_us: AtomicU32::new(0),
            play_delay: Mutex::new(None),
            decode_us: AtomicU32::new(0),
            smooth: AtomicBool::new(false),
            judder: Default::default(),
            present_us: AtomicU32::new(0),
            stopped: Mutex::new(None),
            host_stopped: AtomicBool::new(false),
            probes: AtomicU32::new(0),
            room: Mutex::new(None),
            players: Mutex::new(None),
            microphone: AtomicBool::new(false),
            microphone_sender: Mutex::new(None),
            lock: Mutex::default(),
            size: Mutex::new((0, 0)),
            recording: Mutex::new(None),
            network_test: Mutex::new(None),
        })
    }

    /// Against a host that checks sealed probes, the token never crosses the network in the clear.
    #[test]
    fn the_pointer_is_captured_while_an_app_keeps_it_hidden() {
        use streetlight_proto::cursor::Position;
        let shared = test_shared();
        let set = |x: i32, visible: bool| shared.cursor.lock().unwrap().position =
            Position { x, y: 5, source_width: 100, source_height: 50, visible, ..Default::default() };
        set(10, true);
        assert!(!shared.pointer_captured());
        set(10, false);
        assert!(!shared.pointer_captured(), "not at once");
        std::thread::sleep(POINTER_CAPTURE_DELAY);
        assert!(shared.pointer_captured());
        set(10, true);
        assert!(!shared.pointer_captured(), "shown again");
        set(-1, false);
        std::thread::sleep(POINTER_CAPTURE_DELAY);
        assert!(!shared.pointer_captured(), "not on this stream");
    }

    #[test]
    fn sealed_probes_hide_the_token_and_count_up() {
        let host = UdpSocket::bind("127.0.0.1:0").unwrap();
        host.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let info = StreamInfo { codec: Codec::Hevc, color: ColorSpace::Sdr709, width: 640, height: 360, fps: 30,
            media_port: host.local_addr().unwrap().port(), key: [7; 16], token: [8; 16], cursor_metadata: false,
            audio_channels: 0, audio_sample_rate: 48_000 };
        let cipher = MediaCipher::new(&info.key);
        let shared = test_shared();
        let (tx, _cmds) = mpsc::unbounded_channel();
        let mut counters = Vec::new();
        // A second stream on the same connection keeps counting.
        for _ in 0..2 {
            let receiver = MediaReceiver::start(host.local_addr().unwrap(), &info, true,
                Box::new(Sink(Default::default())), tx.clone(), shared.clone()).unwrap();
            for _ in 0..2 {
                let mut packet = [0; 128];
                let size = host.recv(&mut packet).unwrap();
                let packet = &mut packet[..size];
                assert!(!packet.windows(16).any(|w| w == info.token), "the token is on the wire");
                match media::check_probe(packet, &info.token, &cipher) {
                    Some(media::Probe::Sealed(counter)) => counters.push(counter),
                    other => panic!("not a sealed probe: {other:?}"),
                }
            }
            drop(receiver);
        }
        assert!(counters.windows(2).all(|w| w[1] > w[0]), "{counters:?}");
    }

    #[test]
    fn udp_loss_requests_idr_skips_dependent_frames_and_conceals_audio() {
        let host = UdpSocket::bind("127.0.0.1:0").unwrap();
        host.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let info = StreamInfo {
            codec: Codec::Hevc,
            color: ColorSpace::Sdr709,
            width: 1920,
            height: 1080,
            fps: 60,
            media_port: host.local_addr().unwrap().port(),
            key: [7; 16],
            token: [8; 16],
            cursor_metadata: false, audio_channels: 2,
            audio_sample_rate: 48_000,
        };
        let shared = test_shared();
        let (tx, mut cmds) = mpsc::unbounded_channel();
        let received = Arc::new(Mutex::new(Vec::new()));
        let receiver = MediaReceiver::start(
            host.local_addr().unwrap(),
            &info,
            false,
            Box::new(Sink(received.clone())),
            tx,
            shared.clone(),
        )
        .unwrap();
        let (_, peer) = host.recv_from(&mut [0; 1024]).unwrap();
        let mut p = Packetizer::new(
            FecConfig {
                percent: 0,
                ..Default::default()
            },
            MediaCipher::new(&info.key),
        );
        let mut send = |kind, n, key, bytes: &[u8]| {
            for packet in p
                .packetize(kind, n, 0, if key { flags::KEYFRAME } else { 0 }, bytes)
                .packets()
            {
                host.send_to(packet, peer).unwrap();
            }
        };
        send(StreamKind::Video, 0, true, b"key0");
        send(StreamKind::Audio, 0, false, b"audio0");
        send(StreamKind::Video, 2, false, b"dependent2");
        send(StreamKind::Audio, 2, false, b"audio2");
        let deadline = Instant::now() + Duration::from_secs(2);
        while shared.stats.lock().unwrap().frames_lost == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(shared.stats.lock().unwrap().frames_lost, 1);
        // Startup request plus a prompt loss-triggered request.
        let mut requests = 0;
        while Instant::now() < deadline && requests < 2 {
            if let Ok(Cmd::RequestIdr) = cmds.try_recv() {
                requests += 1;
            } else {
                thread::sleep(Duration::from_millis(1));
            }
        }
        assert_eq!(requests, 2);
        send(StreamKind::Video, 3, true, b"key3");
        send(StreamKind::Video, 4, false, b"dependent4");
        while received.lock().unwrap().len() < 6 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        drop(receiver);
        let events = received.lock().unwrap();
        let video: Vec<_> = events
            .iter()
            .filter(|(v, _)| *v)
            .map(|(_, b)| b.as_slice())
            .collect();
        let audio: Vec<_> = events
            .iter()
            .filter(|(v, _)| !*v)
            .map(|(_, b)| b.as_slice())
            .collect();
        assert_eq!(video, vec![b"key0".as_slice(), b"key3", b"dependent4"]);
        assert_eq!(audio, vec![b"audio0".as_slice(), b"", b"audio2"]);
        assert_eq!(shared.stats.lock().unwrap().audio_packets_lost, 1);
    }
}
