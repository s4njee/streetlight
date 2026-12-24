//! The viewer's menus with a controller (VIEW-2): its buttons as the keys the page already takes, and
//! L1 + R1 + Select + Start to leave a stream, as other streaming viewers have it.
use std::collections::HashSet;
use std::time::{Duration, Instant};

use gilrs::{Axis, Button, EventType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press { Key(&'static str), Leave }

const LEAVE: [Button; 4] = [Button::LeftTrigger, Button::RightTrigger, Button::Select, Button::Start];
/// Before a held direction repeats, and between repeats
const HOLD: Duration = Duration::from_millis(400);
const REPEAT: Duration = Duration::from_millis(120);

#[derive(Default)]
struct Pad {
    down: HashSet<Button>,
    /// The direction the stick is pushed, or the D-pad pressed, and when it next counts
    toward: Option<(&'static str, Instant)>,
    stick: (f32, f32),
}

impl Pad {
    fn event(&mut self, event: &EventType, now: Instant) -> Option<Press> {
        match *event {
            EventType::ButtonPressed(button, _) => {
                self.down.insert(button);
                if LEAVE.contains(&button) { return LEAVE.iter().all(|b| self.down.contains(b)).then_some(Press::Leave); }
                match button {
                    Button::South => Some(Press::Key("Enter")),
                    Button::East => Some(Press::Key("Escape")),
                    _ => self.steer(now),
                }
            }
            EventType::ButtonReleased(button, _) => { self.down.remove(&button); self.steer(now) }
            EventType::AxisChanged(Axis::LeftStickX, x, _) => { self.stick.0 = x; self.steer(now) }
            EventType::AxisChanged(Axis::LeftStickY, y, _) => { self.stick.1 = y; self.steer(now) }
            EventType::Disconnected => { *self = Self::default(); None }
            _ => None,
        }
    }

    fn direction(&self) -> Option<&'static str> {
        // Back to the middle takes less than it took to leave it, so a loose stick doesn't chatter.
        let enough = if self.toward.is_some() { 0.4 } else { 0.6 };
        let (x, y) = self.stick;
        let keys = [(Button::DPadLeft, "ArrowLeft"), (Button::DPadRight, "ArrowRight"), (Button::DPadUp, "ArrowUp"), (Button::DPadDown, "ArrowDown")];
        if let Some((_, key)) = keys.into_iter().find(|(button, _)| self.down.contains(button)) { return Some(key); }
        if x.abs().max(y.abs()) < enough { return None; }
        Some(if x.abs() > y.abs() { if x < 0.0 { "ArrowLeft" } else { "ArrowRight" } } else if y > 0.0 { "ArrowUp" } else { "ArrowDown" })
    }

    fn steer(&mut self, now: Instant) -> Option<Press> {
        let toward = self.direction();
        if toward == self.toward.map(|(key, _)| key) { return None; }
        self.toward = toward.map(|key| (key, now + HOLD));
        toward.map(Press::Key)
    }

    fn repeat(&mut self, now: Instant) -> Option<Press> {
        let (key, due) = self.toward.as_mut()?;
        (now >= *due).then(|| { *due = now + REPEAT; Press::Key(key) })
    }
}

/// Calls `pressed` from a thread of its own for as long as the program runs.
pub fn spawn(pressed: impl Fn(Press) + Send + 'static) {
    let run = move || {
        let mut gilrs = match gilrs::Gilrs::new() { Ok(gilrs) => gilrs, Err(error) => return tracing::warn!("no controllers in the menus: {error}") };
        let mut pads: std::collections::HashMap<gilrs::GamepadId, Pad> = Default::default();
        loop {
            let event = gilrs.next_event_blocking(Some(Duration::from_millis(if pads.values().any(|pad| pad.toward.is_some()) { 30 } else { 1000 })));
            let now = Instant::now();
            if let Some(event) = event {
                // One that this PC's own host made is a viewer's, not this person's.
                if !gilrs.gamepad(event.id).os_name().starts_with("Streetlight")
                    && let Some(press) = pads.entry(event.id).or_default().event(&event.event, now) { pressed(press); }
            }
            for pad in pads.values_mut() { if let Some(press) = pad.repeat(now) { pressed(press); } }
        }
    };
    if let Err(error) = std::thread::Builder::new().name("menu-pad".into()).spawn(run) { tracing::warn!("no controllers in the menus: {error}"); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stick_steers_once_then_repeats() {
        let (mut pad, start) = (Pad::default(), Instant::now());
        pad.stick = (0.5, 0.0);
        assert_eq!(pad.steer(start), None, "not far enough");
        pad.stick = (0.9, 0.2);
        assert_eq!(pad.steer(start), Some(Press::Key("ArrowRight")));
        pad.stick = (0.5, 0.2);
        assert_eq!(pad.steer(start), None, "still held");
        assert_eq!(pad.repeat(start + HOLD / 2), None);
        assert_eq!(pad.repeat(start + HOLD), Some(Press::Key("ArrowRight")));
        assert_eq!(pad.repeat(start + HOLD + REPEAT / 2), None);
        pad.stick = (0.0, 0.0);
        assert_eq!(pad.steer(start), None);
        assert_eq!(pad.repeat(start + HOLD * 9), None);
        pad.stick = (0.1, 1.0);
        assert_eq!(pad.steer(start), Some(Press::Key("ArrowUp")), "a stick's up is positive");
    }
}
