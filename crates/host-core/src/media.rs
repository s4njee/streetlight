//! UDP media sender: packetise + FEC + encrypt, then GSO-batched, optionally paced sends.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use quinn_udp::{Transmit, UdpSockRef, UdpSocketState};
use streetlight_proto::crypto::MediaCipher;
use streetlight_proto::fec::{FecConfig, Packetizer};
use streetlight_proto::media::{FrameOrigin, Probe, StreamKind, check_probe, flags};

pub enum MediaMsg {
    Video {
        data: Vec<u8>,
        keyframe: bool,
        capture_us: u32,
    },
    TaggedVideo {
        data: Vec<u8>,
        keyframe: bool,
        capture_us: u32,
        origin: FrameOrigin,
    },
    Audio {
        data: Vec<u8>,
        capture_us: u32,
    },
}

#[derive(Clone)]
pub struct SessionKeys {
    pub key: [u8; 16],
    pub token: [u8; 16],
    pub fec: FecConfig,
    /// 0 = unpaced.
    pub pace_mbps: u32,
}

impl SessionKeys {
    pub fn new(req: &streetlight_proto::control::StreamRequest) -> Self {
        let mut token = [0; 16];
        rand::fill(&mut token);
        Self { key: MediaCipher::random_key(), token,
            fec: FecConfig { max_shard_bytes: req.max_shard_bytes.clamp(256, 1400) & !1,
                percent: req.fec_percent.min(100), min_parity: if req.fec_percent > 0 { 2 } else { 0 } },
            // Until the network says otherwise, `adaptive::Link` starts here.
            pace_mbps: if req.pace_mbps == streetlight_proto::control::AUTOMATIC_PACING { 0 } else { req.pace_mbps },
        }
    }

    pub fn rekey(&self) -> Self {
        let mut token = [0; 16];
        rand::fill(&mut token);
        Self { key: MediaCipher::random_key(), token, ..self.clone() }
    }
}

/// The largest shard whose packet fits a path that carries `mtu` bytes of UDP payload, at most
/// `asked`. A VPN's path is often narrower than a home network's, and what doesn't fit is lost.
pub fn shard_for_path(asked: u16, mtu: u16) -> u16 {
    use streetlight_proto::media::{HEADER_LEN, TAG_LEN};
    asked.min(mtu.saturating_sub((HEADER_LEN + TAG_LEN) as u16)).max(256) & !1
}

/// One viewer of the stream: its keys, and where its probes say it is.
struct Destination {
    keys: SessionKeys,
    /// Opens this viewer's sealed probes
    cipher: MediaCipher,
    /// The address of the viewer's control connection. Plain probes count only from there.
    viewer: IpAddr,
    /// The counter of the last sealed probe accepted. After one, plain probes are refused.
    last_sealed: Option<u32>,
    warned: bool,
    peer: Option<SocketAddr>,
    /// Whether it gets the stream's sound
    audio: bool,
}

impl Destination {
    fn new(keys: SessionKeys, viewer: IpAddr, audio: bool) -> Self {
        Self { cipher: MediaCipher::new(&keys.key), keys, viewer: viewer.to_canonical(), last_sealed: None, warned: false, peer: None, audio }
    }
}

/// The viewer `begin` starts a stream for, when the caller doesn't name one.
pub const FIRST_VIEWER: u64 = 0;

struct Shared {
    /// Every viewer of the stream, by the caller's id for it (DESK-6). All share the stream's
    /// epoch, the first eight bytes of their tokens; each has its own key.
    viewers: std::collections::BTreeMap<u64, Destination>,
    /// The stream's epoch while there is one
    epoch: Option<u64>,
    generation: u64,
    idr_requests: u64,
    /// While the PC is locked, the viewers that still get its picture (DESK-13)
    lock: Option<std::collections::BTreeSet<u64>>,
    /// Datagrams the probe thread has looked at, for tests
    checked: u64,
}

/// The epoch a token belongs to.
pub fn token_epoch(token: &[u8; 16]) -> u64 { u64::from_le_bytes(token[..8].try_into().unwrap()).max(1) }

#[derive(Clone)]
pub struct MediaServer {
    shared: Arc<Mutex<Shared>>,
    tx: SyncSender<(u64, MediaMsg)>,
    _workers: Arc<Workers>,
    pub port: u16,
}

