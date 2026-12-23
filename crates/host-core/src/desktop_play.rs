//! Several viewers in one game (GAME-13). A watcher the viewer in control lets play sends its
//! controllers, and nothing else. The stream has four controllers in all: each viewer's own
//! numbers are mapped to those, and rumble and lights go back to the viewer that has the controller.

use super::*;
use streetlight_proto::control::{MAX_PADS, Players};

/// Who plays, and whose each of the stream's controllers is
#[derive(Default)]
pub(super) struct Play {
    /// Watchers let in to play. One that takes control stays in, to play on when it gives it back.
    playing: Vec<u64>,
    asking: Vec<u64>,
    /// The viewer that has each of the PC's controllers, and its own number for it
    pads: [Option<(u64, u8)>; MAX_PADS],
}

impl Play {
    fn find(&self, owner: u64, id: u8) -> Option<u8> {
        self.pads.iter().position(|pad| *pad == Some((owner, id))).map(|slot| slot as u8)
    }

    /// The PC's controller for `owner`'s number `id`. A new one keeps its number if that's free.
    fn plug(&mut self, owner: u64, id: u8) -> Option<u8> {
        if let Some(slot) = self.find(owner, id) { return Some(slot); }
        let same = usize::from(id);
        let slot = if self.pads.get(same).is_some_and(Option::is_none) { same } else { self.pads.iter().position(Option::is_none)? };
        self.pads[slot] = Some((owner, id));
        Some(slot as u8)
    }

    /// The event as the PC's own controller; `None` when there is no such controller, or no room.
    fn place(&mut self, owner: u64, event: InputEvent) -> Option<InputEvent> {
        let id = event.pad_id()?;
        let slot = match event {
            InputEvent::Gamepad(_) | InputEvent::PadState { .. } => self.plug(owner, id)?,
            _ => self.find(owner, id)?,
        };
        if matches!(event, InputEvent::GamepadDisconnected { .. }) { self.pads[usize::from(slot)] = None; }
        Some(event.for_pad(slot))
    }

    /// Takes the controllers of the viewers `whose` names; the PC's numbers for them.
    fn unplug(&mut self, whose: impl Fn(u64) -> bool) -> Vec<u8> {
        (0..MAX_PADS as u8).filter(|&slot| self.pads[usize::from(slot)].take_if(|(owner, _)| whose(*owner)).is_some()).collect()
    }

    /// Whose controller `slot` is. One nobody has plugged in counts as the controlling viewer's.
    fn holder(&self, slot: u8, control: u64) -> (u64, u8) {
        self.pads.get(usize::from(slot)).copied().flatten().unwrap_or((control, slot))
    }
}

impl Session {
    /// Control has moved from `old`, now a watcher. It plays on if it was playing and can be told so.
    pub(super) fn play_after_handoff(&mut self, old: u64, follows: bool) {
        let had_pads = self.play.pads.iter().flatten().any(|(owner, _)| *owner == old);
        if had_pads && follows && !self.play.playing.contains(&old) { self.play.playing.push(old); }
        let owner = self.owner;
        self.play.asking.retain(|id| *id != owner);
    }

    fn views(&self, viewer: u64) -> bool { self.owner == viewer || self.watchers.iter().any(|w| w.owner == viewer) }

    fn device_of(&self, viewer: u64) -> Option<&str> {
        if self.owner == viewer { return Some(&self.fingerprint); }
        self.watchers.iter().find(|w| w.owner == viewer).map(|w| w.fingerprint.as_str())
    }
}

impl State {
    /// Whether viewer `owner`'s controllers reach the PC now.
    fn plays(&self, s: &Session, owner: u64) -> bool {
        if s.video.is_none() || !s.ready || self.closed.load(Ordering::Acquire) || !self.control_enabled.load(Ordering::Acquire)
            || !self.platform.accepts_gamepads() { return false; }
        let controls = s.owner == owner && s.access.control;
        if !controls && !s.play.playing.contains(&owner) { return false; }
        let Some(device) = s.device_of(owner) else { return false };
        self.trust.lock().unwrap().iter().any(|d| d.fingerprint == device && d.permissions.view && d.gamepad
            && (!controls || d.permissions.control || s.play.playing.contains(&owner)))
    }

    /// A controller event from any viewer of the stream.
    pub(super) fn handle_gamepad(&self, owner: u64, event: InputEvent) {
        // Held while the platform gets the event, so none comes after its controller is unplugged.
        let _gate = self.pad_gate.lock().unwrap();
        let (epoch, event) = {
            let mut session = self.session.lock().unwrap();
            let Some(s) = session.as_mut() else { return };
            if !self.plays(s, owner) { return; }
            let scoped = if s.owner == owner { s.scoped } else { s.watchers.iter().any(|w| w.owner == owner && w.scoped) };
            let epoch = s.epoch;
            let Some(event) = event.for_epoch(scoped.then_some(epoch)).filter(InputEvent::is_gamepad) else { return };
            let unplugs = matches!(event, InputEvent::GamepadDisconnected { .. });
            if self.platform.locked() && !unplugs { return; }
            let Some(event) = s.play.place(owner, event) else { return };
            (epoch, event)
        };
        self.platform.input(epoch, event);
    }

