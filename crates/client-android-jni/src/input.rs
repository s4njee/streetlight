use streetlight_client_core::{InputEvent, MouseButton, PadMotion, TouchPhase};

/// Tracks only events actually accepted by the current local control lease.
/// Focus loss drains this while input is still enabled, before closing the gate.
#[derive(Default)]
pub(crate) struct Held {
    keys: Vec<u16>,
    buttons: Vec<MouseButton>,
    touches: Vec<(u8, u16, u16)>,
    /// Controllers the host has from this viewer, which a release disconnects
    pads: Vec<u8>,
    /// The host has this viewer's pen near the picture
    pen: bool,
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
            InputEvent::MouseAbs { .. } | InputEvent::MouseMove { .. } | InputEvent::Scroll { .. } => true,
            InputEvent::Pen(state) => {
                let changes = state.near || self.pen;
                self.pen = state.near;
                changes
            }
            InputEvent::Text(ref text) => !text.is_empty() && text.len() <= 64 * 1024,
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
            InputEvent::Gamepad(state) | InputEvent::PadState { state, .. } if state.id < 4 => {
                if !self.pads.contains(&state.id) { self.pads.push(state.id); }
                true
            }
            InputEvent::GamepadDisconnected { id } => {
                let known = self.pads.contains(&id);
                self.pads.retain(|pad| *pad != id);
                known
            }
            // Only for a controller the host already has
            InputEvent::PadMotion(PadMotion { id, .. }) | InputEvent::PadTouchpad { id, .. } | InputEvent::PadBattery { id, .. } => {
                self.pads.contains(&id)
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
        for id in self.pads.drain(..) {
            send(InputEvent::GamepadDisconnected { id });
        }
        if std::mem::take(&mut self.pen) { send(InputEvent::Pen(Default::default())); }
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

    #[test]
    fn controllers_are_disconnected_once_and_extras_need_one() {
        use streetlight_client_core::GamepadState;
        use streetlight_client_core::PadKind;
        let mut held = Held::default();
        let motion = InputEvent::PadMotion(PadMotion { id: 1, ..Default::default() });
        assert!(!held.accept(&motion), "no motion for a controller the host doesn't have");
        let state = GamepadState { id: 1, ..Default::default() };
        assert!(held.accept(&InputEvent::PadState { kind: PadKind::DualSense, state }));
        assert!(held.accept(&motion));
        assert!(held.accept(&InputEvent::PadBattery { id: 1, percent: 50, charging: false }));
        assert!(held.accept(&InputEvent::Gamepad(GamepadState { id: 2, ..Default::default() })));
        assert!(!held.accept(&InputEvent::Gamepad(GamepadState { id: 4, ..Default::default() })), "four at most");
        assert!(held.accept(&InputEvent::GamepadDisconnected { id: 2 }));
        assert!(!held.accept(&InputEvent::GamepadDisconnected { id: 2 }));
        let mut releases = Vec::new();
        held.release(|event| releases.push(event));
        assert!(matches!(releases[..], [InputEvent::GamepadDisconnected { id: 1 }]));
    }

    /// The JSON RemoteControllers.kt sends, as the shared core reads it.
    #[test]
    fn android_controller_messages_parse() {
        use streetlight_client_core::{GamepadState, PadKind};
        let state = r#"{"id":1,"buttons":4294934528,"lx":-32767,"ly":32767,"rx":0,"ry":0,"lt":255,"rt":0}"#;
        let parse = |json: String| format!("{:?}", serde_json::from_str::<InputEvent>(&json).unwrap());
        let event = |event: InputEvent| format!("{event:?}");
        let expected = GamepadState { id: 1, buttons: 0xFFFF_8000, lx: -32767, ly: 32767, lt: 255, ..Default::default() };
        assert_eq!(parse(format!(r#"{{"Gamepad":{state}}}"#)), event(InputEvent::Gamepad(expected)));
        assert_eq!(parse(format!(r#"{{"PadState":{{"kind":"DualSenseEdge","state":{state}}}}}"#)),
            event(InputEvent::PadState { kind: PadKind::DualSenseEdge, state: expected }));
        assert_eq!(parse(r#"{"PadMotion":{"id":1,"timestamp_us":4294967295,"gyro":[0.5,-1.0,0.0],"accel":[0.0,9.80665,0.0]}}"#.into()),
            event(InputEvent::PadMotion(PadMotion { id: 1, timestamp_us: u32::MAX, gyro: [0.5, -1.0, 0.0], accel: [0.0, 9.80665, 0.0] })));
        assert_eq!(parse(r#"{"PadBattery":{"id":1,"percent":40,"charging":true}}"#.into()),
            event(InputEvent::PadBattery { id: 1, percent: 40, charging: true }));
        assert_eq!(parse(r#"{"GamepadDisconnected":{"id":1}}"#.into()), event(InputEvent::GamepadDisconnected { id: 1 }));
    }
}
