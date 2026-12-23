//! Saving a stream as it arrives (DESK-15): the host's video and sound into a Matroska file,
//! without decoding or encoding them again. A file starts at a keyframe; after a lost frame the
//! recording waits for the next keyframe rather than save a broken picture. When the stream goes
//! on at a new size, the next file starts: "name (2).mkv". A thread of its own writes, so a slow
//! disk never holds up the picture; it drops frames to the next keyframe instead.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use streetlight_proto::audio::Layout;
use streetlight_proto::control::{Codec, ColorSpace, StreamInfo};

use crate::{VideoContext, VideoFrame};

/// Each Opus packet from the host holds 5 ms.
const AUDIO_PACKET_US: u64 = 5_000;
/// Frames and packets waiting for the disk before the recording skips to the next keyframe
const QUEUE: usize = 512;

/// A recording as it goes.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RecordingStatus {
    /// Of video saved, across its files
    pub seconds: f64,
    pub bytes: u64,
    /// The files written so far, the one being written last
    pub files: Vec<PathBuf>,
    /// Why it stopped saving: the disk is full, say. The files so far stay.
    pub error: Option<String>,
}

enum Item {
    /// A new file at the next keyframe, for a stream of this kind
    Begin(StreamInfo),
    Video { data: Vec<u8>, key: bool, us: u64 },
    Audio { data: Vec<u8>, us: u64 },
}

/// A recording of the stream, fed by the media thread.
pub(crate) struct Recording {
    tx: Option<mpsc::SyncSender<Item>>,
    thread: Option<thread::JoinHandle<()>>,
    status: Arc<Mutex<RecordingStatus>>,
    /// The stream it records, as last configured; a new one starts a new file
    info: Option<StreamInfo>,
    /// Waits for a keyframe: to begin, or after a loss
    waiting: bool,
    /// The next keyframe begins a file
    begin: bool,
    lost: u64,
    clock: Option<Clock>,
}

impl Recording {
    /// Records to `path`, and to "path (2)" and on when the stream changes size. Nothing is
    /// written until a keyframe comes. Refuses a path that is there already.
    pub(crate) fn start(path: PathBuf) -> Result<Self> {
        if path.exists() { bail!("{} is there already", path.display()); }
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        anyhow::ensure!(folder.is_dir(), "there is no folder {}", folder.display());
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let status = Arc::new(Mutex::new(RecordingStatus::default()));
        let writer_status = status.clone();
        let thread = thread::Builder::new().name("streetlight-recording".into())
            .spawn(move || write(path, rx, writer_status)).context("could not start recording")?;
        Ok(Self { tx: Some(tx), thread: Some(thread), status, info: None, waiting: true, begin: true, lost: 0, clock: None })
    }

    pub(crate) fn status(&self) -> RecordingStatus { self.status.lock().unwrap().clone() }

    /// Finishes the file being written, and returns how the recording ended.
    pub(crate) fn finish(mut self) -> RecordingStatus {
        self.tx.take();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
        self.status()
    }

    /// The stream starts, or goes on at another size: a new file from its first keyframe.
    pub(crate) fn configure(&mut self, info: &StreamInfo) {
        if self.info.as_ref().is_some_and(|old| same_kind(old, info)) { return; }
        self.info = Some(info.clone());
        (self.begin, self.waiting, self.clock) = (true, true, None);
    }

    /// A frame of the stream `info` describes.
    pub(crate) fn video(&mut self, info: &StreamInfo, frame: &VideoFrame, context: &VideoContext) {
        if self.info.is_none() { self.configure(info); }
        // A lost frame breaks the pictures that follow it until the next keyframe.
        if context.frames_lost > self.lost {
            self.lost = context.frames_lost;
            self.waiting = true;
        }
        if self.waiting && !frame.keyframe { return; }
        let Some(info) = self.info.clone() else { return };
        if self.begin {
            if !self.send(Item::Begin(info)) { return; }
            self.clock = Some(Clock::new(frame));
            self.begin = false;
        }
        let Some(clock) = self.clock.as_mut() else { return };
        let us = clock.video(frame);
        self.waiting = !self.send(Item::Video { data: frame.data.clone(), key: frame.keyframe, us });
    }

    /// A packet that arrived at `now`, in µs on this device's clock.
    pub(crate) fn audio(&mut self, packet: &[u8], now: u64) {
        let Some(clock) = self.clock.as_mut() else { return };
        let us = clock.audio(now);
        self.send(Item::Audio { data: packet.to_vec(), us });
    }

    pub(crate) fn audio_lost(&mut self) {
        if let Some(clock) = self.clock.as_mut() { clock.audio_lost(); }
    }

