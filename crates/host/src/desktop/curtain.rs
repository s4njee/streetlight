//! The privacy screen (DESK-8, "curtain mode" in the protocol): the PC's own monitors go dark while
//! a viewer uses the desktop, and with [`CurtainMode::local_input`] off its keyboards and mice are
//! grabbed too.
//!
//! The person at the PC can always end it with Ctrl+Alt+Shift+Esc. A thread of the curtain's own
//! watches for that, whatever the stream is doing: on the grabbed keyboards themselves, or through
//! KDE's global shortcuts when they aren't grabbed. It gives the keyboards back, locks the session,
//! so that the desktop isn't handed to whoever pressed the keys, and brings the monitors back.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ashpd::zbus;
use evdev::{Device, EventSummary, KeyCode};
use futures_util::StreamExt;
use serde_json::Value;
use streetlight_proto::control::CurtainMode;

/// Why a viewer's stream ends when someone at the PC ends the privacy screen.
pub(super) const ENDED_AT_PC: &str = "the privacy screen was ended at the PC";
/// How long after that no viewer may start one again, or longer while the PC stays locked.
const PAUSE: Duration = Duration::from_secs(60);
/// When someone at the PC last ended a privacy screen.
static ENDED: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) struct Curtain {
    shared: Arc<Shared>,
    watcher: Option<std::thread::JoinHandle<()>>,
}

struct Shared {
    displays: Mutex<Displays>,
    /// Held only for moments, so that the way out never waits for KWin.
    input: Mutex<LocalInput>,
    block_input: bool,
    /// Someone at the PC ended it: nothing may be hidden or grabbed again.
    released: AtomicBool,
    stop: AtomicBool,
}

struct Displays {
    keep: Vec<String>,
    hidden: BTreeMap<String, Output>,
}

#[derive(Clone)]
struct Output {
    id: u64,
    name: String,
    x: i64,
    y: i64,
    priority: u64,
}

impl Curtain {
    pub(super) fn begin(
        mode: CurtainMode,
        keep: Vec<String>,
        arrange: &mut Command,
    ) -> Result<Self> {
        let paused = ENDED.lock().unwrap().is_some_and(|at| at.elapsed() < PAUSE || locked());
        ensure!(!paused, "someone at the PC ended the privacy screen; try again once the PC is unlocked, after a minute");
        let mut curtain = Self {
            shared: Arc::new(Shared {
                displays: Mutex::new(Displays { keep, hidden: BTreeMap::new() }),
                input: Mutex::default(),
                block_input: !mode.local_input,
                released: AtomicBool::new(false),
                stop: AtomicBool::new(false),
            }),
            watcher: None,
        };
        // The way out first: nothing goes dark without it.
        curtain.shared.grab()?;
        curtain.watcher = Some(curtain.shared.clone().watch()?);
        curtain.shared.displays.lock().unwrap().hide(arrange)?;
        Ok(curtain)
    }

    /// Also covers a keyboard, mouse, or monitor connected during a stream.
    pub(super) fn refresh(&self) -> Result<()> {
        self.shared.grab()?;
        let mut displays = self.shared.displays.lock().unwrap();
        ensure!(!self.released(), ENDED_AT_PC);
        displays.hide(&mut Command::new("kscreen-doctor"))
    }

    /// Whether someone at the PC ended it.
    pub(super) fn released(&self) -> bool {
        self.shared.released.load(Ordering::Acquire)
    }
}

impl Drop for Curtain {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        self.shared.displays.lock().unwrap().restore();
    }
}

impl Shared {
    fn grab(&self) -> Result<()> {
        ensure!(!self.released.load(Ordering::Acquire), ENDED_AT_PC);
        if !self.block_input {
            return Ok(());
        }
        let current = local_devices()?;
        let known = self.input.lock().unwrap().known.clone();
        let mut new = Vec::new();
        for name in current.difference(&known) {
            if let Some(device) = capture_device(name)? {
                new.push((name.clone(), device));
            }
        }
        let mut input = self.input.lock().unwrap();
        // The way out may have been taken meanwhile; then the new grabs go with `new`.
        ensure!(!self.released.load(Ordering::Acquire), ENDED_AT_PC);
        input.grabbed.retain(|name, _| current.contains(name));
        input.grabbed.extend(new);
        input.known = current;
        Ok(())
    }

