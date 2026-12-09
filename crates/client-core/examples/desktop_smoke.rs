//! View-only protocol/audio diagnostic. Use a scratch config and an explicitly enabled test host.
use std::{fs::File, io::Write, path::PathBuf, sync::{Arc, atomic::{AtomicU64, Ordering}}, time::Duration};

use anyhow::{Context, Result, ensure};
use streetlight_client_core::{Client, ClientCaps, Codec, ColorSpace, ConnectOptions, DisplayRequest, MediaSink, StreamInfo, StreamRequest, VideoFrame};

struct Sink {
    file: File,
    audio: opus::Decoder,
    count: Arc<AtomicU64>,
    failures: Arc<AtomicU64>,
    squares: Arc<AtomicU64>,
}

impl MediaSink for Sink {
    fn configure(&mut self, info: &StreamInfo) -> Result<()> {
        ensure!((info.audio_channels, info.audio_sample_rate) == (2, 48000), "host did not offer stereo audio");
        println!("stream {}x{}@{} {:?} {:?}", info.width, info.height, info.fps, info.codec, info.color);
        Ok(())
    }
    fn video(&mut self, frame: VideoFrame) { if self.file.write_all(&frame.data).is_err() { self.failures.fetch_add(1, Ordering::Relaxed); } }
    fn audio(&mut self, packet: &[u8]) {
        let mut pcm = [0f32; 480];
        if matches!(self.audio.decode_float(packet, &mut pcm, false), Ok(240)) {
            self.count.fetch_add(1, Ordering::Relaxed);
            let power: f32 = pcm.iter().map(|f| f * f).sum();
            self.squares.fetch_add((power * 1e6) as u64, Ordering::Relaxed);
        } else { self.failures.fetch_add(1, Ordering::Relaxed); }
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let host = args.next().context("usage: desktop_smoke ADDRESS SCRATCH_DIR VIDEO_DUMP [h264|hevc]")?;
    let directory = PathBuf::from(args.next().context("scratch directory required")?);
    let file = File::create(args.next().context("video dump path required")?)?;
    let codec = match args.next().as_deref() { None | Some("h264") => Codec::H264, Some("hevc") => Codec::Hevc, _ => anyhow::bail!("unknown codec") };
    let (client, welcome) = Client::connect(ConnectOptions { host, client_name: "Linux desktop smoke".into(), data_dir: directory,
        caps: ClientCaps { codecs: vec![Codec::H264, Codec::Hevc], hdr: false, max_width: 1920, max_height: 1080, max_fps: 60,
            cursor_metadata: false, audio_channels: 2 } })?;
    println!("paired_before_connect={}", welcome.paired);
    if !welcome.paired {
        let pin = std::env::var("STREETLIGHT_TEST_PIN").unwrap_or_else(|_| streetlight_client_core::random_pin());
        println!("Approve PIN {pin} on the selected test host.");
        std::io::stdout().flush()?;
        ensure!(client.pair(&pin)?, "pairing rejected");
    }
    let request = StreamRequest { display: DisplayRequest { width: 1920, height: 1080, fps: 60, scale: 1.0, virtual_display: false },
        codec, color: ColorSpace::Sdr709, bitrate_kbps: 8000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200, app: None };
    let count = Arc::new(AtomicU64::new(0));
    let failures = Arc::new(AtomicU64::new(0));
    let squares = Arc::new(AtomicU64::new(0));
    client.start(request, Sink { file, audio: opus::Decoder::new(48000, opus::Channels::Stereo)?, count: count.clone(),
        failures: failures.clone(), squares: squares.clone() })?;
    std::thread::sleep(Duration::from_millis(1500));
    client.request_idr();
    std::thread::sleep(Duration::from_secs(3));
    let stopped = client.stopped_reason();
    client.stop();
    let stats = client.stats();
    let decoded = count.load(Ordering::Relaxed);
    let errors = failures.load(Ordering::Relaxed);
    let power = squares.load(Ordering::Relaxed) as f64 / 1e6 / (decoded.max(1) * 480) as f64;
    println!("video={} keyframes={} idr_requests={} recovered={} lost={} opus_decoded={decoded} errors={errors} rms={:.6}",
        stats.video_frames_delivered, stats.keyframes, stats.idr_requests, stats.frames_recovered, stats.frames_lost, power.sqrt());
    ensure!(stopped.is_none(), "host stopped: {stopped:?}");
    ensure!(decoded > 0 && errors == 0 && stats.video_frames_delivered > 0 && stats.keyframes >= 2 && stats.idr_requests > 0,
        "did not receive recoverable video and decodable stereo Opus");
    Ok(())
}
