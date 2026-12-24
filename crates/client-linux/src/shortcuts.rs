//! The viewer's own shortcuts while it streams (UX-5). Everything else goes to the host.
use std::collections::BTreeMap;

use gtk4::gdk::{Key, ModifierType};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Fullscreen,
    /// The viewer's menu
    Options,
    /// Clipboard and chat
    Panel,
    Record,
    /// Capture the pointer for a game, or let it go
    Pointer,
    /// How the stream does, over the picture
    Statistics,
    /// Leave the stream
    Leave,
    /// Stop sending the keyboard and mouse until the picture is clicked. This one can't be changed,
    /// so there is always a way out.
    Release,
}

const ALL: [Action; 8] = [Action::Fullscreen, Action::Options, Action::Panel, Action::Record, Action::Pointer, Action::Statistics, Action::Leave, Action::Release];
const MODIFIERS: ModifierType = ModifierType::CONTROL_MASK.union(ModifierType::ALT_MASK).union(ModifierType::SHIFT_MASK).union(ModifierType::SUPER_MASK);

impl Action {
    fn standard(self) -> &'static str {
        match self {
            Self::Fullscreen => "F11",
            Self::Options => "<Control><Alt><Shift>v",
            Self::Panel => "<Control><Alt><Shift>c",
            Self::Record => "<Control><Alt><Shift>r",
            Self::Pointer => "<Control><Alt><Shift>m",
            Self::Statistics => "<Control><Alt><Shift>s",
            Self::Leave => "<Control><Alt><Shift>q",
            Self::Release => "<Control><Alt><Shift>z",
        }
    }
}

/// As the settings keep them: only those that aren't the standard ones, in GTK's notation.
pub type Changed = BTreeMap<Action, String>;

/// A key with its modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Combination { key: Key, modifiers: ModifierType }

/// Reads GTK's notation, as in `<Control><Alt>q`. Letters need two modifiers and function keys none,
/// so typing on the host can't set one off. Other keys change with Shift and the layout.
fn parse(text: &str) -> Option<Combination> {
    let mut modifiers = ModifierType::empty();
    let mut rest = text;
    while let Some((name, after)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
        modifiers |= match name.to_ascii_lowercase().as_str() {
            "control" | "ctrl" | "primary" => ModifierType::CONTROL_MASK,
            "alt" => ModifierType::ALT_MASK,
            "shift" => ModifierType::SHIFT_MASK,
            "super" => ModifierType::SUPER_MASK,
            _ => return None,
        };
        rest = after;
    }
    let letter = rest.len() == 1 && rest.as_bytes()[0].is_ascii_alphabetic();
    let function = rest.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=12).contains(&n));
    if !(function || letter && modifiers.bits().count_ones() >= 2) { return None; }
    Some(Combination { key: Key::from_name(if letter { rest.to_ascii_lowercase() } else { rest.to_owned() })?, modifiers })
}

impl Combination {
    fn label(&self) -> String {
        let names = [(ModifierType::CONTROL_MASK, "Ctrl"), (ModifierType::ALT_MASK, "Alt"), (ModifierType::SHIFT_MASK, "Shift"), (ModifierType::SUPER_MASK, "Super")];
        let key = self.key.name().map(|name| name.to_uppercase()).unwrap_or_default();
        names.iter().filter(|(mask, _)| self.modifiers.contains(*mask)).map(|(_, name)| (*name).to_owned()).chain([key]).collect::<Vec<_>>().join("+")
    }
}

pub struct Shortcuts(Vec<(Action, Combination)>);

impl Shortcuts {
    /// The shortcuts with these changes. A change that can't be used leaves the standard one.
    pub fn new(changed: &Changed) -> Self {
        let mut shortcuts = Self(ALL.iter().map(|&action| (action, parse(action.standard()).unwrap())).collect());
        for (&action, text) in changed {
            if let Err(problem) = shortcuts.change(action, text) { tracing::warn!("shortcut {text:?} for {action:?}: {problem}"); }
        }
        shortcuts
    }