    /// Starts watching for the way out, and returns once it works.
    fn watch(self: Arc<Self>) -> Result<std::thread::JoinHandle<()>> {
        let (ready, started) = mpsc::channel();
        let thread = std::thread::Builder::new().name("sl-curtain".into()).spawn(move || {
            let asked = if self.block_input {
                let _ = ready.send(Ok(()));
                self.watch_keyboards()
            } else {
                match self.watch_shortcut(&ready) {
                    Ok(asked) => asked,
                    Err(error) => {
                        // `begin` still waits when it was never set up. Lost later, the monitors
                        // come back and the stream ends: nothing stays dark without a way out.
                        let lost = ready.send(Err(error)).is_err() && !self.stop.load(Ordering::Acquire);
                        if lost {
                            tracing::error!("lost the PC's way out of the privacy screen; ending it");
                        }
                        lost
                    }
                }
            };
            if asked {
                self.release();
            }
        })?;
        match started.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(thread),
            Ok(Err(error)) => Err(error).context("could not set up Ctrl+Alt+Shift+Esc, the PC's way out of the privacy screen"),
            Err(_) => bail!("KDE did not set up Ctrl+Alt+Shift+Esc, the PC's way out of the privacy screen"),
        }
    }

    /// Reads the grabbed keyboards until the way out is asked for (true) or the curtain ends.
    fn watch_keyboards(&self) -> bool {
        let mut chord = Chord::default();
        while !self.stop.load(Ordering::Acquire) {
            let mut fds: Vec<libc::pollfd> = self.input.lock().unwrap().grabbed.values()
                .map(|device| libc::pollfd { fd: device.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
            // A device unplugged meanwhile only cuts the wait short. The timeout sees new ones.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 100) };
            if ready <= 0 {
                continue;
            }
            let mut idle = true;
            for (name, device) in &mut self.input.lock().unwrap().grabbed {
                let Ok(events) = device.fetch_events() else { continue };
                for event in events {
                    idle = false;
                    if let EventSummary::Key(_, key, value) = event.destructure()
                        && chord.key(name, key, value != 0)
                    {
                        return true;
                    }
                }
            }
            if idle {
                // An unplugged device stays ready until the next refresh drops it.
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        false
    }

    /// The same for KDE's own shortcut, for keyboards that stay the PC's.
    fn watch_shortcut(&self, ready: &mpsc::Sender<Result<()>>) -> Result<bool> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            let bus = zbus::Connection::session().await?;
            let accel = zbus::Proxy::new(&bus, "org.kde.kglobalaccel", "/kglobalaccel", "org.kde.KGlobalAccel").await?;
            let action = [COMPONENT, "end-privacy-screen", "Streetlight", "End the privacy screen"];
            accel.call_method("doRegister", &(&action[..],)).await?;
            const SET_PRESENT: u32 = 2;
            // Without NoAutoloading: a shortcut chosen in System Settings stays.
            let set: Vec<(Vec<i32>,)> = accel
                .call("setShortcutKeys", &(&action[..], vec![(vec![WAY_OUT_QT, 0, 0, 0],)], SET_PRESENT)).await?;
            ensure!(set.iter().any(|(keys,)| keys.first().is_some_and(|&key| key != 0)), "another program has that shortcut");
            let path = format!("/component/{COMPONENT}");
            let component = zbus::Proxy::new(&bus, "org.kde.kglobalaccel", path, "org.kde.kglobalaccel.Component").await?;
            let mut pressed = component.receive_signal("globalShortcutPressed").await?;
            let _ = ready.send(Ok(()));
            let asked = loop {
                tokio::select! {
                    signal = pressed.next() => {
                        let signal = signal.context("KDE's shortcuts went away")?;
                        let (_, name, _): (String, String, i64) = signal.body().deserialize()?;
                        if name == action[1] { break true; }
                    }
                    () = tokio::time::sleep(Duration::from_millis(100)) => {
                        if self.stop.load(Ordering::Acquire) { break false; }
                    }
                }
            };
            // The key is the desktop's again until the next privacy screen.
            let _ = accel.call_method("setInactive", &(&action[..],)).await;
            Ok(asked)
        })
    }

    /// The way out. Each step goes on whether or not the one before it worked.
    fn release(&self) {
        tracing::warn!("someone at the PC ended the privacy screen");
        self.released.store(true, Ordering::Release);
        *ENDED.lock().unwrap() = Some(Instant::now());
        self.input.lock().unwrap().grabbed.clear();
        if let Err(error) = lock_session() {
            tracing::error!("could not lock the PC before its monitors come back: {error:#}");
        }
        self.displays.lock().unwrap().restore();
    }
}

