//! Keys and buttons a viewer is holding down, so a backend can let go of all of them when a
//! session ends, the device loses control, or the server stops (XV-403).

use std::collections::BTreeSet;

use streetlight_proto::control::{InputEvent, MouseButton};

#[derive(Debug, Default)]
pub struct Held {
    keys: BTreeSet<u16>,
    buttons: Vec<MouseButton>,
    pads: BTreeSet<u8>,
    pen: bool,
}

impl Held {
    /// Notes a press or release.
    pub fn record(&mut self, event: &InputEvent) {
        match *event {
            InputEvent::Key { code, down: true } => {
                self.keys.insert(code);
            }
            InputEvent::Key { code, down: false } => {
                self.keys.remove(&code);
            }
            InputEvent::MouseButton { button, down: true } => {
                if !self.buttons.contains(&button) {
                    self.buttons.push(button);
                }
            }
            InputEvent::MouseButton {
                button,
                down: false,
            } => self.buttons.retain(|b| *b != button),
            InputEvent::Gamepad(state) | InputEvent::PadState { state, .. } => {
                self.pads.insert(state.id);
            }
            InputEvent::Pen(pen) => self.pen = pen.near,
            InputEvent::GamepadDisconnected { id } => {
                self.pads.remove(&id);
            }
            _ => {}
        }
    }

    /// The releases for everything held, which are then forgotten.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let keys = std::mem::take(&mut self.keys)
            .into_iter()
            .map(|code| InputEvent::Key { code, down: false });
        let buttons =
            std::mem::take(&mut self.buttons)
                .into_iter()
                .map(|button| InputEvent::MouseButton {
                    button,
                    down: false,
                });
        let pads = std::mem::take(&mut self.pads)
            .into_iter()
            .map(|id| InputEvent::GamepadDisconnected { id });
        let pen = std::mem::take(&mut self.pen).then(|| InputEvent::Pen(Default::default()));
        keys.chain(buttons).chain(pads).chain(pen).collect()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty() && self.pads.is_empty()
    }

    pub(crate) fn has_pads(&self) -> bool {
        !self.pads.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnects_each_remaining_gamepad_at_session_end() {
        let mut held = Held::default();
        for id in 0..4 {
            held.record(&InputEvent::Gamepad(
                streetlight_proto::control::GamepadState {
                    id,
                    ..Default::default()
                },
            ));
        }
        held.record(&InputEvent::GamepadDisconnected { id: 1 });
        let released = held.release_all();
        assert_eq!(released.len(), 3);
        assert!(matches!(
            &released[..],
            [
                InputEvent::GamepadDisconnected { id: 0 },
                InputEvent::GamepadDisconnected { id: 2 },
                InputEvent::GamepadDisconnected { id: 3 },
            ]
        ));
        assert!(held.is_empty());
    }

    #[test]
    fn releases_only_what_is_still_down() {
        let mut held = Held::default();
        for e in [
            InputEvent::Key {
                code: 29,
                down: true,
            },
            InputEvent::Key {
                code: 30,
                down: true,
            },
            InputEvent::Key {
                code: 30,
                down: false,
            },
            InputEvent::MouseButton {
                button: MouseButton::Left,
                down: true,
            },
        ] {
            held.record(&e);
        }
        let released = held.release_all();
        assert_eq!(released.len(), 2);
        assert!(matches!(
            released[0],
            InputEvent::Key {
                code: 29,
                down: false
            }
        ));
        assert!(matches!(
            released[1],
            InputEvent::MouseButton {
                button: MouseButton::Left,
                down: false
            }
        ));
        assert!(held.is_empty() && held.release_all().is_empty());
    }
}
