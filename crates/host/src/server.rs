//! QUIC control server: pairing, session lifecycle, input and feedback.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use streetlight_proto::control::{self, AppInfo, Codec, ColorSpace, DesktopCapabilities, DisplayList, DisplayTarget, DISPLAY_SELECTION, Feedback, InputEvent, Permissions, StreamInfo, StreamRequest};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::pair;
use streetlight_proto::transfer::{self, Direction, FILE_TRANSFER};
use streetlight_proto::control::{ChatAuthor, ChatReply, ChatRequest, ClipboardReply, ClipboardRequest, RICH_CLIPBOARD, SEALED_PROBE, SESSION_CHAT, TEXT_CLIPBOARD};
use tokio::sync::watch;
use streetlight_host_core::control::{self as hostwire, Host, Pairing, negotiate_codec};
use streetlight_host_core::chat::{ChatRoom, LocalRequest as LocalChat};
use streetlight_host_core::transfer::SessionFiles;

use crate::capture::portal;
use crate::capture::virtual_output::{CursorMode, Source};
use crate::config::{Compositor, PairedClient, Settings, Trust};
use crate::encode::EncoderConfig;
use crate::media::{MediaMsg, MediaServer, SessionKeys};
use crate::video::{VideoConfig, VideoPipeline};
use crate::{adaptive, audio, input};

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Status {
    pub streaming: bool,
    pub client: Option<String>,
    pub client_fingerprint: Option<String>,
    pub permissions: Option<Permissions>,
    pub chat_room: Option<String>,
    pub files_room: Option<String>,
    /// Exact virtual-output name (without KWin’s Virtual- prefix), for diagnostics.
    pub output_name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: Option<String>,
    pub bitrate_kbps: u32,
    pub last_feedback: Option<FeedbackView>,
    pub app_id: Option<String>,
    pub app_pid: Option<u32>,
    pub app_running: bool,
    /// "kwin" or "gamescope": where the app runs
    pub compositor: Option<String>,
    /// The PipeWire node of the app's gamescope
    pub gamescope_node: Option<u32>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct FeedbackView {
    pub last_frame: u32,
    pub idr_requests: u32,
    pub frames_lost: u32,
    pub frames_recovered: u32,
    pub decode_us_avg: u32,
    pub present_us_avg: u32,
    pub rtt_us: u32,
}

pub struct AppState {
    pub identity: Identity,
    pub settings: Mutex<Settings>,
    pub trust: Mutex<Trust>,
    pub pairing: Arc<Pairing>,
    pub status: Mutex<Status>,
    pub media: MediaServer,
    session: Mutex<Option<Session>>,
    session_gate: Mutex<()>,
    session_owner: Mutex<u64>,
    pub status_tx: watch::Sender<u64>,
    pub output_target: input::SharedTarget,
    pub sharing: AtomicBool,
    file_picker: AtomicBool,
    input_delivery: tokio::sync::Mutex<InputDelivery>,
    portal: Option<portal::Support>,
    clipboard: Option<crate::clipboard::DesktopClipboard>,
}

#[derive(Default)]
struct InputDelivery {
    injector: Option<(u64, u64, input::Injector)>,
    portal: Option<PortalHeld>,
}

struct PortalHeld {
    owner: u64,
    epoch: u64,
    input: Arc<portal::RemoteInput>,
    keys: BTreeSet<u16>,
    buttons: Vec<control::MouseButton>,
}

impl PortalHeld {
    fn record(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Key { code, down: true } => { self.keys.insert(*code); }
            InputEvent::Key { code, down: false } => { self.keys.remove(code); }
            InputEvent::MouseButton { button, down: true } if !self.buttons.contains(button) => self.buttons.push(*button),
            InputEvent::MouseButton { button, down: false } => self.buttons.retain(|b| b != button),
            _ => {}
        }
    }

    async fn release(&mut self) -> Result<()> {
        while let Some(code) = self.keys.first().copied() {
            self.input.send(InputEvent::Key { code, down: false }).await?;
            self.keys.remove(&code);
        }
        while let Some(button) = self.buttons.last().copied() {
            self.input.send(InputEvent::MouseButton { button, down: false }).await?;
            self.buttons.pop();
        }
        Ok(())
    }
}

pub(crate) struct LocalFilePicker(Arc<AppState>);

impl Drop for LocalFilePicker {
    fn drop(&mut self) {
        self.0.file_picker.store(false, Ordering::Release);
        self.0.notify();
    }
}

struct Session {
    control: bool,
    chat: ChatRoom,
    files: Arc<SessionFiles>,
    fingerprint: String,
    app: Option<crate::app::RunningApp>,
    /// Moves the app's windows onto the stream's monitor; unloaded with
    /// the session
    _placement: Option<crate::placement::Placement>,
    video: VideoPipeline,
    _audio: Option<audio::AudioCapture>,
    adaptive: adaptive::Controller,
    adapt_enabled: bool,
    cursor_metadata: bool,
    /// For a gamescope stream, the pointer viewers draw (G5)
    drawn_pointer: Option<(input::SharedPointer, (u32, u32))>,
    cursor_epoch: u64,
    scoped: bool,
    _portal: Option<portal::Lease>,
}

impl AppState {
    pub fn new(identity: Identity, settings: Settings, media: MediaServer) -> Arc<Self> {
        Self::with_trust(identity, settings, media, Trust::load(), None)
    }

    pub fn new_portal(identity: Identity, settings: Settings, media: MediaServer, support: portal::Support) -> Arc<Self> {
        Self::with_trust(identity, settings, media, Trust::load(), Some(support))
    }

    fn with_trust(identity: Identity, settings: Settings, media: MediaServer, trust: Trust, portal: Option<portal::Support>) -> Arc<Self> {
        let status_tx = watch::channel(0).0;
        let clipboard = if portal.is_none() { crate::clipboard::DesktopClipboard::probe() } else { None };
        Arc::new(Self {
            identity,
            settings: Mutex::new(settings),
            trust: Mutex::new(trust),
            pairing: Arc::new(Pairing::new(status_tx.clone())),
            status: Mutex::new(Status::default()),
            media,
            session: Mutex::new(None),
            session_gate: Mutex::new(()),
            session_owner: Mutex::new(0),
            status_tx,
            output_target: Default::default(),
            portal,
            clipboard,
            sharing: AtomicBool::new(true), // The Linux host was explicitly started by the user.
            file_picker: AtomicBool::new(false),
            input_delivery: Default::default(),
        })
    }

    pub fn notify(&self) {
        self.status_tx.send_modify(|v| *v += 1);
    }

    pub fn clipboard_available(&self) -> bool { self.clipboard.is_some() }

