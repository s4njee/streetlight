//! The KDE platform, from xv's Linux backend (`xv-server/src/linux.rs`, XV-501).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crate::audio::AudioCapture;
use crate::capture::gamescope;
use crate::capture::layout::{self, AbsMap, Rect};
use crate::capture::virtual_output::{self, CursorMode, ScreencastHandle, Source};
use crate::config::{App, Compositor, Settings};
use crate::encode::{Encoder, EncoderConfig};
use crate::input::{GamescopeInput, Injector, OutputTarget, SharedTarget};
use crate::video::{VideoConfig, VideoPipeline};
use streetlight_host_core::desktop::{DesktopPlatform, Service, StreamFormat};
use streetlight_proto::control::{AppDetails, Codec, CurtainMode, InputEvent};
use streetlight_proto::display_layout::{DisplayLayout, MAX_LAYOUT_EDGE, VirtualMonitor};
use streetlight_proto::video_caps::VideoProfile;

use super::curtain::{self, Curtain};
use super::window::Window;
use super::held::Held;

/// Profiles supported by the VA driver and the corresponding FFmpeg encoder.
pub fn hardware_encode_profiles(render_node: &str) -> Result<Vec<VideoProfile>> {
    let codecs = Encoder::supported_codecs(render_node, false)?;
    let ten_bit = Encoder::supported_codecs(render_node, true).unwrap_or_default();
    Ok([
        (Codec::Av1, VideoProfile::Av1Main8),
        (Codec::Hevc, VideoProfile::HevcMain),
        (Codec::H264, VideoProfile::H264High),
    ]
    .into_iter()
    .filter_map(|(codec, profile)| codecs.contains(&codec).then_some(profile))
    .chain(
        ten_bit
            .contains(&Codec::Hevc)
            .then_some(VideoProfile::HevcMain10),
    )
    .collect())
}

/// One mirrored KDE output.
pub struct Kde {
    output: String,
    map: AbsMap,
    /// The output's size in pixels.
    pub size: (u32, u32),
    render_node: String,
    can_arrange: bool,
    window: Option<Window>,
    service: OnceLock<Weak<Service>>,
    session: Mutex<Option<Session>>,
    input: Arc<Mutex<Input>>,
}

struct Session {
    epoch: u64,
    video: Arc<VideoPipeline>,
    _audio: Option<AudioCapture>,
    target: OutputTarget,
    // Restore the displays before destroying the virtual output that was keeping KWin active.
    _curtain: Option<Arc<Mutex<Curtain>>>,
    _virtual_outputs: Vec<ScreencastHandle>,
    game: Option<Arc<Mutex<Game>>>,
    running: Arc<AtomicBool>,
    controls: Option<std::thread::JoinHandle<()>>,
}

enum Game {
    Host(gamescope::Launched),
    Steam(gamescope::steam::Attached),
}

impl Game {
    fn path(&self) -> &'static str {
        match self {
            Game::Host(_) => "host-started gamescope",
            Game::Steam(_) => "Steam-started gamescope",
        }
    }

    fn capture(&self, size: (u32, u32)) -> (u32, GamescopeInput) {
        match self {
            Game::Host(game) => (
                game.node_id,
                GamescopeInput {
                    ei_socket: game.ei_socket.clone(),
                    app_size: game.app_size,
                },
            ),
            Game::Steam(game) => (
                game.node_id,
                GamescopeInput {
                    ei_socket: game.ei_socket.clone(),
                    app_size: size,
                },
            ),
        }
    }

    fn running(&mut self) -> bool {
        match self {
            Game::Host(game) => game.app.running(),
            Game::Steam(game) => game.running(),
        }
    }
}

fn configured_games() -> Vec<App> {
    let path = crate::config::config_dir().join("settings.json");
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
        .into_iter()
        .flat_map(|settings| settings.apps)
        .filter(|app| {
            !app.id.is_empty()
                && app.id != "desktop"
                && !app.id.starts_with("steam:")
                && app.command.is_some()
                && app.compositor == Compositor::Gamescope
        })
        .collect()
}

