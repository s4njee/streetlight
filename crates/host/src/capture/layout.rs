//! Desktop output layout (logical coordinates) via xdg-output.
//!
//! KWin maps absolute-pointer devices across the bounding box of *all* outputs, so a
//! client's position on the streamed display must be rescaled into that box.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use streetlight_proto::control::{DisplayInfo, DisplayList, DisplayTarget};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Maps 0..=65535 coordinates on the streamed output to 0..=65535 over the whole desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbsMap {
    pub output: Rect,
    pub desktop: Rect,
}

impl AbsMap {
    pub fn contains(&self, rect: Rect, x: u16, y: u16) -> bool {
        let px = i64::from(self.output.x) + i64::from(x) * i64::from(self.output.w - 1) / 65535;
        let py = i64::from(self.output.y) + i64::from(y) * i64::from(self.output.h - 1) / 65535;
        px >= i64::from(rect.x) && px < i64::from(rect.x) + i64::from(rect.w)
            && py >= i64::from(rect.y) && py < i64::from(rect.y) + i64::from(rect.h)
    }

    pub fn map(&self, x: u16, y: u16) -> (u16, u16) {
        let px = self.output.x as f64 + x as f64 / 65535.0 * (self.output.w - 1).max(0) as f64;
        let py = self.output.y as f64 + y as f64 / 65535.0 * (self.output.h - 1).max(0) as f64;
        let nx = (px - self.desktop.x as f64) / (self.desktop.w - 1).max(1) as f64;
        let ny = (py - self.desktop.y as f64) / (self.desktop.h - 1).max(1) as f64;
        ((nx.clamp(0.0, 1.0) * 65535.0).round() as u16, (ny.clamp(0.0, 1.0) * 65535.0).round() as u16)
    }
}

#[derive(Default)]
struct Out {
    name: Option<String>,
    pos: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
    pixels: Option<(i32, i32)>,
    rotation: u16,
    description: Option<String>,
}

#[derive(Default)]
struct State {
    outs: Vec<(wl_output::WlOutput, Out)>,
}

/// Query the layout; returns None if `output_name` doesn't exist (yet).
pub fn query(output_name: &str) -> Result<Option<AbsMap>> {
    let rects = outputs()?;
    let Some(output) = rects.iter().find(|(n, _)| n.as_deref() == Some(output_name)).map(|(_, r)| *r) else {
        return Ok(None);
    };
    Ok(Some(map_for(output, &rects)))
}

/// Select one existing, named output and use the same output for capture and input.
pub fn mirror_target() -> Result<(String, AbsMap)> {
    let rects = outputs()?;
    let (name, output) = rects.iter().find_map(|(n, r)| n.as_ref().map(|n| (n.clone(), *r)))
        .context("no named output to mirror")?;
    Ok((name, map_for(output, &rects)))
}

pub fn inventory() -> Result<DisplayList> {
    let mut displays = Vec::new();
    for o in output_state()? {
        let (Some(id), Some((x, y)), Some((w, h))) = (o.name, o.pos, o.size) else { continue };
        if w <= 0 || h <= 0 { continue; }
        let mut pixels = o.pixels.unwrap_or((w, h));
        if o.pixels.is_some() && matches!(o.rotation, 90 | 270) { pixels = (pixels.1, pixels.0); }
        displays.push(DisplayInfo {
            name: o.description.filter(|s| !s.is_empty() && s != &id).map_or_else(|| id.clone(), |s| format!("{id} · {s}")),
            id, x, y, width: w as u32, height: h as u32,
            pixel_width: pixels.0 as u32, pixel_height: pixels.1 as u32, rotation: o.rotation,
        });
    }
    displays.sort_by(|a, b| {
        let key = |d: &DisplayInfo| (!(d.x <= 0 && d.x.saturating_add(d.width as i32) > 0 &&
             d.y <= 0 && d.y.saturating_add(d.height as i32) > 0), d.y, d.x);
        key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
    });
    Ok(DisplayList { default_id: displays.first().map(|d| d.id.clone()), all: displays.len() > 1,
        displays, max_width: 8192, max_height: 8192 })
}

