use std::{sync::{Arc, Mutex}, time::Duration};

use anyhow::Result;
use streetlight_host_core::control::{self, Host, PairedClient, Pairing};
use streetlight_proto::control::{AppInfo, ClientCaps, ClientMsg, Codec, ColorSpace, DesktopCapabilities, DisplayList, DisplayRequest, DisplayTarget, DISPLAY_SELECTION, Feedback,
    HostMsg, Permissions, StreamInfo, StreamRequest};
use streetlight_proto::net::{self, Identity};
use streetlight_proto::pair;

struct Lab { identity: Identity, pairing: Pairing, rules: Mutex<Option<Permissions>>, starts: Mutex<Vec<Permissions>> }

impl Host for Lab {
    fn identity(&self) -> &Identity { &self.identity }
    fn name(&self) -> String { "desktop access lab".into() }
    fn is_trusted(&self, _: &str) -> bool { self.rules.lock().unwrap().is_some() }
    fn remember(&self, device: PairedClient) -> Result<()> { *self.rules.lock().unwrap() = Some(device.permissions); Ok(()) }
    fn device_permissions(&self, _: &str) -> Option<Permissions> { *self.rules.lock().unwrap() }
    fn new_device_permissions(&self) -> Permissions { Permissions::basic(true, false, true) }
    fn capabilities(&self) -> DesktopCapabilities {
        DesktopCapabilities { codecs: vec![Codec::H264], mirror: true, keyboard_mouse: true, audio: true,
            extensions: vec![u16::MAX, DISPLAY_SELECTION], ..Default::default() }
    }
    fn pairing(&self) -> &Pairing { &self.pairing }
    fn apps(&self) -> Vec<AppInfo> { vec![] }
    fn start(&self, _: StreamRequest, _: u64, _: String, _: &str, _: std::net::SocketAddr, _: &ClientCaps, access: Permissions) -> Result<(StreamInfo, Permissions)> {
        self.starts.lock().unwrap().push(access);
        Ok((StreamInfo { codec: Codec::H264, color: ColorSpace::Sdr709, width: 1280, height: 720, fps: 60,
            media_port: 47801, key: [7; 16], token: [6; 16], cursor_metadata: false,
            audio_channels: if access.audio { 2 } else { 0 }, audio_sample_rate: 48000 }, access))
    }
    fn displays(&self) -> Result<DisplayList> {
        Ok(DisplayList { displays: vec![], default_id: None, all: false, max_width: 1920, max_height: 1080 })
    }
    fn stop(&self, _: u64) {}
    fn request_idr(&self, _: u64) {}
    fn set_bitrate(&self, _: u64, _: u32) {}
    fn feedback(&self, _: u64, _: Feedback) {}
    fn spawn_platform_tasks(self: Arc<Self>, _: quinn::Connection, _: u64) {}
}

fn id() -> Identity {
    let cert = rcgen::generate_simple_self_signed(vec!["streetlight".into()]).unwrap();
    Identity { cert: cert.cert.der().clone(), key: cert.signing_key.serialize_der().into() }
}

fn caps() -> ClientCaps {
    ClientCaps { codecs: vec![Codec::H264], hdr: false, max_width: 1920, max_height: 1080, max_fps: 60, cursor_metadata: false, audio_channels: 2 }
}

fn req() -> StreamRequest {
    StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 60, scale: 1.0, virtual_display: false },
        codec: Codec::H264, color: ColorSpace::Sdr709, bitrate_kbps: 8000, fec_percent: 20, max_shard_bytes: 1200, pace_mbps: 0, app: None }
}

