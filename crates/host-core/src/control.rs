//! Shared QUIC server and pairing. Platform backends own capture and local policy.
use std::{collections::HashMap, net::IpAddr, sync::{Arc, Mutex}, time::{Duration, Instant}};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use streetlight_proto::control::{AppInfo, ClientCaps, ClientMsg, Codec, DISPLAY_SELECTION, DesktopCapabilities, DisplayList, DisplayTarget, Feedback, HostMsg, Permissions, StreamInfo, StreamRequest};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::control::{
    APP_DETAILS, AppDetails, CHAT_TAG, ChatAction, ChatReply, ChatRequest, ClipboardReply, ClipboardRequest,
    WAKE_TARGETS, WakeTarget,
    MAX_CHAT_MESSAGE, MAX_CLIPBOARD_MESSAGE, RICH_CLIPBOARD, RICH_CLIPBOARD_TAG, SESSION_CHAT,
    TEXT_CLIPBOARD, valid_chat_text,
};
use streetlight_proto::pair::{self, PairSide};
use streetlight_proto::transfer;
use streetlight_proto::video_caps::{VideoProfile, common_sdr};
use streetlight_proto::control::VIDEO_CAPABILITIES;
use streetlight_proto::control::{CO_OP, LOCK_NOTICE, MULTI_VIEWER, PcLock, Players, ViewerRoom};
use tokio::sync::{Semaphore, oneshot, watch};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairedClient {
    pub name: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub certificate_der: Vec<u8>,
    pub paired_at: u64,
    #[serde(default = "Permissions::legacy")]
    pub permissions: Permissions,
    #[serde(default)]
    pub gamepad: bool,
    #[serde(default)]
    pub apps: bool,
    #[serde(default)]
    pub wake: bool,
    #[serde(default)]
    pub curtain: bool,
    /// "Connect while locked": see the PC's lock screen and type its password there (DESK-13)
    #[serde(default)]
    pub unlock: bool,
    /// Its microphone may be the PC's while it's in control (GAME-10)
    #[serde(default)]
    pub microphone: bool,
    /// When the host forgets the device, in seconds since 1970; None keeps it until it is unpaired
    /// (TRUST-4)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

impl PairedClient {
    /// Its time is over, whether or not the host has forgotten it yet.
    pub fn expired(&self) -> bool { self.expires_at.is_some_and(|at| at <= crate::history::now()) }
}

/// What the person at the host answers a pairing request with.
#[derive(Clone, Debug, Default)]
pub struct Approval {
    /// The PIN the viewer shows
    pub pin: String,
    /// Keep the device, rather than let this connection only
    pub remember: bool,
    /// Chat, for a connection that isn't remembered
    pub guest_chat: bool,
    /// Whether a remembered device may use the keyboard and mouse; None leaves it to the host's
    /// `new_device_permissions` (TRUST-1)
    pub control: Option<bool>,
    /// How many seconds a remembered device is kept for; None until it is unpaired (TRUST-4)
    pub keep_secs: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PairPrompt {
    pub owner: u64,
    pub client_name: String,
    pub fingerprint: String,
}

/// Test traffic at `kbps` for a moment (REACH-4). QUIC holds back what the network doesn't take, and
/// drops the oldest of it, so a rate that is too high shows as datagrams that never come.
async fn send_test(conn: &quinn::Connection, run: u32, kbps: u32) -> (u32, u32) {
    use streetlight_proto::control::{MAX_NETWORK_TEST_KBPS, NETWORK_TEST_TIME, network_test_packet};
    const STEP: Duration = Duration::from_millis(2);
    let kbps = kbps.clamp(1_000, MAX_NETWORK_TEST_KBPS);
    let size = conn.max_datagram_size().unwrap_or(1_000).min(1_200);
    let (start, mut sent) = (tokio::time::Instant::now(), 0u32);
    let mut tick = tokio::time::interval(STEP);
    loop {
        tick.tick().await;
        let elapsed = start.elapsed().min(NETWORK_TEST_TIME);
        let due = (elapsed.as_micros() as u64 * u64::from(kbps) / 8_000 / size as u64) as u32;
        while sent < due {
            if conn.send_datagram(network_test_packet(run, sent, size).into()).is_err() { return (sent, size as u32); }
            sent += 1;
        }
        if elapsed == NETWORK_TEST_TIME { return (sent, size as u32); }
    }
}

struct PairGrant { remember: bool, guest_chat: bool }
/// An invitation someone at the host made (TRUST-2)
struct Invited { secret: String, approval: Approval, until: Instant }

/// How long an invitation works
pub const INVITATION_TIME: Duration = Duration::from_secs(300);

struct Pending { prompt: PairPrompt, pin: Option<oneshot::Sender<Approval>> }

pub struct Pairing {
    pending: Mutex<Option<Pending>>,
    invited: Mutex<Option<Invited>>,
    attempts: Mutex<HashMap<IpAddr, Instant>>,
    connections: Mutex<HashMap<u64, (String, quinn::Connection)>>,
    changes: watch::Sender<u64>,
}

impl Pairing {
    pub fn new(changes: watch::Sender<u64>) -> Self {
        Self { pending: Mutex::new(None), invited: Mutex::new(None), attempts: Mutex::new(HashMap::new()), connections: Mutex::new(HashMap::new()), changes }
    }

    pub fn disconnect_owner(&self, owner: u64, reason: &'static [u8]) {
        if let Some((_, conn)) = self.connections.lock().unwrap().get(&owner) {
            conn.close(0u32.into(), reason);
        }
    }

    pub(crate) fn send_datagram(&self, owner: u64, bytes: Vec<u8>) -> bool {
        self.connections.lock().unwrap().get(&owner)
            .is_some_and(|(_, conn)| conn.send_datagram(bytes.into()).is_ok())
    }

    /// The round trip to a connection's viewer, and the most UDP payload its path carries.
    pub(crate) fn path(&self, owner: u64) -> Option<(Duration, u16)> {
        self.connections.lock().unwrap().get(&owner).map(|(_, conn)| (conn.rtt(), conn.stats().path.current_mtu))
    }

    pub fn pending(&self) -> Option<PairPrompt> {
        self.pending.lock().unwrap().as_ref().filter(|p| p.pin.is_some()).map(|p| p.prompt.clone())
    }

    pub fn respond(&self, owner: Option<u64>, pin: Option<String>) -> bool {
        self.respond_with(owner, pin, true)
    }

    pub fn respond_with(&self, owner: Option<u64>, pin: Option<String>, remember: bool) -> bool {
        self.respond_with_chat(owner, pin, remember, false)
    }

    pub fn respond_with_chat(&self, owner: Option<u64>, pin: Option<String>, remember: bool, guest_chat: bool) -> bool {
        self.answer(owner, pin.map(|pin| Approval { pin, remember, guest_chat, ..Default::default() }))
    }

    /// Answers the waiting request (the one from `owner`, or the only one): None refuses it. False
    /// if there is none, or the PIN is not four digits.
    pub fn answer(&self, owner: Option<u64>, approval: Option<Approval>) -> bool {
        if approval.as_ref().is_some_and(|a| a.pin.len() != 4 || !a.pin.bytes().all(|b| b.is_ascii_digit())) { return false; }
        let mut pending = self.pending.lock().unwrap();
        let Some(p) = pending.as_mut().filter(|p| owner.is_none_or(|id| id == p.prompt.owner)) else { return false; };
        let Some(channel) = p.pin.take() else { return false; };
        let responded = approval.is_none_or(|a| channel.send(Approval { guest_chat: a.guest_chat && !a.remember, ..a }).is_ok());
        self.notify();
        responded
    }

    /// Makes an invitation, in place of the last one, and returns its secret. The device that uses
    /// it is approved with `approval`, whose PIN isn't used.
    pub fn invite(&self, approval: Approval) -> String {
        let secret = streetlight_proto::invite::random_secret();
        *self.invited.lock().unwrap() = Some(Invited { secret: secret.clone(), approval, until: Instant::now() + INVITATION_TIME });
        secret
    }

    /// Ends the invitation, if any.
    pub fn withdraw_invitation(&self) { *self.invited.lock().unwrap() = None; }

    /// How long the invitation still works; None once it was used, withdrawn or too old.
    pub fn invitation_left(&self) -> Option<Duration> {
        self.invited.lock().unwrap().as_ref().and_then(|i| i.until.checked_duration_since(Instant::now()))
    }

    fn invitation(&self) -> Option<String> {
        self.invited.lock().unwrap().as_ref().filter(|i| i.until > Instant::now()).map(|i| i.secret.clone())
    }

    /// Uses the invitation up; None when someone else was faster, or it changed.
    fn accept(&self, secret: &str) -> Option<Approval> {
        self.invited.lock().unwrap().take_if(|i| i.secret == secret && i.until > Instant::now()).map(|i| i.approval)
    }

    /// Ticks the change counter that [`Pairing::subscribe`] watches.
    pub fn notify(&self) { self.changes.send_modify(|v| *v += 1); }

    /// Ticks whenever a pairing request arrives or is answered, or a host calls `notify`.
    pub fn subscribe(&self) -> watch::Receiver<u64> { self.changes.subscribe() }

    pub fn disconnect_peer(&self, fingerprint: &str, reason: &'static [u8]) {
        for (fp, conn) in self.connections.lock().unwrap().values() {
            if fp == fingerprint { conn.close(0u32.into(), reason); }
        }
    }

    /// Closes connection `id` only.
    pub fn disconnect_id(&self, id: u64, reason: &'static [u8]) {
        if let Some((_, conn)) = self.connections.lock().unwrap().get(&id) { conn.close(0u32.into(), reason); }
    }

    pub fn disconnect_all(&self, reason: &'static [u8]) {
        for (_, conn) in self.connections.lock().unwrap().values() { conn.close(0u32.into(), reason); }
    }

    fn connected(&self, id: u64, fingerprint: String, conn: quinn::Connection) -> Connected<'_> {
        self.connections.lock().unwrap().insert(id, (fingerprint, conn));
        Connected(self, id)
    }

    fn reserve(&self, prompt: PairPrompt, ip: IpAddr, now: Instant) -> Result<oneshot::Receiver<Approval>, &'static str> {
        let mut pending = self.pending.lock().unwrap();
        if pending.is_some() { return Err("pairing in progress"); }
        let mut recent = self.attempts.lock().unwrap();
        recent.retain(|_, last| now.saturating_duration_since(*last) < Duration::from_secs(5));
        if recent.contains_key(&ip) { return Err("pairing rate limited; retry in 5 seconds"); }
        recent.insert(ip, now);
        let (tx, rx) = oneshot::channel();
        *pending = Some(Pending { prompt, pin: Some(tx) });
        self.notify();
        Ok(rx)
    }
}