    /// The desktop file picker is local consent, not a target for relayed input.
    /// Drain any in-flight delivery and release held inputs before opening it.
    pub(crate) async fn begin_file_picker(self: &Arc<Self>) -> std::result::Result<LocalFilePicker, transfer::Failure> {
        use transfer::Failure;
        self.file_picker.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).map_err(|_| Failure::Busy)?;
        let picker = LocalFilePicker(self.clone());
        let mut delivery = self.input_delivery.lock().await;
        delivery.injector.take();
        if let Some(portal) = delivery.portal.as_mut() {
            let current_epoch = self.session.lock().unwrap().as_ref().map(|s| s.cursor_epoch);
            // Stopping the capture also releases the portal's virtual inputs.
            if current_epoch == Some(portal.epoch) {
                tokio::time::timeout(Duration::from_secs(3), portal.release()).await
                    .map_err(|_| Failure::Io)?.map_err(|_| Failure::Io)?;
            }
            delivery.portal = None;
        }
        Ok(picker)
    }

    pub fn host_chat(&self, request: LocalChat) -> ChatReply {
        if !self.sharing_allowed() { return ChatReply::Denied; }
        let mut session = self.session.lock().unwrap();
        let Some(session) = session.as_mut() else { return ChatReply::Denied; };
        let reply = session.chat.local(request);
        if matches!(&reply, ChatReply::Closed) {
            let mut status = self.status.lock().unwrap();
            status.chat_room = None;
            if let Some(permissions) = &mut status.permissions { permissions.chat = false; }
        }
        reply
    }

    /// Acquire a scoped handle, then release the session lock before a
    /// picker or filesystem operation can wait.
    pub fn host_files(&self, id: &str) -> Option<Arc<SessionFiles>> {
        if !self.sharing_allowed() { return None; }
        self.session.lock().unwrap().as_ref().and_then(|s| {
            (s.files.id().as_deref() == Some(id)).then(|| s.files.clone())
        })
    }

    pub fn host_file_room(&self) -> Option<String> {
        if !self.sharing_allowed() { return None; }
        self.session.lock().unwrap().as_ref().and_then(|s| s.files.id())
    }

    /// Called by the web UI with the PIN the user typed.
    pub fn submit_pin(&self, pin: String) -> bool {
        self.pairing.respond(None, Some(pin))
    }

    pub fn set_sharing(&self, enabled: bool) {
        self.sharing.store(enabled, Ordering::Release);
        if !enabled {
            self.media.end();
            self.pairing.disconnect_all(b"sharing paused on host");
            self.stop_session(None);
        }
        self.notify();
    }

    pub fn disconnect_viewer(&self) {
        let fp = self.status.lock().unwrap().client_fingerprint.clone();
        if let Some(fp) = fp { self.disconnect_peer(&fp, b"host disconnected this viewer"); }
    }

    fn disconnect_peer(&self, fp: &str, reason: &'static [u8]) {
        if self.status.lock().unwrap().client_fingerprint.as_deref() == Some(fp) { self.media.end(); }
        self.pairing.disconnect_peer(fp, reason);
    }

    pub fn set_device(&self, fp: &str, permissions: Option<Permissions>) -> Result<bool> {
        let mut trust = self.trust.lock().unwrap();
        let Some(index) = trust.clients.iter().position(|c| c.fingerprint == fp) else { return Ok(false); };
        let mut next = trust.clone();
        let previous = trust.clients[index].permissions;
        let mut only_aux = None;
        if let Some(p) = permissions {
            let effective = p.supported().with_clipboard(p, self.clipboard_available());
            if effective != previous && (Permissions {
                chat: previous.chat, file_send: previous.file_send, file_receive: previous.file_receive, ..effective
            }) == previous {
                only_aux = Some(effective);
            }
            next.clients[index].permissions = effective;
        } else { next.clients.remove(index); }
        next.save()?;
        *trust = next;
        drop(trust);
        {
            let mut active = self.session.lock().unwrap();
            if let Some(session) = active.as_mut().filter(|s| s.fingerprint == fp) {
                if only_aux.is_none_or(|p| !p.chat) { session.chat.close(); }
                if let Some(grants) = only_aux {
                    for dir in [Direction::ToHost, Direction::ToViewer] {
                        if !dir.allowed(grants) { session.files.revoke(dir); }
                    }
                } else { session.files.close(); }
                let mut status = self.status.lock().unwrap();
                if !session.chat.is_open() { status.chat_room = None; }
                status.files_room = session.files.id();
                if let Some(grants) = &mut status.permissions {
                    grants.chat = session.chat.is_open();
                    grants.file_send = session.files.allows(Direction::ToViewer);
                    grants.file_receive = session.files.allows(Direction::ToHost);
                }
            }
        }
        // A chat-only revocation erases the room without affecting video.
        // Enabling chat is negotiated on the next stream rather than silently
        // opening a new room underneath an existing session.
        if only_aux.is_none() {
            self.disconnect_peer(fp, if permissions.is_some() { b"access changed" } else { b"access revoked" });
        }
        self.notify();
        Ok(true)
    }

    fn stop_session(&self, owner: Option<u64>) {
        let _gate = self.session_gate.lock().unwrap();
        self.stop_session_locked(owner);
    }

    fn stop_session_locked(&self, owner: Option<u64>) {
        let mut o = self.session_owner.lock().unwrap();
        if owner.is_some_and(|id| id != *o) {
            return;
        }
        *o = 0;
        let mut s = self.session.lock().unwrap().take();
        if let Some(s) = &mut s { s.files.close(); s._portal.take(); }
        if s.is_some() {
            // Mirrored physical outputs stay present after a stream ends. Invalidate
            // the layout watcher along with the session instead of waiting for unplug.
            let mut target = self.output_target.lock().unwrap();
            target.generation += 1;
            target.name.clear();
            target.map = None;
            target.mirrored = false;
            target.gamescope = None;
            target.regions.clear();
            drop(target);
            self.media.end();
            drop(s);
            *self.status.lock().unwrap() = Status::default();
            self.notify();
            tracing::info!("session stopped");
        }
    }
}

pub async fn run(state: Arc<AppState>, port: u16) -> Result<()> {
    let endpoint = hostwire::bind(&state.identity, port)?;
    tracing::info!("control server on UDP {port}, host fingerprint {}", pair::fingerprint_hex(&state.identity.fingerprint()));
    let expiring = state.clone();
    let expiry = async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            let expired: Vec<_> = expiring.trust.lock().unwrap().clients.iter().filter(|c| c.expired()).map(|c| c.fingerprint.clone()).collect();
            for fp in expired {
                if let Err(error) = expiring.set_device(&fp, None) { tracing::warn!("could not forget a device whose access expired: {error:#}"); }
            }
        }
    };
    tokio::select! { () = hostwire::serve(state, endpoint) => {}, () = expiry => {} }
    Ok(())
}

