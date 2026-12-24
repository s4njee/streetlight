//! Malformed input for everything that reads the network (TRUST-5): it may be refused, but it must
//! not panic, hang or take much memory. Messages are valid ones with bytes changed, cut, repeated
//! and joined, and plain noise. Runs a second for each test, always with the same input; for a
//! long run:
//!   SL_FUZZ_SECS=600 SL_FUZZ_SEED=7 cargo test --release -p streetlight-proto --test fuzz
use std::fmt::Debug;
use std::time::{Duration, Instant};

use serde::{Serialize, de::DeserializeOwned};
use streetlight_proto::control::{self, *};
use streetlight_proto::crypto::MediaCipher;
use streetlight_proto::fec::{Assembled, FecConfig, Packetizer, Reassembler};
use streetlight_proto::media::{self, HEADER_LEN, MediaHeader, StreamKind};
use streetlight_proto::{cursor, dualsense, pair, transfer};

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize { (self.next() % n.max(1) as u64) as usize }
    /// Sizes and counts at their limits find more than random ones.
    fn edge(&mut self) -> u64 { [0, 1, 2, 0x7f, 0x80, 0xff, 0x7fff, 0xffff, 0x7fff_ffff, 0xffff_ffff, u64::MAX][self.below(11)] }

    fn noise(&mut self, most: usize) -> Vec<u8> { (0..self.below(most)).map(|_| self.next() as u8).collect() }

    fn changed(&mut self, seeds: &[Vec<u8>]) -> Vec<u8> {
        let mut data = seeds[self.below(seeds.len())].clone();
        for _ in 0..=self.below(4) {
            let at = self.below(data.len());
            match self.below(8) {
                0 if !data.is_empty() => data[at] ^= 1 << self.below(8),
                1 if !data.is_empty() => data[at] = self.next() as u8,
                2 => data.truncate(at),
                3 => { let piece = self.noise(12); data.splice(at..at, piece); }
                4 => { let other = &seeds[self.below(seeds.len())]; data.truncate(at); data.extend_from_slice(&other[self.below(other.len())..]); }
                // A length or number in postcard's own encoding, in place of a byte
                5 if !data.is_empty() => { let n = postcard::to_stdvec(&self.edge()).unwrap(); data.splice(at..at + 1, n); }
                6 if !data.is_empty() => { let copy = data[at..(at + 1 + self.below(16)).min(data.len())].to_vec(); data.splice(at..at, copy); }
                _ => data = self.noise(200),
            }
        }
        data
    }
}

