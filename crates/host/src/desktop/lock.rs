//! KDE's lock screen (DESK-13): following it, locking the PC, and a PC that signs in by itself and
//! starts locked.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use ashpd::zbus;
use futures_util::StreamExt;

use super::curtain::{bus, command};

const SERVICE: &str = "org.freedesktop.ScreenSaver";

pub(super) fn locked() -> bool {
    bus(&["call", SERVICE, "/ScreenSaver", SERVICE, "GetActive"]).is_ok_and(|reply| reply["data"][0].as_bool() == Some(true))
}

/// Locks the session, and waits for the lock to show.
pub(super) fn lock_session() -> Result<()> {
    bus(&["call", SERVICE, "/ScreenSaver", SERVICE, "Lock"])?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !locked() {
        ensure!(Instant::now() < deadline, "the session did not lock");
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Follows the lock screen on a thread of its own, for as long as the host runs. While Plasma
/// can't be asked, the PC counts as locked; a session without a lock screen counts as open.
pub(super) struct Watch {
    locked: AtomicBool,
    since: Mutex<Instant>,
    changed: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
}

impl Watch {
    /// For a host that shares no desktop: nothing to lock.
    pub(super) fn never() -> Arc<Self> {
        Arc::new(Self { locked: AtomicBool::new(false), since: Mutex::new(Instant::now()), changed: OnceLock::new() })
    }

    /// Waits a moment for the first answer.
    pub(super) fn start() -> Arc<Self> {
        let watch = Arc::new(Self { locked: AtomicBool::new(true), since: Mutex::new(Instant::now()), changed: OnceLock::new() });
        let (answered, first) = mpsc::channel();
        let weak = Arc::downgrade(&watch);
        let _ = std::thread::Builder::new().name("sl-lock".into()).spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            runtime.block_on(async {
                while weak.strong_count() > 0 {
                    let set = |locked| {
                        if let Some(watch) = weak.upgrade() { watch.set(locked); }
                        let _ = answered.send(());
                        weak.strong_count() > 0
                    };
                    match follow(&set).await {
                        Ok(()) => return,
                        Err(error) => { tracing::warn!("the PC counts as locked until its lock screen answers: {error:#}"); set(true); }
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        });
        let _ = first.recv_timeout(Duration::from_secs(3));
        watch
    }

    pub(super) fn locked(&self) -> bool { self.locked.load(Ordering::Acquire) }

    /// Waits until a lock screen that has just come up takes keys: the first go nowhere.
    pub(super) fn settle(&self) {
        let since = *self.since.lock().unwrap();
        std::thread::sleep(Duration::from_secs(3).saturating_sub(since.elapsed()));
    }

    /// Calls `tell` with every change from now on, and at once with how it is.
    pub(super) fn on_change(&self, tell: impl Fn(bool) + Send + Sync + 'static) {
        tell(self.locked());
        let _ = self.changed.set(Box::new(tell));
        if let Some(tell) = self.changed.get() { tell(self.locked()); }
    }

    fn set(&self, locked: bool) {
        if self.locked.swap(locked, Ordering::AcqRel) != locked {
            *self.since.lock().unwrap() = Instant::now();
            tracing::info!(locked, "the PC's lock screen");
            if let Some(tell) = self.changed.get() { tell(locked); }
        }
    }
}

/// Tells `set` the lock's state until it says to stop.
async fn follow(set: &impl Fn(bool) -> bool) -> Result<()> {
    let bus = zbus::Connection::session().await?;
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(SERVICE)?.member("ActiveChanged")?.build();
    let mut changes = zbus::MessageStream::for_match_rule(rule, &bus, None).await?;
    loop {
        // Asked again now and then too: a Plasma that crashed sends no signal.
        let ask = bus.call_method(Some(SERVICE), "/ScreenSaver", Some(SERVICE), "GetActive", &());
        let locked = match tokio::time::timeout(Duration::from_secs(2), ask).await.context("no answer")? {
            Ok(reply) => reply.body().deserialize()?,
            Err(zbus::Error::MethodError(name, ..)) if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" => false,
            Err(error) => return Err(error.into()),
        };
        if !set(locked) { return Ok(()); }
        if let Ok(signal) = tokio::time::timeout(Duration::from_secs(5), changes.next()).await {
            let signal = signal.context("the desktop's bus went away")??;
            if !set(signal.body().deserialize()?) { return Ok(()); }
        }
    }
}

/// Files that say something about one login to the desktop: a later login doesn't take them for its
/// own, though the folder may outlive the first.
fn note_path(name: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("no XDG_RUNTIME_DIR")?).join("streetlight").join(name))
}

/// The KWin that runs this desktop: its process, and when it started.
fn login() -> Result<String> {
    let reply = bus(&["call", "org.freedesktop.DBus", "/", "org.freedesktop.DBus", "GetConnectionUnixProcessID", "s", "org.kde.KWin"])?;
    let pid = reply["data"][0].as_u64().context("KWin has no process")?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let started = stat.rsplit_once(") ").and_then(|(_, rest)| rest.split(' ').nth(19)).context("KWin has no start time")?;
    Ok(format!("{pid} {started}"))
}

fn is_noted(name: &str) -> bool {
    note_path(name).and_then(|path| Ok(std::fs::read_to_string(path)?)).is_ok_and(|note| login().is_ok_and(|login| login == note))
}

fn note(name: &str, on: bool) {
    let done = note_path(name).and_then(|path| {
        if !on { return match std::fs::remove_file(&path) { Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()), _ => Ok(()) }; }
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path.parent().unwrap())?;
        Ok(std::fs::write(path, login()?)?)
    });
    if let Err(error) = done { tracing::warn!("{name}: {error:#}"); }
}

