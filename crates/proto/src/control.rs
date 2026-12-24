//! Control-channel messages (QUIC, postcard, u32-LE length prefixed).

use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] = b"streetlight/3";
pub const DESKTOP_ALPN: &[u8] = b"streetlight/4";
pub const DISPLAY_SELECTION: u16 = 1;
pub const TEXT_CLIPBOARD: u16 = 2;
pub const SESSION_CHAT: u16 = 3;
/// The desktop host checks a separate stored grant before accepting gamepad input.
pub const GAMEPAD_GRANT: u16 = 5;
pub const MATCH_DISPLAY_LAYOUT: u16 = 6;
/// Explicit H.264 High 4:4:4 request. Keep this codec out of legacy Hello and capability lists.
pub const H264_444: u16 = 8;
pub const RICH_CLIPBOARD: u16 = 9;
pub const VIDEO_CAPABILITIES: u16 = 10;
pub const HDR10_CAPTURE: u16 = 11;
pub const APP_DETAILS: u16 = 12;
pub const WAKE_TARGETS: u16 = 13;
pub const LIVE_VIDEO_QUALITY: u16 = 14;
pub const WAKE_RELAY: u16 = 15;
pub const CURTAIN: u16 = 16;
pub const INPUT_ONLY: u16 = 17;
pub const PLAY_VIDEO_QUALITY: u16 = 18;
/// The host accepts sealed media probes (`media::sealed_probe`), so the viewer can stop
/// sending the stream's token in the clear.
pub const SEALED_PROBE: u16 = 19;
/// The host answers `ClientMsg::AppArtwork` with a picture for an entry in its app list, from
/// files it already has, so the viewer needs no other network access.
pub const APP_ARTWORK: u16 = 20;
/// The largest picture the host sends: Steam's portrait capsules are well under this.
pub const MAX_APP_ARTWORK: usize = 768 * 1024;
/// The host keeps a game running for a while after its stream stops, and answers
/// `ClientMsg::AppSession` and `ClientMsg::QuitApp` about it.
pub const APP_SESSION: u16 = 21;
/// The host can present a viewer's controller as a DualSense, so games and Steam Input get its
/// motion sensors, touchpad, light bar and battery: `InputEvent::PadState` and the other `Pad`
/// events, and `cursor::Datagram::GamepadLight` back.
pub const PAD_DUALSENSE: u16 = 22;
/// The host gives a stream's own monitor a new size when the viewer's window or screen changes,
/// windows and all: `ClientMsg::ResizeDisplay`, answered with `HostMsg::StreamStarted`.
pub const RESIZE_DISPLAY: u16 = 23;
/// More than one viewer (DESK-6): a viewer that finds the host busy may ask to watch
/// (`ClientMsg::Watch`); the viewer in control allows it, and control moves when that viewer
/// agrees. A viewer gets `HostMsg::Viewers` and pushed `HostMsg::StreamStarted` only after it
/// sends `ClientMsg::FollowViewers` or `ClientMsg::Watch`, as older viewers can't read them.
pub const MULTI_VIEWER: u16 = 24;
/// A viewer tells the host when it records the stream (`ClientMsg::Recording`), and the host
/// shows it on its desktop and to the stream's other viewers (DESK-15).
pub const RECORDING_NOTICE: u16 = 25;
/// The host types any text (DESK-11): `InputEvent::Text`, for on-screen keyboards, dictation, emoji
/// and scripts that aren't on the PC's keyboard.
pub const TEXT_INPUT: u16 = 26;
/// The host tells a viewer whether the PC is locked, and what it may do then (DESK-13):
/// `HostMsg::Lock`, only after `ClientMsg::FollowLock`.
pub const LOCK_NOTICE: u16 = 47991;
/// The most UTF-8 bytes in one `InputEvent::Text`, which fits a `Scoped` body.
pub const MAX_TYPED_TEXT: usize = 48;

/// Typed text: not empty, not too long, and no control characters but Backspace, Tab and Enter
/// (U+0008, U+0009 and U+000A), which are keys.
pub fn valid_typed_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_TYPED_TEXT
        && !text.chars().any(|c| c.is_control() && !matches!(c, '\u{8}' | '\t' | '\n'))
}
/// The host takes a pen as a drawing tablet (DESK-12): `InputEvent::Pen`.
pub const PEN_INPUT: u16 = 27;
/// Watchers may play (GAME-13): the viewer in control lets one use its controllers, and nothing
/// else, beside its own. A viewer gets `HostMsg::Players` only after `ClientMsg::FollowPlayers`.
pub const CO_OP: u16 = 28;
/// The host has a microphone for a viewer's sound (GAME-10): `ClientMsg::Microphone`, then
/// [`microphone_packet`] datagrams.
pub const MICROPHONE: u16 = 29;
/// Starts a datagram of microphone sound; no other datagram can start so.
pub const MICROPHONE_TAG: &[u8] = b"\x7fSLmic\x01";
/// Samples in one, mono at 48 kHz: 10 ms
pub const MICROPHONE_FRAME: usize = 480;
const MAX_MICROPHONE_OPUS: usize = 1000;

/// One [`MICROPHONE_FRAME`] of Opus sound, the `number`th since the microphone went on.
pub fn microphone_packet(number: u32, opus: &[u8]) -> Vec<u8> {
    [MICROPHONE_TAG, &number.to_le_bytes(), opus].concat()
}

/// The number and the Opus sound in such a datagram.
pub fn microphone_sound(datagram: &[u8]) -> Option<(u32, &[u8])> {
    let (number, opus) = datagram.strip_prefix(MICROPHONE_TAG)?.split_at_checked(4)?;
    (1..=MAX_MICROPHONE_OPUS).contains(&opus.len()).then_some((u32::from_le_bytes(number.try_into().ok()?), opus))
}
/// The host tells a remembered viewer every address it can be reached at, those on its own network
/// and those through a VPN (REACH-2): `ClientMsg::ListRoutes`.
pub const ROUTES: u16 = 30;
/// The host sends test traffic, so a viewer can measure the network before streaming (REACH-4):
/// `ClientMsg::TestNetwork`, then [`network_test_packet`] datagrams.
pub const NETWORK_TEST: u16 = 31;
/// Starts a datagram of test traffic; no other datagram can start so.
pub const NETWORK_TEST_TAG: &[u8] = b"\x7fSLnet\x01";
/// The fastest test the host agrees to, in kbit/s
pub const MAX_NETWORK_TEST_KBPS: u32 = 200_000;
/// How long one lasts
pub const NETWORK_TEST_TIME: std::time::Duration = std::time::Duration::from_millis(500);

