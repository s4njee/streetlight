//! The desktop service's Rust API end to end on loopback: a fake platform behind `Service`, the
//! real client-core viewer in front. Pairing through `changes`/`respond`, a grant change, start,
//! video delivery, typed input, and stop releasing the platform.
#![cfg(feature = "desktop")]

use std::{sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}, time::{Duration, Instant}};

use streetlight_client_core::{Client, ClientCaps, Codec, ColorSpace, ConnectOptions, DisplayRequest, MediaSink, StreamRequest, VideoFrame};
use streetlight_host_core::history::VisitKind;
use streetlight_host_core::desktop::{Approval, Config, DesktopPlatform, LockKey, Service, StreamFormat};
use streetlight_proto::control::{AppDetails, ChatAction, ChatReply, ClipboardAction, ClipboardContent, ClipboardReply, CurtainMode, DisplayInfo, DisplayList, DisplayTarget, InputEvent, Permissions, WakeRelayReply, WakeTarget};

#[derive(Default)]
struct Fake {
    sound_channels: std::sync::atomic::AtomicU8,
    has_apps: AtomicBool,
    locked: AtomicBool,
    /// Typed on the lock screen; Enter as a line break
    password: Mutex<String>,
    used_up: Mutex<Vec<String>>,
    locks_after: Mutex<Option<Duration>>,
    opened: Mutex<Vec<Option<String>>>,
    launched: Mutex<Vec<String>>,
    kept: Mutex<Option<String>>,
    started: Mutex<Vec<(u64, StreamFormat)>>,
    stopped: Mutex<Vec<u64>>,
    /// Streams whose connection dropped
    lost: Mutex<Vec<u64>>,
    input: Mutex<Vec<(u64, InputEvent)>>,
    dragged: Mutex<Option<(u64, std::path::PathBuf)>>,
    h264_444: AtomicBool,
    text_clipboard: AtomicBool,
    rich_clipboard: AtomicBool,
    clipboard: Mutex<Option<ClipboardContent>>,
    wake_relay: AtomicBool,
    wake_packets: Mutex<Vec<WakeTarget>>,
    curtain: AtomicBool,
    input_only: AtomicBool,
    input_only_epochs: Mutex<Vec<u64>>,
    input_only_stops: Mutex<Vec<u64>>,
    gamepads: AtomicBool,
    /// Microphones turned on and off, and the sound of the one that is on
    microphones: Mutex<Vec<(String, bool)>>,
    heard: Mutex<Vec<f32>>,
    dualsense: AtomicBool,
    displays: Mutex<Option<DisplayList>>,
    cursor: AtomicBool,
    draws_pointer: AtomicBool,
    touch: AtomicBool,
    text: AtomicBool,
    pen: AtomicBool,
    /// What the capture really delivers, 0 when the platform doesn't know.
    capture_rate: std::sync::atomic::AtomicU32,
    resizes: AtomicBool,
    /// A size the platform can't give a monitor
    refused_width: std::sync::atomic::AtomicU32,
    resized: Mutex<Vec<(u64, u64, StreamFormat)>>,
    /// Viewers said to start or stop recording (DESK-15)
    notices: Mutex<Vec<(String, bool)>>,
    /// Viewers said to be here, and whether they control (TRUST-3)
    joined: Mutex<Vec<(VisitKind, bool)>>,
}

impl DesktopPlatform for Fake {
    fn locked(&self) -> bool { self.locked.load(Ordering::Relaxed) }
    fn supports_unlock(&self) -> bool { true }
    fn type_on_lock(&self, key: LockKey) -> Result<bool, String> {
        self.password.lock().unwrap().push(match key {
            LockKey::Char('é') => return Ok(false),
            LockKey::Char(c) => c,
            LockKey::Key { down: true, .. } => 'k',
            LockKey::Key { .. } => return Ok(true),
            LockKey::Enter => '\n',
        });
        Ok(true)
    }
    fn opened(&self, viewer: Option<&str>) { self.opened.lock().unwrap().push(viewer.map(str::to_owned)); }
    fn tries_used_up(&self, viewer: &str) { self.used_up.lock().unwrap().push(viewer.to_owned()); }
    fn locks_after(&self, _lost: bool) -> Option<Duration> { *self.locks_after.lock().unwrap() }
    fn lock(&self) { self.locked.store(true, Ordering::Relaxed); }
    fn audio_channels(&self) -> u8 { self.sound_channels.load(Ordering::Relaxed).max(2) }
    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String> {
        self.started.lock().unwrap().push((epoch, format.clone()));
        Ok(())
    }
    fn stop(&self, epoch: u64) { self.stopped.lock().unwrap().push(epoch); }
    fn shows_recording(&self) -> bool { true }
    fn joined(&self, _viewer: &str, kind: VisitKind, control: bool) { self.joined.lock().unwrap().push((kind, control)); }
    fn recording(&self, viewer: &str, on: bool) { self.notices.lock().unwrap().push((viewer.to_owned(), on)); }
    fn supports_microphone(&self) -> bool { true }
    fn start_microphone(&self, viewer: &str) -> Result<(), String> { self.microphones.lock().unwrap().push((viewer.to_owned(), true)); Ok(()) }
    fn microphone(&self, pcm: &[f32]) { self.heard.lock().unwrap().extend(pcm); }
    fn stop_microphone(&self, viewer: &str) { self.microphones.lock().unwrap().push((viewer.to_owned(), false)); }
    fn stop_lost(&self, epoch: u64) { self.lost.lock().unwrap().push(epoch); }
    fn supports_apps(&self) -> bool { self.has_apps.load(Ordering::Relaxed) }
    fn supports_wake_relay(&self) -> bool {
        self.wake_relay.load(Ordering::Relaxed)
    }
    fn send_wake(&self, targets: &[WakeTarget]) -> Result<bool, String> {
        self.wake_packets.lock().unwrap().extend_from_slice(targets);
        Ok(true)
    }
    fn supports_curtain(&self) -> bool { self.curtain.load(Ordering::Relaxed) }
    fn supports_input_only(&self) -> bool { self.input_only.load(Ordering::Relaxed) }
    fn start_input_only(&self, epoch: u64, _fingerprint: &str) -> Result<(), String> {
        self.input_only_epochs.lock().unwrap().push(epoch);
        Ok(())
    }
    fn input_only(&self, epoch: u64, event: InputEvent) {
        self.input.lock().unwrap().push((epoch, event));
    }
    fn stop_input_only(&self, epoch: u64) {
        self.input_only_stops.lock().unwrap().push(epoch);
    }
    fn virtual_display_limit(&self) -> Option<(u32, u32)> {
        (self.supports_curtain() || self.resizes.load(Ordering::Relaxed)).then_some((1920, 1080))
    }
    fn resizes_displays(&self) -> bool { self.resizes.load(Ordering::Relaxed) }
    fn resize_display(&self, old: u64, epoch: u64, format: &StreamFormat, previous: &StreamFormat) -> Result<bool, String> {
        let refused = format.width == self.refused_width.load(Ordering::Relaxed);
        self.resized.lock().unwrap().push((old, epoch, if refused { previous } else { format }.clone()));
        Ok(!refused)
    }
    fn app_details(&self) -> Vec<AppDetails> {
        assert!(self.supports_apps());
        vec![AppDetails { id: "steam:123".into(), name: "Installed Game".into(),
            launch_uri: Some("steam://rungameid/123".into()), artwork_url: Some("https://example.test/header.jpg".into()) }]
    }
    fn app_capture_limits(&self, app: &AppDetails) -> Option<(u32, u32)> {
        (app.id == "steam:123").then_some((3840, 2160))
    }
    fn app_session(&self) -> Option<(String, bool, Option<std::time::Duration>)> {
        self.kept.lock().unwrap().clone().map(|id| (id, false, Some(std::time::Duration::from_secs(60))))
    }
    fn quit_app(&self, id: &str) -> bool {
        let mut kept = self.kept.lock().unwrap();
        kept.as_deref() == Some(id) && kept.take().is_some()
    }
    fn capture_fps(&self, _epoch: u64) -> Option<u32> {
        Some(self.capture_rate.load(Ordering::Relaxed)).filter(|&fps| fps > 0)
    }
    fn resume_size(&self, id: &str) -> Option<(u32, u32)> {
        (self.kept.lock().unwrap().as_deref() == Some(id)).then_some((800, 448))
    }
    fn app_artwork(&self, app: &AppDetails) -> Option<Vec<u8>> {
        (app.id == "steam:123").then(|| b"\x89PNG\r\n\x1a\nart".to_vec())
    }
    fn launch_app(&self, app: &AppDetails) -> Result<(), String> {
        self.launched.lock().unwrap().push(app.id.clone());
        Ok(())
    }
    fn input(&self, epoch: u64, event: InputEvent) { self.input.lock().unwrap().push((epoch, event)); }
    fn accepts_gamepads(&self) -> bool { self.gamepads.load(Ordering::Relaxed) }
    fn presents_dualsense(&self) -> bool { self.dualsense.load(Ordering::Relaxed) }
    fn supports_display_selection(&self) -> bool { self.displays.lock().unwrap().is_some() }
    fn display_list(&self) -> Result<DisplayList, String> { self.displays.lock().unwrap().clone().ok_or("none".into()) }
    fn supports_cursor_metadata(&self) -> bool { self.cursor.load(Ordering::Relaxed) }
    fn draws_app_pointer(&self) -> bool { self.draws_pointer.load(Ordering::Relaxed) }
    fn supports_touch(&self) -> bool { self.touch.load(Ordering::Relaxed) }
    fn supports_pen(&self) -> bool { self.pen.load(Ordering::Relaxed) }
    fn supports_text(&self) -> bool { self.text.load(Ordering::Relaxed) }
    fn source_size(&self, selected: &[&DisplayInfo]) -> Option<(u32, u32)> {
        let [display] = selected else { return None };
        Some((display.pixel_width, display.pixel_height))
    }
    fn supports_dragged_file(&self) -> bool { true }
    fn supports_h264_444(&self) -> bool { self.h264_444.load(Ordering::Relaxed) }
    fn clipboard_available(&self) -> bool { self.text_clipboard.load(Ordering::Relaxed) }
    fn rich_clipboard_available(&self) -> bool { self.rich_clipboard.load(Ordering::Relaxed) }
    fn clipboard(&self, _: u64, action: ClipboardAction) -> ClipboardReply {
        let mut clipboard = self.clipboard.lock().unwrap();
        match action {
            ClipboardAction::Read => ClipboardReply::Text(clipboard.as_ref().and_then(|content| match content {
                ClipboardContent::Text(text) => Some(text.clone()),
                _ => None,
            })),
            ClipboardAction::Write(text) => {
                *clipboard = Some(ClipboardContent::Text(text));
                ClipboardReply::Written
            }
            ClipboardAction::ReadRich { known } => match &*clipboard {
                Some(content) if known == Some(content.digest()) => ClipboardReply::Unchanged,
                content => ClipboardReply::Content(content.clone()),
            },
            ClipboardAction::WriteRich(content) => {
                *clipboard = Some(content);
                ClipboardReply::Written
            }
        }
    }
    fn take_dragged_file(&self, epoch: u64) -> Option<std::path::PathBuf> {
        let mut dragged = self.dragged.lock().unwrap();
        if dragged.as_ref().is_some_and(|(active, _)| *active == epoch) {
            return dragged.take().map(|(_, path)| path);
        }
        None
    }
}

#[test]
fn wake_addresses_require_a_remembered_view_grant() {
    let remembered_dir = tempfile::tempdir().unwrap();
    let guest_dir = tempfile::tempdir().unwrap();
    let target = WakeTarget { address: "192.0.2.1".parse().unwrap(), mac: [2, 1, 2, 3, 4, 5] };
    for (dir, remember) in [(guest_dir.path(), false), (remembered_dir.path(), true)] {
        let host_dir = tempfile::tempdir().unwrap();
        let mut config = Config::new("wake grant test", host_dir.path(), 640, 360);
        (config.loopback_only, config.control_port, config.media_port) = (true, 0, 0);
        config.wake_targets = vec![target];
        let fake = Arc::new(Fake::default());
        fake.wake_relay.store(true, Ordering::Relaxed);
        let service = Service::open(config, fake.clone()).unwrap();
        let port = service.port();
        let client = connect(port, dir);
        assert!(client.wake_targets().is_err());
        assert!(client.relay_wake(vec![target]).is_err());
        let pairing = std::thread::spawn(move || {
            assert!(client.pair("4821").unwrap());
            client
        });
        wait("pairing prompt", || service.status().pending.is_some());
        assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), remember, false));
        let client = pairing.join().unwrap();
        if remember {
            assert_eq!(client.wake_targets().unwrap().unwrap(), [target]);
            let known = streetlight_client_core::store::KnownHosts::load(dir);
            assert_eq!(known.hosts[0].wake_targets, [target], "kept for when the host sleeps");
            let matched = service.status().devices.remove(0);
            service.set_device_policy(&matched.fingerprint, Some(Permissions::default())).unwrap();
            assert!(connect(port, dir).wake_targets().is_err());
        } else {
            assert!(client.wake_targets().is_err());
            assert_eq!(
                client.relay_wake(vec![target]).unwrap(),
                Some(WakeRelayReply::Denied),
            );
        }
        assert!(fake.wake_packets.lock().unwrap().is_empty());
    }
}

