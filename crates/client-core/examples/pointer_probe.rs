//! A viewer that checks the pointer a host draws over a gamescope stream (GAME-7, gamescope G5):
//! where it puts the mouse is where the host says to draw the pointer, the pointer goes after
//! 3 s without the mouse, and neither counts as a game taking the mouse.
//!   pointer_probe ADDRESS SCRATCH_DIR APP_ID
//! Pairs on first use: it prints `Pairing PIN: NNNN` and waits for the host to accept it.
use std::{io::Write, path::PathBuf, thread::sleep, time::{Duration, Instant}};

use anyhow::{Context, Result, bail, ensure};
use streetlight_client_core::{Client, ClientCaps, Codec, ColorSpace, ConnectOptions, DisplayRequest, InputEvent, MediaSink, StreamRequest, VideoFrame};

struct Discard;
impl MediaSink for Discard {
    fn video(&mut self, _: VideoFrame) {}
    fn audio(&mut self, _: &[u8]) {}
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let host = args.next().context("usage: pointer_probe ADDRESS SCRATCH_DIR APP_ID")?;
    let directory = PathBuf::from(args.next().context("scratch directory required")?);
    let app = args.next().context("app ID required")?;
    let (client, welcome) = Client::connect(ConnectOptions { host, client_name: "Pointer probe".into(), data_dir: directory,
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
    let request = StreamRequest { display: DisplayRequest { width: 1280, height: 720, fps: 60, scale: 1.0, virtual_display: false },
        codec: Codec::Hevc, color: ColorSpace::Sdr709, bitrate_kbps: 8000, fec_percent: 20, pace_mbps: 0, max_shard_bytes: 1200,
        app: Some(app) };
    let info = client.start(request, Discard)?;
    println!("stream {}x{}", info.width, info.height);
    ensure!(client.arm_viewer_input(), "the host gave no control");
    let wait_for = |what: &str, timeout: Duration, ok: &dyn Fn() -> bool| -> Result<()> {
        let start = Instant::now();
        while !ok() {
            if start.elapsed() > timeout {
                let p = client.cursor().position;
                bail!("{what}: the pointer is at {}, {} of {}x{}, visible {}", p.x, p.y, p.source_width, p.source_height, p.visible);
            }
            sleep(Duration::from_millis(20));
        }
        println!("ok   {what}");
        Ok(())
    };
    // gamescope takes a moment to make its libei seat after the stream starts.
    let deadline = Instant::now() + Duration::from_secs(10);
    let near = |x: i32, y: i32| {
        let p = client.cursor().position;
        p.visible && p.source_width > 0 && (p.x - x).abs() <= 2 && (p.y - y).abs() <= 2
    };
    loop {
        client.send_input(InputEvent::MouseAbs { x: 16384, y: 49151 });
        sleep(Duration::from_millis(100));
        let p = client.cursor().position;
        if p.visible && p.source_width > 0 { break; }
        ensure!(Instant::now() < deadline, "the host never drew a pointer for the mouse");
    }
    let p = client.cursor().position;
    let (x, y) = (p.source_width as i32 / 4, p.source_height as i32 * 3 / 4);
    wait_for("the pointer is drawn where the viewer put the mouse", Duration::from_secs(1), &|| near(x, y))?;
    let cursor = client.cursor();
    ensure!(cursor.bitmap.as_ref().is_some_and(|b| b.valid() && b.id == cursor.position.shape_id), "no pointer image to draw");
    println!("ok   with an image to draw");
    client.send_input(InputEvent::MouseAbs { x: 49151, y: 16384 });
    let (x, y) = (p.source_width as i32 * 3 / 4, p.source_height as i32 / 4);
    wait_for("it follows the mouse", Duration::from_secs(1), &|| near(x, y))?;
    ensure!(!client.pointer_captured(), "a drawn pointer is not a captured one");
    let moved = Instant::now();
    wait_for("it goes when the mouse rests", Duration::from_secs(5), &|| !client.cursor().position.visible)?;
    let rested = moved.elapsed();
    ensure!(rested >= Duration::from_millis(2900), "it went after {rested:?}, before 3 s");
    println!("ok   after {:.1} s", rested.as_secs_f32());
    sleep(Duration::from_millis(200));
    ensure!(!client.pointer_captured(), "a resting mouse is not a game taking it");
    println!("ok   which is not a game taking the mouse");
    client.send_input(InputEvent::MouseButton { button: streetlight_client_core::MouseButton::Left, down: true });
    client.send_input(InputEvent::MouseButton { button: streetlight_client_core::MouseButton::Left, down: false });
    wait_for("a click shows it again", Duration::from_secs(1), &|| near(x, y))?;
    client.send_input(InputEvent::MouseMove { dx: 10, dy: 0 });
    wait_for("relative motion hides it, as only the game knows where that leads", Duration::from_secs(1),
        &|| !client.cursor().position.visible)?;
    client.stop();
    println!("PASS");
    Ok(())
}
