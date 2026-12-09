//! Shared QUIC server and pairing. Platform backends own capture and local policy.
use std::{collections::HashMap, net::IpAddr, sync::{Arc, Mutex}, time::{Duration, Instant}};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use streetlight_proto::control::{AppInfo, ClientCaps, ClientMsg, Codec, DISPLAY_SELECTION, DesktopCapabilities, DisplayList, DisplayTarget, Feedback, HostMsg, Permissions, StreamInfo, StreamRequest};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::control::{
    CHAT_TAG, ChatAction, ChatReply, ChatRequest, ClipboardAction, ClipboardReply, ClipboardRequest,
    MAX_CHAT_MESSAGE, MAX_CLIPBOARD_MESSAGE, SESSION_CHAT, TEXT_CLIPBOARD, valid_chat_text, valid_clipboard_text,
};
use streetlight_proto::pair::{self, PairSide};
use streetlight_proto::transfer;
use tokio::sync::{Semaphore, oneshot, watch};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairedClient {
    pub name: String,
    pub fingerprint: String,
    pub paired_at: u64,
    #[serde(default = "Permissions::legacy")]
    pub permissions: Permissions,
}

#[derive(Clone, Debug, Serialize)]
pub struct PairPrompt {
    pub owner: u64,
    pub client_name: String,
    pub fingerprint: String,
}

struct Approval { pin: String, remember: bool, guest_chat: bool }
struct PairGrant { remember: bool, guest_chat: bool }
struct Pending { prompt: PairPrompt, pin: Option<oneshot::Sender<Approval>> }

pub struct Pairing {
    pending: Mutex<Option<Pending>>,
    attempts: Mutex<HashMap<IpAddr, Instant>>,
    connections: Mutex<HashMap<u64, (String, quinn::Connection)>>,
    changes: watch::Sender<u64>,
}

impl Pairing {
    pub fn new(changes: watch::Sender<u64>) -> Self {
        Self { pending: Mutex::new(None), attempts: Mutex::new(HashMap::new()), connections: Mutex::new(HashMap::new()), changes }
    }

    pub fn disconnect_owner(&self, owner: u64, reason: &'static [u8]) {
        if let Some((_, conn)) = self.connections.lock().unwrap().get(&owner) {
            conn.close(0u32.into(), reason);
        }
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
        if pin.as_ref().is_some_and(|p| p.len() != 4 || !p.bytes().all(|b| b.is_ascii_digit())) { return false; }
        let mut pending = self.pending.lock().unwrap();
        let Some(p) = pending.as_mut().filter(|p| owner.is_none_or(|id| id == p.prompt.owner)) else { return false; };
        let Some(channel) = p.pin.take() else { return false; };
        let responded = pin.is_none_or(|pin| channel.send(Approval { pin, remember, guest_chat: guest_chat && !remember }).is_ok());
        self.notify();
        responded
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
    fn device_permissions(&self, fingerprint: &str) -> Option<Permissions>;
    fn new_device_permissions(&self) -> Permissions;
    fn capabilities(&self) -> DesktopCapabilities;
    fn sharing_allowed(&self) -> bool { true }
    /// Backends may publish updated grants for an active stream on a desktop ping.
    fn active_access(&self, _owner: u64) -> Option<Permissions> { None }
    fn pairing(&self) -> &Pairing;
    fn apps(&self) -> Vec<AppInfo>;
    fn start(&self, req: StreamRequest, owner: u64, client: String, fingerprint: &str, caps: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)>;
    fn displays(&self) -> Result<DisplayList> { bail!("display selection is not supported") }
    fn start_display(&self, _req: StreamRequest, _target: DisplayTarget, _owner: u64, _client: String, _fingerprint: &str, _caps: &ClientCaps, _access: Permissions) -> Result<(StreamInfo, Permissions)> {
        bail!("display selection is not supported")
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
    fn request_idr(&self, owner: u64);
    fn set_bitrate(&self, owner: u64, kbps: u32);
    fn feedback(&self, owner: u64, feedback: Feedback);
    fn spawn_platform_tasks(self: Arc<Self>, connection: quinn::Connection, owner: u64);
}

pub fn bind(identity: &Identity, port: u16) -> Result<quinn::Endpoint> {
    let cfg = net::desktop_server_config(identity)?;
    quinn::Endpoint::server(cfg.clone(), (std::net::Ipv6Addr::UNSPECIFIED, port).into())
        .or_else(|_| quinn::Endpoint::server(cfg, (std::net::Ipv4Addr::UNSPECIFIED, port).into()))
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
                    if let Err(e) = handle(state.clone(), conn, id).await { tracing::info!("{remote}: {e:#}"); }
                    let _ = tokio::task::spawn_blocking(move || state.stop(id)).await;
                }
                Err(e) => tracing::debug!("QUIC handshake failed: {e}"),
            }
        });
    }
}

