//! Viewers' controllers as Xbox 360 pads, through the ViGEmBus driver. From xv's Windows host.
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use streetlight_proto::control::{GamepadState, pad_buttons};
use vigem_client::{Client, Error, TargetId, XButtons, XGamepad, XRequestNotification, Xbox360Wired};

const SLOTS: usize = 4;
const RUMBLE_MS: u16 = 750;
const RUMBLE_RENEW: Duration = Duration::from_millis(350);

pub(super) struct Gamepads {
    client: Arc<Client>,
    slots: [Option<Pad>; SLOTS],
    retry_after: [Option<Instant>; SLOTS],
}

struct Pad {
    // Drop the pending notification before unplugging the target.
    notification: Option<Pin<Box<XRequestNotification>>>,
    target: Xbox360Wired<Arc<Client>>,
    pending: Option<XGamepad>,
    ready: bool,
    motors: (u8, u8),
    rumble_sent: Option<Instant>,
}

impl Gamepads {
    pub(super) fn connect() -> std::result::Result<Self, Error> {
        Ok(Self {
            client: Arc::new(Client::connect()?),
            slots: std::array::from_fn(|_| None),
            retry_after: [None; SLOTS],
        })
    }

    pub(super) fn update(&mut self, state: GamepadState) {
        let id = usize::from(state.id);
        if id >= SLOTS || self.retry_after[id].is_some_and(|until| Instant::now() < until) {
            return;
        }
        let report = report(state);
        match self.slots[id].as_mut() {
            Some(pad) => {
                pad.pending = Some(report);
                self.flush(id);
            }
            None => match Pad::connect(self.client.clone(), report) {
                Ok(pad) => {
                    tracing::debug!(id, "virtual Xbox controller connected");
                    self.slots[id] = Some(pad);
                    self.flush(id);
                }
                Err(error) => self.failed(id, error),
            },
        }
    }

    fn flush(&mut self, id: usize) {
        if let Some(pad) = &mut self.slots[id]
            && let Some(report) = pad.pending
        {
            match pad.target.update(&report) {
                Ok(()) => {
                    pad.pending = None;
                    if !pad.ready {
                        pad.ready = true;
                        pad.start_notifications();
                    }
                }
                // Windows completes Plug and Play asynchronously. Retain the latest state
                // until the first update succeeds, including a held button on connection.
                Err(Error::TargetNotReady) => {}
                Err(error) => self.failed(id, error),
            }
        }
    }

    fn failed(&mut self, id: usize, error: Error) {
        self.slots[id] = None;
        self.retry_after[id] = Some(Instant::now() + Duration::from_secs(1));
        tracing::warn!(id, %error, "virtual Xbox controller failed");
    }

    pub(super) fn remove(&mut self, id: u8) {
        let id = usize::from(id);
        if id < SLOTS {
            self.slots[id] = None;
            self.retry_after[id] = None;
        }
    }

    pub(super) fn clear(&mut self) {
        for id in 0..SLOTS {
            self.remove(id as u8);
        }
    }

    pub(super) fn poll(&mut self) -> Vec<(u8, u16, u16, u16)> {
        let mut rumble = Vec::new();
        for id in 0..SLOTS {
            self.flush(id);
            if let Some(pad) = &mut self.slots[id]
                && let Some((low, high, duration)) = pad.rumble()
            {
                rumble.push((id as u8, low, high, duration));
            }
        }
        rumble
    }
}

impl Pad {
    fn connect(client: Arc<Client>, report: XGamepad) -> std::result::Result<Self, Error> {
        let mut target = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
        target.plugin()?;
        Ok(Self {
            notification: None,
            target,
            pending: Some(report),
            ready: false,
            motors: (0, 0),
            rumble_sent: None,
        })
    }

    fn start_notifications(&mut self) {
        self.notification = match self.target.request_notification() {
            Ok(request) => {
                let mut request = Box::pin(request);
                request.as_mut().request();
                Some(request)
            }
            Err(error) => {
                tracing::debug!(%error, "virtual Xbox controller notifications unavailable");
                None
            }
        };
    }

    fn rumble(&mut self) -> Option<(u16, u16, u16)> {
        let mut changed = false;
        if let Some(request) = &mut self.notification {
            match request.as_mut().poll(false) {
                Ok(Some(event)) => {
                    let motors = (event.large_motor, event.small_motor);
                    changed = motors != self.motors;
                    self.motors = motors;
                    request.as_mut().request();
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(%error, "virtual Xbox controller notifications stopped");
                    self.notification = None;
                    changed = self.motors != (0, 0);
                    self.motors = (0, 0);
                }
            }
        }
        let active = self.motors != (0, 0);
        // XInput holds the last motor values. Renew a short pulse so that the
        // viewer times out naturally if the desktop, session or network goes away.
        if changed
            || active
                && self
                    .rumble_sent
                    .is_some_and(|time| time.elapsed() >= RUMBLE_RENEW)
        {
            self.rumble_sent = Some(Instant::now());
            let (low, high) = self.motors;
            return Some((
                u16::from(low) * 257,
                u16::from(high) * 257,
                if active { RUMBLE_MS } else { 0 },
            ));
        }
        None
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        // Release held input even if the operating system takes time to remove the device.
        let _ = self.target.update(&XGamepad::default());
    }
}

fn report(state: GamepadState) -> XGamepad {
    let buttons = [
        (pad_buttons::A, XButtons::A),
        (pad_buttons::B, XButtons::B),
        (pad_buttons::X, XButtons::X),
        (pad_buttons::Y, XButtons::Y),
        (pad_buttons::LB, XButtons::LB),
        (pad_buttons::RB, XButtons::RB),
        (pad_buttons::BACK, XButtons::BACK),
        (pad_buttons::START, XButtons::START),
        (pad_buttons::GUIDE, XButtons::GUIDE),
        (pad_buttons::LS, XButtons::LTHUMB),
        (pad_buttons::RS, XButtons::RTHUMB),
        (pad_buttons::UP, XButtons::UP),
        (pad_buttons::DOWN, XButtons::DOWN),
        (pad_buttons::LEFT, XButtons::LEFT),
        (pad_buttons::RIGHT, XButtons::RIGHT),
    ];
    let buttons = buttons
        .into_iter()
        .filter_map(|(wire, xinput)| (state.buttons & wire != 0).then_some(xinput))
        .fold(0, |mask, bit| mask | bit);
    XGamepad {
        buttons: XButtons(buttons),
        left_trigger: state.lt,
        right_trigger: state.rt,
        thumb_lx: state.lx,
        thumb_ly: state.ly,
        thumb_rx: state.rx,
        thumb_ry: state.ry,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_wire_buttons_and_full_range_axes_to_xinput() {
        assert_eq!(report(GamepadState::default()), XGamepad::default());
        assert_eq!(
            report(GamepadState {
                id: 3,
                buttons: pad_buttons::A
                    | pad_buttons::GUIDE
                    | pad_buttons::LS
                    | pad_buttons::LEFT
                    | pad_buttons::UP
                    | (1 << 31),
                lx: i16::MIN,
                ly: i16::MAX,
                rx: -1337,
                ry: 42,
                lt: 255,
                rt: 115,
            }),
            XGamepad {
                buttons: vigem_client::XButtons!(A | GUIDE | LTHUMB | LEFT | UP),
                left_trigger: 255,
                right_trigger: 115,
                thumb_lx: i16::MIN,
                thumb_ly: i16::MAX,
                thumb_rx: -1337,
                thumb_ry: 42,
            }
        );
    }
}