    /// False when the writer is behind (the recording skips to the next keyframe) or has stopped.
    fn send(&mut self, item: Item) -> bool {
        let Some(tx) = &self.tx else { return false };
        match tx.try_send(item) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => false,
            Err(mpsc::TrySendError::Disconnected(_)) => { self.tx = None; false }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

/// Whether a file can go on across a configure: the same picture and sound.
fn same_kind(a: &StreamInfo, b: &StreamInfo) -> bool {
    (a.codec, a.color, a.width, a.height, a.audio_channels) == (b.codec, b.color, b.width, b.height, b.audio_channels)
}

/// Times in a file, in µs from its first keyframe: video from the host's capture clock, sound
/// from when it arrives, counted in 5 ms packets.
struct Clock {
    /// When the first keyframe arrived, on this device's clock
    local0: u64,
    last_capture: u32,
    video_us: u64,
    last_video: Option<u64>,
    audio_us: Option<u64>,
}

impl Clock {
    fn new(first: &VideoFrame) -> Self {
        Self { local0: first.received_us, last_capture: first.capture_us, video_us: 0, last_video: None, audio_us: None }
    }

    fn video(&mut self, frame: &VideoFrame) -> u64 {
        let us = if frame.capture_us != 0 && self.last_capture != 0 {
            // The host's clock in µs wraps every 71 minutes.
            let step = i64::from(frame.capture_us.wrapping_sub(self.last_capture) as i32);
            self.last_capture = frame.capture_us;
            self.video_us = self.video_us.saturating_add_signed(step);
            self.video_us
        } else {
            frame.received_us.saturating_sub(self.local0)
        };
        let us = self.last_video.map_or(us, |last| us.max(last + 1));
        self.last_video = Some(us);
        us
    }

    /// A packet that arrived at `now`: right after the last, unless the sound stopped for a while.
    fn audio(&mut self, now: u64) -> u64 {
        let arrived = now.saturating_sub(self.local0);
        let at = self.audio_us.filter(|next| next.abs_diff(arrived) < 150_000).unwrap_or(arrived);
        self.audio_us = Some(at + AUDIO_PACKET_US);
        at
    }

    fn audio_lost(&mut self) {
        if let Some(next) = self.audio_us.as_mut() { *next += AUDIO_PACKET_US; }
    }
}

/// The writer thread: files for the items until the recording stops.
fn write(base: PathBuf, rx: mpsc::Receiver<Item>, status: Arc<Mutex<RecordingStatus>>) {
    let (mut file, mut pending, mut part) = (None::<Mkv>, None::<StreamInfo>, 0u32);
    let (mut seconds, mut bytes) = (0.0, 0u64);
    for item in rx {
        let step = (|| -> Result<()> {
            match item {
                Item::Begin(info) => {
                    if let Some(done) = file.take() {
                        let (s, b) = done.finish()?;
                        (seconds, bytes) = (seconds + s, bytes + b);
                    }
                    pending = Some(info);
                }
                Item::Video { data, key, us } => {
                    if file.is_none() {
                        let Some(info) = pending.as_ref().filter(|_| key) else { return Ok(()) };
                        let Some(private) = codec_private(info, &data) else { return Ok(()) };
                        part += 1;
                        let path = part_path(&base, part);
                        file = Some(Mkv::create(&path, info, &private)?);
                        pending = None;
                        status.lock().unwrap().files.push(path);
                    }
                    if let Some(f) = file.as_mut() { f.video(&data, key, us)?; }
                }
                Item::Audio { data, us } => if let Some(f) = file.as_mut() { f.audio(&data, us)?; },
            }
            Ok(())
        })();
        let mut s = status.lock().unwrap();
        (s.seconds, s.bytes) = (seconds + file.as_ref().map_or(0.0, Mkv::seconds), bytes + file.as_ref().map_or(0, |f| f.bytes));
        if let Err(error) = step {
            s.error = Some(format!("{error:#}"));
            drop(s);
            if let Some(f) = file.take() { let _ = f.finish(); }
            return;
        }
    }
    if let Some(f) = file.take() {
        let done = f.finish();
        let mut s = status.lock().unwrap();
        match done {
            Ok((sec, b)) => (s.seconds, s.bytes) = (seconds + sec, bytes + b),
            Err(error) => s.error = Some(format!("{error:#}")),
        }
    }
}

/// "name.mkv", then "name (2).mkv" and on, skipping names that are taken.
fn part_path(base: &Path, part: u32) -> PathBuf {
    if part == 1 { return base.to_path_buf(); }
    let stem = base.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = base.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (part..).map(|n| base.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).expect("a free name")
}

// ---- Matroska ----

mod id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const SEEK_HEAD: u32 = 0x114D_9B74;
    pub const SEEK: u32 = 0x4DBB;
    pub const SEEK_ID: u32 = 0x53AB;
    pub const SEEK_POSITION: u32 = 0x53AC;
    pub const VOID: u32 = 0xEC;
    pub const INFO: u32 = 0x1549_A966;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const TIMESTAMP: u32 = 0xE7;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const CUES: u32 = 0x1C53_BB6B;
    pub const CUE_POINT: u32 = 0xBB;
    pub const CUE_TIME: u32 = 0xB3;
    pub const CUE_TRACK_POSITIONS: u32 = 0xB7;
    pub const CUE_TRACK: u32 = 0xF7;
    pub const CUE_CLUSTER_POSITION: u32 = 0xF1;
}

const UNKNOWN_SIZE: [u8; 8] = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
/// Room at the front of the segment for a SeekHead that points at the Cues, written at the end
const SEEK_ROOM: usize = 64;
const VIDEO: u8 = 1;
const AUDIO: u8 = 2;

fn put_id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    out.extend_from_slice(&bytes[bytes.iter().position(|&b| b != 0).unwrap_or(3)..]);
}

