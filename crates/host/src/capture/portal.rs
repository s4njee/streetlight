//! Opt-in Wayland portal backend. A local ScreenCast/RemoteDesktop grant owns the
//! PipeWire FD; the application never connects to a global capture node here.
use std::{os::fd::OwnedFd, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};

use anyhow::{Context, Result, ensure};
use ashpd::{
    desktop::{
        Session, PersistMode,
        remote_desktop::{DeviceType, KeyState, NotifyPointerAxisOptions, RemoteDesktop, SelectDevicesOptions},
        screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType, Stream},
    },
    zbus,
};
use futures_util::StreamExt;
use streetlight_proto::control::{InputEvent, MouseButton};
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy)]
pub struct Support {
    pub keyboard_mouse: bool,
}

impl Support {
    pub async fn probe() -> Result<Self> {
        let cast = Screencast::new().await.context("no XDG ScreenCast portal for this desktop")?;
        ensure!(cast.available_source_types().await?.contains(SourceType::Monitor),
            "the XDG ScreenCast backend does not offer monitor capture");
        let keyboard_mouse = match RemoteDesktop::new().await {
            Ok(remote) => remote.available_device_types().await.is_ok_and(|types|
                types.contains(DeviceType::Keyboard | DeviceType::Pointer)),
            Err(_) => false,
        };
        Ok(Self { keyboard_mouse })
    }
}

pub struct Capture {
    pub fd: OwnedFd,
    pub node: u32,
    pub size: Option<(i32, i32)>,
    pub lease: Lease,
}

pub struct Lease {
    pub input: Option<Arc<RemoteInput>>,
    pub revoked: watch::Receiver<bool>,
    _close: oneshot::Sender<()>,
    pub stopping: Arc<AtomicBool>,
}

impl Drop for Lease {
    fn drop(&mut self) { self.stopping.store(true, Ordering::Release); }
}

pub struct RemoteInput {
    proxy: RemoteDesktop,
    session: Arc<Session<RemoteDesktop>>,
    node: u32,
    size: (i32, i32),
}

impl RemoteInput {
    pub async fn send(&self, event: InputEvent) -> Result<()> {
        let down = |pressed| if pressed { KeyState::Pressed } else { KeyState::Released };
        let s = &self.session;
        match event {
            InputEvent::Key { code, down: pressed } =>
                self.proxy.notify_keyboard_keycode(s, i32::from(code), down(pressed), Default::default()).await?,
            InputEvent::MouseAbs { x, y } =>
                self.proxy.notify_pointer_motion_absolute(s, self.node,
                    f64::from(x) * f64::from(self.size.0 - 1) / 65535.0,
                    f64::from(y) * f64::from(self.size.1 - 1) / 65535.0, Default::default()).await?,
            InputEvent::MouseMove { dx, dy } =>
                self.proxy.notify_pointer_motion(s, f64::from(dx), f64::from(dy), Default::default()).await?,
            InputEvent::MouseButton { button, down: pressed } => {
                let code = match button { MouseButton::Left => 272, MouseButton::Right => 273,
                    MouseButton::Middle => 274, MouseButton::Back => 275, MouseButton::Forward => 276 };
                self.proxy.notify_pointer_button(s, code, down(pressed), Default::default()).await?;
            }
            InputEvent::Scroll { dx, dy } => {
                // The portal uses positive values for scrolling down/right.
                self.proxy.notify_pointer_axis(s, f64::from(dx) / 12.0, -f64::from(dy) / 12.0,
                    NotifyPointerAxisOptions::default()).await?;
                self.proxy.notify_pointer_axis(s, 0.0, 0.0,
                    NotifyPointerAxisOptions::default().set_finish(true)).await?;
            }
            _ => {}
        }
        Ok(())
    }
}

async fn watch_portal<T: ashpd::desktop::SessionPortal + 'static>(
    session: Arc<Session<T>>, revoked: watch::Sender<bool>, close: oneshot::Receiver<()>,
) {
    match session.receive_closed().await {
        Ok(mut signal) => {
            tokio::select! {
                _ = close => { let _ = session.close().await; }
                _ = signal.next() => { let _ = revoked.send(true); }
            }
        }
        Err(e) => {
            tracing::warn!("could not watch portal session: {e}");
            let _ = revoked.send(true);
            let _ = session.close().await;
        }
    }
}

fn monitor(streams: &[Stream]) -> Result<(u32, Option<(i32, i32)>)> {
    ensure!(streams.len() == 1, "approve exactly one monitor in the desktop portal");
    let stream = &streams[0];
    ensure!(stream.source_type().is_none_or(|s| s == SourceType::Monitor), "the portal did not grant a monitor");
    Ok((stream.pipe_wire_node_id(), stream.size().filter(|&(w, h)| w > 0 && h > 0)))
}

pub async fn open(control: bool, cursor: bool) -> Result<Capture> {
    tokio::time::timeout(Duration::from_secs(30), open_session(control, cursor)).await
        .context("desktop portal approval timed out")?
}

async fn open_session(control: bool, cursor: bool) -> Result<Capture> {
    // Our own D-Bus connection closes the portal session if startup fails or
    // approval times out. No persistent portal permission or token is requested.
    let bus = zbus::Connection::session().await?;
    let cast = Screencast::with_connection(bus.clone()).await?;
    let modes = cast.available_cursor_modes().await?;
    let mode = if cursor && modes.contains(CursorMode::Embedded) { CursorMode::Embedded } else { CursorMode::Hidden };
    let options = SelectSourcesOptions::default().set_sources(SourceType::Monitor | SourceType::Monitor)
        .set_multiple(false).set_cursor_mode(mode).set_persist_mode(PersistMode::DoNot);
    let (notify, revoked) = watch::channel(false);
    let (cancel, cancelled) = oneshot::channel();
    if control {
        let remote = RemoteDesktop::with_connection(bus).await?;
        let session = Arc::new(remote.create_session(Default::default()).await?);
        let wanted = DeviceType::Keyboard | DeviceType::Pointer;
        remote.select_devices(&session, SelectDevicesOptions::default().set_devices(wanted)).await?.response()?;
        cast.select_sources(&session, options).await?.response()?;
        let grant = remote.start(&session, None, Default::default()).await?.response().context("local remote-desktop approval denied")?;
        let (node, size) = monitor(grant.streams())?;
        let input = size.filter(|_| grant.devices().contains(wanted)).map(|size|
            Arc::new(RemoteInput { proxy: remote, session: session.clone(), node, size }));
        let fd = cast.open_pipe_wire_remote(&session, Default::default()).await?;
        tokio::spawn(watch_portal(session, notify, cancelled));
        Ok(Capture { fd, node, size, lease: Lease { input, revoked, _close: cancel, stopping: Arc::new(AtomicBool::new(false)) } })
    } else {
        let session = Arc::new(cast.create_session(Default::default()).await?);
        cast.select_sources(&session, options).await?.response()?;
        let grant = cast.start(&session, None, Default::default()).await?.response().context("local screen-cast approval denied")?;
        let (node, size) = monitor(grant.streams())?;
        let fd = cast.open_pipe_wire_remote(&session, Default::default()).await?;
        tokio::spawn(watch_portal(session, notify, cancelled));
        Ok(Capture { fd, node, size, lease: Lease { input: None, revoked, _close: cancel, stopping: Arc::new(AtomicBool::new(false)) } })
    }
}