fn fuzz(name: &str, mut one: impl FnMut(&mut Random)) {
    let number = |name| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let mut random = Random(number("SL_FUZZ_SEED").unwrap_or(0x5eed).max(1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let (end, mut runs) = (Instant::now() + Duration::from_secs(number("SL_FUZZ_SECS").unwrap_or(1)), 0u64);
    while Instant::now() < end {
        let started = Instant::now();
        for _ in 0..50 { one(&mut random); runs += 1; }
        assert!(started.elapsed() < Duration::from_secs(20), "{name}: one input takes too long");
    }
    println!("{name}: {runs} inputs");
}

/// Every message of an enum: its number, and enough bytes for its fields.
fn messages(random: &mut Random, real: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut seeds = real;
    for kind in 0..100u8 {
        for fill in [0u8, 1, 3] { let mut seed = vec![kind]; seed.extend(std::iter::repeat_n(fill, 60)); seeds.push(seed); }
        let mut seed = vec![kind];
        seed.extend(random.noise(80));
        seeds.push(seed);
    }
    seeds
}

/// What was read is written and read again the same.
fn read<T: Serialize + DeserializeOwned>(data: &[u8]) -> Option<T> {
    let value: T = control::decode(data).ok()?;
    let written = postcard::to_stdvec(&value).unwrap();
    let again: T = control::decode(&written).expect("what was written can be read");
    assert_eq!(postcard::to_stdvec(&again).unwrap(), written);
    Some(value)
}

fn parser<T: Serialize + DeserializeOwned>(name: &str, real: Vec<Vec<u8>>, check: impl Fn(T)) {
    let seeds = messages(&mut Random(99), real);
    let mut understood = 0u64;
    fuzz(name, |random| if let Some(value) = read::<T>(&random.changed(&seeds)) { understood += 1; check(value); });
    assert!(understood > 100, "{name}: hardly any input got past the parser ({understood})");
}

fn bytes(value: &impl Serialize) -> Vec<u8> { postcard::to_stdvec(value).unwrap() }
fn shown(value: &impl Debug) { assert!(!format!("{value:?}").is_empty()); }

#[test]
fn control_messages_from_a_viewer() {
    parser::<ClientMsg>("ClientMsg", vec![bytes(&ClientMsg::Ping { client_us: 5 }), bytes(&ClientMsg::TestNetwork { run: 1, kbps: 1 })], |_| {});
}

#[test]
fn control_messages_from_a_host() { parser::<HostMsg>("HostMsg", vec![], |_| {}); }

#[test]
fn input() {
    let real = vec![bytes(&InputEvent::Key { code: 30, down: true }), bytes(&InputEvent::Text("héllo".into())),
        bytes(&InputEvent::Scoped { epoch: 1, body: bytes(&InputEvent::MouseMove { dx: 1, dy: -1 }) })];
    parser::<InputEvent>("InputEvent", real, |event| {
        if let InputEvent::Text(text) = &event { valid_typed_text(text); }
        shown(&event);
        event.for_epoch(Some(1));
    });
}

#[test]
fn clipboard() {
    let real = vec![bytes(&ClipboardAction::Write("x".into())),
        bytes(&ClipboardAction::WriteRich(ClipboardContent::Html { html: "<b>x</b>".into(), plain_text: Some("x".into()) })),
        bytes(&ClipboardAction::WriteRich(ClipboardContent::Png(vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0])))];
    parser::<ClipboardAction>("ClipboardAction", real, |action| {
        action.validation_error();
        if let ClipboardAction::WriteRich(content) = action { content.digest(); let _ = content.fitted(); }
    });
    parser::<ClipboardReply>("ClipboardReply", vec![], |reply| { reply.validated(); });
}

#[test]
fn files() {
    use transfer::*;
    let entry = |path: &[&str], kind| Entry { path: path.iter().map(|s| (*s).into()).collect(), kind };
    let folder = Manifest { name: "folder".into(), contents: Contents::Folder(vec![
        entry(&["a"], EntryKind::Directory), entry(&["a", "b.txt"], EntryKind::File { size: 9 }), entry(&["c"], EntryKind::File { size: 0 })]) };
    let file = Manifest { name: "x.bin".into(), contents: Contents::File { size: 1 << 20 } };
    parser::<Manifest>("Manifest", vec![bytes(&folder), bytes(&file)], |manifest| {
        // Only a valid one is used any further.
        if let Ok(total) = manifest.validate() {
            assert!(total <= MAX_BUNDLE_BYTES && valid_name(&manifest.name));
            for done in [0, 1, total / 2, total, u64::MAX] { manifest.position(done); }
            for index in [0, 1, 2, u16::MAX] { manifest.done_at(index, 1); }
            if let Contents::Folder(entries) = &manifest.contents {
                for name in entries.iter().flat_map(|e| &e.path) { assert!(name != ".." && !name.contains(['/', '\\', '\0'])); }
            }
        }
    });
    parser::<Request>("file Request", vec![], |request| { request.action.direction(); });
    parser::<Reply>("file Reply", vec![], |_| {});
}

#[test]
fn datagrams() {
    parser::<cursor::Datagram>("cursor Datagram", vec![], |_| {});
    parser::<cursor::Bitmap>("cursor Bitmap", vec![], |bitmap| {
        if bitmap.valid() { assert_eq!(bitmap.width as usize * bitmap.height as usize * 4, bitmap.rgba.len()); }
    });
    parser::<Feedback>("Feedback", vec![], |feedback| shown(&feedback));
    fuzz("tagged datagrams", |random| {
        let seeds = [control::PLAY_PROBE_TAG.to_vec(), vec![0; 40]];
        let data = random.changed(&seeds);
        control::play_probe(&data);
        control::microphone_sound(&data);
        control::network_test_number(&data);
    });
}

#[test]
fn controller_reports() {
    fuzz("DualSense reports", |random| {
        let mut report = random.noise(100);
        if !report.is_empty() && random.below(2) == 0 { report[0] = [0x01, 0x02, 0x31, 0x05][random.below(4)]; }
        dualsense::OutputReport::decode(&report);
        dualsense::Calibration::parse(&report);
        if let Some(state) = dualsense::InputReport::decode(&report) { state.charge(); }
    });
}

#[test]
fn invitation_links() {
    use streetlight_proto::invite::{Invitation, random_secret};
    let link = Invitation { fingerprint: "0f".repeat(32), secret: random_secret(), addresses: vec!["10.0.0.2:47800".into()], name: "PC".into() }.link();
    let seeds = [link.into_bytes()];
    fuzz("invitation links", |random| {
        let data = random.changed(&seeds);
        if let Some(invitation) = Invitation::parse(&String::from_utf8_lossy(&data)) { assert_eq!(Invitation::parse(&invitation.link()), Some(invitation)); }
    });
}

#[test]
fn probes_and_pairing() {
    let (token, cipher) = ([7; 16], MediaCipher::new(&[1; 16]));
    let seeds = [media::plain_probe(&token).to_vec(), media::sealed_probe(&cipher, &token, 3).to_vec()];
    fuzz("probes", |random| {
        let mut packet = random.changed(&seeds);
        if let Some(media::Probe::Sealed(counter)) = media::check_probe(&mut packet, &token, &cipher) { assert_eq!(counter, 3, "a forged probe"); }
    });
    let (_, real) = pair::PairSide::client("1234");
    let seeds = [real];
    fuzz("pairing", |random| {
        let (side, _) = pair::PairSide::host("1234");
        if let Some(key) = side.finish(&random.changed(&seeds)) { assert!(!key.verify(b"client", &[0; 32], &[0; 32], &random.noise(64))); }
    });
}

/// Anyone on the network can send these; they lack the stream's key.
#[test]
fn media_packets_from_a_stranger() {
    let mut packets = Vec::new();
    let mut sender = Packetizer::new(FecConfig::default(), MediaCipher::new(&[2; 16]));
    for n in 0..4 { packets.extend(sender.packetize(StreamKind::Video, n, 0, 0, &vec![n as u8; 5000]).packets().map(<[u8]>::to_vec)); }
    let mut receiver = Reassembler::new(StreamKind::Video, MediaCipher::new(&[9; 16]));
    fuzz("packets without the key", |random| {
        let mut out = Vec::new();
        receiver.push(&mut random.changed(&packets), &mut out);
        assert!(out.is_empty(), "a packet without the key got through");
    });
}

/// A paired host, or someone who took it over, has the key and can send any header.
#[test]
fn media_packets_with_the_key() {
    let cipher = MediaCipher::new(&[2; 16]);
    let mut receiver = Reassembler::new(StreamKind::Video, MediaCipher::new(&[2; 16]));
    let mut frame = 0u32;
    fuzz("packets with the key", |random| {
        let size = |random: &mut Random| match random.below(4) { 0 => random.edge() as u16, 1 => random.next() as u16, _ => random.below(9) as u16 };
        let (data_shards, parity_shards) = (size(random), size(random));
        let shard_bytes = if random.below(6) == 0 { size(random) & !1 } else { [2, 64, 1400][random.below(3)] };
        frame = match random.below(12) { 0 => random.next() as u32, 1 => frame.wrapping_sub(3), _ => frame.wrapping_add(random.below(3) as u32) };
        let mut header = MediaHeader { stream: StreamKind::Video, shard_index: 0, frame_number: frame, data_shards, parity_shards,
            frame_bytes: random.edge().min(data_shards as u64 * shard_bytes as u64) as u32, capture_us: 0, shard_bytes, flags: random.below(4) as u8 };
        let total = header.total_shards();
        let mut out = Vec::new();
        for _ in 0..random.below(14) {
            header.shard_index = random.below(total) as u16;
            let mut packet = vec![0; HEADER_LEN + shard_bytes as usize + media::TAG_LEN];
            header.write(&mut packet);
            cipher.seal(&header, &mut packet);
            receiver.push(&mut packet, &mut out);
        }
        receiver.poll(&mut out);
        for event in &out { if let Assembled::Frame { data, .. } = event { assert!(data.len() <= 80 << 20); } }
        assert!(receiver.waiting_bytes() <= 256 << 20, "{} bytes wait", receiver.waiting_bytes());
    });
}
