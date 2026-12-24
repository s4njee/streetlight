//! streetlight-client for Linux / Raspberry Pi 5.
//!
//!   streetlight-client                 webview UI (host list, pairing, apps, settings)
//!   streetlight-client <host>          connect and stream straight away (fullscreen)
//!   streetlight-client <host> --dump f stream to a file without decoding (diagnostics)

mod audio;
#[cfg(feature = "webview")]
mod bridge;
#[cfg(feature = "webview")]
mod menu_pad;
mod clip;
#[cfg(feature = "webview")]
mod files;
mod decode;
mod drm;
mod dualsense;
mod session;
mod selftest;
mod settings;
mod shortcuts;
mod microphone;
mod monitors;
mod view;
mod pointer_lock;

use std::cell::RefCell;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use streetlight_client_core::{self as core, ClientCaps, Codec, ConnectOptions, MediaSink, VideoFrame};

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| ".".into())
        .join("streetlight-client")
}

pub fn hostname() -> String {
    if let Ok(name) = std::env::var("SL_CLIENT_NAME") { return name; }
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| "linux-client".into())
}

pub fn caps() -> ClientCaps {
    ClientCaps { codecs: if drm::has_request_decoder() { vec![Codec::Hevc] } else { decode::supported_codecs() }, hdr: decode::supports_hdr(), max_width: 7680, max_height: 4320, max_fps: 240, cursor_metadata: std::env::var("SL_CLIENT_CURSOR").map(|v|v=="1").unwrap_or_else(|_|!drm::has_request_decoder()), audio_channels: audio::speakers() }
}

pub static INPUT_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[derive(Default)]
struct Args {
    host: Option<String>,
    app: Option<String>,
    dump: Option<String>,
    display: Option<String>,
    list_displays: bool,
    seconds: u64,
    report_json: bool,
    decode_only: bool,
    no_audio: bool,
    latency: bool,
    timed: bool,
    windowed: bool,
    actual_pixels: bool,
    selftest: bool,
    clicks: bool,
    no_input: bool,
    /// For checks: asks the host for each size at its second of the stream
    resize: Vec<((u32, u32), u64)>,
    /// Ask the viewer in control to let this one watch (DESK-6)
    watch: bool,
    /// For unattended checks: let every viewer who asks watch, or take control
    allow_asks: bool,
    /// Turn this computer's microphone on for the host (GAME-10)
    microphone: bool,
    /// For checks: ask for control at this second of the stream
    ask_control_at: Option<u64>,
    /// Ask to play with this computer's controllers after this many seconds (GAME-13)
    ask_play_at: Option<u64>,
    /// A host monitor for each of this computer's, each in a window of its own (DESK-7)
    monitors: bool,
    /// For checks without a window: these monitors, and each one's colour as decoded
    layout: Option<core::DisplayLayout>,
    /// Save the stream into this file from its start (DESK-15)
    record: Option<std::path::PathBuf>,
    overrides: settings::Overrides,
}

