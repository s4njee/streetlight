//! Input injection through uinput virtual devices (works under any compositor and
//! exposes real gamepads to games / Steam Input). An app in gamescope gets its
//! keyboard and mouse through gamescope's libei server instead ([`ei`]).

pub mod dualsense;
pub mod ei;
pub mod pen;
pub mod lock;
pub mod text;

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use evdev::uinput::VirtualDevice;
use evdev::{AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, EventType, InputEvent as Ev, InputId, KeyCode, RelativeAxisCode, UinputAbsSetup};
use evdev::{EventSummary, FFEffectCode, FFEffectData, FFEffectKind, UInputCode};
use streetlight_proto::control::{GamepadState, InputEvent, MouseButton, PadKind, PenState, TouchPhase, pad_buttons as pb};

use crate::capture::layout::AbsMap;

/// Which desktop output the current stream shows (set by the session).
#[derive(Debug, Clone, Default)]
pub struct OutputTarget {
    /// KWin output name, e.g. "Virtual-streetlight-ipad".
    pub name: String,
    pub map: Option<AbsMap>,
    pub mirrored: bool,
    pub regions: Vec<crate::capture::layout::Rect>,
    pub generation: u64,
    /// The stream's app is in gamescope, which can't see uinput keyboards and
    /// mice (they'd reach the desktop instead). Gamepads still use uinput.
    pub gamescope: Option<GamescopeInput>,
}

#[derive(Debug, Clone)]
pub struct GamescopeInput {
    /// Its libei socket; without one, keyboard, mouse and touch are dropped
    pub ei_socket: Option<PathBuf>,
    /// The app's size in pixels, which absolute positions are in
    pub app_size: (u32, u32),
    /// The pointer viewers draw, as gamescope paints none into its picture
    pub pointer: SharedPointer,
}

/// The pointer a gamescope stream lacks (gamescope G5): gamescope paints none into the picture it
/// shares, so viewers draw one where they last put it, and hide it after a while without the mouse.
#[derive(Debug, Default)]
pub struct DrawnPointer {
    /// The last absolute position sent, until relative motion moves it somewhere unknown
    at: Option<(u16, u16)>,
    last_input: Option<Instant>,
}

pub type SharedPointer = Arc<Mutex<DrawnPointer>>;

/// The pointer viewers draw over a gamescope stream, from where they last put it (G5).
pub struct DrawnCursor {
    size: (u32, u32),
    snapshot: streetlight_proto::cursor::Snapshot,
}

impl DrawnCursor {
    pub fn new(size: (u32, u32)) -> Self {
        let snapshot = streetlight_proto::cursor::Snapshot {
            bitmap: Some(Arc::new(streetlight_proto::cursor::Bitmap { id: 1, ..crate::capture::cursor::arrow() })),
            position: streetlight_proto::cursor::Position {
                shape_id: 1, x: -1, y: -1, source_width: size.0, source_height: size.1, ..Default::default()
            },
            blank: false,
        };
        Self { size, snapshot }
    }

    /// The snapshot for now, with a new serial when the pointer moved, appeared or went.
    pub fn follow(&mut self, pointer: &DrawnPointer, now: Instant) -> streetlight_proto::cursor::Snapshot {
        // Hidden at -1, -1, which viewers don't take as a game hiding it.
        let (x, y) = pointer.position(self.size, now).unwrap_or((-1, -1));
        let p = &mut self.snapshot.position;
        if (p.x, p.y) != (x, y) {
            (p.x, p.y, p.visible) = (x, y, x >= 0);
            p.serial = p.serial.wrapping_add(1);
        }
        self.snapshot.clone()
    }
}

impl DrawnPointer {
    /// How long the pointer stays drawn after the last mouse input
    pub const LINGER: Duration = Duration::from_secs(3);

    fn record(&mut self, event: &InputEvent, now: Instant) {
        match *event {
            InputEvent::MouseAbs { x, y } => { self.at = Some((x, y)); self.last_input = Some(now); }
            // The game moves its own pointer, or none, from relative motion.
            InputEvent::MouseMove { .. } => self.at = None,
            InputEvent::MouseButton { .. } | InputEvent::Scroll { .. } => self.last_input = Some(now),
            _ => {}
        }
    }

    /// Where viewers draw it on a picture of `size`, or None while it is hidden.
    pub fn position(&self, size: (u32, u32), now: Instant) -> Option<(i32, i32)> {
        let (x, y) = self.at?;
        if self.last_input.is_none_or(|at| now.duration_since(at) >= Self::LINGER) { return None; }
        let scale = |v: u16, extent: u32| (u64::from(v) * u64::from(extent.saturating_sub(1)) / 65535) as i32;
        Some((scale(x, size.0), scale(y, size.1)))
    }
}

pub type SharedTarget = Arc<Mutex<OutputTarget>>;