impl Host for AppState {
    fn identity(&self) -> &Identity { &self.identity }
    fn name(&self) -> String { self.settings.lock().unwrap().host_name.clone() }
    fn is_trusted(&self, fp: &str) -> bool { self.trust.lock().unwrap().is_trusted(fp) }
    fn device_permissions(&self, fp: &str) -> Option<Permissions> {
        self.trust.lock().unwrap().clients.iter().find(|client| client.fingerprint == fp && !client.expired()).map(|c| c.permissions)
    }
    fn new_device_permissions(&self) -> Permissions { Permissions::basic(true, false, true) }
    fn sharing_allowed(&self) -> bool { self.sharing.load(Ordering::Acquire) }
    fn capabilities(&self) -> DesktopCapabilities {
        let setting = self.settings.lock().unwrap().render_node.clone();
        let codecs = crate::gpu::choose::node(&setting).and_then(|node| crate::encode::Encoder::supported_codecs(&node, false)).unwrap_or_default();
        if let Some(portal) = self.portal {
            DesktopCapabilities { codecs, mirror: true, keyboard_mouse: portal.keyboard_mouse, extensions: vec![SESSION_CHAT, FILE_TRANSFER, SEALED_PROBE], ..Default::default() }
        } else {
            let mut extensions = vec![DISPLAY_SELECTION, SESSION_CHAT, FILE_TRANSFER, SEALED_PROBE];
            if self.clipboard_available() { extensions.push(TEXT_CLIPBOARD); }
            if self.clipboard.as_ref().is_some_and(|c| c.rich()) { extensions.push(RICH_CLIPBOARD); }
            if input::dualsense::available() { extensions.push(control::PAD_DUALSENSE); }
            DesktopCapabilities { codecs, mirror: true, virtual_display: true, keyboard_mouse: true,
                touch: true, gamepad: true, audio: true, extensions }
        }
    }
    fn remember(&self, client: PairedClient) -> Result<()> {
        let mut trust = self.trust.lock().unwrap();
        let mut updated = trust.clone();
        updated.clients.retain(|c| c.fingerprint != client.fingerprint);
        updated.clients.push(client);
        updated.save()?;
        *trust = updated;
        self.notify();
        Ok(())
    }
    fn pairing(&self) -> &Pairing { &self.pairing }
    fn clipboard(&self, owner: u64, fingerprint: &str, req: ClipboardRequest) -> ClipboardReply {
        let Some(clipboard) = &self.clipboard else { return ClipboardReply::Unavailable };
        // Keep the epoch and grant stable through the bounded local operation.
        // Use the same lock ordering as teardown.
        let active = self.session_owner.lock().unwrap();
        if *active != owner || !self.sharing_allowed() { return ClipboardReply::Denied; }
        let session = self.session.lock().unwrap();
        if !session.as_ref().is_some_and(|s| s.cursor_epoch == req.epoch && s.fingerprint == fingerprint) {
            return ClipboardReply::Denied;
        }
        let trust = self.trust.lock().unwrap();
        if !trust.clients.iter().any(|c| c.fingerprint == fingerprint && req.action.allowed(c.permissions)) {
            return ClipboardReply::Denied;
        }
        clipboard.exchange(req.action)
    }
    fn chat(&self, owner: u64, fingerprint: &str, guest_chat: bool, req: ChatRequest) -> ChatReply {
        let active = self.session_owner.lock().unwrap();
        if *active != owner || !self.sharing_allowed() { return ChatReply::Denied; }
        let mut session = self.session.lock().unwrap();
        let Some(session) = session.as_mut().filter(|s| s.cursor_epoch == req.epoch && s.fingerprint == fingerprint)
            else { return ChatReply::Denied; };
        let trust = self.trust.lock().unwrap();
        if !guest_chat && !trust.clients.iter().any(|c| c.fingerprint == fingerprint && c.permissions.view && c.permissions.chat) {
            return ChatReply::Denied;
        }
        session.chat.exchange(ChatAuthor::Viewer, req.action)
    }
    fn transfer(&self, owner: u64, fingerprint: &str, req: transfer::Request) -> transfer::Reply {
        let dir = req.action.direction();
        let room = {
            let current = self.session_owner.lock().unwrap();
            if *current != owner || !self.sharing_allowed() { return transfer::Reply::Failed(transfer::Failure::Denied); }
            self.session.lock().unwrap().as_ref()
                .filter(|s| s.cursor_epoch == req.epoch && s.fingerprint == fingerprint)
                .map(|s| s.files.clone())
        };
        if !self.device_permissions(fingerprint).is_some_and(|p| dir.allowed(p)) {
            return transfer::Reply::Failed(transfer::Failure::Denied);
        }
        room.map_or(transfer::Reply::Failed(transfer::Failure::Denied), |room| room.exchange(req.action))
    }
    fn active_access(&self, owner: u64) -> Option<Permissions> {
        let current = self.session_owner.lock().unwrap();
        if *current != owner || !self.sharing_allowed() { return None; }
        self.status.lock().unwrap().permissions
    }
    fn apps(&self) -> Vec<AppInfo> {
        if self.portal.is_some() { return vec![AppInfo { id: "desktop".into(), name: "Desktop · system display picker".into() }]; }
        self.settings.lock().unwrap().apps.iter().map(|a| AppInfo { id: a.id.clone(), name: a.name.clone() }).collect()
    }
    fn start(&self, req: StreamRequest, owner: u64, client: String, fp: &str, peer: std::net::SocketAddr, caps: &control::ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        let info = start_session(self, req, None, owner, client, fp, peer, caps, access)?;
        let granted = self.status.lock().unwrap().permissions.unwrap_or_default();
        Ok((info, granted))
    }
    fn displays(&self) -> Result<DisplayList> { crate::capture::layout::inventory() }
    fn start_display(&self, req: StreamRequest, target: DisplayTarget, owner: u64, client: String, fp: &str, peer: std::net::SocketAddr, caps: &control::ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        anyhow::ensure!(!req.display.virtual_display && req.app.is_none(), "choose a mirrored display without app launch");
        let info = start_session(self, req, Some(target), owner, client, fp, peer, caps, access)?;
        let granted = self.status.lock().unwrap().permissions.unwrap_or_default();
        Ok((info, granted))
    }
    fn stop(&self, owner: u64) { self.stop_session(Some(owner)); }
    fn request_idr(&self, id: u64) {
        let owner = self.session_owner.lock().unwrap();
        if *owner == id && let Some(s) = self.session.lock().unwrap().as_ref() {
            self.media.record_idr_request();
            s.video.request_idr();
        }
    }
    fn set_bitrate(&self, id: u64, kbps: u32) {
        let owner = self.session_owner.lock().unwrap();
        if *owner == id && let Some(s) = self.session.lock().unwrap().as_mut() {
            let target = s.adaptive.set(kbps, Instant::now());
            s.video.set_bitrate(target);
        }
    }
    fn feedback(&self, owner: u64, fb: Feedback) { on_feedback(self, owner, fb); }
    fn spawn_platform_tasks(self: Arc<Self>, conn: quinn::Connection, owner: u64) {
        if self.portal.is_some() {
            tokio::spawn(portal_input_task(conn, self, owner));
        } else {
            tokio::spawn(input_task(conn.clone(), self.clone(), owner));
            tokio::spawn(rumble_task(conn.clone(), self.clone(), owner));
            tokio::spawn(cursor_task(conn, self, owner));
        }
    }
}

