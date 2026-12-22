//! Captures the host's desktop sound in a layout for `scripts/surround-sink.sh` (GAME-9), with
//! the temporary surround sink allowed, and prints each channel's loudest sample.
//!
//! `surround_probe <channels> <seconds> [private|recover]`: prints `READY` once capturing, `PEAKS a b c ...` after
//! `seconds`, and `STOPPED` once the capture, and any sink it made, are gone.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use streetlight_host::audio::AudioCapture;
use streetlight_proto::audio::Layout;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let channels: u8 = args.next().context("channels")?.parse()?;
    let seconds: f64 = args.next().context("seconds")?.parse()?;
    // `private`: nothing plays at the PC (DESK-9). `recover`: as the host does when it starts.
    let mode = args.next().unwrap_or_default();
    let private = mode == "private";
    if mode == "recover" { AudioCapture::recover_default(); }
    let layout = Layout::from_channels(channels).context("2, 6 or 8 channels")?;
    let count = usize::from(channels);
    let peaks = Arc::new(Mutex::new(vec![0f32; count]));
    let seen = peaks.clone();
    let capture = AudioCapture::start_pcm_surround(layout, true, private, move |samples, _| {
        let mut peaks = seen.lock().unwrap();
        for frame in samples.chunks_exact(count) {
            for (peak, sample) in peaks.iter_mut().zip(frame) {
                *peak = peak.max(sample.abs());
            }
        }
    })?;
    println!("READY");
    std::io::stdout().flush()?;
    std::thread::sleep(Duration::from_secs_f64(seconds));
    let peaks = peaks.lock().unwrap().clone();
    println!("PEAKS {}", peaks.iter().map(|p| format!("{p:.3}")).collect::<Vec<_>>().join(" "));
    drop(capture);
    println!("STOPPED");
    Ok(())
}