struct Workers {
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for worker in self.threads.get_mut().unwrap().drain(..) { let _ = worker.join(); }
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct SendStats {
    pub frames: u64,
    pub keyframes: u64,
    pub bytes: u64,
    pub dropped: u64,
}

impl MediaServer {
    pub fn bind(port: u16) -> Result<Self> {
        Self::bind_with_segmentation(port, true)
    }

    pub fn bind_with_segmentation(port: u16, segmented: bool) -> Result<Self> {
        let sock = crate::bind_wildcard_udp(port)?;
        Self::from_socket(sock, segmented)
    }

    pub fn bind_at(address: SocketAddr) -> Result<Self> {
        Self::from_socket(UdpSocket::bind(address)?, true)
    }

    fn from_socket(sock: UdpSocket, segmented: bool) -> Result<Self> {
        let port = sock.local_addr()?.port();
        let _ = socket2::SockRef::from(&sock).set_send_buffer_size(8 << 20);
        let state = UdpSocketState::new(UdpSockRef::from(&sock))?;
        sock.set_nonblocking(false)?;
        sock.set_read_timeout(Some(Duration::from_millis(100)))?;
        sock.set_write_timeout(Some(Duration::from_millis(20)))?;
        tracing::info!(
            "media socket on UDP {port} (GSO segments: {})",
            if segmented { state.max_gso_segments() } else { 1 }
        );
        let sock = Arc::new(sock);
        let shared = Arc::new(Mutex::new(Shared {
            viewers: Default::default(),
            epoch: None,
            generation: 0,
            idr_requests: 0,
            lock: None,
            checked: 0,
        }));
        // Small queue: if the network can't keep up we drop rather than build latency.
        let (tx, rx) = sync_channel::<(u64, MediaMsg)>(4);
        let workers = Arc::new(Workers { stop: Arc::new(AtomicBool::new(false)), threads: Mutex::new(Vec::new()) });

        {
            let (sock, shared) = (sock.clone(), shared.clone());
            let stop = workers.stop.clone();
            let thread = thread::Builder::new()
                .name("media-rx".into())
                .spawn(move || probe_loop(&sock, &shared, &stop))?;
            workers.threads.lock().unwrap().push(thread);
        }
        {
            let shared = shared.clone();
            let stop = workers.stop.clone();
            let thread = thread::Builder::new()
                .name("media-tx".into())
                .spawn(move || send_loop(&sock, &state, &shared, rx, &stop, segmented))?;
            workers.threads.lock().unwrap().push(thread);
        }
        Ok(Self { shared, tx, _workers: workers, port })
    }

    /// Start sending a session's media. `viewer` is the address of its control connection: an
    /// older viewer's plain probe is accepted only from there.
    pub fn begin(&self, keys: SessionKeys, viewer: IpAddr) {
        self.begin_for(FIRST_VIEWER, keys, viewer, true);
    }

    /// Start a stream for one viewer, `id`, with or without its sound; any other viewer of the
    /// last one stops.
    pub fn begin_for(&self, id: u64, keys: SessionKeys, viewer: IpAddr, audio: bool) {
        let mut s = self.shared.lock().unwrap();
        s.epoch = Some(token_epoch(&keys.token));
        s.viewers = [(id, Destination::new(keys, viewer, audio))].into();
        s.idr_requests = 0;
        s.generation += 1;
    }

    /// Another viewer of the stream (DESK-6), or the same one under new keys. Its token must be in
    /// the stream's epoch.
    pub fn watch(&self, id: u64, keys: SessionKeys, viewer: IpAddr, audio: bool) -> bool {
        let mut s = self.shared.lock().unwrap();
        if s.epoch != Some(token_epoch(&keys.token)) { return false; }
        s.viewers.insert(id, Destination::new(keys, viewer, audio));
        true
    }

    /// How one viewer's packets go out from the next frame on. The keys stay.
    pub fn configure(&self, id: u64, fec: FecConfig, pace_mbps: u32) {
        if let Some(destination) = self.shared.lock().unwrap().viewers.get_mut(&id) {
            destination.keys.fec = fec;
            destination.keys.pace_mbps = pace_mbps;
        }
    }

    /// Stop sending to one viewer; the stream goes on for the others.
    pub fn unwatch(&self, id: u64) {
        self.shared.lock().unwrap().viewers.remove(&id);
    }

    /// While the PC is locked (`Some`), nobody gets sound, and only these viewers its picture.
    pub fn set_lock(&self, viewers: Option<std::collections::BTreeSet<u64>>) {
        self.shared.lock().unwrap().lock = viewers;
    }