pub fn selection(list: &DisplayList, target: &DisplayTarget) -> Result<AbsMap> {
    let rect = |d: &DisplayInfo| (Some(d.id.clone()), Rect { x: d.x, y: d.y, w: d.width as i32, h: d.height as i32 });
    let selected = list.selection(Some(target)).context("selected display is no longer available; reload the display list")?;
    let all: Vec<_> = list.displays.iter().map(rect).collect();
    let mut map = map_for(rect(selected[0]).1, &all);
    if matches!(target, DisplayTarget::All) { map.output = map.desktop; }
    Ok(map)
}

fn map_for(output: Rect, rects: &[(Option<String>, Rect)]) -> AbsMap {
    let x0 = rects.iter().map(|(_, r)| r.x).min().unwrap();
    let y0 = rects.iter().map(|(_, r)| r.y).min().unwrap();
    let x1 = rects.iter().map(|(_, r)| r.x + r.w).max().unwrap();
    let y1 = rects.iter().map(|(_, r)| r.y + r.h).max().unwrap();
    AbsMap { output, desktop: Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 } }
}

/// Fit the mirrored output into the requested encode size without stretching it.
pub fn mirror_size(output: Rect, (w, h): (u32, u32)) -> (u32, u32) {
    let (ow, oh) = (i64::from(output.w.max(1)), i64::from(output.h.max(1)));
    if i64::from(w) * oh <= i64::from(h) * ow {
        let scaled_h = (i64::from(w) * oh / ow) as u32;
        (w, (scaled_h & !1).max(2))
    } else {
        let scaled_w = (i64::from(h) * ow / oh) as u32;
        ((scaled_w & !1).max(2), h)
    }
}

/// Puts `output_name` beside the other outputs, at `size` logical pixels
/// (its mode divided by `scale`), if it isn't: KWin places a new virtual
/// output where it likes (on top of HDMI-A-1 on the dev PC, so a game full
/// screen there showed only partly), and KScreen gives an output it hasn't
/// seen its own scale (1, so an iPad's 2732×2048 desktop came out tiny).
/// Through `kscreen-doctor`, which KScreen then remembers for that output.
/// Returns whether it changed anything.
pub fn arrange(output_name: &str, size: (i32, i32), scale: f64) -> Result<bool> {
    let rects = outputs()?;
    let Some(this) = rects.iter().find(|(n, _)| n.as_deref() == Some(output_name)).map(|(_, r)| *r) else {
        return Ok(false);
    };
    let others: Vec<Rect> = rects.iter().filter(|(n, _)| n.as_deref() != Some(output_name)).map(|(_, r)| *r).collect();
    let right = others.iter().map(|r| r.x + r.w).max().unwrap_or(0);
    let top = others.iter().map(|r| r.y).min().unwrap_or(0);
    let overlaps = others.iter().any(|r| this.x < r.x + r.w && r.x < this.x + this.w && this.y < r.y + r.h && r.y < this.y + this.h);
    let sized = (this.w - size.0).abs() <= 1 && (this.h - size.1).abs() <= 1;
    if !overlaps && sized {
        return Ok(false);
    }
    let x = if overlaps { right } else { this.x };
    let y = if overlaps { top } else { this.y };
    let status = std::process::Command::new("kscreen-doctor")
        .arg(format!("output.{output_name}.position.{x},{y}"))
        .arg(format!("output.{output_name}.scale.{scale}"))
        .stdout(std::process::Stdio::null())
        .status()
        .context("running kscreen-doctor")?;
    anyhow::ensure!(status.success(), "kscreen-doctor failed: {status}");
    tracing::info!(output_name, x, y, scale, "virtual output placed beside the others");
    Ok(true)
}

/// Every output's name and logical rectangle (xdg-output).
fn outputs() -> Result<Vec<(Option<String>, Rect)>> {
    Ok(output_state()?.into_iter().filter_map(|o| {
        let ((x, y), (w, h)) = (o.pos?, o.size?);
        (w > 0 && h > 0).then_some((o.name, Rect { x, y, w, h }))
    }).collect())
}

fn output_state() -> Result<Vec<Out>> {
    let conn = Connection::connect_to_env().context("connect to Wayland")?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let mgr: ZxdgOutputManagerV1 = globals.bind(&qh, 2..=3, ())?;
    let mut state = State::default();
    for g in globals.contents().clone_list() {
        if g.interface == wl_output::WlOutput::interface().name {
            let o: wl_output::WlOutput = globals.registry().bind(g.name, g.version.min(4), &qh, ());
            mgr.get_xdg_output(&o, &qh, state.outs.len());
            state.outs.push((o, Out::default()));
        }
    }
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    Ok(state.outs.into_iter().map(|(_, o)| o).collect())
}

