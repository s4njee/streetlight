//! A viewer that types text into whatever has the focus on the host (DESK-11):
//!   text_probe ADDRESS SCRATCH_DIR [--no-picture] TEXT...
//! Each TEXT replaces the one before, as a keyboard's corrections do; one that ends in Enter is
//! kept. --no-picture types without a stream, as a phone's trackpad screen does (DESK-14). `\n` stands for Enter. Pairs on first use: it prints `Pairing PIN: NNNN` and waits for the host.
use std::{io::Write, path::PathBuf, thread::sleep, time::Duration};

use anyhow::{Context, Result, ensure};
use streetlight_client_core::{Client, ClientCaps, Codec, ColorSpace, ConnectOptions, DisplayRequest, MediaSink, StreamRequest, VideoFrame};

struct Discard;
impl MediaSink for Discard {
    fn video(&mut self, _: VideoFrame) {}
    fn audio(&mut self, _: &[u8]) {}
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let host = args.next().context("usage: text_probe ADDRESS SCRATCH_DIR TEXT...")?;
    let directory = PathBuf::from(args.next().context("scratch directory required")?);
    let (client, welcome) = Client::connect(ConnectOptions { host, client_name: "Text probe".into(), data_dir: directory,
        caps: ClientCaps { codecs: vec![Codec::H264, Codec::Hevc], hdr: false, max_width: 1280, max_height: 720, max_fps: 60,
            cursor_metadata: true, audio_channels: 0 } })?;
    if !welcome.paired {
        let pin = streetlight_client_core::random_pin();
        println!("Pairing PIN: {pin}");
        std::io::stdout().flush()?;
        ensure!(client.pair(&pin)?, "pairing rejected");
        println!("PAIRED");
        return Ok(());
    }
    ensure!(client.supports_text(), "the host types no text");
    if args.next_if(|arg| arg == "--no-picture").is_some() { client.start_input_only()?; } else {
    client.start(StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 60, scale: 1.0, virtual_display: false },
        codec: Codec::Hevc, color: ColorSpace::Sdr709, bitrate_kbps: 8000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200,
        app: None }, Discard)?;
    }
    ensure!(client.arm_viewer_input(), "the host gave no control");
    let mut old = String::new();
    for text in args.map(|text| text.replace("\\n", "\n")) {
        client.retype(&old, &text);
        old = if text.ends_with('\n') { String::new() } else { text };
        sleep(Duration::from_millis(300));
    }
    client.stop();
    println!("TYPED");
    Ok(())
}