    /// Unplugs the controllers of viewers that may no longer play or have left. Call it, holding
    /// no lock on the session, after any change to who plays.
    pub(super) fn settle_pads(&self) {
        let _gate = self.pad_gate.lock().unwrap();
        let (epoch, gone) = {
            let mut session = self.session.lock().unwrap();
            let Some(s) = session.as_mut() else { return };
            let mut play = std::mem::take(&mut s.play);
            play.playing.retain(|id| s.views(*id));
            play.asking.retain(|id| s.watchers.iter().any(|w| w.owner == *id));
            s.play = play;
            let stay: Vec<u64> = s.play.pads.iter().flatten().map(|(owner, _)| *owner).filter(|owner| self.plays(s, *owner)).collect();
            (s.epoch, s.play.unplug(|owner| !stay.contains(&owner)))
        };
        for id in gone { self.platform.input(epoch, InputEvent::GamepadDisconnected { id }); }
    }

    /// Nobody but the viewer in control plays any more.
    pub(super) fn stop_players(&self) {
        if let Some(s) = self.session.lock().unwrap().as_mut() {
            s.play.playing.clear();
            s.play.asking.clear();
        }
        self.settle_pads();
    }

    pub(super) fn players_as_seen_by(&self, owner: u64) -> Players {
        let session = self.session.lock().unwrap();
        let Some(s) = session.as_ref().filter(|s| s.video.is_some()) else { return Players::default() };
        let device = s.device_of(owner);
        Players {
            playing: s.play.playing.iter().copied().filter(|id| *id != s.owner).collect(),
            asking: if s.owner == owner { s.play.asking.clone() } else { Vec::new() },
            you: s.play.playing.contains(&owner),
            waiting: s.play.asking.contains(&owner),
            allowed: self.control_enabled.load(Ordering::Acquire) && self.platform.accepts_gamepads()
                && self.trust.lock().unwrap().iter().any(|d| Some(d.fingerprint.as_str()) == device && d.gamepad),
        }
    }

    pub(super) fn ask_to_play_with(&self, owner: u64) -> Result<()> {
        ensure!(self.players_as_seen_by(owner).allowed, "this device may not use controllers; allow it on the host's page");
        {
            let mut session = self.session.lock().unwrap();
            let s = session.as_mut().context("there is no stream")?;
            ensure!(s.watchers.iter().any(|w| w.owner == owner), "only a viewer watching the stream asks to play");
            ensure!(!s.play.playing.contains(&owner), "this viewer already plays");
            ensure!(self.play_followers.lock().unwrap().contains(&s.owner), "the viewer in control can't be asked: it needs a newer Streetlight");
            if !s.play.asking.contains(&owner) { s.play.asking.push(owner); }
        }
        self.pairing.notify();
        Ok(())
    }

    pub(super) fn set_playing(&self, owner: u64, id: u64, play: bool) -> Result<()> {
        if play { ensure!(self.players_as_seen_by(id).allowed, "that device may not use controllers; allow it on the host's page"); }
        {
            let mut session = self.session.lock().unwrap();
            let s = session.as_mut().context("there is no stream")?;
            ensure!(s.owner == owner || (owner == id && !play), "only the viewer in control says who plays");
            ensure!(s.watchers.iter().any(|w| w.owner == id), "that viewer isn't watching");
            s.play.asking.retain(|asker| *asker != id);
            if !play { s.play.playing.retain(|player| *player != id); }
            else if !s.play.playing.contains(&id) {
                ensure!(self.play_followers.lock().unwrap().contains(&id), "that viewer needs a newer Streetlight to play");
                s.play.playing.push(id);
            }
        }
        self.settle_pads();
        self.pairing.notify();
        Ok(())
    }

    /// The viewer that has the PC's controller `slot`, if it may play, and its own number for it.
    pub(super) fn pad_holder(&self, epoch: u64, slot: u8) -> Option<(u64, u8)> {
        if usize::from(slot) >= MAX_PADS { return None; }
        let session = self.session.lock().unwrap();
        let s = session.as_ref().filter(|s| s.epoch == epoch)?;
        let (owner, id) = s.play.holder(slot, s.owner);
        self.plays(s, owner).then_some((owner, id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::control::GamepadState;

    fn pad(id: u8) -> InputEvent { InputEvent::Gamepad(GamepadState { id, ..Default::default() }) }

    #[test]
    fn viewers_share_four_controllers_and_keep_their_own_numbers() {
        let mut play = Play::default();
        let slot = |play: &mut Play, owner, event: InputEvent| play.place(owner, event).and_then(|e| e.pad_id());
        assert_eq!(slot(&mut play, 1, pad(1)), Some(1), "a free number is kept");
        assert_eq!(slot(&mut play, 2, pad(0)), Some(0));
        assert_eq!(slot(&mut play, 1, pad(0)), Some(2), "taken, so the next free one");
        assert_eq!(slot(&mut play, 2, pad(1)), Some(3));
        assert_eq!(slot(&mut play, 3, pad(0)), None, "all four are taken");
        assert_eq!(slot(&mut play, 1, pad(0)), Some(2), "and stays there");
        assert_eq!(play.holder(2, 1), (1, 0));
        assert_eq!(slot(&mut play, 3, InputEvent::PadBattery { id: 0, percent: 1, charging: false }), None);
        assert_eq!(slot(&mut play, 2, InputEvent::GamepadDisconnected { id: 0 }), Some(0));
        assert_eq!(slot(&mut play, 3, pad(0)), Some(0));
        assert_eq!(play.unplug(|owner| owner == 1), [1, 2]);
        assert_eq!(play.unplug(|owner| owner == 1), [0u8; 0]);
    }
}
