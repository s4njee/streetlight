//! Synthetic Streetlight server for mobile instrumentation only.
//! It never captures screens or posts input. Use alternate ports and scratch trust.
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use streetlight_host_core::{
    chat::ChatRoom,
    control::{self, Host, PairedClient, Pairing},
    media::{MediaMsg, MediaServer, SessionKeys},
    transfer::SessionFiles,
};
use streetlight_proto::{
    control::{
        AppInfo, ChatAction, ChatAuthor, ChatReply, ChatRequest, ClientCaps, ClipboardAction, ClipboardReply, ClipboardRequest, Codec, ColorSpace,
        DISPLAY_SELECTION, DesktopCapabilities, DisplayInfo, DisplayList, DisplayTarget, Feedback,
        InputEvent, Permissions, SESSION_CHAT, StreamInfo, StreamRequest, TEXT_CLIPBOARD, valid_clipboard_text,
    },
    net::{self, Identity},
    transfer::{self, Action as FileAction, Direction as FileDirection, Failure as FileFailure, Reply as FileReply},
};

struct Lab {
    identity: Identity,
    pair: Pairing,
    trusted: Mutex<HashMap<String, Permissions>>,
    active: Mutex<Option<Active>>,
    media: MediaServer,
    announced_media: Option<u16>,
    picture: Option<Arc<Vec<u8>>>,
    hevc: Option<Clip>,
    smooth: Option<Clip>,
    first_inventory: AtomicBool,
    clipboard: Option<Mutex<Option<String>>>,
    chat: bool,
    files: Option<FileLab>,
}

struct FileLab {
    source: PathBuf,
    target: PathBuf,
    mode: String,
}

struct Active {
    owner: u64,
    epoch: u64,
    live: Arc<AtomicBool>,
    idr: Arc<AtomicBool>,
    chat: ChatRoom,
    files: Option<Arc<SessionFiles>>,
}

#[derive(Clone)]
struct Clip {
    frames: Arc<Vec<(Vec<u8>, bool)>>,
    width: u32,
    height: u32,
    fps: u32,
}

impl Clip {
    fn hevc(var: &str, width: u32, height: u32, fps: u32) -> Result<Option<Self>> {
        let Some(path) = std::env::var_os(var) else {
            return Ok(None);
        };
        let data = std::fs::read(path)?;
        // libx265 writes one access unit delimiter before each frame in these
        // lab clips. Keep the whole access unit, including codec parameters.
        let nals: Vec<_> = data
            .windows(4)
            .enumerate()
            .filter_map(|(i, bytes)| {
                (bytes[..3] == [0, 0, 1]).then(|| {
                    let start = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
                    (start, (bytes[3] >> 1) & 63)
                })
            })
            .collect();
        let mut boundaries: Vec<_> = nals
            .iter()
            .filter(|(_, ty)| *ty == 35)
            .map(|(i, _)| *i)
            .collect();
        ensure!(
            !boundaries.is_empty(),
            "{var} must contain HEVC access unit delimiters"
        );
        boundaries[0] = 0;
        boundaries.push(data.len());
        let mut current = 0;
        let mut frames = Vec::new();
        for range in boundaries.windows(2) {
            let mut random_access = false;
            while current < nals.len() && nals[current].0 < range[1] {
                random_access |= (16..=21).contains(&nals[current].1);
                current += 1;
            }
            frames.push((data[range[0]..range[1]].to_vec(), random_access));
        }
        ensure!(
            frames[0].1,
            "{var} must begin with an HEVC random-access frame"
        );
        Ok(Some(Self {
            frames: Arc::new(frames),
            width,
            height,
            fps,
        }))
    }

