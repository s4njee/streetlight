//! Native desktop adapter shared through a C ABI. Capture and OS input are callbacks.
use std::{ffi::{CStr, CString, c_char, c_void}, path::PathBuf,
    ptr, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}}, time::{Duration, Instant}};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use streetlight_proto::control::{AppInfo, ClientCaps, Codec, ColorSpace, DesktopCapabilities, Feedback, InputEvent, MouseButton, Permissions, StreamInfo, StreamRequest};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::control::{
    ChatAuthor, ChatReply, ChatRequest, ClipboardAction, ClipboardReply, ClipboardRequest,
    MAX_CLIPBOARD_BYTES, SESSION_CHAT, TEXT_CLIPBOARD,
    valid_clipboard_text,
};

use crate::{adaptive::Controller, control::{self, Host, PairedClient, Pairing}, media::{MediaMsg, MediaServer, SessionKeys}};
use crate::chat::{ChatRoom, LocalRequest as LocalChat};
use crate::transfer::SessionFiles;
use streetlight_proto::transfer::{self, Direction as FileDirection, Failure as FileFailure};

#[path = "desktop_files.rs"]
mod files_ffi;

type Start = extern "C" fn(*mut c_void, u64, *const c_char) -> bool;
type Stop = extern "C" fn(*mut c_void, u64);
type Input = extern "C" fn(*mut c_void, u64, u32, i32, i32);
type Clipboard = extern "C" fn(*mut c_void, u64, bool, *mut u8, usize, *mut usize) -> u32;

struct Platform { ctx: *mut c_void, start: Start, stop: Stop, input: Input, clipboard: Option<Clipboard> }
// The embedding app keeps `ctx` alive until sl_host_free returns and allows callbacks on worker threads.
unsafe impl Send for Platform {}
unsafe impl Sync for Platform {}

#[derive(Deserialize)]
struct Config {
    name: String,
    data_dir: PathBuf,
    width: u32,
    height: u32,
    #[serde(default)]
    displays: Vec<streetlight_proto::control::DisplayInfo>,
    audio: bool,
    #[serde(default)]
    hevc: bool,
    #[serde(default)]
    control: bool,
    #[serde(default)]
    files: bool,
    #[serde(default)]
    loopback_only: bool,
    #[serde(default)]
    loopback_ipv6: bool,
    control_port: u16,
    media_port: u16,
}

#[derive(Clone, Serialize)]
struct Format { width: u32, height: u32, fps: u32, codec: Codec, audio: bool, displays: Vec<String> }

struct Session { owner: u64, epoch: u64, scoped: bool, client: String, fingerprint: String, format: Format, access: Permissions, adaptive: Controller, chat: ChatRoom, files: Arc<SessionFiles> }

struct Pcm {
    encoder: opus::Encoder,
    pending: Vec<f32>,
    next_us: u32,
}