fn put_size(out: &mut Vec<u8>, size: u64) {
    let mut len = 1;
    while len < 8 && size >= (1u64 << (7 * len)) - 1 { len += 1; }
    out.extend_from_slice(&(size | (1u64 << (7 * len))).to_be_bytes()[8 - len..]);
}

/// An 8-byte size, to patch in place.
fn size8(size: u64) -> [u8; 8] { (size | (1u64 << 56)).to_be_bytes() }

fn element(out: &mut Vec<u8>, id: u32, body: &[u8]) {
    put_id(out, id);
    put_size(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn uint(out: &mut Vec<u8>, id: u32, value: u64) {
    let bytes = value.to_be_bytes();
    element(out, id, &bytes[bytes.iter().position(|&b| b != 0).unwrap_or(7)..]);
}

fn float(out: &mut Vec<u8>, id: u32, value: f64) { element(out, id, &value.to_be_bytes()); }

fn nested(out: &mut Vec<u8>, id: u32, body: impl FnOnce(&mut Vec<u8>)) {
    let mut inner = Vec::new();
    body(&mut inner);
    element(out, id, &inner);
}

/// The codec's name and setup in Matroska, from a keyframe's parameter sets.
fn codec_private(info: &StreamInfo, key: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    match info.codec {
        Codec::H264 | Codec::H264444 => Some(("V_MPEG4/ISO/AVC", avc_config(key)?)),
        Codec::Hevc => Some(("V_MPEGH/ISO/HEVC", hevc_config(key, info.color.bit_depth())?)),
        Codec::Av1 => Some(("V_AV1", av1_config(key, info.color.bit_depth())?)),
        Codec::Auto => None,
    }
}

struct Mkv {
    out: BufWriter<File>,
    /// Where the segment's size is, and where its contents start
    segment: (u64, u64),
    duration_at: u64,
    codec: Codec,
    audio: bool,
    frame_ms: u64,
    /// The open cluster: where its size is, where its contents start, and its time in ms
    cluster: Option<(u64, u64, u64)>,
    cues: Vec<(u64, u64)>,
    last_ms: u64,
    last_video: Option<u64>,
    bytes: u64,
}

impl Mkv {
    fn create(path: &Path, info: &StreamInfo, (codec_id, private): &(&str, Vec<u8>)) -> Result<Self> {
        let file = File::options().write(true).create_new(true).open(path)
            .with_context(|| format!("could not create {}", path.display()))?;
        let mut head = Vec::new();
        nested(&mut head, id::EBML, |e| {
            uint(e, 0x4286, 1);
            uint(e, 0x42F7, 1);
            uint(e, 0x42F2, 4);
            uint(e, 0x42F3, 8);
            element(e, 0x4282, b"matroska");
            uint(e, 0x4287, 4);
            uint(e, 0x4285, 2);
        });
        put_id(&mut head, id::SEGMENT);
        let segment_size = head.len() as u64;
        head.extend_from_slice(&UNKNOWN_SIZE);
        let segment_start = head.len() as u64;
        put_id(&mut head, id::VOID);
        put_size(&mut head, (SEEK_ROOM - 2) as u64);
        head.resize(head.len() + SEEK_ROOM - 2, 0);
        // Info, with the duration patched at the end
        let mut info_body = Vec::new();
        uint(&mut info_body, 0x2AD7B1, 1_000_000);
        element(&mut info_body, 0x4D80, b"Streetlight");
        element(&mut info_body, 0x5741, b"Streetlight");
        put_id(&mut info_body, 0x4489);
        put_size(&mut info_body, 8);
        let duration_in_info = info_body.len();
        info_body.extend_from_slice(&0f64.to_be_bytes());
        put_id(&mut head, id::INFO);
        put_size(&mut head, info_body.len() as u64);
        let duration_at = (head.len() + duration_in_info) as u64;
        head.extend_from_slice(&info_body);
        let audio = Layout::from_channels(info.audio_channels).filter(|_| info.audio_sample_rate == 48_000);
        nested(&mut head, id::TRACKS, |t| {
            nested(t, id::TRACK_ENTRY, |e| {
                uint(e, 0xD7, VIDEO.into());
                uint(e, 0x73C5, VIDEO.into());
                uint(e, 0x83, 1);
                uint(e, 0x9C, 0);
                element(e, 0x86, codec_id.as_bytes());
                element(e, 0x63A2, private);
                nested(e, 0xE0, |v| {
                    uint(v, 0xB0, info.width.into());
                    uint(v, 0xBA, info.height.into());
                    nested(v, 0x55B0, |c| colour(c, info.color));
                });
            });
            if let Some(layout) = audio {
                nested(t, id::TRACK_ENTRY, |e| {
                    uint(e, 0xD7, AUDIO.into());
                    uint(e, 0x73C5, AUDIO.into());
                    uint(e, 0x83, 2);
                    uint(e, 0x9C, 0);
                    element(e, 0x86, b"A_OPUS");
                    element(e, 0x63A2, &opus_head(layout));
                    uint(e, 0x56AA, 0);
                    uint(e, 0x56BB, 80_000_000);
                    nested(e, 0xE1, |a| {
                        float(a, 0xB5, 48_000.0);
                        uint(a, 0x9F, layout.channels().into());
                    });
                });
            }
        });
        let mut out = BufWriter::new(file);
        out.write_all(&head)?;
        Ok(Self {
            out, segment: (segment_size, segment_start), duration_at, codec: info.codec, audio: audio.is_some(),
            frame_ms: 1000 / u64::from(info.fps.max(1)), cluster: None, cues: Vec::new(), last_ms: 0, last_video: None, bytes: head.len() as u64,
        })
    }

    fn seconds(&self) -> f64 { self.last_ms as f64 / 1000.0 }

    fn video(&mut self, data: &[u8], key: bool, us: u64) -> Result<()> {
        // Times are in whole milliseconds: two frames close together mustn't share one.
        let ms = match self.last_video { Some(last) => (us / 1000).max(last + 1), None => us / 1000 };
        self.last_video = Some(ms);
        let frame = match self.codec {
            Codec::Av1 => av1_without_delimiters(data),
            _ => length_prefixed(data),
        };
        if frame.is_empty() { return Ok(()); }
        if key || self.cluster.is_none_or(|(_, _, at)| ms > at + 30_000) {
            self.open_cluster(ms)?;
            if key { self.cues.push((ms, self.cluster.map_or(0, |(_, start, _)| start - 8 - 4 - self.segment.1))); }
        }
        self.block(VIDEO, &frame, ms, key)?;
        self.last_ms = self.last_ms.max(ms);
        Ok(())
    }

    fn audio(&mut self, packet: &[u8], us: u64) -> Result<()> {
        let Some((_, _, at)) = self.cluster.filter(|_| self.audio) else { return Ok(()) };
        let ms = us / 1000;
        if ms + 32_000 < at { return Ok(()); }
        if ms > at + 32_000 { self.open_cluster(ms)?; }
        self.block(AUDIO, packet, ms, true)
    }

    fn block(&mut self, track: u8, data: &[u8], ms: u64, key: bool) -> Result<()> {
        let (_, _, at) = self.cluster.context("no cluster")?;
        let relative = i16::try_from(ms as i64 - at as i64).context("a block too far from its cluster")?;
        let mut head = Vec::with_capacity(16);
        put_id(&mut head, id::SIMPLE_BLOCK);
        put_size(&mut head, data.len() as u64 + 4);
        head.push(0x80 | track);
        head.extend_from_slice(&relative.to_be_bytes());
        head.push(if key { 0x80 } else { 0 });
        self.out.write_all(&head)?;
        self.out.write_all(data)?;
        self.bytes += (head.len() + data.len()) as u64;
        Ok(())
    }

    fn open_cluster(&mut self, ms: u64) -> Result<()> {
        self.close_cluster()?;
        let mut head = Vec::new();
        put_id(&mut head, id::CLUSTER);
        let size_at = self.bytes + head.len() as u64;
        head.extend_from_slice(&UNKNOWN_SIZE);
        uint(&mut head, id::TIMESTAMP, ms);
        self.out.write_all(&head)?;
        self.cluster = Some((size_at, size_at + 8, ms));
        self.bytes += head.len() as u64;
        Ok(())
    }

    /// Writes the open cluster's size in place: until then it is "unknown", which players read
    /// to the end of a file cut short.
    fn close_cluster(&mut self) -> Result<()> {
        if let Some((size_at, start, _)) = self.cluster.take() {
            self.patch(size_at, &size8(self.bytes - start))?;
        }
        Ok(())
    }

    fn patch(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
        self.out.seek(SeekFrom::Start(at))?;
        self.out.write_all(bytes)?;
        self.out.seek(SeekFrom::End(0))?;
        Ok(())
    }

    /// The cues, the duration and the sizes: returns the seconds and bytes written.
    fn finish(mut self) -> Result<(f64, u64)> {
        self.close_cluster()?;
        let cues_at = self.bytes - self.segment.1;
        if !self.cues.is_empty() {
            let mut cues = Vec::new();
            nested(&mut cues, id::CUES, |c| for (ms, position) in &self.cues {
                nested(c, id::CUE_POINT, |p| {
                    uint(p, id::CUE_TIME, *ms);
                    nested(p, id::CUE_TRACK_POSITIONS, |t| {
                        uint(t, id::CUE_TRACK, VIDEO.into());
                        uint(t, id::CUE_CLUSTER_POSITION, *position);
                    });
                });
            });
            self.out.write_all(&cues)?;
            self.bytes += cues.len() as u64;
            let mut seek = Vec::new();
            nested(&mut seek, id::SEEK_HEAD, |h| nested(h, id::SEEK, |s| {
                element(s, id::SEEK_ID, &id::CUES.to_be_bytes());
                uint(s, id::SEEK_POSITION, cues_at);
            }));
            let void = (SEEK_ROOM - seek.len() - 2) as u64;
            put_id(&mut seek, id::VOID);
            put_size(&mut seek, void);
            seek.resize(SEEK_ROOM, 0);
            self.patch(self.segment.1, &seek)?;
        }
        let duration = (self.last_ms + self.frame_ms) as f64;
        self.patch(self.duration_at, &duration.to_be_bytes())?;
        self.patch(self.segment.0, &size8(self.bytes - self.segment.1))?;
        self.out.flush()?;
        self.out.get_ref().sync_all()?;
        Ok((duration / 1000.0, self.bytes))
    }
}

fn colour(c: &mut Vec<u8>, color: ColorSpace) {
    // Matrix, transfer, primaries and range as ITU-T H.273 numbers them
    let (matrix, transfer, primaries, range) = match color {
        ColorSpace::Sdr709 | ColorSpace::Sdr70910 => (1, 1, 1, 1),
        ColorSpace::Hdr10 => (9, 16, 9, 1),
        ColorSpace::Sdr601Full => (6, 13, 1, 2),
    };
    uint(c, 0x55B1, matrix);
    uint(c, 0x55B2, color.bit_depth().into());
    uint(c, 0x55B9, range);
    uint(c, 0x55BA, transfer);
    uint(c, 0x55BB, primaries);
}

/// Opus's identification header: stereo, or family 1 in Vorbis order for 5.1 and 7.1.
fn opus_head(layout: Layout) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, layout.channels()]);
    head.extend_from_slice(&0u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    let (streams, coupled, mapping) = layout.opus();
    // `mapping` is in WAVE order: FL FR FC LFE RL RR SL SR. Vorbis order is FL FC FR (SL SR) RL RR LFE.
    let vorbis: &[usize] = match layout {
        Layout::Stereo => { head.push(0); return head; }
        Layout::Surround51 => &[0, 2, 1, 4, 5, 3],
        Layout::Surround71 => &[0, 2, 1, 6, 7, 4, 5, 3],
    };
    head.extend_from_slice(&[1, streams, coupled]);
    head.extend(vorbis.iter().map(|&wave| mapping[wave]));
    head
}

