//! Which GPU captures and encodes (HOST-2). It should be the one the compositor draws with, as its
//! frames are in that GPU's memory. A laptop or a PC with integrated graphics has more than one.
use std::path::Path;

use serde::Serialize;
use streetlight_proto::control::Codec;
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{zwp_linux_dmabuf_feedback_v1 as feedback, zwp_linux_dmabuf_v1 as dmabuf};

use crate::encode::Encoder;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Gpu {
    /// Its render node, such as `/dev/dri/renderD128`
    pub node: String,
    /// As its driver calls it, or the node when it has none for video
    pub name: String,
    pub codecs: Vec<Codec>,
    /// The compositor draws with it
    pub compositor: bool,
    /// The firmware started the PC on it
    pub primary: bool,
    /// Monitors connected to it
    pub monitors: usize,
}

/// This PC's GPUs, the best for streaming first.
pub fn gpus() -> Vec<Gpu> {
    let compositor = compositor_device();
    let Ok(entries) = std::fs::read_dir("/dev/dri") else { return Vec::new() };
    let mut nodes: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.starts_with("renderD")).collect();
    nodes.sort();
    let found = nodes.into_iter().map(|name| {
        let node = format!("/dev/dri/{name}");
        let sys = format!("/sys/class/drm/{name}/device");
        let (title, codecs) = Encoder::describe(&node).unwrap_or_else(|error| {
            tracing::debug!("{node} has no video driver: {error:#}");
            Default::default()
        });
        Gpu { compositor: compositor.is_some_and(|device| same_gpu(device, Path::new(&sys))),
            primary: std::fs::read_to_string(format!("{sys}/boot_vga")).is_ok_and(|text| text.trim() == "1"),
            monitors: monitors(Path::new(&sys)), name: if title.is_empty() { node.clone() } else { title }, codecs, node }
    }).collect();
    rank(found)
}

fn rank(mut gpus: Vec<Gpu>) -> Vec<Gpu> {
    gpus.sort_by_key(|g| std::cmp::Reverse((!g.codecs.is_empty(), g.compositor, g.primary, g.monitors)));
    gpus
}

/// The render node for the `render_node` setting: the best GPU's when that is empty, or when it
/// names one this PC doesn't have now.
pub fn resolve(setting: &str) -> anyhow::Result<String> {
    if !setting.is_empty() {
        if Path::new(setting).exists() { return Ok(setting.to_owned()); }
        tracing::warn!("there is no GPU at {setting}, which the settings name; choosing another");
    }
    let best = gpus().into_iter().next();
    let Some(gpu) = best else { anyhow::bail!("no GPU here has a render node (/dev/dri/renderD*)") };
    tracing::info!("using {} at {}{}", gpu.name, gpu.node, if gpu.compositor { ", which draws the desktop" } else { "" });
    Ok(gpu.node)
}

/// As [`resolve`], choosing once for as long as the host runs. For portal mode, which reads the
/// setting for each stream.
pub fn node(setting: &str) -> anyhow::Result<String> {
    static CHOSEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if !setting.is_empty() && Path::new(setting).exists() { return Ok(setting.to_owned()); }
    if let Some(chosen) = CHOSEN.get() { return Ok(chosen.clone()); }
    let node = resolve(setting)?;
    Ok(CHOSEN.get_or_init(|| node).clone())
}

fn monitors(device: &Path) -> usize {
    let Ok(cards) = std::fs::read_dir(device.join("drm")) else { return 0 };
    cards.flatten().filter_map(|card| std::fs::read_dir(card.path()).ok()).flatten().flatten()
        .filter(|connector| std::fs::read_to_string(connector.path().join("status")).is_ok_and(|s| s.trim() == "connected")).count()
}

/// Whether `device`, a card or a render node, belongs to the GPU at `sys`.
fn same_gpu(device: libc::dev_t, sys: &Path) -> bool {
    let link = format!("/sys/dev/char/{}:{}/device", libc::major(device), libc::minor(device));
    matches!((std::fs::canonicalize(link), std::fs::canonicalize(sys)), (Ok(a), Ok(b)) if a == b)
}

/// The device the Wayland compositor draws with.
fn compositor_device() -> Option<libc::dev_t> {
    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<Seen>(&conn).ok()?;
    let handle = queue.handle();
    // Version 4 is the first that says.
    let manager: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&handle, 4..=4, ()).ok()?;
    let feedback = manager.get_default_feedback(&handle, ());
    let mut seen = Seen(None);
    queue.roundtrip(&mut seen).ok()?;
    feedback.destroy();
    manager.destroy();
    seen.0
}

struct Seen(Option<libc::dev_t>);

impl Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, ()> for Seen {
    fn event(seen: &mut Self, _: &feedback::ZwpLinuxDmabufFeedbackV1, event: feedback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let feedback::Event::MainDevice { device } = event {
            seen.0 = device.try_into().ok().map(libc::dev_t::from_ne_bytes);
        }
    }
}
impl Dispatch<dmabuf::ZwpLinuxDmabufV1, ()> for Seen {
    fn event(_: &mut Self, _: &dmabuf::ZwpLinuxDmabufV1, _: dmabuf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Seen {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compositors_gpu_wins_unless_it_cant_encode() {
        let gpu = |node: &str, encodes: bool, compositor, primary, monitors| Gpu { node: node.into(), name: node.into(),
            codecs: if encodes { vec![Codec::H264] } else { vec![] }, compositor, primary, monitors };
        let first = |gpus: Vec<Gpu>| rank(gpus).remove(0).node;
        // A laptop: the integrated GPU draws the desktop though the other comes first.
        assert_eq!(first(vec![gpu("discrete", true, false, false, 1), gpu("integrated", true, true, true, 1)]), "integrated");
        assert_eq!(first(vec![gpu("draws", false, true, true, 2), gpu("encodes", true, false, false, 0)]), "encodes");
        // Without a word from the compositor
        assert_eq!(first(vec![gpu("a", true, false, false, 0), gpu("b", true, false, true, 0)]), "b");
        assert_eq!(first(vec![gpu("a", true, false, false, 0), gpu("b", true, false, false, 2)]), "b");
        assert_eq!(first(vec![gpu("a", true, false, false, 1), gpu("b", true, false, false, 1)]), "a");
    }
}
