//! Virtual monitors, described in logical desktop coordinates and native pixels.

use serde::{Deserialize, Serialize};

pub const MAX_LAYOUT_EDGE: u32 = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualMonitor {
    pub x: i32,
    pub y: i32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// Scale in the same 120ths used by the Wayland fractional-scale protocol.
    pub scale_120: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl LogicalRect {
    fn right(self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    fn bottom(self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }

    fn overlaps(self, other: Self) -> bool {
        i64::from(self.x) < other.right()
            && i64::from(other.x) < self.right()
            && i64::from(self.y) < other.bottom()
            && i64::from(other.y) < self.bottom()
    }
}

impl VirtualMonitor {
    pub fn scale(self) -> f64 {
        f64::from(self.scale_120) / 120.0
    }

    pub fn logical_rect(self) -> Option<LogicalRect> {
        let scale = u32::from(self.scale_120);
        if !(60..=480).contains(&scale)
            || !(64..=MAX_LAYOUT_EDGE).contains(&self.pixel_width)
            || !(64..=MAX_LAYOUT_EDGE).contains(&self.pixel_height)
        {
            return None;
        }
        Some(LogicalRect {
            x: self.x,
            y: self.y,
            width: (self.pixel_width * 120 + scale / 2) / scale,
            height: (self.pixel_height * 120 + scale / 2) / scale,
        })
    }
}

/// One monitor's part of a layout's frame, in the frame's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One captured region, rendered as a separate tile on each viewing monitor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayLayout {
    pub monitors: Vec<VirtualMonitor>,
}

impl DisplayLayout {
    pub fn bounds(&self) -> Option<LogicalRect> {
        if !(1..=8).contains(&self.monitors.len()) {
            return None;
        }
        let rects: Vec<_> = self
            .monitors
            .iter()
            .map(|m| m.logical_rect())
            .collect::<Option<_>>()?;
        if rects
            .iter()
            .enumerate()
            .any(|(i, r)| rects[..i].iter().any(|o| r.overlaps(*o)))
        {
            return None;
        }
        let x = rects.iter().map(|r| r.x).min()?;
        let y = rects.iter().map(|r| r.y).min()?;
        let width = u32::try_from(rects.iter().map(|r| r.right()).max()? - i64::from(x)).ok()?;
        let height = u32::try_from(rects.iter().map(|r| r.bottom()).max()? - i64::from(y)).ok()?;
        Some(LogicalRect {
            x,
            y,
            width,
            height,
        })
    }

    pub fn scale_120(&self) -> Option<u16> {
        self.monitors.iter().map(|m| m.scale_120).max()
    }

    /// Where each monitor is in the frame of [`Self::frame_size`], in its pixels and in the
    /// monitors' order: a viewer shows each in a window of its own (DESK-7). The host captures the
    /// layout's bounds at its largest scale, so a monitor at a smaller one gets more pixels.
    pub fn tiles(&self) -> Option<Vec<Tile>> {
        let bounds = self.bounds()?;
        let (frame_w, frame_h) = self.frame_size()?;
        let along = |offset: i64, length: u32, total: u32, frame: u32| {
            let at = |v: i64| ((v as f64) * f64::from(frame) / f64::from(total)).round() as u32;
            let start = at(offset).min(frame);
            (start, at(offset + i64::from(length)).min(frame).saturating_sub(start))
        };
        self.monitors.iter().map(|m| {
            let r = m.logical_rect()?;
            let (x, width) = along(i64::from(r.x) - i64::from(bounds.x), r.width, bounds.width, frame_w);
            let (y, height) = along(i64::from(r.y) - i64::from(bounds.y), r.height, bounds.height, frame_h);
            Some(Tile { x, y, width, height })
        }).collect()
    }

    pub fn frame_size(&self) -> Option<(u32, u32)> {
        let bounds = self.bounds()?;
        let scale = u64::from(self.scale_120()?);
        let edge = |logical| {
            let pixels = (u64::from(logical) * scale).div_ceil(240) * 2;
            (pixels <= u64::from(MAX_LAYOUT_EDGE)).then_some(pixels as u32)
        };
        Some((edge(bounds.width)?, edge(bounds.height)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_scale_with_negative_origin_has_one_capture_region() {
        let mut layout = DisplayLayout {
            monitors: vec![
                VirtualMonitor {
                    x: -960,
                    y: 0,
                    pixel_width: 1920,
                    pixel_height: 1080,
                    scale_120: 240,
                },
                VirtualMonitor {
                    x: 0,
                    y: -180,
                    pixel_width: 1920,
                    pixel_height: 1080,
                    scale_120: 120,
                },
            ],
        };
        assert_eq!(
            layout.bounds(),
            Some(LogicalRect {
                x: -960,
                y: -180,
                width: 2880,
                height: 1080
            })
        );
        assert_eq!(layout.frame_size(), Some((5760, 2160)));
        layout.monitors[0].x += 1;
        assert_eq!(layout.frame_size(), None);
    }

    #[test]
    fn each_monitor_has_its_tile_of_the_frame() {
        let monitor = |x, y, pixel_width, pixel_height, scale_120| VirtualMonitor { x, y, pixel_width, pixel_height, scale_120 };
        // Two 1080p monitors side by side, the second lower.
        let side = DisplayLayout { monitors: vec![monitor(0, 0, 1920, 1080, 120), monitor(1920, 200, 1920, 1080, 120)] };
        assert_eq!(side.frame_size(), Some((3840, 1280)));
        assert_eq!(side.tiles().unwrap(), vec![
            Tile { x: 0, y: 0, width: 1920, height: 1080 },
            Tile { x: 1920, y: 200, width: 1920, height: 1080 },
        ]);
        // A 4K monitor at 2x left of a 1080p one at 1x: the frame is at 2x, so the 1080p
        // monitor's tile is twice its size.
        let mixed = DisplayLayout { monitors: vec![monitor(0, 0, 3840, 2160, 240), monitor(1920, 0, 1920, 1080, 120)] };
        assert_eq!(mixed.frame_size(), Some((7680, 2160)));
        assert_eq!(mixed.tiles().unwrap()[1], Tile { x: 3840, y: 0, width: 3840, height: 2160 });
        // One above the other, with a negative origin.
        let stacked = DisplayLayout { monitors: vec![monitor(0, -1080, 1920, 1080, 120), monitor(0, 0, 2560, 1440, 120)] };
        assert_eq!(stacked.tiles().unwrap(), vec![
            Tile { x: 0, y: 0, width: 1920, height: 1080 },
            Tile { x: 0, y: 1080, width: 2560, height: 1440 },
        ]);
        assert_eq!(DisplayLayout { monitors: vec![] }.tiles(), None);
    }
}
