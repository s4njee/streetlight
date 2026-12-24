//! streetlight-host: game/desktop streaming server.

use streetlight_host::{capture, config, encode, gpu, input, media, server, setup, video, web};

use std::io::Write;

use anyhow::Result;
use streetlight_proto::control::{CONTROL_PORT, Codec, MDNS_SERVICE, MEDIA_PORT, WEB_PORT};

const USAGE: &str = "usage:
  streetlight-host [serve]              run the host on KDE Plasma (QUIC 47800, media 47801, web UI 127.0.0.1:47990)
  streetlight-host serve --games        share games in gamescope only: needs no KDE, nor any desktop
  streetlight-host serve --portal       run the host through the XDG desktop portal, for other desktops
  streetlight-host pair <PIN> [--control] [--for <time>]
                                        approve a pending pairing with the PIN shown on the client: the device sees
                                        and hears this PC, and uses its keyboard and mouse with --control; --for 30m,
                                        8h or 7d forgets it after that time
  streetlight-host steam-run %command%  Steam launch options for a game the host may stream: runs it in the
                                        stream's headless gamescope, or as usual when no stream asked for it
  streetlight-host check                what this PC still needs before it can stream, and how to get it
  streetlight-host udev-rules           print the rule that lets you make virtual input devices; `check` says how to use it
  streetlight-host gpus                 list this PC's GPUs, the one a stream uses first
  streetlight-host files status         inspect the active file exchange
  streetlight-host files offer <path>   offer one local file or folder
  streetlight-host files approve <id> <folder> [--as <name>]
  streetlight-host files cancel <incoming|outgoing> <id>
  streetlight-host capture-test [secs] [out.hevc] [WxH] [--hdr] [--node ID | --gamescope CMD [--input-test]]
                                        capture a virtual display (or a PipeWire node, or CMD in a headless gamescope) to a file;
                                        --input-test sends keys, pointer, wheel and a tap to CMD through gamescope's libei";

fn main() -> Result<()> {
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_filter(filter)).with(streetlight_proto::support::Recorder).init();
    // `args()` would panic on a game argument that isn't UTF-8; `steam-run` reads the originals.
    let args: Vec<String> = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    match args.first().map(String::as_str) {
        None => serve(false),
        Some("serve") if args.len() == 1 => serve(false),
        Some("serve") if args.get(1).is_some_and(|a| a == "--games") && args.len() == 2 => serve(true),
        Some("serve") if args.get(1).is_some_and(|a| a == "--portal") && args.len() == 2 => serve_portal(),
        Some("pair") => {
            let pin = args.get(1).ok_or_else(|| anyhow::anyhow!("{USAGE}"))?;
            let access = web::PairAccess::from_args(&args[2..]).ok_or_else(|| anyhow::anyhow!("{USAGE}"))?;
            if web::submit_pin_cli(pin, &access, WEB_PORT)? {
                println!("PIN accepted; the client will finish pairing. It {} this PC{}.",
                    if access.control { "sees and controls" } else { "sees, but doesn't control," },
                    if access.keep_secs.is_some() { " until its time is over" } else { "" });
            } else {
                println!("No pairing request is waiting (or the host isn't running).");
            }
            Ok(())
        }
        Some("check") => std::process::exit(if setup::print() { 0 } else { 1 }),
        Some("udev-rules") => { print!("{}", setup::UDEV_RULES); Ok(()) }
        Some("gpus") => {
            for (index, gpu) in gpu::choose::gpus().iter().enumerate() {
                let facts = [(index == 0, "chosen unless the settings name another"), (gpu.compositor, "draws the desktop"), (gpu.codecs.is_empty(), "can't encode")];
                let facts: Vec<_> = facts.iter().filter(|(is, _)| *is).map(|(_, fact)| *fact).collect();
                println!("{}  {}  {:?}  {}", gpu.node, gpu.name, gpu.codecs, facts.join(", "));
            }
            Ok(())
        }
        Some("capture-test") => capture_test(&args[1..]),
        // Steam's own argument vector, which need not be UTF-8
        Some("steam-run") => {
            let command: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
            capture::gamescope::steam::run(&command)
        }
        Some("files") => web::files_cli(&args[1..], WEB_PORT),
        _ => {
            eprintln!("{USAGE}");
            Ok(())
        }
    }
}