pub struct Injector {
    kbm: VirtualDevice,
    abs: VirtualDevice,
    touch: VirtualDevice,
    pads: HashMap<u8, VirtualPad>,
    touch_slots: [bool; 10],
    target: SharedTarget,
    applied_generation: u64,
    map: Option<AbsMap>,
    last_abs: (u16, u16),
    /// Keyboard and mouse for an app in gamescope, for one target generation
    ei: Option<GamescopeSink>,
    /// Set once making a DualSense failed, after which viewers' DualSenses become Xbox pads
    no_dualsense: bool,
    /// Typed text's way into KWin, made for the first of it
    text: Option<text::TextSender>,
    /// A drawing tablet, made for the first pen
    pen: Option<pen::Pen>,
}

/// What a controller's motors should do now. It replaces the pad's previous command and
/// lapses after `duration_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PadRumble {
    pub id: u8,
    pub low: u16,
    pub high: u16,
    pub duration_ms: u16,
}

/// Commands travel in datagrams, so each is short and renewed while the motors run:
/// a lost stop can't leave a controller buzzing for longer than this.
const RUMBLE_HOLD: Duration = Duration::from_millis(1000);
const RUMBLE_RENEW: Duration = Duration::from_millis(400);
const RUMBLE_STOP_REPEAT: Duration = Duration::from_millis(30);
const RUMBLE_STOP_REPEATS: u8 = 2;
const MAX_EFFECTS: u32 = 16;
/// A game's light bar is sent again this often, as datagrams can be lost.
const LIGHT_RENEW: Duration = Duration::from_millis(1000);

/// The light bar and player lights a game set on a DualSense.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PadLight {
    pub id: u8,
    pub rgb: [u8; 3],
    pub player: u8,
}

/// What to send a viewer about one of its controllers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadFeedback {
    Rumble(PadRumble),
    Light(PadLight),
}

struct PlayingEffect {
    start: Instant,
    /// `None` plays until it's stopped.
    end: Option<Instant>,
}

/// The effects games uploaded to one pad, and the last command sent for them.
#[derive(Default)]
struct Rumble {
    effects: HashMap<i16, FFEffectData>,
    playing: HashMap<i16, PlayingEffect>,
    sent: (u16, u16),
    sent_at: Option<Instant>,
    stops_left: u8,
    /// Motors a DualSense's game set, which run until it sets them again
    level: (u16, u16),
}

impl Rumble {
    /// False for an effect this pad can't play.
    fn upload(&mut self, id: i16, effect: FFEffectData) -> bool {
        let ok = matches!(effect.kind, FFEffectKind::Rumble { .. }) && (0..MAX_EFFECTS as i16).contains(&id);
        if ok { self.effects.insert(id, effect); }
        ok
    }

    fn erase(&mut self, id: i16) {
        self.effects.remove(&id);
        self.playing.remove(&id);
    }

    fn play(&mut self, id: i16, repetitions: i32, now: Instant) {
        let Some(effect) = self.effects.get(&id).filter(|_| repetitions > 0) else {
            self.playing.remove(&id);
            return;
        };
        let start = now + Duration::from_millis(effect.replay.delay.into());
        // A zero length has no end, as in the kernel's own force feedback.
        let end = (effect.replay.length > 0)
            .then(|| start + Duration::from_millis(effect.replay.length.into()) * repetitions as u32);
        self.playing.insert(id, PlayingEffect { start, end });
    }

    /// The next command to send, if the motors changed or the last command needs renewing.
    /// Effects playing together add up.
    fn poll(&mut self, pad: u8, now: Instant) -> Option<PadRumble> {
        self.playing.retain(|_, p| p.end.is_none_or(|end| end > now));
        let (mut low, mut high) = self.level;
        let mut hold = if (low, high) == (0, 0) { Duration::ZERO } else { RUMBLE_HOLD };
        for (id, p) in self.playing.iter().filter(|(_, p)| p.start <= now) {
            if let Some(FFEffectKind::Rumble { strong_magnitude, weak_magnitude }) = self.effects.get(id).map(|e| e.kind) {
                low = low.saturating_add(strong_magnitude);
                high = high.saturating_add(weak_magnitude);
                hold = hold.max(p.end.map_or(RUMBLE_HOLD, |end| (end - now).min(RUMBLE_HOLD)));
            }
        }
        let since = self.sent_at.map_or(Duration::MAX, |at| now.saturating_duration_since(at));
        let stopped = (low, high) == (0, 0);
        if (low, high) != self.sent {
            self.stops_left = if stopped { RUMBLE_STOP_REPEATS } else { 0 };
        } else if stopped {
            if self.stops_left == 0 || since < RUMBLE_STOP_REPEAT { return None; }
            self.stops_left -= 1;
        } else if since < RUMBLE_RENEW {
            return None;
        }
        self.sent = (low, high);
        self.sent_at = Some(now);
        let duration_ms = if stopped { 0 } else { hold.as_millis().max(1) as u16 };
        Some(PadRumble { id: pad, low, high, duration_ms })
    }
}

