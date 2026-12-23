//! A viewer of a PC that may be locked (DESK-13), for scripts/lock-desk.sh:
//!   lock_probe ADDRESS SCRATCH_DIR STEP...
//! Steps: `type=TEXT` (`\n` stands for Enter), `key=CODE`, `wait=SECONDS`. After each it prints how
//! many frames came and what the viewer is told of the lock. Pairs on first use, as text_probe does.
use std::{io::Write, path::PathBuf, sync::{Arc, atomic::{AtomicU64, Ordering}}, thread::sleep, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use streetlight_client_core::{Client, ClientCaps, Codec, ColorSpace, ConnectOptions, DisplayRequest, InputEvent, MediaSink, StreamRequest, VideoFrame};

struct Count(Arc<AtomicU64>);
impl MediaSink for Count {
    fn video(&mut self, _: VideoFrame) { self.0.fetch_add(1, Ordering::Relaxed); }
    fn audio(&mut self, _: &[u8]) {}
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let host = args.next().context("usage: lock_probe ADDRESS SCRATCH_DIR STEP...")?;
    let data_dir = PathBuf::from(args.next().context("scratch directory required")?);
    let (client, welcome) = Client::connect(ConnectOptions { host, client_name: "Lock probe".into(), data_dir,
        caps: ClientCaps { codecs: vec![Codec::H264, Codec::Hevc], hdr: false, max_width: 1280, max_height: 720, max_fps: 60,
            cursor_metadata: true, audio_channels: 0 } })?;
    if !welcome.paired {
        let pin = streetlight_client_core::random_pin();
        println!("Pairing PIN: {pin}");
        std::io::stdout().flush()?;
        ensure!(client.pair(&pin)?, "pairing rejected");
        return Ok(());
    }
    let frames = Arc::new(AtomicU64::new(0));
    client.start(StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 60, scale: 1.0, virtual_display: false },
        codec: Codec::Hevc, color: ColorSpace::Sdr709, bitrate_kbps: 8000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200,
        app: None }, Count(frames.clone()))?;
    ensure!(client.arm_viewer_input(), "the host gave no control");
    println!("STREAMING");
    for step in args {
        frames.store(0, Ordering::Relaxed);
        match step.split_once('=').context("a step is NAME=VALUE")? {
            ("type", text) => { client.send_input(InputEvent::Text(text.replace("\\n", "\n"))); sleep(Duration::from_millis(300)); }
            ("key", code) => for down in [true, false] { client.send_input(InputEvent::Key { code: code.parse()?, down }); },
            ("wait", seconds) => sleep(Duration::from_secs_f32(seconds.parse()?)),
            (other, _) => bail!("no step {other:?}"),
        }
        // Never the text: it stands for a password.
        println!("{}: {} frames; {}", step.split('=').next().unwrap(), frames.load(Ordering::Relaxed),
            client.pc_lock().message().unwrap_or("The PC is open."));
        std::io::stdout().flush()?;
    }
    client.stop();
    Ok(())
}