/// Portal mode still runs the KDE host's original session code (`server.rs`) until it moves to
/// the desktop service too (step 5 of plan-kde-host.md).
fn serve_portal() -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async {
        let settings = config::Settings::load();
        let identity = streetlight_proto::net::Identity::load_or_create(&config::config_dir(), "host")?;
        let media = media::MediaServer::bind(MEDIA_PORT)?;
        let support = capture::portal::Support::probe().await?;
        tracing::info!(control = support.keyboard_mouse, "XDG portal backend ready; each session requires local approval");
        let state = server::AppState::new_portal(identity, settings, media, support);
        let _mdns = advertise(&state.settings.lock().unwrap().host_name);
        tokio::select! {
            r = server::run(state.clone(), CONTROL_PORT) => r,
            r = web::run(state.clone(), WEB_PORT) => r,
            _ = tokio::signal::ctrl_c() => Ok(()),
        }
    })
}

/// The host on host-core's desktop service, with the KDE platform. The service has its own
/// runtime, so it is opened before the web server's and stopped after it.
fn serve(games_only: bool) -> Result<()> {
    let host = std::sync::Arc::new(streetlight_host::desktop::Host::open_as(config::Settings::load(), games_only)
        .map_err(|error| error.context("the host can't start; `streetlight-host check` says what this PC needs"))?);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let result = rt.block_on(async {
        tokio::spawn(streetlight_host::desktop::tray::run(host.clone(), format!("http://127.0.0.1:{WEB_PORT}/")));
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            r = web::run_desktop(host.clone(), WEB_PORT) => r,
            _ = tokio::signal::ctrl_c() => Ok(()),
            // A curtain must give the monitors back, so stop cleanly when asked to quit.
            _ = terminate.recv() => Ok(()),
        }
    });
    drop(rt);
    host.service.halt();
    host.kde.quit_kept_game();
    host.kde.release_kept_desk();
    result
}

fn advertise(name: &str) -> Option<mdns_sd::ServiceDaemon> {
    let d = mdns_sd::ServiceDaemon::new().ok()?;
    let host = format!("{}.local.", name.replace(' ', "-"));
    let info = mdns_sd::ServiceInfo::new(MDNS_SERVICE, name, &host, "", CONTROL_PORT, &[("v", env!("CARGO_PKG_VERSION"))][..])
        .ok()?
        .enable_addr_auto();
    d.register(info).ok()?;
    tracing::info!("advertising {MDNS_SERVICE} as '{name}'");
    Some(d)
}