    fn broken_hevc() -> Self {
        // HEVC picture header without VPS/SPS/PPS. Proves that received media
        // without a usable first frame triggers an in-session AVC fallback.
        Self {
            frames: Arc::new(vec![(vec![0, 0, 0, 1, 0x26, 1, 0x80], true)]),
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

impl Lab {
    fn inventory(include_temporary: bool) -> DisplayList {
        let screen = |id: &str, name: &str, x, y| DisplayInfo {
            id: id.into(),
            name: name.into(),
            x,
            y,
            width: 640,
            height: 480,
            pixel_width: 640,
            pixel_height: 480,
            rotation: 0,
        };
        let mut displays = vec![
            screen("left", "Fixture left", -640, 0),
            screen("right", "Fixture right", 0, 240),
        ];
        if include_temporary {
            displays.push(screen("temporary", "Fixture removable display", -640, 0));
        }
        DisplayList {
            displays,
            default_id: Some("left".into()),
            all: true,
            max_width: 1280,
            max_height: 720,
        }
    }
}

impl Host for Lab {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn name(&self) -> String {
        "Streetlight Android bridge fixture".into()
    }
    fn is_trusted(&self, fp: &str) -> bool {
        self.device_permissions(fp).is_some()
    }
    fn remember(&self, p: PairedClient) -> Result<()> {
        let mut grant = Permissions::basic(
            true,
            self.clipboard.is_none() && !self.chat && !p.name.ends_with("view-only"),
            true,
        );
        if self.clipboard.is_some() {
            grant.clipboard_read = !p.name.ends_with("write-only");
            grant.clipboard_write = !p.name.ends_with("read-only");
        }
        grant.chat = self.chat && !p.name.ends_with("no-chat");
        grant.file_send = self.files.is_some();
        grant.file_receive = self.files.is_some();
        self.trusted.lock().unwrap().insert(p.fingerprint, grant);
        Ok(())
    }
    fn device_permissions(&self, fp: &str) -> Option<Permissions> {
        self.trusted.lock().unwrap().get(fp).copied()
    }
    fn new_device_permissions(&self) -> Permissions {
        Permissions::basic(true, false, true)
    }
    fn capabilities(&self) -> DesktopCapabilities {
        let mut codecs = vec![Codec::H264];
        if self.hevc.is_some() || self.smooth.is_some() {
            codecs.push(Codec::Hevc);
        }
        let mut extensions = if self.picture.is_some() {
            vec![DISPLAY_SELECTION]
        } else {
            Vec::new()
        };
        if self.clipboard.is_some() {
            extensions.push(TEXT_CLIPBOARD);
        }
        extensions.push(streetlight_proto::control::SEALED_PROBE);
        if self.chat { extensions.push(SESSION_CHAT); }
        if self.files.is_some() { extensions.push(transfer::FILE_TRANSFER); }
        DesktopCapabilities {
            codecs,
            mirror: true,
            audio: true,
            keyboard_mouse: true,
            touch: self.picture.is_some(),
            extensions,
            ..Default::default()
        }
    }
    fn pairing(&self) -> &Pairing {
        &self.pair
    }
    fn apps(&self) -> Vec<AppInfo> {
        Vec::new()
    }
    fn clipboard(
        &self,
        owner: u64,
        fingerprint: &str,
        request: ClipboardRequest,
    ) -> ClipboardReply {
        let Some(buffer) = &self.clipboard else {
            return ClipboardReply::Unavailable;
        };
        let active = self.active.lock().unwrap();
        let grants = self.trusted.lock().unwrap();
        if !active
            .as_ref()
            .is_some_and(|a| a.owner == owner && a.epoch == request.epoch)
            || !grants
                .get(fingerprint)
                .is_some_and(|p| request.action.allowed(*p))
        {
            return ClipboardReply::Denied;
        }
        let mut buffer = buffer.lock().unwrap();
        match request.action {
            ClipboardAction::Read => {
                println!("Fixture clipboard read");
                ClipboardReply::Text(buffer.clone())
            }
            ClipboardAction::Write(text) if valid_clipboard_text(&text) => {
                if let Some(expected) = std::env::var_os("STREETLIGHT_TEST_EXPECT_CLIPBOARD")
                    && expected != text.as_str()
                {
                    return ClipboardReply::InvalidText;
                }
                println!("Fixture clipboard write");
                *buffer = Some(text);
                ClipboardReply::Written
            }
            ClipboardAction::Write(_) => ClipboardReply::InvalidText,
            // This fixture only advertises plain text.
            ClipboardAction::ReadRich { .. } | ClipboardAction::WriteRich(_) => ClipboardReply::Unavailable,
        }
    }
    fn chat(&self, owner: u64, _: &str, _: bool, request: ChatRequest) -> ChatReply {
        let mut active = self.active.lock().unwrap();
        let Some(active) = active.as_mut().filter(|a| a.owner == owner && a.epoch == request.epoch) else {
            return ChatReply::Denied;
        };
        let reply = active.chat.exchange(ChatAuthor::Viewer, request.action);
        if matches!(reply, ChatReply::Posted(2)) {
            println!("Fixture guest or viewer posted a message");
            active.chat.exchange(ChatAuthor::Host, ChatAction::Post("Fixture received the message.".into()));
        }
        reply
    }
    fn transfer(&self, owner: u64, fingerprint: &str, request: transfer::Request) -> FileReply {
        let room = self.active.lock().unwrap().as_ref()
            .filter(|active| active.owner == owner && active.epoch == request.epoch)
            .and_then(|active| active.files.clone());
        let Some((room, fixture)) = room.zip(self.files.as_ref()) else { return FileReply::Failed(FileFailure::Denied); };
        let direction = request.action.direction();
        let cancelling = matches!(request.action, FileAction::Cancel { .. });
        if fixture.mode == "revoke" && matches!(request.action, FileAction::Pull { offset: 1.., .. }) {
            room.revoke(direction);
            if let Some(grant) = self.trusted.lock().unwrap().get_mut(fingerprint) { grant.file_send = false; }
            println!("Fixture file grant revoked during read");
            return FileReply::Failed(FileFailure::Denied);
        }
        let reply = room.exchange(request.action);
        if let FileReply::Accepted(id) = reply && fixture.mode != "cancel" {
            if room.approve(id, &fixture.target, false).is_err() { return FileReply::Failed(FileFailure::Io); }
        }
        if cancelling { println!("Fixture file transfer cancelled"); }
        match &reply {
            FileReply::Chunk(bytes) => println!("Fixture file download chunk {}", bytes.len()),
            FileReply::Progress { phase: transfer::Phase::Complete, done } => println!("Fixture file complete {direction:?} {done}"),
            _ => {}
        }
        reply
    }
    fn displays(&self) -> Result<DisplayList> {
        Ok(Self::inventory(
            self.first_inventory.swap(false, Ordering::Relaxed),
        ))
    }
    fn start_display(
        &self,
        req: StreamRequest,
        target: DisplayTarget,
        owner: u64,
        client: String,
        fingerprint: &str,
        peer: std::net::SocketAddr,
        caps: &ClientCaps,
        access: Permissions,
    ) -> Result<(StreamInfo, Permissions)> {
        ensure!(
            Self::inventory(false).selection(Some(&target)).is_some(),
            "unknown fixture display"
        );
        println!("Fixture display {target:?}");
        self.start(req, owner, client, fingerprint, peer, caps, access)
    }
    fn start(
        &self,
        req: StreamRequest,
        owner: u64,
        _: String,
        _: &str,
        peer: std::net::SocketAddr,
        _: &ClientCaps,
        access: Permissions,
    ) -> Result<(StreamInfo, Permissions)> {
        let mut active = self.active.lock().unwrap();
        ensure!(active.is_none(), "fixture already streaming");
        let clip = match (req.codec, req.display.height, req.display.fps) {
            (Codec::Hevc, 1080, 60) => self
                .smooth
                .clone()
                .context("fixture encoder does not offer 1080p60 HEVC")?,
            (Codec::Hevc, 720, 30) => self
                .hevc
                .clone()
                .context("fixture encoder does not offer 720p30 HEVC")?,
            (Codec::H264, 720, 30) => {
                let video = self
                    .picture
                    .as_ref()
                    .map(|data| data.as_ref().clone())
                    .unwrap_or_else(|| {
                        // Framed test bytes, not a claim of H.264 decoder validation.
                        let mut video = vec![0x42; 320 * 1024];
                        video[..5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
                        video
                    });
                Clip {
                    frames: Arc::new(vec![(video, true)]),
                    width: 1280,
                    height: 720,
                    fps: 30,
                }
            }
            _ => anyhow::bail!("fixture encoder does not offer the requested video format"),
        };
        let keys = SessionKeys::new(&req);
        let (key, token) = (keys.key, keys.token);
        let epoch = u64::from_le_bytes(token[..8].try_into().unwrap()).max(1);
        self.media.begin(keys, peer.ip());
        let live = Arc::new(AtomicBool::new(true));
        let idr = Arc::new(AtomicBool::new(false));
        let mut chat = ChatRoom::new(self.chat && access.chat);
        if chat.is_open() {
            chat.exchange(ChatAuthor::Host, ChatAction::Post("Fixture ready\nこんにちは".into()));
        }
        let files = if let Some(fixture) = &self.files {
            let room = Arc::new(SessionFiles::new(access));
            if room.allows(FileDirection::ToViewer) {
                room.offer_path(&fixture.source).map_err(|issue| anyhow::anyhow!("fixture file offer: {issue:?}"))?;
            }
            Some(room)
        } else { None };
        *active = Some(Active {
            owner,
            epoch,
            live: live.clone(),
            idr: idr.clone(),
            chat,
            files,
        });
        let media = self.media.clone();
        let frames = clip.frames.clone();
        println!(
            "Fixture video {:?} {}x{}@{}",
            req.codec, clip.width, clip.height, clip.fps
        );
        let period = if self.picture.is_none() && req.codec == Codec::H264 {
            Duration::from_millis(55)
        } else {
            Duration::from_secs_f64(1.0 / f64::from(clip.fps))
        };
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(period);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut cursor = 0;
            loop {
                tick.tick().await;
                if !live.load(Ordering::Acquire) {
                    return;
                }
                if idr.swap(false, Ordering::Relaxed) {
                    cursor = 0;
                }
                let (data, keyframe) = &frames[cursor];
                let now = streetlight_proto::now_us() as u32;
                let queued = media.send_if_epoch(
                    epoch,
                    MediaMsg::Video {
                        data: data.clone(),
                        keyframe: *keyframe,
                        capture_us: now,
                    },
                );
                // A producer-side drop invalidates following delta frames.
                cursor = if queued {
                    (cursor + 1) % frames.len()
                } else {
                    0
                };
                if access.audio {
                    media.send_if_epoch(
                        epoch,
                        MediaMsg::Audio {
                            data: vec![0xf8, 0xff, 0xfe],
                            capture_us: now,
                        },
                    );
                }
            }
        });
        Ok((
            StreamInfo {
                codec: req.codec,
                color: ColorSpace::Sdr709,
                width: clip.width,
                height: clip.height,
                fps: clip.fps,
                media_port: self.announced_media.unwrap_or(self.media.port),
                key,
                token,
                cursor_metadata: false,
                audio_channels: if access.audio { 2 } else { 0 },
                audio_sample_rate: 48_000,
            },
            access,
        ))
    }
    fn stop(&self, owner: u64) {
        let mut active = self.active.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|current| current.owner == owner)
        {
            if let Some(current) = active.take() {
                current.live.store(false, Ordering::Release);
            }
            self.media.end();
        }
    }
    fn request_idr(&self, owner: u64) {
        if let Some(active) = self
            .active
            .lock()
            .unwrap()
            .as_ref()
            .filter(|active| active.owner == owner)
        {
            active.idr.store(true, Ordering::Relaxed);
        }
    }
    fn set_bitrate(&self, _: u64, kbps: u32) {
        println!("Fixture bitrate {kbps}");
    }
    fn feedback(&self, _: u64, _: Feedback) {}

    fn spawn_platform_tasks(self: Arc<Self>, conn: quinn::Connection, owner: u64) {
        tokio::spawn(async move {
            let Ok(mut stream) = conn.accept_uni().await else {
                return;
            };
            while let Ok(Some(ev)) = net::recv_msg::<InputEvent>(&mut stream).await {
                let epoch = self
                    .active
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|active| active.owner == owner)
                    .map(|active| active.epoch);
                if let Some(epoch) = epoch
                    && let Some(ev) = ev.for_epoch(self.picture.as_ref().map(|_| epoch))
                {
                    println!("Fixture received {ev:?}");
                }
            }
        });
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let bind: SocketAddr = args
        .next()
        .context("usage: android_bridge_lab ADDRESS:PORT SCRATCH_DIRECTORY")?
        .parse()?;
    let scratch = PathBuf::from(args.next().context("scratch directory required")?);
    ensure!(
        bind.port() >= 1024 && !bind.ip().is_unspecified(),
        "use a specific test address and alternate port"
    );
    ensure!(
        scratch.is_absolute() && scratch.is_dir(),
        "use an existing absolute scratch directory"
    );
    let pin = std::env::var("STREETLIGHT_ANDROID_TEST_PIN").ok();
    let pin_file = std::env::var_os("STREETLIGHT_ANDROID_TEST_PIN_FILE").map(PathBuf::from);
    let stop_file = std::env::var_os("STREETLIGHT_ANDROID_TEST_STOP_FILE").map(PathBuf::from);
    let revoke_file =
        std::env::var_os("STREETLIGHT_ANDROID_TEST_CLIPBOARD_REVOKE").map(PathBuf::from);
    let chat_revoke_file =
        std::env::var_os("STREETLIGHT_ANDROID_TEST_CHAT_REVOKE").map(PathBuf::from);
    let chat = std::env::var_os("STREETLIGHT_ANDROID_TEST_CHAT").is_some();
    let files = std::env::var("STREETLIGHT_TEST_FILES").ok().map(|mode| FileLab {
        source: scratch.join("file-offer"), target: scratch.join("upload"), mode,
    });
    let clipboard = std::env::var_os("STREETLIGHT_ANDROID_TEST_CLIPBOARD")
        .map(|_| Mutex::new(Some("Fixture clipboard\nこんにちは 🌍\n".to_owned())));
    ensure!(
        pin.as_ref()
            .is_some_and(|pin| pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit()))
            || pin_file.is_some(),
        "supply a four-digit fixture PIN or a file for local one-shot approvals"
    );
    let picture = std::env::var_os("STREETLIGHT_ANDROID_TEST_AVC")
        .map(std::fs::read)
        .transpose()?
        .map(Arc::new);
    let hevc = if std::env::var_os("STREETLIGHT_ANDROID_TEST_BROKEN_HEVC").is_some() {
        Some(Clip::broken_hevc())
    } else {
        Clip::hevc("STREETLIGHT_ANDROID_TEST_HEVC", 1280, 720, 30)?
    };
    let smooth = Clip::hevc("STREETLIGHT_ANDROID_TEST_HEVC_1080", 1920, 1080, 60)?;
    let announced_media = std::env::var("STREETLIGHT_ANDROID_TEST_MEDIA_ANNOUNCE")
        .ok()
        .map(|port| port.parse::<u16>())
        .transpose()?;
    ensure!(
        announced_media.is_none_or(|port| port >= 1024),
        "use an alternate test-only port for the media relay"
    );
    let state = Arc::new(Lab {
        identity: Identity::load_or_create(&scratch, "android-fixture")?,
        pair: Pairing::new(tokio::sync::watch::channel(0).0),
        active: Mutex::new(None),
        trusted: Mutex::new(HashMap::new()),
        media: MediaServer::bind(0)?,
        announced_media,
        picture,
        hevc,
        smooth,
        first_inventory: AtomicBool::new(true),
        clipboard,
        chat,
        files,
    });
    let server = quinn::Endpoint::server(net::desktop_server_config(&state.identity)?, bind)?;
    let approve = state.clone();
    tokio::spawn(async move {
        loop {
            if let Some(path) = &chat_revoke_file && std::fs::remove_file(path).is_ok() {
                if let Some(active) = approve.active.lock().unwrap().as_mut() { active.chat.close(); }
                for grant in approve.trusted.lock().unwrap().values_mut() { grant.chat = false; }
                println!("Fixture chat revoked");
            }
            if let Some(path) = &revoke_file
                && std::fs::remove_file(path).is_ok()
            {
                for grant in approve.trusted.lock().unwrap().values_mut() {
                    grant.clipboard_read = false;
                    grant.clipboard_write = false;
                }
                println!("Fixture clipboard revoked");
            }
            if let Some(path) = &stop_file
                && std::fs::remove_file(path).is_ok()
            {
                let owner = approve
                    .active
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|active| active.owner);
                if let Some(owner) = owner {
                    println!("Fixture explicitly stopped the shared session");
                    approve
                        .pair
                        .disconnect_owner(owner, b"synthetic host stopped sharing");
                }
            }
            if let Some(prompt) = approve.pair.pending()
                && !prompt.client_name.ends_with("cancel")
            {
                let fresh = pin_file
                    .as_ref()
                    .and_then(|path| {
                        let value = std::fs::read_to_string(path).ok()?;
                        let value = value.trim();
                        if value.len() != 4 || !value.bytes().all(|b| b.is_ascii_digit()) {
                            return None;
                        }
                        std::fs::remove_file(path).ok()?;
                        Some(value.to_owned())
                    })
                    .or_else(|| pin.clone());
                if let Some(fresh) = fresh {
                    let guest_chat = approve.chat && prompt.client_name.ends_with("guest-chat");
                    let guest = guest_chat || (approve.chat && prompt.client_name.ends_with("guest-no-chat"));
                    approve.pair.respond_with_chat(Some(prompt.owner), Some(fresh), !guest, guest_chat);
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    println!(
        "Android bridge test fixture on {bind}, media UDP {}",
        state.media.port
    );
    tokio::select! {
        _ = control::serve(state, server) => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