struct State {
    platform: Platform,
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
            let effective = permissions.supported().with_clipboard(permissions, self.platform.clipboard.is_some())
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
            (self.platform.stop)(self.platform.ctx, s.epoch);
        }
    }

    fn handle_input(&self, owner: u64, event: InputEvent) {
        let epoch = self.session.lock().unwrap().as_ref().filter(|s| {
            s.owner == owner && s.access.control && self.device_permissions(&s.fingerprint).is_some_and(|p| p.control)
        }).map(|s| (s.epoch, s.scoped));
        let Some((epoch, scoped)) = epoch.filter(|_| !self.closed.load(Ordering::Acquire) && self.control_enabled.load(Ordering::Acquire)) else { return; };
        let Some(event) = event.for_epoch(scoped.then_some(epoch)) else { return };
        let (kind, a, b) = match event {
            InputEvent::Key { code, down } => (0, i32::from(code), i32::from(down)),
            InputEvent::MouseAbs { x, y } => (1, i32::from(x), i32::from(y)),
            InputEvent::MouseMove { dx, dy } => (2, dx, dy),
            InputEvent::MouseButton { button, down } => (3, match button {
                MouseButton::Left => 0, MouseButton::Right => 1, MouseButton::Middle => 2,
                MouseButton::Back => 3, MouseButton::Forward => 4,
            }, i32::from(down)),
            InputEvent::Scroll { dx, dy } => (4, dx, dy),
            _ => return,
        };
        (self.platform.input)(self.platform.ctx, epoch, kind, a, b);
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
    fn new_device_permissions(&self) -> Permissions { Permissions::basic(true, false, true) }
    fn capabilities(&self) -> DesktopCapabilities {
        let mut extensions = if self.config.displays.is_empty() { vec![] } else { vec![streetlight_proto::control::DISPLAY_SELECTION] };
        extensions.push(SESSION_CHAT);
        if self.platform.clipboard.is_some() { extensions.push(TEXT_CLIPBOARD); }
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
        Ok(())
    }

    fn apps(&self) -> Vec<AppInfo> { vec![AppInfo { id: "desktop".into(), name: "Desktop".into() }] }

    fn clipboard(&self, owner: u64, fingerprint: &str, request: ClipboardRequest) -> ClipboardReply {
        let Some(exchange) = self.platform.clipboard else { return ClipboardReply::Unavailable; };
        {
            let running = self.session.lock().unwrap();
            if self.closed.load(Ordering::Acquire)
                || !running.as_ref().is_some_and(|s| s.owner == owner && s.epoch == request.epoch
                    && s.fingerprint == fingerprint && request.action.allowed(s.access))
                || !self.device_permissions(fingerprint).is_some_and(|p| request.action.allowed(p))
            { return ClipboardReply::Denied; }
        }
        let (writing, mut buffer, mut count) = match request.action {
            ClipboardAction::Read => (false, vec![0; MAX_CLIPBOARD_BYTES], 0),
            ClipboardAction::Write(text) => {
                if !valid_clipboard_text(&text) { return ClipboardReply::InvalidText; }
                let size = text.len();
                (true, text.into_bytes(), size)
            }
        };
        // The AppKit adapter dispatches on the main thread. It rechecks the
        // active grant there without any Rust locks held across the callback.
        match exchange(self.platform.ctx, request.epoch, writing, buffer.as_mut_ptr(), buffer.len(), &mut count) {
            1 if writing => ClipboardReply::Written,
            2 if !writing && count <= buffer.len() => {
                buffer.truncate(count);
                String::from_utf8(buffer).ok().filter(|s| valid_clipboard_text(s))
                    .map_or(ClipboardReply::InvalidText, |s| ClipboardReply::Text(Some(s)))
            }
            3 if !writing => ClipboardReply::Text(None),
            4 => ClipboardReply::Denied,
            5 => ClipboardReply::InvalidText,
            _ => ClipboardReply::Unavailable,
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
            all: displays.len() > 1, displays, max_width: 1920, max_height: 1080 })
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
    fn start_capture(&self, req: StreamRequest, target: Option<streetlight_proto::control::DisplayTarget>, owner: u64, client: String, fingerprint: &str, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        let _gate = self.lifecycle.lock().unwrap();
        ensure!(!self.closed.load(Ordering::Acquire), "sharing is stopped");
        ensure!(self.session.lock().unwrap().as_ref().is_none_or(|s| s.owner == owner), "host busy");
        ensure!(!req.display.virtual_display, "this host mirrors an existing display; turn off Virtual display or use --mirror");
        ensure!(req.app.as_deref().is_none_or(|id| id == "desktop"), "only Desktop is available");
        ensure!(req.color == ColorSpace::Sdr709, "the Mac host supports BT.709 SDR only");
        let codec = control::negotiate_codec(req.codec, &caps.codecs, self.codecs())?;
        let cap_w = req.display.width.min(caps.max_width).min(1920) & !1;
        let cap_h = req.display.height.min(caps.max_height).min(1080) & !1;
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
        let fps = req.display.fps.min(caps.max_fps).clamp(1, 60);
        let bitrate = req.bitrate_kbps.clamp(1_000, 40_000);
        let audio = if self.config.audio && access.audio && caps.audio_channels >= 2 {
            opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::LowDelay).ok().map(|mut encoder| {
                let _ = encoder.set_bitrate(opus::Bitrate::Bits(128_000));
                Pcm { encoder, pending: Vec::new(), next_us: 0 }
            })
        } else { None };
        let format = Format { width, height, fps, codec, audio: audio.is_some(), displays: selected.iter().map(|d| d.id.clone()).collect() };
        let json = CString::new(serde_json::to_vec(&format)?)?;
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
        let started = (self.platform.start)(self.platform.ctx, epoch, json.as_ptr());
        let granted = Permissions::basic(true, access.control && self.control_enabled.load(Ordering::Acquire), format.audio)
            .with_clipboard(access, self.platform.clipboard.is_some()).with_chat(access, true).with_files(access, self.config.files);
        *self.session.lock().unwrap() = Some(Session { owner, epoch, scoped: target.is_some(), client, fingerprint: fingerprint.into(), format: format.clone(), access: granted, adaptive: Controller::new(bitrate, Instant::now()), chat: ChatRoom::new(granted.chat), files: Arc::new(SessionFiles::new(granted)) });
        if !started || self.closed.load(Ordering::Acquire) {
            self.stop_locked(Some(owner));
            anyhow::bail!("Mac capture did not start. Check the sharing window on the host.");
        }
        Ok((StreamInfo { codec, color: ColorSpace::Sdr709, width, height, fps, media_port: self.media.port,
            key, token, cursor_metadata: false, audio_channels: if format.audio { 2 } else { 0 }, audio_sample_rate: 48_000 }, granted))
    }

    fn codecs(&self) -> &[Codec] { if self.config.hevc { &[Codec::H264, Codec::Hevc] } else { &[Codec::H264] } }
}

