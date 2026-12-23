//! Any text a viewer types (DESK-11): accents, other scripts, emoji, dictation. KWin's libei server
//! takes it (`ei_text`, KWin 6.8 or newer with libei 1.6) and gives it to the focused program as an
//! input method would. A program without text input, as under Xwayland, gets the characters that are
//! on the PC's keyboard layout. Backspace, Enter and Tab in the text go the same way, as keys, so
//! they keep their place in it.

use std::os::unix::net::UnixStream;
use std::time::Duration;

use anyhow::{Context, Result};
use ashpd::zbus;
use tokio::sync::oneshot;

use super::ei::{EiSender, Ev};

const WAIT: Duration = Duration::from_secs(3);
/// connectToEIS's bit for a keyboard, which text comes with
const KEYBOARD: i32 = 1;

pub struct TextSender(KwinInput);

impl TextSender {
    /// Waits up to a few seconds for KWin; an error when it takes no text.
    pub fn connect() -> Result<Self> {
        KwinInput::connect("KWin's text", &["ei_text"]).map(Self).context("this KWin takes no text (it needs 6.8 or newer)")
    }

    /// False once KWin has ended the connection
    pub fn type_text(&mut self, text: &str) -> bool {
        events(text).into_iter().all(|ev| self.0.send(ev))
    }
}

/// A connection to KWin's libei server
pub(super) struct KwinInput {
    ei: EiSender,
    /// KWin ends the libei connection when the D-Bus one that asked for it goes.
    _bus: oneshot::Sender<()>,
}

impl KwinInput {
    pub(super) fn connect(name: &str, wants: &'static [&'static str]) -> Result<Self> {
        let (bus, dropped) = oneshot::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("sl-text".into()).spawn(move || {
            let opened = tokio::runtime::Builder::new_current_thread().enable_all().build().map(|runtime| {
                runtime.block_on(async {
                    match tokio::time::timeout(WAIT, open()).await.context("KWin did not answer").flatten() {
                        Ok((bus, socket)) => {
                            let _ = tx.send(Ok(socket));
                            let _ = dropped.await;
                            let _ = bus.close().await;
                        }
                        Err(error) => { let _ = tx.send(Err(error)); }
                    }
                })
            });
            if let Err(error) = opened { tracing::warn!("typing text: {error}"); }
        })?;
        let socket = rx.recv().context("the text connection ended")??;
        let ei = EiSender::over(socket, name, wants)?;
        anyhow::ensure!(ei.ready(WAIT), "KWin has no device for it");
        Ok(Self { ei, _bus: bus })
    }

    /// False once KWin has ended the connection
    pub(super) fn send(&mut self, ev: Ev) -> bool { self.ei.send(ev) }

    /// The keyboard's layouts as KWin has them, and which one is in use
    pub(super) fn layout(&self) -> (String, u32) { self.ei.layout() }
}

async fn open() -> Result<(zbus::Connection, UnixStream)> {
    let bus = zbus::Connection::session().await?;
    let reply = bus.call_method(Some("org.kde.KWin"), "/org/kde/KWin/EIS/RemoteDesktop", Some("org.kde.KWin.EIS.RemoteDesktop"),
        "connectToEIS", &KEYBOARD).await?;
    let (fd, _cookie): (zbus::zvariant::OwnedFd, i32) = reply.body().deserialize()?;
    Ok((bus, UnixStream::from(std::os::fd::OwnedFd::from(fd))))
}

/// The X11 key symbol for a control character that text may hold
fn control(c: char) -> Option<u32> {
    Some(match c { '\u{8}' => 0xff08, '\t' => 0xff09, '\n' => 0xff0d, _ => return None })
}

/// Text in pieces of what libei sends at once, and its control characters as keys
fn events(text: &str) -> Vec<Ev> {
    let mut out = Vec::new();
    for c in text.chars() {
        match (control(c), out.last_mut()) {
            (Some(sym), _) => out.push(Ev::Symbol(sym)),
            (None, Some(Ev::Text(run))) if run.len() + c.len_utf8() <= 200 => run.push(c),
            (None, _) => out.push(Ev::Text(c.into())),
        }
    }
    out
}

/// The key, and whether with Shift, that types `c` on a US keyboard. For a program in gamescope,
/// and for a desktop that takes no text.
pub fn us_key(c: char) -> Option<(u16, bool)> {
    const ROWS: [(u16, &str, &str); 4] = [
        (2, "1234567890-=\u{8}\tqwertyuiop[]\n", "!@#$%^&*()_+\0\0QWERTYUIOP{}\0"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
        (57, " ", "\0"),
    ];
    ROWS.iter().filter(|_| c != '\0').find_map(|(first, plain, shifted)| {
        [(plain, false), (shifted, true)].into_iter()
            .find_map(|(row, shift)| Some((first + row.chars().position(|k| k == c)? as u16, shift)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_keep_their_place_as_keys() {
        assert_eq!(events("a👍\u{8}é\n"), [Ev::Text("a👍".into()), Ev::Symbol(0xff08), Ev::Text("é".into()), Ev::Symbol(0xff0d)]);
        let long = events(&"日".repeat(100));
        assert_eq!(long.len(), 2);
        assert!(long.iter().all(|ev| matches!(ev, Ev::Text(run) if run.len() <= 200)));
    }

    #[test]
    fn us_keys_are_where_a_us_keyboard_has_them() {
        for (c, key) in [('1', (2, false)), ('!', (2, true)), ('\u{8}', (14, false)), ('\t', (15, false)), ('q', (16, false)), ('}', (27, true)),
            ('\n', (28, false)), ('A', (30, true)), ('`', (41, false)), ('\\', (43, false)), ('z', (44, false)), ('?', (53, true)), (' ', (57, false))] {
            assert_eq!(us_key(c), Some(key), "{c:?}");
        }
        assert!(['é', '日', '\0', '\u{1b}'].into_iter().all(|c| us_key(c).is_none()));
        assert!((' '..='~').all(|c| us_key(c).is_some()));
    }
}
