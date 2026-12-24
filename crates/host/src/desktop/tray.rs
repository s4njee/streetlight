//! The host in the system tray (UX-2): who is connected, pause and disconnect, and a notification
//! that takes a new device's PIN, so approving one needs neither the page nor a terminal.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ashpd::zbus::{self, zvariant::Value};
use futures_util::StreamExt;
use ksni::{MenuItem, TrayMethods, menu::StandardItem};
use streetlight_host_core::desktop::Approval;

use super::Host;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// What the tray shows
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Shown {
    sharing: bool,
    client: Option<String>,
    watchers: usize,
    pending: Option<String>,
}

impl Shown {
    fn summary(&self) -> String {
        match (&self.pending, &self.client) {
            (Some(name), _) => format!("{name} wants to pair"),
            (_, Some(name)) if self.watchers > 0 => format!("{name} is connected, and {} watching", self.watchers),
            (_, Some(name)) => format!("{name} is connected"),
            _ if !self.sharing => "Sharing is paused".into(),
            _ => "Nobody is connected".into(),
        }
    }
}

struct Tray { host: Arc<Host>, page: String, shown: Shown }

impl ksni::Tray for Tray {
    fn id(&self) -> String { "streetlight-host".into() }
    fn title(&self) -> String { "Streetlight".into() }
    fn icon_name(&self) -> String {
        match () {
            _ if !self.shown.sharing => "media-playback-pause",
            _ if self.shown.client.is_some() => "video-display",
            _ => "preferences-desktop-display",
        }.into()
    }
    /// KDE keeps a passive one out of the way until something happens.
    fn status(&self) -> ksni::Status {
        if self.shown.pending.is_some() { ksni::Status::NeedsAttention }
        else if self.shown.client.is_some() || !self.shown.sharing { ksni::Status::Active }
        else { ksni::Status::Passive }
    }
    fn attention_icon_name(&self) -> String { "dialog-password".into() }
    fn tool_tip(&self) -> ksni::ToolTip { ksni::ToolTip { title: "Streetlight".into(), description: self.shown.summary(), ..Default::default() } }
    fn activate(&mut self, _x: i32, _y: i32) { open(&self.page); }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, act: fn(&mut Self)| MenuItem::Standard(StandardItem { label: label.into(), activate: Box::new(act), ..Default::default() });
        let mut menu = vec![
            MenuItem::Standard(StandardItem { label: self.shown.summary().replace('_', "__"), enabled: false, ..Default::default() }),
            MenuItem::Separator,
            item(if self.shown.sharing { "Pause sharing" } else { "Resume sharing" }, |tray| {
                let (host, on) = (tray.host.clone(), !tray.shown.sharing);
                // Ending a stream waits for its threads.
                tokio::task::spawn_blocking(move || host.service.set_sharing(on));
            }),
        ];
        if self.shown.client.is_some() { menu.push(item("Disconnect", |tray| tray.host.service.disconnect_viewer())); }
        menu.push(item("Devices and settings…", |tray| open(&tray.page)));
        menu
    }
}

fn open(page: &str) {
    match std::process::Command::new("xdg-open").arg(page).stdin(std::process::Stdio::null()).spawn() {
        Ok(mut child) => { std::thread::spawn(move || child.wait()); }
        Err(error) => tracing::warn!("could not open the host's page: {error}"),
    }
}

/// Runs for as long as the host does. A desktop without a tray or notifications goes without.
pub async fn run(host: Arc<Host>, page: String) {
    let mut changes = host.service.changes();
    let tray = Tray { host: host.clone(), page: page.clone(), shown: look(&host).0 };
    // Plasma may start its tray after the host.
    let tray = match tray.assume_sni_available(true).spawn().await {
        Ok(handle) => Some(handle),
        Err(error) => { tracing::info!("no tray icon: {error}"); None }
    };
    let (mut shown, mut asking) = (Shown::default(), None::<(u64, tokio::task::JoinHandle<()>)>);
    loop {
        let (now, owner) = look(&host);
        if asking.as_ref().map(|(owner, _)| *owner) != owner {
            if let Some((_, task)) = asking.take() { task.abort(); }
            if let (Some(owner), Some(name)) = (owner, now.pending.clone()) {
                let (host, page) = (host.clone(), page.clone());
                asking = Some((owner, tokio::spawn(async move {
                    if let Err(error) = ask(host, owner, &name, &page).await { tracing::warn!("could not ask about a new device in a notification: {error:#}"); }
                })));
            }
        }
        if now != shown {
            if let Some(tray) = &tray { tray.update(|t| t.shown = now.clone()).await; }
            shown = now;
        }
        // Not every stream event is announced.
        match tokio::time::timeout(Duration::from_secs(2), changes.changed()).await {
            Ok(Err(_)) => return,
            _ => { changes.borrow_and_update(); }
        }
    }
}

