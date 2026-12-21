//! The Wayland clipboard: plain text, and formatted text and PNG pictures (DESK-3). Never polls
//! selection contents or creates a focus-stealing window when the compositor lacks the
//! data-control protocol.

mod offer;

use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, RawFd},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use std::sync::Arc;
use streetlight_proto::control::{
    ClipboardAction, ClipboardContent, ClipboardReply, MAX_CLIPBOARD_BYTES, MAX_CLIPBOARD_HTML,
    MAX_CLIPBOARD_PNG, clipboard_html, valid_clipboard_text,
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};

const TIMEOUT: Duration = Duration::from_millis(900);
const TYPES: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];
/// What a copy of plain text offers, for apps that ask by older names too
const TEXT_OFFER: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING"];
const HTML: &str = "text/html";
const PNG: &str = "image/png";

pub(crate) struct DesktopClipboard {
    read: PathBuf,
    write: PathBuf,
    /// Formatted text and pictures too
    rich: bool,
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
        Some(Self { read, write, rich: ext && offer::available() })
    }

    /// Whether formatted text and pictures can be copied both ways.
    pub(crate) fn rich(&self) -> bool {
        self.rich
    }

    pub(crate) fn exchange(&self, action: ClipboardAction) -> ClipboardReply {
        let result = match action {
            ClipboardAction::Read => self.read(),
            ClipboardAction::ReadRich { .. } | ClipboardAction::WriteRich(_) if !self.rich => return ClipboardReply::Unavailable,
            ClipboardAction::ReadRich { known } => {
                return match self.read_rich() {
                    Ok(Some(content)) if Some(content.digest()) == known => ClipboardReply::Unchanged,
                    Ok(content) => ClipboardReply::Content(content),
                    Err(Failure::Limit) => ClipboardReply::InvalidContent,
                    Err(_) => ClipboardReply::Unavailable,
                };
            }
            ClipboardAction::WriteRich(content) => {
                if !content.is_valid() {
                    return ClipboardReply::InvalidContent;
                }
                return match offer::offer(copy_of(content)) {
                    Ok(()) => ClipboardReply::Written,
                    Err(error) => {
                        tracing::warn!("could not set the clipboard: {error}");
                        ClipboardReply::Unavailable
                    }
                };
            }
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

    /// The selection as the richest thing it offers: formatted text with its plain text, a PNG
    /// picture, or plain text. A picture comes before HTML without plain text, as a browser
    /// offers when you copy an image.
    fn read_rich(&self) -> Result<Option<ClipboardContent>, Failure> {
        let types = match run(&self.read, &["--list-types"], None, 4096) {
            Ok(types) => types,
            Err(Failure::Exit) => return Ok(None),
            Err(other) => return Err(other),
        };
        let types = String::from_utf8(types).map_err(|_| Failure::Io)?;
        let has = |mime: &str| types.lines().any(|line| line == mime);
        let text = TYPES.into_iter().find(|mime| has(mime));
        let content = if has(HTML) && (text.is_some() || !has(PNG)) {
            let html = clipboard_html(&self.get(HTML, MAX_CLIPBOARD_HTML)?).ok_or(Failure::Limit)?;
            // Formatted text past the plain-text limit still pastes as formatted text.
            let plain_text = text.and_then(|mime| self.text(mime).ok());
            ClipboardContent::Html { html, plain_text }
        } else if has(PNG) {
            ClipboardContent::Png(self.get(PNG, MAX_CLIPBOARD_PNG)?)
        } else if let Some(mime) = text {
            ClipboardContent::Text(self.text(mime)?)
        } else {
            return Ok(None);
        };
        if !content.is_valid() {
            return Err(Failure::Limit);
        }
        Ok(Some(content))
    }

    fn get(&self, mime: &str, limit: usize) -> Result<Vec<u8>, Failure> {
        run(&self.read, &["--no-newline", "--type", mime], None, limit)
    }

    fn text(&self, mime: &str) -> Result<String, Failure> {
        let text = String::from_utf8(self.get(mime, MAX_CLIPBOARD_BYTES)?).map_err(|_| Failure::Limit)?;
        if valid_clipboard_text(&text) { Ok(text) } else { Err(Failure::Limit) }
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

/// What a copy offers for each type, from what a viewer sent.
fn copy_of(content: ClipboardContent) -> offer::Copy {
    let text = |text: String| -> Arc<[u8]> { text.into_bytes().into() };
    match content {
        ClipboardContent::Text(plain) => {
            let plain = text(plain);
            TEXT_OFFER.iter().map(|mime| (*mime, plain.clone())).collect()
        }
        ClipboardContent::Html { html, plain_text } => {
            let mut copy = vec![(HTML, text(html))];
            if let Some(plain) = plain_text.map(text) {
                copy.extend(TEXT_OFFER.iter().map(|mime| (*mime, plain.clone())));
            }
            copy
        }
        ClipboardContent::Png(bytes) => vec![(PNG, bytes.into())],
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

#[derive(Clone, Copy, Debug)]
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
    fn copies_offer_plain_text_with_formatted_text() {
        let copy = copy_of(ClipboardContent::Html { html: "<b>hi</b>".into(), plain_text: Some("hi".into()) });
        assert_eq!(copy[0], (HTML, Arc::from(&b"<b>hi</b>"[..])));
        assert!(copy.iter().any(|(mime, bytes)| *mime == "text/plain" && &bytes[..] == b"hi"));
        assert_eq!(copy_of(ClipboardContent::Html { html: "x".into(), plain_text: None }).len(), 1);
        assert_eq!(copy_of(ClipboardContent::Png(vec![1, 2])), vec![(PNG, Arc::from(&[1u8, 2][..]))]);
    }

    /// A 2x1 PNG: red, green.
    const PICTURE: [u8; 72] = [
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x02,
        0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x7b, 0x40, 0xe8, 0xdd, 0x00, 0x00, 0x00, 0x0f, 0x49, 0x44, 0x41,
        0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xf0, 0x9f, 0x81, 0xe1, 0x3f, 0x00, 0x0a, 0xfc, 0x02, 0xfe, 0x8a, 0xbc, 0xdc, 0x4c,
        0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    fn isolated() -> DesktopClipboard {
        assert_eq!(std::env::var("WAYLAND_DISPLAY").as_deref(), Ok("streetlight-clipboard-test"));
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap();
        assert!(runtime.starts_with("/dev/shm/streetlight-clipboard-") && runtime.ends_with("/run"));
        DesktopClipboard::probe().expect("data-control clipboard on the virtual compositor")
    }

    /// Formatted text and pictures both ways (DESK-3), and what other apps see of them.
    #[test]
    #[ignore = "Needs an explicitly isolated Wayland compositor and wl-clipboard: scripts/clipboard-host.sh"]
    fn isolated_rich_clipboard_roundtrip() {
        let clipboard = isolated();
        assert!(clipboard.rich(), "this compositor offers ext-data-control");
        let read = |known| clipboard.exchange(ClipboardAction::ReadRich { known });
        let other_app = |mime: &str| run(&clipboard.read, &["--no-newline", "--type", mime], None, MAX_CLIPBOARD_PNG).unwrap();

        let html = ClipboardContent::Html { html: "<b>Bold</b> 🌎".into(), plain_text: Some("Bold 🌎".into()) };
        assert!(matches!(clipboard.exchange(ClipboardAction::WriteRich(html.clone())), ClipboardReply::Written));
        let types = String::from_utf8(run(&clipboard.read, &["--list-types"], None, 4096).unwrap()).unwrap();
        assert!(types.lines().any(|t| t == HTML) && types.lines().any(|t| t == "text/plain"), "{types}");
        assert_eq!(other_app(HTML), "<b>Bold</b> 🌎".as_bytes(), "an editor pastes the formatting");
        assert_eq!(other_app("text/plain"), "Bold 🌎".as_bytes(), "a terminal pastes the text");
        assert!(matches!(clipboard.exchange(ClipboardAction::Read), ClipboardReply::Text(Some(t)) if t == "Bold 🌎"),
            "a viewer without formatted text gets the text");
        assert!(matches!(read(None), ClipboardReply::Content(Some(ref c)) if *c == html));
        assert!(matches!(read(Some(html.digest())), ClipboardReply::Unchanged), "the viewer has it already");

        let picture = ClipboardContent::Png(PICTURE.to_vec());
        assert!(picture.is_valid());
        assert!(matches!(clipboard.exchange(ClipboardAction::WriteRich(picture.clone())), ClipboardReply::Written));
        assert_eq!(other_app(PNG), PICTURE);
        assert!(matches!(read(None), ClipboardReply::Content(Some(ref c)) if *c == picture));
        assert!(matches!(clipboard.exchange(ClipboardAction::Read), ClipboardReply::Text(None)), "no text in a picture");

        // A browser copying an image offers HTML for it too: the picture is what it means.
        offer::offer(vec![(HTML, Arc::from(&b"<img src=x>"[..])), (PNG, Arc::from(&PICTURE[..]))]).unwrap();
        assert!(matches!(read(None), ClipboardReply::Content(Some(ref c)) if *c == picture));

        // Another app's plain text replaces it.
        run(&clipboard.write, &["--type", TYPES[0]], Some(b"plain words"), 0).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(read(None), ClipboardReply::Content(Some(ClipboardContent::Text(ref t))) if t == "plain words"));

        let too_large = ClipboardContent::Html { html: "x".repeat(MAX_CLIPBOARD_HTML + 1), plain_text: None };
        assert!(matches!(clipboard.exchange(ClipboardAction::WriteRich(too_large)), ClipboardReply::InvalidContent));
        assert!(matches!(read(None), ClipboardReply::Content(Some(ClipboardContent::Text(ref t))) if t == "plain words"),
            "a refused copy leaves the clipboard alone");
    }

    #[test]
    #[ignore = "Needs an explicitly isolated Wayland compositor and wl-clipboard: scripts/clipboard-host.sh"]
    fn isolated_wayland_clipboard_roundtrip() {
        let clipboard = isolated();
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
