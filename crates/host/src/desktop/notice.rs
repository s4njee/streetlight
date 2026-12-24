//! A note on the host's desktop while a viewer records the stream (DESK-15), and while its microphone
//! is on (GAME-10): a notification that stays until it stops, through the freedesktop notification service that Plasma runs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ashpd::zbus::{self, zvariant::Value};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// The notifications shown, by what they are about and the viewer.
#[derive(Clone, Default)]
pub struct Notices(Arc<Mutex<HashMap<(&'static str, String), u32>>>);

/// What a viewer does for a while, for as long as its notification stays
struct Doing {
    icon: &'static str,
    on: &'static str,
    about: &'static str,
    off: &'static str,
}

const RECORDING: Doing = Doing { icon: "media-record", on: "is recording", off: "stopped recording",
    about: "A Streetlight viewer is saving this desktop's picture and sound." };
const MICROPHONE: Doing = Doing { icon: "audio-input-microphone", on: "has its microphone on", off: "turned its microphone off",
    about: "This PC's default microphone is the viewer's, through Streetlight." };

impl Notices {
    /// Shows a note that goes by itself.
    pub fn say(&self, summary: String, body: &'static str) { self.say_with("system-lock-screen", summary, body); }

    pub fn say_with(&self, icon: &'static str, summary: String, body: &'static str) {
        tracing::info!("{summary}");
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(async move {
            let shown = async {
                let bus = zbus::Connection::session().await?;
                let hints = HashMap::from([("urgency", Value::from(1u8)), ("desktop-entry", Value::from("streetlight-host"))]);
                bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify",
                    &("Streetlight", 0u32, icon, summary.as_str(), body, Vec::<&str>::new(), hints, -1)).await
            };
            if let Err(error) = shown.await { tracing::warn!("could not show {summary:?}: {error}"); }
        });
    }

    /// Says that `viewer` started recording, or stopped. Returns at once; a desktop without the
    /// notification service only logs it.
    pub fn recording(&self, viewer: &str, on: bool) { self.doing(&RECORDING, viewer, on); }

    /// The same for its microphone.
    pub fn microphone(&self, viewer: &str, on: bool) { self.doing(&MICROPHONE, viewer, on); }

    fn doing(&self, what: &'static Doing, viewer: &str, on: bool) {
        tracing::info!("{viewer} {}", if on { what.on } else { what.off });
        let (notices, viewer) = (self.0.clone(), viewer.to_owned());
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(async move {
            if let Err(error) = show(&notices, what, &viewer, on).await {
                tracing::warn!("could not show that {viewer} {}: {error:#}", if on { what.on } else { what.off });
            }
        });
    }
}

async fn show(notices: &Mutex<HashMap<(&'static str, String), u32>>, what: &'static Doing, viewer: &str, on: bool) -> anyhow::Result<()> {
    let bus = zbus::Connection::session().await?;
    let shown = notices.lock().unwrap().remove(&(what.on, viewer.to_owned()));
    if let Some(id) = shown {
        bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "CloseNotification", &(id,)).await?;
    }
    let (summary, body, timeout, urgency) = if on {
        (format!("{viewer} {}", what.on), what.about, 0, 2u8)
    } else {
        (format!("{viewer} {}", what.off), "", -1, 1u8)
    };
    let hints = HashMap::from([("urgency", Value::from(urgency)), ("desktop-entry", Value::from("streetlight-host"))]);
    let reply = bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify",
        &("Streetlight", 0u32, what.icon, summary.as_str(), body, Vec::<&str>::new(), hints, timeout)).await?;
    let id: u32 = reply.body().deserialize()?;
    if on { notices.lock().unwrap().insert((what.on, viewer.to_owned()), id); }
    Ok(())
}