fn start_game(
    app: &AppDetails,
    format: &StreamFormat,
    allowed: &dyn Fn() -> bool,
) -> Result<Game> {
    let (width, height, fps) = (format.width, format.height, format.fps);
    anyhow::ensure!(allowed(), "this device is not allowed to launch apps");
    let spec = if let Some(id) = super::steam::app_id(app) {
        if gamescope::steam_running() && super::steam::wrapper_configured(id) {
            return gamescope::steam::launch(id, width, height, fps, allowed, || {
                super::steam::launch(app).map_err(anyhow::Error::msg)
            })
            .map(Game::Steam);
        }
        App {
            id: app.id.clone(),
            name: app.name.clone(),
            command: Some(format!("exec steam steam://rungameid/{id}")),
            stop_on_disconnect: true,
            compositor: Compositor::Gamescope,
            gamescope_args: vec![],
        }
    } else {
        configured_games()
            .into_iter()
            .find(|game| game.id == app.id)
            .context("the configured gamescope app is no longer available")?
    };
    anyhow::ensure!(
        !spec.gamescope_args.iter().any(|arg| {
            let flag = arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag);
            matches!(
                flag,
                "--" | "--backend" | "--output-width" | "--output-height" | "--nested-refresh"
            ) || ["-W", "-H", "-r"].iter().any(|flag| arg.starts_with(flag))
        }),
        "the host sets the headless backend, output dimensions, and refresh rate for this game"
    );
    anyhow::ensure!(allowed(), "this device is not allowed to launch apps");
    gamescope::launch(&spec, width, height, fps).map(Game::Host)
}

impl Drop for Session {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(t) = self.controls.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct Input {
    input_only: Option<u64>,
    injector: Option<Injector>,
    target: SharedTarget,
    /// Why there is no injector, once it failed.
    failed: Option<String>,
    held: Held,
}

impl Input {
    fn deliver(&mut self, event: InputEvent) {
        if self.injector.is_none() && self.failed.is_none() {
            match Injector::new(self.target.clone()) {
                Ok(injector) => self.injector = Some(injector),
                Err(error) => {
                    tracing::error!("input disabled: {error:#}");
                    self.failed = Some(format!("{error:#}"));
                }
            }
        }
        if let Some(injector) = self.injector.as_mut() {
            self.held.record(&event);
            if let Err(error) = injector.inject(&event) {
                tracing::warn!("input: {error:#}");
            }
        }
    }

    fn release(&mut self) {
        let events = self.held.release_all();
        if let Some(injector) = self.injector.as_mut() {
            for event in events {
                let _ = injector.inject(&event);
            }
        }
    }
}

impl Kde {
    /// Finds the output to mirror (the first named one, as Streetlight does) and checks that
    /// KWin and the encoder are there. `render_node` is the VA-API device.
    pub fn probe(render_node: &str) -> Result<Self> {
        std::env::var_os("WAYLAND_DISPLAY").context("no Wayland session here (WAYLAND_DISPLAY is not set); run `streetlight-host serve --service` inside the KDE session")?;
        let (output, map) = layout::mirror_target()
            .context("cannot list KWin's outputs (is this KDE Plasma on Wayland?)")?;
        let inventory = layout::inventory().context("cannot read the output layout")?;
        let size = inventory
            .displays
            .iter()
            .find(|d| d.id == output)
            .map(|d| (d.pixel_width, d.pixel_height))
            .unwrap_or((map.output.w as u32, map.output.h as u32));
        anyhow::ensure!(
            std::path::Path::new(render_node).exists(),
            "no GPU render node at {render_node}"
        );
        Ok(Self {
            output,
            map,
            size: (size.0 & !1, size.1 & !1),
            render_node: render_node.into(),
            can_arrange: std::env::var_os("PATH").is_some_and(|path| {
                std::env::split_paths(&path).any(|dir| dir.join("kscreen-doctor").is_file())
            }),
            window: None,
            service: OnceLock::new(),
            session: Mutex::new(None),
            input: Arc::new(Mutex::new(Input::default())),
        })
    }

    pub fn output(&self) -> &str {
        self.window
            .as_ref()
            .map_or(&self.output, |window| &window.title)
    }

