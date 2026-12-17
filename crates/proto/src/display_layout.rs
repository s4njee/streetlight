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
}