fn fit(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(max_w), u64::from(max_h));
    if mw * h <= mh * w { (max_w, (mw * h / w) as u32 & !1) }
    else { ((mh * w / h) as u32 & !1, max_h) }
}

pub struct Service {
    endpoint: quinn::Endpoint,
    state: Arc<State>,
    runtime: Option<tokio::runtime::Runtime>,
    discovery: Option<mdns_sd::ServiceDaemon>,
}

impl Service {
    fn open(config: Config, platform: Platform) -> Result<Self> {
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
        let discovery = (!config.loopback_only).then(|| advertise(&config.name, actual_port).ok()).flatten();
        let control = config.control;
        let state = Arc::new(State { config, platform, identity, trust: Mutex::new(trust), media,
            pairing: Pairing::new(tokio::sync::watch::channel(0).0),
            session: Mutex::new(None), lifecycle: Mutex::new(()), audio: Mutex::new(None),
            closed: AtomicBool::new(false), control_enabled: AtomicBool::new(control), epoch: AtomicU64::new(0), bitrate: AtomicU32::new(0),
            force_idr: AtomicBool::new(false), video_frames: AtomicU64::new(0), audio_packets: AtomicU64::new(0),
        });
        runtime.spawn(control::serve(state.clone(), endpoint.clone()));
        Ok(Self { endpoint, state, runtime: Some(runtime), discovery })
    }

    fn end(&self) {
        self.state.closed.store(true, Ordering::Release);
        self.endpoint.close(0u32.into(), b"sharing stopped on host");
        let _gate = self.state.lifecycle.lock().unwrap();
        self.state.stop_locked(None);
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.end();
        if let Some(d) = self.discovery.take() { let _ = d.shutdown(); }
        if let Some(rt) = self.runtime.take() {
            rt.block_on(async { let _ = tokio::time::timeout(Duration::from_millis(400), self.endpoint.wait_idle()).await; });
            // Join all tasks before the native callback context can be freed.
            drop(rt);
        }
    }
}

fn advertise(name: &str, port: u16) -> Result<mdns_sd::ServiceDaemon> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let id = format!("streetlight-{:08x}.local.", rand::random::<u32>());
    let short: String = name.chars().scan(0, |len, c| { *len += c.len_utf8(); (*len <= 60).then_some(c) }).collect();
    daemon.register(mdns_sd::ServiceInfo::new(streetlight_proto::control::MDNS_SERVICE,
        &short, &id, "", port, None)?.enable_addr_auto())?;
    Ok(daemon)
}