    /// The viewers the stream goes to.
    pub fn viewers(&self) -> Vec<u64> {
        self.shared.lock().unwrap().viewers.keys().copied().collect()
    }

    pub fn record_idr_request(&self) {
        self.shared.lock().unwrap().idr_requests += 1;
    }

    pub fn end(&self) {
        let mut s = self.shared.lock().unwrap();
        s.viewers.clear();
        s.epoch = None;
        s.generation += 1;
    }

    /// Never blocks; returns false if the frame was dropped.
    pub fn send(&self, m: MediaMsg) -> bool {
        let generation = self.shared.lock().unwrap().generation;
        self.enqueue(generation, m)
    }

    pub fn send_if_epoch(&self, epoch: u64, m: MediaMsg) -> bool {
        let generation = {
            let shared = self.shared.lock().unwrap();
            if shared.epoch != Some(epoch) { return false; }
            shared.generation
        };
        self.enqueue(generation, m)
    }

    fn enqueue(&self, generation: u64, m: MediaMsg) -> bool {
        match self.tx.try_send((generation, m)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => false,
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    #[cfg(test)]
    fn peer(&self, id: u64) -> Option<SocketAddr> {
        self.shared.lock().unwrap().viewers.get(&id).and_then(|d| d.peer)
    }
}

fn probe_loop(sock: &UdpSocket, shared: &Mutex<Shared>, stop: &AtomicBool) {
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Acquire) {
        let Ok((n, from)) = sock.recv_from(&mut buf) else {
            continue;
        };
        let mut s = shared.lock().unwrap();
        s.checked += 1;
        // Each viewer has its own key, so a sealed probe opens for one of them only. A plain
        // probe carries its viewer's whole token.
        for destination in s.viewers.values_mut() {
            let mut packet = buf[..n].to_vec();
            let probe = check_probe(&mut packet, &destination.keys.token, &destination.cipher);
            let accept = match probe {
                // A copy of a sealed probe has an old counter.
                Some(Probe::Sealed(counter)) => {
                    let newer = destination.last_sealed.is_none_or(|last| counter > last);
                    if newer { destination.last_sealed = Some(counter); }
                    newer
                }
                // A plain probe shows the token, so a copy may come from anywhere. Since the viewer
                // can seal, any plain probe is a copy.
                Some(Probe::Plain) => {
                    let from_viewer = destination.last_sealed.is_none() && destination.viewer == from.ip().to_canonical();
                    if !from_viewer && !destination.warned {
                        destination.warned = true;
                        tracing::warn!("media probe from {from} ignored: an older viewer's probe must come from its own address");
                    }
                    from_viewer
                }
                None => continue,
            };
            if accept && destination.peer != Some(from) {
                let kind = if matches!(probe, Some(Probe::Sealed(_))) { "sealed" } else { "plain" };
                tracing::info!("media peer is {from} ({kind} probe)");
                destination.peer = Some(from);
            }
            break;
        }
    }
}

/// What the sender keeps for one viewer: its packetizers, under the key they were made with.
struct Sender {
    key: [u8; 16],
    video: Packetizer,
    audio: Packetizer,
    vseq: u32,
    aseq: u32,
}

impl Sender {
    fn new(keys: &SessionKeys) -> Self {
        Self { key: keys.key, video: Packetizer::new(keys.fec, MediaCipher::new(&keys.key)),
            audio: Packetizer::new(Self::audio_fec(keys.fec), MediaCipher::new(&keys.key)), vseq: 0, aseq: 0 }
    }

