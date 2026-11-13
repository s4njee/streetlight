//! Apps inside their own headless gamescope (docs/GAMESCOPE.md): the command
//! that starts one, and finding the PipeWire node it streams.
//!
//! gamescope runs in the app's process group with `exec`, so the group
//! leader's PID is gamescope's, and its node is the one whose PipeWire
//! client has that PID (`pipewire.sec.pid`, from the socket's credentials).

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::app::RunningApp;
use crate::config::App;

/// What `STREETLIGHT_OUTPUT` says for an app in gamescope
pub const OUTPUT: &str = "gamescope";

/// How long gamescope gets to start and publish its stream
const NODE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Launched {
    pub app: RunningApp,
    pub node_id: u32,
}

/// Starts `app` in a headless gamescope of `width`×`height` at `fps` and waits
/// for its video node. gamescope always stops with the stream: it has no
/// screen, so a game left running in it would be out of sight and reach.
pub fn launch(app: &App, width: u32, height: u32, fps: u32) -> Result<Launched> {
    let command = app.command.as_deref().context("an app in gamescope needs a command")?;
    if !installed() {
        bail!("gamescope isn't installed on the host");
    }
    if uses_steam(command) && steam_running() {
        bail!("quit Steam on the PC first: it's already running there, so '{}' would open on the desktop instead of in gamescope", app.name);
    }
    let line = command_line(command, width, height, fps, &app.gamescope_args);
    let mut running = RunningApp::spawn(app, &line, true, OUTPUT, width, height)?;
    let node_id = wait_for_node(&mut running)?;
    tracing::info!("app '{}' in gamescope {} ({width}x{height}@{fps}), node {node_id}", app.id, running.pid);
    Ok(Launched { app: running, node_id })
}

/// The shell line: gamescope replaces the shell, and runs the app's own
/// command in a shell of its own
pub fn command_line(command: &str, width: u32, height: u32, fps: u32, extra: &[String]) -> String {
    let mut line = format!("exec gamescope --backend headless -W {width} -H {height} -r {fps}");
    for arg in extra {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    line.push_str(" -- sh -c ");
    line.push_str(&quote(command));
    line
}

/// One shell word, single-quoted
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Whether the command starts Steam (`steam …`, `/usr/bin/steam …`)
pub fn uses_steam(command: &str) -> bool {
    command.split_whitespace().map(|t| t.trim_matches(['\'', '"'])).any(|t| t == "steam" || t.ends_with("/steam"))
}

/// A process of ours named `steam`
fn steam_running() -> bool {
    let uid = unsafe { libc::getuid() };
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            && e.metadata().is_ok_and(|m| m.uid() == uid)
            && std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "steam")
    })
}

fn installed() -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| is_executable(&d.join("gamescope"))))
}

fn is_executable(p: &Path) -> bool {
    p.metadata().is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
}

fn wait_for_node(app: &mut RunningApp) -> Result<u32> {
    let deadline = Instant::now() + NODE_TIMEOUT;
    loop {
        if !app.running() {
            bail!("gamescope exited before it started streaming (is the command right?)");
        }
        let out = Command::new("pw-dump").output().context("pw-dump (PipeWire's tools)")?;
        if let Ok(dump) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
            && let Some(id) = find_node(&dump, app.pid)
        {
            return Ok(id);
        }
        if Instant::now() >= deadline {
            bail!("gamescope {} published no video stream within {}s", app.pid, NODE_TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The `Video/Source` node whose client has PID `pid`, in `pw-dump`'s output
fn find_node(dump: &serde_json::Value, pid: u32) -> Option<u32> {
    let objects = dump.as_array()?;
    let props = |o: &serde_json::Value| o.pointer("/info/props").cloned().unwrap_or_default();
    let clients: Vec<u64> = objects
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Client" && props(o)["pipewire.sec.pid"].as_u64() == Some(pid as u64))
        .filter_map(|o| o["id"].as_u64())
        .collect();
    objects
        .iter()
        .find(|o| {
            let p = props(o);
            o["type"] == "PipeWire:Interface:Node"
                && p["media.class"] == "Video/Source"
                && p["client.id"].as_u64().is_some_and(|c| clients.contains(&c))
        })
        .and_then(|o| o["id"].as_u64())
        .map(|id| id as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_quotes_the_app_and_extra_flags() {
        let line = command_line("exec retroarch -L 'my core.so'", 1920, 1080, 60, &["--framerate-limit".into(), "60".into()]);
        assert_eq!(
            line,
            r#"exec gamescope --backend headless -W 1920 -H 1080 -r 60 '--framerate-limit' '60' -- sh -c 'exec retroarch -L '\''my core.so'\'''"#
        );
        // The shell parses it back to the original command
        let out = Command::new("sh").arg("-c").arg(line.replacen("exec gamescope", "printf '%s\\n'", 1)).output().unwrap();
        let words: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
        assert_eq!(words.last(), Some(&"exec retroarch -L 'my core.so'"));
    }

    #[test]
    fn steam_commands_are_recognised() {
        assert!(uses_steam("steam steam://open/bigpicture"));
        assert!(uses_steam("exec /usr/bin/steam -gamepadui"));
        assert!(!uses_steam("vkcube"));
        assert!(!uses_steam("steam-run ./game"));
    }

    #[test]
    fn node_is_found_by_its_clients_pid() {
        let dump = serde_json::json!([
            { "id": 72, "type": "PipeWire:Interface:Client", "info": { "props": { "pipewire.sec.pid": 86519 } } },
            { "id": 73, "type": "PipeWire:Interface:Client", "info": { "props": { "pipewire.sec.pid": 1234 } } },
            { "id": 90, "type": "PipeWire:Interface:Node", "info": { "props": { "media.class": "Video/Source", "client.id": 73 } } },
            { "id": 85, "type": "PipeWire:Interface:Node", "info": { "props": { "media.class": "Audio/Sink", "client.id": 72 } } },
            { "id": 86, "type": "PipeWire:Interface:Node", "info": { "props": { "media.class": "Video/Source", "client.id": 72 } } }
        ]);
        assert_eq!(find_node(&dump, 86519), Some(86));
        assert_eq!(find_node(&dump, 1234), Some(90));
        assert_eq!(find_node(&dump, 5), None);
    }
}