fn parse() -> Args {
    let mut a = Args { seconds: 10, ..Default::default() };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--app" => {
                a.app = Some(it.next().filter(|id| !id.is_empty() && !id.starts_with('-')).unwrap_or_else(|| {
                    eprintln!("--app requires a Streetlight app ID");
                    std::process::exit(2)
                }));
            }
            "--hdr" => a.overrides.hdr=Some(true),
            "--codec" => a.overrides.codec = Some(match it.next().as_deref() {
                Some("auto") => Codec::Auto, Some("hevc") => Codec::Hevc, Some("av1") => Codec::Av1, Some("h264") => Codec::H264,
                // Sharp text: H.264 4:4:4, decoded on the CPU (DESK-5)
                Some("sharp") => Codec::H264444,
                _ => { eprintln!("--codec expects auto, hevc, av1, h264 or sharp"); std::process::exit(2); }
            }),
            "--dump" => a.dump = it.next(),
            "--seconds" => { a.seconds = it.next().and_then(|s| s.parse().ok()).unwrap_or(10); a.timed = true; },
            "--decode-only" => a.decode_only = true,
            "--no-audio" => a.no_audio = true,
            "--latency" => a.latency = true,
            "--resize" => a.resize.extend(it.next().and_then(|s| {
                let (size, at) = s.split_once('@')?;
                let (w, h) = size.split_once('x')?;
                Some(((w.parse().ok()?, h.parse().ok()?), at.parse().ok()?))
            })),
            "--size" => a.overrides.size = it.next().and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))),
            "--fps" => a.overrides.fps = it.next().and_then(|s| s.parse().ok()),
            "--bitrate" => a.overrides.bitrate_kbps = it.next().and_then(|s| s.parse().ok()),
            "--report" => {
                if it.next().as_deref() != Some("json") { eprintln!("--report requires json"); std::process::exit(2); }
                a.report_json = true;
            },
            "--windowed" => a.windowed = true,
            "--actual-pixels" => a.actual_pixels = true,
            "--display" => {
                a.display = Some(it.next().filter(|v| !v.starts_with("--")).unwrap_or_else(|| {
                    eprintln!("--display requires an output ID or all"); std::process::exit(2)
                }));
                a.overrides.virtual_display = Some(false);
            },
            "--list-displays" => a.list_displays = true,
            "--mirror" => a.overrides.virtual_display = Some(false),
            "--selftest" => a.selftest = true,
            "--clicks" => a.clicks = true,
            "--no-input" => a.no_input = true,
            "--watch" => a.watch = true,
            "--allow-asks" => a.allow_asks = true,
            "--microphone" => a.microphone = true,
            "--ask-to-play-at" => a.ask_play_at = it.next().and_then(|s| s.parse().ok()),
            "--ask-control-at" => a.ask_control_at = it.next().and_then(|s| s.parse().ok()),
            "--monitors" => a.monitors = true,
            // The host's own monitors go dark (DESK-8); `block` takes its keyboard and mouse too
            "--privacy" => a.overrides.privacy = Some(match it.next().as_deref() {
                Some("off") => settings::Privacy::Off, Some("blank") => settings::Privacy::Blank, Some("block") => settings::Privacy::Block,
                _ => { eprintln!("--privacy expects blank, block or off"); std::process::exit(2) }
            }),
            "--pacing" => a.overrides.pacing = Some(match it.next().as_deref() {
                Some("latency") => core::Pacing::Latency, Some("smooth") => core::Pacing::Smooth,
                _ => { eprintln!("--pacing expects latency or smooth"); std::process::exit(2) }
            }),
            "--record" => a.record = it.next().map(std::path::PathBuf::from),
            "--layout" => a.layout = Some(it.next().as_deref().and_then(parse_layout).unwrap_or_else(|| {
                eprintln!("--layout expects WxH+X+Y[@scale],… in this computer's desktop coordinates"); std::process::exit(2)
            })),
            "-h" | "--help" => {
                println!("usage: streetlight-client [host] [--app ID] [--mirror | --display ID|all] [--list-displays] [--size WxH] [--codec auto|hevc|av1|h264|sharp] [--hdr] [--fps N] [--bitrate kbps] [--dump file | --decode-only] [--seconds N] [--resize WxH@S] [--latency] [--report json] [--windowed --actual-pixels --no-input --no-audio] [--watch] [--allow-asks] [--ask-control-at S] [--ask-to-play-at S] [--monitors | --layout WxH+X+Y[@scale],…] [--record file.mkv] [--microphone] [--privacy blank|block] [--pacing latency|smooth]");
                std::process::exit(0);
            }
            h if !h.starts_with('-') => a.host = Some(h.to_string()),
            other => {
                eprintln!("unknown option {other} (see --help)");
                std::process::exit(2);
            }
        }
    }
    a
}

/// Monitors as `WxH+X+Y[@scale],…`: native pixels, the place in logical points.
fn parse_layout(spec: &str) -> Option<core::DisplayLayout> {
    let monitors = spec.split(',').map(|m| {
        let (m, scale) = m.split_once('@').map_or((m, Some(1.0)), |(m, s)| (m, s.parse::<f64>().ok()));
        let (size, place) = m.split_once('+')?;
        let (w, h) = size.split_once('x')?;
        let (x, y) = place.split_once('+')?;
        Some(core::VirtualMonitor { x: x.parse().ok()?, y: y.parse().ok()?, pixel_width: w.parse().ok()?, pixel_height: h.parse().ok()?,
            scale_120: (scale? * 120.0).round() as u16 })
    }).collect::<Option<Vec<_>>>()?;
    let layout = core::DisplayLayout { monitors };
    layout.tiles().map(|_| layout)
}