struct Connected<'a>(&'a Pairing, u64);
impl Drop for Connected<'_> {
    fn drop(&mut self) { self.0.connections.lock().unwrap().remove(&self.1); }
}

struct PendingGuard<'a>(&'a Pairing, u64);
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        let mut pending = self.0.pending.lock().unwrap();
        if pending.as_ref().is_some_and(|p| p.prompt.owner == self.1) {
            *pending = None;
            self.0.notify();
        }
    }
}

pub trait Host: Send + Sync + Sized + 'static {
    fn identity(&self) -> &Identity;
    fn name(&self) -> String;
    fn is_trusted(&self, fingerprint: &str) -> bool;
    fn remember(&self, client: PairedClient) -> Result<()>;
    fn remember_peer_certificate(&self, _fingerprint: &str, _certificate_der: &[u8]) -> Result<()> { Ok(()) }
    fn device_permissions(&self, fingerprint: &str) -> Option<Permissions>;
    fn new_device_permissions(&self) -> Permissions;
    fn capabilities(&self) -> DesktopCapabilities;
    fn hardware_video_profiles(&self) -> Option<&[VideoProfile]> { None }
    fn wake_targets(&self) -> Vec<WakeTarget> { Vec::new() }
    /// Whether a network test would disturb a stream (REACH-4).
    fn streaming(&self) -> bool { false }
    fn relay_wake(&self, _fingerprint: &str, _targets: &[WakeTarget]) -> streetlight_proto::control::WakeRelayReply {
        streetlight_proto::control::WakeRelayReply::Denied
    }
    fn sharing_allowed(&self) -> bool { true }
    /// Backends may publish updated grants for an active stream on a desktop ping.
    fn active_access(&self, _owner: u64) -> Option<Permissions> { None }
    fn pairing(&self) -> &Pairing;
    fn apps(&self) -> Vec<AppInfo>;
    fn app_details(&self, _fingerprint: &str) -> Vec<AppDetails> {
        self.apps().into_iter().map(AppDetails::from).collect()
    }
    /// The game running for viewers, for a device allowed to start apps.
    fn app_session(&self, _fingerprint: &str) -> Option<streetlight_proto::control::AppSession> { None }
    /// Quits that game; returns the session as it is afterwards.
    fn quit_app(&self, _fingerprint: &str, _id: &str) -> Option<streetlight_proto::control::AppSession> { None }
    /// A picture for an app this device may see in `app_details`, at most `MAX_APP_ARTWORK`.
    fn app_artwork(&self, _fingerprint: &str, _id: &str) -> Option<Vec<u8>> { None }
    fn start(&self, req: StreamRequest, owner: u64, client: String, fingerprint: &str, peer: std::net::SocketAddr, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)>;
    fn displays(&self) -> Result<DisplayList> { bail!("display selection is not supported") }
    fn start_display(&self, _req: StreamRequest, _target: DisplayTarget, _owner: u64, _client: String, _fingerprint: &str, _peer: std::net::SocketAddr, _caps: &ClientCaps, _access: Permissions) -> Result<(StreamInfo, Permissions)> {
        bail!("display selection is not supported")
    }
    fn start_curtain(&self, _req: StreamRequest, _target: Option<DisplayTarget>, _mode: streetlight_proto::control::CurtainMode, _owner: u64, _client: String, _fingerprint: &str, _peer: std::net::SocketAddr, _caps: &ClientCaps, _access: Permissions) -> Result<(StreamInfo, Permissions)> {
        bail!("curtain mode is not supported")
    }
    /// Backends must check the active owner, epoch and current live grant
    /// at the point of access, not just the permissions sent at stream start.
    fn clipboard(&self, _owner: u64, _fingerprint: &str, _request: ClipboardRequest) -> ClipboardReply {
        ClipboardReply::Unavailable
    }
    fn chat(&self, _owner: u64, _fingerprint: &str, _guest_chat: bool, _request: ChatRequest) -> ChatReply {
        ChatReply::Denied
    }
    fn transfer(&self, _owner: u64, _fingerprint: &str, _request: transfer::Request) -> transfer::Reply {
        transfer::Reply::Failed(transfer::Failure::Denied)
    }
    fn stop(&self, owner: u64);
    fn disconnected(&self, owner: u64) { self.stop(owner); }
    /// The connection timed out or was reset, rather than closed: a dropout.
    fn lost(&self, owner: u64) { self.disconnected(owner); }
    fn start_input_only(&self, _owner: u64, _client: String, _fingerprint: &str, _peer: std::net::SocketAddr) -> Result<(u64, Permissions)> {
        bail!("input-only sessions are not supported")
    }
    fn request_idr(&self, owner: u64);
    fn set_bitrate(&self, owner: u64, kbps: u32);
    fn set_video_quality(&self, _owner: u64, _epoch: u64, _kbps: u32, _fps: u32, _play: bool) {}
    fn accepts_play_probe(&self, _owner: u64) -> bool { false }
    fn resize_display(&self, _owner: u64, _epoch: u64, _width: u32, _height: u32, _peer: std::net::SocketAddr) -> Result<StreamInfo> {
        anyhow::bail!("this host can't resize its displays")
    }
    fn resize_play_video(&self, _owner: u64, _epoch: u64, _width: u32, _height: u32, _peer: std::net::SocketAddr) -> Result<StreamInfo> {
        bail!("play video resize is not supported")
    }
    fn feedback(&self, owner: u64, feedback: Feedback);
    fn spawn_platform_tasks(self: Arc<Self>, connection: quinn::Connection, owner: u64);

    /// DESK-6: send connection `owner` the room as it changes.
    fn follow_viewers(&self, _owner: u64) {}
    /// DESK-15: connection `owner`, the viewer `viewer`, starts or stops saving the stream.
    fn recording(&self, _owner: u64, _viewer: &str, _on: bool) {}
    /// The room as connection `owner` sees it.
    fn viewer_room(&self, _owner: u64) -> ViewerRoom { ViewerRoom::default() }
    /// GAME-13: send connection `owner` who plays, as that changes.
    fn follow_players(&self, _owner: u64) {}
    /// Who plays besides the viewer in control, as connection `owner` sees it.
    fn players(&self, _owner: u64) -> Players { Players::default() }
    /// A watcher asks the viewer in control to play.
    fn ask_to_play(&self, _owner: u64) -> Result<()> { bail!("this host takes controllers from one viewer") }
    /// Connection `owner` lets watcher `id` play, or stops it.
    fn let_play(&self, _owner: u64, _id: u64, _play: bool) -> Result<()> { bail!("this host takes controllers from one viewer") }
    /// GAME-10: turns connection `owner`'s microphone on or off. Whether it's on now.
    fn set_microphone(&self, _owner: u64, _on: bool) -> Result<bool> { bail!("this host has no microphone for viewers") }
    fn has_microphone(&self, _owner: u64) -> bool { false }
    /// Packet `number` of its sound.
    fn microphone(&self, _owner: u64, _number: u32, _opus: &[u8]) {}
    /// The PC's lock as connection `owner` finds it.
    fn pc_lock(&self, _owner: u64) -> PcLock { PcLock::default() }
    /// The stream connection `owner` views, under its own keys.
    fn viewer_stream(&self, _owner: u64) -> Option<StreamInfo> { None }
    /// Asks the viewer in control to let `ask.owner` watch. The answer comes on the receiver.
    fn ask_to_watch(&self, _ask: WatchAsk) -> Result<oneshot::Receiver<WatchAnswer>> {
        bail!("this host takes one viewer at a time")
    }
    /// Stops asking, unanswered.
    fn withdraw(&self, _owner: u64) {}
    /// A watcher asks the viewer in control for control.
    fn ask_control(&self, _owner: u64) -> Result<()> { bail!("this host takes one viewer at a time") }
    /// The viewer in control allows or refuses an ask.
    fn answer_viewer(&self, _owner: u64, _asker: u64, _allow: bool) -> Result<()> { bail!("this host takes one viewer at a time") }
    /// The viewer in control gives control to a watcher.
    fn give_control(&self, _owner: u64, _to: u64) -> Result<()> { bail!("this host takes one viewer at a time") }
}