#[test]
fn wake_relay_checks_the_current_device_grant_and_rate_limit() {
    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.wake_relay.store(true, Ordering::Relaxed);
    let mut config = Config::new("wake relay test", host_dir.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port) = (true, 0, 0);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let client = connect(port, viewer_dir.path());
    let target = WakeTarget {
        address: "192.0.2.1".parse().unwrap(),
        mac: [2, 1, 2, 3, 4, 5],
    };

    let pairing = std::thread::spawn(move || {
        assert!(client.pair("4821").unwrap());
        client
    });
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(
        service.status().pending.unwrap().owner,
        Some("4821"),
        true,
        false,
    ));
    let client = pairing.join().unwrap();
    let device = service.status().devices.remove(0);
    let change_wake = |wake| {
        service
            .set_device_grants_with_wake(
                &device.fingerprint,
                device.permissions,
                device.gamepad,
                device.apps,
                wake,
            )
            .unwrap();
    };
    let send = |client: &Client| client.relay_wake(vec![target]).unwrap();

    assert!(!device.wake);
    assert_eq!(send(&client), Some(WakeRelayReply::Denied));
    change_wake(true);
    assert_eq!(send(&client), Some(WakeRelayReply::Sent));
    assert_eq!(send(&client), Some(WakeRelayReply::RateLimited));
    change_wake(false);
    assert_eq!(send(&client), Some(WakeRelayReply::Denied));
    assert_eq!(*fake.wake_packets.lock().unwrap(), [target]);
}

#[test]
fn curtain_requires_a_remembered_grant_and_revoking_it_stops_the_curtain() {
    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.curtain.store(true, Ordering::Relaxed);
    let mut config = Config::new("curtain test", host_dir.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port) = (true, 0, 0);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let client = connect(port, viewer_dir.path());
    let pairing = std::thread::spawn(move || {
        assert!(client.pair("4821").unwrap());
        client
    });
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), true, false));
    let client = pairing.join().unwrap();
    let device = service.status().devices.remove(0);
    assert!(!device.curtain);
    let request = StreamRequest {
        display: DisplayRequest { width: 640, height: 360, fps: 30, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 1000,
        fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None,
    };
    let mode = CurtainMode { local_input: true };
    let start = || client.start_session(request.clone(), None, Some(mode), Count(Arc::default()));
    assert!(start().unwrap_err().to_string().contains("not allowed"));
    assert!(fake.started.lock().unwrap().is_empty());
    let grant = |curtain| service.set_device_extended_grants(
        &device.fingerprint, device.permissions, device.gamepad, device.apps, device.wake, curtain,
    ).unwrap();
    grant(true);
    start().unwrap();
    let (epoch, format) = fake.started.lock().unwrap()[0].clone();
    assert_eq!(format.curtain, Some(mode));
    assert!(format.layout.is_some());
    grant(false);
    wait("capture stop", || fake.stopped.lock().unwrap().contains(&epoch));
    let check = connect(port, viewer_dir.path());
    check.start(request.clone(), Count(Arc::default())).unwrap();
    assert_eq!(fake.started.lock().unwrap().last().unwrap().1.curtain, None);

    // DESK-8: a viewer that asked for the privacy screen gets it with every stream, or no stream.
    check.stop();
    check.set_privacy_screen(Some(mode));
    let refused = check.start(request.clone(), Count(Arc::default())).unwrap_err().to_string();
    assert!(refused.contains("not allowed"), "{refused}");
    grant(true);
    let refused = check.start_display(request.clone(), Some(DisplayTarget::All), Count(Arc::default())).unwrap_err().to_string();
    assert!(refused.contains("monitor of the stream's own"), "{refused}");
    check.start(request, Count(Arc::default())).unwrap();
    assert_eq!(fake.started.lock().unwrap().last().unwrap().1.curtain, Some(mode));
}

#[test]
fn remembered_input_only_control_never_starts_a_media_capture() {
    let host = tempfile::tempdir().unwrap();
    let viewer = tempfile::tempdir().unwrap();
    let mut config = Config::new("input test", host.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port) = (true, 0, 0);
    config.new_device_permissions = Permissions::basic(true, false, false);
    let fake = Arc::new(Fake::default());
    fake.input_only.store(true, Ordering::Relaxed);
    fake.text_clipboard.store(true, Ordering::Relaxed);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let dir = viewer.path().to_path_buf();
    let pairing = std::thread::spawn(move || connect(port, &dir).pair("4821").unwrap());
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());
    let viewer_path = viewer.path();
    let denied = connect(port, viewer_path);
    assert!(denied.start_input_only().unwrap_err().to_string().contains("not allowed"));
    assert!(fake.input_only_epochs.lock().unwrap().is_empty());
    drop(denied);

    let device = service.status().devices.remove(0);
    service.set_device_policy(&device.fingerprint, Some(Permissions {
        clipboard_read: true,
        clipboard_write: true,
        ..Permissions::basic(true, true, false)
    })).unwrap();
    let client = connect(port, viewer_path);
    let epoch = client.start_input_only().unwrap();
    assert!(service.status().format.is_none());
    assert_eq!(service.status().video_frames, 0);
    assert!(fake.started.lock().unwrap().is_empty());
    let key = InputEvent::Key { code: 30, down: true };
    client.send_input(key.clone());
    assert!(client.arm_viewer_input());
    client.send_input(key.clone());
    wait("input-only key", || !fake.input.lock().unwrap().is_empty());
    assert!(matches!(
        fake.input.lock().unwrap().as_slice(),
        [(received_epoch, InputEvent::Key { code: 30, down: true })] if *received_epoch == epoch
    ));
    client.clipboard_at(epoch, ClipboardAction::Write("kvm".into())).unwrap();
    assert_eq!(client.clipboard_at(epoch, ClipboardAction::Read).unwrap().as_deref(), Some("kvm"));
    client.stop();
    assert_eq!(*fake.input_only_stops.lock().unwrap(), [epoch]);
    assert!(service.status().client.is_none());
}

#[test]
fn app_grant_gates_catalog_and_direct_launch() {
    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.has_apps.store(true, Ordering::Relaxed);
    let mut config = Config::new("app grant test", host_dir.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port) = (true, 0, 0);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let path = viewer_dir.path().to_owned();
    let pairing = std::thread::spawn(move || connect(port, &path).pair("4821").unwrap());
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());

    let device = service.status().devices.remove(0);
    let client = connect(port, viewer_dir.path());
    let request = StreamRequest { display: DisplayRequest { width: 640, height: 360, fps: 30,
        scale: 1.0, virtual_display: false }, codec: Codec::H264, color: ColorSpace::Sdr709,
        bitrate_kbps: 1000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: Some("steam:123".into()) };

    assert!(!device.apps);
    assert!(client.supports_app_artwork());
    assert_eq!(client.app_artwork("steam:123").unwrap(), None);
    // A kept game is reported only to devices that may start apps.
    *fake.kept.lock().unwrap() = Some("steam:123".into());
    assert!(client.supports_app_sessions());
    assert_eq!(client.app_session().unwrap(), None);
    assert_eq!(client.quit_app("steam:123").unwrap(), None);
    assert!(fake.kept.lock().unwrap().is_some());
    assert_eq!(client.app_details().unwrap().len(), 1);
    assert_eq!(client.apps().unwrap()[0].id, "desktop");
    let denied = client.start(request.clone(), Count(Arc::default())).unwrap_err();
    assert!(denied.to_string().contains("not allowed to launch apps"));
    assert!(fake.started.lock().unwrap().is_empty());

    service.set_device_grants(&device.fingerprint, device.permissions, false, true).unwrap();
    let apps = client.app_details().unwrap();
    assert_eq!(apps[1].launch_uri.as_deref(), Some("steam://rungameid/123"));
    assert!(apps[1].artwork_url.is_some());
    assert_eq!(client.apps().unwrap()[1].id, "steam:123");
    assert_eq!(client.app_artwork("steam:123").unwrap().as_deref(), Some(&b"\x89PNG\r\n\x1a\nart"[..]));
    assert_eq!(client.app_artwork("steam:999").unwrap(), None);
    assert_eq!(client.app_artwork("desktop").unwrap(), None);
    let kept = client.app_session().unwrap().unwrap();
    assert_eq!((kept.id.as_str(), kept.name.as_str(), kept.live, kept.keep_seconds), ("steam:123", "Installed Game", false, Some(60)));
    // Behind the lock screen, no game starts, resumes or quits (DESK-13).
    fake.locked.store(true, Ordering::Relaxed);
    let locked = client.start(request.clone(), Count(Arc::default())).unwrap_err();
    assert!(locked.to_string().contains("the PC is locked"), "{locked}");
    assert!(client.quit_app("steam:123").unwrap().is_some());
    assert!(fake.kept.lock().unwrap().is_some() && fake.started.lock().unwrap().is_empty());
    fake.locked.store(false, Ordering::Relaxed);
    // Resuming asks the platform for the game at the size it was started at.
    let resumed = client.start(request.clone(), Count(Arc::default())).unwrap();
    assert_eq!((resumed.width, resumed.height), (800, 448));
    client.stop();
    assert_eq!(client.quit_app("steam:123").unwrap(), None);
    assert!(fake.kept.lock().unwrap().is_none());
    let fresh = client.start(request.clone(), Count(Arc::default())).unwrap();
    assert_eq!((fresh.width, fresh.height), (640, 360));
    let mut absent = request.clone();
    absent.app = Some("steam:999".into());
    let missing = client.start(absent, Count(Arc::default())).unwrap_err();
    assert!(missing.to_string().contains("not installed"));
    // Only the resumed stream, stopped above: a refused start leaves the running one alone.
    assert_eq!(fake.stopped.lock().unwrap().len(), 1);

    service.set_device_grants(&device.fingerprint, device.permissions, false, false).unwrap();
    assert_eq!(client.app_details().unwrap().len(), 1);
    assert!(client.start(request, Count(Arc::default())).is_err());
    // The resume and the fresh start.
    assert_eq!(*fake.launched.lock().unwrap(), ["steam:123", "steam:123"]);
}

#[test]
fn surround_and_legacy_stereo_negotiate_and_decode_on_the_same_host() {
    use std::sync::mpsc;
    use streetlight_proto::audio::Layout;

    struct Audio(mpsc::Sender<Vec<u8>>);
    impl MediaSink for Audio {
        fn video(&mut self, _: VideoFrame) {}
        fn audio(&mut self, bytes: &[u8]) {
            let _ = self.0.send(bytes.to_vec());
        }
    }

    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.sound_channels.store(8, Ordering::Relaxed);
    let mut config = Config::new("audio layout test", host_dir.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port) = (true, 0, 0);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let path = viewer_dir.path().to_owned();
    let pairing = std::thread::spawn(move || connect(port, &path).pair("4821").unwrap());
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());

    for layout in [Layout::Stereo, Layout::Surround51, Layout::Surround71] {
        let mut caps = client_caps();
        caps.audio_channels = layout.channels();
        let client = Client::connect(ConnectOptions { host: format!("127.0.0.1:{port}"),
            client_name: "layout test".into(), data_dir: viewer_dir.path().into(), caps }).unwrap().0;
        let request = StreamRequest { display: DisplayRequest { width: 640, height: 360, fps: 30,
            scale: 1.0, virtual_display: false }, codec: Codec::H264, color: ColorSpace::Sdr709,
            bitrate_kbps: 1000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
        let (send, receive) = mpsc::channel();
        let stream = client.start(request, Audio(send)).unwrap();
        assert_eq!((stream.audio_channels, stream.audio_sample_rate), (layout.channels(), 48_000));
        let (epoch, format) = fake.started.lock().unwrap().last().cloned().unwrap();
        assert!(format.audio);
        assert_eq!(format.audio_channels, layout.channels());
        let channels = usize::from(layout.channels());
        let test_channel = channels - 1;
        let mut input = vec![0.0; channels * 240];
        for (i, frame) in input.chunks_exact_mut(channels).enumerate() {
            frame[test_channel] = (std::f32::consts::TAU * i as f32 / 80.0).sin() * 0.5;
        }
        let (streams, coupled, map) = layout.opus();
        let mut surround = opus::MSDecoder::new(48_000, streams, coupled, map).unwrap();
        let mut legacy_stereo = opus::Decoder::new(48_000, opus::Channels::Stereo).unwrap();
        let mut maximum = vec![0.0f32; channels];
        let mut decoded = vec![0.0f32; input.len()];
        wait("surround packet and channel signal", || {
            service.pcm(epoch, &input);
            while let Ok(packet) = receive.try_recv() {
                let decoded_frames = if layout == Layout::Stereo {
                    legacy_stereo.decode_float(&packet, &mut decoded, false)
                } else {
                    surround.decode_float(&packet, &mut decoded, false)
                }.unwrap();
                assert_eq!(decoded_frames, 240);
                for frame in decoded.chunks_exact(channels) {
                    for (max, sample) in maximum.iter_mut().zip(frame) { *max = max.max(sample.abs()); }
                }
            }
            maximum[test_channel] > 0.2
        });
        assert!(maximum.iter().take(test_channel).all(|value| *value < 0.1), "{layout:?}: {maximum:?}");
        client.stop();
    }
}

