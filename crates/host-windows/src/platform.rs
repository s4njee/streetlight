//! The signed-in Windows desktop for host-core's desktop service (HOST-4): DXGI capture and hardware
//! encoding on one GPU, WASAPI sound, SendInput, and ViGEmBus controllers.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use streetlight_host_core::desktop::{DesktopPlatform, Service, StreamFormat};
use streetlight_proto::control::{AppDetails, DisplayInfo, DisplayList, InputEvent};
use streetlight_proto::cursor::{Bitmap, Position, Snapshot};
use streetlight_proto::media::FrameOrigin;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME};

use crate::capture::{self, Capture, Converter};
use crate::encode::{Encoder, Format};
use crate::gamepad::Gamepads;
use crate::held::Held;
use crate::{audio, input, steam};

/// How often a still picture goes out again
const STILL: Duration = Duration::from_secs(1);
/// The longest wait for the monitor to change, which is also how often the pointer is looked at
const LOOK: u32 = 4;
/// A new bitrate needs a new encoder and a keyframe, so small or quick changes wait.
const RATE_GAP: Duration = Duration::from_secs(2);

pub const MAX_WIDTH: u32 = 3840;
pub const MAX_HEIGHT: u32 = 2160;

pub struct Desktop {
    service: OnceLock<Weak<Service>>,
    session: Mutex<Option<Session>>,
    input: Arc<Mutex<Input>>,
}

#[derive(Default)]
struct Input {
    held: Held,
    /// The monitor that pointer positions are on; none while nothing may reach the desktop
    monitor: Option<DisplayInfo>,
    gamepads: Option<Gamepads>,
}

impl Input {
    fn release(&mut self) {
        input::release(&mut self.held);
        if let Some(pads) = &mut self.gamepads { pads.clear(); }
    }
}

impl Desktop {
    pub fn new() -> Self {
        let gamepads = Gamepads::connect().inspect_err(|error| tracing::warn!("no controllers: the ViGEmBus driver is missing ({error})")).ok();
        Self { service: OnceLock::new(), session: Mutex::new(None), input: Arc::new(Mutex::new(Input { gamepads, ..Input::default() })) }
    }

    pub fn attach(&self, service: &Arc<Service>) { let _ = self.service.set(Arc::downgrade(service)); }
}

impl DesktopPlatform for Desktop {
    fn locked(&self) -> bool { !unlocked() }

    fn supports_display_selection(&self) -> bool { true }

    fn display_list(&self) -> Result<DisplayList, String> {
        let displays: Vec<_> = capture::monitors().map_err(|e| format!("{e:#}"))?.into_iter().map(|m| m.info).filter(|d| d.rotation == 0).collect();
        Ok(DisplayList { default_id: displays.first().map(|d| d.id.clone()), displays, all: false, max_width: MAX_WIDTH, max_height: MAX_HEIGHT })
    }

    fn supports_cursor_metadata(&self) -> bool { true }

    fn supports_text(&self) -> bool { true }

    fn accepts_gamepads(&self) -> bool { self.input.lock().unwrap().gamepads.is_some() }

    fn supports_apps(&self) -> bool { true }

    fn app_details(&self) -> Vec<AppDetails> { steam::apps() }

    fn app_artwork(&self, app: &AppDetails) -> Option<Vec<u8>> { steam::artwork(app) }

    fn launch_app(&self, app: &AppDetails) -> Result<(), String> { steam::launch(app) }

    fn capture_path(&self) -> Option<&'static str> { Some("DXGI Desktop Duplication") }

    fn capture_fps(&self, epoch: u64) -> Option<u32> {
        let session = self.session.lock().unwrap();
        session.as_ref().filter(|s| s.epoch == epoch).map(|s| s.refresh.load(Ordering::Acquire)).filter(|&r| r > 0)
    }

    fn start(&self, epoch: u64, format: &StreamFormat) -> Result<(), String> {
        let mut session = self.session.lock().unwrap();
        drop(session.take());
        let service = self.service.get().cloned().ok_or("the host is still starting")?;
        *session = Some(Session::start(epoch, format.clone(), service, self.input.clone()).map_err(|e| format!("{e:#}"))?);
        Ok(())
    }

    fn stop(&self, epoch: u64) {
        let mut session = self.session.lock().unwrap();
        if session.as_ref().is_some_and(|s| s.epoch == epoch) { drop(session.take()); }
    }

    fn input(&self, epoch: u64, event: InputEvent) {
        if self.session.lock().unwrap().as_ref().is_none_or(|s| s.epoch != epoch) { return; }
        let mut input = self.input.lock().unwrap();
        let input = &mut *input;
        match event {
            InputEvent::GamepadDisconnected { id } => if let Some(pads) = &mut input.gamepads { pads.remove(id) },
            InputEvent::Gamepad(state) => if let (Some(pads), true) = (&mut input.gamepads, input.monitor.is_some()) { pads.update(state) },
            event => if let Some(monitor) = &input.monitor { input::deliver(&mut input.held, monitor, event); },
        }
    }
}