/// The `number`th datagram of test `run`, `size` bytes in all.
pub fn network_test_packet(run: u32, number: u32, size: usize) -> Vec<u8> {
    let mut packet = [NETWORK_TEST_TAG, &run.to_le_bytes(), &number.to_le_bytes()].concat();
    packet.resize(size.max(packet.len()), 0);
    packet
}

/// The run and number of such a datagram.
pub fn network_test_number(datagram: &[u8]) -> Option<(u32, u32)> {
    let (run, rest) = datagram.strip_prefix(NETWORK_TEST_TAG)?.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*run), u32::from_le_bytes(*rest.first_chunk()?)))
}

/// The host chooses pacing and repair by itself: [`AUTOMATIC_PACING`].
pub const ADAPTIVE_SENDING: u16 = 32;
/// The host's own choice of pacing and repair, which follow the network while it streams (VIDEO-2,
/// VIDEO-3), as a `StreamRequest::pace_mbps`. Needs `ADAPTIVE_SENDING`.
pub const AUTOMATIC_PACING: u32 = u32::MAX;
/// The host makes invitations (TRUST-2): `ClientMsg::PairInvited`.
pub const INVITATIONS: u16 = 33;
/// The controllers one stream has, from all its viewers together.
pub const MAX_PADS: usize = 4;
/// The most viewers watching one stream besides the one in control.
pub const MAX_WATCHERS: usize = 3;
// The first two bytes cannot be a ClipboardRequest (epoch zero followed
// by an unknown action), preserving the existing untagged clipboard wire.
pub const CHAT_TAG: &[u8] = b"\x00\x7fSL\x01";
pub const RICH_CLIPBOARD_TAG: &[u8] = b"\x00\x7fSL\x03";
pub const PLAY_PROBE_TAG: &[u8] = b"\x7fSLrtt\x01";

pub fn play_probe(datagram: &[u8]) -> Option<u64> {
    let timestamp = datagram.strip_prefix(PLAY_PROBE_TAG)?.try_into().ok()?;
    Some(u64::from_le_bytes(timestamp))
}
pub const MAX_CHAT_BYTES: usize = 2048;
pub const MAX_CHAT_PAGE: usize = 16;
pub const MAX_CHAT_MESSAGE: usize = MAX_CHAT_BYTES + 64;
pub const MAX_CHAT_REPLY: usize = MAX_CHAT_PAGE * (MAX_CHAT_BYTES + 32) + 128;
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
pub const MAX_CLIPBOARD_MESSAGE: usize = MAX_CLIPBOARD_BYTES + 32;
pub const MAX_CLIPBOARD_PNG: usize = 4 * 1024 * 1024;
pub const MAX_CLIPBOARD_HTML: usize = 256 * 1024;
pub const MAX_CLIPBOARD_PIXELS: usize = 8 * 1024 * 1024;
pub const MAX_RICH_CLIPBOARD_MESSAGE: usize = MAX_CLIPBOARD_PNG + 32;
pub const CONTROL_PORT: u16 = 47800;
pub const MEDIA_PORT: u16 = 47801;
pub const WEB_PORT: u16 = 47990;
pub const MDNS_SERVICE: &str = "_streetlight._udp.local.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    /// Choose the best hardware codec shared by client and host.
    Auto,
    H264444,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorSpace {
    /// BT.709, 8-bit, limited range.
    #[default]
    Sdr709,
    /// BT.2020 PQ, 10-bit.
    Hdr10,
    /// Legacy unmanaged NV12 presentation (BT.601 matrix, full range, sRGB primaries/TRC).
    Sdr601Full,
    /// BT.709 SDR, 10-bit, limited range.
    Sdr70910,
}