/// Each tile's colour in a decoded frame of `size`, from the middle of the tile; `pixel` gives a
/// pixel's red, green and blue.
fn tile_colours(tiles: &[core::Tile], size: (u32, u32), pixel: impl Fn(usize, usize) -> Option<[f64; 3]>) -> Vec<String> {
    tiles.iter().map(|t| {
        let (mut sum, mut n) = ([0.0; 3], 0.0);
        for i in 1..=5u32 {
            for j in 1..=5u32 {
                let x = (t.x + t.width * (10 + 8 * i) / 70).min(size.0.saturating_sub(1)) as usize;
                let y = (t.y + t.height * (10 + 8 * j) / 70).min(size.1.saturating_sub(1)) as usize;
                let Some(p) = pixel(x, y) else { continue };
                for (c, v) in sum.iter_mut().zip(p) { *c += v; }
                n += 1.0;
            }
        }
        let [r, g, b] = sum.map(|c| (c / f64::max(n, 1.0)).round().clamp(0.0, 255.0) as u8);
        format!("#{r:02x}{g:02x}{b:02x}")
    }).collect()
}

/// A decoded picture's tile colours, for `--layout`.
fn picture_tile_colours(picture: &decode::Picture, tiles: &[core::Tile]) -> Option<Vec<String>> {
    match picture {
        decode::Picture::Rgb(rgb) => Some(tile_colours(tiles, (rgb.width, rgb.height), |x, y| {
            let p = rgb.pixels.get(y * rgb.stride + x * 4..)?;
            Some([f64::from(p[2]), f64::from(p[1]), f64::from(p[0])])
        })),
        // Three 4:4:4 planes, Y then Cb then Cr, BT.709 in limited range
        decode::Picture::Yuv(yuv) => Some(tile_colours(tiles, (yuv.width, yuv.height), |x, y| {
            let plane = yuv.stride * yuv.height as usize;
            let at = |i: usize| yuv.planes.get(plane * i + y * yuv.stride + x).map(|&v| f64::from(v));
            let (l, cb, cr) = ((at(0)? - 16.0) * 255.0 / 219.0, (at(1)? - 128.0) * 255.0 / 224.0, (at(2)? - 128.0) * 255.0 / 224.0);
            Some([l + 1.5748 * cr, l - 0.1873 * cb - 0.4681 * cr, l + 1.8556 * cb])
        })),
        decode::Picture::Dmabuf(_) => None,
    }
}

/// Connects, pairing in the terminal if needed.
pub fn connect_cli(host: &str) -> Result<Arc<core::Client>> {
    let (client, welcome) = core::Client::connect(ConnectOptions { host: host.into(), client_name: hostname(), data_dir: data_dir(), caps: caps() })?;
    println!("connected to '{}' (paired: {})", welcome.host_name, welcome.paired);
    if !welcome.paired {
        let pin = core::random_pin();
        println!("\n  Pairing PIN: {pin}\n  Enter it in Streetlight on the host computer. On a Linux host, you can also run `streetlight-host pair {pin}`.\n");
        if !client.pair(&pin)? {
            bail!("pairing failed");
        }
        println!("paired!");
    }
    Ok(Arc::new(client))
}

fn resolve_host(h: Option<String>) -> Result<String> {
    if let Some(h) = h {
        return Ok(h);
    }
    let found = core::discovery::browse(Duration::from_secs(2));
    match found.first() {
        Some(h) => {
            println!("using discovered host '{}' at {}", h.name, h.addr);
            Ok(h.addr.clone())
        }
        None => bail!("no host found on the LAN; pass an address"),
    }
}

struct DumpSink {
    file: Option<std::fs::File>,
    decoder: Option<decode::Decoder>,
    decode_enabled: bool,
    client: std::sync::Weak<core::Client>,
    /// With `--layout`: each monitor's part of the frame, its colour printed now and then
    tiles: Vec<core::Tile>,
    decoded: u64,
}
impl MediaSink for DumpSink {
    fn configure(&mut self, info: &core::StreamInfo) -> Result<()> {
        if self.decode_enabled { let decoder=decode::Decoder::new(info.codec)?; tracing::info!("decode diagnostic: {}",decoder.description);self.decoder=Some(decoder); }
        Ok(())
    }
    fn video(&mut self, f: VideoFrame) {
        if let Some(file) = &mut self.file { let _ = file.write_all(&f.data); }
        if let Some(decoder) = &mut self.decoder {
            let started = core::now_us();
            match decoder.decode(&f.data) {
                Ok(Some(picture)) => {
                    if let Some(c) = self.client.upgrade() { c.report_decode((core::now_us() - started) as u32); }
                    self.decoded += 1;
                    if !self.tiles.is_empty() && self.decoded % 30 == 1 {
                        match picture_tile_colours(&picture, &self.tiles) {
                            Some(colours) => println!("tiles: {}", colours.join(" ")),
                            None => println!("tiles: colours need --codec sharp, decoded on the CPU"),
                        }
                    }
                },
                Ok(None) => {},
                Err(e) => { tracing::error!("decode: {e:#}"); if let Some(c) = self.client.upgrade() { c.report_decode_error(); c.request_idr(); } },
            }
        }
    }
    fn audio(&mut self, _: &[u8]) {}
}

