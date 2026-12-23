//! The microphone of the viewer in control, on the PC (GAME-10). Off for every device until the host's
//! page allows it, and off again whenever the viewer loses control, leaves, or the PC locks.

use super::*;
use streetlight_proto::control::MICROPHONE_FRAME;

/// Lost sound that is worth filling in: 50 ms. After more, it just goes on.
const FILLED_IN: u32 = 5;

/// A microphone that is on
pub(super) struct Microphone {
    owner: u64,
    viewer: String,
    decoder: opus::Decoder,
    /// The number of the packet to come, once one has
    next: Option<u32>,
}

impl Microphone {
    fn new(owner: u64, viewer: String) -> Result<Self> {
        Ok(Self { owner, viewer, decoder: opus::Decoder::new(48_000, opus::Channels::Mono)?, next: None })
    }

    /// Hands `play` packet `number`'s sound, after a guess at what was lost before it. A packet that
    /// comes late or twice is dropped.
    fn sound(&mut self, number: u32, opus: &[u8], mut play: impl FnMut(&[f32])) {
        let lost = number.wrapping_sub(self.next.unwrap_or(number));
        if lost > u32::MAX / 2 { return; }
        let mut pcm = [0f32; MICROPHONE_FRAME];
        for _ in 0..if lost <= FILLED_IN { lost } else { 0 } {
            if let Ok(samples) = self.decoder.decode_float(&[], &mut pcm, false) { play(&pcm[..samples]); }
        }
        // Longer packets than ours don't fit, and fail here.
        if let Ok(samples) = self.decoder.decode_float(opus, &mut pcm, false) {
            self.next = Some(number.wrapping_add(1));
            play(&pcm[..samples]);
        }
    }
}

impl State {
    /// Whether connection `owner` is in control, from a device that may use its microphone here.
    /// The viewer's name, if so.
    fn microphone_allowed(&self, owner: u64) -> Result<String> {
        ensure!(self.platform.supports_microphone(), "this host has no microphone for viewers");
        ensure!(!self.platform.locked(), "the PC is locked; the microphone works once it's unlocked");
        let (device, viewer) = self.session.lock().unwrap().as_ref().filter(|s| s.owner == owner && s.ready)
            .map(|s| (s.fingerprint.clone(), s.client.clone())).context("only the viewer in control can use its microphone")?;
        ensure!(self.trust.lock().unwrap().iter().any(|c| c.fingerprint == device && c.permissions.view && c.microphone),
            "this device's microphone isn't allowed; allow it on the host's page");
        Ok(viewer)
    }

    /// Turns connection `owner`'s microphone on or off. Whether it's on now.
    ///
    /// Call this and [`Self::settle_microphone`] with no session lock held: they take it inside
    /// the microphone's.
    pub(super) fn set_microphone(&self, owner: u64, on: bool) -> Result<bool> {
        let mut microphone = self.microphone.lock().unwrap();
        if !on {
            if microphone.as_ref().is_some_and(|m| m.owner == owner) { self.stop_microphone(&mut microphone); }
            return Ok(false);
        }
        let viewer = self.microphone_allowed(owner)?;
        if microphone.as_ref().is_some_and(|m| m.owner == owner) { return Ok(true); }
        self.stop_microphone(&mut microphone);
        let started = Microphone::new(owner, viewer)?;
        self.platform.start_microphone(&started.viewer).map_err(anyhow::Error::msg)?;
        *microphone = Some(started);
        drop(microphone);
        // The viewer may have left while the PC's microphone was being made.
        self.settle_microphone();
        self.pairing.notify();
        ensure!(self.has_microphone(owner), "the microphone went off again");
        Ok(true)
    }

    fn stop_microphone(&self, microphone: &mut Option<Microphone>) {
        let Some(stopped) = microphone.take() else { return };
        self.platform.stop_microphone(&stopped.viewer);
        self.pairing.notify();
    }

    /// Turns the microphone off once its viewer may no longer use it.
    pub(super) fn settle_microphone(&self) {
        let mut microphone = self.microphone.lock().unwrap();
        if microphone.as_ref().is_some_and(|m| self.microphone_allowed(m.owner).is_err()) { self.stop_microphone(&mut microphone); }
    }

    pub(super) fn has_microphone(&self, owner: u64) -> bool {
        self.microphone.lock().unwrap().as_ref().is_some_and(|m| m.owner == owner)
    }

    /// The viewer whose microphone is on
    pub(super) fn microphone_viewer(&self) -> Option<String> {
        self.microphone.lock().unwrap().as_ref().map(|m| m.viewer.clone())
    }

    pub(super) fn play_microphone(&self, owner: u64, number: u32, opus: &[u8]) {
        // Being turned on or off: this packet doesn't matter.
        let Ok(mut microphone) = self.microphone.try_lock() else { return };
        if let Some(microphone) = microphone.as_mut().filter(|m| m.owner == owner) {
            microphone.sound(number, opus, |pcm| self.platform.microphone(pcm));
        }
    }
}

impl Service {
    /// Whether a device that may view the desktop may use its microphone here. Applies at once.
    pub fn set_device_microphone(&self, fingerprint: &str, allowed: bool) -> Result<()> {
        let state = &self.state;
        {
            let mut guard = state.trust.lock().unwrap();
            let mut next = guard.clone();
            let device = next.iter_mut().find(|c| c.fingerprint == fingerprint).context("paired device not found")?;
            let allowed = allowed && device.permissions.view && state.platform.supports_microphone();
            if device.microphone == allowed { return Ok(()); }
            device.microphone = allowed;
            state.save_trust(&next)?;
            *guard = next;
        }
        state.settle_microphone();
        state.pairing.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_sound_is_filled_in_and_late_sound_dropped() {
        let mut encoder = opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip).unwrap();
        let mut packet = || encoder.encode_vec_float(&[0.1; MICROPHONE_FRAME], 1000).unwrap();
        let mut microphone = Microphone::new(1, "Desk".into()).unwrap();
        let mut frames = |number: u32, opus: &[u8]| {
            let mut frames = 0;
            microphone.sound(number, opus, |pcm| { assert_eq!(pcm.len(), MICROPHONE_FRAME); frames += 1; });
            frames
        };
        assert_eq!(frames(u32::MAX, &packet()), 1, "it starts anywhere, and the numbers wrap");
        assert_eq!(frames(2, &packet()), 3, "two were lost");
        assert_eq!(frames(1, &packet()), 0, "late");
        assert_eq!(frames(100, &packet()), 1, "a long gap isn't filled in");
        assert_eq!(frames(101, b"\xff\xff\xff"), 0, "not sound");
    }
}