fn start_session(state: &AppState, req: StreamRequest, selection: Option<DisplayTarget>, owner: u64, client: String, fingerprint: &str, peer: std::net::SocketAddr, caps: &control::ClientCaps, access: Permissions) -> Result<StreamInfo> {
    let _gate = state.session_gate.lock().unwrap();
    anyhow::ensure!(state.sharing_allowed(), "sharing is paused on the host");
    let active_owner = *state.session_owner.lock().unwrap();
    anyhow::ensure!(active_owner == 0 || active_owner == owner, "host busy");
    let settings = state.settings.lock().unwrap().clone();
    let mut req = req;
    anyhow::ensure!(req.color != ColorSpace::Sdr70910, "10-bit SDR requires the xv desktop service");
    anyhow::ensure!(req.color != ColorSpace::Hdr10 || caps.hdr, "client does not support HDR");
    if req.color==ColorSpace::Hdr10 {
        settings.hdr_metadata.as_ref().context("HDR requires configured mastering metadata")?.validate()?;
    }
    let render_node = crate::gpu::choose::node(&settings.render_node)?;
    let supported = crate::encode::Encoder::supported_codecs(&render_node, req.color == ColorSpace::Hdr10)?;
    req.codec = negotiate_codec(req.codec, &caps.codecs, &supported)?;
    anyhow::ensure!(req.app.as_ref().is_none_or(|id| settings.apps.iter().any(|a| &a.id == id)), "unknown app");
    anyhow::ensure!(access.control || !settings.apps.iter().any(|a| req.app.as_ref() == Some(&a.id) && a.command.is_some()),
        "view-only devices cannot launch applications");
    let d = &req.display;
    anyhow::ensure!(d.width >= 64 && d.height >= 64 && d.width <= 8192 && d.height <= 8192, "bad size");
    let (w, h) = (d.width & !1, d.height & !1);
    let fps = d.fps.clamp(1, if state.portal.is_some() { 30 } else { 240 });
    let bitrate = req.bitrate_kbps.clamp(1000, settings.max_bitrate_kbps.max(1000));
    let ten_bit = req.color == ColorSpace::Hdr10;

    let portal = if let Some(support) = state.portal {
        anyhow::ensure!(!d.virtual_display && req.app.as_deref().is_none_or(|a| a == "desktop"),
            "portal hosting mirrors a locally chosen monitor; virtual displays and app launch are unavailable");
        anyhow::ensure!(req.color != ColorSpace::Hdr10, "portal hosting is SDR only");
        let capture = tokio::runtime::Handle::current().block_on(portal::open(
            support.keyboard_mouse && access.control, settings.embed_cursor))?;
        anyhow::ensure!(state.sharing_allowed(), "sharing was paused during portal approval");
        anyhow::ensure!(capture.size.is_some(), "this portal omits monitor geometry; the host cannot guarantee aspect ratio and input mapping");
        Some(capture)
    } else { None };
    let portal_mode = portal.is_some();
    let granted_control = access.control && portal.as_ref().is_none_or(|p| p.lease.input.is_some());
    let inventory = selection.as_ref().map(|_| crate::capture::layout::inventory()).transpose()?;
    let selected = selection.as_ref().zip(inventory.as_ref()).map(|(target, list)| {
        let map = crate::capture::layout::selection(list, target)?;
        let name = match target {
            DisplayTarget::Display(id) => id.clone(),
            DisplayTarget::All => String::new(),
            DisplayTarget::Match(_) => anyhow::bail!("this server does not match viewer display layouts"),
        };
        Ok::<_, anyhow::Error>((name, map))
    }).transpose()?;
    state.stop_session_locked(Some(owner));
    let keys = SessionKeys::new(&req);
    let (key, token) = (keys.key, keys.token);
    state.media.begin(keys, peer.ip());
    struct StartupMedia<'a>(&'a MediaServer,bool);
    impl Drop for StartupMedia<'_> {fn drop(&mut self){if !self.1 {self.0.end();}}}
    let mut startup_media=StartupMedia(&state.media,false);

    // An app in gamescope starts before the video: the video reads its stream
    let app_cfg = (!portal_mode).then(|| req.app.as_ref()).flatten().and_then(|id| settings.apps.iter().find(|a| &a.id == id));
    let gamescope = match app_cfg {
        Some(a) if a.command.is_some() && a.compositor == Compositor::Gamescope => Some(crate::capture::gamescope::launch(a, w, h, fps)?),
        _ => None,
    };
    let gamescope_node = gamescope.as_ref().map(|g| g.node_id);
    let drawn_pointer = gamescope.as_ref().map(|_| input::SharedPointer::default());
    let gamescope_input = gamescope.as_ref().map(|g| input::GamescopeInput { ei_socket: g.ei_socket.clone(), app_size: g.app_size, pointer: drawn_pointer.clone().unwrap() });
    let scale = if d.scale > 0.5 { d.scale as f64 } else { 1.0 };
    let display_name: String = client.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect();
    let display_name = if display_name.is_empty() { "client" } else { &display_name };
    let vname = format!("streetlight-{}-{display_name}", &fingerprint[..12]);
    let on_kwin_output = d.virtual_display && gamescope.is_none();
    let kwin_output = if on_kwin_output { format!("Virtual-{vname}") } else { String::new() };
    let mirror = if !portal_mode && !d.virtual_display && gamescope_node.is_none() {
        match selected { Some(selected) => Some(selected), None => Some(crate::capture::layout::mirror_target()?) }
    } else { None };
    let size = if portal_mode { (w.min(1920), h.min(1080)) } else { (w, h) };
    let rect = portal.as_ref().and_then(|p| p.size).map(|(w, h)| crate::capture::layout::Rect { x: 0, y: 0, w, h })
        .or_else(|| mirror.as_ref().map(|(_, map)| map.output));
    let native_size = mirror.as_ref().filter(|(name, _)| !name.is_empty()).and_then(|(name, _)| {
        let layout = inventory.clone().or_else(|| crate::capture::layout::inventory().ok())?;
        layout.displays.into_iter().find(|d| &d.id == name).map(|d| (d.pixel_width, d.pixel_height))
    });
    let size = native_size.map_or(size, |(nw, nh)| (size.0.min(nw) & !1, size.1.min(nh) & !1));
    let (w, h) = rect.map_or(size, |r| crate::capture::layout::mirror_size(r, size));
    let mut capture_size = native_size;
    let source = if let Some(id) = gamescope_node {
        Source::Node { id }
    } else if d.virtual_display {
        Source::Virtual {
            name: vname.clone(),
            width: (w as f64 / scale).round() as u32,
            height: (h as f64 / scale).round() as u32,
            scale,
        }
    } else if matches!(selection, Some(DisplayTarget::All)) {
        let map = mirror.as_ref().unwrap().1;
        // Bound the compositor's intermediate image, including on mixed-DPI desktops.
        let scale = (f64::from(w) / f64::from(map.output.w))
            .max(f64::from(h) / f64::from(map.output.h)).min(2.0);
        capture_size = Some(((f64::from(map.output.w) * scale).round() as u32,
            (f64::from(map.output.h) * scale).round() as u32));
        Source::Region { rect: map.output, scale }
    } else {
        Source::Output { name: mirror.as_ref().map(|(name, _)| name.clone()) }
    };
    // gamescope's stream carries no pointer: viewers draw one from input instead (G5).
    let cursor_metadata = !portal_mode && settings.embed_cursor && caps.cursor_metadata;
    let cfg = VideoConfig {
        source,
        cursor: if cursor_metadata { CursorMode::Metadata } else if settings.embed_cursor { CursorMode::Embedded } else { CursorMode::Hidden },
        encoder: EncoderConfig {
            codec: req.codec,
            width: w,
            height: h,
            fps,
            bitrate_kbps: bitrate,
            ten_bit,
            hdr_metadata: if ten_bit {settings.hdr_metadata.clone()} else {None},
            color: req.color,
            render_node: render_node.clone(),
            rc_mode: settings.rc_mode.clone(),
        },
        force_idr: Default::default(),
    };
    let media = state.media.clone();
    let idr = cfg.force_idr.clone();
    let sink = move |f: crate::video::EncodedFrame| {
        let ok = media.send(MediaMsg::TaggedVideo { data: f.data, keyframe: f.keyframe, capture_us: f.capture_us as u32, origin: f.origin });
        if !ok {
            // The client can't see this gap, so restart the reference chain ourselves.
            tracing::debug!("media queue full, dropped frame; forcing IDR");
            idr.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let (video, lease) = if let Some(portal) = portal {
        (VideoPipeline::start_portal(cfg, portal.node, portal.fd, sink)?, Some(portal.lease))
    } else if let Some(size) = capture_size {
        (VideoPipeline::start_desktop(cfg, size, sink)?, None)
    } else { (VideoPipeline::start(cfg, sink)?, None) };

    let media = state.media.clone();
    let audio = if !portal_mode && access.audio && caps.audio_channels >= 2 { match audio::AudioCapture::start(move |data, ts| {
        media.send(MediaMsg::Audio { data, capture_us: ts as u32 });
    }) {
        Ok(a) => Some(a),
        Err(e) => {
            tracing::warn!("audio disabled: {e:#}");
            None
        }
    } } else { None };

    let app = app_cfg;
    // Before the app starts, so its first window is caught
    let placement = match app {
        Some(a) if a.command.is_some() && !kwin_output.is_empty() => match crate::placement::Placement::start(&kwin_output) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!("app windows won't follow the stream: {e:#}");
                None
            }
        },
        _ => None,
    };
    let app = match (gamescope, app) {
        (Some(g), _) => Some(g.app),
        (None, Some(app)) => crate::app::RunningApp::launch(app, &kwin_output, w, h)?,
        (None, None) => None,
    };
    let app_id = app.as_ref().map(|a| a.id.clone());
    let app_pid = app.as_ref().map(|a| a.pid);

    let scoped = selection.is_some();
    // Absolute input needs the new output's place in the desktop layout; it appears asynchronously.
    {
        let target = state.output_target.clone();
        let gen_ = {
            let mut t = target.lock().unwrap();
            t.generation += 1;
            t.name = mirror.as_ref().map_or_else(|| kwin_output.clone(), |(name, _)| name.clone());
            t.map = mirror.as_ref().map(|(_, map)| *map);
            t.mirrored = mirror.is_some();
            // Keyboard and mouse go through gamescope's libei: uinput's would reach the desktop
            t.gamescope = gamescope_input;
            t.regions = if matches!(selection, Some(DisplayTarget::All)) {
                inventory.as_ref().unwrap().displays.iter().map(|d| crate::capture::layout::Rect {
                    x: d.x, y: d.y, w: d.width as i32, h: d.height as i32,
                }).collect()
            } else { Vec::new() };
            t.generation
        };
        // Where the output should sit: its logical size at the client's scale
        let logical = ((w as f64 / scale).round() as i32, (h as f64 / scale).round() as i32);
        let pairing = state.pairing.clone();
        std::thread::spawn(move || {
            if let Some(inventory) = inventory {
                loop {
                    std::thread::sleep(Duration::from_millis(400));
                    if target.lock().unwrap().generation != gen_ { return; }
                    if crate::capture::layout::inventory().is_ok_and(|next| next == inventory) { continue; }
                    let mut t = target.lock().unwrap();
                    if t.generation == gen_ {
                        t.map = None;
                        pairing.disconnect_owner(owner, b"display layout changed; reconnect to select an available display");
                    }
                    return;
                }
            }
            if let Some((name, map)) = mirror {
                let mut mine = gen_;
                follow_layout(&target, &name, None, Some(map), &mut mine);
                return;
            }
            if kwin_output.is_empty() {
                return;
            }
            let map = crate::capture::layout::wait_for(&kwin_output, std::time::Duration::from_secs(3));
            if map.is_none() {
                tracing::warn!("output {kwin_output} not found in layout; absolute input unmapped");
            }
            let mut mine = {
                let mut t = target.lock().unwrap();
                if t.generation != gen_ {
                    return;
                }
                t.map = map;
                t.generation += 1;
                t.generation
            };
            follow_layout(&target, &kwin_output, Some((logical, scale)), map, &mut mine);
        });
    }
    let audio_channels = if audio.is_some() { audio::CHANNELS as u8 } else { 0 };
    let watch_portal = lease.as_ref().map(|l| (l.revoked.clone(), video.alive.clone(), l.stopping.clone()));
    let chat = ChatRoom::new(access.view && access.chat);
    let chat_room = chat.is_open().then(|| chat.id().to_string());
    let files = Arc::new(SessionFiles::new(access));
    let files_room = files.id();
    *state.session.lock().unwrap() = Some(Session { control: granted_control, chat, files, fingerprint: fingerprint.into(), app, _placement: placement, video, _audio: audio, adaptive: adaptive::Controller::new(bitrate, Instant::now()), adapt_enabled: settings.adaptive_bitrate, cursor_metadata, drawn_pointer: drawn_pointer.map(|p| (p, (w, h))), scoped, _portal: lease, cursor_epoch:u64::from_le_bytes(token[..8].try_into().unwrap()) });
    *state.session_owner.lock().unwrap() = owner;
    *state.status.lock().unwrap() = Status {
        streaming: true,
        client: Some(client),
        client_fingerprint: Some(fingerprint.into()),
        permissions: Some(Permissions::basic(true, granted_control, audio_channels > 0)
            .with_clipboard(access, state.clipboard_available()).with_chat(access, true).with_files(access, true)),
        chat_room,
        files_room,
        output_name: on_kwin_output.then_some(vname),
        width: w,
        height: h,
        fps,
        codec: Some(format!("{:?}", req.codec)),
        bitrate_kbps: bitrate,
        last_feedback: None,
        app_running: app_pid.is_some(), app_id, app_pid,
        compositor: app_pid.map(|_| if gamescope_node.is_some() { "gamescope" } else { "kwin" }.to_string()),
        gamescope_node,
    };
    startup_media.1=true;
    state.notify();
    if let Some((mut revoked, alive, stopping)) = watch_portal {
        let pairing = state.pairing.clone();
        tokio::spawn(async move {
            loop {
                if stopping.load(Ordering::Acquire) { break; }
                if *revoked.borrow() || !alive.load(Ordering::Acquire) {
                    pairing.disconnect_owner(owner, b"display portal closed or capture changed");
                    break;
                }
                tokio::select! {
                    change = revoked.changed() => if change.is_err() { break; },
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
            }
        });
    }
    tracing::info!("streaming {w}x{h}@{fps} {:?} {} kbps", req.codec, bitrate);
    Ok(StreamInfo {
        codec: req.codec,
        color: req.color,
        width: w,
        height: h,
        fps,
        media_port: state.media.port,
        key,
        token,
        cursor_metadata,
        audio_channels,
        audio_sample_rate: audio::SAMPLE_RATE,
    })
}