    fn audio_fec(video: FecConfig) -> FecConfig { FecConfig { percent: 50, min_parity: 1, ..video } }
}

fn send_loop(
    sock: &UdpSocket,
    state: &UdpSocketState,
    shared: &Mutex<Shared>,
    rx: Receiver<(u64, MediaMsg)>,
    stop: &AtomicBool,
    segmented: bool,
) {
    let mut generation = u64::MAX;
    let mut senders: std::collections::BTreeMap<u64, Sender> = Default::default();
    let gso = if segmented { state.max_gso_segments().clamp(1, 64) } else { 1 };
    let mut stats = SendStats::default();
    let mut last_log = Instant::now();
    let mut last_idr_requests = 0;
    while !stop.load(Ordering::Acquire) {
        let (message_generation, msg) = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let is_audio = matches!(msg, MediaMsg::Audio { .. });
        // Where this message goes: each viewer with a known address, and its keys.
        let targets: Vec<(u64, SessionKeys, SocketAddr)> = {
            let s = shared.lock().unwrap();
            if s.generation != message_generation { continue; }
            if s.generation != generation {
                generation = s.generation;
                senders.clear();
                stats = SendStats::default();
                last_idr_requests = 0;
                last_log = Instant::now();
            }
            senders.retain(|id, sender| s.viewers.get(id).is_some_and(|d| d.keys.key == sender.key));
            s.viewers.iter().filter(|(_, d)| !is_audio || d.audio)
                .filter(|(id, _)| s.lock.as_ref().is_none_or(|viewers| !is_audio && viewers.contains(id)))
                .filter_map(|(&id, d)| d.peer.map(|peer| (id, d.keys.clone(), peer))).collect()
        };
        if targets.is_empty() { continue; }
        let origin = match &msg {
            MediaMsg::TaggedVideo { origin, .. } => origin.flags(),
            _ => 0,
        };
        match &msg {
            MediaMsg::Video { keyframe, .. } | MediaMsg::TaggedVideo { keyframe, .. } => {
                stats.frames += 1;
                stats.keyframes += u64::from(*keyframe);
            }
            MediaMsg::Audio { .. } => {}
        }
        for (id, keys, peer) in targets {
            let sender = senders.entry(id).or_insert_with(|| Sender::new(&keys));
            if is_audio { sender.audio.configure(Sender::audio_fec(keys.fec)); } else { sender.video.configure(keys.fec); }
            let (batch, paced) = match &msg {
                MediaMsg::Video { data, keyframe, capture_us } | MediaMsg::TaggedVideo { data, keyframe, capture_us, .. } => {
                    let f = origin | if *keyframe { flags::KEYFRAME } else { 0 };
                    let b = sender.video.packetize(StreamKind::Video, sender.vseq, *capture_us, f, data);
                    sender.vseq = sender.vseq.wrapping_add(1);
                    (b, keys.pace_mbps)
                }
                MediaMsg::Audio { data, capture_us } => {
                    let b = sender.audio.packetize(StreamKind::Audio, sender.aseq, *capture_us, 0, data);
                    sender.aseq = sender.aseq.wrapping_add(1);
                    (b, 0)
                }
            };
            let start = Instant::now();
            let mut sent = 0usize;
            // One GSO send must stay under the 64 KiB UDP datagram limit.
            let per_send = gso.min(65_000 / batch.packet_len).max(1);
            for chunk in batch.buf.chunks(batch.packet_len * per_send) {
                if stop.load(Ordering::Relaxed) { return; }
                let t = Transmit {
                    destination: peer,
                    ecn: None,
                    contents: chunk,
                    segment_size: (chunk.len() > batch.packet_len).then_some(batch.packet_len),
                    src_ip: None,
                };
                if let Err(e) = send_with_retry(sock, state, &t) {
                    tracing::debug!("send: {e}");
                    stats.dropped += 1;
                }
                sent += chunk.len();
                if paced > 0 {
                    // bytes * 8 / (Mbit/s) = µs
                    let due = Duration::from_micros((sent as u64 * 8) / paced as u64);
                    while start.elapsed() < due {
                        if stop.load(Ordering::Relaxed) { return; }
                        std::hint::spin_loop();
                    }
                }
            }
            stats.bytes += batch.buf.len() as u64;
        }
        if last_log.elapsed() > Duration::from_secs(5) {
            let secs = last_log.elapsed().as_secs_f64();
            let idr_requests = shared.lock().unwrap().idr_requests;
            tracing::info!(
                "media: {:.1} fps, {:.1} Mbit/s (incl. FEC), {} send errors, {} IDR requests, {} keyframes sent, {} viewers",
                stats.frames as f64 / secs,
                stats.bytes as f64 * 8.0 / secs / 1e6,
                stats.dropped,
                idr_requests.saturating_sub(last_idr_requests),
                stats.keyframes,
                senders.len(),
            );
            last_idr_requests = idr_requests;
            stats = SendStats::default();
            last_log = Instant::now();
        }
    }
}

fn send_with_retry(
    sock: &UdpSocket,
    state: &UdpSocketState,
    t: &Transmit<'_>,
) -> std::io::Result<()> {
    for _ in 0..50 {
        match state.send(UdpSockRef::from(sock), t) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_micros(100))
            }
            r => return r,
        }
    }
    Err(std::io::ErrorKind::WouldBlock.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::media::{plain_probe, sealed_probe};

    fn wait(server: &MediaServer, checked: u64) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.shared.lock().unwrap().checked < checked {
            assert!(Instant::now() < deadline, "probe not checked");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn segmented_and_plain_sends_have_the_same_wire_packets_and_release_the_port() {
        let cfg = FecConfig { max_shard_bytes: 400, percent: 20, min_parity: 2 };
        let key = [0x25; 16];
        let token = [0x7b; 16];
        let epoch = u64::from_le_bytes([0x7b; 8]);
        let data: Vec<u8> = (0..2400).map(|i| (i % 251) as u8).collect();
        let mut packetizer = Packetizer::new(cfg, MediaCipher::new(&key));
        let expected = packetizer.packetize(StreamKind::Video, 0, 1234, flags::KEYFRAME, &data);
        for segmented in [false, true] {
            let server = MediaServer::bind_with_segmentation(0, segmented).unwrap();
            let port = server.port;
            server.begin(SessionKeys { key, token, fec: cfg, pace_mbps: 0 }, "127.0.0.1".parse().unwrap());
            let receiver = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
            receiver.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            receiver.send_to(&plain_probe(&token), ("127.0.0.1", port)).unwrap();
            wait(&server, 1);
            assert!(server.peer(FIRST_VIEWER).is_some());
            let video = || MediaMsg::Video { data: data.clone(), capture_us: 1234, keyframe: true };
            assert!(!server.send_if_epoch(epoch + 1, video()));
            assert!(server.send_if_epoch(epoch, video()));
            let mut packet = [0; 1600];
            for want in expected.buf.chunks(expected.packet_len) {
                let size = receiver.recv(&mut packet).unwrap();
                assert_eq!(&packet[..size], want);
            }
            drop(server);
            assert_eq!(MediaServer::bind(port).unwrap().port, port);
        }
    }

    /// DESK-6: one stream to two viewers, each under its own key, in the same epoch.
    #[test]
    fn a_stream_goes_to_each_viewer_under_its_own_key() {
        let server = MediaServer::bind_at("127.0.0.1:0".parse().unwrap()).unwrap();
        let host = ("127.0.0.1", server.port);
        let fec = FecConfig { max_shard_bytes: 400, percent: 0, min_parity: 0 };
        let first = SessionKeys { key: [1; 16], token: [2; 16], fec, pace_mbps: 0 };
        let mut token = [2; 16];
        token[8..].copy_from_slice(&[3; 8]);
        let second = SessionKeys { key: [4; 16], token, fec, pace_mbps: 0 };
        server.begin_for(10, first.clone(), "127.0.0.1".parse().unwrap(), true);
        assert!(!server.watch(11, SessionKeys { token: [5; 16], ..second.clone() }, "127.0.0.1".parse().unwrap(), true),
            "another epoch's viewer joined");
        assert!(server.watch(11, second.clone(), "127.0.0.1".parse().unwrap(), false));
        assert_eq!(server.viewers(), vec![10, 11]);
        let (a, b) = (UdpSocket::bind("127.0.0.1:0").unwrap(), UdpSocket::bind("127.0.0.1:0").unwrap());
        for socket in [&a, &b] { socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap(); }
        a.send_to(&sealed_probe(&MediaCipher::new(&first.key), &first.token, 1), host).unwrap();
        b.send_to(&sealed_probe(&MediaCipher::new(&second.key), &second.token, 1), host).unwrap();
        wait(&server, 2);
        assert_eq!(server.peer(10), Some(a.local_addr().unwrap()));
        assert_eq!(server.peer(11), Some(b.local_addr().unwrap()));

        let data: Vec<u8> = (0..300).map(|i| i as u8).collect();
        let packet = |keys: &SessionKeys, kind, seq| {
            let mut packetizer = Packetizer::new(if kind == StreamKind::Audio {
                FecConfig { percent: 50, min_parity: 1, ..fec } } else { fec }, MediaCipher::new(&keys.key));
            packetizer.packetize(kind, seq, 5, if kind == StreamKind::Video { flags::KEYFRAME } else { 0 }, &data).buf.to_vec()
        };
        let epoch = token_epoch(&first.token);
        assert!(server.send_if_epoch(epoch, MediaMsg::Video { data: data.clone(), keyframe: true, capture_us: 5 }));
        let mut got = [0; 1600];
        let n = a.recv(&mut got).unwrap();
        assert_eq!(&got[..n], &packet(&first, StreamKind::Video, 0)[..n]);
        let n = b.recv(&mut got).unwrap();
        assert_eq!(&got[..n], &packet(&second, StreamKind::Video, 0)[..n], "the second viewer's own key");
        // Sound only to the viewer that has it.
        assert!(server.send_if_epoch(epoch, MediaMsg::Audio { data: data.clone(), capture_us: 5 }));
        let n = a.recv(&mut got).unwrap();
        assert_eq!(&got[..n], &packet(&first, StreamKind::Audio, 0)[..n]);
        // The first leaves, its parity packets read; the stream goes on for the second.
        a.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        while a.recv(&mut got).is_ok() {}
        server.unwatch(10);
        assert!(server.send_if_epoch(epoch, MediaMsg::Video { data: data.clone(), keyframe: true, capture_us: 5 }));
        let n = b.recv(&mut got).unwrap();
        assert_eq!(&got[..n], &packet(&second, StreamKind::Video, 1)[..n]);
        b.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        while b.recv(&mut got).is_ok() {}
        assert!(a.recv(&mut got).is_err(), "the viewer that left got more");
    }

    /// Someone who sees a probe can't send a copy and take the stream.
    #[test]
    fn copied_probes_cannot_take_the_stream() {
        let server = MediaServer::bind_at("127.0.0.1:0".parse().unwrap()).unwrap();
        let host = ("127.0.0.1", server.port);
        let keys = SessionKeys { key: [1; 16], token: [2; 16], fec: FecConfig::default(), pace_mbps: 0 };
        let cipher = MediaCipher::new(&keys.key);
        // The viewer's control connection comes from 127.0.0.1. Another machine is 127.0.0.2.
        server.begin(keys.clone(), "::ffff:127.0.0.1".parse().unwrap());
        let viewer = UdpSocket::bind("127.0.0.1:0").unwrap();
        // macOS has only 127.0.0.1 unless someone adds the rest.
        let Ok(other) = UdpSocket::bind("127.0.0.2:0") else { return eprintln!("skipped: no second loopback address") };
        let peer = || server.peer(FIRST_VIEWER);
        let mut checked = 0;
        let mut send = |from: &UdpSocket, packet: &[u8]| {
            from.send_to(packet, host).unwrap();
            checked += 1;
            wait(&server, checked);
        };

        // An older viewer: its plain probe counts only from its own address.
        send(&other, &plain_probe(&keys.token));
        assert_eq!(peer(), None, "a copied plain probe from elsewhere was accepted");
        send(&viewer, &plain_probe(&keys.token));
        assert_eq!(peer(), Some(viewer.local_addr().unwrap()));

        // A current viewer may move: a sealed probe counts from anywhere, once.
        let sealed = sealed_probe(&cipher, &keys.token, 5);
        send(&other, &sealed);
        assert_eq!(peer(), Some(other.local_addr().unwrap()));
        send(&viewer, &sealed);
        assert_eq!(peer(), Some(other.local_addr().unwrap()), "a copied sealed probe was accepted");
        send(&viewer, &sealed_probe(&cipher, &keys.token, 4));
        assert_eq!(peer(), Some(other.local_addr().unwrap()), "an older sealed probe was accepted");
        send(&viewer, &sealed_probe(&cipher, &keys.token, 6));
        assert_eq!(peer(), Some(viewer.local_addr().unwrap()));
        // After a sealed probe, plain ones are copies, even from the viewer's address.
        send(&other, &sealed_probe(&cipher, &keys.token, 7));
        send(&viewer, &plain_probe(&keys.token));
        assert_eq!(peer(), Some(other.local_addr().unwrap()), "a plain probe was accepted after a sealed one");
        // Another stream's key, or junk
        send(&viewer, &sealed_probe(&MediaCipher::new(&[9; 16]), &keys.token, 8));
        send(&viewer, b"\x5a\x02junk");
        assert_eq!(peer(), Some(other.local_addr().unwrap()));

        // A new stream starts over.
        server.begin(keys.rekey(), "127.0.0.1".parse().unwrap());
        assert_eq!(peer(), None);
        send(&viewer, &sealed);
        assert_eq!(peer(), None, "the old stream's probe was accepted");
    }
}