/// A viewer asking to watch the stream another controls (DESK-6).
pub struct WatchAsk {
    pub owner: u64,
    pub client: String,
    pub fingerprint: String,
    pub peer: std::net::SocketAddr,
    pub caps: ClientCaps,
    pub full_chroma: bool,
    pub request: StreamRequest,
    /// What this connection may have, as for a stream of its own
    pub access: Permissions,
}

/// The stream under the watcher's own keys and what it may do, or why not.
pub type WatchAnswer = std::result::Result<(StreamInfo, Permissions), String>;

pub fn bind(identity: &Identity, port: u16) -> Result<quinn::Endpoint> {
    let cfg = net::desktop_server_config(identity)?;
    let socket = crate::bind_wildcard_udp(port).context("bind QUIC socket")?;
    let runtime = quinn::default_runtime().context("no async runtime for QUIC endpoint")?;
    quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(cfg), socket, runtime)
        .context("bind QUIC endpoint")
}

pub async fn serve<H: Host>(state: Arc<H>, endpoint: quinn::Endpoint) {
    let mut next_id = 1;
    while let Some(incoming) = endpoint.accept().await {
        let (state, id) = (state.clone(), next_id);
        next_id += 1;
        tokio::spawn(async move {
            match incoming.await {
                Ok(conn) => {
                    let remote = conn.remote_address();
                    if let Err(e) = handle(state.clone(), conn.clone(), id).await {
                        // A viewer checking a route closes before Hello; that is not worth a line.
                        let probe = matches!(conn.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(ref c)) if &c.reason[..] == b"probe");
                        if probe { tracing::debug!("{remote}: route probe"); } else { tracing::info!("{remote}: {e:#}"); }
                    }
                    let dropped = matches!(conn.close_reason(), Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset));
                    let _ = tokio::task::spawn_blocking(move || if dropped { state.lost(id) } else { state.disconnected(id) }).await;
                }
                Err(e) => tracing::debug!("QUIC handshake failed: {e}"),
            }
        });
    }
}

