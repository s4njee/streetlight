use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window_management::{
    Event, OrgKdePlasmaWindowManagement,
};

#[derive(Clone)]
pub(super) struct Window {
    pub uuid: String,
    pub title: String,
    pub size: (u32, u32),
}

impl Window {
    pub(super) fn select(query: &str) -> Result<Self> {
        let connection = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<Windows>(&connection)?;
        let _window_manager: OrgKdePlasmaWindowManagement = globals
            .bind(&queue.handle(), 13..=13, ())
            .context("KWin did not offer window IDs")?;
        let mut list = Windows::default();
        queue.roundtrip(&mut list)?;
        let windows: Vec<_> = list
            .0
            .iter()
            .map(|uuid| Self::read(uuid))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        select(
            windows.iter().map(|window| {
                (
                    window.uuid.trim_matches(['{', '}']),
                    window.title.as_str(),
                    window.clone(),
                )
            }),
            query.trim().trim_matches(['{', '}']),
        )
    }

    pub(super) fn read(uuid: &str) -> Result<Option<Self>> {
        let data = super::curtain::command(Command::new("busctl").args([
            "--user",
            "--timeout=2s",
            "--json=short",
            "call",
            "org.kde.KWin",
            "/KWin",
            "org.kde.KWin",
            "getWindowInfo",
            "s",
            uuid,
        ]))?;
        let value: Value = serde_json::from_slice(&data)?;
        let properties = &value["data"][0];
        let prop = |name: &str| &properties[name]["data"];
        // KWindowSystem's NET::Normal and NET::Dialog. Plasma shell surfaces
        // and unknown, popup, notification and OSD-type windows are excluded.
        if !matches!(prop("type").as_i64(), Some(0 | 5))
            || prop("minimized").as_bool() == Some(true)
            || prop("excludeFromCapture").as_bool() == Some(true)
            || ["desktopFile", "resourceClass", "resourceName"]
                .iter()
                .any(|field| {
                    prop(field).as_str().is_some_and(|name| {
                        matches!(
                            name.to_ascii_lowercase().as_str(),
                            "plasmashell"
                                | "org.kde.plasmashell"
                                | "kwin"
                                | "org.kde.kwin"
                                | "krunner"
                                | "org.kde.krunner"
                                | "kscreenlocker_greet"
                                | "ksmserver"
                                | "xwayland"
                        )
                    })
                })
        {
            return Ok(None);
        }
        let size = |name: &str| {
            prop(name)
                .as_f64()
                .filter(|v| (32.0..=16_384.0).contains(v))
                .map(|v| v.round() as u32)
        };
        let (Some(width), Some(height)) = (size("width"), size("height")) else {
            return Ok(None);
        };
        Ok(Some(Self {
            uuid: prop("uuid").as_str().unwrap_or(uuid).into(),
            title: prop("caption").as_str().unwrap_or(uuid).into(),
            size: (width & !1, height & !1),
        }))
    }
}

#[derive(Default)]
struct Windows(Vec<String>);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Windows {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<OrgKdePlasmaWindowManagement, ()> for Windows {
    fn event(
        state: &mut Self,
        _: &OrgKdePlasmaWindowManagement,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Event::WindowWithUuid { uuid, .. } = event {
            state.0.push(uuid);
        }
    }
}

/// Prefer an exact identifier or title to a unique partial title.
pub(crate) fn select<'a, T>(
    windows: impl IntoIterator<Item = (&'a str, &'a str, T)>,
    requested: &str,
) -> Result<T> {
    let query = requested.trim().to_lowercase();
    ensure!(!query.is_empty(), "enter a window title or ID");
    let mut matched = Vec::new();
    for (id, title, window) in windows {
        if id.eq_ignore_ascii_case(&query) {
            return Ok(window);
        }
        let title = title.to_lowercase();
        if title.contains(&query) {
            matched.push((title == query, window));
        }
    }
    if matched.iter().any(|(exact, _)| *exact) {
        matched.retain(|(exact, _)| *exact);
    }
    match matched.len() {
        1 => Ok(matched.pop().unwrap().1),
        0 => bail!("no shareable application window matches {requested:?}"),
        _ => bail!("more than one application window matches {requested:?}; use its ID"),
    }
}

#[cfg(test)]
mod tests {
    use super::select;

    #[test]
    fn exact_ids_and_titles_win_and_ambiguous_titles_are_rejected() {
        let windows = [
            ("1", "Editor", 10),
            ("2", "Editor Notes", 20),
            ("3", "Terminal", 30),
        ];
        assert_eq!(select(windows, "2").unwrap(), 20);
        assert_eq!(select(windows, "editor").unwrap(), 10);
        assert_eq!(select(windows, "Notes").unwrap(), 20);
        assert!(select(windows, "edit").is_err());
        assert!(select(windows, " ").is_err());
    }
}
