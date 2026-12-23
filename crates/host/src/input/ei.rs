//! Keyboard and mouse into an app's gamescope through its libei server
//! (docs/GAMESCOPE.md, G2). gamescope's headless backend reads no evdev
//! devices, so the uinput keyboard and mice would reach the desktop instead.
//! Events sent here go only to that gamescope's own socket.
//!
//! gamescope gives each client one device with pointer, absolute pointer,
//! button, scroll and keyboard, but no touch: a touch drives the pointer and
//! the left button with one finger. Absolute positions are in the app's
//! pixels, and its discrete scroll is in 120ths of a notch, positive down.

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

use anyhow::{Context as _, Result};
use reis::{PendingRequestResult, ei};
use streetlight_proto::control::{InputEvent, MouseButton, TouchPhase};

/// One input event as libei takes it
#[derive(Debug, Clone, PartialEq)]
pub enum Ev {
    Key { code: u32, down: bool },
    Motion { dx: f32, dy: f32 },
    /// In the app's pixels
    Abs { x: f32, y: f32 },
    Button { code: u32, down: bool },
    /// 120 per notch, positive right and down
    Scroll { dx: i32, dy: i32 },
    /// For KWin only, as gamescope takes no text
    Text(String),
    /// An X11 key symbol pressed and let go, among the text
    Symbol(u32),
}

/// What a sender may ask of gamescope's server
const GAMESCOPE: [&str; 5] = ["ei_keyboard", "ei_pointer", "ei_pointer_absolute", "ei_button", "ei_scroll"];
/// A program may take a key later than text sent after it; this lets it catch up.
const AFTER_SYMBOL: std::time::Duration = std::time::Duration::from_millis(20);

const BTN_LEFT: u32 = 0x110;

fn button_code(b: MouseButton) -> u32 {
    match b {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
        MouseButton::Back => 0x113,
        MouseButton::Forward => 0x114,
    }
}

/// Turns client events into libei ones. Holds which finger, if any, is the pointer.
#[derive(Debug, Default)]
pub struct Translator {
    finger: Option<u8>,
    /// The pen is down, as the left button
    pen: bool,
}

impl Translator {
    /// `size` is the app's size in pixels; gamepad events give nothing
    pub fn translate(&mut self, ev: &InputEvent, size: (u32, u32)) -> Vec<Ev> {
        let px = |x: u16, y: u16| Ev::Abs {
            x: x as f32 / 65535.0 * size.0.saturating_sub(1) as f32,
            y: y as f32 / 65535.0 * size.1.saturating_sub(1) as f32,
        };
        match *ev {
            InputEvent::Key { code, down } => vec![Ev::Key { code: code as u32, down }],
            InputEvent::MouseMove { dx, dy } => vec![Ev::Motion { dx: dx as f32, dy: dy as f32 }],
            InputEvent::MouseAbs { x, y } => vec![px(x, y)],
            InputEvent::MouseButton { button, down } => vec![Ev::Button { code: button_code(button), down }],
            // The client's wheel is evdev's, positive up; libei's is positive down
            InputEvent::Scroll { dx, dy } => vec![Ev::Scroll { dx, dy: -dy }],
            InputEvent::Touch { id, phase, x, y } => match (phase, self.finger) {
                (TouchPhase::Down, None) => {
                    self.finger = Some(id);
                    vec![px(x, y), Ev::Button { code: BTN_LEFT, down: true }]
                }
                (TouchPhase::Move, Some(f)) if f == id => vec![px(x, y)],
                (TouchPhase::Up, Some(f)) if f == id => {
                    self.finger = None;
                    vec![Ev::Button { code: BTN_LEFT, down: false }]
                }
                // Other fingers: gamescope has no touch to give them to
                _ => vec![],
            },
            // gamescope has no tablet either: the pen is the pointer.
            InputEvent::Pen(pen) => {
                let down = pen.near && pen.touching;
                let button = (down != self.pen).then_some(Ev::Button { code: BTN_LEFT, down });
                self.pen = down;
                pen.near.then(|| px(pen.x, pen.y)).into_iter().chain(button).collect()
            }
            // gamescope takes keys only, on a US layout
            InputEvent::Text(ref text) => text.chars().filter_map(super::text::us_key).flat_map(|(code, shift)| {
                let key = |code: u16, down| Ev::Key { code: code.into(), down };
                let shifted = |down| shift.then(|| key(42, down));
                [shifted(true), Some(key(code, true)), Some(key(code, false)), shifted(false)].into_iter().flatten()
            }).collect(),
            InputEvent::Gamepad(_) | InputEvent::GamepadDisconnected { .. } | InputEvent::Scoped { .. }
            | InputEvent::PadState { .. } | InputEvent::PadMotion(_) | InputEvent::PadTouchpad { .. } | InputEvent::PadBattery { .. } => vec![],
        }
    }
}

