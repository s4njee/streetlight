//! Typing on KDE's lock screen (DESK-13). KWin gives the lock screen no text, only keys, so each
//! character is pressed as the key that has it on the PC's own keyboard layout, which KWin's libei
//! server tells. Nothing else can be sent this way: no shortcuts, no pointer.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use streetlight_host_core::desktop::{LockKey, types_character};
use xkbcommon::xkb;

use super::ei::Ev;
use super::text::KwinInput;

const SHIFT: u16 = 42;
const ENTER: u16 = 28;
const BACKSPACE: u16 = 14;
/// The lock screen takes no Enter for about a second after a key wakes it, as its password check
/// starts only then. It sleeps again after some ten seconds without one.
const WAKES: Duration = Duration::from_millis(1200);
const SLEEPS: Duration = Duration::from_secs(5);

pub struct LockKeys {
    kwin: KwinInput,
    /// Keys down now, to let go of
    down: Vec<u16>,
    woken: Instant,
    last: Instant,
}

impl LockKeys {
    pub fn connect() -> Result<Self> {
        let kwin = KwinInput::connect("KWin's keyboard", &["ei_keyboard"])?;
        let mut keys = Self { kwin, down: Vec::new(), woken: Instant::now(), last: Instant::now() };
        keys.tap(SHIFT)?;
        Ok(keys)
    }

    /// False when the PC's keyboard layout doesn't have the character.
    pub fn press(&mut self, key: LockKey) -> Result<bool> {
        if self.last.elapsed() > SLEEPS {
            self.tap(SHIFT)?;
            self.woken = Instant::now();
        }
        self.last = Instant::now();
        match key {
            LockKey::Char('\u{8}') => self.tap(BACKSPACE)?,
            LockKey::Char(c) => {
                let (keymap, group) = self.kwin.layout();
                let Some((code, shift)) = Layout::new(&keymap)?.key(c, group) else { return Ok(false) };
                // Shift may be held at the viewer; the character says which it takes.
                let held = self.down.contains(&SHIFT);
                if held != shift { self.key(SHIFT, shift)?; }
                self.tap(code)?;
                if held != shift { self.key(SHIFT, held)?; }
            }
            LockKey::Key { code, down } => self.key(code, down)?,
            LockKey::Enter => {
                std::thread::sleep(WAKES.saturating_sub(self.woken.elapsed()));
                self.tap(ENTER)?;
            }
        }
        Ok(true)
    }

    fn tap(&mut self, code: u16) -> Result<()> {
        self.key(code, true)?;
        self.key(code, false)
    }

    fn key(&mut self, code: u16, down: bool) -> Result<()> {
        self.down.retain(|&held| held != code);
        if down { self.down.push(code); }
        anyhow::ensure!(self.kwin.send(Ev::Key { code: code.into(), down }), "KWin ended the keyboard connection");
        Ok(())
    }
}

impl Drop for LockKeys {
    fn drop(&mut self) {
        for code in std::mem::take(&mut self.down) { self.kwin.send(Ev::Key { code: code.into(), down: false }); }
        // The keys go out on another thread.
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Layout(xkb::Keymap);

impl Layout {
    fn new(text: &str) -> Result<Self> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_string(&context, text.to_owned(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
            .map(Self).context("KWin's keyboard layout can't be read")
    }

    /// The key that types `c`, and whether with Shift. Not what needs AltGr or a dead key.
    fn key(&self, c: char, group: u32) -> Option<(u16, bool)> {
        let wanted = xkb::utf32_to_keysym(c.into());
        (0..2).find_map(|level| (1..128).filter(|&code| types_character(code)).find(|&code| {
            let key = xkb::Keycode::new(u32::from(code) + 8);
            group < self.0.num_layouts_for_key(key) && self.0.key_get_syms_by_level(key, group, level) == [wanted]
        }).map(|code| (code, level == 1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(name: &str) -> Layout {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        Layout(xkb::Keymap::new_from_names(&context, "", "", name, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap())
    }

    #[test]
    fn characters_are_found_where_the_pcs_layout_has_them() {
        let (us, german, french) = (layout("us"), layout("de"), layout("fr"));
        assert_eq!((us.key('z', 0), us.key('Z', 0), us.key('?', 0)), (Some((44, false)), Some((44, true)), Some((53, true))));
        assert_eq!((german.key('z', 0), german.key('ß', 0), german.key('<', 0)), (Some((21, false)), Some((12, false)), Some((86, false))));
        assert_eq!((french.key('a', 0), french.key('1', 0)), (Some((16, false)), Some((2, true))));
        assert!((' '..='~').all(|c| us.key(c, 0).is_some()));
        assert!(us.key('é', 0).is_none() && us.key('日', 0).is_none() && us.key('\u{1b}', 0).is_none());
        let both = layout("us,de");
        assert_eq!((both.key('z', 0), both.key('z', 1)), (Some((44, false)), Some((21, false))));
    }
}