pub async fn handle<H: Host>(state: Arc<H>, conn: quinn::Connection, id: u64) -> Result<()> {
    let certificate = net::peer_certificate(&conn).context("client presented no certificate")?;
    let fp = pair::fingerprint(&certificate);
    let fingerprint = pair::fingerprint_hex(&fp);
    let desktop = net::is_desktop(&conn);
    let _connected = state.pairing().connected(id, fingerprint.clone(), conn.clone());
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let Some(ClientMsg::Hello { name, caps }) = net::recv_msg(&mut rx).await? else { bail!("expected Hello") };
    let mut paired = state.is_trusted(&fingerprint);
    if paired && let Err(error) = state.remember_peer_certificate(&fingerprint, &certificate) {
        tracing::debug!(%error, "could not save the paired client's certificate");
    }
    let mut guest = false;
    let mut guest_chat = false;
    net::send_msg(&mut tx, &HostMsg::Welcome { host_name: state.name(), paired, host_version: env!("CARGO_PKG_VERSION").into() }).await?;
    let mut display_selection = false;
    let mut match_layout = false;
    let mut h264_444 = false;
    let mut clipboard = false;
    let mut rich_clipboard = false;
    let mut chat = false;
    let mut files = false;
    let mut encoder_profiles = None;
    let mut app_details = false;
    let mut app_artwork = false;
    let mut app_session = false;
    let mut wake_targets = false;
    let mut wake_relay = false;
    let mut curtain = false;
    let mut input_only = false;
    let mut multi_viewer = false;
    let mut co_op = false;
    let mut lock_notice = false;
    if desktop {
        let s = state.clone();
        let capabilities = tokio::task::spawn_blocking(move || s.capabilities()).await?;
        display_selection = capabilities.extensions.contains(&DISPLAY_SELECTION);
        match_layout = capabilities.extensions.contains(&streetlight_proto::control::MATCH_DISPLAY_LAYOUT);
        h264_444 = capabilities.extensions.contains(&streetlight_proto::control::H264_444);
        clipboard = capabilities.extensions.contains(&TEXT_CLIPBOARD);
        rich_clipboard = clipboard && capabilities.extensions.contains(&RICH_CLIPBOARD);
        chat = capabilities.extensions.contains(&SESSION_CHAT);
        files = capabilities.extensions.contains(&transfer::FILE_TRANSFER);
        app_details = capabilities.extensions.contains(&APP_DETAILS);
        app_artwork = capabilities.extensions.contains(&streetlight_proto::control::APP_ARTWORK);
        app_session = capabilities.extensions.contains(&streetlight_proto::control::APP_SESSION);
        wake_targets = capabilities.extensions.contains(&WAKE_TARGETS);
        wake_relay = capabilities.extensions.contains(&streetlight_proto::control::WAKE_RELAY);
        curtain = capabilities.extensions.contains(&streetlight_proto::control::CURTAIN);
        input_only = capabilities.extensions.contains(&streetlight_proto::control::INPUT_ONLY);
        lock_notice = capabilities.extensions.contains(&LOCK_NOTICE);
        multi_viewer = capabilities.extensions.contains(&MULTI_VIEWER);
        co_op = capabilities.extensions.contains(&CO_OP);
        if capabilities.extensions.contains(&VIDEO_CAPABILITIES) {
            encoder_profiles = state.hardware_video_profiles();
        }
        net::send_msg(&mut tx, &HostMsg::DesktopCapabilities(capabilities)).await?;
    }

    let mut tasks_started = false;
    let mut last_access = None;
    let mut decoder_profiles = Vec::new();
    // Messages are read on their own task, so the loop can also tell a viewer that follows the
    // room what changes in it (DESK-6).
    let (inbox_tx, mut inbox) = tokio::sync::mpsc::channel::<Result<Option<ClientMsg>>>(8);
    let _reader = AbortOnDrop(tokio::spawn(async move {
        loop {
            let msg = net::recv_msg::<ClientMsg>(&mut rx).await;
            let more = matches!(msg, Ok(Some(_)));
            if inbox_tx.send(msg).await.is_err() || !more { break; }
        }
    }));
    let mut changes = state.pairing().subscribe();
    let mut following = false;
    // The lock as this viewer was last told, once it asked to be (DESK-13)
    let mut sent_lock: Option<PcLock> = None;
    // Who plays, likewise (GAME-13)
    let mut sent_players: Option<Players> = None;
    // This viewer's microphone is on, as far as it knows (GAME-10)
    let mut sent_microphone = false;
    let (mut sent_room, mut sent_stream): (Option<ViewerRoom>, Option<[u8; 16]>) = (None, None);
    let offer = move |p: Permissions, guest: bool, guest_chat: bool| p.supported().with_clipboard(p, clipboard && !guest)
        .with_chat(p, chat && (!guest || guest_chat)).with_files(p, files && !guest);
    loop {
        if paired && !tasks_started {
            tasks_started = true;
            state.clone().spawn_platform_tasks(conn.clone(), id);
            let auxiliary = AuxAccess { clipboard: clipboard && !guest, chat: chat && (!guest || guest_chat),
                guest_chat, files: files && !guest, rich_clipboard: rich_clipboard && !guest };
            if auxiliary.clipboard || auxiliary.chat || auxiliary.files {
                tokio::spawn(auxiliary_tasks(state.clone(), conn.clone(), id, fingerprint.clone(), auxiliary));
            }
            let (state, conn) = (state.clone(), conn.clone());
            tokio::spawn(async move {
                while let Ok(d) = conn.read_datagram().await {
                    if streetlight_proto::control::play_probe(&d).is_some() {
                        if state.accepts_play_probe(id) { let _ = conn.send_datagram(d); }
                    } else if let Some((number, opus)) = streetlight_proto::control::microphone_sound(&d) {
                        state.microphone(id, number, opus);
                    } else if let Ok(fb) = streetlight_proto::control::decode::<Feedback>(&d) {
                        state.feedback(id, fb);
                    }
                }
            });
        }
        let msg = tokio::select! {
            msg = inbox.recv() => msg,
            Ok(()) = changes.changed(), if following || sent_lock.is_some() || sent_players.is_some() || sent_microphone => {
                if let Some(sent) = sent_lock.as_mut() {
                    let (state, owner) = (state.clone(), id);
                    let lock = tokio::task::spawn_blocking(move || state.pc_lock(owner)).await?;
                    if *sent != lock {
                        *sent = lock;
                        net::send_msg(&mut tx, &HostMsg::Lock(lock)).await?;
                    }
                }
                if let Some(sent) = sent_players.as_mut() {
                    let players = state.players(id);
                    if *sent != players {
                        *sent = players.clone();
                        net::send_msg(&mut tx, &HostMsg::Players(players)).await?;
                    }
                }
                if sent_microphone {
                    // Not while it's being turned on or off, on a thread that may wait.
                    let (state, owner) = (state.clone(), id);
                    if !tokio::task::spawn_blocking(move || state.has_microphone(owner)).await? {
                        sent_microphone = false;
                        net::send_msg(&mut tx, &HostMsg::Microphone(false)).await?;
                    }
                }
                if !following { continue; }
                // The stream under new keys, or its end; what this viewer may do; the room.
                match (state.viewer_stream(id), sent_stream) {
                    (Some(info), sent) if sent != Some(info.token) => {
                        sent_stream = Some(info.token);
                        net::send_msg(&mut tx, &HostMsg::StreamStarted(info)).await?;
                    }
                    (None, Some(_)) => {
                        (sent_stream, last_access) = (None, None);
                        net::send_msg(&mut tx, &HostMsg::StreamStopped { reason: "the stream ended".into() }).await?;
                    }
                    _ => {}
                }
                if let Some(granted) = state.active_access(id).map(|p| offer(p, guest, guest_chat))
                    && last_access.is_some() && last_access != Some(granted) {
                    last_access = Some(granted);
                    net::send_msg(&mut tx, &HostMsg::SessionAccess(granted)).await?;
                }
                let room = state.viewer_room(id);
                if sent_room.as_ref() != Some(&room) {
                    sent_room = Some(room.clone());
                    net::send_msg(&mut tx, &HostMsg::Viewers(room)).await?;
                }
                continue;
            }
        };
        let Some(msg) = msg.transpose()?.flatten() else { return Ok(()) };
        if paired && !guest && !state.is_trusted(&fingerprint) {
            conn.close(0u32.into(), b"access revoked");
            return Ok(());
        }
        let response = match msg {
            ClientMsg::Ping { client_us } => {
                if desktop && last_access.is_some() && let Some(granted) = state.active_access(id) {
                    let granted = offer(granted, guest, guest_chat);
                    if last_access != Some(granted) {
                        last_access = Some(granted);
                        net::send_msg(&mut tx, &HostMsg::SessionAccess(granted)).await?;
                    }
                }
                HostMsg::Pong { client_us, host_us: streetlight_proto::now_us() }
            }
            ClientMsg::PairStart { .. } | ClientMsg::PairInvited { .. } | ClientMsg::Start(_) | ClientMsg::StartDisplay(..) | ClientMsg::StartCurtain(..) | ClientMsg::StartInputOnly | ClientMsg::ListDisplays if !state.sharing_allowed() => HostMsg::Error("sharing is paused on the host".into()),
            ClientMsg::PairStart { client_name, spake } if !paired => {
                let prompt = PairPrompt { owner: id, client_name, fingerprint: fingerprint.clone() };
                if let Some(grant) = pair_client(&*state, &conn, &mut tx, &mut inbox, prompt, &certificate, &spake).await? {
                    paired = true;
                    guest = !grant.remember;
                    guest_chat = chat && grant.guest_chat;
                }
                continue;
            }
            ClientMsg::PairInvited { client_name, spake } if !paired => {
                let prompt = PairPrompt { owner: id, client_name, fingerprint: fingerprint.clone() };
                let Some(secret) = state.pairing().invitation() else {
                    net::send_msg(&mut tx, &HostMsg::Error("this pairing code was used or is too old; show a new one on the host".into())).await?;
                    continue;
                };
                if let Some(grant) = finish_pairing(&*state, &mut tx, &mut inbox, prompt, &certificate, &spake, &secret, || state.pairing().accept(&secret)).await? {
                    paired = true;
                    guest = !grant.remember;
                    guest_chat = chat && grant.guest_chat;
                    state.pairing().notify();
                }
                continue;
            }
            _ if !paired => HostMsg::Error("not paired".into()),
            ClientMsg::ListWakeTargets if wake_targets && !guest
                && state.device_permissions(&fingerprint).is_some_and(|access| access.view) =>
                    HostMsg::WakeTargets(state.wake_targets().iter().copied().filter(WakeTarget::valid).take(16).collect()),
            ClientMsg::ListWakeTargets => HostMsg::Error("wake addresses are unavailable".into()),
            ClientMsg::ListRoutes if !guest && state.device_permissions(&fingerprint).is_some_and(|access| access.view) =>
                HostMsg::Routes(tokio::task::spawn_blocking(streetlight_proto::routes::own).await?.unwrap_or_else(|error| {
                    tracing::warn!("could not read this computer's addresses: {error}");
                    Vec::new()
                })),
            ClientMsg::ListRoutes => HostMsg::Error("this host's addresses are unavailable".into()),
            ClientMsg::TestNetwork { .. } if state.streaming() => HostMsg::Error("the network can't be tested while something streams from this host".into()),
            ClientMsg::TestNetwork { run, kbps } => {
                let (sent, size) = send_test(&conn, run, kbps).await;
                HostMsg::NetworkTest { sent, size }
            }
            ClientMsg::RelayWake(targets) if wake_relay && !guest => {
                let (state, fingerprint) = (state.clone(), fingerprint.clone());
                let reply = tokio::task::spawn_blocking(move || state.relay_wake(&fingerprint, &targets)).await?;
                HostMsg::WakeRelayResult(reply)
            }
            ClientMsg::RelayWake(_) => HostMsg::WakeRelayResult(streetlight_proto::control::WakeRelayReply::Denied),
            ClientMsg::AppSession | ClientMsg::QuitApp(_) if !app_session => HostMsg::Error("app sessions are unavailable".into()),
            ClientMsg::AppSession | ClientMsg::QuitApp(_) => {
                let (state, fingerprint) = (state.clone(), if guest { String::new() } else { fingerprint.clone() });
                let session = tokio::task::spawn_blocking(move || match msg {
                    ClientMsg::QuitApp(id) => state.quit_app(&fingerprint, &id),
                    _ => state.app_session(&fingerprint),
                }).await?;
                HostMsg::AppSession(session)
            }
            ClientMsg::AppArtwork(_) if !app_artwork => HostMsg::Error("app artwork is unavailable".into()),
            ClientMsg::AppArtwork(id) => {
                let (state, fingerprint, wanted) = (state.clone(), fingerprint.clone(), id.clone());
                let image = tokio::task::spawn_blocking(move ||
                    state.app_artwork(if guest { "" } else { &fingerprint }, &wanted)).await?;
                let image = image.filter(|image| image.len() <= streetlight_proto::control::MAX_APP_ARTWORK);
                HostMsg::AppArtwork(streetlight_proto::control::AppArtwork { id, image })
            }
            ClientMsg::ListAppDetails if !app_details => HostMsg::Error("app details are unavailable".into()),
            ClientMsg::ListApps | ClientMsg::ListAppDetails => {
                let (state, fingerprint) = (state.clone(), fingerprint.clone());
                let apps = tokio::task::spawn_blocking(move ||
                    state.app_details(if guest { "" } else { &fingerprint })).await?;
                if matches!(msg, ClientMsg::ListAppDetails) { HostMsg::AppDetails(apps) }
                else { HostMsg::Apps(apps.into_iter().map(AppInfo::from).collect()) }
            }
            ClientMsg::VideoCapabilities(profiles) => match encoder_profiles {
                Some(available) if profiles.len() <= VideoProfile::ALL.len() => {
                    decoder_profiles = profiles;
                    HostMsg::VideoCapabilities(available.to_vec())
                }
                _ => HostMsg::Error("hardware codec capabilities are unavailable or invalid".into()),
            },
            ClientMsg::StartCurtain(..) if !curtain => HostMsg::Error("curtain mode is not supported".into()),
            ClientMsg::StartCurtain(..) if guest => HostMsg::Error("guests are not allowed to use the privacy screen".into()),
            ClientMsg::ListDisplays if !display_selection => HostMsg::Error("display selection is not supported".into()),
            ClientMsg::ListDisplays => {
                if !guest && !state.device_permissions(&fingerprint).is_some_and(|p| p.view) {
                    HostMsg::Error("this device is not allowed to view the desktop".into())
                } else {
                    let s = state.clone();
                    match tokio::task::spawn_blocking(move || s.displays()).await? {
                        Ok(displays) => HostMsg::Displays(displays),
                        Err(e) => HostMsg::Error(format!("{e:#}")),
                    }
                }
            }
            msg @ (ClientMsg::Start(_) | ClientMsg::StartDisplay(..) | ClientMsg::StartCurtain(..)) => {
                let (req, target, curtain) = match msg {
                    ClientMsg::Start(req) => (req, None, None),
                    ClientMsg::StartDisplay(req, target) => (req, Some(target), None),
                    ClientMsg::StartCurtain(req, target, mode) => (req, target, Some(mode)),
                    _ => unreachable!(),
                };
                let unavailable = match &target {
                    _ if req.codec == Codec::H264444 && !h264_444 => Some("H.264 4:4:4 is not supported"),
                    Some(DisplayTarget::Match(_)) if !match_layout => Some("matching the viewer's display layout is not supported"),
                    Some(DisplayTarget::Display(_) | DisplayTarget::All) if !display_selection => Some("display selection is not supported"),
                    _ => None,
                };
                if let Some(reason) = unavailable {
                    net::send_msg(&mut tx, &HostMsg::Error(reason.into())).await?;
                    continue;
                }
                let (s, client, fingerprint, mut caps) = (state.clone(), name.clone(), fingerprint.clone(), caps.clone());
                let available = |p: Permissions| p.supported().with_clipboard(p, clipboard && !guest)
                    .with_chat(p, chat && (!guest || guest_chat)).with_files(p, files && !guest);
                let access = if guest { Permissions { chat: guest_chat, ..Permissions::basic(true, false, false) } } else {
                    s.device_permissions(&fingerprint).unwrap_or_default().supported()
                };
                let access = available(access);
                if !access.view {
                    net::send_msg(&mut tx, &HostMsg::Error("this device is not allowed to view the desktop".into())).await?;
                    continue;
                }
                if let Some(encoder_profiles) = encoder_profiles.filter(|_| req.codec == Codec::Auto) {
                    let common = common_sdr(encoder_profiles, &decoder_profiles, req.color.bit_depth());
                    caps.codecs.retain(|codec| common.iter().any(|profile| profile.codec() == *codec));
                    if caps.codecs.is_empty() {
                        net::send_msg(&mut tx, &HostMsg::Error("no shared hardware codec; choose a codec explicitly to allow software".into())).await?;
                        continue;
                    }
                }
                let peer = conn.remote_address();
                match tokio::task::spawn_blocking(move || match (curtain, target) {
                    (Some(mode), target) => s.start_curtain(req, target, mode, id, client, &fingerprint, peer, &caps, access),
                    (None, Some(target)) => s.start_display(req, target, id, client, &fingerprint, peer, &caps, access),
                    (None, None) => s.start(req, id, client, &fingerprint, peer, &caps, access),
                }).await? {
                    Ok((info, granted)) => {
                        if desktop {
                            let granted = available(granted);
                            last_access = Some(granted);
                            net::send_msg(&mut tx, &HostMsg::SessionAccess(granted)).await?;
                        }
                        sent_stream = Some(info.token);
                        HostMsg::StreamStarted(info)
                    }
                    Err(e) => { tracing::warn!("stream start: {e:#}"); HostMsg::Error(format!("{e:#}")) }
                }
            }
            ClientMsg::StartInputOnly if !input_only => HostMsg::Error("input-only sessions are not supported".into()),
            ClientMsg::StartInputOnly if guest => HostMsg::Error("guests are not allowed to start input-only sessions".into()),
            ClientMsg::StartInputOnly => {
                let (s, client, fingerprint, peer) = (state.clone(), name.clone(), fingerprint.clone(), conn.remote_address());
                match tokio::task::spawn_blocking(move || s.start_input_only(id, client, &fingerprint, peer)).await? {
                    Ok((epoch, granted)) => {
                        let granted = granted.supported().with_clipboard(granted, clipboard);
                        last_access = Some(granted);
                        net::send_msg(&mut tx, &HostMsg::SessionAccess(granted)).await?;
                        HostMsg::InputOnlyStarted { epoch }
                    }
                    Err(error) => HostMsg::Error(format!("{error:#}")),
                }
            }
            ClientMsg::Stop => {
                let s = state.clone();
                tokio::task::spawn_blocking(move || s.stop(id)).await?;
                (last_access, sent_stream) = (None, None);
                HostMsg::StreamStopped { reason: "client request".into() }
            }
            ClientMsg::RequestIdr => { state.request_idr(id); continue; }
            ClientMsg::SetBitrate { kbps } => { state.set_bitrate(id, kbps); continue; }
            ClientMsg::SetVideoQuality { epoch, bitrate_kbps, fps } => {
                state.set_video_quality(id, epoch, bitrate_kbps, fps, false);
                continue;
            }
            ClientMsg::SetPlayVideoQuality { epoch, bitrate_kbps, fps } => {
                state.set_video_quality(id, epoch, bitrate_kbps, fps, true);
                continue;
            }
            ClientMsg::ResizePlayVideo { epoch, width, height } => {
                let (state, peer) = (state.clone(), conn.remote_address());
                match tokio::task::spawn_blocking(move || state.resize_play_video(id, epoch, width, height, peer)).await? {
                    Ok(info) => { sent_stream = Some(info.token); HostMsg::StreamStarted(info) }
                    Err(error) => HostMsg::Error(format!("{error:#}")),
                }
            }
            ClientMsg::ResizeDisplay { epoch, width, height } => {
                let (state, peer) = (state.clone(), conn.remote_address());
                match tokio::task::spawn_blocking(move || state.resize_display(id, epoch, width, height, peer)).await? {
                    Ok(info) => { sent_stream = Some(info.token); HostMsg::StreamStarted(info) }
                    Err(error) => HostMsg::Error(format!("{error:#}")),
                }
            }
            ClientMsg::FollowViewers | ClientMsg::Watch { .. } | ClientMsg::AskControl | ClientMsg::AnswerViewer { .. }
                | ClientMsg::GiveControl { .. } if !multi_viewer => HostMsg::Error("this host takes one viewer at a time".into()),
            ClientMsg::Recording(on) => {
                state.recording(id, &name, on);
                continue;
            }
            ClientMsg::FollowLock if !lock_notice => HostMsg::Error("this host doesn't tell of its lock".into()),
            ClientMsg::FollowLock => {
                let (state, owner) = (state.clone(), id);
                let lock = tokio::task::spawn_blocking(move || state.pc_lock(owner)).await?;
                sent_lock = Some(lock);
                HostMsg::Lock(lock)
            }
            ClientMsg::FollowPlayers | ClientMsg::AskToPlay | ClientMsg::LetPlay { .. } if !co_op =>
                HostMsg::Error("this host takes controllers from one viewer".into()),
            ClientMsg::FollowPlayers | ClientMsg::AskToPlay | ClientMsg::LetPlay { .. } => {
                let s = state.clone();
                let done = tokio::task::spawn_blocking(move || match msg {
                    ClientMsg::AskToPlay => s.ask_to_play(id),
                    ClientMsg::LetPlay { id: player, play } => s.let_play(id, player, play),
                    _ => { s.follow_players(id); Ok(()) }
                }).await?;
                match done {
                    Ok(()) => {
                        let players = state.players(id);
                        sent_players = Some(players.clone());
                        HostMsg::Players(players)
                    }
                    Err(error) => HostMsg::Error(format!("{error:#}")),
                }
            }
            ClientMsg::Microphone(on) => {
                let s = state.clone();
                match tokio::task::spawn_blocking(move || s.set_microphone(id, on)).await? {
                    Ok(on) => { sent_microphone = on; HostMsg::Microphone(on) }
                    Err(error) => { sent_microphone = false; HostMsg::Error(format!("{error:#}")) }
                }
            }
            ClientMsg::FollowViewers => {
                following = true;
                state.follow_viewers(id);
                let room = state.viewer_room(id);
                sent_room = Some(room.clone());
                HostMsg::Viewers(room)
            }
            ClientMsg::Watch { request, full_chroma } => {
                following = true;
                state.follow_viewers(id);
                let access = if guest { Permissions { chat: guest_chat, ..Permissions::basic(true, false, false) } } else {
                    state.device_permissions(&fingerprint).unwrap_or_default().supported()
                };
                let access = offer(access, guest, guest_chat);
                if !access.view {
                    net::send_msg(&mut tx, &HostMsg::Error("this device is not allowed to view the desktop".into())).await?;
                    continue;
                }
                let ask = WatchAsk { owner: id, client: name.clone(), fingerprint: fingerprint.clone(), peer: conn.remote_address(),
                    caps: caps.clone(), full_chroma: full_chroma && h264_444, request, access };
                match state.ask_to_watch(ask) {
                    Err(error) => HostMsg::Error(format!("{error:#}")),
                    Ok(mut answer) => {
                        // The viewer in control has a minute to answer.
                        let answered = tokio::select! {
                            answered = tokio::time::timeout(Duration::from_secs(60), &mut answer) => answered,
                            _ = conn.closed() => return Ok(()),
                        };
                        let answered = match answered {
                            Ok(answered) => answered.unwrap_or_else(|_| Err("the stream ended".into())),
                            Err(_) => {
                                state.withdraw(id);
                                answer.try_recv().unwrap_or_else(|_| Err("the viewer in control didn't answer".into()))
                            }
                        };
                        match answered {
                            Ok((info, granted)) => {
                                let granted = offer(granted, guest, guest_chat);
                                last_access = Some(granted);
                                sent_stream = Some(info.token);
                                net::send_msg(&mut tx, &HostMsg::SessionAccess(granted)).await?;
                                HostMsg::StreamStarted(info)
                            }
                            Err(reason) => HostMsg::Error(reason),
                        }
                    }
                }
            }
            ClientMsg::AskControl | ClientMsg::AnswerViewer { .. } | ClientMsg::GiveControl { .. } => {
                let s = state.clone();
                let done = tokio::task::spawn_blocking(move || match msg {
                    ClientMsg::AskControl => s.ask_control(id),
                    ClientMsg::AnswerViewer { id: asker, allow } => s.answer_viewer(id, asker, allow),
                    ClientMsg::GiveControl { id: to } => s.give_control(id, to),
                    _ => unreachable!(),
                }).await?;
                match done {
                    Ok(()) => {
                        let room = state.viewer_room(id);
                        sent_room = Some(room.clone());
                        HostMsg::Viewers(room)
                    }
                    Err(error) => HostMsg::Error(format!("{error:#}")),
                }
            }
            _ => continue,
        };
        net::send_msg(&mut tx, &response).await?;
    }
}


