//! Apps inside their own headless gamescope (docs/GAMESCOPE.md): the command
//! that starts one, and finding the PipeWire node it streams.
//!
//! gamescope runs in the app's process group with `exec`, so the group
//! leader's PID is gamescope's, and its node is the one whose PipeWire
//! client has that PID (`pipewire.sec.pid`, from the socket's credentials).
//! Its libei socket (keyboard and mouse, G2) is the listening Unix socket
//! named `…-ei` among gamescope's own file descriptors.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::app::RunningApp;
use crate::config::App;

pub mod steam;

/// What `STREETLIGHT_OUTPUT` says for an app in gamescope
pub const OUTPUT: &str = "gamescope";

/// How long gamescope gets to start and publish its stream
const NODE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long its libei socket gets after the stream is up (it's made first)
const EI_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Launched {
    pub app: RunningApp,
    pub node_id: u32,
    /// gamescope's libei socket, for keyboard and mouse; `None` if this
    /// gamescope has none (built without libei)
    pub ei_socket: Option<PathBuf>,
    /// The size the app sees (`-w`/`-h`, else the output's), which libei's
    /// absolute pointer positions are in
    pub app_size: (u32, u32),
}

/// Starts `app` in a headless gamescope of `width`×`height` at `fps` and waits
/// for its video node. gamescope has no screen, so a game left running in it is
/// out of sight: the KDE host keeps it only for a while after its stream stops,
/// for its viewer to come back to (`game_keepalive_secs`), then quits it.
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
    let node_id = wait_for_node(running.pid, || running.running())?;
    let ei_socket = wait_for_ei_socket(running.pid);
    match &ei_socket {
        Some(p) => tracing::info!("app '{}' in gamescope {} ({width}x{height}@{fps}), node {node_id}, input {}", app.id, running.pid, p.display()),
        None => tracing::warn!("app '{}' in gamescope {}: no libei socket found, so keyboard and mouse won't reach it", app.id, running.pid),
    }
    let app_size = app_size(&app.gamescope_args, width, height);
    Ok(Launched { app: running, node_id, ei_socket, app_size })
}

/// `-w`/`-h` (or `--nested-width`/`--nested-height`) from the extra flags, else the output's size
pub fn app_size(extra: &[String], width: u32, height: u32) -> (u32, u32) {
    let flag = |names: [&str; 2]| {
        extra.iter().enumerate().rev().find_map(|(i, a)| {
            if names.contains(&a.as_str()) {
                return extra.get(i + 1)?.parse().ok();
            }
            let (k, v) = a.split_once('=')?;
            names.contains(&k).then(|| v.parse().ok()).flatten()
        })
    };
    (
        flag(["-w", "--nested-width"]).filter(|&v: &u32| v > 0).unwrap_or(width),
        flag(["-h", "--nested-height"]).filter(|&v: &u32| v > 0).unwrap_or(height),
    )
}

fn wait_for_ei_socket(pid: u32) -> Option<PathBuf> {
    let deadline = Instant::now() + EI_TIMEOUT;
    loop {
        if let Some(p) = ei_socket(pid) {
            return Some(p);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The listening socket named `…-ei` that process `pid` holds open
fn ei_socket(pid: u32) -> Option<PathBuf> {
    let inodes: HashSet<u64> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()?
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter_map(|l| l.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok())
        .collect();
    let table = std::fs::read_to_string("/proc/net/unix").ok()?;
    listening_ei_sockets(&table, &inodes).into_iter().next()
}

/// From `/proc/net/unix`: listening sockets among `inodes` whose path ends in `-ei`
fn listening_ei_sockets(table: &str, inodes: &HashSet<u64>) -> Vec<PathBuf> {
    const LISTENING: &str = "00010000"; // __SO_ACCEPTCON
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            // Num RefCount Protocol Flags Type St Inode Path
            let f: Vec<&str> = line.split_whitespace().collect();
            let (flags, inode, path) = (f.get(3)?, f.get(6)?.parse::<u64>().ok()?, f.get(7)?);
            (*flags == LISTENING && inodes.contains(&inode) && path.starts_with('/') && path.ends_with("-ei")).then(|| PathBuf::from(path))
        })
        .collect()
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
pub(crate) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Whether the command starts Steam (`steam …`, `/usr/bin/steam …`)
pub fn uses_steam(command: &str) -> bool {
    command.split_whitespace().map(|t| t.trim_matches(['\'', '"'])).any(|t| t == "steam" || t.ends_with("/steam"))
}

pub fn steam_running() -> bool { process_running("steam") }

/// Whether a program of ours by this name is running. A script goes by its interpreter's name when
/// `env` started it, so what the interpreter was given counts too.
pub fn program_running(name: &str) -> bool {
    let named = |arg: &[u8]| arg.rsplit(|b| *b == b'/').next() == Some(name.as_bytes());
    any_process(|dir| std::fs::read(dir.join("cmdline")).is_ok_and(|line| line.split(|b| *b == 0).take(2).any(named)))
        || process_running(name)
}

fn process_running(name: &str) -> bool {
    any_process(|dir| std::fs::read_to_string(dir.join("comm")).is_ok_and(|c| c.trim() == name))
}

fn any_process(found: impl Fn(&Path) -> bool) -> bool {
    let uid = unsafe { libc::getuid() };
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            && e.metadata().is_ok_and(|m| m.uid() == uid)
            && found(&e.path())
    })
}

pub fn installed() -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| is_executable(&d.join("gamescope"))))
}

fn is_executable(p: &Path) -> bool {
    p.metadata().is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
}

fn wait_for_node(pid: u32, mut running: impl FnMut() -> bool) -> Result<u32> {
    let deadline = Instant::now() + NODE_TIMEOUT;
    loop {
        if !running() {
            bail!("gamescope exited before it started streaming (is the command right?)");
        }
        let out = Command::new("pw-dump").output().context("pw-dump (PipeWire's tools)")?;
        if let Ok(dump) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
            && let Some(id) = find_node(&dump, pid)
        {
            return Ok(id);
        }
        if Instant::now() >= deadline {
            bail!("gamescope {pid} published no video stream within {}s", NODE_TIMEOUT.as_secs());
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
    fn ei_socket_is_the_listening_one_we_hold() {
        let table = "Num       RefCount Protocol Flags    Type St Inode Path
0000000000000000: 00000002 00000000 00010000 0001 01 5001 /run/user/1000/gamescope-0
0000000000000000: 00000002 00000000 00010000 0001 01 5002 /run/user/1000/gamescope-0-ei
0000000000000000: 00000003 00000000 00000000 0001 03 5003 /run/user/1000/gamescope-0-ei
0000000000000000: 00000002 00000000 00010000 0001 01 5004 /run/user/1000/gamescope-1-ei
0000000000000000: 00000002 00000000 00010000 0001 01 5005 @/tmp/.X11-unix/X1
";
        let ours: HashSet<u64> = [5001, 5002, 5003, 5005].into();
        assert_eq!(listening_ei_sockets(table, &ours), vec![PathBuf::from("/run/user/1000/gamescope-0-ei")]);
        assert!(listening_ei_sockets(table, &[5001].into()).is_empty());
    }

    #[test]
    fn app_size_follows_nested_flags() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(app_size(&[], 2732, 2048), (2732, 2048));
        assert_eq!(app_size(&a(&["-w", "1920", "-h", "1080", "-F", "fsr"]), 3840, 2160), (1920, 1080));
        assert_eq!(app_size(&a(&["--nested-width=1280"]), 2560, 1440), (1280, 1440));
        assert_eq!(app_size(&a(&["-w", "x"]), 800, 600), (800, 600));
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