fn display_target(client: &core::Client, req: &core::StreamRequest, display: Option<String>) -> Result<Option<core::DisplayTarget>> {
    use core::DisplayTarget;
    if let Some(display) = display {
        return Ok(Some(if display == "all" { DisplayTarget::All } else { DisplayTarget::Display(display) }));
    }
    if !req.display.virtual_display && client.supports_displays() {
        return Ok(client.displays()?.default_id.map(DisplayTarget::Display));
    }
    Ok(None)
}

fn dump(args: Args) -> Result<()> {
    let client = connect_cli(&resolve_host(args.host)?)?;
    let settings = settings::Settings::load();
    client.set_privacy_screen(args.overrides.privacy.unwrap_or(settings.privacy).mode());
    let overrides = args.overrides.clone().or_game(&args.app.as_deref().map(|app| client.game_profile(app)).unwrap_or_default());
    let mut req = settings.request(args.app, &overrides, None);
    let decoder = None;
    let tiles = args.layout.as_ref().and_then(core::DisplayLayout::tiles).unwrap_or_default();
    if let Some(layout) = &args.layout {
        req = core::layout_request(req, layout)?;
        println!("tiles: {}", tiles.iter().map(|t| format!("{}x{}+{}+{}", t.width, t.height, t.x, t.y)).collect::<Vec<_>>().join(" "));
    }
    let sink = DumpSink { file: args.dump.as_ref().map(std::fs::File::create).transpose()?, decoder, decode_enabled: args.decode_only, client: Arc::downgrade(&client),
        tiles, decoded: 0 };
    let info = if args.watch {
        println!("asking the viewer in control to let this one watch");
        client.watch(req, decode::supports_full_chroma(), sink)?
    } else {
        let target = match args.layout { Some(layout) => Some(core::DisplayTarget::Match(layout)), None => display_target(&client, &req, args.display)? };
        client.start_display(req, target, sink)?
    };
    println!("stream: {}x{}@{} {:?} {:?}", info.width, info.height, info.fps, info.codec, info.color);
    if args.allow_asks && !args.watch { client.follow_viewers()?; }
    if let Some(path) = &args.record {
        client.start_recording(path.clone())?;
        println!("recording: {}", path.display());
    }
    if args.microphone {
        match microphone::turn_on(&client) {
            Ok(()) => println!("microphone: on"),
            Err(e) => println!("microphone: {e:#}"),
        }
    }
    let mut microphone = client.microphone();
    let mut room = None;
    let mut players = None;
    let mut lock = None;
    // Without a window there's no keyboard or mouse, but controllers still go to the host.
    let pads = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if INPUT_ENABLED.load(std::sync::atomic::Ordering::Relaxed) { session::spawn_gamepads(Arc::downgrade(&client), pads.clone()); }
    for second in 1..=args.seconds {
        std::thread::sleep(Duration::from_secs(1));
        if args.report_json { println!("{}", serde_json::to_string(&client.stats())?); }
        else { print_stats(&client); }
        if args.latency && second.is_multiple_of(5) { println!("LATENCY {}", serde_json::to_string(&client.latency_report())?); }
        if microphone && !client.microphone() { println!("microphone: off"); microphone = false; }
        let now = client.pc_lock().message();
        if now != lock { println!("lock: {}", now.unwrap_or("the PC is open")); lock = now; }
        // Who is in the stream, as it changes (DESK-6)
        if let Some(now) = client.viewers().filter(|now| room.as_ref() != Some(now)) {
            let names: Vec<String> = now.viewers.iter().map(|v| format!("{}{}{}", v.name, if v.control { " (control)" } else { "" }, if v.you { " (you)" } else { "" })).collect();
            println!("viewers: {}", names.join(", "));
            if args.allow_asks && now.in_control() {
                for ask in &now.asking {
                    println!("allowing {} to {}", ask.name, if ask.control { "take control" } else { "watch" });
                    if let Err(e) = client.answer_viewer(ask.id, true) { println!("answer failed: {e:#}"); }
                }
            }
            room = Some(now);
        }
        // Who plays along (GAME-13)
        if let Some(now) = client.players().filter(|now| players.as_ref() != Some(now)) {
            println!("playing: {:?}{}", now.playing, if now.you { " (you)" } else { "" });
            if args.allow_asks {
                for &id in &now.asking {
                    println!("allowing {id} to play");
                    if let Err(e) = client.let_play(id, true) { println!("answer failed: {e:#}"); }
                }
            }
            players = Some(now);
        }
        if args.ask_play_at == Some(second) {
            match client.ask_to_play() {
                Ok(_) => println!("asked to play"),
                Err(e) => println!("ask failed: {e:#}"),
            }
        }
        if args.ask_control_at == Some(second) {
            match client.ask_control() {
                Ok(_) => println!("asked for control"),
                Err(e) => println!("ask failed: {e:#}"),
            }
        }
        for &((w, h), _) in args.resize.iter().filter(|&&(_, at)| at == second) {
            match client.resize_display(w, h) {
                Ok(info) => println!("resized: {}x{}@{}", info.width, info.height, info.fps),
                Err(e) => println!("resize failed: {e:#}"),
            }
        }
        if let Some(r) = client.stopped_reason() {
            println!("stopped: {r}");
            break;
        }
    }
    pads.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(done) = client.stop_recording() { println!("recorded: {}", serde_json::to_string(&done)?); }
    client.stop();
    let stats = client.stats();
    if args.decode_only && (stats.frames_decoded == 0 || stats.decode_errors > 0) { bail!("decode check failed: {} frames, {} errors", stats.frames_decoded, stats.decode_errors); }
    Ok(())
}