/// A libei sender connected to one gamescope, or to KWin for text, on a thread of its own so its
/// server's events are answered while no input comes
pub struct EiSender {
    tx: Option<mpsc::Sender<Ev>>,
    wake: UnixStream,
    thread: Option<JoinHandle<()>>,
    ready: mpsc::Receiver<()>,
    layout: Arc<Mutex<(String, u32)>>,
}

impl EiSender {
    pub fn connect(path: &Path) -> Result<Self> {
        let socket = UnixStream::connect(path).with_context(|| format!("connecting to {}", path.display()))?;
        Self::over(socket, &path.display().to_string(), &GAMESCOPE)
    }

    /// Over a connected socket, for a device with these interfaces
    pub fn over(socket: UnixStream, name: &str, wants: &'static [&'static str]) -> Result<Self> {
        let ctx = ei::Context::new(socket).context("libei context")?;
        let (wake, wake_rx) = UnixStream::pair()?;
        wake_rx.set_nonblocking(true)?;
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready) = mpsc::channel();
        let name = name.to_owned();
        let layout = Arc::<Mutex<(String, u32)>>::default();
        let told = layout.clone();
        let thread = std::thread::Builder::new().name("libei".into()).spawn(move || {
            match run(&ctx, &rx, &wake_rx, wants, &ready_tx, &told) {
                Ok(()) => tracing::debug!("libei {name}: done"),
                Err(e) => tracing::info!("libei {name}: {e:#}"),
            }
        })?;
        Ok(Self { tx: Some(tx), wake, thread: Some(thread), ready, layout })
    }

    /// Waits until the server has a device that takes this input; false when it has none.
    pub fn ready(&self, timeout: std::time::Duration) -> bool {
        self.ready.recv_timeout(timeout).is_ok()
    }

    /// The keymap of the server's keyboard, as text, and the number of the layout in use
    pub fn layout(&self) -> (String, u32) { self.layout.lock().unwrap().clone() }

    /// False once the connection has ended
    pub fn send(&mut self, ev: Ev) -> bool {
        let ok = self.tx.as_ref().is_some_and(|tx| tx.send(ev).is_ok());
        ok && (&self.wake).write_all(&[1]).is_ok()
    }
}

