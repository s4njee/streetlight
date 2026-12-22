//! Serialize input, discard obsolete queued events, and release input that
//! actually made it onto the wire when the viewer pauses control.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, atomic::Ordering};

use streetlight_proto::{control::{self, InputEvent, MouseButton, TouchPhase}, net};
use tokio::sync::mpsc;

use crate::Shared;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub generation: u64,
    pub session: u64,
    pub scoped: bool,
}

impl Stamp {
    pub fn current(shared: &Shared) -> Self {
        Self {
            generation: shared.input_generation.load(Ordering::Acquire),
            session: shared.cursor_epoch.load(Ordering::Acquire),
            scoped: shared.scoped_input.load(Ordering::Relaxed),
        }
    }

    fn accepts(self, shared: &Shared) -> bool {
        self == Self::current(shared) && shared.local_input.load(Ordering::Acquire) && stream_accepts_input(shared)
    }

    fn wrap(self, event: InputEvent) -> InputEvent {
        if self.scoped {
            InputEvent::Scoped { epoch: self.session, body: control::encode(&event)[4..].to_vec() }
        } else {
            event
        }
    }
}

pub(crate) enum Command {
    Send(Stamp, InputEvent),
    Release(u64),
}

fn stream_accepts_input(shared: &Shared) -> bool {
    shared.active_session()
        && shared.permissions.lock().unwrap().is_none_or(|p| p.view && p.control)
}

#[derive(Default)]
struct Held {
    keys: BTreeSet<u16>,
    buttons: Vec<MouseButton>,
    touches: BTreeMap<u8, (u16, u16)>,
    pads: BTreeSet<u8>,
    pen: bool,
}

impl Held {
    fn sent(&mut self, event: &InputEvent) {
        match *event {
            InputEvent::Key { code, down: true } => { self.keys.insert(code); }
            InputEvent::Key { code, down: false } => { self.keys.remove(&code); }
            InputEvent::MouseButton { button, down: true } => {
                if !self.buttons.contains(&button) { self.buttons.push(button); }
            }
            InputEvent::MouseButton { button, down: false } => self.buttons.retain(|b| *b != button),
            InputEvent::Touch { id, phase: TouchPhase::Down, x, y } => { self.touches.insert(id, (x, y)); }
            InputEvent::Touch { id, phase: TouchPhase::Move, x, y } => {
                if let Some(position) = self.touches.get_mut(&id) { *position = (x, y); }
            }
            InputEvent::Touch { id, phase: TouchPhase::Up, .. } => { self.touches.remove(&id); }
            InputEvent::Gamepad(state) | InputEvent::PadState { state, .. } => { self.pads.insert(state.id); }
            InputEvent::GamepadDisconnected { id } => { self.pads.remove(&id); }
            InputEvent::Pen(pen) => self.pen = pen.near,
            _ => {}
        }
    }

    fn release(&mut self) -> Vec<InputEvent> {
        let Self { keys, buttons, touches, pads, pen } = std::mem::take(self);
        keys.into_iter().map(|code| InputEvent::Key { code, down: false })
            .chain(buttons.into_iter().map(|button| InputEvent::MouseButton { button, down: false }))
            .chain(touches.into_iter().map(|(id, (x, y))| InputEvent::Touch { id, phase: TouchPhase::Up, x, y }))
            .chain(pads.into_iter().map(|id| InputEvent::GamepadDisconnected { id }))
            .chain(pen.then(|| InputEvent::Pen(Default::default())))
            .collect()
    }
}

pub(crate) async fn run(conn: quinn::Connection, mut rx: mpsc::UnboundedReceiver<Command>, shared: Arc<Shared>) {
    let Ok(mut sender) = conn.open_uni().await else { return };
    let _ = sender.set_priority(10);
    let mut held = Held::default();
    let mut held_stamp: Option<Stamp> = None;
    let mut pending = None;
    loop {
        let command = match pending.take() {
            Some(command) => command,
            None => {
                let Some(command) = rx.recv().await else { return };
                command
            }
        };

        let (stamp, event) = match command {
            Command::Release(session) => {
                if let Some(stamp) = held_stamp.filter(|s| s.session == session) {
                    for event in held.release() {
                        if Stamp::current(&shared).session != session || !stream_accepts_input(&shared) {
                            break; // Host teardown or revocation releases that session.
                        }
                        if net::send_msg(&mut sender, &stamp.wrap(event)).await.is_err() { return; }
                    }
                }
                continue;
            }
            Command::Send(stamp, event) if stamp.accepts(&shared) => (stamp, event),
            Command::Send(_, _) => continue,
        };

        let event = match event {
            InputEvent::MouseMove { mut dx, mut dy } => {
                while let Ok(next) = rx.try_recv() {
                    match next {
                        Command::Send(next_stamp, InputEvent::MouseMove { dx: x, dy: y }) if next_stamp == stamp => {
                            if let (Some(sum_x), Some(sum_y)) = (dx.checked_add(x), dy.checked_add(y)) {
                                dx = sum_x;
                                dy = sum_y;
                            } else {
                                pending = Some(Command::Send(next_stamp, InputEvent::MouseMove { dx: x, dy: y }));
                                break;
                            }
                        }
                        other => { pending = Some(other); break; }
                    }
                }
                InputEvent::MouseMove { dx, dy }
            }
            event => event,
        };
        if !stamp.accepts(&shared) { continue; }
        if held_stamp.is_none_or(|old| old.session != stamp.session) { held = Held::default(); }
        held_stamp = Some(stamp);
        if net::send_msg(&mut sender, &stamp.wrap(event.clone())).await.is_err() { return; }
        held.sent(&event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_reconciles_only_forwarded_pressed_state() {
        let mut held = Held::default();
        held.sent(&InputEvent::Key { code: 1, down: true });
        held.sent(&InputEvent::Key { code: 15, down: true });
        held.sent(&InputEvent::Key { code: 15, down: false });
        held.sent(&InputEvent::MouseButton { button: MouseButton::Left, down: true });
        held.sent(&InputEvent::Touch { id: 2, phase: TouchPhase::Down, x: 1, y: 2 });
        held.sent(&InputEvent::Touch { id: 2, phase: TouchPhase::Move, x: 3, y: 4 });
        held.sent(&InputEvent::Gamepad(control::GamepadState { id: 9, ..Default::default() }));
        let opened = held.release();
        assert!(matches!(opened.as_slice(), [
            InputEvent::Key { code: 1, down: false },
            InputEvent::MouseButton { button: MouseButton::Left, down: false },
            InputEvent::Touch { id: 2, phase: TouchPhase::Up, x: 3, y: 4 },
            InputEvent::GamepadDisconnected { id: 9 },
        ]));
        assert!(held.release().is_empty());
    }
}