enum PadDevice {
    Xbox(VirtualDevice),
    DualSense(dualsense::VirtualDualSense),
}

struct VirtualPad {
    dev: PadDevice,
    /// What the viewer asked for, which may be more than `dev` is
    kind: PadKind,
    state: GamepadState,
    rumble: Rumble,
    light: Option<PadLight>,
    light_sent: Option<Instant>,
}

impl VirtualPad {
    fn new(id: u8, kind: PadKind, dualsense: bool) -> Result<Self> {
        let dev = match kind {
            PadKind::DualSense | PadKind::DualSenseEdge if dualsense =>
                PadDevice::DualSense(dualsense::VirtualDualSense::new(id, kind == PadKind::DualSenseEdge)?),
            _ => PadDevice::Xbox(new_pad(id)?),
        };
        Ok(Self { dev, kind, state: GamepadState { id, ..Default::default() }, rumble: Rumble::default(), light: None, light_sent: None })
    }

    /// What to tell the viewer now: rumble, and a DualSense's light bar when it changed or is
    /// due again.
    fn poll(&mut self, now: Instant) -> std::io::Result<Vec<PadFeedback>> {
        let mut out = Vec::new();
        match &mut self.dev {
            PadDevice::Xbox(_) => {}
            PadDevice::DualSense(pad) => {
                let requests = pad.requests();
                self.rumble.level = (u16::from(requests.motors.0) * 257, u16::from(requests.motors.1) * 257);
                let light = requests.light.map(|(rgb, player)| PadLight { id: self.state.id, rgb, player });
                drop(requests);
                if light.is_some() && (light != self.light || self.light_sent.is_none_or(|at| now - at >= LIGHT_RENEW)) {
                    self.light = light;
                    self.light_sent = Some(now);
                    out.extend(light.map(PadFeedback::Light));
                }
            }
        }
        out.extend(self.poll_rumble(now)?.map(PadFeedback::Rumble));
        Ok(out)
    }

