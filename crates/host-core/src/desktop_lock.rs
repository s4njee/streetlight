//! What viewers may do while the PC is locked (DESK-13). A paired device never replaces the
//! password. With "Connect while locked", which is off until someone at the PC allows it, a device
//! sees the lock screen and may type the password there, and nothing else. Every other device's
//! picture pauses. Sound is off for all, as notifications and calls would tell too much.

use super::*;
use std::sync::{OnceLock, Weak};
use streetlight_proto::control::{PcLock, valid_typed_text};

/// Passwords a device may hand in that don't unlock the PC, before a wait. One fewer than the three
/// after which Linux's own check (`pam_faillock`) shuts the person at the PC out too.
const TRIES: u32 = 2;
const TRIES_WAIT: Duration = Duration::from_secs(15 * 60);
/// The PC unlocked by a device is one that unlocks this soon after its Enter.
const UNLOCKS_WITHIN: Duration = Duration::from_secs(10);

const SHIFT: [u16; 2] = [42, 54];
/// Enter, and the keypad's
const ENTER: [u16; 2] = [28, 96];
const BACKSPACE: u16 = 14;

/// A key for the lock screen
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockKey {
    /// The key that has this character on the PC's layout, pressed and let go
    Char(char),
    /// A Linux key code: a character's key, Shift or Backspace
    Key { code: u16, down: bool },
    /// Pressed and let go: hands in what was typed
    Enter,
}

/// Whether this key types a character: the rows of the main block, the extra key beside Shift, and
/// the ones Japanese and Brazilian keyboards add.
pub fn types_character(code: u16) -> bool {
    matches!(code, 2..=13 | 16..=27 | 30..=41 | 43..=53 | 57 | 86 | 89 | 124)
}

/// The keys of an event that a password needs, in order. None of the rest: no shortcut, pointer,
/// pen or controller reaches a locked PC.
fn password_keys(event: &InputEvent) -> Vec<LockKey> {
    match event {
        InputEvent::Text(text) if valid_typed_text(text) => text.chars().filter(|&c| c != '\t')
            .map(|c| if c == '\n' { LockKey::Enter } else { LockKey::Char(c) }).collect(),
        InputEvent::Key { code, down } if ENTER.contains(code) => down.then_some(LockKey::Enter).into_iter().collect(),
        &InputEvent::Key { code, down } if types_character(code) || SHIFT.contains(&code) || code == BACKSPACE =>
            vec![LockKey::Key { code, down }],
        _ => Vec::new(),
    }
}

#[derive(Default)]
pub(super) struct Lock {
    locked: bool,
    /// Passwords handed in since each device last unlocked the PC, and when the last one was
    tries: BTreeMap<String, (u32, Instant)>,
    /// The device and name of the last viewer to hand one in
    last: Option<(String, String, Instant)>,
    /// The device that unlocked the PC, until it's locked again
    unlocked_by: Option<String>,
    unknown_character: bool,
    /// Counts the times that device has left
    left: u64,
}

impl Lock {
    fn waits(&self, device: &str, now: Instant) -> bool {
        self.tries.get(device).is_some_and(|&(count, last)| count >= TRIES && now.duration_since(last) < TRIES_WAIT)
    }

    /// Counts a password handed in; true when it's the last one for now.
    fn hand_in(&mut self, device: &str, name: &str, now: Instant) -> bool {
        let (count, last) = self.tries.entry(device.to_owned()).or_insert((0, now));
        if now.duration_since(*last) >= TRIES_WAIT { *count = 0; }
        (*count, *last) = (*count + 1, now);
        self.last = Some((device.to_owned(), name.to_owned(), now));
        self.tries[device].0 >= TRIES
    }

    /// Notes the PC's lock as it is now. The name of the viewer that unlocked it, if one just did.
    fn note(&mut self, locked: bool, now: Instant) -> Option<String> {
        let opened = self.locked && !locked;
        self.locked = locked;
        if locked { self.unlocked_by = None; }
        if !opened { return None; }
        self.unknown_character = false;
        let (device, name, _) = self.last.take().filter(|&(_, _, at)| now.duration_since(at) < UNLOCKS_WITHIN)?;
        self.tries.remove(&device);
        self.unlocked_by = Some(device);
        Some(name)
    }
}