const UNLOCKED_REMOTELY: &str = "unlocked-remotely";
const STARTED_LOCKED: &str = "started-locked";

/// Notes that a viewer unlocked the PC, for a host that dies before it can lock it again.
pub(super) fn note_unlocked_remotely(on: bool) { note(UNLOCKED_REMOTELY, on); }

/// Before the host listens: locks the PC if it signed in by itself and hasn't been locked since, or
/// if a viewer had unlocked it when the last host died. An error if it can't.
pub(super) fn lock_at_start(start_locked: bool, lock_again: bool) -> Result<()> {
    if (start_locked && !is_noted(STARTED_LOCKED)) || (lock_again && is_noted(UNLOCKED_REMOTELY)) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !locked() && let Err(error) = lock_session() {
            // Plasma may still be starting.
            ensure!(Instant::now() < deadline, "the PC has to be locked before devices may connect: {error:#}");
            std::thread::sleep(Duration::from_millis(500));
        }
        tracing::info!("the PC is locked; devices may connect");
    }
    note(UNLOCKED_REMOTELY, false);
    if start_locked { note(STARTED_LOCKED, true); }
    Ok(())
}

/// Has Plasma lock the desktop as it starts, or not.
pub(super) fn set_start_locked(on: bool) -> Result<()> {
    command(std::process::Command::new("kwriteconfig6")
        .args(["--file", "kscreenlockerrc", "--group", "Daemon", "--key", "LockOnStart", "--type", "bool", if on { "true" } else { "false" }]))
        .context("Plasma's setting could not be saved")?;
    // This login was opened with its password, or by someone who is changing the setting.
    if on { note(STARTED_LOCKED, true); }
    Ok(())
}

/// How this PC signs in, for the host's page
#[derive(serde::Serialize)]
pub struct SignIn {
    /// `lightdm`, `sddm`, `plasmalogin`, or whatever else shows the sign-in screen
    manager: String,
    automatic: bool,
}

impl SignIn {
    pub fn read() -> Self {
        let manager = std::fs::read_link("/etc/systemd/system/display-manager.service").ok()
            .and_then(|unit| Some(unit.file_stem()?.to_string_lossy().into_owned())).unwrap_or_default();
        Self { automatic: automatic(Path::new("/etc"), &manager), manager }
    }
}

fn automatic(etc: &Path, manager: &str) -> bool {
    let (main, folder, group, key) = match manager {
        "lightdm" => ("lightdm/lightdm.conf", "lightdm/lightdm.conf.d", "Seat", "autologin-user"),
        "sddm" => ("sddm.conf", "sddm.conf.d", "Autologin", "User"),
        "plasmalogin" => ("plasmalogin.conf", "plasmalogin.conf.d", "Autologin", "User"),
        _ => return false,
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(etc.join(folder)).into_iter().flatten().flatten().map(|entry| entry.path()).collect();
    files.sort();
    files.push(etc.join(main));
    files.iter().filter_map(|file| std::fs::read_to_string(file).ok()).filter_map(|text| setting(&text, group, key)).next_back()
        .is_some_and(|user| !user.is_empty())
}

/// The last value of `key` in the groups named `group`, or `group:` and more, of an ini file
fn setting(text: &str, group: &str, key: &str) -> Option<String> {
    let mut inside = false;
    let mut found = None;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            inside = name.split(':').next() == Some(group);
        } else if inside && let Some((name, value)) = line.split_once('=') && name.trim() == key {
            found = Some(value.trim().to_owned());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_sign_in_is_seen_in_each_managers_settings() {
        let etc = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = etc.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        assert!(!automatic(etc.path(), "lightdm"));
        write("lightdm/lightdm.conf", "[LightDM]\nautologin-user=no\n[Seat:*]\n#autologin-user=\nuser-session=plasma\n");
        assert!(!automatic(etc.path(), "lightdm"), "commented out, or in another group");
        write("lightdm/lightdm.conf", "[Seat:*]\nautologin-user = sam\n");
        assert!(automatic(etc.path(), "lightdm"));
        write("sddm.conf.d/kde_settings.conf", "[Autologin]\nRelogin=false\nSession=plasma\nUser=sam\n");
        assert!(automatic(etc.path(), "sddm") && !automatic(etc.path(), "plasmalogin"));
        write("sddm.conf", "[Autologin]\nUser=\n");
        assert!(!automatic(etc.path(), "sddm"), "the main file has the last word");
        write("plasmalogin.conf", "[Autologin]\nUser=sam\n");
        assert!(automatic(etc.path(), "plasmalogin") && !automatic(etc.path(), "gdm"));
    }
}
