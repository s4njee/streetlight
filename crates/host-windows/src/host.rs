//! The command line, the settings, and pairing.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use streetlight_host_core::control::Approval;
use streetlight_host_core::desktop::{Config, Service};
use streetlight_host_core::storage::write_private;
use streetlight_proto::control::{Codec, Permissions};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use crate::{capture, encode, gamepad, platform, steam};

const USAGE: &str = "usage:
  streetlight-host-windows [serve]                share this PC (UDP 47800 and 47801)
  streetlight-host-windows pair <PIN> [--control] approve the device that shows this PIN; --control lets it use the
                                                  keyboard, mouse and controllers, and start games
  streetlight-host-windows check                  what this PC can share, and what is missing
  streetlight-host-windows capture-test [secs] [out.hevc] [WxH] [fps]
                                                  encode the main monitor to a file, and time it";

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings { host_name: String, max_bitrate_kbps: u32, adaptive_bitrate: bool }

impl Default for Settings {
    fn default() -> Self {
        Self { host_name: std::env::var("COMPUTERNAME").map(|n| n.to_lowercase()).unwrap_or_else(|_| "windows".into()),
            max_bitrate_kbps: 300_000, adaptive_bitrate: true }
    }
}

/// `%APPDATA%\Streetlight`, which only this user and administrators can read, or `SL_DATA_DIR` for tests.
fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("SL_DATA_DIR") { return Ok(dir.into()); }
    Ok(PathBuf::from(std::env::var_os("APPDATA").context("%APPDATA% is not set")?).join("Streetlight"))
}

fn settings(dir: &Path) -> Result<Settings> {
    let path = dir.join("settings.json");
    match std::fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data).with_context(|| format!("{} has a mistake in it", path.display())),
        Err(_) => {
            let settings = Settings::default();
            write_private(&path, &serde_json::to_vec_pretty(&settings)?)?;
            Ok(settings)
        }
    }
}

pub fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
    // Real pixels everywhere, whatever each monitor's scale is.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] | ["serve"] => serve(),
        ["pair", pin] => pair(pin, false),
        ["pair", pin, "--control"] => pair(pin, true),
        ["check"] => check(),
        ["capture-test", ref rest @ ..] => capture_test(rest),
        _ => bail!("{USAGE}"),
    }
}

fn serve() -> Result<()> {
    let dir = data_dir()?;
    let settings = settings(&dir)?;
    ensure!(platform::unlocked(), "start the host from the signed-in desktop, not while the PC is locked or from a service");
    let monitor = capture::monitor(None)?;
    let encoders = encode::probe(&monitor.gpu()?);
    ensure!(!encoders.is_empty(), "{} has no video encoder this host can use", monitor.gpu_name);
    let desktop = Arc::new(platform::Desktop::new());
    let mut config = Config::new(&settings.host_name, &dir, monitor.info.width, monitor.info.height);
    config.codecs = encoders.iter().map(|&(codec, _)| codec).collect();
    config.max_width = platform::MAX_WIDTH;
    config.max_height = platform::MAX_HEIGHT;
    config.max_fps = 240;
    config.max_bitrate_kbps = settings.max_bitrate_kbps;
    config.adaptive_bitrate = settings.adaptive_bitrate;
    config.live_video_quality = true;
    // As the Linux host: control is given with the PIN; without it a device sees and hears.
    config.new_device_permissions = Permissions::basic(true, false, true);
    config.new_device_controllers_and_apps = true;
    config.mdns_txt.insert("v".into(), env!("CARGO_PKG_VERSION").into());
    let service = Arc::new(Service::open(config, desktop.clone())?);
    desktop.attach(&service);
    let _ = std::fs::remove_file(dir.join(REQUEST));
    let names: Vec<_> = encoders.iter().map(|&(_, name)| name).collect();
    println!("Sharing {} ({}, {}). Ctrl+C stops it.", settings.host_name, monitor.gpu_name, names.join(", "));
    let mut announced = None;
    let mut reported = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let pending = service.status().pending;
        if let Some(prompt) = &pending && announced != Some(prompt.owner) {
            announced = Some(prompt.owner);
            println!("{:?} wants to connect. To allow it: streetlight-host-windows pair <the PIN it shows> --control", prompt.client_name);
        }
        answer(&dir, &service, pending.map(|p| p.owner));
        if reported.elapsed() >= Duration::from_secs(10) {
            reported = Instant::now();
            let status = service.status();
            if let (Some(format), Some(feedback)) = (&status.format, &status.feedback) {
                tracing::info!("{:?} {}x{} at {}, {} kbit/s, viewer: {feedback:?}, {:?}", format.codec, format.width, format.height, format.fps, status.bitrate_kbps.unwrap_or(0), crate::input::counts());
            }
        }
    }
}