    /// Answer the games using this pad. The kernel blocks an upload or erase until this
    /// replies, or for 30 s, so it must run for as long as the pad exists. A DualSense's driver
    /// does this itself, and its motors come in its output reports.
    fn poll_rumble(&mut self, now: Instant) -> std::io::Result<Option<PadRumble>> {
        let PadDevice::Xbox(dev) = &mut self.dev else { return Ok(self.rumble.poll(self.state.id, now)) };
        loop {
            let mut fd = libc::pollfd { fd: dev.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: fd identifies this open uinput device and only this code reads from it.
            let ready = unsafe { libc::poll(&mut fd, 1, 0) };
            if ready < 0 { return Err(std::io::Error::last_os_error()); }
            if fd.revents & libc::POLLIN == 0 { break; }
            let events: Vec<_> = dev.fetch_events()?.collect();
            for event in events {
                match event.destructure() {
                    EventSummary::UInput(event, UInputCode::UI_FF_UPLOAD, _) => {
                        // One failed request (its game gave up) mustn't leave the others waiting.
                        match dev.process_ff_upload(event) {
                            Ok(mut upload) => if !self.rumble.upload(upload.effect_id(), upload.effect()) {
                                upload.set_retval(-libc::EINVAL);
                            },
                            Err(error) => tracing::debug!(%error, "answer a rumble upload"),
                        }
                    }
                    EventSummary::UInput(event, UInputCode::UI_FF_ERASE, _) => {
                        match dev.process_ff_erase(event) {
                            Ok(erase) => self.rumble.erase(erase.effect_id() as i16),
                            Err(error) => tracing::debug!(%error, "answer a rumble erase"),
                        }
                    }
                    EventSummary::ForceFeedback(event, _, repetitions) => self.rumble.play(event.code().0 as i16, repetitions, now),
                    _ => {}
                }
            }
        }
        Ok(self.rumble.poll(self.state.id, now))
    }
}

/// Where keyboard and mouse go during a gamescope stream
struct GamescopeSink {
    generation: u64,
    sender: Option<ei::EiSender>,
    translator: ei::Translator,
    app_size: (u32, u32),
    pointer: SharedPointer,
}

fn syn() -> Ev {
    Ev::new(EventType::SYNCHRONIZATION.0, 0, 0)
}
fn key(code: u16, v: i32) -> Ev {
    Ev::new(EventType::KEY.0, code, v)
}
fn rel(code: RelativeAxisCode, v: i32) -> Ev {
    Ev::new(EventType::RELATIVE.0, code.0, v)
}
fn abs(code: AbsoluteAxisCode, v: i32) -> Ev {
    Ev::new(EventType::ABSOLUTE.0, code.0, v)
}

const MOUSE_BUTTONS: [KeyCode; 5] = [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE, KeyCode::BTN_SIDE, KeyCode::BTN_EXTRA];

fn button_code(b: MouseButton) -> KeyCode {
    match b {
        MouseButton::Left => KeyCode::BTN_LEFT,
        MouseButton::Right => KeyCode::BTN_RIGHT,
        MouseButton::Middle => KeyCode::BTN_MIDDLE,
        MouseButton::Back => KeyCode::BTN_SIDE,
        MouseButton::Forward => KeyCode::BTN_EXTRA,
    }
}

fn abs_axis(code: AbsoluteAxisCode, min: i32, max: i32, flat: i32) -> UinputAbsSetup {
    UinputAbsSetup::new(code, AbsInfo::new(0, min, max, 0, flat, 0))
}

impl Injector {
    pub fn new(target: SharedTarget) -> Result<Self> {
        let mut keys = AttributeSet::<KeyCode>::new();
        for c in 1..=248u16 {
            keys.insert(KeyCode::new(c));
        }
        for b in MOUSE_BUTTONS {
            keys.insert(b);
        }
        let mut rels = AttributeSet::<RelativeAxisCode>::new();
        for r in [
            RelativeAxisCode::REL_X,
            RelativeAxisCode::REL_Y,
            RelativeAxisCode::REL_WHEEL,
            RelativeAxisCode::REL_HWHEEL,
            RelativeAxisCode::REL_WHEEL_HI_RES,
            RelativeAxisCode::REL_HWHEEL_HI_RES,
        ] {
            rels.insert(r);
        }
        let kbm = VirtualDevice::builder()?
            .name("Streetlight keyboard/mouse")
            .input_id(InputId::new(BusType::BUS_VIRTUAL, 0x5354, 0x0001, 1))
            .with_keys(&keys)?
            .with_relative_axes(&rels)?
            .build()?;

        let mut abs_keys = AttributeSet::<KeyCode>::new();
        for b in MOUSE_BUTTONS {
            abs_keys.insert(b);
        }
        let mut abs_dev = VirtualDevice::builder()?
            .name("Streetlight absolute pointer")
            .input_id(InputId::new(BusType::BUS_VIRTUAL, 0x5354, 0x0002, 1))
            .with_keys(&abs_keys)?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_X, 0, 65535, 0))?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_Y, 0, 65535, 0))?
            .build()?;

        let mut tkeys = AttributeSet::<KeyCode>::new();
        tkeys.insert(KeyCode::BTN_TOUCH);
        let mut props = AttributeSet::<evdev::PropType>::new();
        props.insert(evdev::PropType::DIRECT);
        let mut touch = VirtualDevice::builder()?
            .name("Streetlight touchscreen")
            .input_id(InputId::new(BusType::BUS_VIRTUAL, 0x5354, 0x0003, 1))
            .with_properties(&props)?
            .with_keys(&tkeys)?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_X, 0, 65535, 0))?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_Y, 0, 65535, 0))?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_MT_SLOT, 0, 9, 0))?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_MT_TRACKING_ID, 0, 65535, 0))?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_MT_POSITION_X, 0, 65535, 0))?
            .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_MT_POSITION_Y, 0, 65535, 0))?
            .build()?;

        let mut kbm = kbm;
        // uinput creation precedes compositor discovery. Wait before the first
        // event, otherwise KWin can discard it while adding the new devices.
        for dev in [&mut kbm, &mut abs_dev, &mut touch] {
            if let Some(sys) = sysname(dev) {
                if !kwin_found(&sys) { tracing::warn!("compositor did not discover input device {sys}"); }
            }
        }
        // Relative motion must reach games 1:1; only our virtual mouse is changed.
        if let Some(sys) = sysname(&mut kbm) {
            kwin_set(&sys, "pointerAccelerationProfileFlat", "b", "true");
            kwin_set(&sys, "pointerAcceleration", "d", "0");
        }
        Ok(Self { kbm, abs: abs_dev, touch, pads: HashMap::new(), touch_slots: [false; 10], target, applied_generation: u64::MAX, map: None, last_abs: (u16::MAX, u16::MAX), ei: None, no_dualsense: false, text: None, pen: None })
    }

    /// Pick up a new stream target: rescale absolute pointer coordinates into the whole
    /// desktop (KWin maps absolute pointers across all outputs) and pin the touchscreen
    /// to the streamed output.
    fn sync_target(&mut self) {
        let t = self.target.lock().unwrap().clone();
        if t.generation == self.applied_generation {
            return;
        }
        self.applied_generation = t.generation;
        self.map = t.map;
        tracing::info!("input mapped to output '{}' ({:?})", t.name, t.map);
        if t.name.is_empty() {
            return;
        }
        if let Some(sys) = sysname(&mut self.touch)
            && !kwin_set(&sys, "outputName", "s", &t.name)
        {
            tracing::warn!("couldn't map touchscreen {sys} to {}", t.name);
        }
        self.map_pen(&t.name);
    }

    /// Pins the pen to the streamed output, as the touchscreen is.
    fn map_pen(&mut self, output: &str) {
        if let Some(sys) = self.pen.as_mut().and_then(|pen| sysname(&mut pen.dev))
            && !kwin_set(&sys, "outputName", "s", output)
        {
            tracing::warn!("couldn't map the pen {sys} to {output}");
        }
    }

    fn pen(&mut self, state: PenState) -> Result<()> {
        if self.pen.is_none() {
            if !state.near { return Ok(()); }
            let mut pen = pen::Pen::new()?;
            if let Some(sys) = sysname(&mut pen.dev) && !kwin_found(&sys) {
                tracing::warn!("compositor did not discover the pen {sys}");
            }
            self.pen = Some(pen);
            let output = self.target.lock().unwrap().name.clone();
            if !output.is_empty() { self.map_pen(&output); }
        }
        self.pen.as_mut().map_or(Ok(()), |pen| pen.set(state))
    }

    /// Through KWin, or as a US keyboard's keys when it takes no text
    fn type_text(&mut self, text: &str) -> Result<()> {
        if self.text.as_mut().is_some_and(|sender| sender.type_text(text)) { return Ok(()); }
        // The first text, or KWin has restarted
        self.text = match text::TextSender::connect() {
            Ok(sender) => Some(sender),
            Err(error) => {
                tracing::warn!("typing only what a US keyboard has: {error:#}");
                None
            }
        };
        if self.text.as_mut().is_some_and(|sender| sender.type_text(text)) { return Ok(()); }
        for (code, shift) in text.chars().filter_map(text::us_key) {
            if shift { self.kbm.emit(&[key(42, 1), syn()])?; }
            self.kbm.emit(&[key(code, 1), syn()])?;
            self.kbm.emit(&[key(code, 0), syn()])?;
            if shift { self.kbm.emit(&[key(42, 0), syn()])?; }
        }
        Ok(())
    }

    /// The libei sink for the current target, if its app is in gamescope.
    /// Connects once per target generation.
    fn gamescope_sink(&mut self) -> Option<&mut GamescopeSink> {
        let (generation, gamescope) = {
            let t = self.target.lock().unwrap();
            (t.generation, t.gamescope.clone())
        };
        let Some(gs) = gamescope else {
            self.ei = None;
            return None;
        };
        if self.ei.as_ref().is_none_or(|s| s.generation != generation) {
            self.ei = None;
            let sender = match &gs.ei_socket {
                Some(path) => match ei::EiSender::connect(path) {
                    Ok(s) => {
                        tracing::info!("keyboard, mouse and touch go to gamescope through {} ({}x{})", path.display(), gs.app_size.0, gs.app_size.1);
                        Some(s)
                    }
                    Err(e) => {
                        tracing::warn!("keyboard, mouse and touch withheld: {e:#}");
                        None
                    }
                },
                None => {
                    tracing::warn!("keyboard, mouse and touch withheld: this gamescope has no libei socket (gamepads still go through)");
                    None
                }
            };
            self.ei = Some(GamescopeSink { generation, sender, translator: ei::Translator::default(), app_size: gs.app_size, pointer: gs.pointer });
        }
        self.ei.as_mut()
    }

    pub fn inject(&mut self, ev: &InputEvent) -> Result<()> {
        if !ev.is_gamepad()
            && let Some(sink) = self.gamescope_sink()
        {
            if sink.sender.is_some() { sink.pointer.lock().unwrap().record(ev, Instant::now()); }
            let evs = sink.translator.translate(ev, sink.app_size);
            if let Some(sender) = &mut sink.sender
                && !evs.into_iter().all(|e| sender.send(e))
            {
                tracing::warn!("libei connection to gamescope ended; keyboard, mouse and touch withheld");
                sink.sender = None;
            }
            return Ok(());
        }
        if matches!(ev, InputEvent::MouseAbs { .. } | InputEvent::Touch { .. } | InputEvent::Pen(_)) {
            self.sync_target();
        }
        match *ev {
            InputEvent::Key { code, down } => self.kbm.emit(&[key(code, down as i32), syn()])?,
            InputEvent::MouseMove { dx, dy } => self.kbm.emit(&[rel(RelativeAxisCode::REL_X, dx), rel(RelativeAxisCode::REL_Y, dy), syn()])?,
            InputEvent::MouseAbs { x, y } => {
                let (mut x, y) = self.map.map_or((x, y), |m| m.map(x, y));
                // evdev drops an ABS value equal to the previous one, so a repeat (e.g. after
                // relative motion moved the cursor away) would be ignored. Nudge by one unit.
                if (x, y) == self.last_abs {
                    x ^= 1;
                }
                self.last_abs = (x, y);
                self.abs.emit(&[abs(AbsoluteAxisCode::ABS_X, x as i32), abs(AbsoluteAxisCode::ABS_Y, y as i32), syn()])?
            }
            InputEvent::MouseButton { button, down } => self.kbm.emit(&[key(button_code(button).0, down as i32), syn()])?,
            InputEvent::Scroll { dx, dy } => {
                let mut evs = Vec::with_capacity(5);
                if dy != 0 {
                    evs.push(rel(RelativeAxisCode::REL_WHEEL_HI_RES, dy));
                    if dy.abs() >= 120 {
                        evs.push(rel(RelativeAxisCode::REL_WHEEL, dy / 120));
                    }
                }
                if dx != 0 {
                    evs.push(rel(RelativeAxisCode::REL_HWHEEL_HI_RES, dx));
                    if dx.abs() >= 120 {
                        evs.push(rel(RelativeAxisCode::REL_HWHEEL, dx / 120));
                    }
                }
                evs.push(syn());
                self.kbm.emit(&evs)?
            }
            InputEvent::Touch { id, phase, x, y } => self.touch(id, phase, x, y)?,
            InputEvent::Gamepad(state) => self.gamepad(PadKind::Xbox, state)?,
            InputEvent::PadState { kind, state } => self.gamepad(kind, state)?,
            InputEvent::PadMotion(m) => if let Some(pad) = self.dualsense(m.id) { pad.motion(&m)? },
            InputEvent::PadTouchpad { id, fingers } => if let Some(pad) = self.dualsense(id) { pad.touchpad(fingers)? },
            InputEvent::PadBattery { id, percent, charging } => if let Some(pad) = self.dualsense(id) { pad.battery(percent, charging)? },
            InputEvent::Pen(state) => self.pen(state)?,
            InputEvent::Text(ref text) => self.type_text(text)?,
            InputEvent::Scoped { .. } => {},
            InputEvent::GamepadDisconnected { id } => {
                self.pads.remove(&id);
            }
        }
        Ok(())
    }

    fn touch(&mut self, id: u8, phase: TouchPhase, x: u16, y: u16) -> Result<()> {
        let slot = (id as usize).min(9);
        let mut evs = vec![abs(AbsoluteAxisCode::ABS_MT_SLOT, slot as i32)];
        match phase {
            TouchPhase::Down => {
                self.touch_slots[slot] = true;
                evs.push(abs(AbsoluteAxisCode::ABS_MT_TRACKING_ID, id as i32));
                evs.push(abs(AbsoluteAxisCode::ABS_MT_POSITION_X, x as i32));
                evs.push(abs(AbsoluteAxisCode::ABS_MT_POSITION_Y, y as i32));
            }
            TouchPhase::Move => {
                evs.push(abs(AbsoluteAxisCode::ABS_MT_POSITION_X, x as i32));
                evs.push(abs(AbsoluteAxisCode::ABS_MT_POSITION_Y, y as i32));
            }
            TouchPhase::Up => {
                self.touch_slots[slot] = false;
                evs.push(abs(AbsoluteAxisCode::ABS_MT_TRACKING_ID, -1));
            }
        }
        let any = self.touch_slots.iter().any(|s| *s);
        evs.push(key(KeyCode::BTN_TOUCH.0, any as i32));
        if phase != TouchPhase::Up {
            evs.push(abs(AbsoluteAxisCode::ABS_X, x as i32));
            evs.push(abs(AbsoluteAxisCode::ABS_Y, y as i32));
        }
        evs.push(syn());
        self.touch.emit(&evs)?;
        Ok(())
    }

    fn dualsense(&mut self, id: u8) -> Option<&mut dualsense::VirtualDualSense> {
        match self.pads.get_mut(&id).map(|p| &mut p.dev) {
            Some(PadDevice::DualSense(pad)) => Some(pad),
            _ => None,
        }
    }

    fn gamepad(&mut self, kind: PadKind, s: GamepadState) -> Result<()> {
        if self.pads.get(&s.id).is_some_and(|p| p.kind != kind) {
            self.pads.remove(&s.id);
        }
        if !self.pads.contains_key(&s.id) {
            let pad = match VirtualPad::new(s.id, kind, !self.no_dualsense) {
                Err(error) if kind != PadKind::Xbox => {
                    tracing::warn!("gamepad {} is an Xbox pad, as a DualSense can't be made: {error:#}", s.id);
                    self.no_dualsense = true;
                    VirtualPad::new(s.id, kind, false)?
                }
                pad => pad?,
            };
            self.pads.insert(s.id, pad);
            tracing::info!("gamepad {} connected", s.id);
        }
        let VirtualPad { dev, state: prev, .. } = self.pads.get_mut(&s.id).unwrap();
        let dev = match dev {
            PadDevice::DualSense(pad) => {
                pad.set_state(&s)?;
                *prev = s;
                return Ok(());
            }
            PadDevice::Xbox(dev) => dev,
        };
        let mut evs = Vec::with_capacity(24);
        const MAP: [(u32, KeyCode); 11] = [
            (pb::A, KeyCode::BTN_SOUTH),
            (pb::B, KeyCode::BTN_EAST),
            (pb::X, KeyCode::BTN_NORTH),
            (pb::Y, KeyCode::BTN_WEST),
            (pb::LB, KeyCode::BTN_TL),
            (pb::RB, KeyCode::BTN_TR),
            (pb::BACK, KeyCode::BTN_SELECT),
            (pb::START, KeyCode::BTN_START),
            (pb::GUIDE, KeyCode::BTN_MODE),
            (pb::LS, KeyCode::BTN_THUMBL),
            (pb::RS, KeyCode::BTN_THUMBR),
        ];
        let changed = s.buttons ^ prev.buttons;
        for (bit, code) in MAP {
            if changed & bit != 0 {
                evs.push(key(code.0, (s.buttons & bit != 0) as i32));
            }
        }
        let hat = |neg: u32, pos: u32| -> i32 { (s.buttons & pos != 0) as i32 - (s.buttons & neg != 0) as i32 };
        let axes = [
            (AbsoluteAxisCode::ABS_X, s.lx as i32, prev.lx as i32),
            (AbsoluteAxisCode::ABS_Y, -(s.ly as i32).max(-32767), -(prev.ly as i32).max(-32767)),
            (AbsoluteAxisCode::ABS_RX, s.rx as i32, prev.rx as i32),
            (AbsoluteAxisCode::ABS_RY, -(s.ry as i32).max(-32767), -(prev.ry as i32).max(-32767)),
            (AbsoluteAxisCode::ABS_Z, s.lt as i32, prev.lt as i32),
            (AbsoluteAxisCode::ABS_RZ, s.rt as i32, prev.rt as i32),
            (AbsoluteAxisCode::ABS_HAT0X, hat(pb::LEFT, pb::RIGHT), i32::MIN),
            (AbsoluteAxisCode::ABS_HAT0Y, hat(pb::UP, pb::DOWN), i32::MIN),
        ];
        for (code, v, old) in axes {
            if v != old {
                evs.push(abs(code, v));
            }
        }
        evs.push(syn());
        dev.emit(&evs)?;
        *prev = s;
        Ok(())
    }

    pub fn has_pads(&self) -> bool { !self.pads.is_empty() }

    /// Motor commands and light bars to send to the viewer now. Call every few milliseconds
    /// while there are pads: a game that uses rumble is blocked until it's answered here.
    pub fn take_feedback(&mut self) -> Vec<PadFeedback> {
        let now = Instant::now();
        self.pads.values_mut().flat_map(|pad| match pad.poll(now) {
            Ok(feedback) => feedback,
            Err(error) => { tracing::debug!(%error, "read virtual pad force feedback"); Vec::new() }
        }).collect()
    }
}

