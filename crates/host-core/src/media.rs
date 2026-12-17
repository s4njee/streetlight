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
            pace_mbps: req.pace_mbps,
        }
    }

    pub fn rekey(&self) -> Self {
        let mut token = [0; 16];
        rand::fill(&mut token);
        Self { key: MediaCipher::random_key(), token, ..self.clone() }
    }
}

struct Shared {
    session: Option<SessionKeys>,
    /// Opens the session's sealed probes
    cipher: Option<MediaCipher>,
    /// The address of the viewer's control connection. Plain probes count only from there.
    viewer: Option<IpAddr>,
    /// The counter of the last sealed probe accepted. After one, plain probes are refused.
    last_sealed: Option<u32>,
    warned: bool,
    peer: Option<SocketAddr>,
    generation: u64,
    idr_requests: u64,
    /// Datagrams the probe thread has looked at, for tests
    checked: u64,
}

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
            session: None,
            cipher: None,
            viewer: None,
            last_sealed: None,
            warned: false,
            peer: None,
            generation: 0,
            idr_requests: 0,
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
        let mut s = self.shared.lock().unwrap();
        s.cipher = Some(MediaCipher::new(&keys.key));
        s.session = Some(keys);
        s.viewer = Some(viewer.to_canonical());
        (s.last_sealed, s.warned) = (None, false);
        s.idr_requests = 0;
        s.peer = None;
        s.generation += 1;
    }

    pub fn record_idr_request(&self) {
        self.shared.lock().unwrap().idr_requests += 1;
    }

    pub fn end(&self) {
        let mut s = self.shared.lock().unwrap();
        s.session = None;
        (s.cipher, s.viewer, s.last_sealed) = (None, None, None);
        s.peer = None;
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
            if !shared.session.as_ref().is_some_and(|s| u64::from_le_bytes(s.token[..8].try_into().unwrap()).max(1) == epoch) { return false; }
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
}

fn probe_loop(sock: &UdpSocket, shared: &Mutex<Shared>, stop: &AtomicBool) {
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Acquire) {
        let Ok((n, from)) = sock.recv_from(&mut buf) else {
            continue;
        };
        let mut s = shared.lock().unwrap();
        s.checked += 1;
        let probe = match (&s.session, &s.cipher) {
            (Some(session), Some(cipher)) => check_probe(&mut buf[..n], &session.token, cipher),
            _ => None,
        };
        let accept = match probe {
            // A copy of a sealed probe has an old counter.
            Some(Probe::Sealed(counter)) => {
                let newer = s.last_sealed.is_none_or(|last| counter > last);
                if newer { s.last_sealed = Some(counter); }
                newer
            }
            // A plain probe shows the token, so a copy may come from anywhere. Since the viewer
            // can seal, any plain probe is a copy.
            Some(Probe::Plain) => {
                let from_viewer = s.last_sealed.is_none() && s.viewer == Some(from.ip().to_canonical());
                if !from_viewer && !s.warned {
                    s.warned = true;
                    tracing::warn!("media probe from {from} ignored: an older viewer's probe must come from its own address");
                }
                from_viewer
            }
            None => false,
        };
        if accept && s.peer != Some(from) {
            let kind = if matches!(probe, Some(Probe::Sealed(_))) { "sealed" } else { "plain" };
            tracing::info!("media peer is {from} ({kind} probe)");
            s.peer = Some(from);
        }
    }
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
    let mut video: Option<Packetizer> = None;
    let mut audio: Option<Packetizer> = None;
    let (mut vseq, mut aseq) = (0u32, 0u32);
    let mut pace_mbps = 0;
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
        let peer = {
            let s = shared.lock().unwrap();
            if s.generation != message_generation { continue; }
            if s.generation != generation {
                generation = s.generation;
                (vseq, aseq) = (0, 0);
                stats = SendStats::default();
                last_idr_requests = 0;
                last_log = Instant::now();
                if let Some(k) = &s.session {
                    video = Some(Packetizer::new(k.fec, MediaCipher::new(&k.key)));
                    let afec = FecConfig {
                        percent: 50,
                        min_parity: 1,
                        ..k.fec
                    };
                    audio = Some(Packetizer::new(afec, MediaCipher::new(&k.key)));
                    pace_mbps = k.pace_mbps;
                } else {
                    (video, audio) = (None, None);
                }
            }
            s.peer
        };
        let Some(peer) = peer else { continue };
        let origin = match &msg {
            MediaMsg::TaggedVideo { origin, .. } => origin.flags(),
            _ => 0,
        };
        let (batch, paced) = match msg {
            MediaMsg::Video {
                data,
                keyframe,
                capture_us,
            } | MediaMsg::TaggedVideo { data, keyframe, capture_us, .. } => {
                let Some(p) = video.as_mut() else { continue };
                let f = origin | if keyframe { flags::KEYFRAME } else { 0 };
                let b = p.packetize(StreamKind::Video, vseq, capture_us, f, &data);
                vseq = vseq.wrapping_add(1);
                stats.frames += 1;
                stats.keyframes += u64::from(keyframe);
                (b, pace_mbps)
            }
            MediaMsg::Audio { data, capture_us } => {
                let Some(p) = audio.as_mut() else { continue };
                let b = p.packetize(StreamKind::Audio, aseq, capture_us, 0, &data);
                aseq = aseq.wrapping_add(1);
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
        if last_log.elapsed() > Duration::from_secs(5) {
            let secs = last_log.elapsed().as_secs_f64();
            let idr_requests = shared.lock().unwrap().idr_requests;
            tracing::info!(
                "media: {:.1} fps, {:.1} Mbit/s (incl. FEC), {} send errors, {} IDR requests, {} keyframes sent",
                stats.frames as f64 / secs,
                stats.bytes as f64 * 8.0 / secs / 1e6,
                stats.dropped,
                idr_requests.saturating_sub(last_idr_requests),
                stats.keyframes,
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
            assert!(server.shared.lock().unwrap().peer.is_some());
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
        let other = UdpSocket::bind("127.0.0.2:0").unwrap();
        let peer = || server.shared.lock().unwrap().peer;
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