struct Session {
    epoch: u64,
    running: Arc<AtomicBool>,
    /// The monitor's own rate; 0 until it is known
    refresh: Arc<AtomicU32>,
    threads: Vec<JoinHandle<()>>,
}

impl Session {
    fn start(epoch: u64, format: StreamFormat, service: Weak<Service>, input: Arc<Mutex<Input>>) -> Result<Self> {
        ensure!(unlocked(), "the PC is locked");
        ensure!(format.displays.len() <= 1, "this host shares one monitor at a time");
        let running = Arc::new(AtomicBool::new(true));
        let refresh = Arc::new(AtomicU32::new(0));
        let mut session = Self { epoch, running: running.clone(), refresh: refresh.clone(), threads: Vec::new() };
        let (ready, started) = mpsc::sync_channel(1);
        let sound = format.audio.then(|| (service.clone(), running.clone()));
        session.threads.push(std::thread::Builder::new().name("sl-video".into()).spawn(move || {
            let mut ready = Some(ready);
            let result = Video { epoch, format, service: service.clone(), running, input: input.clone(), refresh }.run(&mut ready);
            {
                let mut input = input.lock().unwrap();
                input.release();
                input.monitor = None;
            }
            let Err(error) = result else { return };
            match ready {
                Some(ready) => { let _ = ready.send(Err(error)); }
                None => {
                    tracing::error!("the stream failed: {error:#}");
                    if let Some(service) = service.upgrade() { service.disconnect_viewer_epoch(epoch, b"capturing or encoding the screen failed"); }
                }
            }
        })?);
        started.recv_timeout(Duration::from_secs(8)).context("the screen gave no picture in time")??;
        if let Some((service, running)) = sound {
            session.threads.push(std::thread::Builder::new().name("sl-audio".into()).spawn(move || {
                if let Err(error) = audio::stream(epoch, service, &running) { tracing::warn!("no sound: {error:#}"); }
            })?);
        }
        Ok(session)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        for thread in self.threads.drain(..) {
            thread.thread().unpark();
            if thread.thread().id() != std::thread::current().id() { let _ = thread.join(); }
        }
    }
}

struct Video {
    epoch: u64,
    format: StreamFormat,
    service: Weak<Service>,
    running: Arc<AtomicBool>,
    input: Arc<Mutex<Input>>,
    refresh: Arc<AtomicU32>,
}

/// What a picture is drawn and encoded with, for one capture of the monitor.
struct Screen { capture: Capture, converter: Converter, encoder: Option<Encoder>, kbps: u32, fps: u32, changed_at: Instant }