pub fn print_stats(c: &core::Client) {
    let s = c.stats();
    println!(
        "fps {:5.1} | {:6.1} Mbit/s | frames {} lost {} recovered {} IDR {} keyframes {} | net {:.2} ms decode {:.2} ms queue→present {:.2} ms | rtt {:.2} ms",
        s.fps, s.mbps, s.frames, s.frames_lost, s.frames_recovered, s.idr_requests, s.keyframes, s.network_latency_ms, s.decode_ms, s.queue_to_present_ms, s.rtt_ms
    );
}

fn main() -> Result<()> {
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_filter(filter)).with(core::support::Recorder).init();
    let args = parse();
    if args.list_displays {
        let client = connect_cli(&resolve_host(args.host)?)?;
        println!("{}", serde_json::to_string_pretty(&client.displays()?)?);
        return Ok(());
    }
    INPUT_ENABLED.store(!args.no_input, std::sync::atomic::Ordering::Relaxed);
    if args.no_audio { audio::DISABLED.store(true, std::sync::atomic::Ordering::Relaxed); }
    if args.dump.is_some() || args.decode_only {
        return dump(args);
    }
    if args.selftest {
        return selftest::run(connect_cli(&resolve_host(args.host.clone())?)?, args.clicks);
    }
    let app = gtk4::Application::builder().application_id("dev.streetlight.Client").flags(gio::ApplicationFlags::NON_UNIQUE).build();
    let args = Rc::new(RefCell::new(Some(args)));
    app.connect_activate(move |app| {
        let a = args.borrow_mut().take().unwrap_or_default();
        if let Err(e) = activate(app, a) {
            eprintln!("{e:#}");
            app.quit();
        }
    });
    #[cfg(feature = "webview")]
    app.connect_shutdown(|_| bridge::shutdown());
    app.run_with_args::<&str>(&[]);
    Ok(())
}

