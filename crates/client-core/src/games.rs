//! What this viewer remembers for each game (GAME-12): games.json, beside hosts.json. A setting
//! left out is as for everything else this viewer streams.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use crate::touch::TouchLayout;
use streetlight_proto::control::{Codec, GamepadState, InputEvent, pad_buttons as pb};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameProfile {
    /// The size of the game's monitor, in pixels
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate_kbps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<Codec>,
    #[serde(skip_serializing_if = "PadLayout::is_standard")]
    pub pads: PadLayout,
}

/// How this viewer's controllers reach a game.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadLayout {
    #[default]
    Standard,
    /// A with B and X with Y, as Nintendo's controllers have them
    Buttons,
    /// The left stick with the right one, their clicks too
    Sticks,
    Both,
}

impl PadLayout {
    fn is_standard(&self) -> bool { *self == Self::Standard }

    /// The event as the game is to get it. Motion, the touchpad and the battery stay as they are.
    pub(crate) fn apply(self, mut event: InputEvent) -> InputEvent {
        if let InputEvent::Gamepad(state) | InputEvent::PadState { state, .. } = &mut event {
            if matches!(self, Self::Buttons | Self::Both) {
                state.buttons = swapped(swapped(state.buttons, pb::A, pb::B), pb::X, pb::Y);
            }
            if matches!(self, Self::Sticks | Self::Both) {
                let GamepadState { lx, ly, rx, ry, .. } = *state;
                (state.lx, state.ly, state.rx, state.ry) = (rx, ry, lx, ly);
                state.buttons = swapped(state.buttons, pb::LS, pb::RS);
            }
        }
        event
    }
}

fn swapped(buttons: u32, a: u32, b: u32) -> u32 {
    let held = |bit| buttons & bit != 0;
    (buttons & !(a | b)) | if held(a) { b } else { 0 } | if held(b) { a } else { 0 }
}

/// Each host's games, by the host's fingerprint and the app's id
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Games {
    hosts: BTreeMap<String, BTreeMap<String, GameProfile>>,
    /// On-screen controls that were changed (GAME-6)
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    touch: BTreeMap<String, BTreeMap<String, TouchLayout>>,
}

const FILE: &str = "games.json";

impl Games {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        crate::store::write_private(dir, FILE, &serde_json::to_vec_pretty(self)?)
    }

    pub fn get(&self, host: &str, app: &str) -> GameProfile {
        self.hosts.get(host).and_then(|games| games.get(app)).cloned().unwrap_or_default()
    }

    /// Keeps nothing for a game whose settings are all as for everything else.
    pub fn set(&mut self, host: &str, app: &str, profile: GameProfile) {
        let games = self.hosts.entry(host.into()).or_default();
        if profile == GameProfile::default() { games.remove(app); } else { games.insert(app.into(), profile); }
        if games.is_empty() { self.hosts.remove(host); }
    }

    /// The on-screen controls for a game, as they come if they were never changed.
    pub fn touch(&self, host: &str, app: &str) -> TouchLayout {
        self.touch.get(host).and_then(|games| games.get(app)).cloned().unwrap_or_default().checked()
    }

    pub fn set_touch(&mut self, host: &str, app: &str, layout: TouchLayout) {
        let games = self.touch.entry(host.into()).or_default();
        let layout = layout.checked();
        if layout == TouchLayout::default() { games.remove(app); } else { games.insert(app.into(), layout); }
        if games.is_empty() { self.touch.remove(host); }
    }

    /// A forgotten host's games go with it.
    pub fn forget(dir: &Path, host: &str) -> std::io::Result<()> {
        let mut games = Self::load(dir);
        if games.hosts.remove(host).is_some() | games.touch.remove(host).is_some() { games.save(dir)?; }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_games_settings_are_kept_until_they_are_as_for_everything_else() {
        let dir = std::env::temp_dir().join(format!("streetlight-games-{:016x}", rand::random::<u64>()));
        let mut games = Games::load(&dir);
        let profile = GameProfile { size: Some((2560, 1440)), fps: Some(120), codec: Some(Codec::Hevc), pads: PadLayout::Buttons, ..Default::default() };
        games.set("pc", "steam:620", profile.clone());
        games.set("other", "steam:620", GameProfile { fps: Some(30), ..Default::default() });
        games.save(&dir).unwrap();
        let mut games = Games::load(&dir);
        assert_eq!(games.get("pc", "steam:620"), profile);
        assert_eq!(games.get("pc", "steam:70"), GameProfile::default());
        let mut layout = games.touch("other", "steam:620");
        assert_eq!(layout, TouchLayout::default());
        layout.controls.pop();
        games.set_touch("other", "steam:620", layout.clone());
        games.save(&dir).unwrap();
        assert_eq!(Games::load(&dir).touch("other", "steam:620"), layout);
        games.set("pc", "steam:620", GameProfile::default());
        assert!(!games.hosts.contains_key("pc"));
        games.save(&dir).unwrap();
        Games::forget(&dir, "other").unwrap();
        assert!(Games::load(&dir).hosts.is_empty() && Games::load(&dir).touch.is_empty());
        // What a later version adds is passed over rather than losing the rest.
        let newer: GameProfile = serde_json::from_str(r#"{"fps":60,"later":true}"#).unwrap();
        assert_eq!(newer.fps, Some(60));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_layout_swaps_buttons_and_sticks_and_nothing_else() {
        let state = GamepadState { id: 2, buttons: pb::A | pb::X | pb::LB | pb::LS, lx: 1, ly: 2, rx: 3, ry: 4, lt: 5, rt: 6 };
        let sent = |layout: PadLayout| match layout.apply(InputEvent::Gamepad(state)) { InputEvent::Gamepad(s) => s, _ => unreachable!() };
        assert_eq!(sent(PadLayout::Standard), state);
        assert_eq!(sent(PadLayout::Buttons), GamepadState { buttons: pb::B | pb::Y | pb::LB | pb::LS, ..state });
        assert_eq!(sent(PadLayout::Sticks), GamepadState { buttons: pb::A | pb::X | pb::LB | pb::RS, lx: 3, ly: 4, rx: 1, ry: 2, ..state });
        assert_eq!(sent(PadLayout::Both), GamepadState { buttons: pb::B | pb::Y | pb::LB | pb::RS, lx: 3, ly: 4, rx: 1, ry: 2, ..state });
        assert_eq!(swapped(pb::A | pb::B, pb::A, pb::B), pb::A | pb::B);
        let off = InputEvent::GamepadDisconnected { id: 2 };
        assert!(matches!(PadLayout::Both.apply(off), InputEvent::GamepadDisconnected { id: 2 }));
    }
}