/// The NAL units of an Annex B access unit, without their start codes.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else { i += 1; }
    }
    starts.iter().enumerate().map(|(n, &start)| {
        let mut end = starts.get(n + 1).map_or(data.len(), |&next| next - 3);
        while end > start && data[end - 1] == 0 { end -= 1; }
        &data[start..end]
    }).filter(|nal| !nal.is_empty()).collect()
}

/// An Annex B access unit as Matroska keeps it: each NAL unit after its length in 4 bytes.
fn length_prefixed(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for nal in nal_units(data) {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// The bytes of a NAL unit's payload without emulation prevention.
fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 { zeros = 0; continue; }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

struct Bits<'a> { data: &'a [u8], at: usize }

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = self.data.get(self.at / 8)?;
        let bit = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        Some(bit.into())
    }
    fn bits(&mut self, n: u32) -> Option<u32> { (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?)) }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 { zeros += 1; if zeros > 31 { return None; } }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
}

/// AVCDecoderConfigurationRecord from a keyframe's SPS and PPS.
fn avc_config(key: &[u8]) -> Option<Vec<u8>> {
    let nals = nal_units(key);
    let sps = *nals.iter().find(|n| n[0] & 0x1F == 7)?;
    let pps = *nals.iter().find(|n| n[0] & 0x1F == 8)?;
    if sps.len() < 4 { return None; }
    let mut out = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    if matches!(sps[1], 100 | 110 | 122 | 244) {
        // High profiles also say their chroma format and bit depths, from the SPS.
        let payload = rbsp(&sps[4..]);
        let mut bits = Bits { data: &payload, at: 0 };
        bits.ue()?;
        let chroma = bits.ue()?;
        if chroma == 3 { bits.bit()?; }
        let (luma, chroma_depth) = (bits.ue()?, bits.ue()?);
        out.extend_from_slice(&[0xFC | chroma as u8, 0xF8 | luma as u8, 0xF8 | chroma_depth as u8, 0]);
    }
    Some(out)
}

