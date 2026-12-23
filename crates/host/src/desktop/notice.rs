//! A note on the host's desktop while a viewer records the stream (DESK-15): a notification that
//! stays until it stops, through the freedesktop notification service that Plasma runs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ashpd::zbus::{self, zvariant::Value};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// The notifications shown, by viewer.
#[derive(Clone, Default)]
pub struct Notices(Arc<Mutex<HashMap<String, u32>>>);

impl Notices {
    /// Shows a note that goes by itself.
    pub fn say(&self, summary: String, body: &'static str) {
        tracing::info!("{summary}");
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(async move {
            let shown = async {
                let bus = zbus::Connection::session().await?;
                let hints = HashMap::from([("urgency", Value::from(1u8)), ("desktop-entry", Value::from("streetlight-host"))]);
                bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify",
                    &("Streetlight", 0u32, "system-lock-screen", summary.as_str(), body, Vec::<&str>::new(), hints, -1)).await
            };
            if let Err(error) = shown.await { tracing::warn!("could not show {summary:?}: {error}"); }
        });
    }

    /// Says that `viewer` started recording, or stopped. Returns at once; a desktop without the
    /// notification service only logs it.
    pub fn recording(&self, viewer: &str, on: bool) {
        tracing::info!(viewer, on, "recording");
        let (notices, viewer) = (self.0.clone(), viewer.to_owned());
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(async move {
            if let Err(error) = show(&notices, &viewer, on).await {
                tracing::warn!("could not show that {viewer} is recording: {error:#}");
            }
        });
    }
}

async fn show(notices: &Mutex<HashMap<String, u32>>, viewer: &str, on: bool) -> anyhow::Result<()> {
    let bus = zbus::Connection::session().await?;
    let shown = notices.lock().unwrap().remove(viewer);
    if let Some(id) = shown {
        bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "CloseNotification", &(id,)).await?;
    }
    let (summary, body, timeout, urgency) = if on {
        (format!("{viewer} is recording"), "A Streetlight viewer is saving this desktop's picture and sound.", 0, 2u8)
    } else {
        (format!("{viewer} stopped recording"), "", -1, 1u8)
    };
    let hints = HashMap::from([("urgency", Value::from(urgency)), ("desktop-entry", Value::from("streetlight-host"))]);
    let reply = bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify",
        &("Streetlight", 0u32, "media-record", summary.as_str(), body, Vec::<&str>::new(), hints, timeout)).await?;
    let id: u32 = reply.body().deserialize()?;
    if on { notices.lock().unwrap().insert(viewer.to_owned(), id); }
    Ok(())
}
