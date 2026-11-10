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

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};

const PLUGIN: &str = "streetlight-placement";

pub struct Placement {
    file: PathBuf,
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
        tracing::info!(output, "new windows go to the stream's monitor");
        Ok(Self { file })
    }
}

impl Drop for Placement {
    fn drop(&mut self) {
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
    }
}