async fn portal_input_task(conn: quinn::Connection, state: Arc<AppState>, owner: u64) {
    if let Ok(mut rx) = conn.accept_uni().await {
        while let Ok(Some(event)) = net::recv_msg::<InputEvent>(&mut rx).await {
            let mut delivery = state.input_delivery.lock().await;
            if state.file_picker.load(Ordering::Acquire) { continue; }
            let input = {
                let current = state.session_owner.lock().unwrap();
                state.session.lock().unwrap().as_ref().filter(|s| *current == owner &&
                    s.control && state.sharing_allowed() && state.device_permissions(&s.fingerprint).is_some_and(|p| p.control))
                    .and_then(|s| s._portal.as_ref().filter(|lease| !*lease.revoked.borrow())
                        .and_then(|lease| lease.input.clone()).map(|input| (s.cursor_epoch, input)))
            };
            if let Some((epoch, input)) = input {
                if delivery.portal.as_ref().is_none_or(|p| p.epoch != epoch || p.owner != owner) {
                    delivery.portal = Some(PortalHeld { owner, epoch, input: input.clone(), keys: BTreeSet::new(), buttons: Vec::new() });
                }
                let held = delivery.portal.as_mut().unwrap();
                // Track presses before delivery, but forget releases only after
                // the portal confirms them. A timed-out press may have arrived.
                let release = matches!(event, InputEvent::Key { down: false, .. } | InputEvent::MouseButton { down: false, .. });
                if !release { held.record(&event); }
                match tokio::time::timeout(Duration::from_secs(1), input.send(event.clone())).await {
                    Ok(Ok(())) => if release { held.record(&event); },
                    r => {
                        tracing::warn!("desktop portal input failed: {r:?}");
                        conn.close(0u32.into(), b"desktop portal control is unavailable");
                        break;
                    }
                }
            }
        }
    }
    let mut delivery = state.input_delivery.lock().await;
    if let Some(held) = delivery.portal.as_mut().filter(|p| p.owner == owner) {
        let current_epoch = state.session.lock().unwrap().as_ref().map(|s| s.cursor_epoch);
        if current_epoch != Some(held.epoch) || matches!(
            tokio::time::timeout(Duration::from_secs(3), held.release()).await, Ok(Ok(()))
        ) {
            delivery.portal = None;
        } else {
            conn.close(0u32.into(), b"desktop portal input release failed");
        }
    }
}

async fn input_task(conn: quinn::Connection, state: Arc<AppState>, owner: u64) {
    let mut changes = state.status_tx.subscribe();
    loop {
        tokio::select! {
            _ = changes.changed() => {
                let mut delivery = state.input_delivery.lock().await;
                if *state.session_owner.lock().unwrap() != owner && delivery.injector.as_ref().is_some_and(|(id, _, _)| *id == owner) {
                    delivery.injector.take();
                }
            }
            stream = conn.accept_uni() => {
                let Ok(mut rx) = stream else { return };
                let state = state.clone();
                tokio::spawn(async move {
                    let mut last_epoch = None;
                    let mut valid_point = false;
                    while let Ok(Some(ev)) = net::recv_msg::<InputEvent>(&mut rx).await {
                        let mut delivery = state.input_delivery.lock().await;
                        if state.file_picker.load(Ordering::Acquire) { valid_point = false; continue; }
                        let current = state.session_owner.lock().unwrap();
                        let epoch = state.session.lock().unwrap().as_ref().filter(|s| *current == owner &&
                            s.control && state.device_permissions(&s.fingerprint).is_some_and(|p| p.control))
                            .map(|s| (s.cursor_epoch, s.scoped));
                        let Some((epoch, scoped)) = epoch else {
                            if delivery.injector.as_ref().is_some_and(|(id, _, _)| *id == owner) { delivery.injector.take(); }
                            continue;
                        };
                        if last_epoch != Some(epoch) || delivery.injector.as_ref().is_none_or(|(id, previous, _)| *id != owner || *previous != epoch) {
                            delivery.injector.take(); last_epoch = Some(epoch); valid_point = false;
                        }
                        let Some(ev) = ev.for_epoch(scoped.then_some(epoch)) else { continue };
                        let target = state.output_target.lock().unwrap();
                        let target_missing = target.mirrored && target.map.is_none();
                        if !target_missing && !target.regions.is_empty() {
                            let map = target.map.unwrap();
                            match ev {
                                InputEvent::MouseAbs { x, y } => {
                                    valid_point = target.regions.iter().any(|r| map.contains(*r, x, y));
                                    if !valid_point { continue; }
                                }
                                InputEvent::MouseButton { down: true, .. } | InputEvent::Scroll { .. } if !valid_point => continue,
                                InputEvent::Touch { .. } | InputEvent::MouseMove { .. } => continue,
                                _ => {}
                            }
                        }
                        drop(target);
                        if target_missing {
                            // Drop the virtual devices to release all held input until
                            // we can safely map the mirror again.
                            delivery.injector.take();
                            continue;
                        }
                        if delivery.injector.is_none() {
                            match input::Injector::new(state.output_target.clone()) {
                                Ok(i) => delivery.injector = Some((owner, epoch, i)),
                                Err(e) => { tracing::error!("input disabled: {e:#}"); return; }
                            }
                        }
                        if let Err(e) = delivery.injector.as_mut().unwrap().2.inject(&ev) { tracing::debug!("inject {ev:?}: {e}"); }
                        // A press from the client means the stream's monitor should have the focus
                        if is_press(&ev) { crate::placement::focus(); }
                    }
                    let mut delivery = state.input_delivery.lock().await;
                    if delivery.injector.as_ref().is_some_and(|(id, _, _)| *id == owner) { delivery.injector.take(); }
                });
            }
        }
    }
}