    pub fn with_window(mut self, query: &str) -> Result<Self> {
        let window = Window::select(query)?;
        self.size = window.size;
        self.window = Some(window);
        Ok(self)
    }

    /// Whether uinput can be opened; the reason when not.
    pub fn input_check(&self) -> Result<(), String> {
        std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map(drop)
            .map_err(|e| format!("cannot open /dev/uinput ({e}); install Streetlight's 60-streetlight-uinput.rules or add yourself to the input group"))
    }

    /// Called once the service exists, so captures can deliver frames to it.
    pub fn attach(&self, service: &Arc<Service>) {
        let _ = self.service.set(Arc::downgrade(service));
    }

    fn service(&self) -> Option<Arc<Service>> {
        self.service.get().and_then(Weak::upgrade)
    }

    fn start_session(
        &self,
        epoch: u64,
        format: &StreamFormat,
        game: Option<Game>,
    ) -> Result<Session> {
        let service = self.service().context("server is shutting down")?;
        let bitrate = service
            .video_controls(epoch)
            .map_or(20_000, |c| c.bitrate_kbps);
        let force_idr = Arc::new(AtomicBool::new(true));
        let (source, target, capture_size, virtual_outputs, curtain) = if let Some(game) = &game
        {
            let size = (format.width, format.height);
            let (node, input) = game.capture(size);
            let (outputs, curtain) = if let Some(mode) = format.curtain {
                // The game is captured in gamescope. Keep a separate virtual output for KWin
                // while its local outputs are disabled.
                let desk = DisplayLayout {
                    monitors: vec![VirtualMonitor {
                        x: 0,
                        y: 0,
                        pixel_width: 640,
                        pixel_height: 480,
                        scale_120: 120,
                    }],
                };
                let (_, _, _, outputs, curtain) = virtual_capture(epoch, &desk, Some(mode))?;
                (outputs, curtain)
            } else {
                (Vec::new(), None)
            };
            (
                Source::Node { id: node },
                OutputTarget {
                    generation: epoch,
                    gamescope: Some(input),
                    ..Default::default()
                },
                size,
                outputs,
                curtain,
            )
        } else if let Some(layout) = &format.layout {
            virtual_capture(epoch, layout, format.curtain)
                .context("could not create the KDE virtual display capture")?
        } else if let Some(window) = &self.window {
            let current =
                Window::read(&window.uuid)?.context("the shared KWin window is unavailable")?;
            (
                Source::Window { uuid: current.uuid },
                OutputTarget::default(),
                current.size,
                Vec::new(),
                None,
            )
        } else {
            let name = self.output.clone();
            let target = OutputTarget {
                name: name.clone(),
                map: layout::query(&name)?.or(Some(self.map)),
                mirrored: true,
                generation: epoch,
                ..Default::default()
            };
            (
                Source::Output { name: Some(name) },
                target,
                self.size,
                Vec::new(),
                None,
            )
        };
        let cfg = VideoConfig {
            source,
            cursor: if game.is_some() || self.window.is_some() {
                CursorMode::Hidden
            } else {
                CursorMode::Embedded
            },
            encoder: EncoderConfig {
                codec: format.codec,
                width: format.width,
                height: format.height,
                fps: format.fps,
                bitrate_kbps: bitrate,
                ten_bit: format.color.bit_depth() == 10,
                hdr_metadata: format.hdr_metadata.clone(),
                color: format.color,
                render_node: self.render_node.clone(),
                rc_mode: "VBR".into(),
            },
            force_idr: force_idr.clone(),
        };
        let sink_service = Arc::downgrade(&service);
        let sink = move |f: crate::video::EncodedFrame| {
            tracing::trace!(
                target: "streetlight::encode",
                encode_us = f.encode_us,
                capture_to_encoded_us = f.encoded_us.checked_sub(f.capture_us),
                keyframe = f.keyframe,
                "encoded access unit"
            );
            if let Some(s) = sink_service.upgrade() {
                s.video_with_origin(epoch, f.data, f.keyframe, f.capture_us as u32, f.origin);
            }
        };
        let video = Arc::new(
            VideoPipeline::start_desktop(cfg, capture_size, sink)
                .context("capture or encoding did not start")?,
        );

        let audio = if format.audio {
            let pcm_service = Arc::downgrade(&service);
            let layout = streetlight_proto::audio::Layout::from_channels(format.audio_channels)
                .context("invalid negotiated PipeWire layout")?;
            match AudioCapture::start_pcm_layout(layout, move |samples, _| {
                if let Some(s) = pcm_service.upgrade() {
                    s.pcm(epoch, samples);
                }
            }) {
                Ok(a) => Some(a),
                Err(e) => {
                    tracing::warn!("no audio: {e:#}");
                    None
                }
            }
        } else {
            None
        };

        // Follow the service's bitrate and keyframe requests.
        let game = game.map(|game| Arc::new(Mutex::new(game)));
        let running = Arc::new(AtomicBool::new(true));
        let curtain = curtain.map(|curtain| Arc::new(Mutex::new(curtain)));
        let controls = {
            let input = self.input.clone();
            let game = game.clone();
            let window = self.window.clone();
            let curtain = curtain.clone();
            let (running, video, service) =
                (running.clone(), video.clone(), Arc::downgrade(&service));
            std::thread::Builder::new()
                .name("sl-controls".into())
                .spawn(move || {
                    let mut last_curtain_check = Instant::now();
                    let mut last_window_check = Instant::now();
                    while running.load(Ordering::Relaxed) {
                        let Some(service) = service.upgrade() else {
                            break;
                        };
                        let Some(c) = service.video_controls(epoch) else {
                            break;
                        };
                        if game
                            .as_ref()
                            .is_some_and(|game| !game.lock().unwrap().running())
                            && service.disconnect_viewer_epoch(epoch, b"gamescope exited")
                        {
                            break;
                        }
                        if let Some(window) = &window
                            && last_window_check.elapsed() >= Duration::from_millis(750)
                        {
                            last_window_check = Instant::now();
                            if !Window::read(&window.uuid).is_ok_and(|state| state.is_some())
                                && service.disconnect_viewer_epoch(
                                    epoch,
                                    b"shared window closed or no longer shareable",
                                )
                            {
                                break;
                            }
                        }
                        if let Some(curtain) = &curtain
                            && last_curtain_check.elapsed() >= Duration::from_millis(350)
                        {
                            last_curtain_check = Instant::now();
                            let result = curtain.lock().unwrap().refresh();
                            if let Err(error) = result {
                                tracing::warn!(%error, "curtain mode could not be maintained");
                                if service
                                    .disconnect_viewer_epoch(epoch, b"curtain mode failed")
                                {
                                    break;
                                }
                            }
                        }
                        video.set_bitrate(c.bitrate_kbps);
                        video.set_fps_limit(c.fps);
                        if c.keyframe {
                            video.request_idr();
                        }
                        let (rumble, delay) = {
                            let mut input = input.lock().unwrap();
                            if input.held.has_pads() {
                                (
                                    input
                                        .injector
                                        .as_mut()
                                        .map_or_else(Vec::new, Injector::take_rumble),
                                    3,
                                )
                            } else {
                                (Vec::new(), 5)
                            }
                        };
                        for effect in rumble {
                            service.gamepad_rumble(
                                epoch,
                                effect.id,
                                effect.low,
                                effect.high,
                                effect.duration_ms,
                            );
                        }
                        std::thread::sleep(Duration::from_millis(delay));
                    }
                })?
        };
        Ok(Session {
            epoch,
            video,
            _audio: audio,
            target,
            _curtain: curtain,
            _virtual_outputs: virtual_outputs,
            game,
            running,
            controls: Some(controls),
        })
    }