fn look(host: &Host) -> (Shown, Option<u64>) {
    let status = host.service.status();
    let shown = Shown { sharing: status.sharing, client: status.client, watchers: status.watchers.len(), pending: status.pending.as_ref().map(|p| p.client_name.clone()) };
    (shown, status.pending.map(|p| p.owner))
}

/// Closes the notification when the request is over, however it ends.
struct Close(zbus::Connection, u32);
impl Drop for Close {
    fn drop(&mut self) {
        let (bus, id) = (self.0.clone(), self.1);
        tokio::spawn(async move { let _ = bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "CloseNotification", &(id,)).await; });
    }
}

/// Asks for the PIN of the device named `name`. Where notifications take no text, it offers the page.
/// A device approved here sees and hears this PC; control needs the page.
async fn ask(host: Arc<Host>, owner: u64, name: &str, page: &str) -> anyhow::Result<()> {
    let bus = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(&bus, SERVICE, PATH, SERVICE).await?;
    let can: Vec<String> = proxy.call("GetCapabilities", &()).await?;
    let replies = can.iter().any(|c| c == "inline-reply");
    let mut answers = proxy.receive_all_signals().await?;
    let mut hints = HashMap::from([("urgency", Value::from(2u8)), ("desktop-entry", Value::from("streetlight-host"))]);
    let mut actions = vec!["default", "Open", "open", "More choices…", "deny", "Deny"];
    let body = if replies {
        actions.splice(0..0, ["inline-reply", "Enter PIN"]);
        hints.insert("x-kde-reply-placeholder-text", Value::from("PIN on the device"));
        hints.insert("x-kde-reply-submit-button-text", Value::from("Pair"));
        "Enter the PIN it shows to let it see and hear this PC. To let it use the keyboard and mouse too, open More choices."
    } else { "Open Streetlight's page to enter the PIN it shows." };
    // The name is the device's own choice; the summary is never read as markup.
    let id: u32 = proxy.call("Notify", &("Streetlight", 0u32, "dialog-password", format!("{} wants to pair", plain(name)), body, actions, hints, 0i32)).await?;
    let _close = Close(bus.clone(), id);
    while let Some(message) = answers.next().await {
        let member = message.header().member().map(|m| m.to_string()).unwrap_or_default();
        let Ok((about, text)) = message.body().deserialize::<(u32, String)>() else { continue };
        if about != id { continue; }
        match (member.as_str(), text.as_str()) {
            ("NotificationReplied", pin) => {
                let Some(pin) = pin_in(pin) else { open(page); return Ok(()) };
                host.service.approve(owner, Approval { pin, remember: true, ..Default::default() });
                return Ok(());
            }
            ("ActionInvoked", "deny") => { host.service.respond(owner, None, false, false); return Ok(()) }
            ("ActionInvoked", "default" | "open") => { open(page); return Ok(()) }
            _ => {}
        }
    }
    Ok(())
}

fn plain(name: &str) -> String { name.chars().filter(|c| !c.is_control()).take(60).collect() }

/// The PIN in what was typed, with any spaces.
fn pin_in(text: &str) -> Option<String> {
    let pin: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    (pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())).then_some(pin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_says_what_matters_most() {
        let mut shown = Shown { sharing: true, ..Default::default() };
        assert_eq!(shown.summary(), "Nobody is connected");
        shown.client = Some("iPad".into());
        assert_eq!(shown.summary(), "iPad is connected");
        shown.watchers = 2;
        assert_eq!(shown.summary(), "iPad is connected, and 2 watching");
        shown.pending = Some("Pixel".into());
        assert_eq!(shown.summary(), "Pixel wants to pair");
        assert_eq!(Shown::default().summary(), "Sharing is paused");
    }

    #[test]
    fn only_a_pin_is_a_pin() {
        assert_eq!(pin_in(" 48 21 ").as_deref(), Some("4821"));
        assert!(["", "482", "48211", "abcd", "٤٨٢١"].iter().all(|text| pin_in(text).is_none()));
    }
}
