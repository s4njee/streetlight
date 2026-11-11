//! Windows of an app stream onto the stream's monitor.
//!
//! KWin opens a new window on the active screen, which at the start of a
//! stream is the PC's own (Steam Big Picture opened on the main monitor,
//! not the stream's). While a stream runs an app, a KWin script sends every
//! new normal window to the stream's output (KWin keeps a full-screen
//! window full screen on the new output), and sends it back there if it
//! goes full screen elsewhere (games pick a monitor of their own), but
//! only twice: a game that keeps returning to its monitor is left there.
//! Moving it back and forth made Final Fantasy VII Remake rebuild its
//! swapchain over and over until the PC ran out of memory and froze, and
//! an earlier version also toggled full screen off and on after each move,
//! which such a game answers by going full screen on its monitor again.
//! Every move is logged as a KWin warning (`journalctl --user -t
//! kwin_wayland | grep streetlight`). Only windows that open during the
//! stream are touched; the script is unloaded when the stream ends.
//! Loaded through KWin's scripting D-Bus API with `busctl`.
//!
//! The script also registers a shortcut with no key, [`FOCUS`], which the
//! host invokes through kglobalaccel ([`focus`]) when the client presses
//! something: the top window on the stream's monitor gets the keyboard
//! focus back if a window elsewhere took it. A game without focus gets no
//! controller (Steam Input feeds the focused game only; Final Fantasy VII
//! got nothing while a desktop app on the PC's monitor had focus), and
//! keys and clicks would go to the wrong window.
//!
//! The stream's monitor is also made the primary one while the stream
//! runs ([`Primary`]): Wine games go full screen on the X11 primary
//! monitor, which Xwayland takes from KWin's output priority (a client
//! can't set it there), so Forza Horizon went back to DP-3 each time it
//! went full screen until the cap above left it there. Plasma moves the
//! primary monitor's panel and desktop with it, so the PC's monitors get
//! their order back when the stream ends, before its monitor goes (or
//! KScreen would remember the stream's monitor as the primary one).

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const PLUGIN: &str = "streetlight-placement";
/// The script's shortcut that focuses the stream's monitor
const FOCUS: &str = "Streetlight: focus the stream";
/// At most one focus request this often
const FOCUS_EVERY: Duration = Duration::from_secs(2);

/// A placement script is loaded (one stream at a time)
static LOADED: AtomicBool = AtomicBool::new(false);
static LAST_FOCUS: Mutex<Option<Instant>> = Mutex::new(None);

pub struct Placement {
    file: PathBuf,
    _primary: Primary,
}

/// Outputs by priority (the first is the primary), from KScreen's JSON;
/// disabled outputs (priority 0) left out
fn parse_priorities(json: &[u8]) -> Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Doc {
        outputs: Vec<Out>,
    }
    #[derive(serde::Deserialize)]
    struct Out {
        name: String,
        #[serde(default)]
        priority: u32,
    }
    let mut outs: Vec<Out> = serde_json::from_slice::<Doc>(json)?.outputs.into_iter().filter(|o| o.priority > 0).collect();
    outs.sort_by_key(|o| o.priority);
    Ok(outs.into_iter().map(|o| o.name).collect())
}

fn priorities() -> Result<Vec<String>> {
    let out = Command::new("kscreen-doctor").arg("-j").output().context("running kscreen-doctor")?;
    anyhow::ensure!(out.status.success(), "kscreen-doctor -j: {}", out.status);
    parse_priorities(&out.stdout)
}

fn set_priorities(order: &[String]) -> Result<()> {
    let status = Command::new("kscreen-doctor")
        .args(order.iter().enumerate().map(|(i, name)| format!("output.{name}.priority.{}", i + 1)))
        .stdout(std::process::Stdio::null())
        .status()
        .context("running kscreen-doctor")?;
    anyhow::ensure!(status.success(), "kscreen-doctor failed: {status}");
    Ok(())
}

/// `order` with `first` moved to the front
fn with_first(order: &[String], first: &str) -> Vec<String> {
    std::iter::once(first.to_string()).chain(order.iter().filter(|n| *n != first).cloned()).collect()
}

/// `before`'s order for the outputs there now, any others after them
fn restored(before: &[String], now: &[String]) -> Vec<String> {
    let mut order: Vec<String> = before.iter().filter(|n| now.contains(n)).cloned().collect();
    order.extend(now.iter().filter(|n| !before.contains(n)).cloned());
    order
}