#[test]
fn rich_clipboard_preserves_legacy_text_and_checks_session_and_grants() {
    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.text_clipboard.store(true, Ordering::Relaxed);
    let mut config = Config::new("clipboard test", host_dir.path(), 640, 480);
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let pairing = {
        let path = viewer_dir.path().to_owned();
        std::thread::spawn(move || connect(port, &path).pair("4821").unwrap())
    };
    wait("pairing prompt", || service.status().pending.is_some());
    let owner = service.status().pending.unwrap().owner;
    assert!(service.respond(owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());
    let device = service.status().devices.remove(0);
    let mut permissions = Permissions::basic(true, false, false);
    permissions.clipboard_read = true;
    permissions.clipboard_write = true;
    service.set_device_policy(&device.fingerprint, Some(permissions)).unwrap();
    let request = StreamRequest {
        display: DisplayRequest { width: 640, height: 480, fps: 30, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 5000, fec_percent: 20,
        pace_mbps: 0, max_shard_bytes: 1200, app: None,
    };
    let start = || {
        let client = connect(port, viewer_dir.path());
        let info = client.start(request.clone(), Count(Arc::default())).unwrap();
        (client, u64::from_le_bytes(info.token[..8].try_into().unwrap()))
    };

    let (client, old_epoch) = start();
    assert!(client.supports_text_clipboard());
    assert!(!client.supports_rich_clipboard());
    let text = "line 1\nGrüße 🌍";
    client.clipboard(ClipboardAction::Write(text.into())).unwrap();
    assert_eq!(client.clipboard(ClipboardAction::Read).unwrap().as_deref(), Some(text));
    fake.locked.store(true, Ordering::Relaxed);
    assert!(client.clipboard(ClipboardAction::Read).is_err(), "nothing is read behind the lock screen");
    assert!(client.clipboard(ClipboardAction::Write("behind the lock".into())).is_err());
    fake.locked.store(false, Ordering::Relaxed);
    assert_eq!(client.clipboard(ClipboardAction::Read).unwrap().as_deref(), Some(text));
    assert!(client.clipboard_content_at(old_epoch, ClipboardAction::ReadRich { known: None }).is_err());
    client.stop();
    drop(client);

    fake.rich_clipboard.store(true, Ordering::Relaxed);
    let (client, epoch) = start();
    assert!(client.supports_rich_clipboard());
    assert!(!service.disconnect_viewer_epoch(old_epoch, b"stale capture stopped"));
    let read = ClipboardAction::ReadRich { known: None };
    assert!(client.clipboard_content_at(old_epoch, read).is_err());
    let content = ClipboardContent::Html {
        html: format!("<a href=\"https://example.invalid\">{}</a>", "🌍".repeat(20_000)),
        plain_text: Some(text.into()),
    };
    assert!(matches!(client.clipboard_content_at(epoch, ClipboardAction::WriteRich(content.clone())).unwrap(),
        ClipboardReply::Written));
    assert!(matches!(client.clipboard_content_at(epoch, ClipboardAction::ReadRich { known: None }).unwrap(),
        ClipboardReply::Content(Some(value)) if value == content));
    assert!(matches!(client.clipboard_content_at(epoch, ClipboardAction::ReadRich { known: Some(content.digest()) }).unwrap(),
        ClipboardReply::Unchanged));
    let oversized = ClipboardContent::Html { html: "a".repeat(streetlight_proto::control::MAX_CLIPBOARD_HTML + 1),
        plain_text: None };
    assert!(client.clipboard_content_at(epoch, ClipboardAction::WriteRich(oversized)).is_err());
    client.stop();
    drop(client);

    permissions.clipboard_write = false;
    service.set_device_policy(&device.fingerprint, Some(permissions)).unwrap();
    let (client, epoch) = start();
    assert!(client.clipboard_content_at(epoch, ClipboardAction::WriteRich(ClipboardContent::Text("denied".into()))).is_err());
    assert!(matches!(client.clipboard_content_at(epoch, ClipboardAction::ReadRich { known: None }).unwrap(),
        ClipboardReply::Content(Some(value)) if value == content));
}

#[test]
fn rumble_reaches_the_viewer_once_and_needs_the_controller_grant() {
    let (host, viewer) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = Config::new("rumble test", host.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    let fake = Arc::new(Fake::default());
    fake.gamepads.store(true, Ordering::Relaxed);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let dir = viewer.path().to_path_buf();
    let pairing = std::thread::spawn(move || connect(port, &dir).pair("4821").unwrap());
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());
    let device = service.status().devices.remove(0);
    let request = StreamRequest { display: DisplayRequest { width: 640, height: 360, fps: 30, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    for granted in [false, true] {
        service.set_device_policy_with_gamepad(&device.fingerprint, Permissions::basic(true, true, false), granted).unwrap();
        let client = connect(port, viewer.path());
        client.start(request.clone(), Count(Default::default())).unwrap();
        let epoch = fake.started.lock().unwrap().last().unwrap().0;
        assert_eq!(service.gamepad_rumble(epoch, 2, 40_000, 1_000, 400), granted);
        if !granted { continue; }
        assert!(!service.gamepad_rumble(epoch + 1, 2, 1, 1, 400), "a stale stream can't rumble");
        let mut received = Vec::new();
        wait("rumble", || { received.extend(client.take_gamepad_rumble()); !received.is_empty() });
        assert_eq!(received.iter().map(|r| (r.id, r.low, r.high, r.duration_ms)).collect::<Vec<_>>(), [(2, 40_000, 1_000, 400)]);
        assert!(client.take_gamepad_rumble().is_empty(), "a command is handed out once");
        client.stop();
    }
}

/// A DualSense's motion, touchpad and battery need the controller grant like its buttons, and
/// its light bar goes only to the viewer holding the controllers.
#[test]
fn dualsense_events_need_the_controller_grant_and_lights_reach_the_viewer() {
    use streetlight_proto::control::{GamepadState, PadKind, PadMotion};
    let fake = Arc::new(Fake::default());
    fake.gamepads.store(true, Ordering::Relaxed);
    let (service, _host, viewer, fingerprint) = paired(&fake, |_| {});
    assert!(!connect(service.port(), viewer.path()).presents_dualsense(), "only a host that can make one says so");
    fake.dualsense.store(true, Ordering::Relaxed);
    let pad = [
        InputEvent::PadState { kind: PadKind::DualSense, state: GamepadState { id: 1, buttons: 1, ..Default::default() } },
        InputEvent::PadMotion(PadMotion { id: 1, timestamp_us: 4000, gyro: [0.5, 0.0, 0.0], accel: [0.0, 9.8, 0.0] }),
        InputEvent::PadTouchpad { id: 1, fingers: [Some((100, 200)), None] },
        InputEvent::PadBattery { id: 1, percent: 40, charging: false },
    ];
    for granted in [false, true] {
        service.set_device_policy_with_gamepad(&fingerprint, Permissions::basic(true, true, false), granted).unwrap();
        let client = connect(service.port(), viewer.path());
        assert!(client.presents_dualsense());
        client.start(small_request(), Count(Default::default())).unwrap();
        let epoch = fake.started.lock().unwrap().last().unwrap().0;
        fake.input.lock().unwrap().clear();
        for event in &pad { client.send_input(event.clone()); }
        client.send_input(InputEvent::Key { code: 30, down: true });
        wait("the key", || fake.input.lock().unwrap().iter().any(|(_, e)| matches!(e, InputEvent::Key { .. })));
        let pads = fake.input.lock().unwrap().iter().filter(|(_, e)| e.is_gamepad()).count();
        assert_eq!(pads, if granted { pad.len() } else { 0 });
        assert_eq!(service.gamepad_light(epoch, 1, [255, 0, 64], 0x04), granted);
        if !granted { continue; }
        let mut lights = Vec::new();
        wait("light bar", || { lights.extend(client.take_gamepad_lights()); !lights.is_empty() });
        assert_eq!(lights.iter().map(|l| (l.id, l.rgb, l.player)).collect::<Vec<_>>(), [(1, [255, 0, 64], 0x04)]);
        // Renewing it changes nothing on the controller; a new colour does.
        assert!(service.gamepad_light(epoch, 1, [255, 0, 64], 0x04));
        assert!(service.gamepad_light(epoch, 1, [0, 0, 255], 0x04));
        lights.clear();
        wait("new colour", || { lights.extend(client.take_gamepad_lights()); !lights.is_empty() });
        assert_eq!(lights.last().map(|l| l.rgb), Some([0, 0, 255]));
        assert!(!service.gamepad_light(epoch + 1, 1, [1, 1, 1], 0), "a stale stream can't set it");
        client.stop();
    }
}

/// A capture that can't give the rate asked for says so: the viewer is told the real one, and
/// live quality changes stay within it. A faster capture changes nothing.
#[test]
fn the_viewer_is_told_the_rate_the_capture_really_gives() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    let ask = |fps| {
        let client = connect(service.port(), viewer.path());
        let mut request = small_request();
        request.display.fps = fps;
        (client.start(request, Count(Default::default())).unwrap().fps, client)
    };
    assert_eq!(ask(50).0, 50, "an unknown capture rate leaves the asked one");
    fake.capture_rate.store(24, Ordering::Relaxed);
    let (fps, _streaming) = ask(50);
    assert_eq!(fps, 24);
    assert_eq!(service.status().format.map(|f| f.fps), Some(24));
    let epoch = fake.started.lock().unwrap().last().unwrap().0;
    assert_eq!(service.video_controls(epoch).unwrap().fps, 24);
    assert_eq!(ask(20).0, 20, "a capture faster than asked changes nothing");
}

/// A service on loopback with one paired device that may view, control and hear.
fn paired(fake: &Arc<Fake>, configure: impl FnOnce(&mut Config)) -> (Service, tempfile::TempDir, tempfile::TempDir, String) {
    let (host, viewer) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = Config::new("step one", host.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    configure(&mut config);
    let service = Service::open(config, fake.clone()).unwrap();
    let (port, dir) = (service.port(), viewer.path().to_path_buf());
    let pairing = std::thread::spawn(move || connect(port, &dir).pair("4821").unwrap());
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());
    let fingerprint = streetlight_proto::pair::fingerprint_hex(
        &streetlight_proto::net::Identity::load_or_create(viewer.path(), "client").unwrap().fingerprint());
    service.set_device_policy(&fingerprint, Some(Permissions::basic(true, true, true))).unwrap();
    (service, host, viewer, fingerprint)
}

/// Carries a viewer's QUIC packets to the host until cut, as a network that drops out would.
struct Relay { port: u16, cut: Arc<AtomicBool>, running: Arc<AtomicBool> }

impl Relay {
    fn new(host_port: u16) -> Self {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let port = socket.local_addr().unwrap().port();
        let (cut, running) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(true)));
        let (dropping, live) = (cut.clone(), running.clone());
        std::thread::spawn(move || {
            let host: std::net::SocketAddr = format!("127.0.0.1:{host_port}").parse().unwrap();
            let mut viewer = None;
            let mut buf = [0u8; 65536];
            while live.load(Ordering::Relaxed) {
                let Ok((n, from)) = socket.recv_from(&mut buf) else { continue };
                if dropping.load(Ordering::Relaxed) { continue; }
                if from == host {
                    if let Some(viewer) = viewer { let _ = socket.send_to(&buf[..n], viewer); }
                } else {
                    viewer = Some(from);
                    let _ = socket.send_to(&buf[..n], host);
                }
            }
        });
        Self { port, cut, running }
    }
}

impl Drop for Relay {
    fn drop(&mut self) { self.running.store(false, Ordering::Relaxed); }
}

#[test]
fn a_dropped_connection_is_lost_and_a_closed_one_is_stopped() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, fingerprint) = paired(&fake, |_| {});
    let latest = || fake.started.lock().unwrap().last().cloned().unwrap();

    let client = connect(service.port(), viewer.path());
    client.start(small_request(), Count(Arc::default())).unwrap();
    let (closed, format) = latest();
    assert_eq!(format.viewer, fingerprint, "the stream says whose it is");
    client.disconnect();
    drop(client);
    wait("the closed stream's stop", || fake.stopped.lock().unwrap().contains(&closed));
    assert!(fake.lost.lock().unwrap().is_empty(), "a viewer that closes did not drop out");

    let relay = Relay::new(service.port());
    let client = connect(relay.port, viewer.path());
    client.start(small_request(), Count(Arc::default())).unwrap();
    let (dropped, _) = latest();
    relay.cut.store(true, Ordering::Relaxed);
    // QUIC gives up after 6 s without a packet.
    wait("the dropped stream's loss", || fake.lost.lock().unwrap().contains(&dropped));
    assert!(!fake.stopped.lock().unwrap().contains(&dropped));
    drop(client);
}

/// The sizes a sink was configured with, and the frames it got.
#[derive(Clone, Default)]
struct Sizes(Arc<Mutex<Vec<(u32, u32)>>>, Arc<AtomicU64>);
impl MediaSink for Sizes {
    fn configure(&mut self, info: &streetlight_client_core::StreamInfo) -> anyhow::Result<()> {
        self.0.lock().unwrap().push((info.width, info.height));
        Ok(())
    }
    fn video(&mut self, frame: VideoFrame) {
        if frame.data.starts_with(b"frame") { self.1.fetch_add(1, Ordering::Relaxed); }
    }
    fn audio(&mut self, _: &[u8]) {}
}

#[test]
fn a_stream_on_its_own_monitor_resizes_with_the_viewer() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    let sizes = Sizes::default();
    let virtual_request = StreamRequest { display: DisplayRequest { virtual_display: true, ..small_request().display }, ..small_request() };

    // A host that can't: the viewer is told so and the stream goes on.
    let client = connect(service.port(), viewer.path());
    client.start(small_request(), sizes.clone()).unwrap();
    assert!(!client.supports_resize_display());
    assert!(client.resize_display(800, 600).is_err());
    client.disconnect();
    drop(client);

    fake.resizes.store(true, Ordering::Relaxed);
    let client = connect(service.port(), viewer.path());
    assert!(client.supports_resize_display());
    // Mirroring a screen of the PC: not its own monitor.
    client.start(small_request(), sizes.clone()).unwrap();
    assert!(client.resize_display(800, 600).unwrap_err().to_string().contains("one monitor of its own"));
    wait("the refused stream's stop", || !fake.stopped.lock().unwrap().is_empty());

    client.start(virtual_request, sizes.clone()).unwrap();
    let (first, _) = fake.started.lock().unwrap().last().cloned().unwrap();
    let stops = fake.stopped.lock().unwrap().len();
    let info = client.resize_display(1281, 721).unwrap();
    assert_eq!((info.width, info.height), (1280, 720), "even sizes");
    let (old, epoch, format) = fake.resized.lock().unwrap().last().cloned().unwrap();
    assert_eq!(old, first);
    assert_ne!(epoch, first, "new keys for the new size");
    let monitor = format.layout.as_ref().unwrap().monitors[0];
    assert_eq!((format.width, format.height, monitor.pixel_width, monitor.pixel_height), (1280, 720, 1280, 720));
    assert_eq!(*sizes.0.lock().unwrap(), [(640, 360), (640, 360), (640, 360), (1280, 720)], "the same sink, configured again");
    // Until the viewer's first probe under the new keys tells the host where to send.
    wait("frames at the new size", || {
        for i in 0..5 { service.video(epoch, format!("frame {i}").into_bytes(), i == 0, streetlight_proto::now_us() as u32); }
        std::thread::sleep(Duration::from_millis(50));
        sizes.1.load(Ordering::Relaxed) >= 5
    });
    assert_eq!(fake.stopped.lock().unwrap().len(), stops, "the stream went on");

    // The same size again changes nothing; one the platform refuses keeps the old one.
    assert_eq!(client.resize_display(1280, 720).unwrap().width, 1280);
    assert_eq!(fake.resized.lock().unwrap().len(), 1);
    fake.refused_width.store(1600, Ordering::Relaxed);
    let info = client.resize_display(1600, 900).unwrap();
    assert_eq!((info.width, info.height), (1280, 720));
    assert_eq!(*sizes.0.lock().unwrap().last().unwrap(), (1280, 720));
    // Beyond what the host can make
    assert!(client.resize_display(4000, 3000).is_err());
    client.stop();
}