/// The service's side of the lock
#[derive(Default)]
pub(super) struct Locking {
    pub(super) state: Mutex<Lock>,
    /// For the wait before the PC locks again
    pub(super) service: OnceLock<Weak<State>>,
}

impl State {
    /// Whether this device may connect while the PC is locked, and type its password.
    fn may_unlock(&self, fingerprint: &str) -> bool {
        self.trust.lock().unwrap().iter().any(|c| c.fingerprint == fingerprint && c.permissions.view && c.permissions.control && c.unlock)
    }

    pub(super) fn ensure_unlocked_for(&self, fingerprint: &str) -> Result<()> {
        ensure!(!self.platform.locked() || self.may_unlock(fingerprint),
            "the PC is locked; unlock it there first, or allow \u{201c}Connect while locked\u{201d} for this device on the host's page");
        Ok(())
    }

    /// Applies the PC's lock as it is now: whose picture pauses, and who unlocked it.
    pub(super) fn apply_lock(&self) {
        let locked = self.platform.locked();
        let viewers: Vec<(u64, String)> = self.session.lock().unwrap().iter()
            .flat_map(|s| std::iter::once((s.owner, s.fingerprint.clone())).chain(s.watchers.iter().map(|w| (w.owner, w.fingerprint.clone()))))
            .collect();
        self.media.set_lock(locked.then(|| viewers.into_iter().filter(|(_, device)| self.may_unlock(device)).map(|(id, _)| id).collect()));
        let (changed, viewer) = {
            let mut lock = self.lock.state.lock().unwrap();
            let changed = lock.locked != locked;
            (changed, lock.note(locked, Instant::now()))
        };
        if changed && !locked { self.platform.opened(viewer.as_deref()); }
        if locked { self.settle_microphone(); }
        // A picture that starts again needs a whole frame.
        self.force_idr.store(true, Ordering::Release);
        self.pairing.notify();
    }

    /// The same, when what changed matters only behind the lock.
    pub(super) fn apply_if_locked(&self) {
        if self.lock.state.lock().unwrap().locked || self.platform.locked() { self.apply_lock(); }
    }

    /// A viewer in control types while the PC is locked.
    pub(super) fn type_password(&self, fingerprint: &str, name: &str, event: &InputEvent) {
        if !self.may_unlock(fingerprint) { return; }
        for key in password_keys(event) {
            let (last_try, waited) = {
                let mut lock = self.lock.state.lock().unwrap();
                let now = Instant::now();
                if lock.waits(fingerprint, now) { return; }
                let waited = lock.tries.get(fingerprint).is_some_and(|tries| tries.0 >= TRIES);
                if waited { lock.tries.remove(fingerprint); }
                (key == LockKey::Enter && lock.hand_in(fingerprint, name, now), waited)
            };
            let known = self.platform.type_on_lock(key).unwrap_or_else(|error| {
                tracing::warn!("typing on the lock screen: {error}");
                true
            });
            let changed = std::mem::replace(&mut self.lock.state.lock().unwrap().unknown_character, !known) == known;
            if last_try {
                self.platform.tries_used_up(name);
            }
            if last_try || waited || changed { self.pairing.notify(); }
        }
    }

    pub(super) fn lock_as_seen_by(&self, owner: u64) -> PcLock {
        if !self.platform.locked() { return PcLock::default(); }
        let viewer = self.session.lock().unwrap().as_ref().and_then(|s| {
            if s.owner == owner { Some((s.fingerprint.clone(), s.access.control)) }
            else { s.watchers.iter().find(|w| w.owner == owner).map(|w| (w.fingerprint.clone(), false)) }
        });
        let (device, control) = viewer.unwrap_or_default();
        let shown = self.may_unlock(&device);
        let lock = self.lock.state.lock().unwrap();
        PcLock { locked: true, shown, types: shown && control, waits: shown && lock.waits(&device, Instant::now()),
            unknown_character: shown && control && lock.unknown_character }
    }

    fn has_viewer(&self, device: &str) -> bool {
        self.session.lock().unwrap().as_ref()
            .is_some_and(|s| s.fingerprint == device || s.watchers.iter().any(|w| w.fingerprint == device))
    }