/// Ends a task when its owner goes.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) { self.0.abort(); }
}

#[derive(Clone, Copy)]
struct AuxAccess { clipboard: bool, chat: bool, guest_chat: bool, files: bool, rich_clipboard: bool }

async fn auxiliary_tasks<H: Host>(
    state: Arc<H>, conn: quinn::Connection, owner: u64, fingerprint: String, access: AuxAccess,
) {
    // A clipboard provider can wait on the desktop. Keep chat and the other
    // QUIC lanes independent, with a small total limit per paired peer.
    let lanes = Arc::new(Semaphore::new(4));
    let clipboard = Arc::new(Semaphore::new(1));
    let file_lane = Arc::new(Semaphore::new(1));
    while let Ok(permit) = lanes.clone().acquire_owned().await {
        let Ok((mut tx, mut rx)) = conn.accept_bi().await else { break };
        let (state, conn, fingerprint, clipboard) = (state.clone(), conn.clone(), fingerprint.clone(), clipboard.clone());
        let file_lane = file_lane.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let rich_allowed = access.rich_clipboard && state.device_permissions(&fingerprint)
                .is_some_and(|p| p.view && (p.clipboard_read || p.clipboard_write));
            let frame = tokio::time::timeout(Duration::from_secs(2), async {
                let frame = net::recv_aux_frame(&mut rx, MAX_CLIPBOARD_MESSAGE.max(MAX_CHAT_MESSAGE)
                    .max(if access.files { transfer::MAX_FRAME } else { 0 }), rich_allowed).await?;
                rx.read_to_end(0).await?;
                anyhow::Ok(frame)
            }).await;
            let Ok(Ok(Some(frame))) = frame else { return };
            if let Some(payload) = frame.strip_prefix(CHAT_TAG) {
                if !access.chat || frame.len() > MAX_CHAT_MESSAGE { return; }
                let Ok(request) = streetlight_proto::control::decode::<ChatRequest>(payload) else { return };
                let allowed = || state.sharing_allowed() && conn.close_reason().is_none()
                    && (access.guest_chat || state.device_permissions(&fingerprint).is_some_and(|p| p.view && p.chat));
                let reply = if !allowed() {
                    ChatReply::Denied
                } else if matches!(&request.action, ChatAction::Post(text) if !valid_chat_text(text)) {
                    ChatReply::InvalidText
                } else {
                    let host = state.clone();
                    let fp = fingerprint.clone();
                    tokio::task::spawn_blocking(move || host.chat(owner, &fp, access.guest_chat, request))
                        .await.unwrap_or(ChatReply::Denied)
                };
                let reply = if allowed() { reply } else { ChatReply::Denied };
                send_aux(&mut tx, &reply).await;
            } else if let Some(payload) = frame.strip_prefix(transfer::FILE_TAG) {
                if !access.files || frame.len() > transfer::MAX_FRAME { return; }
                let Ok(request) = streetlight_proto::control::decode::<transfer::Request>(payload) else { return };
                let _ = tx.set_priority(-10);
                let Ok(_file_lane) = file_lane.try_acquire() else {
                    send_aux(&mut tx, &transfer::Reply::Failed(transfer::Failure::Busy)).await;
                    return;
                };
                let direction = request.action.direction();
                let allowed = || state.sharing_allowed() && conn.close_reason().is_none() &&
                    state.device_permissions(&fingerprint).is_some_and(|p| direction.allowed(p));
                let mut reply = transfer::Reply::Failed(transfer::Failure::Denied);
                if allowed() {
                    let host = state.clone();
                    let fp = fingerprint.clone();
                    reply = tokio::task::spawn_blocking(move || host.transfer(owner, &fp, request))
                        .await.unwrap_or(transfer::Reply::Failed(transfer::Failure::Io));
                    if !allowed() { reply = transfer::Reply::Failed(transfer::Failure::Denied); }
                }
                send_aux(&mut tx, &reply).await;
            } else if access.clipboard {
                let rich = frame.strip_prefix(RICH_CLIPBOARD_TAG);
                let (tag, payload) = match rich {
                    Some(payload) if access.rich_clipboard => (RICH_CLIPBOARD_TAG, payload),
                    None if frame.len() <= MAX_CLIPBOARD_MESSAGE => (&[][..], &frame[..]),
                    _ => return,
                };
                let Ok(request) = streetlight_proto::control::decode::<ClipboardRequest>(payload) else { return };
                if request.action.is_rich() != rich.is_some() { return; }
                let Ok(_clipboard) = clipboard.try_acquire() else {
                    send_clipboard(&mut tx, tag, &ClipboardReply::Unavailable).await;
                    return;
                };
                let reply = if !state.sharing_allowed() || !state.device_permissions(&fingerprint)
                    .is_some_and(|p| request.action.allowed(p)) || conn.close_reason().is_some() {
                    ClipboardReply::Denied
                } else if let Some(error) = request.action.validation_error() {
                    error
                } else {
                    let state = state.clone();
                    let fingerprint = fingerprint.clone();
                    tokio::task::spawn_blocking(move || state.clipboard(owner, &fingerprint, request))
                        .await.unwrap_or(ClipboardReply::Unavailable)
                };
                let reply = reply.validated();
                let reply = if matches!(reply, ClipboardReply::Text(_) | ClipboardReply::Content(_) | ClipboardReply::Unchanged) && (!state.sharing_allowed()
                    || !state.device_permissions(&fingerprint).is_some_and(|p| p.view && p.clipboard_read)
                    || conn.close_reason().is_some()) { ClipboardReply::Denied } else { reply };
                send_clipboard(&mut tx, tag, &reply).await;
            }
        });
    }
}