/// Answers games' rumble requests for as long as this owner has virtual pads, and passes the
/// result to the viewer. It can't depend on input arriving: a game waits on the reply.
async fn rumble_task(conn: quinn::Connection, state: Arc<AppState>, owner: u64) {
    use streetlight_proto::cursor::{Datagram, GamepadLight, GamepadRumble};
    let mut tick = tokio::time::interval(Duration::from_millis(4));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut serial = 0u32;
    loop {
        tokio::select! { _ = conn.closed() => return, _ = tick.tick() => {} }
        let (epoch, commands) = {
            let mut delivery = state.input_delivery.lock().await;
            match delivery.injector.as_mut() {
                Some((id, epoch, injector)) if *id == owner && injector.has_pads() => (*epoch, injector.take_feedback()),
                _ => continue,
            }
        };
        for feedback in commands {
            serial = serial.wrapping_add(1);
            let message = match feedback {
                input::PadFeedback::Rumble(c) => Datagram::GamepadRumble(GamepadRumble { epoch, serial, id: c.id, low: c.low, high: c.high, duration_ms: c.duration_ms }),
                input::PadFeedback::Light(l) => Datagram::GamepadLight(GamepadLight { epoch, serial, id: l.id, rgb: l.rgb, player: l.player }),
            };
            // Viewers without rumble ignore this, and a lost one is renewed.
            let _ = conn.send_datagram(control::encode(&message)[4..].to_vec().into());
        }
    }
}

/// A button, key, tap or click going down (not movement)
fn is_press(ev: &InputEvent) -> bool {
    match ev {
        InputEvent::Key { down, .. } | InputEvent::MouseButton { down, .. } => *down,
        InputEvent::Touch { phase, .. } => matches!(phase, control::TouchPhase::Down),
        InputEvent::Gamepad(s) => s.buttons != 0 || s.lt > 128 || s.rt > 128,
        _ => false,
    }
}

async fn cursor_task(conn:quinn::Connection,state:Arc<AppState>,owner:u64) {
    let mut tick=tokio::time::interval(Duration::from_millis(4));
    let mut stream=None;let mut previous=None;let mut shape=None;let mut last_epoch=0;let mut last_sent=Instant::now();
    let mut drawn:Option<input::DrawnCursor>=None;
    loop {
        tokio::select! {_=conn.closed()=>return,_=tick.tick()=>{}}
        let (mut snapshot,epoch)={
            let current=state.session_owner.lock().unwrap();
            let session=state.session.lock().unwrap();
            if *current!=owner {previous=None;shape=None;continue;}
            let Some(session)=session.as_ref() else {continue};
            if !session.cursor_metadata {continue;}
            let snapshot=match &session.drawn_pointer {
                Some((pointer,size))=>drawn.get_or_insert_with(||input::DrawnCursor::new(*size)).follow(&pointer.lock().unwrap(),Instant::now()),
                None=>session.video.cursor.lock().unwrap().clone(),
            };
            (snapshot,session.cursor_epoch)
        };
        if epoch!=last_epoch {previous=None;shape=None;last_epoch=epoch;drawn=None;}
        snapshot.position.epoch=epoch;
        if let Some(bitmap)=snapshot.bitmap.as_ref() && shape!=Some(bitmap.id) {
            if stream.is_none() { match conn.open_uni().await {Ok(s)=>stream=Some(s),Err(_)=>return} }
            let mut bitmap=bitmap.as_ref().clone();bitmap.epoch=epoch;
            if net::send_msg(stream.as_mut().unwrap(),&bitmap).await.is_err(){return;}
            shape=Some(bitmap.id);
        }
        if previous!=Some(snapshot.position.serial) || last_sent.elapsed()>=Duration::from_millis(250) {
            let datagram=streetlight_proto::cursor::Datagram::Cursor(snapshot.position.clone());
            let bytes=control::encode(&datagram);
            if conn.send_datagram(bytes[4..].to_vec().into()).is_ok() {
                previous=Some(snapshot.position.serial);last_sent=Instant::now();
            }
        }
    }
}

fn on_feedback(state: &AppState, owner: u64, fb: Feedback) {
    let current = state.session_owner.lock().unwrap();
    if *current != owner { return; }
    let mut session = state.session.lock().unwrap();
    if let Some(session) = session.as_mut() {
        state.status.lock().unwrap().app_running = session.app.as_mut().is_some_and(|a| a.running());
        if session.adapt_enabled && let Some(kbps) = session.adaptive.observe(fb.clone(), Instant::now()) {
            tracing::info!("adaptive bitrate target: {kbps} kbps");
            session.video.set_bitrate(kbps);
        }
        state.status.lock().unwrap().bitrate_kbps = session.video.bitrate.load(std::sync::atomic::Ordering::Relaxed);
    }
    let mut s = state.status.lock().unwrap();
    s.last_feedback = Some(FeedbackView {
        last_frame: fb.last_frame,
        idr_requests: fb.idr_requests,
        frames_lost: fb.frames_lost,
        frames_recovered: fb.frames_recovered,
        decode_us_avg: fb.decode_us_avg,
        present_us_avg: fb.present_us_avg,
        rtt_us: fb.rtt_us,
    });
}

#[allow(dead_code)]
fn _codec_names(c: Codec) -> &'static str {
    match c {
        Codec::H264 => "H.264",
        Codec::H264444 => "H.264 4:4:4",
        Codec::Hevc => "HEVC",
        Codec::Av1 => "AV1",
        Codec::Auto => "Auto",
    }
}

impl crate::files::LocalFiles for AppState {
    fn host_files(&self, room: &str) -> Option<Arc<SessionFiles>> {
        AppState::host_files(self, room)
    }

    fn host_file_room(&self) -> Option<String> {
        AppState::host_file_room(self)
    }