impl Video {
    fn run(&self, ready: &mut Option<mpsc::SyncSender<Result<()>>>) -> Result<()> {
        // Keeps the monitor on while someone watches; it ends with this thread.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
        let size = (self.format.width, self.format.height);
        let mut screen: Option<Screen> = None;
        let mut pointer = Pointer::default();
        // When the newest picture was taken, if it hasn't been sent
        let mut fresh: Option<u32> = None;
        let mut keyframe = true;
        let (mut due, mut sent) = (Instant::now(), Instant::now());
        let mut looked = Instant::now() - Duration::from_secs(1);
        while self.running.load(Ordering::Acquire) {
            let Some(service) = self.service.upgrade() else { break };
            let Some(controls) = service.video_controls(self.epoch) else { break };
            keyframe |= controls.keyframe;
            for (id, low, high, ms) in self.input.lock().unwrap().gamepads.as_mut().map(Gamepads::poll).unwrap_or_default() {
                service.gamepad_rumble(self.epoch, id, low, high, ms);
            }
            // Behind the lock screen or a question for an administrator, nothing is shared and no input gets in.
            if looked.elapsed() >= Duration::from_millis(100) {
                looked = Instant::now();
                if !unlocked() {
                    let mut input = self.input.lock().unwrap();
                    if input.monitor.take().is_some() { input.release(); }
                    screen = None;
                }
            }
            if screen.is_none() {
                match unlocked().then(|| self.open(size, controls.fps)) {
                    Some(Ok(opened)) => {
                        self.refresh.store(opened.capture.refresh.unwrap_or(0), Ordering::Release);
                        self.input.lock().unwrap().monitor = Some(opened.capture.info.clone());
                        screen = Some(opened);
                        (keyframe, fresh) = (true, None);
                    }
                    Some(Err(error)) if ready.is_some() => return Err(error),
                    other => {
                        if let Some(Err(error)) = other { tracing::debug!("waiting for the monitor: {error:#}"); }
                        drop(service);
                        std::thread::park_timeout(Duration::from_millis(250));
                        continue;
                    }
                }
            }
            let s = screen.as_mut().unwrap();
            let now = Instant::now();
            let left = due.saturating_duration_since(now);
            let wait = if fresh.is_some() || keyframe { (left.as_millis() as u32).min(LOOK) } else { LOOK };
            match s.capture.next(wait) {
                Ok(true) => fresh = Some(streetlight_proto::now_us() as u32),
                Ok(false) => {}
                Err(error) => {
                    // A game changed the monitor's mode, or went full screen.
                    tracing::debug!("capturing again: {error}");
                    screen = None;
                    continue;
                }
            }
            if self.format.cursor_metadata { pointer.follow(&mut s.capture, self.epoch, &service); }
            if !s.capture.has_picture { continue; }
            let still = sent.elapsed() >= STILL;
            if fresh.is_none() && !keyframe && !still { continue; }
            let left = due.saturating_duration_since(Instant::now());
            if left > Duration::from_millis(1) { continue; }
            std::thread::sleep(left);

            let fps = controls.fps.max(1);
            let period = Duration::from_secs_f64(1.0 / f64::from(fps));
            let far = s.kbps.abs_diff(controls.bitrate_kbps) >= s.kbps / 5 && s.changed_at.elapsed() >= RATE_GAP;
            if s.encoder.is_none() || far || s.fps != fps {
                // One at a time: some drivers limit how many are open.
                s.encoder = None;
                s.encoder = Some(Encoder::open(&s.capture.gpu, &Format { codec: self.format.codec, width: size.0, height: size.1, fps, kbps: controls.bitrate_kbps })?);
                (s.kbps, s.fps, s.changed_at, keyframe) = (controls.bitrate_kbps, fps, Instant::now(), true);
            }
            let origin = if fresh.is_some() { FrameOrigin::Capture } else { FrameOrigin::Refresh };
            let at = fresh.take().unwrap_or_else(|| streetlight_proto::now_us() as u32);
            let (converter, picture) = (&s.converter, &s.capture.picture);
            // Half a frame of slack: a monitor's own rate wobbles, and a stream at that rate must not skip its frames.
            due = (due + period).max(Instant::now() - period / 2);
            sent = Instant::now();
            s.encoder.as_mut().unwrap().encode(keyframe, at, period.mul_f64(0.8), |target, slice| converter.convert(picture, target, slice), |packet| {
                service.video_with_origin(self.epoch, packet.data, packet.keyframe, packet.capture_us, origin);
                if packet.keyframe && let Some(ready) = ready.take() { let _ = ready.send(Ok(())); }
            })?;
            keyframe = false;
        }
        Ok(())
    }

    fn open(&self, size: (u32, u32), fps: u32) -> Result<Screen> {
        let capture = Capture::open(self.format.displays.first().map(String::as_str))?;
        let converter = Converter::new(&capture.gpu, (capture.info.width, capture.info.height), size, fps)?;
        tracing::info!("sharing {} ({}x{} at {} Hz) as {}x{} at {fps}", capture.info.name, capture.info.width, capture.info.height,
            capture.refresh.unwrap_or(0), size.0, size.1);
        Ok(Screen { capture, converter, encoder: None, kbps: 0, fps: 0, changed_at: Instant::now() })
    }
}

/// The pointer, for the viewer to draw or to give to a game.
#[derive(Default)]
struct Pointer { image: Option<Arc<Bitmap>>, last: Option<(i32, i32, bool, u32)>, serial: u32, shapes: u32 }

impl Pointer {
    fn follow(&mut self, capture: &mut Capture, epoch: u64, service: &Service) {
        if let Some(mut image) = capture.new_pointer.take() {
            self.shapes += 1;
            (image.id, image.epoch) = (self.shapes, epoch);
            self.image = Some(Arc::new(image));
        }
        let Some((at, shown)) = capture::pointer() else { return };
        let monitor = &capture.info;
        let (x, y) = (at.x - monitor.x, at.y - monitor.y);
        let here = (0..monitor.width as i32).contains(&x) && (0..monitor.height as i32).contains(&y);
        // Games hide the pointer with an invisible picture as well.
        let blank = self.image.as_ref().is_some_and(|image| image.rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0));
        let (x, y) = if here { (x, y) } else { (-1, -1) };
        let now = (x, y, here && shown && !blank, self.shapes);
        if self.last == Some(now) { return; }
        self.last = Some(now);
        self.serial = self.serial.wrapping_add(1);
        service.cursor(epoch, Snapshot { bitmap: self.image.clone(), blank, position: Position { epoch, serial: self.serial, shape_id: self.shapes,
            x, y, source_width: monitor.width, source_height: monitor.height, visible: now.2 } });
    }
}

/// Whether the user's own desktop is showing, rather than the lock screen or a question for an administrator.
pub fn unlocked() -> bool {
    unsafe {
        let Ok(desktop) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) else { return false };
        let mut name = [0u16; 64];
        let read = GetUserObjectInformationW(HANDLE(desktop.0), UOI_NAME, Some(name.as_mut_ptr().cast()), size_of_val(&name) as u32, None);
        let _ = CloseDesktop(desktop);
        read.is_ok() && capture::wide(&name).eq_ignore_ascii_case("Default")
    }
}
