//! Keeps the PC awake while it streams (DESK-10): no sleep, no screen lock and no screens turned off
//! for want of someone at its own keyboard. Plasma drops each hold by itself when the connection that
//! asked for it goes, so a host that dies leaves none behind.

use anyhow::{Context, Result};
use ashpd::zbus;
use tokio::sync::oneshot;

const REASON: &str = "A Streetlight viewer is using this PC";

/// Who holds back what: the screen and its lock, and sleep.
const HOLDS: [(&str, &str, &str); 2] = [
    ("org.freedesktop.ScreenSaver", "/ScreenSaver", "org.freedesktop.ScreenSaver"),
    ("org.freedesktop.PowerManagement.Inhibit", "/org/freedesktop/PowerManagement/Inhibit", "org.freedesktop.PowerManagement.Inhibit"),
];

/// The PC stays awake until this is dropped.
pub(super) struct Awake {
    done: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Awake {
    /// Asks at once and in the background: a stream doesn't wait for it, or fail without it.
    pub(super) fn hold() -> Self {
        let (done, ended) = oneshot::channel();
        let thread = std::thread::Builder::new().name("sl-awake".into()).spawn(move || {
            if let Err(error) = hold(ended) {
                tracing::warn!("the PC may go to sleep during the stream: {error:#}");
            }
        });
        Self { done: Some(done), thread: thread.ok() }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.done.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn hold(mut ended: oneshot::Receiver<()>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let work = async {
            let bus = zbus::Connection::session().await?;
            for (service, path, interface) in HOLDS {
                match bus.call_method(Some(service), path, Some(interface), "Inhibit", &("Streetlight", REASON)).await {
                    Ok(_) => tracing::debug!(service, "holding the PC awake"),
                    Err(error) => tracing::warn!(service, "the PC may go to sleep during the stream: {error}"),
                }
            }
            anyhow::Ok(bus)
        };
        let bus = tokio::select! {
            bus = tokio::time::timeout(std::time::Duration::from_secs(5), work) => bus.context("the desktop did not answer")??,
            _ = &mut ended => return Ok(()),
        };
        let _ = ended.await;
        // Closing the connection lets go of both.
        let _ = bus.close().await;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn inhibitions() -> String {
        let out = std::process::Command::new("busctl")
            .args(["--user", "--json=short", "call", "org.kde.Solid.PowerManagement", "/org/kde/Solid/PowerManagement/PolicyAgent",
                "org.kde.Solid.PowerManagement.PolicyAgent", "ListInhibitions"])
            .output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn becomes(held: bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if inhibitions().contains(REASON) == held { return true; }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// On a real Plasma desktop that isn't streaming; it holds the PC awake for a moment.
    #[test]
    #[ignore = "needs a Plasma session"]
    fn plasma_lists_the_hold_while_it_lasts() {
        assert!(!inhibitions().contains(REASON), "something streams already");
        let awake = Awake::hold();
        assert!(becomes(true), "{}", inhibitions());
        println!("{}", inhibitions());
        drop(awake);
        assert!(becomes(false), "{}", inhibitions());
    }

    #[test]
    fn letting_go_does_not_wait_for_a_desktop_that_never_answers() {
        let (done, ended) = oneshot::channel::<()>();
        drop(done);
        let started = Instant::now();
        let _ = hold(ended);
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