    async fn hold_input_for_picker(self: Arc<Self>) -> crate::files::PickerHold {
        self.begin_file_picker().await.map(|picker| Box::new(picker) as Box<dyn Send>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::control::{ClientMsg, HostMsg};
    fn identity() -> Identity {
        let cert = rcgen::generate_simple_self_signed(vec!["streetlight".into()]).unwrap();
        Identity { cert: cert.cert.der().clone(), key: cert.signing_key.serialize_der().into() }
    }

    #[tokio::test]
    async fn local_picker_excludes_concurrent_approval_until_closed() {
        let state = AppState::with_trust(
            identity(), Settings::default(), MediaServer::bind(0).unwrap(), Trust::default(), None,
        );
        let in_flight = state.input_delivery.lock().await;
        let next = {
            let state = state.clone();
            tokio::spawn(async move { state.begin_file_picker().await.unwrap() })
        };
        while !state.file_picker.load(Ordering::Acquire) { tokio::task::yield_now().await; }
        assert!(!next.is_finished(), "picker must wait for in-flight input");
        assert!(matches!(state.begin_file_picker().await, Err(transfer::Failure::Busy)));
        drop(in_flight);
        let permit = next.await.unwrap();
        assert!(state.file_picker.load(Ordering::Acquire));
        drop(permit);
        assert!(!state.file_picker.load(Ordering::Acquire));
        assert!(state.begin_file_picker().await.is_ok());
    }

    #[tokio::test]
    #[ignore = "Needs an explicitly isolated KDE Wayland compositor, PipeWire and wl-clipboard"]
    async fn isolated_clipboard_over_quic_enforces_live_epoch_and_grant() {
        use streetlight_host_core::chat::LocalAction;
        use streetlight_proto::control::{CHAT_TAG, ChatAction, ClipboardAction, ClientCaps, DisplayRequest, MAX_CHAT_REPLY, MAX_CLIPBOARD_MESSAGE};
        assert_eq!(std::env::var("WAYLAND_DISPLAY").as_deref(), Ok("streetlight-clipboard-test"));
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap();
        assert!(runtime.starts_with("/dev/shm/streetlight-clipboard-") && runtime.ends_with("/run"));
        let state = AppState::with_trust(identity(), Settings::default(), MediaServer::bind(0).unwrap(), Trust::default(), None);
        assert!(state.clipboard_available(), "expected clipboard tools on the virtual KDE display");
        let client_id = identity();
        let fingerprint = pair::fingerprint_hex(&client_id.fingerprint());
        state.trust.lock().unwrap().clients.push(PairedClient {
            name: "clipboard test".into(), fingerprint: fingerprint.clone(),
            certificate_der: Vec::new(),
            paired_at: 0, permissions: Permissions { clipboard_read: true, clipboard_write: true, chat: true,
                ..Permissions::basic(true, false, false) },
            gamepad: false,
            apps: false,
            wake: false,
            curtain: false,
            unlock: false,
            microphone: false,
            expires_at: None,
        });
        let server = quinn::Endpoint::server(net::desktop_server_config(&state.identity).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let server_addr = server.local_addr().unwrap();
        let server_state = state.clone();
        tokio::spawn(hostwire::serve(server_state, server));
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(net::desktop_client_config(&client_id).unwrap());
        let conn = client.connect(server_addr, "streetlight").unwrap().await.unwrap();
        let (mut tx, mut rx) = conn.open_bi().await.unwrap();
        net::send_msg(&mut tx, &ClientMsg::Hello { name: "clipboard test".into(), caps: ClientCaps {
            codecs: vec![Codec::H264], hdr: false, max_width: 640, max_height: 480, max_fps: 30, cursor_metadata: false, audio_channels: 0
        }}).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Welcome { paired: true, .. })));
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(),
            Some(HostMsg::DesktopCapabilities(caps)) if caps.extensions.contains(&TEXT_CLIPBOARD)
                && caps.extensions.contains(&SESSION_CHAT)));
        net::send_msg(&mut tx, &ClientMsg::Start(StreamRequest {
            display: DisplayRequest { width: 640, height: 480, fps: 30, scale: 1.0, virtual_display: false },
            codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 3000, fec_percent: 15,
            max_shard_bytes: 1200, pace_mbps: 30, app: None
        })).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(),
            Some(HostMsg::SessionAccess(p)) if p.clipboard_read && p.clipboard_write && !p.control && p.chat));
        let Some(HostMsg::StreamStarted(info)) = net::recv_msg::<HostMsg>(&mut rx).await.unwrap()
            else { panic!("the isolated host did not start capture") };
        let epoch = u64::from_le_bytes(info.token[..8].try_into().unwrap());
        async fn request(conn: &quinn::Connection, epoch: u64, action: ClipboardAction) -> ClipboardReply {
            let (mut tx, mut rx) = conn.open_bi().await.unwrap();
            net::send_msg(&mut tx, &ClipboardRequest { epoch, action }).await.unwrap();
            tx.finish().unwrap();
            tokio::time::timeout(Duration::from_secs(4), net::recv_msg_bounded(&mut rx, MAX_CLIPBOARD_MESSAGE))
                .await.unwrap().unwrap().unwrap()
        }
        async fn chat(conn: &quinn::Connection, epoch: u64, action: ChatAction) -> ChatReply {
            let (mut tx, mut rx) = conn.open_bi().await.unwrap();
            net::send_tagged_msg(&mut tx, CHAT_TAG, &ChatRequest { epoch, action }).await.unwrap();
            tx.finish().unwrap();
            tokio::time::timeout(Duration::from_secs(4), net::recv_msg_bounded(&mut rx, MAX_CHAT_REPLY))
                .await.unwrap().unwrap().unwrap()
        }
        let room = state.status.lock().unwrap().chat_room.clone().unwrap();
        assert!(matches!(state.host_chat(LocalChat {
            room: room.clone(), action: LocalAction::Post("Host fixture".into()),
        }), ChatReply::Posted(1)));
        assert!(matches!(chat(&conn, epoch ^ 1, ChatAction::Since(0)).await, ChatReply::Denied));
        assert!(matches!(chat(&conn, epoch, ChatAction::Since(0)).await,
            ChatReply::Page(lines) if lines.len() == 1 && lines[0].author == ChatAuthor::Host));
        assert!(matches!(chat(&conn, epoch, ChatAction::Post("Viewer 🌏".into())).await, ChatReply::Posted(2)));
        assert!(matches!(state.host_chat(LocalChat {
            room: room.clone(), action: LocalAction::Since(1),
        }), ChatReply::Page(lines) if lines.len() == 1 && lines[0].text == "Viewer 🌏"));
        let grant = state.trust.lock().unwrap().clients[0].permissions;
        assert!(state.set_device(&fingerprint, Some(Permissions { chat: false, ..grant })).unwrap());
        assert!(conn.close_reason().is_none());
        assert!(state.status.lock().unwrap().chat_room.is_none());
        assert!(matches!(chat(&conn, epoch, ChatAction::Since(0)).await, ChatReply::Denied));
        assert!(matches!(state.host_chat(LocalChat { room, action: LocalAction::Since(0) }), ChatReply::Denied));
        let text = "isolated clipboard\n中文 🌏\n";
        assert!(matches!(request(&conn, epoch, ClipboardAction::Write(text.into())).await, ClipboardReply::Written));
        assert!(matches!(request(&conn, epoch ^ 1, ClipboardAction::Read).await, ClipboardReply::Denied));
        assert!(matches!(request(&conn, epoch, ClipboardAction::Read).await, ClipboardReply::Text(Some(value)) if value == text));
        state.trust.lock().unwrap().clients[0].permissions.clipboard_read = false;
        assert!(matches!(request(&conn, epoch, ClipboardAction::Read).await, ClipboardReply::Denied));
        assert!(matches!(request(&conn, epoch, ClipboardAction::Write("still permitted".into())).await, ClipboardReply::Written));
        net::send_msg(&mut tx, &ClientMsg::Stop).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::StreamStopped { .. })));
        assert!(matches!(request(&conn, epoch, ClipboardAction::Write("stale".into())).await, ClipboardReply::Denied));
        conn.close(0u32.into(), b"test complete");
    }

    async fn connect(state: Arc<AppState>, id: u64, trusted: bool) -> (quinn::Endpoint, quinn::Endpoint, quinn::Connection, quinn::SendStream, quinn::RecvStream) {
        let client_id = identity();
        if trusted {
            state.trust.lock().unwrap().clients.push(PairedClient { name: "test".into(), fingerprint: pair::fingerprint_hex(&client_id.fingerprint()), certificate_der: Vec::new(), paired_at: 0, permissions: Permissions::legacy(), gamepad: false, apps: false, wake: false, curtain: false, unlock: false, microphone: false, expires_at: None });
        }
        let server = quinn::Endpoint::server(net::server_config(&state.identity).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(net::client_config(&client_id).unwrap());
        let ep = server.clone();
        tokio::spawn(async move {
            let conn = ep.accept().await.unwrap().await.unwrap();
            let _ = hostwire::handle(state, conn, id).await;
        });
        let conn = client.connect(server.local_addr().unwrap(), "streetlight").unwrap().await.unwrap();
        let (mut tx, mut rx) = conn.open_bi().await.unwrap();
        net::send_msg(&mut tx, &ClientMsg::Hello { name: "test".into(), caps: streetlight_proto::control::ClientCaps {
            codecs: vec![Codec::Hevc], hdr: false, max_width: 1920, max_height: 1080, max_fps: 60, cursor_metadata: false, audio_channels: 2,
        }}).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Welcome { paired, .. }) if paired == trusted));
        (server, client, conn, tx, rx)
    }

    /// Creates virtual input devices on this computer, but sends no input through them.
    #[tokio::test]
    #[ignore = "Needs /dev/uinput"]
    async fn games_never_wait_for_rumble_and_the_viewer_receives_it() {
        use evdev::{FFEffectData, FFEffectKind, FFReplay, FFTrigger};
        use streetlight_proto::cursor::{Datagram, GamepadRumble};
        const PAD: u8 = 3;
        let state = AppState::with_trust(identity(), Settings::default(), MediaServer::bind(0).unwrap(), Trust::default(), None);
        let (_s, _e, conn, _tx, _rx) = connect(state.clone(), 7, true).await;
        let mut injector = input::Injector::new(Default::default()).unwrap();
        injector.inject(&InputEvent::Gamepad(control::GamepadState { id: PAD, ..Default::default() })).unwrap();
        state.input_delivery.lock().await.injector = Some((7, 42, injector));

        async fn next(conn: &quinn::Connection) -> GamepadRumble {
            loop {
                let bytes = tokio::time::timeout(Duration::from_secs(2), conn.read_datagram()).await.expect("no rumble").unwrap();
                if let Ok(Datagram::GamepadRumble(r)) = control::decode(&bytes) { return r; }
            }
        }
        let game = tokio::task::spawn_blocking(|| {
            let name = format!("Streetlight gamepad {PAD}");
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut pad = loop {
                if let Some((_, d)) = evdev::enumerate().find(|(_, d)| d.name() == Some(&name)) { break d; }
                assert!(Instant::now() < deadline, "pad never appeared");
                std::thread::sleep(Duration::from_millis(50));
            };
            let started = Instant::now();
            let mut effect = pad.upload_ff_effect(FFEffectData { direction: 0, trigger: FFTrigger::default(),
                replay: FFReplay { length: 0, delay: 0 },
                kind: FFEffectKind::Rumble { strong_magnitude: 40_000, weak_magnitude: 1_000 } }).unwrap();
            let waited = started.elapsed();
            effect.play(1).unwrap();
            (pad, effect, waited)
        });
        let first = next(&conn).await;
        assert_eq!((first.epoch, first.id, first.low, first.high), (42, PAD, 40_000, 1_000));
        let renewed = next(&conn).await;
        assert!(renewed.low == 40_000 && renewed.serial > first.serial);
        let (pad, mut effect, waited) = game.await.unwrap();
        assert!(waited < Duration::from_millis(250), "the game waited {waited:?}");
        tokio::task::spawn_blocking(move || { effect.stop().unwrap(); drop((effect, pad)); }).await.unwrap();
        let stopped = loop { let r = next(&conn).await; if r.low == 0 { break r; } };
        assert_eq!((stopped.high, stopped.duration_ms), (0, 0));
        conn.close(0u32.into(), b"done");
    }

    #[test]
    fn codec_selection_respects_both_peers_and_explicit_preferences() {
        assert_eq!(negotiate_codec(Codec::Auto, &[Codec::Hevc], &[Codec::Av1,Codec::Hevc]).unwrap(),Codec::Hevc);
        assert_eq!(negotiate_codec(Codec::Auto, &[Codec::Av1,Codec::Hevc], &[Codec::Av1,Codec::Hevc]).unwrap(),Codec::Av1);
        assert!(negotiate_codec(Codec::Av1, &[Codec::Hevc], &[Codec::Av1,Codec::Hevc]).is_err());
        assert!(negotiate_codec(Codec::Auto, &[Codec::Hevc], &[Codec::H264]).is_err());
    }

    #[tokio::test]
    async fn concurrent_pairing_rejection_disconnect_cleanup_and_ip_limit_over_quic() {
        let state = AppState::with_trust(identity(), Settings::default(), MediaServer::bind(0).unwrap(), Trust::default(), None);
        let (_s1, _e1, c1, mut tx1, mut rx1) = connect(state.clone(), 1, false).await;
        let (_s2, _e2, c2, mut tx2, mut rx2) = connect(state.clone(), 2, false).await;
        let message = ClientMsg::PairStart { client_name: "pair-test".into(), spake: vec![] };
        net::send_msg(&mut tx1, &message).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx1).await.unwrap(), Some(HostMsg::PairAwaitingPin)));
        net::send_msg(&mut tx2, &message).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx2).await.unwrap(), Some(HostMsg::Error(e)) if e == "pairing in progress"));
        assert_eq!(state.pairing.pending().unwrap().owner, 1);
        c1.close(0u32.into(), b"test disconnect");
        tokio::time::timeout(Duration::from_secs(2), async {
            while state.pairing.pending().is_some() { tokio::time::sleep(Duration::from_millis(1)).await; }
        }).await.unwrap();
        net::send_msg(&mut tx2, &message).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx2).await.unwrap(), Some(HostMsg::Error(e)) if e.contains("rate limited")));
        c2.close(0u32.into(), b"done");
    }

    #[tokio::test]
    async fn competing_start_is_refused_before_touching_capture_or_existing_owner() {
        let state = AppState::with_trust(identity(), Settings::default(), MediaServer::bind(0).unwrap(), Trust::default(), None);
        *state.session_owner.lock().unwrap() = 99;
        let (_s, _e, conn, mut tx, mut rx) = connect(state.clone(), 2, true).await;
        let request = StreamRequest { display: streetlight_proto::control::DisplayRequest { width: 1920, height: 1080, fps: 60, scale: 1.0, virtual_display: true },
            codec: Codec::Hevc, color: ColorSpace::Sdr709, bitrate_kbps: 30_000, fec_percent: 20, max_shard_bytes: 1400, pace_mbps: 0, app: None };
        net::send_msg(&mut tx, &ClientMsg::Start(request)).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Error(e)) if e == "host busy"));
        assert_eq!(*state.session_owner.lock().unwrap(), 99);
        conn.close(0u32.into(), b"done");
    }


}