    /// Why these changes can't all be used, if they can't.
    pub fn check(changed: &Changed) -> Result<(), String> {
        let wanted = |action: Action| if action == Action::Release { None } else { changed.get(&action) };
        if changed.contains_key(&Action::Release) { return Err("the shortcut that releases control can't be changed".into()); }
        let mut seen: Vec<Combination> = Vec::new();
        for action in ALL {
            let text = wanted(action).map_or(action.standard(), String::as_str);
            let combination = parse(text).ok_or("use a function key, or a letter with at least two of Ctrl, Alt, Shift and Super")?;
            if seen.contains(&combination) { return Err(format!("{} is used twice", combination.label())); }
            seen.push(combination);
        }
        Ok(())
    }

    fn change(&mut self, action: Action, text: &str) -> Result<(), String> {
        if action == Action::Release { return Err("it can't be changed".into()); }
        let combination = parse(text).ok_or("it isn't a usable combination")?;
        if combination == self.combination(Action::Release) { return Err("it always releases control".into()); }
        self.0.iter_mut().find(|(a, _)| *a == action).unwrap().1 = combination;
        Ok(())
    }

    fn combination(&self, action: Action) -> Combination { self.0.iter().find(|(a, _)| *a == action).unwrap().1 }

    pub fn label(&self, action: Action) -> String { self.combination(action).label() }

    /// What a key press asks for. Releasing control comes first, whatever the settings say.
    /// `code` is the key's evdev code: with a layout that has no Latin letters, the key where Z is on
    /// a US keyboard releases control.
    pub fn action(&self, key: Key, code: u32, state: ModifierType) -> Option<Action> {
        const KEY_Z: u32 = 44;
        let release = self.combination(Action::Release);
        let latin = key.to_unicode().is_some_and(|c| c.is_ascii());
        if code == KEY_Z && !latin && state & MODIFIERS == release.modifiers { return Some(Action::Release); }
        let pressed = Combination { key: key.to_lower(), modifiers: state & MODIFIERS };
        self.0.iter().rev().find(|(_, combination)| Combination { key: combination.key.to_lower(), ..*combination } == pressed).map(|(action, _)| *action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> ModifierType { ModifierType::CONTROL_MASK | ModifierType::ALT_MASK | ModifierType::SHIFT_MASK }

    #[test]
    fn standard_ones_work_whatever_the_letters_case() {
        let shortcuts = Shortcuts::new(&Changed::new());
        assert_eq!(shortcuts.action(Key::Q, 0, all()), Some(Action::Leave));
        assert_eq!(shortcuts.action(Key::q, 0, all() | ModifierType::LOCK_MASK), Some(Action::Leave), "Caps Lock doesn't matter");
        assert_eq!(shortcuts.action(Key::F11, 0, ModifierType::empty()), Some(Action::Fullscreen));
        assert_eq!(shortcuts.action(Key::q, 0, ModifierType::CONTROL_MASK), None, "the host's");
        assert_eq!(shortcuts.action(Key::Cyrillic_YA, 44, all()), Some(Action::Release), "a Russian layout");
        assert_eq!(shortcuts.label(Action::Leave), "Ctrl+Alt+Shift+Q");
    }

    #[test]
    fn a_change_replaces_the_standard_one_and_releasing_stays() {
        let changed = Changed::from([(Action::Leave, "<Control><Alt>x".into()), (Action::Fullscreen, "<Super>F5".into())]);
        assert_eq!(Shortcuts::check(&changed), Ok(()));
        let shortcuts = Shortcuts::new(&changed);
        assert_eq!(shortcuts.action(Key::x, 0, ModifierType::CONTROL_MASK | ModifierType::ALT_MASK), Some(Action::Leave));
        assert_eq!(shortcuts.action(Key::q, 0, all()), None);
        assert_eq!(shortcuts.label(Action::Fullscreen), "Super+F5");
        // Even a settings file written by hand can't take it away.
        let taken = Changed::from([(Action::Record, "<Control><Alt><Shift>z".into()), (Action::Release, "F9".into())]);
        assert_eq!(Shortcuts::new(&taken).action(Key::Z, 0, all()), Some(Action::Release));
        assert!(Shortcuts::check(&Changed::from([(Action::Record, "<Control><Alt><Shift>z".into())])).is_err());
        assert!(Shortcuts::check(&Changed::from([(Action::Record, "<Control><Alt><Shift>q".into())])).unwrap_err().contains("twice"));
        for unusable in ["q", "<Control>q", "<Alt><Shift>1", "F13", "", "<Hyper><Alt>q", "Escape"] { assert_eq!(parse(unusable), None, "{unusable}"); }
    }
}