async fn send_clipboard(tx: &mut quinn::SendStream, tag: &[u8], reply: &ClipboardReply) {
    if tag.is_empty() {
        send_aux(tx, reply).await;
        return;
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        net::send_tagged_msg(tx, tag, reply).await?;
        tx.finish()?;
        anyhow::Ok(())
    }).await;
}

async fn send_aux<T: Serialize>(tx: &mut quinn::SendStream, reply: &T) {
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        net::send_msg(tx, reply).await?;
        tx.finish()?;
        anyhow::Ok(())
    }).await;
}

async fn pair_client<H: Host>(state: &H, conn: &quinn::Connection, tx: &mut quinn::SendStream,
    inbox: &mut tokio::sync::mpsc::Receiver<Result<Option<ClientMsg>>>, prompt: PairPrompt, certificate: &[u8], spake: &[u8]) -> Result<Option<PairGrant>> {
    let pairing = state.pairing();
    let channel = match pairing.reserve(prompt.clone(), conn.remote_address().ip().to_canonical(), Instant::now()) {
        Ok(channel) => channel,
        Err(e) => { net::send_msg(tx, &HostMsg::Error(e.into())).await?; return Ok(None); }
    };
    let _pending = PendingGuard(pairing, prompt.owner);
    tracing::info!(client = %prompt.client_name, "pairing awaiting local approval");
    net::send_msg(tx, &HostMsg::PairAwaitingPin).await?;
    let pin = tokio::select! {
        pin = tokio::time::timeout(Duration::from_secs(300), channel) => pin,
        _ = conn.closed() => return Ok(None),
    };
    let approval = match pin {
        Ok(Ok(approval)) => approval,
        other => {
            let response = if other.is_err() { HostMsg::Error("pairing PIN expired".into()) }
                else { HostMsg::PairResult { ok: false, mac: vec![] } };
            net::send_msg(tx, &response).await?;
            return Ok(None);
        }
    };
    let pin = approval.pin.clone();
    finish_pairing(state, tx, inbox, prompt, certificate, spake, &pin, || Some(approval)).await
}