fn small_request() -> StreamRequest {
    StreamRequest { display: DisplayRequest { width: 640, height: 360, fps: 30, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None }
}

fn device(fingerprint: &str, control: bool) -> serde_json::Value {
    serde_json::json!({ "name": fingerprint, "fingerprint": fingerprint, "paired_at": 1,
        "permissions": Permissions::basic(true, control, true) })
}

/// The KDE host writes `{"clients": [...]}` and had no controller or app grants: whoever had
/// control could use both. The service reads that file, grants both once, and keeps its form.
#[test]
fn kde_devices_file_keeps_its_form_and_grants_controllers_and_apps_once() {
    let host = tempfile::tempdir().unwrap();
    let path = host.path().join("clients.json");
    std::fs::write(&path, serde_json::to_vec(&serde_json::json!({ "clients": [device("aa", true), device("bb", false)] })).unwrap()).unwrap();
    let fake = Arc::new(Fake::default());
    fake.has_apps.store(true, Ordering::Relaxed);
    fake.gamepads.store(true, Ordering::Relaxed);
    let open = || {
        let mut config = Config::new("kde file", host.path(), 640, 360);
        (config.loopback_only, config.control_port, config.media_port, config.advertise) = (true, 0, 0, false);
        Service::open(config, fake.clone()).unwrap()
    };
    let grants = |service: &Service| service.status().devices.iter().map(|d| (d.fingerprint.clone(), d.gamepad, d.apps)).collect::<Vec<_>>();
    let service = open();
    assert_eq!(grants(&service), [("aa".into(), true, true), ("bb".into(), false, false)]);
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["grants_migrated"], true);
    assert_eq!(file["clients"].as_array().unwrap().len(), 2, "still the KDE host's form");

    // Taking a grant away sticks: the migration ran once.
    service.set_device_grants("aa", Permissions::basic(true, true, true), false, true).unwrap();
    drop(service);
    let service = open();
    assert_eq!(grants(&service)[0], ("aa".into(), false, true));
    drop(service);

    // The service's own form stays a list.
    std::fs::write(&path, serde_json::to_vec(&serde_json::json!([device("cc", true)])).unwrap()).unwrap();
    let service = open();
    assert_eq!(grants(&service), [("cc".into(), false, false)], "the service's own devices aren't migrated");
    service.set_device_grants("cc", Permissions::basic(true, true, true), true, false).unwrap();
    assert!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap().is_array());
}

#[test]
fn pausing_ends_the_stream_refuses_new_ones_and_resumes() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    let client = connect(service.port(), viewer.path());
    client.start(small_request(), Count(Default::default())).unwrap();
    let epoch = fake.started.lock().unwrap().last().unwrap().0;
    assert!(service.status().sharing);
    service.set_sharing(false);
    assert!(!service.status().sharing && service.status().client.is_none());
    assert!(fake.stopped.lock().unwrap().contains(&epoch), "pausing stops the capture");
    assert!(service.video_controls(epoch).is_none());
    let error = connect(service.port(), viewer.path()).start(small_request(), Count(Default::default())).unwrap_err();
    assert!(format!("{error:#}").contains("paused"), "{error:#}");
    let starts = fake.started.lock().unwrap().len();
    service.set_sharing(true);
    connect(service.port(), viewer.path()).start(small_request(), Count(Default::default())).unwrap();
    assert_eq!(fake.started.lock().unwrap().len(), starts + 1);
}

/// A desktop's monitors come and go, so the platform's list is read for every request.
#[test]
fn the_platform_display_list_is_read_for_every_request() {
    let display = |id: &str, x: i32| DisplayInfo { id: id.into(), name: id.into(), x, y: 0, width: 1920, height: 1080,
        pixel_width: 1920, pixel_height: 1080, rotation: 0 };
    let list = |displays: Vec<DisplayInfo>| DisplayList { default_id: Some(displays[0].id.clone()), all: displays.len() > 1,
        displays, max_width: 8192, max_height: 8192 };
    let fake = Arc::new(Fake::default());
    *fake.displays.lock().unwrap() = Some(list(vec![display("DP-1", 0)]));
    let (service, _host, viewer, _) = paired(&fake, |c| (c.max_width, c.max_height) = (3840, 2160));
    let (client, welcome) = connect_with_welcome(service.port(), viewer.path());
    assert!(welcome.capabilities.unwrap().extensions.contains(&streetlight_proto::control::DISPLAY_SELECTION));
    let first = client.displays().unwrap();
    assert_eq!((first.displays.len(), first.max_width, first.max_height), (1, 3840, 2160), "capped at the configured size");
    *fake.displays.lock().unwrap() = Some(list(vec![display("DP-1", 0), display("HDMI-A-1", 1920)]));
    assert_eq!(client.displays().unwrap().displays.len(), 2, "a monitor plugged in since");
    client.start_display(small_request(), Some(DisplayTarget::Display("HDMI-A-1".into())), Count(Default::default())).unwrap();
    assert_eq!(fake.started.lock().unwrap().last().unwrap().1.displays, ["HDMI-A-1"]);

    // A 4K monitor at 200% is 1920×1080 logical, but captures at its pixel size.
    let mut scaled = display("DP-1", 0);
    (scaled.pixel_width, scaled.pixel_height) = (3840, 2160);
    *fake.displays.lock().unwrap() = Some(list(vec![scaled]));
    let mut request = small_request();
    (request.display.width, request.display.height) = (2560, 1440);
    let caps = ClientCaps { max_width: 3840, max_height: 2160, ..client_caps() };
    let client = Client::connect(ConnectOptions { host: format!("127.0.0.1:{}", service.port()), client_name: "4k".into(),
        data_dir: viewer.path().into(), caps }).unwrap().0;
    let info = client.start_display(request, None, Count(Default::default())).unwrap();
    assert_eq!((info.width, info.height), (2560, 1440), "not held to the logical 1920×1080");
}

#[test]
fn status_has_the_bitrate_and_the_viewers_latest_report() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |c| c.adaptive_bitrate = false);
    assert_eq!((service.status().bitrate_kbps, service.status().feedback.is_none()), (None, true));
    let client = connect(service.port(), viewer.path());
    client.start(small_request(), Count(Default::default())).unwrap();
    assert_eq!(service.status().bitrate_kbps, Some(5000));
    wait("viewer feedback", || service.status().feedback.is_some());
    client.stop();
    wait("stream end", || service.status().client.is_none());
    assert_eq!((service.status().bitrate_kbps, service.status().feedback.is_none()), (None, true));
}

/// REACH-2 and REACH-4: a remembered viewer learns the host's addresses, and can measure the way there.
#[test]
fn a_viewer_learns_the_hosts_addresses_and_measures_the_network() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, fingerprint) = paired(&fake, |_| {});
    let client = connect(service.port(), viewer.path());
    let routes = client.routes().unwrap();
    assert_eq!(routes, streetlight_proto::routes::own().unwrap());
    let known = streetlight_client_core::store::KnownHosts::load(viewer.path());
    assert_eq!(known.hosts[0].routes, routes, "kept for when it's elsewhere");
    let test = streetlight_client_core::network_test::test_saved(viewer.path(), &known.hosts[0].fingerprint, "test").unwrap();
    assert!(test.kbps >= 5_000 && !test.vpn, "{test:?}");
    // Not over someone's stream
    client.start(small_request(), Count(Default::default())).unwrap();
    let refused = streetlight_client_core::network_test::test_saved(viewer.path(), &known.hosts[0].fingerprint, "test").unwrap_err();
    assert!(refused.to_string().contains("while something streams"), "{refused}");
    client.stop();
    service.set_device_policy(&fingerprint, Some(Permissions::default())).unwrap();
    assert!(connect(service.port(), viewer.path()).routes().is_err());
}

/// VIDEO-2 and VIDEO-3: only a viewer that leaves pacing to the host has its repair data adjusted,
/// and the encoder's rate makes up for it.
#[test]
fn repair_data_shrinks_on_a_clean_network_within_the_same_rate() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |c| c.adaptive_bitrate = false);
    let client = connect(service.port(), viewer.path());
    let request = StreamRequest { fec_percent: 80, pace_mbps: streetlight_client_core::AUTOMATIC_PACING, ..small_request() };
    client.start(request, Count(Default::default())).unwrap();
    // It has 50 % at the most, so the picture gets the rest: 5000 × 180 / 150.
    assert_eq!(service.status().bitrate_kbps, Some(6000));
    client.set_bitrate(2500);
    wait("the new rate", || service.status().bitrate_kbps == Some(3000));
}

/// A game in its own compositor has no pointer in the picture: its stream sends one only when the
/// platform draws it (gamescope G5).
#[test]
fn an_app_stream_sends_a_pointer_only_when_the_platform_draws_one() {
    let fake = Arc::new(Fake::default());
    fake.cursor.store(true, Ordering::Relaxed);
    fake.has_apps.store(true, Ordering::Relaxed);
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    let device = service.status().devices.remove(0);
    service.set_device_grants(&device.fingerprint, device.permissions, false, true).unwrap();
    for draws in [false, true] {
        fake.draws_pointer.store(draws, Ordering::Relaxed);
        let caps = ClientCaps { cursor_metadata: true, ..client_caps() };
        let client = Client::connect(ConnectOptions { host: format!("127.0.0.1:{}", service.port()), client_name: "pointer".into(),
            data_dir: viewer.path().into(), caps }).unwrap().0;
        let mut request = small_request();
        request.app = Some("steam:123".into());
        let info = client.start(request, Count(Default::default())).unwrap();
        let (_, format) = fake.started.lock().unwrap().last().unwrap().clone();
        assert_eq!((info.cursor_metadata, format.cursor_metadata), (draws, draws));
        client.stop();
    }
}

#[test]
fn cursor_reaches_only_a_viewer_that_asked_for_it() {
    use streetlight_proto::cursor::{Bitmap, Position, Snapshot};
    let fake = Arc::new(Fake::default());
    fake.cursor.store(true, Ordering::Relaxed);
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    for asks in [false, true] {
        let caps = ClientCaps { cursor_metadata: asks, ..client_caps() };
        let client = Client::connect(ConnectOptions { host: format!("127.0.0.1:{}", service.port()), client_name: "cursor".into(),
            data_dir: viewer.path().into(), caps }).unwrap().0;
        let info = client.start(small_request(), Count(Default::default())).unwrap();
        let (epoch, format) = fake.started.lock().unwrap().last().unwrap().clone();
        assert_eq!((info.cursor_metadata, format.cursor_metadata), (asks, asks));
        let bitmap = Bitmap { epoch: 0, id: 7, width: 2, height: 2, hotspot_x: 1, hotspot_y: 1, rgba: vec![255; 16] };
        let position = |x, serial| Position { epoch: 0, serial, shape_id: 7, x, y: 20, source_width: 640, source_height: 360, visible: true };
        service.cursor(epoch, Snapshot { position: position(10, 1), bitmap: Some(Arc::new(bitmap)), blank: false });
        if !asks {
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(client.stats().cursor_positions, 0, "a viewer that draws no cursor got one");
            client.stop();
            continue;
        }
        wait("cursor", || { let c = client.cursor(); c.position.x == 10 && c.bitmap.as_ref().is_some_and(|b| b.id == 7) });
        service.cursor(epoch + 1, Snapshot { position: position(99, 2), bitmap: None, blank: false });
        service.cursor(epoch, Snapshot { position: position(30, 3), bitmap: client.cursor().bitmap, blank: false });
        wait("move", || client.cursor().position.x == 30);
        assert_eq!(client.stats().cursor_bitmaps, 1, "a shape is sent once");
        client.stop();
    }
}

struct Count(Arc<AtomicU64>);
impl MediaSink for Count {
    fn video(&mut self, frame: VideoFrame) {
        if frame.data.starts_with(b"frame") { self.0.fetch_add(1, Ordering::Relaxed); }
    }
    fn audio(&mut self, _: &[u8]) {}
}

#[test]
fn viewers_send_touch_only_to_a_platform_that_takes_it() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    let touch = || connect_with_welcome(service.port(), viewer.path()).1.capabilities.unwrap().touch;
    let stream_touch = || {
        let client = connect(service.port(), viewer.path());
        client.start(small_request(), Count(Default::default())).unwrap();
        client.send_input(InputEvent::Touch { id: 1, phase: streetlight_proto::control::TouchPhase::Down, x: 9, y: 9 });
        client.send_input(InputEvent::Key { code: 30, down: true });
        wait("input", || fake.input.lock().unwrap().iter().any(|(_, e)| matches!(e, InputEvent::Key { .. })));
        let touched = fake.input.lock().unwrap().drain(..).any(|(_, e)| matches!(e, InputEvent::Touch { .. }));
        client.stop();
        touched
    };
    assert!(!touch());
    assert!(!stream_touch(), "the platform takes no touch");
    fake.touch.store(true, Ordering::Relaxed);
    assert!(touch());
    assert!(stream_touch());
}

