//! Private rendezvous between the streaming host and Steam's per-game launch wrapper.
use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{
    fs::DirBuilderExt,
    net::{UnixListener, UnixStream},
    process::CommandExt,
};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::{OUTPUT, installed, wait_for_ei_socket, wait_for_node};
use crate::app::RunningApp;

const WRAPPER_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Attached {
    pub node_id: u32,
    pub ei_socket: Option<PathBuf>,
    // EOF tells the wrapper to stop and reap its own gamescope group.
    lease: UnixStream,
}

impl Attached {
    pub fn running(&self) -> bool {
        connected(&self.lease)
    }
}

struct Request {
    listener: UnixListener,
    path: PathBuf,
    _lock: File,
}

impl Drop for Request {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn socket_path(app: u32) -> Result<PathBuf> {
    let runtime =
        std::env::var_os("XDG_RUNTIME_DIR").context("Steam launch requires XDG_RUNTIME_DIR")?;
    Ok(PathBuf::from(runtime)
        .join("streetlight/launch")
        .join(format!("{app}.sock")))
}

fn lock_launch(path: &std::path::Path) -> Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    file.try_lock()
        .context("a Steam launch already owns this game's rendezvous")?;
    Ok(file)
}

/// Start Steam's configured game and attach to the gamescope its wrapper owns.
/// The caller must check the active Steam account's launch options before dispatching.
pub fn launch(
    app: u32,
    width: u32,
    height: u32,
    fps: u32,
    allowed: impl Fn() -> bool,
    dispatch: impl FnOnce() -> Result<()>,
) -> Result<Attached> {
    ensure!(installed(), "gamescope isn't installed on the host");
    let path = socket_path(app)?;
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path.parent().unwrap())?;
    let lock = lock_launch(&path)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(&path).context("listen for the Steam launch wrapper")?;
    let request = Request {
        listener,
        path,
        _lock: lock,
    };
    request.listener.set_nonblocking(true)?;
    ensure!(allowed(), "this device is not allowed to launch apps");
    let pending = request.path.with_extension("pending");
    // If Steam launches the wrapper after a timeout or host exit, it must not fall through
    // to a desktop launch. The delayed invocation consumes this marker and exits.
    std::fs::write(&pending, [])?;
    if let Err(error) = dispatch() {
        let _ = std::fs::remove_file(&pending);
        return Err(error);
    }
    let deadline = Instant::now() + WRAPPER_TIMEOUT;
    let mut lease = loop {
        ensure!(allowed(), "this device is not allowed to launch apps");
        match request.listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(30))
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                bail!("Steam did not start the gamescope wrapper for app {app}")
            }
            Err(error) => return Err(error.into()),
        }
    };
    // Remove the rendezvous as soon as one wrapper has accepted the request.
    std::fs::remove_file(&pending)?;
    drop(request);
    lease.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    lease.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    for value in [width, height, fps] {
        lease.write_all(&value.to_le_bytes())?;
    }
    let pid = read_value(&mut lease).context("Steam wrapper did not start gamescope")?;
    ensure!(pid > 1, "Steam wrapper reported an invalid gamescope PID");
    let node_id = wait_for_node(pid, || allowed() && connected(&lease))?;
    let ei_socket = wait_for_ei_socket(pid);
    tracing::info!(
        app,
        pid,
        node_id,
        ?ei_socket,
        width,
        height,
        fps,
        "attached to Steam's headless gamescope"
    );
    Ok(Attached {
        node_id,
        ei_socket,
        lease,
    })
}

/// Run Steam's exact argument vector. A desktop launch simply replaces the wrapper with the game.
pub fn run(command: &[OsString]) -> Result<()> {
    let (program, args) = command
        .split_first()
        .context("no game command after the Steam wrapper")?;
    let app = std::env::var("SteamAppId")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    let Some((app, path)) = app.and_then(|app| socket_path(app).ok().map(|path| (app, path)))
    else {
        return Err(Command::new(program).args(args).exec().into());
    };
    let mut lease = match UnixStream::connect(&path) {
        Ok(socket) => socket,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            let pending = path.with_extension("pending");
            if pending.try_exists()? {
                let _lock = lock_launch(&path)?;
                let _ = std::fs::remove_file(pending);
                bail!("the requested gamescope stream ended before Steam launched the game");
            }
            return Err(Command::new(program).args(args).exec().into());
        }
        Err(error) => return Err(error.into()),
    };
    lease.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    lease.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let (width, height, fps) = (
        read_value(&mut lease)?,
        read_value(&mut lease)?,
        read_value(&mut lease)?,
    );
    ensure!(
        width >= 32 && height >= 32 && fps != 0,
        "invalid gamescope launch dimensions"
    );
    let mut command = Command::new("gamescope");
    command
        .args([
            "--backend",
            "headless",
            "-W",
            &width.to_string(),
            "-H",
            &height.to_string(),
            "-r",
            &fps.to_string(),
            "--",
        ])
        .arg(program)
        .args(args);
    let id = format!("steam:{app}");
    let mut game =
        RunningApp::spawn_command(&id, &id, &mut command, true, OUTPUT, (width, height))?;
    lease.write_all(&game.pid.to_le_bytes())?;
    while connected(&lease) && game.running() {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn read_value(stream: &mut UnixStream) -> std::io::Result<u32> {
    let mut bytes = [0; 4];
    stream.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn connected(stream: &UnixStream) -> bool {
    let mut byte = 0u8;
    let received = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&mut byte as *mut u8).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    received > 0
        || received < 0
            && matches!(
                std::io::Error::last_os_error().kind(),
                ErrorKind::WouldBlock | ErrorKind::Interrupted
            )
}