fn json_string(value: serde_json::Value) -> *mut c_char {
    CString::new(value.to_string()).unwrap().into_raw()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_open(config: *const c_char, context: *mut c_void,
    start: Start, stop: Stop, input: Input, error: *mut *mut c_char) -> *mut Service {
    unsafe { sl_host_open_with_clipboard(config, context, start, stop, input, None, error) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_open_with_clipboard(config: *const c_char, context: *mut c_void,
    start: Start, stop: Stop, input: Input, clipboard: Option<Clipboard>, error: *mut *mut c_char) -> *mut Service {
    let res = serde_json::from_slice(unsafe { CStr::from_ptr(config) }.to_bytes()).map_err(anyhow::Error::from)
        .and_then(|config| Service::open(config, Platform { ctx: context, start, stop, input, clipboard }));
    match res {
        Ok(service) => Box::into_raw(Box::new(service)),
        Err(e) => {
            if !error.is_null() { unsafe { *error = CString::new(format!("{e:#}").replace('\0', "")).unwrap().into_raw(); } }
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_clipboard_allowed(s: *const Service, epoch: u64, writing: bool) -> bool {
    let state = &unsafe { &*s }.state;
    let right = |p: Permissions| p.view && if writing { p.clipboard_write } else { p.clipboard_read };
    !state.closed.load(Ordering::Acquire) && state.session.lock().unwrap().as_ref().is_some_and(|session|
        session.epoch == epoch && right(session.access)
            && state.device_permissions(&session.fingerprint).is_some_and(right))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_halt(s: *const Service) { unsafe { &*s }.end(); }

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_free(s: *mut Service) {
    if !s.is_null() { drop(unsafe { Box::from_raw(s) }); }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_string_free(s: *mut c_char) {
    if !s.is_null() { drop(unsafe { CString::from_raw(s) }); }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_status(s: *const Service) -> *mut c_char {
    let service = unsafe { &*s };
    let state = &service.state;
    let session = state.session.lock().unwrap();
    json_string(serde_json::json!({
        "port": service.endpoint.local_addr().map_or(0, |addr| addr.port()),
        "pending": state.pairing.pending(), "client": session.as_ref().map(|s| &s.client),
        "format": session.as_ref().map(|s| &s.format), "audio_packets": state.audio_packets.load(Ordering::Relaxed),
        "video_frames": state.video_frames.load(Ordering::Relaxed),
        "access": session.as_ref().map(|s| s.access), "devices": *state.trust.lock().unwrap(),
        "clipboard_available": state.platform.clipboard.is_some(),
        "chat_room": session.as_ref().filter(|s| s.chat.is_open()).map(|s| s.chat.id().to_string()),
        "files_available": state.config.files,
        "files_room": session.as_ref().and_then(|s| s.files.id()),
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_respond(s: *const Service, owner: u64, pin: *const c_char) -> bool {
    unsafe { sl_host_respond_with(s, owner, pin, true) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_respond_with(s: *const Service, owner: u64, pin: *const c_char, remember: bool) -> bool {
    unsafe { sl_host_respond_with_chat(s, owner, pin, remember, false) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_respond_with_chat(s: *const Service, owner: u64, pin: *const c_char, remember: bool, guest_chat: bool) -> bool {
    let pin = if pin.is_null() { None } else { Some(unsafe { CStr::from_ptr(pin) }.to_string_lossy().into_owned()) };
    unsafe { &*s }.state.pairing.respond_with_chat(Some(owner), pin, remember, guest_chat)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_local_chat(s: *const Service, request: *const c_char) -> *mut c_char {
    if s.is_null() || request.is_null() { return json_string(serde_json::json!(ChatReply::Denied)); }
    let state = &unsafe { &*s }.state;
    let Ok(request) = serde_json::from_slice::<LocalChat>(unsafe { CStr::from_ptr(request) }.to_bytes())
        else { return json_string(serde_json::json!(ChatReply::InvalidText)); };
    let reply = if state.closed.load(Ordering::Acquire) { ChatReply::Denied } else {
        let mut running = state.session.lock().unwrap();
        running.as_mut().map_or(ChatReply::Denied, |session| {
            let reply = session.chat.local(request);
            if matches!(&reply, ChatReply::Closed) { session.access.chat = false; }
            reply
        })
    };
    json_string(serde_json::json!(reply))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_device_policy(s: *const Service, peer: *const c_char, value: *const c_char) -> bool {
    let Some(peer) = unsafe { CStr::from_ptr(peer) }.to_str().ok() else { return false; };
    let rules = if value.is_null() { None } else {
        let Ok(rules) = serde_json::from_slice(unsafe { CStr::from_ptr(value) }.to_bytes()) else { return false; };
        Some(rules)
    };
    unsafe { &*s }.state.replace_device(peer, rules).is_ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_disconnect_viewer(s: *const Service) {
    let state = &unsafe { &*s }.state;
    let fingerprint = state.session.lock().unwrap().as_ref().map(|s| s.fingerprint.clone());
    if let Some(fp) = fingerprint { state.pairing.disconnect_peer(&fp, b"host disconnected this viewer"); }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_enable_input(s: *const Service, enabled: bool) {
    let state = &unsafe { &*s }.state;
    let previous = state.control_enabled.swap(enabled, Ordering::AcqRel);
    if previous != enabled {
        let fp = state.session.lock().unwrap().as_ref().filter(|s| {
            s.access.control || enabled && state.device_permissions(&s.fingerprint).is_some_and(|p| p.control)
        }).map(|s| s.fingerprint.clone());
        if let Some(fp) = fp { state.pairing.disconnect_peer(&fp, b"access changed"); }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_video_controls(s: *const Service, epoch: u64, bitrate: *mut u32) -> bool {
    let state = &unsafe { &*s }.state;
    if state.epoch.load(Ordering::Acquire) != epoch || state.closed.load(Ordering::Acquire) { return false; }
    unsafe { *bitrate = state.bitrate.load(Ordering::Acquire); }
    state.force_idr.swap(false, Ordering::AcqRel)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_force_idr(s: *const Service, epoch: u64) {
    let state = &unsafe { &*s }.state;
    if state.epoch.load(Ordering::Acquire) == epoch { state.force_idr.store(true, Ordering::Release); }
}

#[unsafe(no_mangle)]
extern "C" fn sl_host_now_us() -> u32 { streetlight_proto::now_us() as u32 }

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_video(s: *const Service, epoch: u64, data: *const u8, len: usize, keyframe: bool, capture_us: u32) {
    let state = &unsafe { &*s }.state;
    if state.closed.load(Ordering::Acquire) || state.epoch.load(Ordering::Acquire) != epoch || !(1..=4_000_000).contains(&len) { return; }
    let data = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    if state.media.send_if_epoch(epoch, MediaMsg::Video { data, keyframe, capture_us }) {
        state.video_frames.fetch_add(1, Ordering::Relaxed);
    } else { state.force_idr.store(true, Ordering::Release); }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sl_host_pcm(s: *const Service, epoch: u64, data: *const f32, len: usize) {
    let state = &unsafe { &*s }.state;
    if state.closed.load(Ordering::Acquire) || state.epoch.load(Ordering::Acquire) != epoch || !(2..=16384).contains(&len) || len % 2 != 0 { return; }
    let mut guard = state.audio.lock().unwrap();
    let Some(pcm) = guard.as_mut().filter(|_| state.epoch.load(Ordering::Acquire) == epoch) else { return; };
    let samples = unsafe { std::slice::from_raw_parts(data, len) };
    if pcm.pending.is_empty() {
        pcm.next_us = sl_host_now_us().wrapping_sub((len as u64 / 2 * 1_000_000 / 48_000) as u32);
    }
    pcm.pending.extend_from_slice(samples);
    let frames = pcm.pending.len() / 480;
    let mut packet = [0; 2048];
    for frame in pcm.pending[..frames*480].chunks_exact(480) {
        if let Ok(count) = pcm.encoder.encode_float(frame, &mut packet) {
            if state.media.send_if_epoch(epoch, MediaMsg::Audio { data: packet[..count].to_vec(), capture_us: pcm.next_us }) {
                state.audio_packets.fetch_add(1, Ordering::Relaxed);
            }
        }
        pcm.next_us = pcm.next_us.wrapping_add(5_000);
    }
    pcm.pending.drain(..frames*480);
}