impl ColorSpace {
    pub fn bit_depth(self) -> u8 {
        match self {
            Self::Hdr10 | Self::Sdr70910 => 10,
            Self::Sdr709 | Self::Sdr601Full => 8,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientCaps {
    pub codecs: Vec<Codec>,
    pub hdr: bool,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    #[serde(default)]
    pub cursor_metadata: bool,
    /// Maximum decoded audio channels. Zero disables audio.
    pub audio_channels: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayRequest {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// HiDPI scale for the virtual output (e.g. 2.0 on iPad).
    pub scale: f32,
    /// Create a virtual monitor (true) or mirror an existing one (false).
    pub virtual_display: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamRequest {
    pub display: DisplayRequest,
    pub codec: Codec,
    pub color: ColorSpace,
    pub bitrate_kbps: u32,
    pub fec_percent: u16,
    pub max_shard_bytes: u16,
    /// Pace video sends at this rate (Mbit/s); 0 = send each frame as one burst.
    /// [`AUTOMATIC_PACING`] leaves this to the host, and the repair share after the start too.
    pub pace_mbps: u32,
    /// Optional app id to launch (from `AppList`).
    pub app: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurtainMode {
    pub local_input: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
}

/// An address a host can be reached at (REACH-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRoute {
    pub address: std::net::IpAddr,
    /// Through a VPN, so from anywhere the VPN reaches
    pub vpn: bool,
}

/// An IPv4 address and its local NIC, provided to remembered viewers for Wake-on-LAN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeTarget {
    pub address: std::net::Ipv4Addr,
    pub mac: [u8; 6],
}

impl WakeTarget {
    pub fn valid(&self) -> bool {
        !self.address.is_unspecified() && !self.address.is_loopback()
            && !self.address.is_multicast() && !self.address.is_broadcast()
            && self.mac != [0; 6] && self.mac[0] & 1 == 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppDetails {
    pub id: String,
    pub name: String,
    pub launch_uri: Option<String>,
    pub artwork_url: Option<String>,
}

/// The game the host is running for viewers: on a stream now (`live`), or kept running after its
/// stream stopped, to be resumed by starting the same app id within `keep_seconds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSession {
    pub id: String,
    pub name: String,
    pub live: bool,
    pub keep_seconds: Option<u32>,
}

/// A JPEG or PNG for one app, or none when the host has no picture for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppArtwork {
    pub id: String,
    pub image: Option<Vec<u8>>,
}

impl AppArtwork {
    /// The image, when it is a JPEG or PNG of an allowed size.
    pub fn valid_image(self) -> Option<Vec<u8>> {
        self.image.filter(|image| {
            image.len() <= MAX_APP_ARTWORK
                && (image.starts_with(&[0xff, 0xd8, 0xff]) || image.starts_with(b"\x89PNG\r\n\x1a\n"))
        })
    }
}

impl From<AppInfo> for AppDetails {
    fn from(app: AppInfo) -> Self {
        Self { id: app.id, name: app.name, launch_uri: None, artwork_url: None }
    }
}

impl From<AppDetails> for AppInfo {
    fn from(app: AppDetails) -> Self {
        Self { id: app.id, name: app.name }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMsg {
    Hello { name: String, caps: ClientCaps },
    /// SPAKE2 message A (client side) for PIN pairing.
    PairStart { client_name: String, spake: Vec<u8> },
    PairConfirm { mac: Vec<u8> },
    ListApps,
    Start(StreamRequest),
    Stop,
    RequestIdr,
    SetBitrate { kbps: u32 },
    Ping { client_us: u64 },
    ListDisplays,
    StartDisplay(StreamRequest, DisplayTarget),
    VideoCapabilities(Vec<crate::video_caps::VideoProfile>),
    ListAppDetails,
    ListWakeTargets,
    /// Live ceiling and cadence, scoped to the stream that requested them.
    SetVideoQuality { epoch: u64, bitrate_kbps: u32, fps: u32 },
    RelayWake(Vec<WakeTarget>),
    StartCurtain(StreamRequest, Option<DisplayTarget>, CurtainMode),
    StartInputOnly,
    SetPlayVideoQuality { epoch: u64, bitrate_kbps: u32, fps: u32 },
    ResizePlayVideo { epoch: u64, width: u32, height: u32 },
    /// The picture for an app id from the app list. Needs `APP_ARTWORK`.
    AppArtwork(String),
    /// Which game is running, if any. Needs `APP_SESSION`; answered with `HostMsg::AppSession`.
    AppSession,
    /// Quit that game, live or kept. Answered with `HostMsg::AppSession` as it is afterwards.
    QuitApp(String),
    /// A new size for stream `epoch`'s own monitor, in pixels at its scale. Needs `RESIZE_DISPLAY`.
    ResizeDisplay { epoch: u64, width: u32, height: u32 },
    /// `MULTI_VIEWER`: send this viewer `HostMsg::Viewers` as the room changes. Answered with one.
    FollowViewers,
    /// `MULTI_VIEWER`: watch the stream another viewer controls, once that viewer allows it.
    /// The request gives this viewer's network settings; `full_chroma` says it decodes H.264
    /// 4:4:4. Answered with `HostMsg::StreamStarted` for this viewer, or an error.
    Watch { request: StreamRequest, full_chroma: bool },
    /// `MULTI_VIEWER`: ask the viewer in control for control. Answered with `HostMsg::Viewers`.
    AskControl,
    /// `MULTI_VIEWER`, from the viewer in control: allow or refuse an ask. Answered with
    /// `HostMsg::Viewers`.
    AnswerViewer { id: u64, allow: bool },
    /// `MULTI_VIEWER`, from the viewer in control: give control to a watcher. Answered with
    /// `HostMsg::Viewers`.
    GiveControl { id: u64 },
    /// `RECORDING_NOTICE`: this viewer starts or stops saving the stream. Not answered.
    Recording(bool),
    /// `LOCK_NOTICE`: send this viewer `HostMsg::Lock` as the PC locks and unlocks. Answered with one.
    FollowLock,
    /// `CO_OP`: send this viewer `HostMsg::Players` as that changes. Answered with one.
    FollowPlayers,
    /// `CO_OP`: a watcher asks the viewer in control to play with its controllers. Answered with
    /// `HostMsg::Players`.
    AskToPlay,
    /// `CO_OP`: let watcher `id` play, or stop it, from the viewer in control; it also refuses an
    /// ask. A watcher may stop itself. Answered with `HostMsg::Players`.
    LetPlay { id: u64, play: bool },
    /// `MICROPHONE`: this viewer, in control, turns its microphone on for the PC, or off. Answered
    /// with `HostMsg::Microphone`, or an error when the device may not.
    Microphone(bool),
    /// `ROUTES`: answered with `HostMsg::Routes`.
    ListRoutes,
    /// `NETWORK_TEST`: send test traffic at this rate for [`NETWORK_TEST_TIME`], as run `run`.
    /// Answered with `HostMsg::NetworkTest` when it has all gone out.
    TestNetwork { run: u32, kbps: u32 },
    /// `INVITATIONS`: as `PairStart`, with the secret of an [`crate::invite::Invitation`] for the PIN,
    /// which the host knows. Answered at once with `HostMsg::PairSpake`.
    PairInvited { client_name: String, spake: Vec<u8> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HostMsg {
    Welcome { host_name: String, paired: bool, host_version: String },
    /// Host is waiting for the user to type the PIN shown on the client.
    PairAwaitingPin,
    PairSpake { spake: Vec<u8> },
    PairResult { ok: bool, mac: Vec<u8> },
    Apps(Vec<AppInfo>),
    StreamStarted(StreamInfo),
    StreamStopped { reason: String },
    Pong { client_us: u64, host_us: u64 },
    Error(String),
    // Only sent after negotiating DESKTOP_ALPN. Leave the legacy discriminants unchanged.
    DesktopCapabilities(DesktopCapabilities),
    SessionAccess(Permissions),
    Displays(DisplayList),
    VideoCapabilities(Vec<crate::video_caps::VideoProfile>),
    AppDetails(Vec<AppDetails>),
    WakeTargets(Vec<WakeTarget>),
    WakeRelayResult(WakeRelayReply),
    InputOnlyStarted { epoch: u64 },
    AppArtwork(AppArtwork),
    AppSession(Option<AppSession>),
    /// `MULTI_VIEWER`: who is in the stream, and who asks.
    Viewers(ViewerRoom),
    /// `LOCK_NOTICE`
    Lock(PcLock),
    /// `CO_OP`: which of the stream's viewers play, and who asks to.
    Players(Players),
    /// `MICROPHONE`: whether the PC takes this viewer's microphone. Sent unasked when it stops to,
    /// as when control moves or the PC locks.
    Microphone(bool),
    /// `ROUTES`
    Routes(Vec<HostRoute>),
    /// `NETWORK_TEST`: how many datagrams the run had, and the bytes in each
    NetworkTest { sent: u32, size: u32 },
}

/// The PC's lock, as one viewer finds it (DESK-13).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PcLock {
    pub locked: bool,
    /// This viewer sees the lock screen. Otherwise its picture is paused.
    pub shown: bool,
    /// It may type the password
    pub types: bool,
    /// It has handed in too many that didn't unlock the PC, and has to wait
    pub waits: bool,
    /// The last character it typed isn't on the PC's keyboard
    pub unknown_character: bool,
}

impl PcLock {
    /// What to tell the person at the viewer, if anything.
    pub fn message(&self) -> Option<&'static str> {
        Some(match self {
            Self { locked: false, .. } => return None,
            Self { shown: false, .. } => "The PC is locked. The stream goes on when someone unlocks it.",
            Self { waits: true, .. } => "Two passwords didn't unlock the PC. This device can't try again for 15 minutes.",
            Self { types: false, .. } => "The PC is locked.",
            Self { unknown_character: true, .. } => "That character isn't on the PC's keyboard layout, so it wasn't typed.",
            _ => "The PC is locked. Type its password, then press Enter.",
        })
    }
}

/// One viewer of a stream (DESK-6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomViewer {
    /// Stable while it stays connected; what `AnswerViewer` and `GiveControl` name
    pub id: u64,
    pub name: String,
    pub control: bool,
    /// This is the viewer the message went to
    pub you: bool,
    /// It is saving the stream (DESK-15)
    pub recording: bool,
}

/// A viewer asking the one in control to watch, or for control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerAsk {
    pub id: u64,
    pub name: String,
    /// It asks for control; otherwise to watch
    pub control: bool,
}

/// Who plays with controllers besides the viewer in control (GAME-13), as one viewer sees it. The
/// ids are those of the `ViewerRoom`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Players {
    pub playing: Vec<u64>,
    /// Only for the viewer in control
    pub asking: Vec<u64>,
    /// This viewer's controllers reach the PC whether or not it's in control
    pub you: bool,
    /// This viewer has asked to play and waits for an answer
    pub waiting: bool,
    /// The host lets this device use controllers
    pub allowed: bool,
}

/// The viewers of the stream, as one of them sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerRoom {
    /// The viewer in control first, then watchers in the order they came; empty when there's no
    /// stream
    pub viewers: Vec<RoomViewer>,
    /// Only for the viewer in control
    pub asking: Vec<ViewerAsk>,
    /// This viewer has asked for control and waits for an answer
    pub waiting: bool,
}

impl ViewerRoom {
    /// The viewer in control, if any.
    pub fn controller(&self) -> Option<&RoomViewer> { self.viewers.iter().find(|v| v.control) }
    /// Whether the viewer this went to is in control.
    pub fn in_control(&self) -> bool { self.viewers.iter().any(|v| v.you && v.control) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WakeRelayReply {
    Sent,
    NoMatchingLan,
    Denied,
    RateLimited,
    Failed,
}

/// A physical selection or a request to create a group of virtual displays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayTarget {
    Display(String),
    All,
    Match(crate::display_layout::DisplayLayout),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Native pixel dimensions in desktop orientation, not encoded dimensions.
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rotation: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayList {
    pub displays: Vec<DisplayInfo>,
    pub default_id: Option<String>,
    pub all: bool,
    pub max_width: u32,
    pub max_height: u32,
}

impl DisplayList {
    pub fn selection(&self, target: Option<&DisplayTarget>) -> Option<Vec<&DisplayInfo>> {
        match target {
            Some(DisplayTarget::All) if self.all && !self.displays.is_empty() => Some(self.displays.iter().collect()),
            Some(DisplayTarget::All) => None,
            Some(DisplayTarget::Match(_)) => None,
            Some(DisplayTarget::Display(id)) => self.displays.iter().find(|d| &d.id == id).map(|d| vec![d]),
            None => self.selection(Some(&DisplayTarget::Display(self.default_id.clone()?))),
        }
    }
}

/// Positive runtime capabilities; unknown extension numbers are safe to ignore.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DesktopCapabilities {
    pub codecs: Vec<Codec>,
    pub mirror: bool,
    pub virtual_display: bool,
    pub keyboard_mouse: bool,
    pub touch: bool,
    pub gamepad: bool,
    pub audio: bool,
    pub extensions: Vec<u16>,
}

/// Host-enforced session grants, independent of what the platform supports.
/// Auxiliary grants are off by default and must also be backed by a capability.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Permissions {
    pub view: bool,
    pub control: bool,
    pub audio: bool,
    pub clipboard_read: bool,
    pub clipboard_write: bool,
    pub file_send: bool,
    pub file_receive: bool,
    pub chat: bool,
}

impl Permissions {
    pub fn basic(view: bool, control: bool, audio: bool) -> Self {
        Self { view, control: view && control, audio: view && audio, ..Self::default() }
    }
    pub fn legacy() -> Self { Self::basic(true, true, true) }
    pub fn supported(self) -> Self {
        Self::basic(self.view, self.control, self.audio).with_clipboard(self, true)
            .with_chat(self, true).with_files(self, true)
    }
    pub fn with_clipboard(mut self, access: Self, available: bool) -> Self {
        self.clipboard_read = self.view && access.view && available && access.clipboard_read;
        self.clipboard_write = self.view && access.view && available && access.clipboard_write;
        self
    }
    pub fn with_chat(mut self, access: Self, available: bool) -> Self {
        self.chat = self.view && access.view && available && access.chat;
        self
    }
    pub fn with_files(mut self, access: Self, available: bool) -> Self {
        self.file_send = self.view && access.view && available && access.file_send;
        self.file_receive = self.view && access.view && available && access.file_receive;
        self
    }
}

#[derive(Serialize, Deserialize)]
pub struct ChatRequest {
    pub epoch: u64,
    pub action: ChatAction,
}

#[derive(Serialize, Deserialize)]
pub enum ChatAction {
    Since(u64),
    Post(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatAuthor { Host, Viewer }

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: u64,
    pub author: ChatAuthor,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
pub enum ChatReply {
    Page(Vec<ChatMessage>),
    Posted(u64),
    Denied,
    InvalidText,
    RateLimited,
    Closed,
}

pub fn valid_chat_text(text: &str) -> bool {
    text.len() <= MAX_CHAT_BYTES && !text.trim().is_empty()
        && text.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
}

/// One explicit request on its own reliable QUIC stream, never a subscription.
/// Epoch binds it to the live desktop, including legacy single-display starts.
#[derive(Serialize, Deserialize)]
pub struct ClipboardRequest {
    pub epoch: u64,
    pub action: ClipboardAction,
}

#[derive(Serialize, Deserialize)]
pub enum ClipboardAction {
    Read,
    Write(String),
    ReadRich { known: Option<[u8; 32]> },
    WriteRich(ClipboardContent),
}

impl ClipboardAction {
    pub fn allowed(&self, permissions: Permissions) -> bool {
        permissions.view && if self.is_write() {
            permissions.clipboard_write
        } else {
            permissions.clipboard_read
        }
    }

    pub fn is_write(&self) -> bool {
        matches!(self, Self::Write(_) | Self::WriteRich(_))
    }

    pub fn is_rich(&self) -> bool {
        matches!(self, Self::ReadRich { .. } | Self::WriteRich(_))
    }

    pub fn validation_error(&self) -> Option<ClipboardReply> {
        match self {
            Self::Write(text) if !valid_clipboard_text(text) => Some(ClipboardReply::InvalidText),
            Self::WriteRich(content) if !content.is_valid() => Some(ClipboardReply::InvalidContent),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum ClipboardReply {
    Text(Option<String>),
    Written,
    Denied,
    InvalidText,
    Unavailable,
    Content(Option<ClipboardContent>),
    InvalidContent,
    Unchanged,
}

impl ClipboardReply {
    pub fn validated(self) -> Self {
        match &self {
            Self::Text(Some(text)) if !valid_clipboard_text(text) => Self::InvalidText,
            Self::Content(Some(content)) if !content.is_valid() => Self::InvalidContent,
            _ => self,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardContent {
    Text(String),
    Png(Vec<u8>),
    Html { html: String, plain_text: Option<String> },
}

impl ClipboardContent {
    pub fn digest(&self) -> [u8; 32] {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        match self {
            Self::Text(text) => {
                ctx.update(&[0]);
                ctx.update(text.as_bytes());
            }
            Self::Png(bytes) => {
                ctx.update(&[1]);
                ctx.update(bytes);
            }
            Self::Html { html, plain_text } => {
                ctx.update(&[2, u8::from(plain_text.is_some())]);
                ctx.update(&(html.len() as u64).to_le_bytes());
                ctx.update(html.as_bytes());
                if let Some(text) = plain_text {
                    ctx.update(text.as_bytes());
                }
            }
        }
        ctx.finish().as_ref().try_into().unwrap()
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Self::Text(text) => valid_clipboard_text(text),
            Self::Html { html, plain_text } => {
                html.len() <= MAX_CLIPBOARD_HTML && !html.contains('\0')
                    && plain_text.as_deref().is_none_or(valid_clipboard_text)
            }
            Self::Png(bytes) => {
                if bytes.len() < 33 || bytes.len() > MAX_CLIPBOARD_PNG
                    || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR")
                {
                    return false;
                }
                let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap()) as usize;
                let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap()) as usize;
                (1..=8192).contains(&width) && (1..=8192).contains(&height)
                    && width * height <= MAX_CLIPBOARD_PIXELS
            }
        }
    }
}

impl ClipboardContent {
    /// Ready to send: formatted text whose plain text is too large keeps its formatting, and
    /// formatted text too large to send goes as its plain text. Otherwise why it can't go.
    pub fn fitted(self) -> Result<Self, &'static str> {
        if self.is_valid() {
            return Ok(self);
        }
        match self {
            Self::Html { html, plain_text: Some(text) } => {
                let html = Self::Html { html, plain_text: None };
                if html.is_valid() {
                    Ok(html)
                } else if valid_clipboard_text(&text) {
                    Ok(Self::Text(text))
                } else {
                    Err("the text is too large to send: 64 KiB at most")
                }
            }
            Self::Png(_) => Err("the picture is too large to send: 8 megapixels and a 4 MiB PNG at most"),
            _ => Err("the text is too large to send: 64 KiB at most"),
        }
    }
}

/// HTML as apps put it on a clipboard: UTF-8, or UTF-16 with a byte order mark as some
/// browsers write it, maybe ending in a NUL.
pub fn clipboard_html(bytes: &[u8]) -> Option<String> {
    let utf16 = |rest: &[u8], pair: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|p| pair(*p)).collect();
        String::from_utf16(&units).ok()
    };
    let text = if let Some(rest) = bytes.strip_prefix(b"\xff\xfe") {
        utf16(rest, u16::from_le_bytes)?
    } else if let Some(rest) = bytes.strip_prefix(b"\xfe\xff") {
        utf16(rest, u16::from_be_bytes)?
    } else {
        std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).ok()?.to_owned()
    };
    Some(text.trim_end_matches('\0').to_owned())
}

pub fn valid_clipboard_text(text: &str) -> bool {
    text.len() <= MAX_CLIPBOARD_BYTES && !text.contains('\0')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamInfo {
    pub codec: Codec,
    pub color: ColorSpace,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub media_port: u16,
    pub key: [u8; 16],
    /// Sent back by the client in a Probe packet so the host learns its media address.
    pub token: [u8; 16],
    #[serde(default)]
    pub cursor_metadata: bool,
    /// Zero for silence, otherwise a layout in [`crate::audio`] for Opus audio.
    pub audio_channels: u8,
    pub audio_sample_rate: u32,
}

/// Client → host QUIC datagram.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Feedback {
    pub last_frame: u32,
    pub idr_requests: u32,
    pub frames_lost: u32,
    pub frames_recovered: u32,
    pub decode_us_avg: u32,
    pub present_us_avg: u32,
    pub rtt_us: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Gamepad state snapshot (idempotent; safe to resend).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct GamepadState {
    pub id: u8,
    /// Bitmask, see `pad_buttons`.
    pub buttons: u32,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u8,
    pub rt: u8,
}

pub mod pad_buttons {
    pub const A: u32 = 1 << 0;
    pub const B: u32 = 1 << 1;
    pub const X: u32 = 1 << 2;
    pub const Y: u32 = 1 << 3;
    pub const LB: u32 = 1 << 4;
    pub const RB: u32 = 1 << 5;
    pub const BACK: u32 = 1 << 6;
    pub const START: u32 = 1 << 7;
    pub const GUIDE: u32 = 1 << 8;
    pub const LS: u32 = 1 << 9;
    pub const RS: u32 = 1 << 10;
    pub const UP: u32 = 1 << 11;
    pub const DOWN: u32 = 1 << 12;
    pub const LEFT: u32 = 1 << 13;
    pub const RIGHT: u32 = 1 << 14;
    /// Pressing the touchpad down (PAD_DUALSENSE)
    pub const TOUCHPAD: u32 = 1 << 15;
    /// The DualSense's microphone button
    pub const MISC: u32 = 1 << 16;
    /// Back paddles, in SDL's order. A DualSense Edge has the upper pair as its paddles and
    /// the lower pair as its two Fn buttons.
    pub const RIGHT_PADDLE1: u32 = 1 << 17;
    pub const LEFT_PADDLE1: u32 = 1 << 18;
    pub const RIGHT_PADDLE2: u32 = 1 << 19;
    pub const LEFT_PADDLE2: u32 = 1 << 20;
}

/// What the host presents a controller as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadKind {
    /// An Xbox 360 pad: buttons, sticks, triggers and rumble
    #[default]
    Xbox,
    /// Adds motion, touchpad, light bar and battery
    DualSense,
    /// A DualSense with back paddles
    DualSenseEdge,
}

/// One reading of a controller's motion sensors, in SDL's axes: x to the right, y up and z
/// toward the player, holding the controller level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PadMotion {
    pub id: u8,
    /// When the controller took it, in microseconds on any clock that only goes forward
    /// (wrapping). Games integrate the gyro over these steps, so they must be the sensor's own.
    pub timestamp_us: u32,
    /// Radians per second around x (pitch), y (yaw) and z (roll)
    pub gyro: [f32; 3],
    /// Metres per second squared, gravity included
    pub accel: [f32; 3],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InputEvent {
    /// Linux evdev key code (KEY_*). Clients translate their native codes.
    Key { code: u16, down: bool },
    MouseMove { dx: i32, dy: i32 },
    /// Absolute position normalised to 0..=65535 over the streamed display.
    MouseAbs { x: u16, y: u16 },
    MouseButton { button: MouseButton, down: bool },
    /// High-resolution scroll, 120 units = one notch.
    Scroll { dx: i32, dy: i32 },
    Touch { id: u8, phase: TouchPhase, x: u16, y: u16 },
    Gamepad(GamepadState),
    GamepadDisconnected { id: u8 },
    /// Display-selection sessions reject input queued for an earlier stream.
    Scoped { epoch: u64, body: Vec<u8> },
    /// `Gamepad` with the kind of controller the host should present (PAD_DUALSENSE).
    /// A change of kind replaces the host's controller.
    PadState { kind: PadKind, state: GamepadState },
    /// Sent with every sensor reading while a DualSense is connected (PAD_DUALSENSE).
    PadMotion(PadMotion),
    /// Up to two fingers on a controller's touchpad, 0..=65535 across and down (PAD_DUALSENSE).
    PadTouchpad { id: u8, fingers: [Option<(u16, u16)>; 2] },
    /// A wireless controller's charge, 0..=100 (PAD_DUALSENSE).
    PadBattery { id: u8, percent: u8, charging: bool },
    /// Text to type where the PC's keyboard would (TEXT_INPUT); see `valid_typed_text`.
    Text(String),
    /// All a pen does now (PEN_INPUT)
    Pen(PenState),
}

/// A pen near or on the picture. The default is one that has gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PenState {
    /// 0..=65535 over the streamed display, as for `MouseAbs`
    pub x: u16,
    pub y: u16,
    /// 0..=65535 of what the pen can feel
    pub pressure: u16,
    /// Degrees from upright, -90..=90: positive when its top leans right, or towards the viewer
    pub tilt_x: i8,
    pub tilt_y: i8,
    /// Near enough to point: hovering or touching
    pub near: bool,
    pub touching: bool,
    /// Its eraser end, or a pen set to erase
    pub eraser: bool,
    pub button: bool,
    pub button2: bool,
}

impl InputEvent {
    /// Controller input, which the desktop host only takes from devices with the gamepad grant.
    pub fn is_gamepad(&self) -> bool {
        matches!(self, Self::Gamepad(_) | Self::GamepadDisconnected { .. } | Self::PadState { .. }
            | Self::PadMotion(_) | Self::PadTouchpad { .. } | Self::PadBattery { .. })
    }

    /// The controller the event is for.
    pub fn pad_id(&self) -> Option<u8> {
        match *self {
            Self::Gamepad(GamepadState { id, .. }) | Self::GamepadDisconnected { id }
            | Self::PadState { state: GamepadState { id, .. }, .. } | Self::PadMotion(PadMotion { id, .. })
            | Self::PadTouchpad { id, .. } | Self::PadBattery { id, .. } => Some(id),
            _ => None,
        }
    }

    /// The same event for controller `to`.
    pub fn for_pad(mut self, to: u8) -> Self {
        match &mut self {
            Self::Gamepad(GamepadState { id, .. }) | Self::GamepadDisconnected { id }
            | Self::PadState { state: GamepadState { id, .. }, .. } | Self::PadMotion(PadMotion { id, .. })
            | Self::PadTouchpad { id, .. } | Self::PadBattery { id, .. } => *id = to,
            _ => {}
        }
        self
    }

    pub fn for_epoch(self, expected: Option<u64>) -> Option<Self> {
        match (self, expected) {
            (Self::Scoped { epoch, body }, Some(expected)) if epoch == expected && body.len() <= 64 => {
                let event = decode(&body).ok()?;
                (!matches!(event, Self::Scoped { .. })).then_some(event)
            }
            (event, None) if !matches!(event, Self::Scoped { .. }) => Some(event),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}

pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    let body = postcard::to_stdvec(msg).expect("serialize");
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

pub fn decode<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, postcard::Error> {
    postcard::from_bytes(body)
}

pub const MAX_CONTROL_MSG: usize = 1 << 20;

#[cfg(test)]
mod desktop_tests {
    use super::*;

    #[test]
    fn clipboard_html_from_any_app_and_copies_fitted_to_send() {
        assert_eq!(clipboard_html(b"<b>hi</b>\0").as_deref(), Some("<b>hi</b>"));
        assert_eq!(clipboard_html(b"\xef\xbb\xbf<p>").as_deref(), Some("<p>"));
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("<i>é</i>".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(clipboard_html(&utf16).as_deref(), Some("<i>é</i>"));
        assert_eq!(clipboard_html(&[0xc3]), None);

        let small = ClipboardContent::Html { html: "<b>x</b>".into(), plain_text: Some("x".into()) };
        assert_eq!(small.clone().fitted(), Ok(small));
        let long_text = "y".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert_eq!(ClipboardContent::Html { html: "<p>y</p>".into(), plain_text: Some(long_text.clone()) }.fitted(),
            Ok(ClipboardContent::Html { html: "<p>y</p>".into(), plain_text: None }), "formatting kept");
        let long_html = "<p>".repeat(MAX_CLIPBOARD_HTML);
        assert_eq!(ClipboardContent::Html { html: long_html.clone(), plain_text: Some("z".into()) }.fitted(),
            Ok(ClipboardContent::Text("z".into())), "the text goes without its formatting");
        assert!(ClipboardContent::Html { html: long_html, plain_text: Some(long_text.clone()) }.fitted().is_err());
        assert!(ClipboardContent::Text(long_text).fitted().is_err());
        assert!(ClipboardContent::Png(vec![0; 40]).fitted().is_err());
    }

    #[test]
    fn chat_tag_cannot_be_a_legacy_clipboard_request() {
        assert!(decode::<ClipboardRequest>(CHAT_TAG).is_err());
        for action in [ClipboardAction::Read, ClipboardAction::Write("🌍".into())] {
            let legacy = encode(&ClipboardRequest { epoch: 0, action });
            assert!(!legacy[4..].starts_with(CHAT_TAG));
            assert!(decode::<ClipboardRequest>(&legacy[4..]).is_ok());
        }
        assert!(!valid_chat_text(&"🌍".repeat(513)));
        assert!(valid_chat_text(&"🌍".repeat(512)));
        assert!(!valid_chat_text(" \n\t"));
    }

    #[test]
    fn clipboard_grants_and_utf8_limits_are_independent_of_input() {
        let read = Permissions { clipboard_read: true, ..Permissions::basic(true, false, false) };
        let write = Permissions { clipboard_write: true, ..Permissions::basic(true, false, false) };
        assert!(ClipboardAction::Read.allowed(read.supported()));
        assert!(!ClipboardAction::Read.allowed(write.supported()));
        let text = "日本語\nمرحبا 🌍\n";
        let action = ClipboardAction::Write(text.to_owned());
        assert!(action.allowed(write));
        assert!(!action.allowed(read));
        assert!(!action.allowed(Permissions { view: false, ..write }.supported()));
        assert!(!action.allowed(Permissions::legacy()));
        let request = ClipboardRequest { epoch: 23, action };
        let bytes = encode(&request);
        let parsed: ClipboardRequest = decode(&bytes[4..]).unwrap();
        assert_eq!(parsed.epoch, 23);
        assert!(matches!(parsed.action, ClipboardAction::Write(value) if value == text));
        assert!(valid_clipboard_text(&"🌍".repeat(MAX_CLIPBOARD_BYTES / 4)));
        assert!(!valid_clipboard_text(&"🌍".repeat(MAX_CLIPBOARD_BYTES / 4 + 1)));
        assert!(!valid_clipboard_text("not\0plain"));
    }

    #[test]
    fn new_variants_leave_v3_v4_discriminants_unchanged() {
        assert_eq!(encode(&ClientMsg::Stop)[4], 5);
        assert_eq!(encode(&ClientMsg::Ping { client_us: 0 })[4], 8);
        assert_eq!(encode(&HostMsg::SessionAccess(Permissions::legacy()))[4], 10);
        assert_eq!(encode(&ClientMsg::ListDisplays)[4], 9);
    }

    /// DESK-6's messages come after every older one, and a room round-trips.
    #[test]
    fn viewer_room_messages_come_last_and_round_trip() {
        assert_eq!(encode(&ClientMsg::ResizeDisplay { epoch: 1, width: 64, height: 64 })[4], 23);
        assert_eq!(encode(&ClientMsg::FollowViewers)[4], 24);
        assert_eq!(encode(&ClientMsg::GiveControl { id: 2 })[4], 28);
        assert_eq!(encode(&HostMsg::AppSession(None))[4], 18);
        let room = ViewerRoom {
            viewers: vec![RoomViewer { id: 1, name: "Desk".into(), control: true, you: false, recording: true },
                RoomViewer { id: 4, name: "iPad".into(), control: false, you: true, recording: false }],
            asking: vec![ViewerAsk { id: 7, name: "Phone".into(), control: false }],
            waiting: true,
        };
        let encoded = encode(&HostMsg::Viewers(room.clone()));
        assert_eq!(encoded[4], 19);
        let Ok(HostMsg::Viewers(back)) = decode::<HostMsg>(&encoded[4..]) else { panic!("not a room") };
        assert_eq!(back, room);
        assert_eq!(back.controller().map(|v| v.id), Some(1));
        assert!(!back.in_control());
    }

    /// DESK-15's notice comes after every older message, and says nothing back.
    #[test]
    fn a_recording_notice_comes_last() {
        assert_eq!(encode(&ClientMsg::Recording(true))[4], 29);
        let Ok(ClientMsg::Recording(on)) = decode::<ClientMsg>(&encode(&ClientMsg::Recording(false))[4..]) else { panic!("not a notice") };
        assert!(!on);
    }

    /// GAME-13's messages come after every older one.
    #[test]
    fn microphone_messages_come_last_and_sound_keeps_its_number() {
        assert_eq!(encode(&ClientMsg::Microphone(true))[4], 34);
        assert_eq!(encode(&HostMsg::Microphone(false))[4], 22);
        let packet = microphone_packet(7, b"opus");
        assert_eq!(microphone_sound(&packet), Some((7, &b"opus"[..])));
        assert_eq!(microphone_sound(&packet[..packet.len() - 4]), None, "no sound");
        assert_eq!(microphone_sound(&microphone_packet(0, &[0; 1001])), None);
        assert!(play_probe(&packet).is_none() && microphone_sound(PLAY_PROBE_TAG).is_none());
    }

    #[test]
    fn players_come_last_and_round_trip() {
        assert_eq!(encode(&ClientMsg::FollowPlayers)[4], 31);
        assert_eq!(encode(&ClientMsg::LetPlay { id: 2, play: true })[4], 33);
        let players = Players { playing: vec![4], asking: vec![7], you: false, waiting: false, allowed: true };
        let encoded = encode(&HostMsg::Players(players.clone()));
        assert_eq!(encoded[4], 21);
        let Ok(HostMsg::Players(back)) = decode::<HostMsg>(&encoded[4..]) else { panic!("not players") };
        assert_eq!(back, players);
    }

    #[test]
    fn the_lock_comes_last_and_says_what_the_viewer_may_do() {
        assert_eq!(encode(&ClientMsg::FollowLock)[4], 30);
        let lock = PcLock { locked: true, shown: true, types: true, ..Default::default() };
        let encoded = encode(&HostMsg::Lock(lock));
        assert_eq!(encoded[4], 20);
        let Ok(HostMsg::Lock(back)) = decode::<HostMsg>(&encoded[4..]) else { panic!("not a lock") };
        assert_eq!(back, lock);
        assert!(PcLock::default().message().is_none());
        assert!(lock.message().unwrap().contains("Type its password"));
        assert!(PcLock { shown: false, types: false, ..lock }.message().unwrap().contains("someone unlocks it"));
        assert!(PcLock { waits: true, ..lock }.message().unwrap().contains("15 minutes"));
    }

    #[test]
    fn pad_events_keep_old_variants_and_fit_in_a_scope() {
        assert_eq!(encode(&InputEvent::GamepadDisconnected { id: 1 })[4], 7);
        assert_eq!(encode(&InputEvent::Scoped { epoch: 1, body: vec![] })[4], 8);
        let motion = InputEvent::PadMotion(PadMotion { id: 3, timestamp_us: u32::MAX, gyro: [1e9; 3], accel: [-1e9; 3] });
        let state = InputEvent::PadState { kind: PadKind::DualSenseEdge, state: GamepadState { id: 3, buttons: u32::MAX,
            lx: i16::MIN, ly: i16::MIN, rx: i16::MIN, ry: i16::MIN, lt: 255, rt: 255 } };
        let touch = InputEvent::PadTouchpad { id: 3, fingers: [Some((u16::MAX, u16::MAX)); 2] };
        for event in [motion, state, touch, InputEvent::PadBattery { id: 3, percent: 100, charging: true }] {
            let body = encode(&event)[4..].to_vec();
            assert!(body.len() <= 64, "{event:?} is {} bytes", body.len());
            assert!(event.is_gamepad());
            assert_eq!(event.pad_id(), Some(3));
            let scoped = InputEvent::Scoped { epoch: 9, body }.for_epoch(Some(9)).unwrap();
            assert_eq!(format!("{scoped:?}"), format!("{event:?}"));
        }
        assert!(!InputEvent::Key { code: 1, down: true }.is_gamepad());
    }

    #[test]
    fn display_epoch_blocks_old_unscoped_and_nested_input() {
        let key = InputEvent::Key { code: 86, down: true };
        let scope = |epoch, event: &InputEvent| InputEvent::Scoped { epoch, body: encode(event)[4..].to_vec() };
        assert!(scope(1, &key).for_epoch(Some(2)).is_none());
        assert!(scope(2, &key).for_epoch(None).is_none());
        assert!(key.clone().for_epoch(Some(2)).is_none());
        assert!(scope(2, &scope(2, &key)).for_epoch(Some(2)).is_none());
        assert!(matches!(scope(2, &key).for_epoch(Some(2)), Some(InputEvent::Key { code: 86, down: true })));
        assert!(key.for_epoch(None).is_some());
    }
}