#[tokio::test]
async fn legacy_and_modern_viewers_get_the_same_enforcement() {
    let mut access = Permissions::basic(true, false, false);
    access.clipboard_read = true; // A reserved channel cannot be granted by a stored rule.
    let state = Arc::new(Lab { identity: id(), pairing: Pairing::new(tokio::sync::watch::channel(0).0), rules: Mutex::new(Some(access)), starts: Mutex::new(vec![]) });
    let server = control::bind(&state.identity, 0).unwrap();
    let port = server.local_addr().unwrap().port();
    let service = tokio::spawn(control::serve(state.clone(), server.clone()));
    let addr = ([127, 0, 0, 1], port).into();
    for desktop in [false, true] {
        let client_id = id();
        let mut viewer = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        viewer.set_default_client_config(if desktop { net::desktop_client_config(&client_id) } else { net::client_config(&client_id) }.unwrap());
        let conn = viewer.connect(addr, "streetlight").unwrap().await.unwrap();
        assert_eq!(net::is_desktop(&conn), desktop);
        let (mut tx, mut rx) = conn.open_bi().await.unwrap();
        net::send_msg(&mut tx, &ClientMsg::Hello { name: "viewer".into(), caps: caps() }).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Welcome { paired: true, .. })));
        if desktop {
            assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::DesktopCapabilities(c)) if c.extensions == [u16::MAX, DISPLAY_SELECTION] && c.audio));
        }
        net::send_msg(&mut tx, &ClientMsg::ListDisplays).await.unwrap();
        let reply: Option<HostMsg> = net::recv_msg(&mut rx).await.unwrap();
        if desktop { assert!(matches!(reply, Some(HostMsg::Displays(_)))); }
        else { assert!(matches!(reply, Some(HostMsg::Error(e)) if e.contains("not supported"))); }
        net::send_msg(&mut tx, &ClientMsg::Start(req())).await.unwrap();
        if desktop {
            assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::SessionAccess(p)) if p == Permissions::basic(true, false, false)));
        }
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::StreamStarted(s)) if s.audio_channels == 0));
        state.pairing.disconnect_peer(&pair::fingerprint_hex(&client_id.fingerprint()), b"access changed");
        assert!(matches!(tokio::time::timeout(Duration::from_secs(2), conn.closed()).await.unwrap(), quinn::ConnectionError::ApplicationClosed(_)));
    }
    *state.rules.lock().unwrap() = Some(Permissions::basic(false, true, true));
    let mut viewer = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    viewer.set_default_client_config(net::desktop_client_config(&id()).unwrap());
    let conn = viewer.connect(addr, "streetlight").unwrap().await.unwrap();
    let (mut tx, mut rx) = conn.open_bi().await.unwrap();
    net::send_msg(&mut tx, &ClientMsg::Hello { name: "denied viewer".into(), caps: caps() }).await.unwrap();
    let _: Option<HostMsg> = net::recv_msg(&mut rx).await.unwrap();
    let _: Option<HostMsg> = net::recv_msg(&mut rx).await.unwrap();
    net::send_msg(&mut tx, &ClientMsg::Start(req())).await.unwrap();
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Error(e)) if e.contains("not allowed")));
    for msg in [ClientMsg::ListDisplays, ClientMsg::StartDisplay(req(), DisplayTarget::All)] {
        net::send_msg(&mut tx, &msg).await.unwrap();
        assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Error(e)) if e.contains("not allowed")));
    }
    assert_eq!(&*state.starts.lock().unwrap(), &[Permissions::basic(true, false, false); 2]);
    server.close(0u32.into(), b"done");
    service.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_reconnect_rejects_a_changed_host_before_pairing() {
    use streetlight_client_core::{Client, ConnectOptions};
    let state = Arc::new(Lab { identity: id(), pairing: Pairing::new(tokio::sync::watch::channel(0).0), rules: Mutex::new(None), starts: Mutex::new(vec![]) });
    let endpoint = control::bind(&state.identity, 0).unwrap();
    let host = format!("127.0.0.1:{}", endpoint.local_addr().unwrap().port());
    let task = tokio::spawn(control::serve(state.clone(), endpoint.clone()));
    let dir = std::env::temp_dir().join(format!("streetlight-pin-test-{:016x}", rand::random::<u64>()));
    let scratch = dir.clone();
    let error = tokio::task::spawn_blocking(move || {
        match Client::connect_pinned(ConnectOptions { host, client_name: "viewer".into(), data_dir: scratch, caps: caps() }, Some(&"00".repeat(32))) {
            Err(error) => error.to_string(), Ok(_) => panic!("accepted a different identity"),
        }
    }).await.unwrap();
    assert!(error.contains("host identity changed"));
    assert!(state.pairing.pending().is_none());
    assert!(state.starts.lock().unwrap().is_empty());
    endpoint.close(0u32.into(), b"done");
    task.await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn pair_once_admits_only_the_current_connection_as_a_view_only_guest() {
    let host = Arc::new(Lab { identity: id(), pairing: Pairing::new(tokio::sync::watch::channel(0).0), rules: Mutex::new(None), starts: Mutex::new(vec![]) });
    let server = control::bind(&host.identity, 0).unwrap();
    let endpoint = ([127, 0, 0, 1], server.local_addr().unwrap().port()).into();
    let background = tokio::spawn(control::serve(host.clone(), server.clone()));
    let identity = id();
    let mut viewer = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    viewer.set_default_client_config(net::desktop_client_config(&identity).unwrap());
    let conn = viewer.connect(endpoint, "streetlight").unwrap().await.unwrap();
    let (mut tx, mut rx) = conn.open_bi().await.unwrap();
    net::send_msg(&mut tx, &ClientMsg::Hello { name: "test".into(), caps: caps() }).await.unwrap();
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Welcome { paired: false, .. })));
    let _: Option<HostMsg> = net::recv_msg(&mut rx).await.unwrap();
    net::send_msg(&mut tx, &ClientMsg::ListDisplays).await.unwrap();
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Error(e)) if e.contains("not paired")));
    let (side, spake) = pair::PairSide::client("1234");
    net::send_msg(&mut tx, &ClientMsg::PairStart { client_name: "test".into(), spake }).await.unwrap();
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::PairAwaitingPin)));
    let prompt = host.pairing.pending().unwrap();
    assert!(host.pairing.respond_with(Some(prompt.owner), Some("1234".into()), false));
    let Some(HostMsg::PairSpake { spake }) = net::recv_msg(&mut rx).await.unwrap() else { panic!("no pairing reply") };
    let proof = side.finish(&spake).unwrap().mac(pair::CLIENT_ID, &identity.fingerprint(), &host.identity.fingerprint());
    net::send_msg(&mut tx, &ClientMsg::PairConfirm { mac: proof }).await.unwrap();
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::PairResult { ok: true, .. })));
    net::send_msg(&mut tx, &ClientMsg::Start(req())).await.unwrap();
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::SessionAccess(p)) if p == Permissions::basic(true, false, false)));
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::StreamStarted(_))));
    conn.close(0u32.into(), b"done");
    let conn = viewer.connect(endpoint, "streetlight").unwrap().await.unwrap();
    let (mut tx, mut rx) = conn.open_bi().await.unwrap();
    net::send_msg(&mut tx, &ClientMsg::Hello { name: "test".into(), caps: caps() }).await.unwrap();
    assert!(matches!(net::recv_msg::<HostMsg>(&mut rx).await.unwrap(), Some(HostMsg::Welcome { paired: false, .. })));
    assert!(host.rules.lock().unwrap().is_none());
    server.close(0u32.into(), b"done");
    background.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn apple_abi_cancel_releases_pending_pin_without_saving_a_host() {
    use std::ffi::CString;
    use std::ptr;
    use streetlight_client_core::{Client, ffi};

    let host = Arc::new(Lab {
        identity: id(), pairing: Pairing::new(tokio::sync::watch::channel(0).0),
        rules: Mutex::new(None), starts: Mutex::new(vec![]),
    });
    let server = control::bind(&host.identity, 0).unwrap();
    let service = tokio::spawn(control::serve(host.clone(), server.clone()));
    let dir = tempfile::tempdir().unwrap();
    let route = CString::new(format!("127.0.0.1:{}", server.local_addr().unwrap().port())).unwrap();
    let path = CString::new(dir.path().to_str().unwrap()).unwrap();
    let caps = CString::new(serde_json::to_string(&caps()).unwrap()).unwrap();
    let handle = tokio::task::spawn_blocking(move || {
        let c = unsafe { ffi::sl_connect(route.as_ptr(), c"iPad".as_ptr(), path.as_ptr(), caps.as_ptr(),
                                         ptr::null_mut(), ptr::null_mut()) };
        assert!(!c.is_null());
        c as usize
    }).await.unwrap();
    let pair = tokio::task::spawn_blocking(move || unsafe {
        ffi::sl_pair(handle as *const Client, c"1234".as_ptr(), ptr::null_mut())
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while host.pairing.pending().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("host never displayed the PIN approval");
    unsafe { ffi::sl_cancel(handle as *const Client) };
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), pair).await.unwrap().unwrap(), -1);
    tokio::task::spawn_blocking(move || unsafe { ffi::sl_free(handle as *mut Client) }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while host.pairing.pending().is_some() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("host retained a cancelled approval");
    assert!(!dir.path().join("hosts.json").exists());
    assert!(host.rules.lock().unwrap().is_none());
    assert!(host.starts.lock().unwrap().is_empty());
    server.close(0u32.into(), b"done");
    service.await.unwrap();
}

