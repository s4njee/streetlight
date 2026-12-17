//! Plain-text Wayland clipboard. Never polls selection contents or creates a
//! focus-stealing window when the compositor lacks the data-control protocol.

use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, RawFd},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use streetlight_proto::control::{
    ClipboardAction, ClipboardReply, MAX_CLIPBOARD_BYTES, valid_clipboard_text,
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};

const TIMEOUT: Duration = Duration::from_millis(900);
const TYPES: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];

pub(crate) struct DesktopClipboard {
    read: PathBuf,
    write: PathBuf,
}

impl DesktopClipboard {
    pub(crate) fn probe() -> Option<Self> {
        let read = executable("wl-paste")?;
        let write = executable("wl-copy")?;
        let conn = Connection::connect_to_env().ok()?;
        let (globals, _) = registry_queue_init::<Probe>(&conn).ok()?;
        let (ext, wlr) = globals.contents().with_list(|list| {
            (
                list.iter()
                    .any(|g| g.interface == "ext_data_control_manager_v1"),
                list.iter()
                    .any(|g| g.interface == "zwlr_data_control_manager_v1"),
            )
        });
        let min = if ext && !wlr {
            (2, 3)
        } else if wlr {
            (2, 0)
        } else {
            return None;
        };
        if ![&read, &write].into_iter().all(|path| {
            run(path, &["--version"], None, 2048)
                .ok()
                .is_some_and(|bytes| {
                    let version = String::from_utf8_lossy(&bytes);
                    let fields: Vec<u32> = version
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .trim_start_matches('v')
                        .split('.')
                        .take(2)
                        .filter_map(|n| n.parse().ok())
                        .collect();
                    matches!(&fields[..], [major, minor] if (*major, *minor) >= min)
                })
        }) {
            return None;
        }
        Some(Self { read, write })
    }

    pub(crate) fn exchange(&self, action: ClipboardAction) -> ClipboardReply {
        let result = match action {
            ClipboardAction::Read => self.read(),
            ClipboardAction::ReadRich { .. } | ClipboardAction::WriteRich(_) => return ClipboardReply::Unavailable,
            ClipboardAction::Write(text) => {
                if !valid_clipboard_text(&text) {
                    return ClipboardReply::InvalidText;
                }
                run(&self.write, &["--type", TYPES[0]], Some(text.as_bytes()), 0)
                    .map(|_| ClipboardReply::Written)
            }
        };
        match result {
            Ok(reply) => reply,
            Err(Failure::Limit) => ClipboardReply::InvalidText,
            Err(_) => ClipboardReply::Unavailable,
        }
    }

    fn read(&self) -> Result<ClipboardReply, Failure> {
        let types = match run(&self.read, &["--list-types"], None, 4096) {
            Ok(types) => types,
            // wl-paste exits unsuccessfully for an empty selection.
            Err(Failure::Exit) => return Ok(ClipboardReply::Text(None)),
            Err(other) => return Err(other),
        };
        let types = String::from_utf8(types).map_err(|_| Failure::Io)?;
        let Some(mime) = TYPES
            .into_iter()
            .find(|t| types.lines().any(|line| line == *t))
        else {
            return Ok(ClipboardReply::Text(None));
        };
        let bytes = run(
            &self.read,
            &["--no-newline", "--type", mime],
            None,
            MAX_CLIPBOARD_BYTES,
        )?;
        let text = String::from_utf8(bytes).map_err(|_| Failure::Limit)?;
        if !valid_clipboard_text(&text) {
            return Err(Failure::Limit);
        }
        Ok(ClipboardReply::Text(Some(text)))
    }
}

fn executable(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

struct Probe;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[derive(Clone, Copy)]
enum Failure {
    Io,
    Exit,
    Limit,
}

fn run(path: &Path, args: &[&str], input: Option<&[u8]>, limit: usize) -> Result<Vec<u8>, Failure> {
    let mut child = Command::new(path)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if limit > 0 {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Io)?;
    let result = pipe(&mut child, input.unwrap_or_default(), limit);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn nonblocking(fd: RawFd) -> Result<(), Failure> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(Failure::Io);
    }
    Ok(())
}

fn pipe(child: &mut Child, mut pending: &[u8], limit: usize) -> Result<Vec<u8>, Failure> {
    let mut input = child.stdin.take();
    let mut output = child.stdout.take();
    if let Some(pipe) = &input {
        nonblocking(pipe.as_raw_fd())?;
    }
    if let Some(pipe) = &output {
        nonblocking(pipe.as_raw_fd())?;
    }
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if let Some(pipe) = input.as_mut() {
            if !pending.is_empty() {
                match pipe.write(pending) {
                    Ok(n) => pending = &pending[n..],
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => return Err(Failure::Io),
                }
            }
            if pending.is_empty() {
                input = None;
            }
        }
        if let Some(pipe) = output.as_mut() {
            match pipe.read(&mut buffer) {
                Ok(0) => output = None,
                Ok(n) if bytes.len() + n <= limit => bytes.extend_from_slice(&buffer[..n]),
                Ok(_) => return Err(Failure::Limit),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(Failure::Io),
            }
        }
        if let Some(status) = child.try_wait().map_err(|_| Failure::Io)? {
            if !status.success() {
                return Err(Failure::Exit);
            }
            if output.is_none() && pending.is_empty() {
                return Ok(bytes);
            }
        }
        thread::sleep(Duration::from_millis(3));
    }
    Err(Failure::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Needs an explicitly isolated Wayland compositor and wl-clipboard"]
    fn isolated_wayland_clipboard_roundtrip() {
        assert_eq!(
            std::env::var("WAYLAND_DISPLAY").as_deref(),
            Ok("streetlight-clipboard-test")
        );
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap();
        assert!(
            runtime.starts_with("/dev/shm/streetlight-clipboard-") && runtime.ends_with("/run")
        );
        let clipboard =
            DesktopClipboard::probe().expect("data-control clipboard on the virtual compositor");
        let text = "Virtual desktop\n안녕하세요 🌎\n";
        assert!(matches!(
            clipboard.exchange(ClipboardAction::Write(text.into())),
            ClipboardReply::Written
        ));
        assert!(
            matches!(clipboard.exchange(ClipboardAction::Read), ClipboardReply::Text(Some(value)) if value == text)
        );
        let too_big = "🌎".repeat(MAX_CLIPBOARD_BYTES / 4 + 1);
        assert!(matches!(
            clipboard.exchange(ClipboardAction::Write(too_big.clone())),
            ClipboardReply::InvalidText
        ));
        assert!(
            matches!(clipboard.exchange(ClipboardAction::Read), ClipboardReply::Text(Some(value)) if value == text)
        );
        assert!(
            run(
                &clipboard.write,
                &["--type", TYPES[0]],
                Some(too_big.as_bytes()),
                0
            )
            .is_ok()
        );
        assert!(matches!(
            clipboard.exchange(ClipboardAction::Read),
            ClipboardReply::InvalidText
        ));
    }
}