/// Sends a fixed sequence of client events into `g` through the same libei
/// path a stream uses: nothing goes through uinput, so nothing reaches the desktop
fn input_test(g: &capture::gamescope::Launched) -> Result<()> {
    use streetlight_proto::control::{InputEvent as E, MouseButton, TouchPhase};
    let path = g.ei_socket.as_ref().ok_or_else(|| anyhow::anyhow!("this gamescope has no libei socket"))?;
    let mut sender = input::ei::EiSender::connect(path)?;
    let mut tr = input::ei::Translator::default();
    let script = [
        E::Key { code: 35, down: true }, // KEY_H
        E::Key { code: 35, down: false },
        E::Key { code: 23, down: true }, // KEY_I
        E::Key { code: 23, down: false },
        E::MouseAbs { x: 32768, y: 32768 },
        E::MouseButton { button: MouseButton::Left, down: true },
        E::MouseButton { button: MouseButton::Left, down: false },
        E::MouseMove { dx: 100, dy: 50 },
        E::MouseButton { button: MouseButton::Right, down: true },
        E::MouseButton { button: MouseButton::Right, down: false },
        E::Scroll { dx: 0, dy: 120 }, // a notch up
        E::Scroll { dx: 0, dy: -120 }, // a notch down
        E::Touch { id: 0, phase: TouchPhase::Down, x: 16384, y: 16384 },
        E::Touch { id: 1, phase: TouchPhase::Down, x: 60000, y: 60000 }, // a second finger: ignored
        E::Touch { id: 0, phase: TouchPhase::Up, x: 16384, y: 16384 },
        E::Touch { id: 1, phase: TouchPhase::Up, x: 60000, y: 60000 },
    ];
    for ev in &script {
        for e in tr.translate(ev, g.app_size) {
            if !sender.send(e) {
                anyhow::bail!("libei connection ended");
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    println!("input test: sent {} events to {}", script.len(), path.display());
    Ok(())
}

fn capture_test(args: &[String]) -> Result<()> {
    let secs: u64 = args.first().and_then(|s| s.parse().ok()).unwrap_or(5);
    let out = args.get(1).cloned().unwrap_or("capture.hevc".into());
    let (w, h) = args
        .get(2)
        .and_then(|s| s.split_once('x'))
        .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .unwrap_or((1920u32, 1080u32));
    let settings = config::Settings::load();
    let hdr=args.iter().any(|a|a=="--hdr");
    let metadata=if hdr {let m=settings.hdr_metadata.clone().ok_or_else(||anyhow::anyhow!("HDR requires configured mastering metadata"))?;m.validate()?;Some(m)}else{None};
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    // --gamescope CMD: run CMD in a headless gamescope the way an app stream does
    let gamescope = match arg("--gamescope") {
        Some(command) => {
            let app = config::App {
                id: "capture-test".into(),
                name: "capture-test".into(),
                command: Some(command.clone()),
                stop_on_disconnect: true,
                compositor: config::Compositor::Gamescope,
                gamescope_args: vec![],
            };
            Some(capture::gamescope::launch(&app, w, h, 60)?)
        }
        None => None,
    };
    let node = gamescope.as_ref().map(|g| g.node_id).or_else(|| arg("--node")?.parse().ok());
    let mut file = std::fs::File::create(&out)?;
    let cfg = video::VideoConfig {
        source: match node {
            Some(id) => capture::virtual_output::Source::Node { id },
            None => capture::virtual_output::Source::Virtual { name: "streetlight-test".into(), width: w, height: h, scale: 1.0 },
        },
        cursor: capture::virtual_output::CursorMode::Embedded,
        encoder: encode::EncoderConfig {
            codec: Codec::Hevc,
            width: w,
            height: h,
            fps: 60,
            bitrate_kbps: 40_000,
            ten_bit: hdr,
            hdr_metadata: metadata,
            color: if hdr {streetlight_proto::control::ColorSpace::Hdr10}else{streetlight_proto::control::ColorSpace::Sdr709},
            render_node: gpu::choose::resolve(&settings.render_node)?,
            rc_mode: settings.rc_mode,
        },
        force_idr: Default::default(),
    };
    let (mut n, mut total_us) = (0u64, 0u64);
    let pipe = video::VideoPipeline::start(cfg, move |f| {
        n += 1;
        total_us += f.encode_us as u64;
        file.write_all(&f.data).unwrap();
        if n % 60 == 1 || f.keyframe {
            tracing::info!("frame {n}: {} bytes key={} encode={}µs avg={}µs", f.data.len(), f.keyframe, f.encode_us, total_us / n);
        }
    })?;
    if args.iter().any(|a| a == "--input-test") {
        let g = gamescope.as_ref().ok_or_else(|| anyhow::anyhow!("--input-test needs --gamescope"))?;
        // SL_INPUT_DELAY_MS: time for a slow app to open its window first
        let delay = std::env::var("SL_INPUT_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
        std::thread::sleep(std::time::Duration::from_millis(delay));
        input_test(g)?;
    }
    for _ in 0..secs {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if std::env::var_os("SL_TEST_IDR").is_some() {
            pipe.request_idr();
        }
    }
    drop(pipe);
    drop(gamescope);
    println!("wrote {out}");
    Ok(())
}