/// Anyone on the network can connect before pairing (TRUST-5). Whatever they send, the host drops
/// them at most, and goes on serving others.
#[tokio::test(flavor = "multi_thread")]
async fn noise_from_a_stranger_leaves_the_host_serving() {
    use rand::{Rng, SeedableRng};
    let state = Arc::new(Lab { identity: id(), pairing: Pairing::new(tokio::sync::watch::channel(0).0), rules: Mutex::new(None), starts: Mutex::new(vec![]) });
    let server = control::bind(&state.identity, 0).unwrap();
    let addr = ([127, 0, 0, 1], server.local_addr().unwrap().port()).into();
    let service = tokio::spawn(control::serve(state.clone(), server.clone()));
    let hello = streetlight_proto::control::encode(&ClientMsg::Hello { name: "stranger".into(), caps: caps() });
    let mut random = rand::rngs::StdRng::seed_from_u64(4);
    for round in 0..60 {
        let mut viewer = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let client = id();
        viewer.set_default_client_config(if round % 2 == 0 { net::desktop_client_config(&client) } else { net::client_config(&client) }.unwrap());
        // The host may refuse one that comes too often; that is an answer too.
        let Ok(conn) = viewer.connect(addr, "streetlight").unwrap().await else { continue };
        let Ok((mut tx, _rx)) = conn.open_bi().await else { continue };
        if round % 3 != 0 { let _ = tx.write_all(&hello).await; }
        for _ in 0..random.random_range(1..12) {
            let body: Vec<u8> = (0..random.random_range(0..200)).map(|_| random.random()).collect();
            let length = match random.random_range(0..4) { 0 => u32::MAX, 1 => 0, _ => body.len() as u32 };
            if tx.write_all(&length.to_le_bytes()).await.is_err() || tx.write_all(&body).await.is_err() { break; }
            let _ = conn.send_datagram(body.into());
        }
        if round % 4 == 0 { let _ = tx.finish(); }
        tokio::time::sleep(Duration::from_millis(5)).await;
        conn.close(0u32.into(), b"");
        viewer.wait_idle().await;
    }
    assert!(!service.is_finished(), "the host stopped serving");
    assert!(state.starts.lock().unwrap().is_empty() && state.rules.lock().unwrap().is_none());
    let mut viewer = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    viewer.set_default_client_config(net::desktop_client_config(&id()).unwrap());
    let conn = viewer.connect(addr, "streetlight").unwrap().await.unwrap();
    let (mut tx, mut rx) = conn.open_bi().await.unwrap();
    net::send_msg(&mut tx, &ClientMsg::Hello { name: "viewer".into(), caps: caps() }).await.unwrap();
    assert!(matches!(tokio::time::timeout(Duration::from_secs(5), net::recv_msg::<HostMsg>(&mut rx)).await.unwrap().unwrap(), Some(HostMsg::Welcome { paired: false, .. })));
    server.close(0u32.into(), b"done");
    service.await.unwrap();
}