/// `pair` reaches the running host through two files in the data folder, which other users can't open.
const REQUEST: &str = "pair-request.json";
const ANSWER: &str = "pair-answer";

#[derive(Serialize, Deserialize)]
struct Request { pin: String, control: bool }

fn answer(dir: &Path, service: &Service, owner: Option<u64>) {
    let path = dir.join(REQUEST);
    let Ok(data) = std::fs::read(&path) else { return };
    let _ = std::fs::remove_file(&path);
    let Ok(request) = serde_json::from_slice::<Request>(&data) else { return };
    let done = owner.is_some_and(|owner| service.approve(owner, Approval { pin: request.pin, remember: true, guest_chat: false,
        control: Some(request.control), keep_secs: None }));
    let _ = write_private(&dir.join(ANSWER), if done { b"yes" } else { b"no" });
}

fn pair(pin: &str, control: bool) -> Result<()> {
    let dir = data_dir()?;
    let file = dir.join(ANSWER);
    let _ = std::fs::remove_file(&file);
    write_private(&dir.join(REQUEST), &serde_json::to_vec(&Request { pin: pin.into(), control })?)?;
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if let Ok(data) = std::fs::read(&file) {
            let _ = std::fs::remove_file(&file);
            ensure!(data == b"yes", "no device is waiting for a PIN");
            println!("PIN passed on. The device connects if it is the one it shows.");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(dir.join(REQUEST));
    bail!("the host isn't running")
}

fn check() -> Result<()> {
    for monitor in capture::monitors()? {
        println!("monitor      {} {}x{} on {}", monitor.info.name, monitor.info.width, monitor.info.height, monitor.gpu_name);
        for (codec, name) in encode::probe(&monitor.gpu()?) { println!("  encodes    {codec:?} with {name}"); }
    }
    println!("controllers  {}", if gamepad::Gamepads::connect().is_ok() { "ready" } else { "missing: install ViGEmBus (winget install ViGEm.ViGEmBus)" });
    for app in steam::apps() { println!("app          {}", app.name); }
    Ok(())
}

fn capture_test(args: &[&str]) -> Result<()> {
    let secs: u64 = args.first().map_or(Ok(5), |s| s.parse())?;
    let out = args.get(1).copied().unwrap_or("capture.hevc");
    let mut capture = capture::Capture::open(None)?;
    let from = (capture.info.width, capture.info.height);
    let to = args.get(2).and_then(|s| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or(from);
    let fps: u32 = args.get(3).map_or(Ok(60), |s| s.parse())?;
    let converter = capture::Converter::new(&capture.gpu, from, to, fps)?;
    let mut encoder = encode::Encoder::open(&capture.gpu, &encode::Format { codec: Codec::Hevc, width: to.0, height: to.1, fps, kbps: 40_000 })?;
    let mut file = std::fs::File::create(out)?;
    let period = Duration::from_secs_f64(1.0 / f64::from(fps));
    let (start, mut frames, mut changes, mut late, mut bytes) = (Instant::now(), 0u32, 0u32, 0u32, 0);
    let mut times = Vec::new();
    while !capture.has_picture {
        capture.next(100)?;
        ensure!(start.elapsed() < Duration::from_secs(5), "the monitor gave no picture");
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        changes += u32::from(capture.next(0)?);
        // Every frame is encoded, changed or not, to time the encoder.
        let begun = Instant::now();
        let mut came = false;
        encoder.encode(frames == 0, streetlight_proto::now_us() as u32, period, |t, s| converter.convert(&capture.picture, t, s), |packet| {
            came = true;
            bytes += packet.data.len();
            let _ = file.write_all(&packet.data);
        })?;
        times.push(begun.elapsed());
        late += u32::from(!came || begun.elapsed() > period);
        frames += 1;
        std::thread::sleep((start + period * frames).saturating_duration_since(Instant::now()));
    }
    times.sort_unstable();
    let ms = |part: f64| times[((times.len() - 1) as f64 * part) as usize].as_secs_f64() * 1000.0;
    println!("{} {}x{} to {}x{} at {fps}: {frames} frames, {changes} new pictures, {late} late, {} kbit/s", encoder.name, from.0, from.1, to.0, to.1, bytes as u64 * 8 / 1000 / secs.max(1));
    println!("convert and encode: median {:.1} ms, 95% {:.1} ms, longest {:.1} ms", ms(0.5), ms(0.95), ms(1.0));
    Ok(())
}
