//! Puts several types of one copy on the Wayland clipboard at once, as an app does when you copy
//! formatted text: HTML for editors and plain text for everything else. `wl-copy` offers one type
//! per copy. A thread of the host's serves the copy until another app takes the clipboard.

use std::{io::Write, os::fd::OwnedFd, sync::Arc, thread};

use wayland_client::{
    Connection, Dispatch, QueueHandle, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_seat::WlSeat},
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1,
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

/// The bytes a copy gives for each of its MIME types.
pub(crate) type Copy = Vec<(&'static str, Arc<[u8]>)>;

/// Whether the compositor lets a client without focus set the clipboard this way.
pub(crate) fn available() -> bool {
    let Ok(conn) = Connection::connect_to_env() else { return false };
    let Ok((globals, _)) = registry_queue_init::<Serving>(&conn) else { return false };
    globals.contents().with_list(|list| {
        list.iter().any(|g| g.interface == "ext_data_control_manager_v1")
            && list.iter().any(|g| g.interface == "wl_seat")
    })
}

/// Makes `copy` the clipboard's selection, served from a thread until another copy replaces it.
pub(crate) fn offer(copy: Copy) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Serving>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let manager: ExtDataControlManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
    let device = manager.get_data_device(&seat, &qh, ());
    let source = manager.create_data_source(&qh, ());
    for (mime, _) in &copy {
        source.offer((*mime).to_owned());
    }
    device.set_selection(Some(&source));
    let mut serving = Serving { copy, cancelled: false, offers: Vec::new() };
    queue.roundtrip(&mut serving).map_err(|e| e.to_string())?;
    if serving.cancelled {
        return Err("the compositor did not take the copy".into());
    }
    thread::Builder::new()
        .name("sl-clipboard".into())
        .spawn(move || {
            while !serving.cancelled && queue.blocking_dispatch(&mut serving).is_ok() {}
            source.destroy();
            device.destroy();
            for offer in serving.offers.drain(..) {
                offer.destroy();
            }
            let _ = conn.flush();
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

struct Serving {
    copy: Copy,
    cancelled: bool,
    /// What other apps offer: unused, destroyed as each selection replaces the last.
    offers: Vec<ExtDataControlOfferV1>,
}

impl Dispatch<ExtDataControlSourceV1, ()> for Serving {
    fn event(state: &mut Self, _: &ExtDataControlSourceV1, event: ext_data_control_source_v1::Event,
             _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                if let Some((_, bytes)) = state.copy.iter().find(|(mime, _)| *mime == mime_type) {
                    send(fd, bytes.clone());
                }
            }
            ext_data_control_source_v1::Event::Cancelled => state.cancelled = true,
            _ => {}
        }
    }
}

/// On a thread of its own, so an app that never reads can't hold up the others.
fn send(fd: OwnedFd, bytes: Arc<[u8]>) {
    let _ = thread::Builder::new().name("sl-clipboard-send".into()).spawn(move || {
        let _ = std::fs::File::from(fd).write_all(&bytes);
    });
}

impl Dispatch<ExtDataControlDeviceV1, ()> for Serving {
    fn event(state: &mut Self, _: &ExtDataControlDeviceV1, event: ext_data_control_device_v1::Event,
             _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => state.offers.push(id),
            ext_data_control_device_v1::Event::Selection { .. } | ext_data_control_device_v1::Event::PrimarySelection { .. } => {
                // Keep only the newest: the selection and the primary selection.
                let keep = state.offers.len().saturating_sub(2);
                for offer in state.offers.drain(..keep) {
                    offer.destroy();
                }
            }
            ext_data_control_device_v1::Event::Finished => state.cancelled = true,
            _ => {}
        }
    }

    event_created_child!(Serving, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for Serving {
    fn event(_: &mut Self, _: &ExtDataControlOfferV1, _: <ExtDataControlOfferV1 as wayland_client::Proxy>::Event,
             _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtDataControlManagerV1, ()> for Serving {
    fn event(_: &mut Self, _: &ExtDataControlManagerV1, _: <ExtDataControlManagerV1 as wayland_client::Proxy>::Event,
             _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSeat, ()> for Serving {
    fn event(_: &mut Self, _: &WlSeat, _: <WlSeat as wayland_client::Proxy>::Event,
             _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Serving {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents,
             _: &Connection, _: &QueueHandle<Self>) {}
}