#[test]
fn new_devices_with_control_can_get_controllers_and_apps() {
    let fake = Arc::new(Fake::default());
    fake.has_apps.store(true, Ordering::Relaxed);
    let grants = |configure: fn(&mut Config)| {
        let (service, ..) = paired(&fake, configure);
        let device = service.status().devices.remove(0);
        (device.gamepad, device.apps)
    };
    assert_eq!(grants(|_| {}), (false, false));
    assert_eq!(grants(|config| config.new_device_controllers_and_apps = true), (false, false), "view only");
    assert_eq!(grants(|config| (config.new_device_permissions, config.new_device_controllers_and_apps) = (Permissions::legacy(), true)), (true, true));
}

/// Pairs a new viewer with this answer, and gives its device as the host keeps it.
fn paired_with(service: &Service, approval: Approval) -> (tempfile::TempDir, streetlight_host_core::control::PairedClient) {
    let viewer = tempfile::tempdir().unwrap();
    let (port, dir) = (service.port(), viewer.path().to_path_buf());
    let pairing = std::thread::spawn(move || connect(port, &dir).pair("4821").unwrap());
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.approve(service.status().pending.unwrap().owner, Approval { pin: "4821".into(), remember: true, ..approval }));
    assert!(pairing.join().unwrap());
    (viewer, service.status().devices.pop().unwrap())
}

#[test]
fn the_answer_to_a_pairing_request_decides_control() {
    for (default, control, expected) in [(false, None, false), (true, None, true), (false, Some(true), true), (true, Some(false), false)] {
        let host = tempfile::tempdir().unwrap();
        let mut config = Config::new("answers", host.path(), 640, 360);
        (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
        config.new_device_permissions = Permissions::basic(true, default, true);
        config.new_device_controllers_and_apps = true;
        let fake = Arc::new(Fake::default());
        fake.has_apps.store(true, Ordering::Relaxed);
        let service = Service::open(config, fake).unwrap();
        let (_viewer, device) = paired_with(&service, Approval { control, ..Default::default() });
        assert_eq!((device.permissions, device.gamepad, device.apps), (Permissions::basic(true, expected, true), expected, expected));
        assert_eq!(device.expires_at, None);
    }
}

#[test]
fn a_device_kept_for_a_time_is_cut_off_and_forgotten_when_it_is_over() {
    let host = tempfile::tempdir().unwrap();
    let mut config = Config::new("a while", host.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    let fake = Arc::new(Fake::default());
    let service = Service::open(config, fake.clone()).unwrap();
    let (viewer, device) = paired_with(&service, Approval { keep_secs: Some(3600), ..Default::default() });
    assert_eq!(device.expires_at, Some(device.paired_at + 3600));
    let client = connect(service.port(), viewer.path());
    client.start(small_request(), Count(Default::default())).unwrap();
    let epoch = fake.started.lock().unwrap().last().unwrap().0;

    // More time, then no end, then a moment.
    service.set_device_expiry(&device.fingerprint, Some(7200)).unwrap();
    assert!(service.status().devices[0].expires_at.unwrap() >= device.paired_at + 7200);
    service.set_device_expiry(&device.fingerprint, None).unwrap();
    assert_eq!(service.status().devices[0].expires_at, None);
    assert!(fake.stopped.lock().unwrap().is_empty(), "a new time leaves the stream alone");
    service.set_device_expiry(&device.fingerprint, Some(1)).unwrap();
    wait("the device to be forgotten", || service.status().devices.is_empty());
    wait("its stream to end", || fake.stopped.lock().unwrap().contains(&epoch));
    assert!(!connect_with_welcome(service.port(), viewer.path()).1.paired);
    assert!(service.set_device_expiry(&device.fingerprint, Some(60)).is_err());
}

#[test]
fn visits_are_kept_with_their_access_and_told_once() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, fingerprint) = paired(&fake, |_| {});
    assert!(service.history().is_empty(), "pairing alone is no visit");
    let client = connect(service.port(), viewer.path());
    client.start(small_request(), Count(Default::default())).unwrap();
    let (visit, live) = service.history().remove(0);
    assert!(live && visit.ended.is_none() && visit.control && visit.app.is_none());
    assert_eq!((visit.kind, visit.fingerprint), (VisitKind::Stream, fingerprint));
    client.stop();
    wait("the visit to end", || !service.history()[0].1);
    client.start(small_request(), Count(Default::default())).unwrap();
    assert_eq!(service.history().len(), 1, "soon back: the same visit");
    assert_eq!(*fake.joined.lock().unwrap(), [(VisitKind::Stream, true)]);
    drop(client);
    wait("the visit to end", || !service.history()[0].1);
    service.clear_history().unwrap();
    assert!(service.history().is_empty());
}

/// From the KDE host's tests: another viewer's start is refused before it touches the running
/// capture, and chat answers only the current stream.
#[test]
fn a_competing_start_leaves_the_stream_alone_and_chat_needs_the_current_epoch() {
    let fake = Arc::new(Fake::default());
    // A second device the host already trusts: pairing again from this address is rate limited.
    let other = tempfile::tempdir().unwrap();
    let second = streetlight_proto::pair::fingerprint_hex(
        &streetlight_proto::net::Identity::load_or_create(other.path(), "client").unwrap().fingerprint());
    let (service, _host, viewer, fingerprint) = paired(&fake, |config| {
        std::fs::write(config.data_dir.join("clients.json"), serde_json::to_vec(&[device(&second, true)]).unwrap()).unwrap();
    });
    assert_ne!(fingerprint, second);
    for entry in std::fs::read_dir(viewer.path()).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().starts_with("client.") {
            std::fs::copy(entry.path(), other.path().join(entry.file_name())).unwrap();
        }
    }
    let mut permissions = Permissions::basic(true, true, true);
    permissions.chat = true;
    service.set_device_policy(&fingerprint, Some(permissions)).unwrap();
    let client = connect(service.port(), viewer.path());
    let info = client.start(small_request(), Count(Default::default())).unwrap();
    let epoch = u64::from_le_bytes(info.token[..8].try_into().unwrap());
    assert!(matches!(client.chat_at(epoch, ChatAction::Post("hello".into())).unwrap(), ChatReply::Posted(_)));
    assert!(client.chat_at(epoch ^ 1, ChatAction::Since(0)).is_err_and(|e| e.to_string().contains("session changed")));

    let started = fake.started.lock().unwrap().len();
    let Err(error) = connect(service.port(), other.path()).start(small_request(), Count(Default::default())) else {
        panic!("a second viewer must not start while the first streams");
    };
    assert!(format!("{error:#}").contains("host busy"), "{error:#}");
    assert_eq!(fake.started.lock().unwrap().len(), started);
    assert!(fake.stopped.lock().unwrap().is_empty(), "the running capture was stopped");
    assert_eq!(service.status().client_fingerprint.as_deref(), Some(fingerprint.as_str()));
    assert!(matches!(client.chat_at(epoch, ChatAction::Since(0)).unwrap(), ChatReply::Page(page) if page.len() == 1));
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn connect(port: u16, dir: &std::path::Path) -> Client {
    connect_with_welcome(port, dir).0
}

fn client_caps() -> ClientCaps {
    ClientCaps { codecs: vec![Codec::H264], hdr: false, max_width: 1920, max_height: 1080, max_fps: 60,
        cursor_metadata: false, audio_channels: 0 }
}

fn connect_with_welcome(port: u16, dir: &std::path::Path) -> (Client, streetlight_client_core::Welcome) {
    Client::connect(ConnectOptions { host: format!("127.0.0.1:{port}"), client_name: "rust api test".into(),
        data_dir: dir.into(), caps: client_caps() }).unwrap()
}

#[test]
fn rust_platform_pairs_streams_and_gets_typed_input() {
    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let mut config = Config::new("test host", host_dir.path(), 1280, 720);
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    assert!(port != 0 && service.fingerprint().len() == 64);

    // Pair: the viewer blocks in `pair` until the host answers the prompt it sees through `changes`.
    let pin = "4821";
    let pairing = {
        let dir = viewer_dir.path().to_path_buf();
        std::thread::spawn(move || connect(port, &dir).pair(pin).unwrap())
    };
    let mut changes = service.changes();
    let owner = loop {
        if let Some(prompt) = service.status().pending { break prompt.owner; }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !changes.has_changed().unwrap() { assert!(Instant::now() < deadline, "no pairing prompt"); std::thread::sleep(Duration::from_millis(10)); }
        changes.borrow_and_update();
    };
    assert!(service.respond(owner, Some(pin), true, false));
    assert!(pairing.join().unwrap(), "pairing refused");
    let device = service.status().devices.into_iter().next().expect("device remembered");
    assert!(!device.permissions.control, "new devices start without control");

    // Grant control. This ends the device's connection, so connect again.
    service.set_device_policy(&device.fingerprint, Some(Permissions::basic(true, true, false))).unwrap();
    let client = connect(port, viewer_dir.path());
    assert!(!client.supports_hdr10_capture());
    let frames = Arc::new(AtomicU64::new(0));
    let request = StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 30, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    let info = client.start(request.clone(), Count(frames.clone())).unwrap();
    assert_eq!((info.width, info.height, info.codec), (1280, 720, Codec::H264));

    let (epoch, format) = fake.started.lock().unwrap().last().cloned().expect("platform started");
    assert_eq!(format, StreamFormat { width: 1280, height: 720, fps: 30, codec: Codec::H264, color: ColorSpace::Sdr709, hdr_metadata: None, hardware_required: false, audio: false, audio_channels: 0, displays: vec![], layout: None, curtain: None, cursor_metadata: false, viewer: format.viewer.clone() });
    assert!(!format.viewer.is_empty(), "the stream says whose it is");
    assert_eq!(service.status().format, Some(format));
    let controls = service.video_controls(epoch).expect("epoch is live");
    assert!(controls.keyframe && controls.bitrate_kbps == 5000);
    assert!(service.video_controls(epoch + 1).is_none(), "a stale epoch gets no controls");

    wait("video frames", || {
        for i in 0..5 { service.video(epoch, format!("frame {i}").into_bytes(), i == 0, streetlight_proto::now_us() as u32); }
        frames.load(Ordering::Relaxed) >= 5
    });

    client.send_input(InputEvent::Key { code: 30, down: true });
    client.send_input(InputEvent::MouseAbs { x: 100, y: 200 });
    wait("input", || fake.input.lock().unwrap().len() >= 2);
    let input = fake.input.lock().unwrap().clone();
    assert!(matches!(input[0], (e, InputEvent::Key { code: 30, down: true }) if e == epoch), "{input:?}");
    assert!(matches!(input[1], (e, InputEvent::MouseAbs { x: 100, y: 200 }) if e == epoch), "{input:?}");

    client.stop();
    wait("platform stop", || fake.stopped.lock().unwrap().contains(&epoch));
    assert!(service.video_controls(epoch).is_none());
    let mut full_chroma = request;
    full_chroma.codec = Codec::H264444;
    assert_eq!(client.compatible_request(full_chroma.clone(), &client_caps()).codec, Codec::H264);
    assert!(client.start(full_chroma.clone(), Count(frames.clone())).is_err());
    drop(client);

    fake.h264_444.store(true, Ordering::Relaxed);
    let (client, welcome) = connect_with_welcome(port, viewer_dir.path());
    assert!(client.supports_h264_444());
    let capabilities = welcome.capabilities.unwrap();
    assert_eq!(capabilities.codecs, vec![Codec::H264]);
    assert!(capabilities.extensions.contains(&streetlight_proto::control::SEALED_PROBE), "viewers would send plain probes");
    let request = client.compatible_request(full_chroma.clone(), &client_caps());
    let info = client.start(request, Count(frames.clone())).unwrap();
    assert_eq!(info.codec, Codec::H264444);
    assert_eq!(fake.started.lock().unwrap().last().unwrap().1.codec, Codec::H264444);
    client.stop();
    // It encodes on the CPU: a large picture gets fewer frames (DESK-5).
    assert_eq!(streetlight_host_core::desktop::full_chroma_fps(2560, 1440, 60), 60);
    assert_eq!(streetlight_host_core::desktop::full_chroma_fps(2560, 1440, 144), 67);
    assert_eq!(streetlight_host_core::desktop::full_chroma_fps(3840, 2160, 60), 30);
    assert_eq!(streetlight_host_core::desktop::full_chroma_fps(1920, 1080, 60), 60);
    let fast = StreamRequest { display: DisplayRequest { fps: 240, ..full_chroma.display.clone() }, ..full_chroma };
    let info = client.start(client.compatible_request(fast, &client_caps()), Count(frames)).unwrap();
    assert_eq!(info.fps, streetlight_host_core::desktop::full_chroma_fps(info.width, info.height, 60), "the viewer's 60 at most");
    assert!(u64::from(info.width) * u64::from(info.height) * u64::from(info.fps) <= streetlight_host_core::desktop::FULL_CHROMA_PIXEL_RATE);
    client.stop();
    drop(client);
    drop(service);
}

