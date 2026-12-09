use streetlight_client_core::{InputEvent, MouseButton, TouchPhase};

/// Tracks only events actually accepted by the current local control lease.
/// Focus loss drains this while input is still enabled, before closing the gate.
#[derive(Default)]
pub(crate) struct Held {
    keys: Vec<u16>,
    buttons: Vec<MouseButton>,
    touches: Vec<(u8, u16, u16)>,
}

impl Held {
    pub(crate) fn accept(&mut self, event: &InputEvent) -> bool {
        fn update<T: Copy + PartialEq>(
            held: &mut Vec<T>,
            value: T,
            down: bool,
            max: usize,
        ) -> bool {
            match (held.iter().position(|old| *old == value), down) {
                (None, true) if held.len() < max => {
                    held.push(value);
                    true
                }
                (Some(index), false) => {
                    held.remove(index);
                    true
                }
                _ => false,
            }
        }
        match *event {
            InputEvent::Key { code, down } if (1..=0x2ff).contains(&code) => {
                update(&mut self.keys, code, down, 32)
            }
            InputEvent::MouseButton { button, down } => update(&mut self.buttons, button, down, 5),
            InputEvent::MouseAbs { .. } | InputEvent::Scroll { .. } => true,
            InputEvent::Touch { id, phase, x, y } if id < 10 => {
                let old = self.touches.iter().position(|(other, _, _)| *other == id);
                match (old, phase) {
                    (None, TouchPhase::Down) => self.touches.push((id, x, y)),
                    (Some(i), TouchPhase::Move) => self.touches[i] = (id, x, y),
                    (Some(i), TouchPhase::Up) => {
                        self.touches.remove(i);
                    }
                    _ => return false,
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn release(&mut self, mut send: impl FnMut(InputEvent)) {
        for (id, x, y) in self.touches.drain(..).rev() {
            send(InputEvent::Touch {
                id,
                phase: TouchPhase::Up,
                x,
                y,
            });
        }
        for button in self.buttons.drain(..).rev() {
            send(InputEvent::MouseButton {
                button,
                down: false,
            });
        }
        for code in self.keys.drain(..).rev() {
            send(InputEvent::Key { code, down: false });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_once_with_last_touch_position_and_reverse_key_order() {
        let mut held = Held::default();
        for code in [29, 32] {
            assert!(held.accept(&InputEvent::Key { code, down: true }));
            assert!(!held.accept(&InputEvent::Key { code, down: true }));
        }
        assert!(held.accept(&InputEvent::MouseButton {
            button: MouseButton::Left,
            down: true
        }));
        assert!(held.accept(&InputEvent::Touch {
            id: 0,
            phase: TouchPhase::Down,
            x: 5,
            y: 6
        }));
        assert!(held.accept(&InputEvent::Touch {
            id: 0,
            phase: TouchPhase::Move,
            x: 7,
            y: 8
        }));
        assert!(!held.accept(&InputEvent::Touch {
            id: 1,
            phase: TouchPhase::Move,
            x: 7,
            y: 8
        }));
        let mut releases = Vec::new();
        held.release(|event| releases.push(event));
        assert!(matches!(
            releases[0],
            InputEvent::Touch {
                id: 0,
                phase: TouchPhase::Up,
                x: 7,
                y: 8
            }
        ));
        assert!(matches!(
            releases[1],
            InputEvent::MouseButton {
                button: MouseButton::Left,
                down: false
            }
        ));
        assert!(matches!(
            releases[2],
            InputEvent::Key {
                code: 32,
                down: false
            }
        ));
        assert!(matches!(
            releases[3],
            InputEvent::Key {
                code: 29,
                down: false
            }
        ));
        held.release(|_| panic!("second release"));
    }
}