const COMPONENT: &str = "streetlight_host";
/// Ctrl+Alt+Shift+Esc as Qt has it.
const WAY_OUT_QT: i32 = 0x0400_0000 | 0x0800_0000 | 0x0200_0000 | 0x0100_0000;

/// The keys held on the PC's own keyboards, together: a chord may span two of them.
#[derive(Default)]
struct Chord(HashMap<String, HashSet<KeyCode>>);

impl Chord {
    /// Takes one key's change; true when it completes Ctrl+Alt+Shift+Esc.
    fn key(&mut self, device: &str, key: KeyCode, down: bool) -> bool {
        let held = self.0.entry(device.to_owned()).or_default();
        if !down {
            held.remove(&key);
            return false;
        }
        held.insert(key);
        let any = |keys: [KeyCode; 2]| self.0.values().any(|held| keys.iter().any(|key| held.contains(key)));
        any([KeyCode::KEY_ESC; 2])
            && any([KeyCode::KEY_LEFTCTRL, KeyCode::KEY_RIGHTCTRL])
            && any([KeyCode::KEY_LEFTALT, KeyCode::KEY_RIGHTALT])
            && any([KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_RIGHTSHIFT])
    }
}

fn screen_saver(method: &str) -> Result<Value> {
    bus(&["call", "org.freedesktop.ScreenSaver", "/ScreenSaver", "org.freedesktop.ScreenSaver", method])
}

fn locked() -> bool {
    screen_saver("GetActive").is_ok_and(|reply| reply["data"][0].as_bool() == Some(true))
}

/// Whether the desktop is behind its lock, or might be: only a session without a lock screen
/// counts as open when it doesn't answer.
pub(super) fn behind_lock() -> bool {
    might_be_locked(&screen_saver("GetActive"))
}

fn might_be_locked(reply: &Result<Value>) -> bool {
    match reply {
        Ok(reply) => reply["data"][0].as_bool() != Some(false),
        Err(error) => !error.to_string().contains("not provided by any .service files"),
    }
}