#[test]
fn automatic_codec_requires_a_common_hardware_profile() {
    use streetlight_proto::video_caps::VideoProfile::{Av1Main8, Av1Main10, H264High, HevcMain, HevcMain10};
    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let encoders = vec![H264High, HevcMain, Av1Main8, HevcMain10];
    let mastering = streetlight_proto::hdr::Metadata {
        primaries: [[35400, 14600], [8500, 39850], [6550, 2300]],
        white_point: [15635, 16450],
        min_luminance: 50,
        max_luminance: 10_000_000,
        max_cll: 1000,
        max_fall: 400,
    };
    let mut config = Config::new("hardware codec test", host_dir.path(), 1280, 720);
    config.hardware_video = Some(encoders.clone());
    config.hdr_metadata = Some(mastering.clone());
    config.codecs = vec![Codec::H264, Codec::Av1, Codec::Hevc];
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let connect = move |path: &std::path::Path, hdr| {
        let mut caps = client_caps();
        caps.codecs = vec![Codec::H264, Codec::Av1, Codec::Hevc];
        caps.hdr = hdr;
        Client::connect(ConnectOptions { host: format!("127.0.0.1:{port}"), client_name: "codec test".into(),
            data_dir: path.into(), caps }).unwrap().0
    };
    let pairing = {
        let path = viewer_dir.path().to_path_buf();
        std::thread::spawn(move || connect(&path, false).pair("4821").unwrap())
    };
    wait("pairing prompt", || service.status().pending.is_some());
    assert!(service.respond(service.status().pending.unwrap().owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());
    let client = connect(viewer_dir.path(), false);
    assert!(client.supports_hdr10_capture());
    let mut request = StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 30,
        scale: 1.0, virtual_display: false }, codec: Codec::Auto, color: ColorSpace::Sdr709,
        bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    assert!(client.start(request.clone(), Count(Arc::default())).unwrap_err().to_string().contains("no shared hardware codec"));
    for (offered, expected) in [(Av1Main10, Codec::Hevc), (Av1Main8, Codec::Av1)] {
        assert_eq!(client.video_capabilities(vec![H264High, HevcMain, offered]).unwrap(), encoders);
        let info = client.start(request.clone(), Count(Arc::default())).unwrap();
        assert_eq!(info.codec, expected);
        assert!(fake.started.lock().unwrap().last().unwrap().1.hardware_required);
        client.stop();
    }
    client.video_capabilities(vec![]).unwrap();
    request.codec = Codec::H264;
    let info = client.start(request, Count(Arc::default())).unwrap();
    assert_eq!(info.codec, Codec::H264);
    assert!(!fake.started.lock().unwrap().last().unwrap().1.hardware_required);
    client.stop();

    let mut deep = StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 30,
        scale: 1.0, virtual_display: false }, codec: Codec::Auto, color: ColorSpace::Sdr70910,
        bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    client.video_capabilities(vec![H264High, HevcMain, Av1Main10]).unwrap();
    assert!(client.start(deep.clone(), Count(Arc::default())).is_err());
    client.video_capabilities(vec![Av1Main8, HevcMain10]).unwrap();
    let info = client.start(deep.clone(), Count(Arc::default())).unwrap();
    assert_eq!((info.codec, info.color), (Codec::Hevc, ColorSpace::Sdr70910));
    assert_eq!(fake.started.lock().unwrap().last().unwrap().1.color, ColorSpace::Sdr70910);
    assert!(fake.started.lock().unwrap().last().unwrap().1.hdr_metadata.is_none());
    client.stop();
    deep.codec = Codec::Av1;
    assert!(client.start(deep.clone(), Count(Arc::default())).is_err());

    deep.codec = Codec::Auto;
    deep.color = ColorSpace::Hdr10;
    assert!(client.start(deep.clone(), Count(Arc::default())).unwrap_err().to_string().contains("viewer did not advertise HDR support"));
    let hdr_client = connect(viewer_dir.path(), true);
    hdr_client.video_capabilities(vec![Av1Main10, HevcMain10]).unwrap();
    let info = hdr_client.start(deep, Count(Arc::default())).unwrap();
    assert_eq!((info.codec, info.color), (Codec::Hevc, ColorSpace::Hdr10));
    assert_eq!(fake.started.lock().unwrap().last().unwrap().1.hdr_metadata.as_ref(), Some(&mastering));
    hdr_client.stop();
}

/// Needs working multicast on the machine; run with `--ignored`.
#[test]
#[ignore]
fn advertises_a_custom_mdns_service_with_txt() {
    let dir = tempfile::tempdir().unwrap();
    let service_type = "_sltest._udp.local.";
    let mut config = Config::new("mdns test host", dir.path(), 640, 480);
    (config.control_port, config.media_port, config.mdns_service) = (0, 0, service_type.into());
    config.mdns_txt.insert("impl".into(), "test".into());
    let service = Service::open(config, Arc::new(Fake::default())).unwrap();
    let found = streetlight_client_core::discovery::browse_service(service_type, Duration::from_secs(3));
    let host = found.iter().find(|h| h.name == "mdns test host").unwrap_or_else(|| panic!("not found in {found:?}"));
    assert!(host.addr.ends_with(&format!(":{}", service.port())), "{host:?}");
    assert_eq!(host.txt.get("impl").map(String::as_str), Some("test"));
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[test]
fn dragging_claims_only_the_sessions_current_file_and_uses_normal_download() {
    let host_dir = tempfile::tempdir().unwrap();
    let viewer_dir = tempfile::tempdir().unwrap();
    let drop_dir = tempfile::tempdir().unwrap();
    let source = host_dir.path().join("sample.bin");
    let chunk = streetlight_proto::transfer::CHUNK_BYTES;
    let payload = vec![42; 8 * 1024 * 1024 + chunk + 1];
    std::fs::write(&source, &payload).unwrap();
    let fake = Arc::new(Fake::default());
    let mut config = Config::new("drag test", host_dir.path(), 1280, 720);
    config.files = true;
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    let service = Service::open(config, fake.clone()).unwrap();
    let port = service.port();
    let pairing = {
        let path = viewer_dir.path().to_owned();
        std::thread::spawn(move || connect(port, &path).pair("4821").unwrap())
    };
    wait("pairing prompt", || service.status().pending.is_some());
    let owner = service.status().pending.unwrap().owner;
    assert!(service.respond(owner, Some("4821"), true, false));
    assert!(pairing.join().unwrap());
    let device = service.status().devices.remove(0);
    let mut permissions = Permissions::basic(true, false, false);
    permissions.file_send = true;
    let request = StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 30, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    let start = || {
        let client = connect(port, viewer_dir.path());
        let info = client.start(request.clone(), Count(Arc::default())).unwrap();
        (client, u64::from_le_bytes(info.token[..8].try_into().unwrap()))
    };
    service.set_device_policy(&device.fingerprint, Some(permissions)).unwrap();
    let (viewer, epoch) = start();
    *fake.dragged.lock().unwrap() = Some((epoch, source.clone()));
    assert!(viewer.supports_dragged_file());
    assert!(viewer.claim_dragged_file_at(epoch).is_err());
    assert!(fake.dragged.lock().unwrap().is_some());
    viewer.stop();
    drop(viewer);

    permissions.control = true;
    service.set_device_policy(&device.fingerprint, Some(permissions)).unwrap();
    let (viewer, active) = start();
    assert!(viewer.claim_dragged_file_at(epoch).is_err());
    assert!(viewer.claim_dragged_file_at(active).unwrap().is_none());
    *fake.dragged.lock().unwrap() = Some((active, source.clone()));
    fake.locked.store(true, Ordering::Relaxed);
    assert!(viewer.claim_dragged_file_at(active).is_err(), "no new file crosses the lock screen");
    assert!(fake.dragged.lock().unwrap().is_some());
    fake.locked.store(false, Ordering::Relaxed);
    let offer = viewer.claim_dragged_file_at(active).unwrap().unwrap();
    let steps = AtomicU64::new(0);
    let destination = drop_dir.path().join("sample copy.bin");
    std::fs::write(&destination, b"keep this").unwrap();
    assert!(viewer.receive_file_to_at(active, &offer, &destination, &|_, _, _| true).is_err());
    assert_eq!(std::fs::read(&destination).unwrap(), b"keep this");
    std::fs::remove_file(&destination).unwrap();
    assert!(viewer.receive_file_to_at(active, &offer, &destination, &|_, done, _| done < chunk as u64).is_err());
    assert!(std::fs::read_dir(drop_dir.path()).unwrap().next().is_none());

    *fake.dragged.lock().unwrap() = Some((active, source));
    let offer = viewer.claim_dragged_file_at(active).unwrap().unwrap();
    viewer.receive_file_to_at(active, &offer, &destination, &|_, done, total| {
        assert_eq!(total, payload.len() as u64);
        assert!(done <= total);
        steps.fetch_add(1, Ordering::Relaxed);
        true
    }).unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), payload);
    assert!(steps.load(Ordering::Relaxed) > payload.len() as u64 / chunk as u64);
    assert!(viewer.claim_dragged_file_at(active).unwrap().is_none());
}

/// A transfer the connection drops in the middle of goes on from its last chunk on the viewer's
/// next stream, both ways (DESK-4). Another viewer's stream doesn't get it.
#[test]
fn a_dropout_pauses_a_file_transfer_and_the_next_stream_resumes_it() {
    use streetlight_client_core::{FileJob, file_interrupted};
    use streetlight_proto::transfer::Direction;
    let fake = Arc::new(Fake::default());
    let (service, host, viewer, fingerprint) = paired(&fake, |config| config.files = true);
    let mut grants = Permissions::basic(true, true, true);
    (grants.file_send, grants.file_receive) = (true, true);
    service.set_device_policy(&fingerprint, Some(grants)).unwrap();
    let start = |port| {
        let client = connect(port, viewer.path());
        let info = client.start(small_request(), Count(Arc::default())).unwrap();
        (client, u64::from_le_bytes(info.token[..8].try_into().unwrap()))
    };
    let chunk = streetlight_proto::transfer::CHUNK_BYTES;
    let payload: Vec<u8> = (0..40 * chunk + 123).map(|i| (i % 251) as u8).collect();
    // Cut the connection once the transfer is past `at` bytes, as a network that drops out would.
    let cut_at = |relay: &Relay, at: u64| {
        let cut = relay.cut.clone();
        move |_: u8, done: u64, _: u64| { if done >= at { cut.store(true, Ordering::Relaxed); } true }
    };

    // To the host: offered, approved on the PC, cut at a third, resumed.
    let mine = viewer.path().join("outgoing.bin");
    std::fs::write(&mine, &payload).unwrap();
    let inbox = host.path().join("inbox");
    std::fs::create_dir(&inbox).unwrap();
    let relay = Relay::new(service.port());
    let (client, _) = start(relay.port);
    let room = service.status().files_room.unwrap();
    let approver = {
        let (files, inbox) = (service.session_files(&room).unwrap(), inbox.clone());
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Some(incoming) = files.status(Direction::ToHost) {
                    files.approve_in_directory(incoming.id.parse().unwrap(), &inbox, None).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("no file offered");
        })
    };
    let job = FileJob::send(&mine).unwrap();
    let epoch = client.session_epoch();
    let error = job.run(&client, epoch, &cut_at(&relay, payload.len() as u64 / 3)).unwrap_err();
    approver.join().unwrap();
    assert!(file_interrupted(&error), "{error:#}");
    wait("the dropped stream's loss", || !fake.lost.lock().unwrap().is_empty());
    drop((client, relay));
    let (client, epoch) = start(service.port());
    assert_eq!(service.status().files_room.as_deref(), Some(room.as_str()), "the same room, for the same viewer");
    let resumed_from = AtomicU64::new(u64::MAX);
    job.run(&client, epoch, &|stage, done, _| {
        if stage == streetlight_client_core::FILE_MOVING { resumed_from.fetch_min(done, Ordering::Relaxed); }
        true
    }).unwrap();
    assert_eq!(std::fs::read(inbox.join("outgoing.bin")).unwrap(), payload);
    assert!(resumed_from.load(Ordering::Relaxed) >= payload.len() as u64 / 3, "it went on, not from the start");
    assert!(job.run(&client, epoch, &|_, _, _| true).is_err(), "a finished job doesn't run again");
    client.disconnect();
    drop(client);

    // To the viewer: offered by the PC, cut at two thirds, resumed into the same download.
    let theirs = host.path().join("offered.bin");
    std::fs::write(&theirs, &payload).unwrap();
    let downloads = viewer.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    let relay = Relay::new(service.port());
    let (client, epoch) = start(relay.port);
    let room = service.status().files_room.unwrap();
    service.session_files(&room).unwrap().offer_path(&theirs).unwrap();
    let offer = client.offered_file_at(epoch).unwrap().unwrap();
    let job = FileJob::receive(offer, &downloads);
    let error = job.run(&client, epoch, &cut_at(&relay, payload.len() as u64 * 2 / 3)).unwrap_err();
    assert!(file_interrupted(&error), "{error:#}");
    assert!(!downloads.join("offered.bin").exists(), "nothing is published half-way");
    wait("the second dropped stream", || fake.lost.lock().unwrap().len() >= 2);
    drop((client, relay));
    let (client, epoch) = start(service.port());
    job.run(&client, epoch, &|_, _, _| true).unwrap();
    assert_eq!(std::fs::read(downloads.join("offered.bin")).unwrap(), payload);
    client.disconnect();
    drop(client);

    // A dropout with nothing moving keeps nothing.
    let relay = Relay::new(service.port());
    let (client, _) = start(relay.port);
    let quiet = service.status().files_room.unwrap();
    relay.cut.store(true, Ordering::Relaxed);
    wait("the third dropped stream", || fake.lost.lock().unwrap().len() >= 3);
    drop((client, relay));
    let (client, _) = start(service.port());
    assert_ne!(service.status().files_room.unwrap(), quiet);
    drop(client);
}