/// The exchange once the host knows the PIN or secret. `approve` is asked after the viewer has shown
/// that it knows it too.
#[allow(clippy::too_many_arguments)]
async fn finish_pairing<H: Host>(state: &H, tx: &mut quinn::SendStream, inbox: &mut tokio::sync::mpsc::Receiver<Result<Option<ClientMsg>>>,
    prompt: PairPrompt, certificate: &[u8], spake: &[u8], secret: &str, approve: impl FnOnce() -> Option<Approval>) -> Result<Option<PairGrant>> {
    let (side, spake_b) = PairSide::host(secret);
    net::send_msg(tx, &HostMsg::PairSpake { spake: spake_b }).await?;
    let confirm = tokio::time::timeout(Duration::from_secs(10), inbox.recv()).await.context("pair confirmation timed out")?;
    let Some(ClientMsg::PairConfirm { mac }) = confirm.transpose()?.flatten() else { bail!("expected PairConfirm") };
    let peer_fp = &pair::fingerprint(certificate);
    let host_fp = state.identity().fingerprint();
    let key = side.finish(spake).filter(|k| k.verify(pair::CLIENT_ID, peer_fp, &host_fp, &mac));
    if let Some((key, approval)) = key.and_then(|key| Some((key, approve()?))) {
        if approval.remember {
            let mut permissions = state.new_device_permissions();
            if let Some(control) = approval.control { permissions.control = control; }
            let paired_at = crate::history::now();
            state.remember(PairedClient { name: prompt.client_name, fingerprint: prompt.fingerprint,
                certificate_der: certificate.to_vec(),
                paired_at, expires_at: approval.keep_secs.map(|secs| paired_at.saturating_add(secs)),
                permissions: permissions.supported(), gamepad: false, apps: false, wake: false, curtain: false, unlock: false, microphone: false })?;
        }
        net::send_msg(tx, &HostMsg::PairResult { ok: true, mac: key.mac(pair::HOST_ID, peer_fp, &host_fp) }).await?;
        Ok(Some(PairGrant { remember: approval.remember, guest_chat: approval.guest_chat }))
    } else {
        net::send_msg(tx, &HostMsg::PairResult { ok: false, mac: vec![] }).await?;
        Ok(None)
    }
}

