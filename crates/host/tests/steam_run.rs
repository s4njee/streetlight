//! `streetlight-host steam-run`, the wrapper in a game's Steam launch options, against a fake
//! host socket and a fake `gamescope` on `PATH`. Nothing here starts Steam, gamescope or a game.
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const APP: &str = "4242";

struct Scratch {
    _dir: tempfile::TempDir,
    runtime: PathBuf,
    bin: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, bin) = (dir.path().join("run"), dir.path().join("bin"));
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::create_dir(&bin).unwrap();
        Self { _dir: dir, runtime, bin }
    }

    fn launch_dir(&self) -> PathBuf {
        let dir = self.runtime.join("streetlight/launch");
        std::fs::DirBuilder::new().mode(0o700).recursive(true).create(&dir).unwrap();
        dir
    }

    /// Steam running the launch options `streetlight-host steam-run <game...>`.
    fn wrapper<I: AsRef<OsStr>>(&self, game: impl IntoIterator<Item = I>) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_streetlight-host"));
        command.arg("steam-run").args(game)
            .env("XDG_RUNTIME_DIR", &self.runtime).env("SteamAppId", APP).env("RUST_LOG", "warn")
            .env("PATH", format!("{}:{}", self.bin.display(), std::env::var("PATH").unwrap()));
        command
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit_once(") ").is_some_and(|(_, rest)| !rest.starts_with('Z')))
}

struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn with_no_stream_waiting_the_game_runs_as_usual_with_its_exact_arguments() {
    let scratch = Scratch::new();
    let output = scratch.wrapper([OsStr::new("sh"), OsStr::new("-c"),
            OsStr::new("printf '%s|' \"$1\"; printf '%s' \"$2\" | od -An -tx1"), OsStr::new("sh"),
            OsStr::new("two words"), OsStr::from_bytes(b"\xff")])
        .output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("two words|") && stdout.trim_end().ends_with("ff"), "{stdout}");
}

/// A runtime directory too long for a Unix socket path means no stream can be waiting.
#[test]
fn a_runtime_path_too_long_for_a_socket_still_runs_the_game() {
    let scratch = Scratch::new();
    let runtime = scratch.runtime.join("r".repeat(120));
    std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    let output = scratch.wrapper(["echo", "played"]).env("XDG_RUNTIME_DIR", &runtime).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "played");
}

/// The host left its note, but its stream ended before Steam started the game: the game must
/// not open on the desktop instead.
#[test]
fn a_launch_for_a_stream_that_ended_does_not_fall_through_to_the_desktop() {
    let scratch = Scratch::new();
    let pending = scratch.launch_dir().join(format!("{APP}.pending"));
    std::fs::write(&pending, []).unwrap();
    let ran = scratch.runtime.join("ran");
    let output = scratch.wrapper(["touch", ran.to_str().unwrap()]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("stream ended"), "{output:?}");
    assert!(!ran.exists(), "the game ran on the desktop");
    assert!(!pending.exists(), "the note is used once");
}

#[test]
fn a_waiting_stream_gets_the_game_in_headless_gamescope_until_it_lets_go() {
    let scratch = Scratch::new();
    let seen = scratch.runtime.join("gamescope-args");
    let fake = scratch.bin.join("gamescope");
    std::fs::write(&fake, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexec sleep 30\n", seen.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let listener = UnixListener::bind(scratch.launch_dir().join(format!("{APP}.sock"))).unwrap();

    let wrapper = Reap(scratch.wrapper(["/opt/game/game.sh", "-fullscreen"]).stdout(Stdio::null()).spawn().unwrap());
    let (mut lease, _) = listener.accept().unwrap();
    lease.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    for value in [1280u32, 720, 120] {
        lease.write_all(&value.to_le_bytes()).unwrap();
    }
    let mut pid = [0; 4];
    lease.read_exact(&mut pid).unwrap();
    let pid = u32::from_le_bytes(pid);
    wait_until("gamescope's arguments", || std::fs::read_to_string(&seen).is_ok_and(|s| s.ends_with("-fullscreen\n")));
    assert_eq!(std::fs::read_to_string(&seen).unwrap().lines().collect::<Vec<_>>(),
        ["--backend", "headless", "-W", "1280", "-H", "720", "-r", "120", "--", "/opt/game/game.sh", "-fullscreen"]);
    assert!(alive(pid), "the reported PID is gamescope's");

    // The host closing its end means the stream ended: gamescope and the game go with it.
    drop(lease);
    let mut wrapper = wrapper;
    wait_until("the wrapper to exit", || wrapper.0.try_wait().unwrap().is_some());
    wait_until("gamescope to stop", || !alive(pid));
}