impl Drop for EiSender {
    fn drop(&mut self) {
        self.tx = None;
        let _ = (&self.wake).write_all(&[0]);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Events waiting for the device, at most this many (a second of typing and moving)
const QUEUE: usize = 512;

#[derive(Default)]
struct Device {
    device: Option<ei::Device>,
    interfaces: HashMap<String, reis::Object>,
    emulating: bool,
}

fn run(ctx: &ei::Context, rx: &mpsc::Receiver<Ev>, wake: &UnixStream, wants: &[&str], ready: &mpsc::Sender<()>, layout: &Mutex<(String, u32)>) -> Result<()> {
    let mut serial = 0u32;
    let mut sequence = 0u32;
    let mut connection: Option<ei::Connection> = None;
    let mut seats: HashMap<ei::Seat, HashMap<String, u64>> = HashMap::new();
    let mut dev = Device::default();
    let mut queue: VecDeque<Ev> = VecDeque::new();
    let mut fds = [
        libc::pollfd { fd: ctx.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        // SAFETY: both descriptors stay open for the call; the array's length is passed
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(e).context("poll");
        }
        if fds[0].revents != 0 {
            match ctx.read() {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => anyhow::bail!("the server closed the connection"),
                Err(e) => return Err(e).context("read"),
            }
            while let Some(ev) = ctx.pending_event() {
                let PendingRequestResult::Request(ev) = ev else { continue };
                match ev {
                    ei::Event::Handshake(h, ei::handshake::Event::HandshakeVersion { .. }) => {
                        h.handshake_version(1);
                        h.name("streetlight");
                        h.context_type(ei::handshake::ContextType::Sender);
                        for i in ["ei_callback", "ei_connection", "ei_seat", "ei_device", "ei_pingpong"].iter().chain(wants) {
                            h.interface_version(i, 1);
                        }
                        h.finish();
                    }
                    ei::Event::Handshake(_, ei::handshake::Event::Connection { serial: s, connection: c }) => {
                        serial = s;
                        connection = Some(c);
                    }
                    ei::Event::Connection(_, ei::connection::Event::Seat { seat }) => {
                        seats.insert(seat, HashMap::new());
                    }
                    ei::Event::Connection(_, ei::connection::Event::Ping { ping }) => ping.done(0),
                    ei::Event::Connection(_, ei::connection::Event::Disconnected { reason, explanation, .. }) => {
                        anyhow::bail!("the server disconnected us ({reason:?}: {explanation:?})")
                    }
                    ei::Event::Seat(seat, ei::seat::Event::Capability { mask, interface }) => {
                        seats.entry(seat).or_default().insert(interface, mask);
                    }
                    ei::Event::Seat(seat, ei::seat::Event::Done) => {
                        let caps = seats.get(&seat).cloned().unwrap_or_default();
                        let mask = wants.iter().filter_map(|i| caps.get(*i)).fold(0, |a, m| a | m);
                        seat.bind(mask);
                    }
                    ei::Event::Seat(_, ei::seat::Event::Device { device }) => {
                        dev = Device { device: Some(device), ..Default::default() };
                    }
                    ei::Event::Device(_, ei::device::Event::Interface { object }) => {
                        dev.interfaces.insert(object.interface().to_owned(), object);
                    }
                    ei::Event::Device(device, ei::device::Event::Resumed { serial: s }) => {
                        serial = s;
                        device.start_emulating(serial, sequence);
                        sequence = sequence.wrapping_add(1);
                        dev.emulating = true;
                        tracing::info!("libei: device ready ({} interfaces)", dev.interfaces.len());
                        if wants.iter().any(|i| dev.interfaces.contains_key(*i)) { let _ = ready.send(()); }
                    }
                    ei::Event::Keyboard(_, ei::keyboard::Event::Keymap { size, keymap, .. }) => {
                        use std::os::unix::fs::FileExt;
                        let mut text = vec![0; size as usize];
                        match std::fs::File::from(keymap).read_exact_at(&mut text, 0) {
                            Ok(()) => layout.lock().unwrap().0 = String::from_utf8_lossy(&text).trim_end_matches('\0').to_owned(),
                            Err(error) => tracing::warn!("libei: the keyboard layout can't be read: {error}"),
                        }
                    }
                    ei::Event::Keyboard(_, ei::keyboard::Event::Modifiers { group, .. }) => layout.lock().unwrap().1 = group,
                    ei::Event::Device(_, ei::device::Event::Paused { serial: s }) => {
                        serial = s;
                        dev.emulating = false;
                    }
                    ei::Event::Device(_, ei::device::Event::Destroyed { serial: s }) => {
                        serial = s;
                        dev = Device::default();
                    }
                    _ => {}
                }
            }
        }
        if fds[1].revents != 0 {
            let mut buf = [0u8; 256];
            while matches!((&*wake).read(&mut buf), Ok(n) if n > 0) {}
        }
        loop {
            match rx.try_recv() {
                Ok(ev) => {
                    if queue.len() == QUEUE {
                        queue.pop_front();
                    }
                    queue.push_back(ev);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(d) = dev.device.as_ref().filter(|_| dev.emulating) {
                        d.stop_emulating(serial);
                    }
                    if let Some(c) = &connection {
                        c.disconnect();
                    }
                    let _ = ctx.flush();
                    return Ok(());
                }
            }
        }
        if dev.emulating
            && let Some(d) = &dev.device
        {
            while let Some(ev) = queue.pop_front() {
                let symbol = match ev { Ev::Symbol(symbol) => Some(symbol), _ => None };
                emit(&dev, ev);
                d.frame(serial, now_us());
                if let Some(symbol) = symbol {
                    text_symbol(&dev, symbol, false);
                    d.frame(serial, now_us());
                    if matches!(queue.front(), Some(Ev::Text(_))) {
                        let _ = ctx.flush();
                        std::thread::sleep(AFTER_SYMBOL);
                    }
                }
            }
        }
        let _ = ctx.flush();
    }
}

fn text_symbol(dev: &Device, symbol: u32, down: bool) {
    if let Some(t) = dev.interfaces.get("ei_text").cloned().and_then(|o| o.downcast::<ei::Text>()) {
        t.keysym(symbol, if down { ei::keyboard::KeyState::Press } else { ei::keyboard::KeyState::Released });
    }
}

fn emit(dev: &Device, ev: Ev) {
    let get = |name: &str| dev.interfaces.get(name).cloned();
    match ev {
        Ev::Key { code, down } => {
            if let Some(k) = get("ei_keyboard").and_then(|o| o.downcast::<ei::Keyboard>()) {
                k.key(code, if down { ei::keyboard::KeyState::Press } else { ei::keyboard::KeyState::Released });
            }
        }
        Ev::Motion { dx, dy } => {
            if let Some(p) = get("ei_pointer").and_then(|o| o.downcast::<ei::Pointer>()) {
                p.motion_relative(dx, dy);
            }
        }
        Ev::Abs { x, y } => {
            if let Some(p) = get("ei_pointer_absolute").and_then(|o| o.downcast::<ei::PointerAbsolute>()) {
                p.motion_absolute(x, y);
            }
        }
        Ev::Button { code, down } => {
            if let Some(b) = get("ei_button").and_then(|o| o.downcast::<ei::Button>()) {
                b.button(code, if down { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released });
            }
        }
        Ev::Scroll { dx, dy } => {
            if let Some(s) = get("ei_scroll").and_then(|o| o.downcast::<ei::Scroll>()) {
                s.scroll_discrete(dx, dy);
            }
        }
        Ev::Text(text) => {
            if let Some(t) = get("ei_text").and_then(|o| o.downcast::<ei::Text>()) {
                t.utf8(&text);
            }
        }
        Ev::Symbol(symbol) => text_symbol(dev, symbol, true),
    }
}

/// CLOCK_MONOTONIC in microseconds, as libei's frame timestamps are
fn now_us() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `t` is a valid timespec to write into
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (1921, 1081);

    #[test]
    fn pointer_positions_are_app_pixels() {
        let mut t = Translator::default();
        assert_eq!(t.translate(&InputEvent::MouseAbs { x: 0, y: 65535 }, SIZE), vec![Ev::Abs { x: 0.0, y: 1080.0 }]);
        assert_eq!(t.translate(&InputEvent::MouseAbs { x: 65535, y: 0 }, SIZE), vec![Ev::Abs { x: 1920.0, y: 0.0 }]);
    }

    #[test]
    fn wheel_up_is_negative_for_libei() {
        let mut t = Translator::default();
        assert_eq!(t.translate(&InputEvent::Scroll { dx: 120, dy: 240 }, SIZE), vec![Ev::Scroll { dx: 120, dy: -240 }]);
    }

    #[test]
    fn first_finger_is_the_pointer() {
        let mut t = Translator::default();
        let touch = |id, phase| InputEvent::Touch { id, phase, x: 0, y: 0 };
        let abs = Ev::Abs { x: 0.0, y: 0.0 };
        let left = |down| Ev::Button { code: BTN_LEFT, down };
        assert_eq!(t.translate(&touch(3, TouchPhase::Down), SIZE), vec![abs.clone(), left(true)]);
        assert_eq!(t.translate(&touch(4, TouchPhase::Down), SIZE), vec![]);
        assert_eq!(t.translate(&touch(4, TouchPhase::Move), SIZE), vec![]);
        assert_eq!(t.translate(&touch(3, TouchPhase::Move), SIZE), vec![abs.clone()]);
        assert_eq!(t.translate(&touch(4, TouchPhase::Up), SIZE), vec![]);
        assert_eq!(t.translate(&touch(3, TouchPhase::Up), SIZE), vec![left(false)]);
        assert_eq!(t.translate(&touch(4, TouchPhase::Down), SIZE), vec![abs.clone(), left(true)]);
    }

    #[test]
    fn a_pen_is_the_pointer() {
        let mut t = Translator::default();
        let pen = |touching| InputEvent::Pen(streetlight_proto::control::PenState { near: true, touching, ..Default::default() });
        let (abs, left) = (Ev::Abs { x: 0.0, y: 0.0 }, |down| Ev::Button { code: BTN_LEFT, down });
        assert_eq!(t.translate(&pen(false), SIZE), vec![abs.clone()]);
        assert_eq!(t.translate(&pen(true), SIZE), vec![abs.clone(), left(true)]);
        assert_eq!(t.translate(&pen(true), SIZE), vec![abs]);
        assert_eq!(t.translate(&InputEvent::Pen(Default::default()), SIZE), vec![left(false)]);
    }

    #[test]
    fn text_is_typed_on_a_us_keyboard() {
        let mut t = Translator::default();
        let key = |code, down| Ev::Key { code, down };
        assert_eq!(t.translate(&InputEvent::Text("éaB".into()), SIZE),
            vec![key(30, true), key(30, false), key(42, true), key(48, true), key(48, false), key(42, false)]);
    }

    #[test]
    fn gamepads_are_not_for_libei() {
        let mut t = Translator::default();
        assert!(t.translate(&InputEvent::GamepadDisconnected { id: 0 }, SIZE).is_empty());
    }
}