pub async fn handle<H: Host>(state: Arc<H>, conn: quinn::Connection, id: u64) -> Result<()> {
    let fp = net::peer_fingerprint(&conn).context("client presented no certificate")?;
    let fingerprint = pair::fingerprint_hex(&fp);
    let desktop = net::is_desktop(&conn);
    let _connected = state.pairing().connected(id, fingerprint.clone(), conn.clone());
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let Some(ClientMsg::Hello { name, caps }) = net::recv_msg(&mut rx).await? else { bail!("expected Hello") };
    let mut paired = state.is_trusted(&fingerprint);
    let mut guest = false;
    let mut guest_chat = false;
    net::send_msg(&mut tx, &HostMsg::Welcome { host_name: state.name(), paired, host_version: env!("CARGO_PKG_VERSION").into() }).await?;
    let mut display_selection = false;
    let mut clipboard = false;
    let mut chat = false;
    let mut files = false;
    if desktop {
        let s = state.clone();
        let capabilities = tokio::task::spawn_blocking(move || s.capabilities()).await?;
        display_selection = capabilities.extensions.contains(&DISPLAY_SELECTION);
        clipboard = capabilities.extensions.contains(&TEXT_CLIPBOARD);
        chat = capabilities.extensions.contains(&SESSION_CHAT);
        files = capabilities.extensions.contains(&transfer::FILE_TRANSFER);
        net::send_msg(&mut tx, &HostMsg::DesktopCapabilities(capabilities)).await?;
    }

    let mut tasks_started = false;
    let mut last_access = None;
    loop {
        if paired && !tasks_started {
            tasks_started = true;
            state.clone().spawn_platform_tasks(conn.clone(), id);
            let auxiliary = AuxAccess { clipboard: clipboard && !guest, chat: chat && (!guest || guest_chat),
                guest_chat, files: files && !guest };
            if auxiliary.clipboard || auxiliary.chat || auxiliary.files {
                tokio::spawn(auxiliary_tasks(state.clone(), conn.clone(), id, fingerprint.clone(), auxiliary));
            }
            let (state, conn) = (state.clone(), conn.clone());
            tokio::spawn(async move {
                while let Ok(d) = conn.read_datagram().await {
                    if let Ok(fb) = streetlight_proto::control::decode::<Feedback>(&d) { state.feedback(id, fb); }
                }
            });
        }
        let Some(msg) = net::recv_msg::<ClientMsg>(&mut rx).await? else { return Ok(()) };
        if paired && !guest && !state.is_trusted(&fingerprint) {
            conn.close(0u32.into(), b"access revoked");
            return Ok(());
        }
        let response = match msg {
            ClientMsg::Ping { client_us } => {
                if desktop && last_access.is_some() && let Some(granted) = state.active_access(id) {
                    let granted = granted.supported().with_clipboard(granted, clipboard && !guest)
                        .with_chat(granted, chat && (!guest || guest_chat)).with_files(granted, files && !guest);
                    if last_access != Some(granted) {
                        last_access = Some(granted);
                        net::send_msg(&mut tx, &HostMsg::SessionAccess(granted)).await?;
                    }
                }
                HostMsg::Pong { client_us, host_us: streetlight_proto::now_us() }
            }
            ClientMsg::PairStart { .. } | ClientMsg::Start(_) | ClientMsg::StartDisplay(..) | ClientMsg::ListDisplays if !state.sharing_allowed() => HostMsg::Error("sharing is paused on the host".into()),
            ClientMsg::PairStart { client_name, spake } if !paired => {
                let prompt = PairPrompt { owner: id, client_name, fingerprint: fingerprint.clone() };
                if let Some(grant) = pair_client(&*state, &conn, &mut tx, &mut rx, prompt, &fp, &spake).await? {
                    paired = true;
                    guest = !grant.remember;
                    guest_chat = chat && grant.guest_chat;
                }
                continue;
            }
            _ if !paired => HostMsg::Error("not paired".into()),
            ClientMsg::ListApps => HostMsg::Apps(state.apps()),
            ClientMsg::ListDisplays | ClientMsg::StartDisplay(..) if !display_selection => HostMsg::Error("display selection is not supported".into()),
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
            msg @ (ClientMsg::Start(_) | ClientMsg::StartDisplay(..)) => {
                let (s, client, fingerprint, caps) = (state.clone(), name.clone(), fingerprint.clone(), caps.clone());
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
                match tokio::task::spawn_blocking(move || match msg {
                    ClientMsg::Start(req) => s.start(req, id, client, &fingerprint, &caps, access),
                    ClientMsg::StartDisplay(req, target) => s.start_display(req, target, id, client, &fingerprint, &caps, access),
                    _ => unreachable!(),
                }).await? {
                    Ok((info, granted)) => {
                        if desktop {
                            let granted = available(granted);
                            last_access = Some(granted);
                            net::send_msg(&mut tx, &HostMsg::SessionAccess(granted)).await?;
                        }
                        HostMsg::StreamStarted(info)
                    }
                    Err(e) => { tracing::warn!("stream start: {e:#}"); HostMsg::Error(format!("{e:#}")) }
                }
            }
            ClientMsg::Stop => {
                let s = state.clone();
                tokio::task::spawn_blocking(move || s.stop(id)).await?;
                last_access = None;
                HostMsg::StreamStopped { reason: "client request".into() }
            }
            ClientMsg::RequestIdr => { state.request_idr(id); continue; }
            ClientMsg::SetBitrate { kbps } => { state.set_bitrate(id, kbps); continue; }
            _ => continue,
        };
        net::send_msg(&mut tx, &response).await?;
    }
}