fn activate(app: &gtk4::Application, args: Args) -> Result<()> {
    let window = gtk4::ApplicationWindow::builder().application(app).title("Streetlight").default_width(1280).default_height(720).build();
    let view = view::StreamView::new();
    window.set_child(Some(&view.root));
    view.observe_window(window.upcast_ref());
    if !args.windowed {
        window.fullscreen();
    }
    view.set_input_enabled(!args.no_input);
    if args.actual_pixels { view.set_pixel_mode(true); }

    #[cfg(feature = "webview")]
    if args.host.is_none() && args.app.is_none() {
        bridge::install(&window, view.clone());
        window.present();
        return Ok(());
    }

    // Direct mode: connect + stream immediately; Ctrl+Alt+Shift+Q quits.
    let host = resolve_host(args.host)?;
    let client = connect_cli(&host)?;
    let mailbox = view::FrameMailbox::new();
    let settings = settings::Settings::load();
    client.set_privacy_screen(args.overrides.privacy.unwrap_or(settings.privacy).mode());
    client.set_pacing(args.overrides.pacing.unwrap_or(settings.pacing));
    view.set_follow_size(!args.monitors && settings.follows_window(&args.overrides));
    let overrides = args.overrides.clone().or_game(&args.app.as_deref().map(|app| client.game_profile(app)).unwrap_or_default());
    let mut req = settings.request(args.app, &overrides, native_mode(&window));
    let views: monitors::Views = Rc::new(RefCell::new(vec![view.clone()]));
    view::StreamView::tick(&views, &mailbox);
    let (v, mb) = (views.clone(), mailbox.clone());
    let mut target = display_target(&client, &req, args.display)?;
    // A host monitor for each of this computer's, each in a window of its own (DESK-7)
    let mut spread = None;
    if args.monitors {
        let (layout, list) = monitors::layout(&gtk4::prelude::WidgetExt::display(&window)).context("--monitors needs more than one monitor here")?;
        req = core::layout_request(req, &layout)?;
        spread = Some((list, layout.tiles().context("these monitors can't be streamed")?));
        target = Some(core::DisplayTarget::Match(layout));
    }
    view.allow_relative_pointer(!matches!(target, Some(core::DisplayTarget::All)));
    let sess = session::start(&client, req, target, mailbox, move || view::StreamView::present_all(&v.borrow(), &mb))?;
    println!("stream: {}x{}@{} {:?} {:?}", sess.info.width, sess.info.height, sess.info.fps, sess.info.codec, sess.info.color);
    view.set_stream_color(sess.info.color)?;
    view.attach(Some(client.clone()), (sess.info.width, sess.info.height));
    let spread = spread.map(|(list, tiles)| {
        println!("windows: {}", list.iter().zip(&tiles).map(|(m, t)| format!("{} {}x{}+{}+{}", m.connector().unwrap_or_default(), t.width, t.height, t.x, t.y)).collect::<Vec<_>>().join(", "));
        monitors::spread(monitors::Setup { window: window.upcast_ref(), view: &view, views: &views, monitors: &list, tiles: &tiles, client: &client,
            size: (sess.info.width, sess.info.height), color: sess.info.color, input: !args.no_input })
    });
    if let Some(path) = args.record.clone() { view.start_recording(Some(path))?; }
    let sess = Rc::new(RefCell::new(Some(sess)));
    let spread = Rc::new(RefCell::new(spread));
    {
        let (app, client, sess, spread) = (app.clone(), client.clone(), sess.clone(), spread.clone());
        let weak = Rc::downgrade(&view);
        *view.on_escape.borrow_mut() = Some(Box::new(move || {
            if let Some(view) = weak.upgrade() { view.stop_recording(); }
            spread.borrow_mut().take();
            sess.borrow_mut().take();
            client.stop();
            app.quit();
        }));
    }
    let (c, app2, timed_view) = (client.clone(), app.clone(), Rc::downgrade(&view));
    let mut seconds = 0u64;
    let duration = args.timed.then_some(args.seconds);
    glib::timeout_add_seconds_local(1, move || {
        seconds += 1;
        if args.report_json { println!("{}", serde_json::to_string(&c.stats()).unwrap()); }
        else { print_stats(&c); }
        if args.latency && seconds.is_multiple_of(5) { println!("LATENCY {}", serde_json::to_string(&c.latency_report()).unwrap()); }
        if duration.is_some_and(|limit| seconds >= limit) {
            if let Some(view) = timed_view.upgrade() { view.stop_recording(); }
            c.stop();
            app2.quit();
            return glib::ControlFlow::Break;
        }
        if let Some(r) = c.stopped_reason() {
            println!("stream ended: {r}");
            app2.quit();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
    let closing = client.clone();
    window.connect_close_request(move |_| {
        closing.stop();
        glib::Propagation::Proceed
    });
    window.present();
    Ok(())
}

/// The monitor's native mode (pixels, Hz) — used for "match this display" streaming.
pub fn native_mode(window: &impl IsA<gtk4::Widget>) -> Option<(u32, u32, u32)> {
    let display = gtk4::prelude::WidgetExt::display(window);
    let monitors = display.monitors();
    let m = monitors.item(0)?.downcast::<gtk4::gdk::Monitor>().ok()?;
    let g = m.geometry();
    let scale = m.scale();
    Some(((g.width() as f64 * scale) as u32, (g.height() as f64 * scale) as u32, (m.refresh_rate() as u32).div_ceil(1000)))
}