/// The stream's monitor as the primary one until dropped. On a thread of
/// its own: the output can show up in KScreen after the stream starts, and
/// KScreen can apply a saved configuration to it a moment later, so it
/// checks for 10 s and sets it at most 3 times.
struct Primary {
    stop: Arc<AtomicBool>,
    /// The order before the stream, once it was changed
    before: Arc<Mutex<Option<Vec<String>>>>,
}

impl Primary {
    fn start(output: &str) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let before = Arc::new(Mutex::new(None));
        let (output, stop2, before2) = (output.to_string(), stop.clone(), before.clone());
        std::thread::spawn(move || {
            let mut sets = 0;
            for _ in 0..20 {
                if stop2.load(Ordering::SeqCst) || sets >= 3 {
                    return;
                }
                match priorities() {
                    Ok(order) if order.contains(&output) && order[0] != output => {
                        let mut b = before2.lock().unwrap_or_else(|e| e.into_inner());
                        // Not after the stream ended, and the first order is the PC's own
                        if stop2.load(Ordering::SeqCst) {
                            return;
                        }
                        b.get_or_insert_with(|| order.clone());
                        match set_priorities(&with_first(&order, &output)) {
                            Ok(()) => {
                                sets += 1;
                                tracing::info!(output, was = order[0], "the stream's monitor is the primary one");
                            }
                            Err(e) => {
                                tracing::warn!("making the stream's monitor primary: {e:#}");
                                return;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!("reading monitor priorities: {e:#}");
                        return;
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        Self { stop, before }
    }
}

impl Drop for Primary {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let Some(before) = self.before.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let result = priorities().and_then(|now| {
            let order = restored(&before, &now);
            if order == now { Ok(()) } else { set_priorities(&order) }
        });
        match result {
            Ok(()) => tracing::info!(primary = before[0], "monitor priorities restored"),
            Err(e) => tracing::warn!("restoring monitor priorities: {e:#}"),
        }
    }
}

fn busctl(args: &[&str]) -> Result<String> {
    let out = Command::new("busctl").arg("--user").arg("call").arg("org.kde.KWin").args(args).output().context("running busctl")?;
    if !out.status.success() {
        bail!("busctl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn script(output: &str) -> String {
    // The name as a JS string literal
    let name = serde_json::to_string(output).unwrap_or_else(|_| "\"\"".into());
    let focus = serde_json::to_string(FOCUS).expect("a str");
    format!(
        r#"// Streetlight: windows opened during an app stream go to its monitor
const NAME = {name};
// Times a window is brought back after going full screen elsewhere
const RETURNS = 2;
const returned = {{}};
function target() {{ return workspace.screens.find(o => o.name === NAME); }}
function log(w, what) {{
    console.warn(`streetlight: ${{what}}: "${{w.caption}}" (${{w.resourceClass}}) from ${{w.output ? w.output.name : "?"}}, full screen ${{w.fullScreen}}`);
}}
function place(w, why) {{
    const t = target();
    if (!t || !w || !w.normalWindow || w.output === t) return;
    log(w, why);
    workspace.sendClientToScreen(w, t);
}}
workspace.windowAdded.connect(w => {{
    place(w, "new window to the stream's monitor");
    // A game going full screen on another monitor comes back, a few times
    w.fullScreenChanged.connect(() => {{
        const t = target();
        if (!w.fullScreen || !t || w.output === t) return;
        const id = String(w.internalId);
        returned[id] = (returned[id] || 0) + 1;
        if (returned[id] > RETURNS) {{
            if (returned[id] === RETURNS + 1) log(w, "left on its own monitor, it keeps going back");
            return;
        }}
        place(w, "back to the stream's monitor");
    }});
}});
workspace.windowRemoved.connect(w => {{ delete returned[String(w.internalId)]; }});
// The host's: the stream's monitor gets the focus back when the client
// presses something and a window elsewhere has it
registerShortcut({focus}, {focus}, "", () => {{
    const t = target();
    const a = workspace.activeWindow;
    if (!t || (a && a.output === t)) return;
    const top = workspace.stackingOrder.filter(w => w.output === t && w.normalWindow && !w.minimized).pop();
    if (!top) return;
    console.warn(`streetlight: focus to the stream's monitor: "${{top.caption}}" (${{top.resourceClass}}), from "${{a ? a.caption : ""}}"`);
    workspace.activeWindow = top;
}});
"#
    )
}

impl Placement {
    /// Starts placing new windows on `output` (a KWin connector name,
    /// `Virtual-…`) until dropped.
    pub fn start(output: &str) -> Result<Self> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).context("XDG_RUNTIME_DIR not set")?.join("streetlight");
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("placement.js");
        std::fs::write(&file, script(output))?;
        // One stream at a time: a script left by a host that didn't stop cleanly goes first
        let _ = busctl(&["/Scripting", "org.kde.kwin.Scripting", "unloadScript", "s", PLUGIN]);
        let loaded = busctl(&["/Scripting", "org.kde.kwin.Scripting", "loadScript", "ss", &file.to_string_lossy(), PLUGIN])?;
        // "i 3": the script's id
        let id: i32 = loaded.split_whitespace().nth(1).and_then(|s| s.parse().ok()).context("loadScript's reply")?;
        anyhow::ensure!(id >= 0, "KWin didn't load the placement script");
        busctl(&[&format!("/Scripting/Script{id}"), "org.kde.kwin.Script", "run"])?;
        LOADED.store(true, Ordering::SeqCst);
        tracing::info!(output, "new windows go to the stream's monitor");
        Ok(Self { file, _primary: Primary::start(output) })
    }
}

/// The client pressed something: focus the stream's monitor if a window
/// elsewhere has the focus. Returns at once; at most every [`FOCUS_EVERY`],
/// and nothing without a placement script.
pub fn focus() {
    if !LOADED.load(Ordering::SeqCst) {
        return;
    }
    {
        let mut last = LAST_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < FOCUS_EVERY) {
            return;
        }
        *last = Some(Instant::now());
    }
    std::thread::spawn(|| {
        let out = Command::new("busctl")
            .args(["--user", "call", "org.kde.kglobalaccel", "/component/kwin", "org.kde.kglobalaccel.Component", "invokeShortcut", "s", FOCUS])
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => tracing::warn!("focusing the stream's monitor: {}", String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => tracing::warn!("focusing the stream's monitor: {e}"),
        }
    });
}

impl Drop for Placement {
    fn drop(&mut self) {
        LOADED.store(false, Ordering::SeqCst);
        if let Err(e) = busctl(&["/Scripting", "org.kde.kwin.Scripting", "unloadScript", "s", PLUGIN]) {
            tracing::warn!("unloading the placement script: {e:#}");
        }
        let _ = std::fs::remove_file(&self.file);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn script_quotes_the_output_name() {
        let s = super::script(r#"Virtual-a"b"#);
        assert!(s.contains(r#"const NAME = "Virtual-a\"b";"#));
    }

    #[test]
    fn script_never_toggles_full_screen_and_caps_returns() {
        let s = super::script("Virtual-x");
        assert!(!s.contains("fullScreen = "), "{s}");
        assert!(s.contains("const RETURNS = 2;"));
        assert!(s.contains(r#"registerShortcut("Streetlight: focus the stream""#));
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn priorities_come_in_order_without_disabled_outputs() {
        let json = br#"{"outputs":[
            {"name":"HDMI-A-1","priority":2,"enabled":true},
            {"name":"Virtual-x","priority":3},
            {"name":"DP-1","priority":0,"enabled":false},
            {"name":"DP-3","priority":1}]}"#;
        assert_eq!(super::parse_priorities(json).unwrap(), names(&["DP-3", "HDMI-A-1", "Virtual-x"]));
    }

    #[test]
    fn the_stream_goes_first_and_the_pc_gets_its_order_back() {
        let before = names(&["DP-3", "HDMI-A-1", "Virtual-x"]);
        let during = super::with_first(&before, "Virtual-x");
        assert_eq!(during, names(&["Virtual-x", "DP-3", "HDMI-A-1"]));
        assert_eq!(super::restored(&before, &during), before);
        // The stream's monitor already gone, a monitor plugged in meanwhile
        assert_eq!(super::restored(&before, &names(&["HDMI-A-1", "DP-2", "DP-3"])), names(&["DP-3", "HDMI-A-1", "DP-2"]));
    }
}