/// HEVCDecoderConfigurationRecord from a keyframe's VPS, SPS and PPS.
fn hevc_config(key: &[u8], depth: u8) -> Option<Vec<u8>> {
    let nals = nal_units(key);
    let of = |kind: u8| nals.iter().copied().find(|n| n.len() > 2 && (n[0] >> 1) & 0x3F == kind);
    let (vps, sps, pps) = (of(32)?, of(33)?, of(34)?);
    let payload = rbsp(&sps[2..]);
    // After the VPS id, sub-layer count and nesting flag: the general profile, tier and level
    let ptl = payload.get(1..13)?;
    let mut out = vec![1];
    out.extend_from_slice(ptl);
    let depth = depth.saturating_sub(8);
    out.extend_from_slice(&[0xF0, 0x00, 0xFC, 0xFC | 1, 0xF8 | depth, 0xF8 | depth, 0, 0, 0x0F, 3]);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        out.push(0x80 | kind);
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
    }
    Some(out)
}

/// The OBUs of a temporal unit: type, and the whole OBU.
fn obus(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let header = data[at];
        let kind = (header >> 3) & 0x0F;
        let mut body = at + 1 + usize::from(header >> 2 & 1);
        let end = if header >> 1 & 1 == 1 {
            let (mut size, mut shift) = (0usize, 0);
            loop {
                let Some(&b) = data.get(body) else { return out };
                body += 1;
                size |= usize::from(b & 0x7F) << shift;
                shift += 7;
                if b & 0x80 == 0 || shift > 56 { break; }
            }
            body + size
        } else { data.len() };
        if end > data.len() { break; }
        out.push((kind, &data[at..end]));
        at = end;
    }
    out
}