/// A resize restarts the stream under a new epoch on the same connection (DESK-2): a transfer
/// in flight follows it instead of failing (DESK-4).
#[test]
fn a_transfer_goes_on_through_a_resize() {
    use streetlight_client_core::FileJob;
    let fake = Arc::new(Fake::default());
    fake.resizes.store(true, Ordering::Relaxed);
    let (service, host, viewer, fingerprint) = paired(&fake, |config| config.files = true);
    let mut grants = Permissions::basic(true, true, true);
    (grants.file_send, grants.file_receive) = (true, true);
    service.set_device_policy(&fingerprint, Some(grants)).unwrap();
    let client = connect(service.port(), viewer.path());
    let request = StreamRequest { display: DisplayRequest { virtual_display: true, ..small_request().display }, ..small_request() };
    client.start(request, Count(Arc::default())).unwrap();
    let payload: Vec<u8> = (0..20 * streetlight_proto::transfer::CHUNK_BYTES).map(|i| (i % 249) as u8).collect();
    let theirs = host.path().join("offered.bin");
    std::fs::write(&theirs, &payload).unwrap();
    let room = service.status().files_room.unwrap();
    service.session_files(&room).unwrap().offer_path(&theirs).unwrap();
    let first = client.session_epoch();
    let offer = client.offered_file_at(first).unwrap().unwrap();
    let job = FileJob::receive(offer, viewer.path());
    let resized = AtomicBool::new(false);
    job.run(&client, first, &|_, done, total| {
        if done >= total / 2 && !resized.swap(true, Ordering::Relaxed) { client.resize_display(1281, 721).unwrap(); }
        true
    }).unwrap();
    assert!(resized.load(Ordering::Relaxed));
    assert_ne!(client.session_epoch(), first, "the stream restarted under new keys");
    assert_eq!(std::fs::read(viewer.path().join("offered.bin")).unwrap(), payload);
    client.disconnect();
}

/// DESK-15: a viewer that records is shown on the host and to the room until it stops or leaves.
#[test]
fn text_is_typed_in_order_and_only_where_the_host_takes_it() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    let client = connect(service.port(), viewer.path());
    assert!(!client.supports_text());
    client.start(small_request(), Count(Default::default())).unwrap();
    client.send_input(InputEvent::Text("no".into()));
    client.send_input(InputEvent::Key { code: 30, down: true });
    wait("the key", || !fake.input.lock().unwrap().is_empty());
    assert!(matches!(fake.input.lock().unwrap()[..], [(_, InputEvent::Key { .. })]), "a host that types no text got none");
    drop(client);

    fake.text.store(true, Ordering::Relaxed);
    fake.input.lock().unwrap().clear();
    let client = connect(service.port(), viewer.path());
    assert!(client.supports_text());
    client.start(small_request(), Count(Default::default())).unwrap();
    let long = "日本語 👍🏽 ".repeat(30);
    client.retype("", &long);
    client.retype("teh", "the\u{1b}\n");
    client.send_input(InputEvent::Key { code: 30, down: true });
    let sent = || fake.input.lock().unwrap().iter().map(|(_, event)| event.clone()).collect::<Vec<_>>();
    wait("the text and the key after it", || matches!(sent().last(), Some(InputEvent::Key { .. })));
    let typed: String = sent().iter().filter_map(|event| match event { InputEvent::Text(text) => Some(text.as_str()), _ => None }).collect();
    assert_eq!(typed, long + "\u{8}\u{8}he\n");
}

#[test]
fn a_pen_reaches_a_host_that_takes_one_and_goes_when_control_pauses() {
    use streetlight_client_core::PenState;
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    assert!(!connect(service.port(), viewer.path()).supports_pen());
    fake.pen.store(true, Ordering::Relaxed);
    let client = connect(service.port(), viewer.path());
    assert!(client.supports_pen());
    client.start(small_request(), Count(Default::default())).unwrap();
    let stroke = PenState { x: 7, y: 9, pressure: 30000, tilt_x: -20, tilt_y: 35, near: true, touching: true, ..Default::default() };
    client.send_input(InputEvent::Pen(stroke));
    let pens = || fake.input.lock().unwrap().iter().filter_map(|(_, event)| match event { InputEvent::Pen(pen) => Some(*pen), _ => None }).collect::<Vec<_>>();
    wait("the pen", || pens() == [stroke]);
    client.set_local_input_enabled(false);
    wait("the pen to go", || pens() == [stroke, PenState::default()]);
}

#[test]
fn a_viewer_that_records_is_shown_on_the_host_until_it_stops_or_leaves() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, _) = paired(&fake, |_| {});
    let folder = tempfile::tempdir().unwrap();
    let client = connect(service.port(), viewer.path());
    assert!(client.supports_recording_notice());
    assert!(client.start_recording(folder.path().join("before.mkv")).is_err(), "nothing to record yet");
    client.start(small_request(), Count(Default::default())).unwrap();
    client.follow_viewers().unwrap();
    client.start_recording(folder.path().join("desk.mkv")).unwrap();
    assert!(client.start_recording(folder.path().join("again.mkv")).is_err());
    wait("the host to show it", || fake.notices.lock().unwrap().len() == 1);
    let name = fake.notices.lock().unwrap()[0].0.clone();
    assert!(fake.notices.lock().unwrap()[0].1);
    wait("the room to show it", || client.viewers().is_some_and(|room| room.viewers[0].recording));
    assert_eq!(service.status().recording, std::slice::from_ref(&name));
    assert!(client.recording().is_some());
    let done = client.stop_recording().unwrap();
    assert!(done.files.is_empty(), "no keyframe came: {done:?}");
    wait("the host to hear it stopped", || fake.notices.lock().unwrap().len() == 2);
    assert_eq!(fake.notices.lock().unwrap()[1], (name.clone(), false));
    wait("the room to show it stopped", || client.viewers().is_some_and(|room| !room.viewers[0].recording));
    // A viewer that leaves while recording stops being shown as recording.
    client.start_recording(folder.path().join("desk 2.mkv")).unwrap();
    wait("the second recording", || fake.notices.lock().unwrap().len() == 3);
    drop(client);
    wait("its leaving to end it", || fake.notices.lock().unwrap().len() == 4);
    assert_eq!(fake.notices.lock().unwrap()[3], (name, false));
    assert!(service.status().recording.is_empty());
}

/// GAME-13: a watcher let in to play sends its controllers and nothing else; both viewers' share the
/// PC's four, rumble finds the right one, and a controller is unplugged when its viewer stops.
#[test]
fn a_watcher_let_in_plays_with_its_own_controller_and_nothing_else() {
    use streetlight_proto::control::GamepadState;
    let fake = Arc::new(Fake::default());
    fake.gamepads.store(true, Ordering::Relaxed);
    let other = tempfile::tempdir().unwrap();
    let second = streetlight_proto::pair::fingerprint_hex(
        &streetlight_proto::net::Identity::load_or_create(other.path(), "client").unwrap().fingerprint());
    let (service, _host, viewer, first) = paired(&fake, |config| {
        std::fs::write(config.data_dir.join("clients.json"), serde_json::to_vec(&[device(&second, true)]).unwrap()).unwrap();
    });
    for entry in std::fs::read_dir(viewer.path()).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().starts_with("client.") {
            std::fs::copy(entry.path(), other.path().join(entry.file_name())).unwrap();
        }
    }
    service.set_device_policy_with_gamepad(&first, Permissions::basic(true, true, false), true).unwrap();
    service.set_device_policy_with_gamepad(&second, Permissions::basic(true, false, false), false).unwrap();
    let watching = || {
        let (a, b) = (connect(service.port(), viewer.path()), connect(service.port(), other.path()));
        assert!(a.supports_co_op());
        a.start(small_request(), Count(Default::default())).unwrap();
        a.follow_viewers().unwrap();
        std::thread::scope(|scope| {
            let watching = scope.spawn(|| b.watch(small_request(), false, Count(Default::default())));
            wait("the ask", || a.viewers().is_some_and(|room| room.asking.len() == 1));
            a.answer_viewer(a.viewers().unwrap().asking[0].id, true).unwrap();
            watching.join().unwrap().unwrap();
        });
        wait("the room with two", || a.viewers().is_some_and(|room| room.viewers.len() == 2) && b.viewers().is_some());
        (a, b)
    };
    // Without the grant it can't even ask.
    let (a, b) = watching();
    assert!(!b.players().unwrap().allowed);
    assert!(format!("{:#}", b.ask_to_play().unwrap_err()).contains("may not use controllers"));
    let id = a.viewers().unwrap().viewers[1].id;
    assert!(format!("{:#}", a.let_play(id, true).unwrap_err()).contains("may not use controllers"));
    b.disconnect(); a.stop(); a.disconnect();
    drop((a, b));
    wait("the stream's end", || !fake.stopped.lock().unwrap().is_empty());

    // The grant stands without Control.
    service.set_device_policy_with_gamepad(&second, Permissions::basic(true, false, false), true).unwrap();
    assert!(service.status().devices.iter().any(|d| d.fingerprint == second && d.gamepad && !d.permissions.control));
    let (a, b) = watching();
    let epoch = fake.started.lock().unwrap().last().unwrap().0;
    let room = a.viewers().unwrap();
    let (id_a, id_b) = (room.viewers[0].id, room.viewers[1].id);
    let pad = |id: u8, buttons: u32| InputEvent::Gamepad(GamepadState { id, buttons, ..Default::default() });
    let pads = || fake.input.lock().unwrap().iter().filter_map(|(_, e)| match e {
        InputEvent::Gamepad(state) => Some((state.id, state.buttons)),
        InputEvent::GamepadDisconnected { id } => Some((*id, u32::MAX)),
        _ => None,
    }).collect::<Vec<_>>();
    fake.input.lock().unwrap().clear();
    b.send_input(pad(0, 1));
    a.send_input(pad(0, 2));
    wait("the first's pad", || pads() == [(0, 2)]);

    assert!(b.ask_to_play().unwrap().waiting);
    wait("the ask to play", || a.players().is_some_and(|p| p.asking == [id_b]));
    assert!(a.room_json().unwrap()["viewers"][1]["asks_to_play"].as_bool().unwrap());
    assert!(format!("{:#}", b.let_play(id_b, true).unwrap_err()).contains("only the viewer in control"));
    assert_eq!(a.let_play(id_b, true).unwrap().playing, [id_b]);
    wait("its yes", || b.players().is_some_and(|p| p.you && !p.waiting));
    b.send_input(InputEvent::Key { code: 30, down: true });
    b.send_input(pad(0, 4));
    wait("both pads", || pads() == [(0, 2), (1, 4)]);
    assert!(!fake.input.lock().unwrap().iter().any(|(_, e)| matches!(e, InputEvent::Key { .. })), "no keyboard");

    // The PC's second controller is the second viewer's first.
    assert!(service.gamepad_rumble(epoch, 1, 500, 0, 400));
    let mut felt = Vec::new();
    wait("rumble", || { felt.extend(b.take_gamepad_rumble()); !felt.is_empty() });
    assert_eq!(felt[0].id, 0);
    assert!(a.take_gamepad_rumble().is_empty());

    // Control moves; the first plays on with its controller, now only that.
    a.give_control(id_b).unwrap();
    wait("the first playing on", || a.players().is_some_and(|p| p.you));
    wait("its lost control", || a.permissions().is_some_and(|p| !p.control));
    a.send_input(InputEvent::Key { code: 31, down: true });
    a.send_input(pad(0, 8));
    b.send_input(pad(0, 16));
    wait("both still", || pads().len() == 4);
    assert!(pads().contains(&(0, 8)) && pads().contains(&(1, 16)));
    assert!(!fake.input.lock().unwrap().iter().any(|(_, e)| matches!(e, InputEvent::Key { .. })));

    // Stopped by the viewer in control, its controller is unplugged.
    assert!(b.let_play(id_a, false).unwrap().playing.is_empty());
    wait("the first's pad gone", || pads().last() == Some(&(0, u32::MAX)));
    wait("its no", || a.players().is_some_and(|p| !p.you));
    // The one that leaves takes its own.
    b.disconnect();
    drop(b);
    wait("the second's pad gone", || pads().last() == Some(&(1, u32::MAX)));
    a.stop();
}

/// GAME-10: the microphone of an allowed device plays on the PC while it is in control, and goes off
/// when it's no longer allowed, when the PC locks and when the viewer leaves.
#[test]
fn the_viewer_in_controls_microphone_plays_on_the_pc_while_allowed() {
    let fake = Arc::new(Fake::default());
    let (service, _host, viewer, device) = paired(&fake, |_| {});
    let a = connect(service.port(), viewer.path());
    assert!(a.supports_microphone());
    assert!(format!("{:#}", a.set_microphone(true).unwrap_err()).contains("only the viewer in control"));
    a.start(small_request(), Count(Default::default())).unwrap();
    assert!(format!("{:#}", a.set_microphone(true).unwrap_err()).contains("isn't allowed"));
    assert!(fake.microphones.lock().unwrap().is_empty());

    service.set_device_microphone(&device, true).unwrap();
    assert!(!a.microphone(), "allowed isn't on");
    a.set_microphone(true).unwrap();
    assert!(a.microphone());
    assert!(service.status().microphone.is_some());
    let tone: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.0576).sin() * 0.5).collect();
    a.push_microphone(&tone);
    wait("the sound", || fake.heard.lock().unwrap().len() >= 4000);
    assert!(fake.heard.lock().unwrap().iter().any(|s| s.abs() > 0.2), "it isn't silence");

    // The host turns it off, and the viewer hears of it and stays silent.
    let ends = |what: &str, times: usize| {
        wait(what, || !a.microphone());
        assert_eq!(fake.microphones.lock().unwrap().iter().filter(|(_, on)| !on).count(), times);
        assert!(service.status().microphone.is_none());
    };
    service.set_device_microphone(&device, false).unwrap();
    ends("the grant's end", 1);
    fake.heard.lock().unwrap().clear();
    a.push_microphone(&tone);
    service.set_device_microphone(&device, true).unwrap();
    a.set_microphone(true).unwrap();
    assert!(fake.heard.lock().unwrap().is_empty());
    fake.locked.store(true, Ordering::Relaxed);
    service.lock_changed();
    ends("the PC's lock", 2);
    assert!(format!("{:#}", a.set_microphone(true).unwrap_err()).contains("locked"));
    fake.locked.store(false, Ordering::Relaxed);
    service.lock_changed();
    a.set_microphone(true).unwrap();
    a.set_microphone(false).unwrap();
    ends("the viewer turning it off", 3);
    a.set_microphone(true).unwrap();
    a.stop();
    ends("the stream's end", 4);
}