pub fn negotiate_codec(requested: Codec, client: &[Codec], host: &[Codec]) -> Result<Codec> {
    let auto = [Codec::Av1, Codec::Hevc, Codec::H264];
    let candidates = if requested == Codec::Auto { &auto[..] } else { std::slice::from_ref(&requested) };
    candidates.iter().copied().find(|codec| client.contains(codec) && host.contains(codec))
        .with_context(|| format!("no shared codec for {requested:?} (host {host:?}, viewer {client:?})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_never_applies_an_approval_to_a_different_request() {
        let p = Pairing::new(watch::channel(0).0);
        let ip = "127.0.0.1".parse().unwrap();
        let now = Instant::now();
        let prompt = |owner| PairPrompt { owner, client_name: "client".into(), fingerprint: owner.to_string() };
        let mut first = p.reserve(prompt(1), ip, now).unwrap();
        assert!(!p.respond(Some(2), Some("1234".into())));
        assert!(!p.respond(Some(1), Some("𐒠𐒡𐒢𐒣".into())));
        assert!(p.respond(Some(1), None));
        assert!(matches!(first.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
        drop(PendingGuard(&p, 1));
        assert!(p.reserve(prompt(2), ip, now).is_err());
        let mut second = p.reserve(prompt(2), ip, now + Duration::from_secs(5)).unwrap();
        assert!(!p.respond(Some(1), Some("1234".into())));
        assert!(p.respond(Some(2), Some("4321".into())));
        assert_eq!(second.try_recv().unwrap().pin, "4321");
    }
}
