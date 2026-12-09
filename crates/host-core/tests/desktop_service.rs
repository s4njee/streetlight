//! The desktop service's Rust API end to end on loopback: a fake platform behind `Service`, the
//! real client-core viewer in front. Pairing through `changes`/`respond`, a grant change, start,
//! video delivery, typed input, and stop releasing the platform.
#![cfg(feature = "desktop")]

use std::{sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}}, time::{Duration, Instant}};

use streetlight_client_core::{Client, ClientCaps, Codec, ColorSpace, ConnectOptions, DisplayRequest, MediaSink, StreamRequest, VideoFrame};
use streetlight_host_core::desktop::{Config, DesktopPlatform, Service, StreamFormat};
use streetlight_proto::control::{InputEvent, Permissions};

#[derive(Default)]
struct Fake {
    started: Mutex<Vec<(u64, StreamFormat)>>,
    stopped: Mutex<Vec<u64>>,
    input: Mutex<Vec<(u64, InputEvent)>>,
}

impl DesktopPlatform for Fake {
    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String> {
        self.started.lock().unwrap().push((epoch, format.clone()));
        Ok(())
    }
    fn stop(&self, epoch: u64) { self.stopped.lock().unwrap().push(epoch); }
    fn input(&self, epoch: u64, event: InputEvent) { self.input.lock().unwrap().push((epoch, event)); }
}

struct Count(Arc<AtomicU64>);
impl MediaSink for Count {
    fn video(&mut self, frame: VideoFrame) {
        if frame.data.starts_with(b"frame") { self.0.fetch_add(1, Ordering::Relaxed); }
    }
    fn audio(&mut self, _: &[u8]) {}
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn connect(port: u16, dir: &std::path::Path) -> Client {
    let caps = ClientCaps { codecs: vec![Codec::H264], hdr: false, max_width: 1920, max_height: 1080, max_fps: 60,
        cursor_metadata: false, audio_channels: 0 };
    Client::connect(ConnectOptions { host: format!("127.0.0.1:{port}"), client_name: "rust api test".into(),
        data_dir: dir.into(), caps }).unwrap().0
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
    let frames = Arc::new(AtomicU64::new(0));
    let request = StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 30, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 5000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    let info = client.start(request, Count(frames.clone())).unwrap();
    assert_eq!((info.width, info.height, info.codec), (1280, 720, Codec::H264));

    let (epoch, format) = fake.started.lock().unwrap().last().cloned().expect("platform started");
    assert_eq!(format, StreamFormat { width: 1280, height: 720, fps: 30, codec: Codec::H264, audio: false, displays: vec![] });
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
    drop(client);
    drop(service);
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