fn new_pad(id: u8) -> Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    for k in [
        KeyCode::BTN_SOUTH,
        KeyCode::BTN_EAST,
        KeyCode::BTN_NORTH,
        KeyCode::BTN_WEST,
        KeyCode::BTN_TL,
        KeyCode::BTN_TR,
        KeyCode::BTN_SELECT,
        KeyCode::BTN_START,
        KeyCode::BTN_MODE,
        KeyCode::BTN_THUMBL,
        KeyCode::BTN_THUMBR,
    ] {
        keys.insert(k);
    }
    let name = format!("Streetlight gamepad {id}");
    let mut feedback = AttributeSet::<FFEffectCode>::new();
    feedback.insert(FFEffectCode::FF_RUMBLE);
    // Xbox 360 IDs so SDL / Steam / games pick a standard mapping.
    Ok(VirtualDevice::builder()?
        .name(&name)
        .input_id(InputId::new(BusType::BUS_USB, 0x045e, 0x028e, 0x110))
        .with_keys(&keys)?
        .with_ff(&feedback)?
        .with_ff_effects_max(MAX_EFFECTS)
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_X, -32768, 32767, 128))?
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_Y, -32768, 32767, 128))?
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_RX, -32768, 32767, 128))?
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_RY, -32768, 32767, 128))?
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_Z, 0, 255, 0))?
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_RZ, 0, 255, 0))?
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_HAT0X, -1, 1, 0))?
        .with_absolute_axis(&abs_axis(AbsoluteAxisCode::ABS_HAT0Y, -1, 1, 0))?
        .build()?)
}