    /// Locks the PC again a while after the device that unlocked it has left, unless it came back.
    pub(super) fn lock_after_leaving(&self, lost: bool) {
        let Some(device) = self.lock.state.lock().unwrap().unlocked_by.clone() else { return };
        if self.has_viewer(&device) { return; }
        let Some(wait) = self.platform.locks_after(lost) else { return };
        let left = {
            let mut lock = self.lock.state.lock().unwrap();
            lock.left += 1;
            lock.left
        };
        let Some(service) = self.lock.service.get().cloned() else { return };
        let _ = std::thread::Builder::new().name("sl-lock-again".into()).spawn(move || {
            std::thread::sleep(wait);
            let Some(state) = service.upgrade() else { return };
            let still = {
                let lock = state.lock.state.lock().unwrap();
                lock.left == left && lock.unlocked_by.as_ref() == Some(&device)
            };
            if still && !state.has_viewer(&device) {
                tracing::info!("locking the PC again: the device that unlocked it has left");
                state.platform.lock();
            }
        });
    }

    /// The host is stopping, so nothing would lock the PC again later.
    pub(super) fn lock_before_stopping(&self) {
        if self.lock.state.lock().unwrap().unlocked_by.take().is_some() && self.platform.locks_after(false).is_some() {
            self.platform.lock();
        }
    }
}

impl Service {
    /// The platform's [`DesktopPlatform::locked`] has changed.
    pub fn lock_changed(&self) { self.state.apply_lock(); }

    /// "Connect while locked" for a device that may control the desktop. Applies at once.
    pub fn set_device_unlock(&self, fingerprint: &str, allowed: bool) -> Result<()> {
        let state = &self.state;
        {
            let mut guard = state.trust.lock().unwrap();
            let mut next = guard.clone();
            let device = next.iter_mut().find(|c| c.fingerprint == fingerprint).context("paired device not found")?;
            let allowed = allowed && device.permissions.view && device.permissions.control && state.platform.supports_unlock();
            if device.unlock == allowed { return Ok(()); }
            device.unlock = allowed;
            state.save_trust(&next)?;
            *guard = next;
        }
        state.apply_if_locked();
        state.pairing.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_passwords_keys_pass() {
        let key = |code, down| InputEvent::Key { code, down };
        for code in [2, 16, 57, 42, 54, 14, 86] {
            assert_eq!(password_keys(&key(code, true)), [LockKey::Key { code, down: true }]);
        }
        assert_eq!(password_keys(&key(28, true)), [LockKey::Enter]);
        assert!(password_keys(&key(28, false)).is_empty(), "Enter is let go with its press");
        // Esc, Tab, Ctrl, Alt, Caps Lock, F1, F2, Delete, Power, Super
        for code in [1, 15, 29, 56, 58, 59, 60, 111, 116, 125] { assert!(password_keys(&key(code, true)).is_empty(), "{code}"); }
        assert_eq!(password_keys(&InputEvent::Text("a\té\u{8}\n".into())),
            [LockKey::Char('a'), LockKey::Char('é'), LockKey::Char('\u{8}'), LockKey::Enter]);
        assert!(password_keys(&InputEvent::MouseMove { dx: 1, dy: 1 }).is_empty());
    }

    #[test]
    fn two_tries_then_a_wait_which_ends_by_itself_or_with_the_right_password() {
        let mut lock = Lock::default();
        let start = Instant::now();
        lock.note(true, start);
        assert!(!lock.hand_in("a", "Phone", start) && !lock.waits("a", start));
        assert!(lock.hand_in("a", "Phone", start) && lock.waits("a", start));
        assert!(!lock.waits("b", start), "another device has its own");
        assert!(!lock.waits("a", start + TRIES_WAIT));
        assert!(!lock.hand_in("a", "Phone", start + TRIES_WAIT), "counted afresh");
        let later = start + TRIES_WAIT + Duration::from_secs(2);
        assert_eq!(lock.note(false, later).as_deref(), Some("Phone"));
        assert!(lock.tries.is_empty() && lock.unlocked_by.as_deref() == Some("a"));
        lock.note(true, later);
        assert!(lock.unlocked_by.is_none());
        lock.hand_in("a", "Phone", later);
        assert_eq!(lock.note(false, later + UNLOCKS_WITHIN), None, "someone at the PC unlocked it");
        assert_eq!(lock.tries["a"].0, 1, "which doesn't give the device its tries back");
    }
}