/// Poll until the output shows up (a new virtual output appears asynchronously).
pub fn wait_for(output_name: &str, timeout: Duration) -> Option<AbsMap> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        match query(output_name) {
            Ok(Some(m)) => return Some(m),
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                tracing::warn!("output layout: {e:#}");
                return None;
            }
        }
    }
    None
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(s: &mut Self, o: &wl_output::WlOutput, ev: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some((_, out)) = s.outs.iter_mut().find(|(x, _)| x == o) else { return };
        match ev {
            wl_output::Event::Name { name } => out.name = Some(name),
            wl_output::Event::Description { description } => out.description = Some(description),
            wl_output::Event::Mode { flags: WEnum::Value(flags), width, height, .. }
                if flags.contains(wl_output::Mode::Current) && width > 0 && height > 0 => out.pixels = Some((width, height)),
            wl_output::Event::Geometry { transform: WEnum::Value(t), .. } => out.rotation = match t {
                wl_output::Transform::_90 | wl_output::Transform::Flipped90 => 90,
                wl_output::Transform::_180 | wl_output::Transform::Flipped180 => 180,
                wl_output::Transform::_270 | wl_output::Transform::Flipped270 => 270,
                _ => 0,
            },
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for State {
    fn event(_: &mut Self, _: &ZxdgOutputManagerV1, _: <ZxdgOutputManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(s: &mut Self, _: &zxdg_output_v1::ZxdgOutputV1, ev: zxdg_output_v1::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some((_, o)) = s.outs.get_mut(*idx) else { return };
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.pos = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => o.size = Some((width, height)),
            zxdg_output_v1::Event::Name { name } if o.name.is_none() => o.name = Some(name),
            zxdg_output_v1::Event::Description { description } if o.description.is_none() => o.description = Some(description),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_dpi_negative_origin_and_rotated_monitor_preserve_logical_geometry() {
        let list = DisplayList {
            all: true, max_width: 8192, max_height: 8192, default_id: Some("main".into()),
            displays: vec![
                DisplayInfo { id: "main".into(), name: "Main".into(), x: 0, y: 0, width: 1280, height: 720,
                    pixel_width: 2560, pixel_height: 1440, rotation: 0 },
                DisplayInfo { id: "side".into(), name: "Side".into(), x: -720, y: -280, width: 720, height: 1280,
                    pixel_width: 720, pixel_height: 1280, rotation: 90 },
            ],
        };
        let all = selection(&list, &DisplayTarget::All).unwrap();
        assert_eq!(all.output, Rect { x: -720, y: -280, w: 2000, h: 1280 });
        let side = selection(&list, &DisplayTarget::Display("side".into())).unwrap();
        assert_eq!(side.map(0, 0), (0, 0));
        assert!(all.contains(side.output, 0, 0));
        assert!(!all.contains(side.output, 65535, 65535));
        assert!(selection(&list, &DisplayTarget::Display("unplugged".into())).is_err());
    }

    #[test]
    fn mirror_fits_wide_and_rotated_outputs() {
        assert_eq!(mirror_size(Rect { x: 0, y: 0, w: 3440, h: 1440 }, (1920, 1080)), (1920, 802));
        assert_eq!(mirror_size(Rect { x: -1440, y: 0, w: 1440, h: 2560 }, (1920, 1080)), (606, 1080));
        assert_eq!(mirror_size(Rect { x: 0, y: 0, w: 1920, h: 1080 }, (1920, 1080)), (1920, 1080));
    }

    #[test]
    fn maps_into_bounding_box() {
        // DP-3 at 0,0 2560x1440 + virtual 1920x1080 at 2560,0 → desktop 4480x1440.
        let m = AbsMap { output: Rect { x: 2560, y: 0, w: 1920, h: 1080 }, desktop: Rect { x: 0, y: 0, w: 4480, h: 1440 } };
        let (x, y) = m.map(0, 0);
        assert_eq!((x, y), ((2560.0 / 4479.0 * 65535.0f64).round() as u16, 0));
        let (x, y) = m.map(65535, 65535);
        assert_eq!(x, 65535);
        assert_eq!(y, (1079.0 / 1439.0 * 65535.0f64).round() as u16);
    }
}