    fn begin(
        &self,
        epoch: u64,
        format: &StreamFormat,
        game: Option<Game>,
    ) -> Result<(), String> {
        let previous = self.session.lock().unwrap().take();
        self.release_input();
        drop(previous);
        let session = self
            .start_session(epoch, format, game)
            .map_err(|e| format!("{e:#}"))?;
        tracing::info!(epoch, path = session.game.as_ref().map(|game| game.lock().unwrap().path()).unwrap_or("KWin"),
            output = %self.output, ?format, "capture started");
        *self.input.lock().unwrap().target.lock().unwrap() = session.target.clone();
        *self.session.lock().unwrap() = Some(session);
        Ok(())
    }

    /// The KWin virtual output the current stream created, without KWin's `Virtual-` prefix, as
    /// the web status reports it for scripts that place a test window on it.
    pub fn virtual_output(&self) -> Option<String> {
        let session = self.session.lock().unwrap();
        session.as_ref()?.target.name.strip_prefix("Virtual-").map(str::to_owned)
    }

    fn release_input(&self) {
        self.input.lock().unwrap().release();
    }
}

#[allow(clippy::type_complexity)]
fn virtual_capture(
    epoch: u64,
    requested: &DisplayLayout,
    mode: Option<CurtainMode>,
) -> Result<(
    Source,
    OutputTarget,
    (u32, u32),
    Vec<ScreencastHandle>,
    Option<Curtain>,
)> {
    let bounds = requested
        .bounds()
        .context("invalid virtual monitor geometry")?;
    let existing = layout::inventory()?;
    let neighbor = existing
        .displays
        .iter()
        .max_by_key(|d| i64::from(d.x) + i64::from(d.width));
    let x = if mode.is_some() {
        0
    } else {
        neighbor.map_or(0, |d| i64::from(d.x) + i64::from(d.width))
    };
    let y = if mode.is_some() {
        0
    } else {
        neighbor.map_or(0, |d| i64::from(d.y.max(0)))
    };
    let mut outputs = Vec::new();
    let mut expected = Vec::new();
    let mut arrange = std::process::Command::new("kscreen-doctor");
    for (index, monitor) in requested.monitors.iter().enumerate() {
        let name = format!("streetlight-{epoch:016x}-{index}");
        let id = format!("Virtual-{name}");
        let rect = monitor.logical_rect().context("invalid virtual monitor")?;
        outputs.push(virtual_output::start(
            Source::Virtual {
                name,
                width: rect.width,
                height: rect.height,
                scale: monitor.scale(),
            },
            CursorMode::Hidden,
        )?);
        layout::wait_for(&id, Duration::from_secs(2))
            .with_context(|| format!("KWin did not publish {id}"))?;
        let left = i32::try_from(x + i64::from(rect.x) - i64::from(bounds.x))?;
        let top = i32::try_from(y + i64::from(rect.y) - i64::from(bounds.y))?;
        arrange.arg(format!("output.{id}.scale.{}", monitor.scale()));
        arrange.arg(format!("output.{id}.position.{left},{top}"));
        expected.push((id, left, top, rect));
    }
    let curtain = if let Some(mode) = mode {
        let keep = expected.iter().map(|(id, ..)| id.clone()).collect();
        Some(Curtain::begin(mode, keep, &mut arrange)?)
    } else {
        curtain::command(&mut arrange)?;
        None
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let actual = layout::inventory()?;
        if expected
            .iter()
            .zip(&requested.monitors)
            .all(|((id, x, y, rect), monitor)| {
                actual.displays.iter().any(|d| {
                    d.id == *id
                        && d.x == *x
                        && d.y == *y
                        && d.width == rect.width
                        && d.height == rect.height
                        && d.pixel_width == monitor.pixel_width
                        && d.pixel_height == monitor.pixel_height
                })
            })
        {
            break;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "KWin did not apply the requested virtual monitor sizes, scales, and positions"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let first = &expected[0].0;
    let desktop = layout::query(first)?
        .context("virtual outputs disappeared")?
        .desktop;
    let output = Rect {
        x: i32::try_from(x)?,
        y: i32::try_from(y)?,
        w: i32::try_from(bounds.width)?,
        h: i32::try_from(bounds.height)?,
    };
    let scale = f64::from(requested.scale_120().context("no virtual displays")?) / 120.0;
    let source = if expected.len() == 1 {
        Source::Output {
            name: Some(first.clone()),
        }
    } else {
        Source::Region {
            rect: output,
            scale,
        }
    };
    let capture_size = if expected.len() == 1 {
        let monitor = requested.monitors[0];
        (monitor.pixel_width, monitor.pixel_height)
    } else {
        (
            (bounds.width as f64 * scale).round() as u32,
            (bounds.height as f64 * scale).round() as u32,
        )
    };
    let target = OutputTarget {
        name: if expected.len() == 1 {
            first.clone()
        } else {
            String::new()
        },
        map: Some(AbsMap { output, desktop }),
        generation: epoch,
        ..Default::default()
    };
    Ok((source, target, capture_size, outputs, curtain))
}

impl DesktopPlatform for Kde {
    fn supports_input_only(&self) -> bool {
        self.window.is_none()
    }

    fn start_input_only(&self, epoch: u64, _fingerprint: &str) -> Result<(), String> {
        let (name, map) = layout::mirror_target().map_err(|error| format!("{error:#}"))?;
        let mut input = self.input.lock().unwrap();
        input.release();
        *input.target.lock().unwrap() = OutputTarget {
            name,
            map: Some(map),
            mirrored: true,
            generation: epoch,
            ..Default::default()
        };
        if input.injector.is_none() {
            input.injector = Some(
                Injector::new(input.target.clone()).map_err(|error| format!("{error:#}"))?,
            );
            input.failed = None;
        }
        input.input_only = Some(epoch);
        Ok(())
    }

    fn input_only(&self, epoch: u64, event: InputEvent) {
        let mut input = self.input.lock().unwrap();
        if input.input_only == Some(epoch) {
            input.deliver(event);
        }
    }

    fn stop_input_only(&self, epoch: u64) {
        let mut input = self.input.lock().unwrap();
        if input.input_only == Some(epoch) {
            input.input_only = None;
            input.release();
        }
    }

    fn supports_curtain(&self) -> bool {
        self.can_arrange && self.window.is_none()
    }

    fn supports_apps(&self) -> bool {
        self.window.is_none()
    }

    fn app_details(&self) -> Vec<AppDetails> {
        if self.window.is_some() {
            return Vec::new();
        }
        let mut apps = super::steam::apps();
        apps.extend(configured_games().into_iter().map(|app| AppDetails {
            id: app.id,
            name: app.name,
            launch_uri: None,
            artwork_url: None,
        }));
        apps
    }

    fn app_capture_limits(&self, _: &AppDetails) -> Option<(u32, u32)> {
        Some((3840, 2160))
    }

    fn capture_path(&self) -> Option<&'static str> {
        self.session
            .lock()
            .unwrap()
            .as_ref()?
            .game
            .as_ref()
            .map(|game| game.lock().unwrap().path())
    }

    fn start_app(
        &self,
        epoch: u64,
        format: &StreamFormat,
        app: &AppDetails,
        allowed: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if self.window.is_some() {
            return Err("this server shares one window".into());
        }
        let game = start_game(app, format, allowed).map_err(|e| format!("{e:#}"))?;
        self.begin(epoch, format, Some(game))
    }

    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String> {
        self.begin(epoch, format, None)
    }

    fn stop(&self, epoch: u64) {
        let session = {
            let mut s = self.session.lock().unwrap();
            if s.as_ref().is_some_and(|s| s.epoch == epoch) {
                s.take()
            } else {
                None
            }
        };
        if let Some(session) = session {
            drop(session);
            self.release_input();
            tracing::info!(epoch, "capture stopped");
        }
    }

    fn accepts_gamepads(&self) -> bool {
        true
    }

    fn audio_channels(&self) -> u8 {
        AudioCapture::default_channels()
    }

    fn supports_h264_444(&self) -> bool {
        VideoPipeline::supports_h264_444()
    }

    fn virtual_display_limit(&self) -> Option<(u32, u32)> {
        (self.can_arrange && self.window.is_none())
            .then_some((MAX_LAYOUT_EDGE, MAX_LAYOUT_EDGE))
    }

    fn input(&self, epoch: u64, event: InputEvent) {
        let session = self.session.lock().unwrap();
        if !session
            .as_ref()
            .is_some_and(|s| s.epoch == epoch && s.video.alive.load(Ordering::Relaxed))
        {
            return;
        }
        self.input.lock().unwrap().deliver(event);
    }
}

impl Drop for Kde {
    fn drop(&mut self) {
        self.session.lock().unwrap().take();
        self.release_input();
    }
}
