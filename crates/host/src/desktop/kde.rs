//! The KDE platform, from xv's Linux backend (`xv-server/src/linux.rs`, XV-501).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crate::audio::AudioCapture;
use crate::capture::gamescope;
use crate::capture::layout::{self, AbsMap, Rect};
use crate::capture::virtual_output::{self, CursorMode, ScreencastHandle, Source};
use crate::config::{App, Compositor, Settings};
use crate::encode::{Encoder, EncoderConfig};
use crate::input::lock::LockKeys;
use crate::input::{GamescopeInput, Injector, OutputTarget, PadFeedback, SharedTarget};
use crate::app::RunningApp;
use crate::clipboard::DesktopClipboard;
use crate::placement::{self, Placement};
use crate::video::{VideoConfig, VideoPipeline};
use streetlight_host_core::desktop::{DesktopPlatform, LockKey, Service, StreamFormat};
use streetlight_host_core::history::VisitKind;
use streetlight_proto::control::{
    AppDetails, ClipboardAction, ClipboardReply, Codec, CurtainMode, DisplayInfo, DisplayList,
    DisplayTarget, InputEvent, WakeTarget,
};
use streetlight_proto::display_layout::{DisplayLayout, MAX_LAYOUT_EDGE, VirtualMonitor};
use streetlight_proto::video_caps::VideoProfile;

use super::awake::Awake;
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
    /// Viewers recording, shown on the desktop (DESK-15)
    notices: super::notice::Notices,
    notify_connections: AtomicBool,
    /// The PC's microphone while a viewer's is on (GAME-10)
    microphone: Mutex<Option<crate::audio::Microphone>>,
    lock: Arc<super::lock::Watch>,
    /// Typing on the lock screen, while a viewer does
    lock_keys: Arc<Mutex<Option<LockKeys>>>,
    /// `settings.lock_after_remote`
    lock_again: AtomicBool,
    output: String,
    /// The output's size in pixels.
    pub size: (u32, u32),
    render_node: String,
    can_arrange: bool,
    /// KWin takes any text (DESK-11)
    types_text: bool,
    window: Option<Window>,
    /// No desktop to share: games in gamescope alone (HOST-3, HOST-5)
    games_only: bool,
    /// `settings.embed_cursor`: show the cursor, in the picture or apart from it. Off hides it.
    embed_cursor: AtomicBool,
    rc_mode: Mutex<String>,
    clipboard: Option<DesktopClipboard>,
    service: OnceLock<Weak<Service>>,
    session: Mutex<Option<Session>>,
    input: Arc<Mutex<Input>>,
    /// A game whose stream stopped, kept running for `keep_game` so its viewer can come back.
    parked: Arc<Mutex<Option<Parked>>>,
    parkings: Arc<AtomicU64>,
    /// `settings.game_keepalive_secs`; zero quits a game with its stream.
    keep_game: Mutex<Duration>,
    /// A desktop stream's monitors, kept after its connection dropped (DESK-1).
    kept_desk: Arc<Mutex<Option<KeptDesk>>>,
    /// `settings.reconnect_grace_secs`; zero lets a dropped stream's monitors go at once.
    keep_desk: Mutex<Duration>,
}

/// What a desktop stream on monitors of its own was set up with, to keep them for its viewer.
struct DeskPlace {
    viewer: String,
    layout: DisplayLayout,
    curtain_mode: Option<CurtainMode>,
    fps: u32,
    source: Source,
    size: (u32, u32),
}

/// A desktop stream's monitors and curtain, kept after its connection dropped so that its
/// viewer comes back to its windows where they were, behind the same curtain (DESK-1).
struct KeptDesk {
    place: DeskPlace,
    target: OutputTarget,
    // The curtain gives the PC's monitors back before its own monitors go.
    curtain: Option<Arc<Curtain>>,
    outputs: VirtualMonitors,
    /// The PC stays awake for the viewer to come back (DESK-10)
    _awake: Awake,
    generation: u64,
}

impl DeskPlace {
    /// Whether a stream in `format` is this place's viewer coming back to the same monitors.
    fn fits(&self, format: &StreamFormat) -> bool {
        self.same_viewer(format) && format.layout.as_ref() == Some(&self.layout)
    }

    /// Whether a stream in `format` is this place's viewer coming back to its one monitor at
    /// another size, as a turned tablet would: the monitor can be resized for it (DESK-2).
    fn fits_resized(&self, format: &StreamFormat) -> bool {
        let one = |layout: &DisplayLayout| match layout.monitors[..] { [monitor] => Some(monitor.scale_120), _ => None };
        self.same_viewer(format)
            && one(&self.layout).is_some()
            && format.layout.as_ref().and_then(one) == one(&self.layout)
    }

    fn same_viewer(&self, format: &StreamFormat) -> bool {
        !self.viewer.is_empty()
            && self.viewer == format.viewer
            && format.curtain == self.curtain_mode
            && format.fps == self.fps
    }
}

impl KeptDesk {
    /// Gives the one monitor `format`'s size, windows and all (DESK-2).
    fn reshape(&mut self, format: &StreamFormat) -> Result<()> {
        let id = self.target.name.clone();
        self.outputs.set_mode(&id, (format.width, format.height), format.fps)?;
        self.target.map = Some(layout::query(&id)?.context("the stream's monitor is gone")?);
        self.place.layout = format.layout.clone().context("no layout")?;
        self.place.size = (format.width, format.height);
        Ok(())
    }
}

struct Parked {
    id: String,
    /// The picture size the game was started at; a resume must ask for the same.
    size: (u32, u32),
    game: Arc<Mutex<Game>>,
    until: Instant,
    generation: u64,
}

struct Session {
    epoch: u64,
    video: Arc<VideoPipeline>,
    _audio: Option<AudioCapture>,
    target: OutputTarget,
    // Restore the displays before destroying the virtual output that was keeping KWin active.
    /// A KWin app the stream launched, stopped before its monitor goes if it asked to be, and
    /// the script putting its windows on the stream's monitor
    app: Option<RunningApp>,
    _placement: Option<Placement>,
    curtain: Option<Arc<Curtain>>,
    virtual_outputs: VirtualMonitors,
    /// The PC stays awake while this lives (DESK-10)
    _awake: Awake,
    /// For a desktop stream on monitors of its own: what to keep if its connection drops
    desk: Option<DeskPlace>,
    game: Option<Arc<Mutex<Game>>>,
    /// The game's app id and size, when this stream is a game. Cleared when a viewer quits it,
    /// so the stop that follows doesn't keep it.
    game_app: Option<(String, (u32, u32))>,
    running: Arc<AtomicBool>,
    controls: Option<std::thread::JoinHandle<()>>,
}

/// Remote input is dropped while this lives: see [`Kde::hold_input`].
pub struct InputHold(Arc<Mutex<Input>>);

fn hold(input: &Arc<Mutex<Input>>) -> Option<InputHold> {
    let mut held = input.lock().unwrap();
    if held.held_by_picker {
        return None;
    }
    held.held_by_picker = true;
    held.release();
    held.injector = None;
    Some(InputHold(input.clone()))
}