/// Locks the session, and waits for the lock to show.
fn lock_session() -> Result<()> {
    screen_saver("Lock")?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !locked() {
        ensure!(Instant::now() < deadline, "the session did not lock");
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

impl Displays {
    fn hide(&mut self, arrange: &mut Command) -> Result<()> {
        let active = outputs(true)?;
        ensure!(
            self.keep
                .iter()
                .all(|name| active.iter().any(|output| &output.name == name)),
            "KWin lost a curtain capture output"
        );
        let mut changed = arrange.get_args().next().is_some();
        for output in active {
            if self.keep.contains(&output.name) {
                continue;
            }
            arrange.arg(format!("output.{}.disable", output.id));
            self.hidden.entry(output.name.clone()).or_insert(output);
            changed = true;
        }
        if changed {
            command(arrange).context("blanking local displays")?;
            ensure!(
                outputs(true)?
                    .iter()
                    .all(|output| self.keep.contains(&output.name)),
                "KWin left a local display enabled"
            );
        }
        Ok(())
    }

    /// Brings the PC's monitors back, once: after a second try, they stay as KWin has them.
    fn restore(&mut self) {
        for attempt in 1..=2 {
            if self.hidden.is_empty() {
                return;
            }
            match self.enable() {
                Ok(()) => self.hidden.clear(),
                Err(error) => tracing::error!(attempt, "could not bring the PC's monitors back after the privacy screen: {error:#}"),
            }
        }
    }

    fn enable(&self) -> Result<()> {
        let mut arrange = Command::new("kscreen-doctor");
        for output in outputs(false)? {
            if let Some(previous) = self.hidden.get(&output.name) {
                arrange
                    .arg(format!("output.{}.enable", output.id))
                    .arg(format!(
                        "output.{}.position.{},{}",
                        output.id, previous.x, previous.y
                    ))
                    .arg(format!(
                        "output.{}.priority.{}",
                        output.id, previous.priority
                    ));
            }
        }
        if arrange.get_args().next().is_some() {
            command(&mut arrange)?;
        }
        Ok(())
    }
}

fn outputs(enabled_only: bool) -> Result<Vec<Output>> {
    let value: Value = serde_json::from_slice(&command(Command::new("kscreen-doctor").arg("-j"))?)?;
    value["outputs"]
        .as_array()
        .context("KWin did not report its outputs")?
        .iter()
        .filter(|out| {
            out["connected"].as_bool() == Some(true)
                // KScreen omits "enabled" for screencast-owned outputs.
                && (!enabled_only || out["enabled"].as_bool() != Some(false))
        })
        .map(|out| {
            Ok(Output {
                id: out["id"].as_u64().context("KWin output has no id")?,
                name: out["name"]
                    .as_str()
                    .context("KWin output has no name")?
                    .to_owned(),
                x: out["pos"]["x"].as_i64().unwrap_or_default(),
                y: out["pos"]["y"].as_i64().unwrap_or_default(),
                priority: out["priority"].as_u64().unwrap_or_default().max(1),
            })
        })
        .collect()
}

#[derive(Default)]
struct LocalInput {
    known: HashSet<String>,
    grabbed: BTreeMap<String, Device>,
}

/// The event nodes of the input devices KWin has now.
fn local_devices() -> Result<HashSet<String>> {
    let listed = bus(&[
        "get-property",
        "org.kde.KWin",
        "/org/kde/KWin/InputDevice",
        "org.kde.KWin.InputDeviceManager",
        "devicesSysNames",
    ])?;
    let listed = listed["data"]
        .as_array()
        .context("KWin did not list local input devices")?;
    Ok(listed
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| {
            name.strip_prefix("event")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
        })
        .map(str::to_owned)
        .collect())
}

fn capture_device(name: &str) -> Result<Option<Device>> {
    let sysfs = Path::new("/sys/class/input").join(name);
    if streetlight_input(&sysfs) {
        return Ok(None);
    }
    let object = format!("/org/kde/KWin/InputDevice/{name}");
    let properties = bus(&[
        "call",
        "org.kde.KWin",
        &object,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        "s",
        "org.kde.KWin.InputDevice",
    ])?;
    let props = &properties["data"][0];
    ensure!(props.is_object(), "KWin did not describe {name}");
    let is = |property: &str| props[property]["data"].as_bool() == Some(true);
    let label = props["name"]["data"].as_str().unwrap_or(name);
    if !["keyboard", "pointer", "touch", "tabletTool"]
        .iter()
        .any(|p| is(p))
        || matches!(
            label,
            "Power Button" | "Sleep Button" | "Lid Switch" | "Video Bus"
        )
    {
        return Ok(None);
    }
    let path = Path::new("/dev/input").join(name);
    let mut device = Device::open(&path).with_context(|| {
        format!(
            "the host may not block the PC's keyboard and mouse: it can't open {label} at {}. \
             Blank the monitors only, or see docs/DESKTOP-ACCESS.md",
            path.display()
        )
    })?;
    device.set_nonblocking(true)?;
    device
        .grab()
        .with_context(|| format!("curtain mode cannot grab local input {label}"))?;
    Ok(Some(device))
}

fn streetlight_input(sysfs: &Path) -> bool {
    // Read the IDs before opening the node. uinput permission enables injection even on
    // systems that give this user no permission to open the resulting evdev outputs.
    let ids = sysfs.join("device/id");
    let id = |name: &str| {
        std::fs::read_to_string(ids.join(name))
            .ok()
            .and_then(|contents| u16::from_str_radix(contents.trim(), 16).ok())
    };
    id("bustype") == Some(evdev::BusType::BUS_VIRTUAL.0)
        && id("vendor") == Some(0x5354)
        && matches!(id("product"), Some(1..=3))
}

fn bus(args: &[&str]) -> Result<Value> {
    let output = command(
        Command::new("busctl")
            .args(["--user", "--timeout=2s", "--json=short"])
            .args(args),
    )?;
    Ok(serde_json::from_slice(&output)?)
}

/// Runs a command for its output. One that hangs is killed, so that it can't keep the PC's
/// monitors dark.
pub(super) fn command(cmd: &mut Command) -> Result<Vec<u8>> {
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {:?}", cmd.get_program()))?;
    let pid = child.id() as libc::pid_t;
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(child.wait_with_output());
    });
    let result = match result.recv_timeout(Duration::from_secs(10)) {
        Ok(result) => result?,
        Err(_) => {
            // Not yet waited for, so the PID is still the child's.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            bail!("{:?} did not finish", cmd.get_program());
        }
    };
    ensure!(
        result.status.success(),
        "{:?}: {}",
        cmd.get_program(),
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(result.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_out_takes_either_side_and_several_keyboards_but_only_all_four_keys() {
        let mut chord = Chord::default();
        assert!(!chord.key("event1", KeyCode::KEY_RIGHTCTRL, true));
        assert!(!chord.key("event1", KeyCode::KEY_LEFTALT, true));
        assert!(!chord.key("event1", KeyCode::KEY_ESC, true), "Shift is missing");
        assert!(!chord.key("event1", KeyCode::KEY_ESC, false));
        assert!(!chord.key("event2", KeyCode::KEY_LEFTSHIFT, true));
        assert!(!chord.key("event2", KeyCode::KEY_Q, true));
        assert!(chord.key("event2", KeyCode::KEY_ESC, true));
        chord.key("event2", KeyCode::KEY_ESC, false);
        chord.key("event1", KeyCode::KEY_LEFTALT, false);
        assert!(!chord.key("event1", KeyCode::KEY_ESC, true), "Alt was let go");
    }

    #[test]
    fn only_a_session_that_says_so_or_has_no_lock_screen_counts_as_open() {
        assert!(!might_be_locked(&Ok(serde_json::json!({"type": "b", "data": [false]}))));
        assert!(might_be_locked(&Ok(serde_json::json!({"type": "b", "data": [true]}))));
        assert!(might_be_locked(&Ok(serde_json::json!({}))));
        assert!(might_be_locked(&Err(anyhow::anyhow!("\"busctl\": Call failed: Connection timed out"))));
        assert!(!might_be_locked(&Err(anyhow::anyhow!(
            "\"busctl\": Call failed: The name org.freedesktop.ScreenSaver was not provided by any .service files"))));
    }

    #[test]
    fn a_command_gives_its_output_or_its_error() {
        assert_eq!(command(Command::new("echo").arg("hi")).unwrap(), b"hi\n");
        let error = command(Command::new("sh").args(["-c", "echo no >&2; exit 3"])).unwrap_err();
        assert!(error.to_string().ends_with("no"), "{error}");
    }
}