/// Keeps absolute input mapped while `output` is this stream's target, and
/// the output beside the others at `logical` size and `scale`
/// (`layout::arrange`). The new output can change after it first appears:
/// KScreen applies its own configuration to an output it hasn't seen, and
/// set an iPad's 2732×2048 scale-2 output (1366×1024 logical) back to scale
/// 1 (2732×2048 logical) a moment later, so a map made at first sight sent
/// touches to half their distance from the top-left. Re-reads the layout
/// every second; stops when another stream takes the target or the output
/// has been gone a while.
fn follow_layout(
    target: &input::SharedTarget,
    output: &str,
    arrange: Option<((i32, i32), f64)>,
    mut last: Option<crate::capture::layout::AbsMap>,
    mine: &mut u64,
) {
    let mut missing = 0;
    // Arranging more than this means something else keeps undoing it
    let mut arrangements = 0;
    loop {
        if arrangements < 5 && let Some((logical, scale)) = arrange {
            match crate::capture::layout::arrange(output, logical, scale) {
                Ok(true) => arrangements += 1,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!("arranging {output}: {e:#}");
                    arrangements = 5;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        if target.lock().unwrap().generation != *mine {
            return;
        }
        let map = match crate::capture::layout::query(output) {
            Ok(Some(m)) => {
                missing = 0;
                Some(m)
            }
            Ok(None) => {
                if arrange.is_some() {
                    missing += 1;
                    if missing >= 3 { return; }
                    continue;
                }
                None
            }
            Err(e) => {
                tracing::warn!("output layout: {e:#}");
                if arrange.is_some() { return; }
                None
            }
        };
        if last == map {
            continue;
        }
        let mut t = target.lock().unwrap();
        if t.generation != *mine {
            return;
        }
        tracing::info!(?map, "output {output} moved or resized; absolute input remapped");
        t.map = map;
        t.generation += 1;
        *mine = t.generation;
        last = map;
    }
}