/// A temporal unit as Matroska keeps it: its OBUs without the temporal delimiter.
fn av1_without_delimiters(data: &[u8]) -> Vec<u8> {
    obus(data).into_iter().filter(|(kind, _)| *kind != 2).flat_map(|(_, obu)| obu.iter().copied()).collect()
}

/// AV1CodecConfigurationRecord with the sequence header.
fn av1_config(key: &[u8], depth: u8) -> Option<Vec<u8>> {
    let (_, header) = obus(key).into_iter().find(|(kind, _)| *kind == 1)?;
    // The sequence header's payload follows its 1-byte header and size.
    let mut start = 1;
    while header.get(start)? & 0x80 != 0 { start += 1; }
    let mut bits = Bits { data: &header[start + 1..], at: 0 };
    let profile = bits.bits(3)?;
    bits.bit()?;
    let (level, tier) = if bits.bit()? == 1 { (bits.bits(5)?, 0) } else if bits.bit()? == 1 {
        (31, 0) // timing info follows: leave the level unconstrained
    } else {
        bits.bit()?;
        bits.bits(5)?;
        bits.bits(12)?;
        let level = bits.bits(5)?;
        (level, if level > 7 { bits.bit()? } else { 0 })
    };
    let mut out = vec![0x81, (profile << 5 | level) as u8, (tier << 7 | u32::from(depth > 8) << 6 | 0b1100) as u8, 0];
    out.extend_from_slice(header);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One EBML element: id, where its contents start, and their length (None: unknown).
    fn read(data: &[u8], at: usize) -> (u32, usize, Option<usize>) {
        let len = data[at].leading_zeros() as usize + 1;
        let id = data[at..at + len].iter().fold(0u32, |v, &b| v << 8 | u32::from(b));
        let s = at + len;
        let slen = data[s].leading_zeros() as usize + 1;
        let mut size = u64::from(data[s]) & (0xFF >> slen);
        for &b in &data[s + 1..s + slen] { size = size << 8 | u64::from(b); }
        let unknown = size == (1u64 << (7 * slen)) - 1;
        (id, s + slen, (!unknown).then_some(size as usize))
    }

    fn children(data: &[u8], mut at: usize, end: usize) -> Vec<(u32, usize, usize)> {
        let mut out = Vec::new();
        while at < end {
            let (id, body, size) = read(data, at);
            let size = size.expect("known size");
            out.push((id, body, size));
            at = body + size;
        }
        out
    }

    fn info(codec: Codec, channels: u8) -> StreamInfo {
        StreamInfo { codec, color: ColorSpace::Sdr709, width: 1280, height: 720, fps: 60, media_port: 0, key: [0; 16], token: [0; 16],
            cursor_metadata: false, audio_channels: channels, audio_sample_rate: 48_000 }
    }

    /// High 4:4:4 SPS: profile 244, level 4.0; id 0, chroma 3, separate planes 0, depths 0 and 0
    const SPS: &[u8] = &[0x67, 244, 0, 40, 0b1001_0001, 0b1100_0000];
    const PPS: &[u8] = &[0x68, 0xEE, 0x3C, 0x80];

    fn annex_b(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| [0, 0, 0, 1].iter().chain(n.iter()).copied()).collect()
    }

    #[test]
    fn a_keyframe_s_parameter_sets_set_up_the_track() {
        let key = annex_b(&[&[0x09, 0xF0], SPS, PPS, &[0x65, 0x88, 0x84, 0]]);
        let avc = avc_config(&key).unwrap();
        assert_eq!(&avc[..6], &[1, 244, 0, 40, 0xFF, 0xE1]);
        assert_eq!(&avc[avc.len() - 4..], &[0xFF, 0xF8, 0xF8, 0], "4:4:4 at 8 bits");
        assert_eq!(length_prefixed(&key)[..6], [0, 0, 0, 2, 0x09, 0xF0]);
        assert_eq!(rbsp(&[0, 0, 3, 1, 0, 0, 3]), [0, 0, 1, 0, 0]);
        assert!(avc_config(&annex_b(&[&[0x41, 1, 2]])).is_none(), "a frame without them can't start a file");
        // HEVC: profile, tier and level come from the SPS.
        let vps = [0x40, 0x01, 0x0C];
        let sps = [0x42, 0x01, 0x01, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5D, 0xA0];
        let pps = [0x44, 0x01, 0xC1];
        let hevc = hevc_config(&annex_b(&[&vps, &sps, &pps]), 10).unwrap();
        assert_eq!(&hevc[..14], &[1, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5D, 0xF0]);
        assert_eq!(hevc[17..20], [0xF8 | 2, 0xF8 | 2, 0]);
        assert_eq!(hevc[22], 3, "three arrays");
        // AV1: the temporal delimiter goes; the sequence header's profile and level are read.
        let seq = [0x0A, 0x03, 0b0000_1000, 0b1100_0000, 0];
        let unit = [&[0x12u8, 0][..], &seq, &[0x32, 0x01, 0xAA]].concat();
        assert_eq!(av1_without_delimiters(&unit), [&seq[..], &[0x32, 0x01, 0xAA]].concat());
        assert_eq!(&av1_config(&unit, 10).unwrap()[..4], &[0x81, 0b000_00011, 0b0100_1100, 0]);
    }

    #[test]
    fn surround_sound_is_mapped_in_vorbis_order() {
        assert_eq!(opus_head(Layout::Stereo)[8..], [1, 2, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0]);
        assert_eq!(opus_head(Layout::Surround51)[18..], [1, 4, 2, 0, 4, 1, 2, 3, 5]);
        assert_eq!(opus_head(Layout::Surround71)[18..], [1, 5, 3, 0, 6, 1, 2, 3, 4, 5, 7]);
    }

    #[test]
    fn times_follow_the_host_s_clock_through_its_wrap() {
        let frame = |capture: u32, received: u64| VideoFrame { data: vec![], frame_number: 0, keyframe: true, capture_us: capture, received_us: received, show_us: 0 };
        let mut clock = Clock::new(&frame(u32::MAX - 10_000, 1_000_000));
        assert_eq!(clock.video(&frame(u32::MAX - 10_000, 1_000_000)), 0);
        assert_eq!(clock.video(&frame(6_666, 1_020_000)), 16_667, "across the wrap");
        assert_eq!(clock.video(&frame(6_000, 1_030_000)), 16_668, "never backwards");
        // Sound counts 5 ms packets, a lost one too, until it falls far behind.
        assert_eq!(clock.audio(1_010_000), 10_000);
        assert_eq!(clock.audio(1_011_000), 15_000);
        clock.audio_lost();
        assert_eq!(clock.audio(1_013_000), 25_000);
        assert_eq!(clock.audio(1_500_000), 500_000, "after a silence, from when it came");
    }

    #[test]
    fn a_recording_is_a_matroska_file_with_cues() {
        let dir = std::env::temp_dir().join(format!("streetlight-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Streetlight test.mkv");
        let _ = std::fs::remove_file(&path);
        let mut recording = Recording::start(path.clone()).unwrap();
        assert!(Recording::start(dir.clone()).is_err(), "a folder that's there already isn't a file to write");
        let info = info(Codec::H264444, 6);
        let key = annex_b(&[SPS, PPS, &[0x65, 0x88, 0x84, 0]]);
        let delta = annex_b(&[&[0x41, 0x9A, 0x02]]);
        let context = VideoContext::default();
        let frame = |n: u32, data: &Vec<u8>, keyframe| VideoFrame {
            data: data.clone(), frame_number: n, keyframe, capture_us: 5_000_000 + n * 16_667, received_us: 9_000_000 + u64::from(n) * 16_667, show_us: 0 };
        recording.video(&info, &frame(0, &delta, false), &context);
        recording.audio(&[0xFC, 1], 9_000_500);
        for n in 1..=120 {
            recording.video(&info, &frame(n, if n % 60 == 1 { &key } else { &delta }, n % 60 == 1), &context);
            recording.audio(&[0xFC, n as u8], 9_000_000 + u64::from(n) * 16_667 + 1_000);
        }
        // A lost frame: nothing more until the next keyframe.
        recording.video(&info, &frame(122, &delta, false), &VideoContext { frames_lost: 1, ..context });
        recording.video(&info, &frame(123, &delta, false), &context);
        let status = recording.finish();
        assert_eq!(status.files, std::slice::from_ref(&path));
        assert_eq!(status.error, None);
        assert!((1.9..2.1).contains(&status.seconds), "{status:?}");
        let data = std::fs::read(&path).unwrap();
        assert_eq!(status.bytes, data.len() as u64);
        let (ebml, body, size) = read(&data, 0);
        assert_eq!(ebml, id::EBML);
        let (segment, start, size) = read(&data, body + size.unwrap());
        assert_eq!((segment, size), (id::SEGMENT, Some(data.len() - start)));
        let top = children(&data, start, data.len());
        let ids: Vec<u32> = top.iter().map(|e| e.0).collect();
        assert_eq!(ids[..4], [id::SEEK_HEAD, id::VOID, id::INFO, id::TRACKS]);
        assert_eq!(ids.iter().filter(|&&i| i == id::CLUSTER).count(), 2, "a cluster for each keyframe");
        assert_eq!(*ids.last().unwrap(), id::CUES);
        // The seek head points at the cues, and each cue at its cluster.
        let cues_at = top.iter().find(|e| e.0 == id::CUES).map(|e| e.1).unwrap();
        let seek = &data[top[0].1..top[0].1 + top[0].2];
        let position = &seek[seek.len() - 2..];
        assert_eq!(start + usize::from(u16::from_be_bytes([position[0], position[1]])), cues_at - 5);
        let clusters: Vec<_> = top.iter().filter(|e| e.0 == id::CLUSTER).collect();
        let blocks = |c: &(u32, usize, usize)| children(&data, c.1, c.1 + c.2).into_iter().filter(|e| e.0 == id::SIMPLE_BLOCK)
            .map(|e| data[e.1]).collect::<Vec<_>>();
        let first = blocks(clusters[0]);
        assert_eq!(first.iter().filter(|&&t| t == 0x81).count(), 60);
        assert_eq!(first.iter().filter(|&&t| t == 0x82).count(), 60, "the sound from the first keyframe");
        assert_eq!(blocks(clusters[1]).iter().filter(|&&t| t == 0x81).count(), 60, "none after the loss");
        let tracks = children(&data, top[3].1, top[3].1 + top[3].2);
        assert_eq!(tracks.len(), 2);
        let video = children(&data, tracks[0].1, tracks[0].1 + tracks[0].2);
        let codec = video.iter().find(|e| e.0 == 0x86).unwrap();
        assert_eq!(&data[codec.1..codec.1 + codec.2], b"V_MPEG4/ISO/AVC");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_size_starts_the_next_file() {
        let dir = std::env::temp_dir().join(format!("streetlight-record-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Desk.mkv");
        let _ = std::fs::remove_file(&path);
        let mut recording = Recording::start(path.clone()).unwrap();
        let key = annex_b(&[SPS, PPS, &[0x65, 0x88]]);
        let frame = |n: u32| VideoFrame { data: key.clone(), frame_number: n, keyframe: true, capture_us: 1 + n * 16_667, received_us: u64::from(n) * 16_667, show_us: 0 };
        let context = VideoContext::default();
        let (small, large) = (info(Codec::H264, 2), StreamInfo { width: 1920, height: 1080, ..info(Codec::H264, 2) });
        recording.video(&small, &frame(1), &context);
        recording.configure(&small);
        recording.video(&small, &frame(2), &context);
        recording.configure(&large);
        recording.video(&large, &frame(3), &context);
        let status = recording.finish();
        assert_eq!(status.files, [path.clone(), dir.join("Desk (2).mkv")], "the same size goes on in the same file");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