/// DESK-6: a second viewer asks to watch, the viewer in control allows it, both get the one
/// stream under their own keys, a resize carries the watcher along, control moves when asked and
/// given, and when the viewer in control leaves the stream goes on for the other.
#[test]
fn a_second_viewer_watches_asks_for_control_and_keeps_the_stream() {
    let fake = Arc::new(Fake::default());
    fake.resizes.store(true, Ordering::Relaxed);
    let other = tempfile::tempdir().unwrap();
    let second = streetlight_proto::pair::fingerprint_hex(
        &streetlight_proto::net::Identity::load_or_create(other.path(), "client").unwrap().fingerprint());
    let (service, _host, viewer, first) = paired(&fake, |config| {
        std::fs::write(config.data_dir.join("clients.json"), serde_json::to_vec(&[device(&second, true)]).unwrap()).unwrap();
    });
    for entry in std::fs::read_dir(viewer.path()).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().starts_with("client.") {
            std::fs::copy(entry.path(), other.path().join(entry.file_name())).unwrap();
        }
    }
    let virtual_request = StreamRequest { display: DisplayRequest { virtual_display: true, ..small_request().display }, ..small_request() };
    let (a, b) = (connect(service.port(), viewer.path()), connect(service.port(), other.path()));
    assert!(a.supports_viewers());
    let (seen_a, seen_b) = (Sizes::default(), Sizes::default());
    let info_a = a.start(virtual_request.clone(), seen_a.clone()).unwrap();
    let epoch = fake.started.lock().unwrap().last().unwrap().0;

    // Nobody can be let in while the viewer in control doesn't follow the room.
    assert!(b.start(small_request(), Count(Default::default())).unwrap_err().to_string().contains("host busy"));
    let room = b.follow_viewers().unwrap();
    assert_eq!(room.viewers.len(), 1);
    assert!(room.viewers[0].control && !room.viewers[0].you);
    let refused = b.watch(small_request(), false, Count(Default::default())).unwrap_err();
    assert!(format!("{refused:#}").contains("newer Streetlight"), "{refused:#}");
    let room = a.follow_viewers().unwrap();
    let id_a = room.viewers[0].id;
    assert!(room.in_control());

    let ask = |allow: bool| std::thread::scope(|scope| {
        let watching = scope.spawn(|| b.watch(small_request(), false, seen_b.clone()));
        wait("the ask", || a.viewers().is_some_and(|room| room.asking.len() == 1));
        let asker = a.viewers().unwrap().asking[0].clone();
        assert!(!asker.control);
        a.answer_viewer(asker.id, allow).unwrap();
        watching.join().unwrap()
    });
    assert!(format!("{:#}", ask(false).unwrap_err()).contains("said no"));
    let info_b = ask(true).unwrap();
    assert_eq!(info_b.token[..8], info_a.token[..8], "one stream, one epoch");
    assert_ne!(info_b.key, info_a.key, "each viewer has its own key");
    assert_eq!(b.permissions().map(|p| (p.view, p.control, p.clipboard_read)), Some((true, false, false)));
    wait("the room with two", || a.viewers().is_some_and(|room| room.viewers.len() == 2));
    let id_b = a.viewers().unwrap().viewers[1].id;
    assert_eq!(service.status().watchers.len(), 1);

    let frames = |epoch: u64, sinks: &[&Sizes]| {
        let start: Vec<u64> = sinks.iter().map(|sink| sink.1.load(Ordering::Relaxed)).collect();
        wait("frames for every viewer", || {
            for i in 0..5 { service.video(epoch, format!("frame {i}").into_bytes(), i == 0, streetlight_proto::now_us() as u32); }
            std::thread::sleep(Duration::from_millis(50));
            sinks.iter().zip(&start).all(|(sink, start)| sink.1.load(Ordering::Relaxed) >= start + 5)
        });
    };
    frames(epoch, &[&seen_a, &seen_b]);

    // Only the viewer in control types.
    let typed = |client: &Client, code: u16| {
        client.send_input(InputEvent::Key { code, down: true });
        std::thread::sleep(Duration::from_millis(150));
        fake.input.lock().unwrap().iter().any(|(_, e)| matches!(e, InputEvent::Key { code: c, .. } if *c == code))
    };
    assert!(!typed(&b, 31));
    assert!(typed(&a, 30));

    // A new size carries the watcher along, under its new keys.
    a.resize_display(800, 600).unwrap();
    let epoch = fake.resized.lock().unwrap().last().unwrap().1;
    wait("the watcher's new size", || seen_b.0.lock().unwrap().last() == Some(&(800, 600)));
    frames(epoch, &[&seen_a, &seen_b]);

    // Asked and agreed, control moves; given, it moves back.
    assert!(b.ask_control().unwrap().waiting);
    wait("the control ask", || a.viewers().is_some_and(|room| room.asking.iter().any(|ask| ask.control && ask.id == id_b)));
    assert!(!a.answer_viewer(id_b, true).unwrap().in_control());
    wait("control for the second", || b.viewers().is_some_and(|room| room.in_control()));
    assert_eq!(service.status().client_fingerprint.as_deref(), Some(second.as_str()));
    wait("the second's control right", || b.permissions().is_some_and(|p| p.control));
    assert!(typed(&b, 32));
    assert!(!typed(&a, 33));
    assert!(b.give_control(id_a).unwrap().viewers.iter().any(|v| v.id == id_a && v.control));
    assert_eq!(service.status().client_fingerprint.as_deref(), Some(first.as_str()));
    wait("the first's control right again", || a.permissions().is_some_and(|p| p.control));
    assert!(typed(&a, 34));

    // The viewer in control leaves: the stream goes on for the other, now in control.
    a.disconnect();
    drop(a);
    wait("the second in control", || service.status().client_fingerprint.as_deref() == Some(second.as_str()));
    assert!(fake.stopped.lock().unwrap().is_empty() && fake.lost.lock().unwrap().is_empty(), "the stream went on");
    assert!(service.status().watchers.is_empty());
    frames(epoch, &[&seen_b]);
    wait("the second's control right", || b.permissions().is_some_and(|p| p.control));
    assert!(typed(&b, 35));
    b.stop();
    wait("the stream's end", || fake.stopped.lock().unwrap().len() == 1);
    // Both were here, the second first as a watcher and then in control (TRUST-3).
    let visits = service.history();
    let of = |fingerprint: &str| visits.iter().filter(|(v, _)| v.fingerprint == fingerprint).map(|(v, _)| (v.kind, v.control)).collect::<Vec<_>>();
    assert!(of(&first).contains(&(VisitKind::Stream, true)), "{visits:?}");
    assert!(of(&second).contains(&(VisitKind::Watch, true)), "{visits:?}");
}

#[test]
fn a_locked_pc_shows_and_takes_its_password_only_from_a_device_allowed_to() {
    let fake = Arc::new(Fake { text: true.into(), ..Default::default() });
    let (service, _host_dir, viewer_dir, fingerprint) = paired(&fake, |config| config.audio = true);
    let lock = |locked| { fake.locked.store(locked, Ordering::Relaxed); service.lock_changed(); };
    let connected = || connect(service.port(), viewer_dir.path());
    let request = StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 60, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    let frames = Arc::new(AtomicU64::new(0));
    let sends = |arrives: bool, what: &str| {
        let (before, started) = (frames.load(Ordering::Relaxed), Instant::now());
        while started.elapsed() < Duration::from_millis(if arrives { 5000 } else { 400 }) && frames.load(Ordering::Relaxed) == before {
            let epoch = fake.started.lock().unwrap().last().unwrap().0;
            service.video(epoch, b"frame".to_vec(), true, streetlight_proto::now_us() as u32);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(frames.load(Ordering::Relaxed) > before, arrives, "{what}");
    };

    // Without the right: the picture pauses with the lock, and nothing typed arrives.
    assert!(!service.status().devices[0].unlock, "off until someone at the PC allows it");
    let client = connected();
    client.start(request.clone(), Count(frames.clone())).unwrap();
    sends(true, "an open PC's picture");
    lock(true);
    wait("the viewer to hear of the lock", || client.pc_lock().locked);
    assert!(!client.pc_lock().shown && !client.pc_lock().types);
    std::thread::sleep(Duration::from_millis(100));
    sends(false, "no picture behind the lock");
    client.send_input(InputEvent::Text("secret\n".into()));
    std::thread::sleep(Duration::from_millis(200));
    lock(false);
    wait("the lock to go", || !client.pc_lock().locked);
    sends(true, "the picture goes on");
    assert_eq!(*fake.opened.lock().unwrap(), [None], "nobody's viewer unlocked it");
    assert!(fake.password.lock().unwrap().is_empty() && fake.input.lock().unwrap().is_empty());
    client.stop();
    lock(true);
    let refused = connected().start(request.clone(), Count(frames.clone())).unwrap_err();
    assert!(refused.to_string().contains("Connect while locked"), "{refused}");

    // With it: the lock screen, and a password's keys but no others.
    service.set_device_unlock(&fingerprint, true).unwrap();
    client.start(request.clone(), Count(frames.clone())).unwrap();
    wait("the right to type", || client.pc_lock().types);
    sends(true, "the lock screen");
    client.send_input(InputEvent::MouseMove { dx: 5, dy: 5 });
    client.send_input(InputEvent::Key { code: 125, down: true });
    client.send_input(InputEvent::Key { code: 30, down: true });
    client.send_input(InputEvent::Text("bé".into()));
    wait("the character the PC doesn't have", || client.pc_lock().unknown_character);
    client.send_input(InputEvent::Text("c\n".into()));
    wait("the first try", || fake.password.lock().unwrap().ends_with('\n'));
    assert_eq!(*fake.password.lock().unwrap(), "kbc\n");
    assert!(!client.pc_lock().waits);

    // The second try is the last, for a new connection too.
    client.send_input(InputEvent::Text("d\ne\n".into()));
    wait("the wait", || client.pc_lock().waits);
    assert_eq!(*fake.password.lock().unwrap(), "kbc\nd\n");
    assert_eq!(fake.used_up.lock().unwrap().len(), 1);
    client.stop();
    let client = connected();
    client.start(request.clone(), Count(frames.clone())).unwrap();
    wait("the wait again", || client.pc_lock().waits);
    client.send_input(InputEvent::Text("f\n".into()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(*fake.password.lock().unwrap(), "kbc\nd\n");

    // The one that unlocked it leaves: the PC locks again, unless it comes back in time.
    *fake.locks_after.lock().unwrap() = Some(Duration::from_millis(600));
    lock(false);
    assert_eq!(*fake.opened.lock().unwrap().last().unwrap(), fake.used_up.lock().unwrap().first().cloned(), "by the viewer that typed");
    client.stop();
    client.start(request.clone(), Count(frames.clone())).unwrap();
    std::thread::sleep(Duration::from_millis(900));
    assert!(!fake.locked.load(Ordering::Relaxed), "it came back");
    client.stop();
    wait("the PC to lock again", || fake.locked.load(Ordering::Relaxed));

    // Someone at the PC unlocks it, so it stays open.
    service.lock_changed();
    std::thread::sleep(Duration::from_millis(50));
    client.start(request, Count(frames.clone())).unwrap();
    lock(false);
    client.stop();
    std::thread::sleep(Duration::from_millis(900));
    assert!(!fake.locked.load(Ordering::Relaxed));

    // Taking control from the device takes this too.
    service.set_device_policy(&fingerprint, Some(Permissions::basic(true, false, false))).unwrap();
    assert!(!service.status().devices[0].unlock);
}

/// TRUST-2: a link pairs one device without a PIN, with the answer chosen when it was made.
#[test]
fn an_invitation_pairs_one_device_once() {
    use streetlight_proto::invite::Invitation;
    let host = tempfile::tempdir().unwrap();
    let mut config = Config::new("invites", host.path(), 640, 360);
    (config.loopback_only, config.control_port, config.media_port, config.audio) = (true, 0, 0, false);
    let service = Service::open(config, Arc::new(Fake::default())).unwrap();
    let with = |link: &str, dir: &std::path::Path, expected| Client::connect_pinned(ConnectOptions { host: link.into(), client_name: "scanned".into(),
        data_dir: dir.into(), caps: client_caps() }, expected).map(|(client, welcome)| { assert!(welcome.paired); client });
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

    let link = service.invite(Approval { remember: true, control: Some(true), keep_secs: Some(3600), ..Default::default() }).unwrap();
    assert!(service.invitation_left().is_some());
    // A wrong secret neither pairs nor uses the invitation up.
    let mut wrong = Invitation::parse(&link).unwrap();
    wrong.secret = "0".repeat(32);
    assert!(with(&wrong.link(), first.path(), None).is_err());
    // Another computer at that address isn't told anything.
    let mut other = Invitation::parse(&link).unwrap();
    other.fingerprint = "0".repeat(64);
    let error = with(&other.link(), first.path(), None).err().unwrap();
    assert!(error.is::<streetlight_client_core::IdentityChanged>(), "{error:#}");
    let someone = "1".repeat(64);
    assert!(with(&link, first.path(), Some(&someone)).is_err());
    assert!(service.status().devices.is_empty() && service.status().pending.is_none());

    drop(with(&link, first.path(), None).unwrap());
    let device = service.status().devices.pop().unwrap();
    assert!(device.permissions.control && device.expires_at == Some(device.paired_at + 3600));
    assert_eq!(service.invitation_left(), None);
    assert!(with(&link, second.path(), None).err().unwrap().to_string().contains("used or is too old"));
    // The device is known now, by its address too.
    assert!(connect_with_welcome(service.port(), first.path()).1.paired);
    // Withdrawn before use
    let link = service.invite(Approval { remember: true, ..Default::default() }).unwrap();
    service.withdraw_invitation();
    assert!(with(&link, second.path(), None).is_err());
    assert_eq!(service.status().devices.len(), 1);
}