/// "eventN" for a uinput device we created.
fn sysname(dev: &mut VirtualDevice) -> Option<String> {
    let p = dev.enumerate_dev_nodes_blocking().ok()?.find_map(|p| p.ok())?;
    p.file_name()?.to_str().map(String::from)
}

/// Waits up to half a second for KWin to take a new device.
fn kwin_found(sys: &str) -> bool {
    (0..20).any(|_| {
        let ready = std::process::Command::new("busctl")
            .args(["--user", "--timeout=1", "get-property", "org.kde.KWin",
                &format!("/org/kde/KWin/InputDevice/{sys}"), "org.kde.KWin.InputDevice", "enabled"])
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .status().is_ok_and(|s| s.success());
        if !ready { std::thread::sleep(std::time::Duration::from_millis(25)); }
        ready
    })
}

/// Set an org.kde.KWin.InputDevice property (KDE-only; harmless no-op elsewhere).
fn kwin_set(sys: &str, prop: &str, sig: &str, value: &str) -> bool {
    std::process::Command::new("busctl")
        .args(["--user", "set-property", "org.kde.KWin", &format!("/org/kde/KWin/InputDevice/{sys}"), "org.kde.KWin.InputDevice", prop, sig, value])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::{FFReplay, FFTrigger};

    fn effect(low: u16, high: u16, length: u16, delay: u16) -> FFEffectData {
        FFEffectData { direction: 0, trigger: FFTrigger::default(), replay: FFReplay { length, delay },
            kind: FFEffectKind::Rumble { strong_magnitude: low, weak_magnitude: high } }
    }

    fn cmd(low: u16, high: u16, duration_ms: u16) -> Option<PadRumble> {
        Some(PadRumble { id: 1, low, high, duration_ms })
    }

    /// gamescope's pointer: drawn where the viewer put it, gone 3 s after the mouse rests or once
    /// relative motion moves it somewhere only the game knows, and never at a game-hidden place.
    #[test]
    fn the_drawn_pointer_follows_the_mouse_and_rests() {
        let (mut pointer, start) = (DrawnPointer::default(), Instant::now());
        let mut cursor = DrawnCursor::new((1281, 721));
        let hidden = |c: &streetlight_proto::cursor::Snapshot| !c.position.visible && !c.position.hidden_by_app();
        assert!(hidden(&cursor.follow(&pointer, start)), "nothing until the mouse moves");
        pointer.record(&InputEvent::MouseAbs { x: 65535, y: 32768 }, start);
        let shown = cursor.follow(&pointer, start);
        assert_eq!((shown.position.x, shown.position.y, shown.position.visible), (1280, 360, true));
        assert!(shown.bitmap.as_ref().is_some_and(|b| b.valid() && b.id == shown.position.shape_id));
        assert_eq!(cursor.follow(&pointer, start).position.serial, shown.position.serial, "no news, same serial");
        let later = start + DrawnPointer::LINGER;
        assert!(hidden(&cursor.follow(&pointer, later)));
        pointer.record(&InputEvent::Scroll { dx: 0, dy: 120 }, later);
        assert!(cursor.follow(&pointer, later).position.visible, "any mouse input shows it");
        pointer.record(&InputEvent::MouseMove { dx: 5, dy: 0 }, later);
        assert!(hidden(&cursor.follow(&pointer, later)));
    }

    #[test]
    fn rumble_runs_for_its_length_and_repeats_its_stop() {
        let (mut r, t) = (Rumble::default(), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        assert_eq!(r.poll(1, t), None, "an idle pad sends nothing");
        assert!(r.upload(0, effect(500, 300, 200, 50)));
        r.play(0, 1, t);
        assert_eq!(r.poll(1, t), None, "still in its delay");
        assert_eq!(r.poll(1, at(50)), cmd(500, 300, 200));
        assert_eq!(r.poll(1, at(60)), None);
        assert_eq!(r.poll(1, at(250)), cmd(0, 0, 0));
        assert_eq!(r.poll(1, at(255)), None);
        assert_eq!(r.poll(1, at(280)), cmd(0, 0, 0));
        assert_eq!(r.poll(1, at(310)), cmd(0, 0, 0));
        assert_eq!(r.poll(1, at(900)), None);
    }

    #[test]
    fn endless_rumble_is_renewed_until_stopped() {
        let (mut r, t) = (Rumble::default(), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        r.upload(0, effect(500, 0, 0, 0));
        r.play(0, 1, t);
        assert_eq!(r.poll(1, t), cmd(500, 0, 1000));
        assert_eq!(r.poll(1, at(399)), None);
        assert_eq!(r.poll(1, at(400)), cmd(500, 0, 1000));
        assert_eq!(r.poll(1, at(60_000)), cmd(500, 0, 1000));
        r.play(0, 0, at(60_001));
        assert_eq!(r.poll(1, at(60_001)), cmd(0, 0, 0));
    }

    #[test]
    fn effects_add_up_and_one_ending_leaves_the_other() {
        let (mut r, t) = (Rumble::default(), Instant::now());
        r.upload(0, effect(40_000, 10, 0, 0));
        r.upload(1, effect(40_000, 20, 0, 0));
        r.upload(2, effect(0, 0, 100, 0));
        r.play(0, 1, t);
        assert_eq!(r.poll(1, t), cmd(40_000, 10, 1000));
        r.play(2, 1, t);
        assert_eq!(r.poll(1, t), None, "another program's silence doesn't cut it off");
        r.play(1, 1, t);
        assert_eq!(r.poll(1, t), cmd(u16::MAX, 30, 1000));
        r.erase(0);
        assert_eq!(r.poll(1, t), cmd(40_000, 20, 1000));
        // Uploading over a playing effect changes it in place.
        r.upload(1, effect(7, 8, 0, 0));
        assert_eq!(r.poll(1, t), cmd(7, 8, 1000));
        assert!(!r.upload(16, effect(1, 1, 0, 0)));
    }
}