impl Drop for InputHold {
    fn drop(&mut self) {
        self.0.lock().unwrap().held_by_picker = false;
    }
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
                    pointer: Default::default(),
                },
            ),
            Game::Steam(game) => (
                game.node_id,
                GamescopeInput {
                    ei_socket: game.ei_socket.clone(),
                    app_size: size,
                    pointer: Default::default(),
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

/// The apps in `settings.json` with a command to run, read for each request so edits apply at
/// once.
fn stored_settings() -> Option<Settings> {
    let path = crate::config::config_dir().join("settings.json");
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
}

/// Whether a viewer with more speakers than the PC may get a temporary sink to match (GAME-9).
fn surround_sink() -> bool {
    stored_settings().is_none_or(|settings| settings.surround_sink)
}

/// Whether the desktop's sound plays on the viewer only (DESK-9). A privacy screen has it anyway.
fn private_audio() -> bool {
    stored_settings().is_some_and(|settings| settings.private_audio)
}

fn configured_apps(compositor: Compositor) -> Vec<App> {
    stored_settings()
        .into_iter()
        .flat_map(|settings| settings.apps)
        .filter(|app| {
            !app.id.is_empty()
                && app.id != "desktop"
                && !app.id.starts_with("steam:")
                && app.command.is_some()
                && app.compositor == compositor
        })
        .collect()
}

fn configured_games() -> Vec<App> {
    configured_apps(Compositor::Gamescope)
}

/// Apps that open windows on the KWin desktop. They run on the stream's own monitor when it
/// has one, with their windows placed there.
fn kwin_apps() -> Vec<App> {
    configured_apps(Compositor::Kwin)
}

#[derive(Debug, PartialEq)]
enum Admit {
    Pass,
    Drop,
    /// Let go of everything held: the mirrored display is gone until it is mapped again.
    Release,
}

/// Whether remote input reaches the desktop. For All, the gaps between screens are not part of
/// it: a press or scroll counts only after the pointer last landed on a screen, and relative
/// motion and touch, which can't be checked, are dropped.
fn admit(target: &OutputTarget, on_screen: &mut bool, event: &InputEvent) -> Admit {
    if target.mirrored && target.map.is_none() {
        return Admit::Release;
    }
    let Some(map) = target.map.filter(|_| !target.regions.is_empty()) else {
        return Admit::Pass;
    };
    match *event {
        InputEvent::MouseAbs { x, y } => {
            *on_screen = target.regions.iter().any(|r| map.contains(*r, x, y));
            if *on_screen { Admit::Pass } else { Admit::Drop }
        }
        InputEvent::MouseButton { down: true, .. } | InputEvent::Scroll { .. } if !*on_screen => {
            Admit::Drop
        }
        InputEvent::Touch { .. } | InputEvent::Pen(_) | InputEvent::MouseMove { .. } => Admit::Drop,
        _ => Admit::Pass,
    }
}

fn is_press(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::Key { down: true, .. }
            | InputEvent::Text(_)
            | InputEvent::MouseButton { down: true, .. }
            | InputEvent::Touch { phase: streetlight_proto::control::TouchPhase::Down, .. }
    )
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
    } else if let Some(spec) = super::library::command(&app.id) {
        spec.map_err(anyhow::Error::msg)?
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
    /// The person at the host has a file picker open.
    held_by_picker: bool,
    /// For All: the pointer is on a screen, not in a gap between screens.
    on_screen: bool,
}

impl Input {
    fn deliver(&mut self, event: InputEvent) {
        if self.held_by_picker {
            return;
        }
        let admit = admit(&self.target.lock().unwrap(), &mut self.on_screen, &event);
        match admit {
            Admit::Pass => {}
            Admit::Drop => return,
            Admit::Release => {
                self.release();
                self.injector = None;
                return;
            }
        }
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
            // A press means the stream's monitor should have the focus.
            if is_press(&event) {
                placement::focus();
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
        std::env::var_os("WAYLAND_DISPLAY").context("no Wayland session here (WAYLAND_DISPLAY is not set); run `streetlight-host serve` inside the KDE session")?;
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
            notices: Default::default(),
            notify_connections: Default::default(),
            microphone: Mutex::new(None),
            lock: super::lock::Watch::start(),
            lock_keys: Default::default(),
            lock_again: AtomicBool::new(true),
            output,
            size: (size.0 & !1, size.1 & !1),
            render_node: render_node.into(),
            can_arrange: std::env::var_os("PATH").is_some_and(|path| {
                std::env::split_paths(&path).any(|dir| dir.join("kscreen-doctor").is_file())
            }),
            types_text: false,
            window: None,
            games_only: false,
            embed_cursor: AtomicBool::new(true),
            rc_mode: Mutex::new("VBR".into()),
            clipboard: None,
            service: OnceLock::new(),
            session: Mutex::new(None),
            input: Arc::new(Mutex::new(Input::default())),
            parked: Arc::new(Mutex::new(None)),
            parkings: Arc::new(AtomicU64::new(0)),
            keep_game: Mutex::new(Duration::from_secs(300)),
            kept_desk: Arc::new(Mutex::new(None)),
            keep_desk: Mutex::new(Duration::from_secs(90)),
        })
    }

    /// A host of games in gamescope alone. It needs no KDE, and no desktop at all: PipeWire and the
    /// GPU are enough (HOST-3, HOST-5). There is no lock screen to ask, as nothing of a desktop shows.
    pub fn games(render_node: &str) -> Result<Self> {
        anyhow::ensure!(std::path::Path::new(render_node).exists(), "no GPU render node at {render_node}");
        anyhow::ensure!(gamescope::installed(), "gamescope is not installed");
        Ok(Self {
            notices: Default::default(),
            notify_connections: Default::default(),
            microphone: Mutex::new(None),
            lock: super::lock::Watch::never(),
            lock_keys: Default::default(),
            lock_again: AtomicBool::new(false),
            output: String::new(),
            size: (1920, 1080),
            render_node: render_node.into(),
            can_arrange: false,
            types_text: false,
            window: None,
            games_only: true,
            embed_cursor: AtomicBool::new(false),
            rc_mode: Mutex::new("VBR".into()),
            clipboard: None,
            service: OnceLock::new(),
            session: Mutex::new(None),
            input: Arc::new(Mutex::new(Input::default())),
            parked: Arc::new(Mutex::new(None)),
            parkings: Arc::new(AtomicU64::new(0)),
            keep_game: Mutex::new(Duration::from_secs(300)),
            kept_desk: Arc::new(Mutex::new(None)),
            keep_desk: Mutex::new(Duration::from_secs(90)),
        })
    }

    /// Whether there is a whole desktop to share.
    fn desktop(&self) -> bool { self.window.is_none() && !self.games_only }

    /// Applies the host's settings and finds the clipboard tools.
    pub fn configure(mut self, settings: &Settings) -> Self {
        self.apply(settings);
        if self.games_only { return self; }
        self.clipboard = DesktopClipboard::probe();
        self.types_text = match crate::input::text::TextSender::connect() {
            Ok(_) => true,
            Err(error) => { tracing::info!("viewers can type only what is on their keyboards: {error:#}"); false }
        };
        self
    }

    /// The settings that apply from the next stream: the cursor and the rate control.
    pub fn apply(&self, settings: &Settings) {
        self.embed_cursor.store(settings.embed_cursor, Ordering::Relaxed);
        *self.rc_mode.lock().unwrap() = settings.rc_mode.clone();
        self.lock_again.store(settings.lock_after_remote, Ordering::Relaxed);
        self.notify_connections.store(settings.notify_connections, Ordering::Relaxed);
        *self.keep_game.lock().unwrap() = Duration::from_secs(settings.game_keepalive_secs.into());
        *self.keep_desk.lock().unwrap() = Duration::from_secs(settings.reconnect_grace_secs.into());
    }

    /// Keeps a dropped desktop stream's monitors and curtain for its viewer to come back to,
    /// and lets them go when the time is up. Not for games (kept by [`Self::park`]) or apps.
    fn keep_desk(&self, session: &mut Session) {
        let keep = *self.keep_desk.lock().unwrap();
        if keep.is_zero() || session.game.is_some() || session.app.is_some() {
            return;
        }
        if session.curtain.as_ref().is_some_and(|curtain| curtain.released()) {
            return;
        }
        let Some(place) = session.desk.take() else { return };
        // The controls thread holds the curtain too: stop it first.
        session.running.store(false, Ordering::Relaxed);
        if let Some(thread) = session.controls.take() {
            let _ = thread.join();
        }
        let generation = self.parkings.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::info!(seconds = keep.as_secs(), monitors = place.layout.monitors.len(),
            "the viewer dropped out: keeping its monitors and windows for it");
        let desk = KeptDesk {
            place,
            target: session.target.clone(),
            curtain: session.curtain.take(),
            outputs: std::mem::take(&mut session.virtual_outputs),
            _awake: Awake::hold(),
            generation,
        };
        let old = self.kept_desk.lock().unwrap().replace(desk);
        drop(old);
        let kept = self.kept_desk.clone();
        std::thread::Builder::new()
            .name("sl-kept-desk".into())
            .spawn(move || {
                std::thread::sleep(keep);
                let mut slot = kept.lock().unwrap();
                if slot.as_ref().is_some_and(|desk| desk.generation == generation) {
                    let expired = slot.take();
                    drop(slot);
                    tracing::info!("letting the dropped stream's monitors go: its viewer did not come back");
                    drop(expired);
                }
            })
            .ok();
    }

    /// Ends stream `epoch`, keeping its game for a while, and its monitors too when its
    /// connection dropped (`lost`).
    fn end(&self, epoch: u64, lost: bool) {
        let session = {
            let mut s = self.session.lock().unwrap();
            if s.as_ref().is_some_and(|s| s.epoch == epoch) {
                s.take()
            } else {
                None
            }
        };
        if let Some(mut session) = session {
            if lost {
                self.keep_desk(&mut session);
            }
            self.park(&mut session);
            drop(session);
            self.release_input();
            tracing::info!(epoch, "capture stopped");
        }
    }

    /// Lets kept monitors go: for the host shutting down. Nothing would be left to reach them.
    pub fn release_kept_desk(&self) {
        if self.kept_desk.lock().unwrap().take().is_some() {
            tracing::info!("letting the dropped stream's monitors go: the host is stopping");
        }
    }

    /// Keeps the stopped session's game running, if it still runs and games are kept, and quits
    /// it when its time is up. A parked game already there is quit: there is one at a time.
    fn park(&self, session: &mut Session) {
        // The controls thread holds the game too: stop it first.
        session.running.store(false, Ordering::Relaxed);
        if let Some(thread) = session.controls.take() {
            let _ = thread.join();
        }
        let keep = *self.keep_game.lock().unwrap();
        let (Some(game), Some((id, size))) = (session.game.take(), session.game_app.take()) else {
            return;
        };
        if keep.is_zero() || !game.lock().unwrap().running() {
            return;
        }
        let generation = self.parkings.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::info!(app = %id, seconds = keep.as_secs(), "keeping the game running for its viewer");
        let old = self.parked.lock().unwrap().replace(Parked { id, size, game, until: Instant::now() + keep, generation });
        drop(old);
        let parked = self.parked.clone();
        std::thread::Builder::new()
            .name("sl-parked-game".into())
            .spawn(move || {
                std::thread::sleep(keep);
                let mut slot = parked.lock().unwrap();
                if slot.as_ref().is_some_and(|parked| parked.generation == generation) {
                    let expired = slot.take();
                    drop(slot);
                    tracing::info!(app = expired.as_ref().map(|p| p.id.as_str()), "quitting the kept game: nobody came back for it");
                    drop(expired);
                }
            })
            .ok();
    }

    /// Quits a kept game: for the host shutting down, after its streams have stopped. Nothing
    /// would be left to reach it.
    pub fn quit_kept_game(&self) {
        let parked = self.parked.lock().unwrap().take();
        if let Some(parked) = parked {
            tracing::info!(app = %parked.id, "quitting the kept game: the host is stopping");
        }
    }

    /// The parked game, taken out to stream again if it is `id` at `size` and still running.
    /// Any other parked game is quit: starting a different one switches games.
    fn unpark(&self, id: &str, size: (u32, u32)) -> Option<Arc<Mutex<Game>>> {
        let parked = self.parked.lock().unwrap().take()?;
        if parked.id == id && parked.size == size && parked.game.lock().unwrap().running() {
            tracing::info!(app = id, "resuming the kept game");
            return Some(parked.game);
        }
        tracing::info!(app = %parked.id, "quitting the kept game for another start");
        None
    }

    /// For the person at the host using a file picker: lets go of all remote input held down and
    /// drops remote input until the guard is dropped. Waits for input being delivered; `None`
    /// while another picker holds it.
    pub fn hold_input(&self) -> Option<InputHold> {
        hold(&self.input)
    }

    /// The app this stream launched: its id, its process group and whether it still runs.
    pub fn app(&self) -> Option<(String, u32, bool)> {
        let mut session = self.session.lock().unwrap();
        let app = session.as_mut()?.app.as_mut()?;
        Some((app.id.clone(), app.pid, app.running()))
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
        let (service, input, keys) = (Arc::downgrade(service), self.input.clone(), self.lock_keys.clone());
        self.lock.on_change(move |locked| {
            // Keys held on the desktop aren't held on the lock screen, nor the other way round.
            if locked { input.lock().unwrap().release(); } else { *keys.lock().unwrap() = None; }
            if let Some(service) = service.upgrade() { service.lock_changed(); }
        });
    }

    fn service(&self) -> Option<Arc<Service>> {
        self.service.get().and_then(Weak::upgrade)
    }

    fn start_session(
        &self,
        epoch: u64,
        format: &StreamFormat,
        game: Option<(Arc<Mutex<Game>>, String)>,
        kept: Option<KeptDesk>,
    ) -> Result<Session> {
        let service = self.service().context("server is shutting down")?;
        let bitrate = service
            .video_controls(epoch)
            .map_or(20_000, |c| c.bitrate_kbps);
        let force_idr = Arc::new(AtomicBool::new(true));
        // For All: the layout the stream was set up for. A change ends it.
        let mut watched = None;
        let game_app = game.as_ref().map(|(_, id)| (id.clone(), (format.width, format.height)));
        let game = game.map(|(game, _)| game);
        let mut desk_place = None;
        let (source, target, capture_size, virtual_outputs, curtain) = if let Some(game) = &game
        {
            let size = (format.width, format.height);
            let (node, input) = game.lock().unwrap().capture(size);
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
                let (_, _, _, outputs, curtain) = virtual_capture(epoch, &desk, Some(mode), true, 60)?;
                (outputs, curtain.map(|curtain| Arc::new(curtain)))
            } else {
                (VirtualMonitors::default(), None)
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
        } else if let Some(desk) = kept {
            let KeptDesk { place, target, curtain, outputs, .. } = desk;
            let target = OutputTarget { generation: epoch, ..target };
            let (source, size) = (place.source.clone(), place.size);
            desk_place = Some(place);
            (source, target, size, outputs, curtain)
        } else if let Some(layout) = &format.layout {
            let (source, target, size, outputs, curtain) = virtual_capture(epoch, layout, format.curtain, self.can_arrange, format.fps)
                .context("could not create the KDE virtual display capture")?;
            desk_place = Some(DeskPlace { viewer: format.viewer.clone(), layout: layout.clone(), curtain_mode: format.curtain,
                fps: format.fps, source: source.clone(), size });
            (source, target, size, outputs, curtain.map(|curtain| Arc::new(curtain)))
        } else if let Some(window) = &self.window {
            let current =
                Window::read(&window.uuid)?.context("the shared KWin window is unavailable")?;
            (
                Source::Window { uuid: current.uuid },
                OutputTarget::default(),
                current.size,
                VirtualMonitors::default(),
                None,
            )
        } else {
            let (source, target, size, list) = mirror(epoch, format, &self.output)?;
            watched = list;
            (source, target, size, VirtualMonitors::default(), None)
        };
        let cfg = VideoConfig {
            source,
            cursor: if format.cursor_metadata {
                CursorMode::Metadata
            } else if game.is_some() || self.window.is_some() || !self.embed_cursor.load(Ordering::Relaxed) {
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
                rc_mode: self.rc_mode.lock().unwrap().clone(),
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

        // The sound of a private stream leaves the PC's speakers even when the viewer takes none.
        let private = private_audio() || format.curtain.is_some();
        let audio = if format.audio || private {
            let wanted = format.audio;
            let pcm_service = Arc::downgrade(&service);
            let layout = streetlight_proto::audio::Layout::from_channels(if wanted { format.audio_channels } else { 2 })
                .context("invalid negotiated PipeWire layout")?;
            match AudioCapture::start_pcm_surround(layout, surround_sink(), private, move |samples, _| {
                if wanted && let Some(s) = pcm_service.upgrade() {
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
        let running = Arc::new(AtomicBool::new(true));
        let controls = {
            let input = self.input.clone();
            let game = game.clone();
            let window = self.window.clone();
            let curtain = curtain.clone();
            let (running, video, service) =
                (running.clone(), video.clone(), Arc::downgrade(&service));
            let cursor_metadata = format.cursor_metadata;
            // A game in gamescope has no pointer in its picture: viewers draw this one (G5).
            let mut drawn = target.gamescope.as_ref().map(|g| (g.pointer.clone(), crate::input::DrawnCursor::new((format.width, format.height))));
            // One KWin output, mirrored or ours: absolute input follows it when it moves.
            let followed = (game.is_none() && !target.name.is_empty() && target.regions.is_empty())
                .then(|| target.name.clone());
            // KScreen may reset a new monitor's scale, or KWin move it, just after it appears:
            // put one virtual monitor of ours back beside the others, a few times at most.
            let mut arrange = match (&format.layout, &followed) {
                (Some(layout), Some(name)) if game.is_none() && format.curtain.is_none() && self.can_arrange
                    && let [monitor] = layout.monitors[..]
                    && let Some(rect) = monitor.logical_rect() =>
                {
                    Some((name.clone(), (rect.width as i32, rect.height as i32), monitor.scale()))
                }
                _ => None,
            };
            let mut arrangements = 0;
            std::thread::Builder::new()
                .name("sl-controls".into())
                .spawn(move || {
                    let mut last_curtain_check = Instant::now();
                    let mut last_window_check = Instant::now();
                    let mut last_layout_check = Instant::now();
                    let mut cursor_sent = None;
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
                            let result = curtain.refresh();
                            if let Err(error) = result {
                                tracing::warn!("the privacy screen ended: {error:#}");
                                let reason = if curtain.released() { curtain::ENDED_AT_PC } else { "the privacy screen failed" };
                                if service
                                    .disconnect_viewer_epoch(epoch, reason.as_bytes())
                                {
                                    break;
                                }
                            }
                        }
                        if cursor_metadata {
                            let snapshot = match &mut drawn {
                                Some((pointer, cursor)) => cursor.follow(&pointer.lock().unwrap(), Instant::now()),
                                None => video.cursor.lock().unwrap().clone(),
                            };
                            let sent = (snapshot.position.serial, snapshot.bitmap.as_ref().map(|b| b.id));
                            if cursor_sent != Some(sent) {
                                cursor_sent = Some(sent);
                                service.cursor(epoch, snapshot);
                            }
                        }
                        if last_layout_check.elapsed() >= Duration::from_secs(1) {
                            last_layout_check = Instant::now();
                            let changed = watched.as_ref().is_some_and(|list| {
                                layout::inventory().is_ok_and(|now| now != *list)
                            });
                            if let Some((name, size, scale)) = &arrange {
                                match layout::arrange(name, *size, *scale) {
                                    Ok(true) => arrangements += 1,
                                    Ok(false) => {}
                                    Err(error) => {
                                        tracing::warn!("arranging {name}: {error:#}");
                                        arrangements = 5;
                                    }
                                }
                                if arrangements >= 5 {
                                    arrange = None;
                                }
                            }
                            let gone = !changed
                                && followed.as_ref().is_some_and(|name| !follow(&input, name));
                            if (changed || gone)
                                && service.disconnect_viewer_epoch(
                                    epoch,
                                    b"display layout changed; reconnect to select an available display",
                                )
                            {
                                break;
                            }
                        }
                        video.set_bitrate(c.bitrate_kbps);
                        video.set_fps_limit(c.fps);
                        if c.keyframe {
                            video.request_idr();
                        }
                        let (feedback, delay) = {
                            let mut input = input.lock().unwrap();
                            if input.held.has_pads() {
                                (
                                    input
                                        .injector
                                        .as_mut()
                                        .map_or_else(Vec::new, Injector::take_feedback),
                                    3,
                                )
                            } else {
                                (Vec::new(), 5)
                            }
                        };
                        for item in feedback {
                            match item {
                                PadFeedback::Rumble(effect) => {
                                    service.gamepad_rumble(
                                        epoch,
                                        effect.id,
                                        effect.low,
                                        effect.high,
                                        effect.duration_ms,
                                    );
                                }
                                PadFeedback::Light(light) => {
                                    service.gamepad_light(epoch, light.id, light.rgb, light.player);
                                }
                            }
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
            curtain,
            virtual_outputs,
            _awake: Awake::hold(),
            desk: desk_place,
            game,
            game_app,
            app: None,
            _placement: None,
            running,
            controls: Some(controls),
        })
    }

    fn begin(
        &self,
        epoch: u64,
        format: &StreamFormat,
        game: Option<(Arc<Mutex<Game>>, String)>,
    ) -> Result<(), String> {
        let previous = self.session.lock().unwrap().take();
        self.release_input();
        drop(previous);
        // Monitors kept for a viewer that dropped out: back to it, or gone before new ones come.
        let mut kept = self.kept_desk.lock().unwrap().take()
            .filter(|desk| !desk.curtain.as_ref().is_some_and(|curtain| curtain.released()))
            .filter(|desk| game.is_none() && (desk.place.fits(format) || desk.place.fits_resized(format)));
        if let Some(desk) = &mut kept && !desk.place.fits(format)
            && let Err(error) = desk.reshape(format)
        {
            tracing::warn!("the kept monitor could not take the viewer's new size: {error:#}");
            kept = None;
        }
        if let Some(desk) = &kept {
            tracing::info!(monitors = desk.place.layout.monitors.len(), "the viewer is back: its kept monitors and windows");
        }
        let session = self
            .start_session(epoch, format, game, kept)
            .map_err(|e| format!("{e:#}"))?;
        tracing::info!(epoch, path = session.game.as_ref().map(|game| game.lock().unwrap().path()).unwrap_or("KWin"),
            output = %self.output, ?format, "capture started");
        *self.input.lock().unwrap().target.lock().unwrap() = session.target.clone();
        *self.session.lock().unwrap() = Some(session);
        Ok(())
    }

    /// Gives stream `old_epoch`'s own monitor `format`'s size and goes on as `epoch` on the same
    /// monitor, so its windows stay where they are (DESK-2). If KWin refuses the size, the stream
    /// goes on at `previous` (false).
    fn resize(&self, old_epoch: u64, epoch: u64, format: &StreamFormat, previous: &StreamFormat) -> Result<bool, String> {
        let session = self.session.lock().unwrap().take_if(|s| s.epoch == old_epoch);
        let mut session = session.ok_or("the stream ended")?;
        let place = session.desk.take()
            .filter(|place| place.layout.monitors.len() == 1 && session.game.is_none() && session.app.is_none());
        let Some(place) = place else {
            return Err("only a desktop on a monitor of its own can be resized".into());
        };
        // The controls thread holds the curtain too: stop it first.
        session.running.store(false, Ordering::Relaxed);
        if let Some(thread) = session.controls.take() {
            let _ = thread.join();
        }
        let mut desk = KeptDesk {
            place,
            target: session.target.clone(),
            curtain: session.curtain.take(),
            outputs: std::mem::take(&mut session.virtual_outputs),
            _awake: Awake::hold(),
            generation: 0,
        };
        drop(session);
        self.release_input();
        let (format, changed) = match desk.reshape(format) {
            Ok(()) => (format, true),
            Err(error) => {
                tracing::warn!(width = format.width, height = format.height, "KWin did not resize the stream's monitor: {error:#}");
                desk.reshape(previous)
                    .map_err(|e| format!("the stream's monitor could not be resized ({error:#}), nor put back ({e:#})"))?;
                (previous, false)
            }
        };
        let session = self.start_session(epoch, format, None, Some(desk)).map_err(|e| format!("{e:#}"))?;
        tracing::info!(epoch, width = format.width, height = format.height, "the stream's monitor resized");
        *self.input.lock().unwrap().target.lock().unwrap() = session.target.clone();
        *self.session.lock().unwrap() = Some(session);
        Ok(changed)
    }

    /// The KWin virtual output the current stream created, without KWin's `Virtual-` prefix, as
    /// the web status reports it for scripts that place a test window on it.
    pub fn virtual_output(&self) -> Option<String> {
        let session = self.session.lock().unwrap();
        session.as_ref()?.target.name.strip_prefix("Virtual-").map(str::to_owned)
    }

    /// Runs a KWin app for the stream `epoch`, on the stream's own monitor when it has one (with
    /// its windows placed there) and wherever KWin puts it when mirroring.
    fn launch(&self, epoch: u64, format: &StreamFormat, app: &App) -> Result<()> {
        let mut session = self.session.lock().unwrap();
        let session = session
            .as_mut()
            .filter(|s| s.epoch == epoch)
            .context("the stream ended")?;
        let ours = !session.target.mirrored && !session.target.name.is_empty();
        let output = if ours { session.target.name.clone() } else { String::new() };
        if ours {
            // Before the app starts, so its first window is caught
            match Placement::start(&output) {
                Ok(placement) => session._placement = Some(placement),
                Err(e) => tracing::warn!("app windows won't follow the stream: {e:#}"),
            }
        }
        session.app = RunningApp::launch(app, &output, format.width, format.height)?;
        Ok(())
    }

    /// The apps that open on the desktop, if there is one.
    fn kwin_apps(&self) -> Vec<App> { if self.games_only { Vec::new() } else { kwin_apps() } }

    fn release_input(&self) {
        self.input.lock().unwrap().release();
    }
}

/// Mirrors the selected displays (the first output when none is named): one monitor at its
/// pixel size, or All as a region of the desktop. Returns the layout to watch for All.
#[allow(clippy::type_complexity)]
fn mirror(
    epoch: u64,
    format: &StreamFormat,
    default: &str,
) -> Result<(Source, OutputTarget, (u32, u32), Option<DisplayList>)> {
    let list = layout::inventory().context("cannot read the output layout")?;
    let ids: Vec<&str> = if format.displays.is_empty() {
        vec![default]
    } else {
        format.displays.iter().map(String::as_str).collect()
    };
    let selected = ids
        .iter()
        .map(|id| {
            list.displays.iter().find(|d| d.id == *id).with_context(|| {
                format!("display {id} is no longer available; reload the display list")
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if let [display] = selected[..] {
        let map = layout::selection(&list, &DisplayTarget::Display(display.id.clone()))?;
        let target = OutputTarget {
            name: display.id.clone(),
            map: Some(map),
            mirrored: true,
            generation: epoch,
            ..Default::default()
        };
        let size = (display.pixel_width & !1, display.pixel_height & !1);
        return Ok((Source::Output { name: Some(display.id.clone()) }, target, size, None));
    }
    let map = layout::selection(&list, &DisplayTarget::All)?;
    // Bound the compositor's intermediate image, including on mixed-DPI desktops.
    let scale = (f64::from(format.width) / f64::from(map.output.w))
        .max(f64::from(format.height) / f64::from(map.output.h))
        .min(2.0);
    let size = (
        (f64::from(map.output.w) * scale).round() as u32,
        (f64::from(map.output.h) * scale).round() as u32,
    );
    let target = OutputTarget {
        map: Some(map),
        mirrored: true,
        regions: selected.iter().map(|d| display_rect(d)).collect(),
        generation: epoch,
        ..Default::default()
    };
    Ok((Source::Region { rect: map.output, scale }, target, size, Some(list)))
}

fn display_rect(d: &DisplayInfo) -> Rect {
    Rect { x: d.x, y: d.y, w: d.width as i32, h: d.height as i32 }
}

/// Keeps absolute input on output `name` when it moves or changes size. False once the output
/// is gone, when input is let go.
fn follow(input: &Mutex<Input>, name: &str) -> bool {
    let map = match layout::query(name) {
        Ok(map) => map,
        Err(error) => {
            tracing::warn!("output layout: {error:#}");
            return true;
        }
    };
    let target = input.lock().unwrap().target.clone();
    let mut target = target.lock().unwrap();
    if target.name != name || target.map == map {
        return true;
    }
    tracing::info!(?map, "output {name} moved or resized; absolute input remapped");
    target.map = map;
    target.generation = target.generation.wrapping_add(1);
    map.is_some()
}

#[allow(clippy::type_complexity)]
fn virtual_capture(
    epoch: u64,
    requested: &DisplayLayout,
    mode: Option<CurtainMode>,
    can_arrange: bool,
    fps: u32,
) -> Result<(
    Source,
    OutputTarget,
    (u32, u32),
    VirtualMonitors,
    Option<Curtain>,
)> {
    let bounds = requested
        .bounds()
        .context("invalid virtual monitor geometry")?;
    // Without kscreen-doctor, KWin places one monitor where it likes, at the scale it remembers.
    anyhow::ensure!(
        can_arrange || (requested.monitors.len() == 1 && mode.is_none()),
        "matching a layout of several monitors, or a privacy screen, needs kscreen-doctor"
    );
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
    // KWin makes new monitors 60 Hz, and the capture's rate is settled when it opens: give
    // each one a mode at the asked rate first. If KWin refuses, the stream runs at 60 and says so.
    let mut refresh = RefreshModes::default();
    if can_arrange {
        for ((id, ..), monitor) in expected.iter().zip(&requested.monitors) {
            let (w, h) = (monitor.pixel_width, monitor.pixel_height);
            let left = custom_modes(id);
            if left > 0 {
                tracing::info!(id, left, "removing custom modes an earlier stream left on KWin's virtual monitors");
                reset_modes(id, w, h, left);
            }
            if fps > 60 {
                refresh.0.push((id.clone(), w, h));
                let added = kscreen_doctor(&[format!("output.{id}.addCustomMode.{w}.{h}.{}.reduced", fps * 1000)])
                    .and_then(|()| kscreen_doctor(&[format!("output.{id}.mode.{w}x{h}@{fps}")]));
                if let Err(error) = added {
                    tracing::warn!(fps, "KWin did not give the new monitor this refresh rate: {error:#}");
                }
            }
        }
    }
    let curtain = if let Some(mode) = mode {
        let keep = expected.iter().map(|(id, ..)| id.clone()).collect();
        Some(Curtain::begin(mode, keep, &mut arrange)?)
    } else if can_arrange {
        curtain::command(&mut arrange)?;
        None
    } else {
        None
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    if can_arrange {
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
            if Instant::now() >= deadline {
                let seen: Vec<_> = actual.displays.iter().filter(|d| expected.iter().any(|(id, ..)| d.id == *id))
                    .map(|d| format!("{} at {},{} {}x{} ({}x{} pixels)", d.id, d.x, d.y, d.width, d.height, d.pixel_width, d.pixel_height))
                    .collect();
                tracing::warn!(?seen, "KWin's new monitors");
                anyhow::bail!("KWin did not apply the requested virtual monitor sizes, scales, and positions");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let first = &expected[0].0;
    let placed = layout::query(first)?.context("virtual outputs disappeared")?;
    let output = if can_arrange {
        Rect {
            x: i32::try_from(x)?,
            y: i32::try_from(y)?,
            w: i32::try_from(bounds.width)?,
            h: i32::try_from(bounds.height)?,
        }
    } else {
        placed.output
    };
    let desktop = placed.desktop;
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
    let native = expected.iter().zip(&requested.monitors)
        .map(|((id, ..), monitor)| (id.clone(), (monitor.pixel_width, monitor.pixel_height)))
        .collect();
    Ok((source, target, capture_size, VirtualMonitors { refresh, native, _outputs: outputs }, curtain))
}

/// The virtual monitors a stream made. The custom modes go first, while the monitors still exist.
#[derive(Default)]
struct VirtualMonitors {
    refresh: RefreshModes,
    /// Each monitor's id and the size it was made at, its one mode that isn't custom.
    native: Vec<(String, (u32, u32))>,
    _outputs: Vec<ScreencastHandle>,
}

impl VirtualMonitors {
    /// Gives monitor `id` the mode `size` at `fps` (at least 60): its own mode if it was made at
    /// that size, a custom one if not. Any other custom mode goes, so they don't pile up in
    /// KWin's saved settings as a viewer's window is resized.
    fn set_mode(&mut self, id: &str, (w, h): (u32, u32), fps: u32) -> Result<()> {
        let &(_, native) = self.native.iter().find(|(n, _)| n == id).context("not a monitor of this stream")?;
        if !self.refresh.0.iter().any(|(n, ..)| n == id) {
            self.refresh.0.push((id.to_owned(), native.0, native.1));
        }
        let fps = fps.max(60);
        let own = (w, h) == native && fps == 60;
        if !own && !listed_custom_modes(id).contains(&(w, h)) {
            kscreen_doctor(&[format!("output.{id}.addCustomMode.{w}.{h}.{}.reduced", fps * 1000)])?;
        }
        kscreen_doctor(&[format!("output.{id}.mode.{w}x{h}@{fps}")])?;
        // From the last, so the indices before it hold. Keeps one custom mode of this size.
        let modes = listed_custom_modes(id);
        let keep = if own { None } else { modes.iter().rposition(|&mode| mode == (w, h)) };
        for index in (0..modes.len()).rev().filter(|&index| Some(index) != keep) {
            if let Err(error) = kscreen_doctor(&[format!("output.{id}.removeCustomMode.{index}")]) {
                tracing::warn!(id, "could not remove a custom mode: {error:#}");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if layout::inventory()?.displays.iter().any(|d| d.id == id && (d.pixel_width, d.pixel_height) == (w, h)) {
                return Ok(());
            }
            anyhow::ensure!(Instant::now() < deadline, "KWin did not give {id} the size {w}x{h}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Custom modes this stream added, removed when it ends. KWin keeps one saved entry for all its
/// virtual monitors, custom modes included, and a mode left in it gives the next one its size.
#[derive(Default)]
struct RefreshModes(Vec<(String, u32, u32)>);

impl Drop for RefreshModes {
    fn drop(&mut self) {
        for (id, w, h) in &self.0 {
            reset_modes(id, *w, *h, custom_modes(id).max(1));
        }
    }
}

fn kscreen_doctor(args: &[String]) -> Result<()> {
    curtain::command(std::process::Command::new("kscreen-doctor").args(args)).map(drop)
}

/// Back to the monitor's own 60 Hz mode, then remove `count` custom modes.
fn reset_modes(id: &str, w: u32, h: u32, count: usize) {
    if let Err(error) = kscreen_doctor(&[format!("output.{id}.mode.{w}x{h}@60")]) {
        tracing::warn!(id, "could not put a virtual monitor back to 60 Hz: {error:#}");
    }
    for _ in 0..count {
        // Each removal renumbers the rest, so always the first.
        if let Err(error) = kscreen_doctor(&[format!("output.{id}.removeCustomMode.0")]) {
            tracing::warn!(id, "could not remove a custom mode: {error:#}");
            break;
        }
    }
}

/// How many custom modes KWin has on an output, from `kscreen-doctor -o`.
fn custom_modes(id: &str) -> usize {
    listed_custom_modes(id).len()
}

/// The sizes of an output's custom modes, in KWin's order, from `kscreen-doctor -o`.
fn listed_custom_modes(id: &str) -> Vec<(u32, u32)> {
    let Ok(out) = std::process::Command::new("kscreen-doctor").arg("-o").output() else { return Vec::new() };
    list_custom_modes(&String::from_utf8_lossy(&out.stdout), id)
}

#[cfg(test)]
fn count_custom_modes(listing: &str, id: &str) -> usize {
    list_custom_modes(listing, id).len()
}

fn list_custom_modes(listing: &str, id: &str) -> Vec<(u32, u32)> {
    let mut output = false;
    let mut listed = false;
    let mut modes = Vec::new();
    for line in listing.lines() {
        let line = strip_ansi(line);
        let text = line.trim();
        if text.starts_with("Output:") {
            output = text.split_whitespace().nth(2) == Some(id);
            listed = false;
        } else if output && text.starts_with("Custom modes:") {
            listed = true;
        } else if output && listed {
            match text.split_once(':') {
                Some((index, mode)) if index.parse::<u32>().is_ok() => {
                    let size = mode.trim().split('@').next().and_then(|size| size.split_once('x'));
                    modes.push(size.and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or_default());
                }
                _ => listed = false,
            }
        }
    }
    modes
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() { break; }
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl DesktopPlatform for Kde {
    fn locked(&self) -> bool {
        self.lock.locked()
    }

    fn supports_unlock(&self) -> bool {
        self.desktop()
    }

    fn type_on_lock(&self, key: LockKey) -> Result<bool, String> {
        let mut keys = self.lock_keys.lock().unwrap();
        self.lock.settle();
        // It may have been unlocked while this waited.
        if !self.lock.locked() { return Ok(true); }
        let typed = match &mut *keys {
            Some(keys) => keys.press(key),
            none => LockKeys::connect().and_then(|keys| none.insert(keys).press(key)),
        };
        if typed.is_err() { *keys = None; }
        typed.map_err(|error| format!("{error:#}"))
    }

    fn opened(&self, viewer: Option<&str>) {
        super::lock::note_unlocked_remotely(viewer.is_some());
        if let Some(viewer) = viewer {
            self.notices.say(format!("{viewer} unlocked this PC"), "It used the password, through Streetlight.");
        }
    }

    fn tries_used_up(&self, viewer: &str) {
        self.notices.say(format!("{viewer} typed two passwords that didn't unlock this PC"),
            "Streetlight lets it try again after 15 minutes.");
    }

    fn locks_after(&self, lost: bool) -> Option<Duration> {
        // A viewer that changes its settings starts another stream at once.
        let short = Duration::from_secs(10);
        self.lock_again.load(Ordering::Relaxed)
            .then(|| if lost { (*self.keep_desk.lock().unwrap()).max(short) } else { short })
    }

    fn lock(&self) {
        match super::lock::lock_session() {
            Ok(()) => super::lock::note_unlocked_remotely(false),
            Err(error) => tracing::error!("could not lock the PC again: {error:#}"),
        }
    }

    fn supports_input_only(&self) -> bool {
        self.desktop()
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

    fn tells_wake_targets(&self) -> bool { true }

    fn wake_targets(&self) -> Vec<WakeTarget> { super::network::wake_targets() }

    fn supports_wake_relay(&self) -> bool { true }

    fn send_wake(&self, targets: &[WakeTarget]) -> Result<bool, String> {
        streetlight_proto::wake::send(targets).map_err(|error| error.to_string())
    }

    fn supports_curtain(&self) -> bool {
        self.can_arrange && self.desktop()
    }

    fn shows_recording(&self) -> bool { true }

    fn recording(&self, viewer: &str, on: bool) { self.notices.recording(viewer, on); }

    fn joined(&self, viewer: &str, kind: VisitKind, control: bool) {
        if !self.notify_connections.load(Ordering::Relaxed) { return; }
        let (doing, body) = match kind {
            VisitKind::Stream if control => ("sees and controls this PC", "It is streaming through Streetlight."),
            VisitKind::Stream => ("sees this PC", "It is streaming through Streetlight, without the keyboard and mouse."),
            VisitKind::Watch => ("watches this PC", "The viewer in control let it in, through Streetlight."),
            VisitKind::Input => ("is this PC's trackpad and keyboard", "It is connected through Streetlight, without the picture."),
        };
        self.notices.say_with("video-display", format!("{viewer} {doing}"), body);
    }

    fn supports_microphone(&self) -> bool { true }

    fn start_microphone(&self, viewer: &str) -> Result<(), String> {
        let made = crate::audio::Microphone::start(viewer).map_err(|e| format!("the PC's microphone could not be made: {e:#}"))?;
        *self.microphone.lock().unwrap() = Some(made);
        self.notices.microphone(viewer, true);
        Ok(())
    }

    fn microphone(&self, pcm: &[f32]) {
        if let Some(microphone) = self.microphone.lock().unwrap().as_ref() { microphone.push(pcm); }
    }

    fn stop_microphone(&self, viewer: &str) {
        let stopped = self.microphone.lock().unwrap().take();
        drop(stopped);
        self.notices.microphone(viewer, false);
    }

    fn no_desktop(&self) -> Option<&'static str> {
        self.games_only.then_some("this host shares games only; choose one from the app list")
    }

    fn supports_apps(&self) -> bool {
        self.window.is_none()
    }

    fn supports_display_selection(&self) -> bool {
        self.desktop()
    }

    fn display_list(&self) -> Result<DisplayList, String> {
        layout::inventory().map_err(|e| format!("{e:#}"))
    }

    /// One monitor captures at its pixel size; All at the densest monitor's scale, up to 2×.
    fn source_size(&self, selected: &[&DisplayInfo]) -> Option<(u32, u32)> {
        if let [display] = selected {
            return Some((display.pixel_width, display.pixel_height));
        }
        let rects: Vec<Rect> = selected.iter().map(|d| display_rect(d)).collect();
        let left = rects.iter().map(|r| r.x).min()?;
        let top = rects.iter().map(|r| r.y).min()?;
        let right = rects.iter().map(|r| r.x + r.w).max()?;
        let bottom = rects.iter().map(|r| r.y + r.h).max()?;
        let scale = selected
            .iter()
            .map(|d| f64::from(d.pixel_width) / f64::from(d.width.max(1)))
            .fold(1.0, f64::max)
            .min(2.0);
        Some((
            (f64::from(right - left) * scale).round() as u32,
            (f64::from(bottom - top) * scale).round() as u32,
        ))
    }

    fn supports_cursor_metadata(&self) -> bool {
        self.embed_cursor.load(Ordering::Relaxed) && self.window.is_none()
    }

    fn clipboard_available(&self) -> bool {
        self.clipboard.is_some()
    }

    fn rich_clipboard_available(&self) -> bool {
        self.clipboard.as_ref().is_some_and(|clipboard| clipboard.rich())
    }

    fn clipboard(&self, epoch: u64, action: ClipboardAction) -> ClipboardReply {
        let live = self
            .session
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| s.epoch == epoch);
        match &self.clipboard {
            Some(clipboard) if live => clipboard.exchange(action),
            Some(_) => ClipboardReply::Denied,
            None => ClipboardReply::Unavailable,
        }
    }

    fn app_details(&self) -> Vec<AppDetails> {
        if self.window.is_some() {
            return Vec::new();
        }
        // Hidden on the host page: not listed, so viewers can't start them or fetch their art.
        let hidden = stored_settings().map(|settings| settings.hidden_apps).unwrap_or_default();
        let mut apps = super::library::apps();
        apps.retain(|app| !hidden.contains(&app.id));
        apps.extend(configured_games().into_iter().chain(self.kwin_apps()).map(|app| AppDetails {
            id: app.id,
            name: app.name,
            launch_uri: None,
            artwork_url: None,
        }));
        apps
    }

    fn app_artwork(&self, app: &AppDetails) -> Option<Vec<u8>> {
        super::library::artwork(app)
    }

    /// Games have their own display; KWin apps use the stream's.
    fn draws_app_pointer(&self) -> bool { true }

    fn app_capture_limits(&self, app: &AppDetails) -> Option<(u32, u32)> {
        (!self.kwin_apps().iter().any(|kwin| kwin.id == app.id)).then_some((3840, 2160))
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
        if let Some(kwin) = self.kwin_apps().into_iter().find(|kwin| kwin.id == app.id) {
            if !allowed() {
                return Err("this device is not allowed to launch apps".into());
            }
            self.begin(epoch, format, None)?;
            return self.launch(epoch, format, &kwin).map_err(|e| {
                self.stop(epoch);
                format!("{e:#}")
            });
        }
        let game = match self.unpark(&app.id, (format.width, format.height)) {
            Some(game) => game,
            None => Arc::new(Mutex::new(start_game(app, format, allowed).map_err(|e| format!("{e:#}"))?)),
        };
        self.begin(epoch, format, Some((game, app.id.clone())))
    }

    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String> {
        self.begin(epoch, format, None)
    }

    fn stop(&self, epoch: u64) {
        self.end(epoch, false);
    }

    fn stop_lost(&self, epoch: u64) {
        self.end(epoch, true);
    }

    fn app_session(&self) -> Option<(String, bool, Option<Duration>)> {
        if let Some((id, _)) = self.session.lock().unwrap().as_ref().and_then(|s| s.game_app.as_ref()) {
            return Some((id.clone(), true, None));
        }
        let mut parked = self.parked.lock().unwrap();
        if parked.as_ref().is_some_and(|p| !p.game.lock().unwrap().running()) {
            // It quit on its own while kept.
            let gone = parked.take();
            drop(parked);
            drop(gone);
            return None;
        }
        parked.as_ref().map(|p| (p.id.clone(), false, Some(p.until.saturating_duration_since(Instant::now()))))
    }

    fn quit_app(&self, id: &str) -> bool {
        let parked = {
            let mut slot = self.parked.lock().unwrap();
            if slot.as_ref().is_some_and(|p| p.id == id) { slot.take() } else { None }
        };
        if parked.is_some() {
            drop(parked);
            return true;
        }
        // The live game: end its stream without keeping it.
        let epoch = {
            let mut session = self.session.lock().unwrap();
            match session.as_mut() {
                Some(s) if s.game_app.as_ref().is_some_and(|(app, _)| app == id) => {
                    s.game_app = None;
                    Some(s.epoch)
                }
                _ => None,
            }
        };
        let Some(epoch) = epoch else { return false };
        if let Some(service) = self.service() {
            service.disconnect_viewer_epoch(epoch, b"the game was quit");
        }
        self.stop(epoch);
        true
    }

    fn capture_fps(&self, epoch: u64) -> Option<u32> {
        let session = self.session.lock().unwrap();
        session.as_ref().filter(|s| s.epoch == epoch)?.video.source_fps()
    }

    fn resume_size(&self, id: &str) -> Option<(u32, u32)> {
        let parked = self.parked.lock().unwrap();
        parked.as_ref().filter(|p| p.id == id).map(|p| p.size)
    }

    fn accepts_gamepads(&self) -> bool {
        true
    }

    fn presents_dualsense(&self) -> bool {
        crate::input::dualsense::available()
    }

    fn supports_text(&self) -> bool {
        self.types_text && self.window.is_none()
    }

    fn supports_pen(&self) -> bool {
        self.desktop()
    }

    fn supports_touch(&self) -> bool {
        self.window.is_none()
    }

    fn audio_channels(&self) -> u8 {
        AudioCapture::capacity(surround_sink())
    }

    fn supports_h264_444(&self) -> bool {
        VideoPipeline::supports_h264_444()
    }

    fn resizes_displays(&self) -> bool {
        self.desktop() && self.can_arrange
    }

    fn resize_display(&self, old_epoch: u64, epoch: u64, format: &StreamFormat, previous: &StreamFormat) -> Result<bool, String> {
        self.resize(old_epoch, epoch, format, previous)
    }

    fn virtual_display_limit(&self) -> Option<(u32, u32)> {
        self.desktop()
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

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::control::MouseButton;

    #[test]
    fn kept_monitors_go_back_only_to_their_viewer_in_the_same_layout() {
        let layout = DisplayLayout { monitors: vec![VirtualMonitor { x: 0, y: 0, pixel_width: 2560, pixel_height: 1440, scale_120: 240 }] };
        let place = DeskPlace { viewer: "abc".into(), layout: layout.clone(), curtain_mode: None, fps: 60,
            source: Source::Output { name: Some("Virtual-streetlight-1-0".into()) }, size: (2560, 1440) };
        let format = StreamFormat { width: 2560, height: 1440, fps: 60, codec: Codec::Hevc, color: Default::default(),
            hdr_metadata: None, hardware_required: false, audio: true, audio_channels: 2, displays: vec![],
            layout: Some(layout.clone()), curtain: None, cursor_metadata: true, viewer: "abc".into() };
        assert!(place.fits(&format));
        assert!(!place.fits(&StreamFormat { viewer: "another".into(), ..format.clone() }), "another viewer");
        assert!(!place.fits(&StreamFormat { viewer: String::new(), ..format.clone() }), "an unknown viewer");
        let mut resized = layout.clone();
        resized.monitors[0].pixel_width = 1920;
        assert!(!place.fits(&StreamFormat { layout: Some(resized.clone()), ..format.clone() }), "another size");
        assert!(place.fits_resized(&StreamFormat { layout: Some(resized.clone()), ..format.clone() }), "another size: resized for it");
        resized.monitors[0].scale_120 = 120;
        assert!(!place.fits_resized(&StreamFormat { layout: Some(resized), ..format.clone() }), "another scale");
        assert!(!place.fits_resized(&StreamFormat { viewer: "another".into(), ..format.clone() }), "another viewer, any size");
        assert!(!place.fits_resized(&StreamFormat { fps: 120, ..format.clone() }), "another refresh rate, any size");
        assert!(!place.fits(&StreamFormat { layout: None, ..format.clone() }), "mirroring");
        assert!(!place.fits(&StreamFormat { curtain: Some(CurtainMode { local_input: false }), ..format.clone() }), "a curtain now");
        assert!(!place.fits(&StreamFormat { fps: 120, ..format.clone() }), "another refresh rate");
        assert!(place.fits(&StreamFormat { codec: Codec::H264, cursor_metadata: false, ..format }), "the picture may change");
    }

    #[test]
    fn counts_one_monitors_custom_modes() {
        let listing = "Output: 1 Virtual-streetlight-a-0 f5e3\n\tenabled\n\tModes:  1:2560x1440@60.00*!  2:2560x1440@119.88 \n\
            \tCustom modes:\n\t\t0: 2560x1440@119.88\n\t\t1: 1600x900@59.83\n\tGeometry: 5632,0 2560x1440\n\
            Output: 2 \u{1b}[01;32mVirtual-streetlight-b-0\u{1b}[0m f5e4\n\tCustom modes: None\n\tGeometry: 0,0 1280x720\n";
        assert_eq!(count_custom_modes(listing, "Virtual-streetlight-a-0"), 2);
        assert_eq!(list_custom_modes(listing, "Virtual-streetlight-a-0"), [(2560, 1440), (1600, 900)]);
        assert_eq!(count_custom_modes(listing, "Virtual-streetlight-b-0"), 0);
        assert_eq!(count_custom_modes(listing, "DP-3"), 0);
    }

    /// Two 1000×1000 screens with a gap between them: x 0..1000 and 2000..3000.
    fn all_displays() -> OutputTarget {
        let regions = vec![Rect { x: 0, y: 0, w: 1000, h: 1000 }, Rect { x: 2000, y: 0, w: 1000, h: 1000 }];
        let desktop = Rect { x: 0, y: 0, w: 3000, h: 1000 };
        OutputTarget { map: Some(AbsMap { output: desktop, desktop }), mirrored: true, regions, ..Default::default() }
    }

    #[test]
    fn all_displays_drops_presses_in_the_gaps_and_input_it_cannot_place() {
        let target = all_displays();
        let mut on_screen = false;
        let press = InputEvent::MouseButton { button: MouseButton::Left, down: true };
        let at = |x: u32| InputEvent::MouseAbs { x: (x * 65535 / 3000) as u16, y: 30000 };
        assert_eq!(admit(&target, &mut on_screen, &press), Admit::Drop, "no position yet");
        assert_eq!(admit(&target, &mut on_screen, &at(500)), Admit::Pass);
        assert_eq!(admit(&target, &mut on_screen, &press), Admit::Pass);
        assert_eq!(admit(&target, &mut on_screen, &at(1500)), Admit::Drop, "between the screens");
        assert_eq!(admit(&target, &mut on_screen, &press), Admit::Drop);
        let release = InputEvent::MouseButton { button: MouseButton::Left, down: false };
        assert_eq!(admit(&target, &mut on_screen, &release), Admit::Pass, "a release is never held back");
        assert_eq!(admit(&target, &mut on_screen, &at(2500)), Admit::Pass);
        assert_eq!(admit(&target, &mut on_screen, &InputEvent::MouseMove { dx: 1, dy: 1 }), Admit::Drop);

        let one = OutputTarget { map: Some(AbsMap { output: target.regions[0], desktop: target.regions[0] }), mirrored: true, ..Default::default() };
        assert_eq!(admit(&one, &mut on_screen, &InputEvent::MouseMove { dx: 1, dy: 1 }), Admit::Pass);
        let gone = OutputTarget { map: None, ..one };
        assert_eq!(admit(&gone, &mut on_screen, &press), Admit::Release, "the mirrored display is gone");
    }

    /// The file picker holds input after input being delivered, one picker at a time.
    #[test]
    fn a_file_picker_holds_remote_input_until_it_closes() {
        let input = Arc::new(Mutex::new(Input { failed: Some("no input devices in tests".into()), ..Default::default() }));
        let delivering = input.lock().unwrap();
        let picker = {
            let input = input.clone();
            std::thread::spawn(move || hold(&input))
        };
        std::thread::sleep(Duration::from_millis(50));
        assert!(!picker.is_finished(), "the picker must wait for input being delivered");
        drop(delivering);
        let held = picker.join().unwrap().expect("the first picker holds input");
        assert!(hold(&input).is_none(), "one picker at a time");
        assert!(input.lock().unwrap().held_by_picker);
        drop(held);
        assert!(!input.lock().unwrap().held_by_picker);
        assert!(hold(&input).is_some());
    }
}