#[derive(Clone, Copy)]
struct AuxAccess { clipboard: bool, chat: bool, guest_chat: bool, files: bool }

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
            let frame = tokio::time::timeout(Duration::from_secs(2), async {
                let frame = net::recv_frame_bounded(&mut rx, MAX_CLIPBOARD_MESSAGE.max(MAX_CHAT_MESSAGE)
                    .max(if access.files { transfer::MAX_FRAME } else { 0 })).await?;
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
            } else if access.clipboard && frame.len() <= MAX_CLIPBOARD_MESSAGE {
                let Ok(request) = streetlight_proto::control::decode::<ClipboardRequest>(&frame) else { return };
                let Ok(_clipboard) = clipboard.try_acquire() else {
                    send_aux(&mut tx, &ClipboardReply::Unavailable).await;
                    return;
                };
                let reply = if !state.sharing_allowed() || !state.device_permissions(&fingerprint)
                    .is_some_and(|p| request.action.allowed(p)) || conn.close_reason().is_some() {
                    ClipboardReply::Denied
                } else if matches!(&request.action, ClipboardAction::Write(text) if !valid_clipboard_text(text)) {
                    ClipboardReply::InvalidText
                } else {
                    let state = state.clone();
                    let fingerprint = fingerprint.clone();
                    tokio::task::spawn_blocking(move || state.clipboard(owner, &fingerprint, request))
                        .await.unwrap_or(ClipboardReply::Unavailable)
                };
                let reply = match &reply {
                    ClipboardReply::Text(Some(text)) if !valid_clipboard_text(text) => ClipboardReply::InvalidText,
                    _ => reply,
                };
                let reply = if matches!(reply, ClipboardReply::Text(_)) && (!state.sharing_allowed()
                    || !state.device_permissions(&fingerprint).is_some_and(|p| p.view && p.clipboard_read)
                    || conn.close_reason().is_some()) { ClipboardReply::Denied } else { reply };
                send_aux(&mut tx, &reply).await;
            }
        });
    }
}

async fn send_aux<T: Serialize>(tx: &mut quinn::SendStream, reply: &T) {
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        net::send_msg(tx, reply).await?;
        tx.finish()?;
        anyhow::Ok(())
    }).await;
}

async fn pair_client<H: Host>(state: &H, conn: &quinn::Connection, tx: &mut quinn::SendStream,
    rx: &mut quinn::RecvStream, prompt: PairPrompt, peer_fp: &[u8; 32], spake: &[u8]) -> Result<Option<PairGrant>> {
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
    let (side, spake_b) = PairSide::host(&approval.pin);
    net::send_msg(tx, &HostMsg::PairSpake { spake: spake_b }).await?;
    let Some(ClientMsg::PairConfirm { mac }) = tokio::time::timeout(Duration::from_secs(10), net::recv_msg(rx)).await.context("pair confirmation timed out")?? else { bail!("expected PairConfirm") };
    let host_fp = state.identity().fingerprint();
    let key = side.finish(spake).filter(|k| k.verify(pair::CLIENT_ID, peer_fp, &host_fp, &mac));
    if let Some(key) = key {
        if approval.remember {
            state.remember(PairedClient { name: prompt.client_name, fingerprint: prompt.fingerprint,
                paired_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs(),
                permissions: state.new_device_permissions().supported() })?;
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
