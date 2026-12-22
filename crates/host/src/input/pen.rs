//! A viewer's pen as a drawing tablet (DESK-12): Apple Pencil, S Pen and the like, with pressure,
//! tilt, hover, buttons and the eraser end. The tablet is made with the first pen event.

use anyhow::Result;
use evdev::uinput::VirtualDevice;
use evdev::{AbsInfo, AbsoluteAxisCode as Axis, AttributeSet, BusType, InputEvent as Ev, InputId, KeyCode, UinputAbsSetup};
use streetlight_proto::control::PenState;

const PRESSURE: i32 = 8191;

/// Turns each state of the pen into the events a tablet sends for it.
#[derive(Debug, Default)]
struct Tablet {
    /// The end that is near the picture
    tool: Option<KeyCode>,
    last: PenState,
}

impl Tablet {
    /// Events up to each SYN_REPORT
    fn frames(&mut self, pen: PenState) -> Vec<Vec<Ev>> {
        let wanted = pen.near.then_some(if pen.eraser { KeyCode::BTN_TOOL_RUBBER } else { KeyCode::BTN_TOOL_PEN });
        let mut frames = Vec::new();
        // Another end, or none: this one is lifted and goes first.
        if let Some(tool) = self.tool.filter(|_| self.tool != wanted) {
            let mut gone = vec![super::abs(Axis::ABS_PRESSURE, 0)];
            for (key, held) in [(KeyCode::BTN_TOUCH, self.last.touching), (KeyCode::BTN_STYLUS, self.last.button), (KeyCode::BTN_STYLUS2, self.last.button2)] {
                if held { gone.push(super::key(key.0, 0)); }
            }
            gone.extend([super::key(tool.0, 0), super::syn()]);
            frames.push(gone);
            (self.tool, self.last) = (None, PenState::default());
        }
        let Some(tool) = wanted else { return frames };
        let mut now = Vec::new();
        if self.tool.is_none() { now.push(super::key(tool.0, 1)); }
        now.extend([
            super::abs(Axis::ABS_X, pen.x.into()),
            super::abs(Axis::ABS_Y, pen.y.into()),
            // A touch without pressure draws nothing.
            super::abs(Axis::ABS_PRESSURE, if pen.touching { (i32::from(pen.pressure) * PRESSURE / 65535).max(1) } else { 0 }),
            super::abs(Axis::ABS_TILT_X, pen.tilt_x.clamp(-90, 90).into()),
            super::abs(Axis::ABS_TILT_Y, pen.tilt_y.clamp(-90, 90).into()),
        ]);
        for (key, held, was) in [(KeyCode::BTN_TOUCH, pen.touching, self.last.touching), (KeyCode::BTN_STYLUS, pen.button, self.last.button),
            (KeyCode::BTN_STYLUS2, pen.button2, self.last.button2)] {
            if held != was { now.push(super::key(key.0, held.into())); }
        }
        now.push(super::syn());
        frames.push(now);
        (self.tool, self.last) = (Some(tool), pen);
        frames
    }
}

pub struct Pen {
    pub dev: VirtualDevice,
    tablet: Tablet,
}

impl Pen {
    pub fn new() -> Result<Self> {
        let mut keys = AttributeSet::<KeyCode>::new();
        for key in [KeyCode::BTN_TOOL_PEN, KeyCode::BTN_TOOL_RUBBER, KeyCode::BTN_TOUCH, KeyCode::BTN_STYLUS, KeyCode::BTN_STYLUS2] { keys.insert(key); }
        let mut props = AttributeSet::<evdev::PropType>::new();
        props.insert(evdev::PropType::DIRECT);
        // libinput wants a tablet's size, from units per mm, and its tilt in units per radian.
        let axis = |code, min, max, resolution| UinputAbsSetup::new(code, AbsInfo::new(0, min, max, 0, 0, resolution));
        let dev = VirtualDevice::builder()?
            .name("Streetlight pen")
            .input_id(InputId::new(BusType::BUS_VIRTUAL, 0x5354, 0x0004, 1))
            .with_properties(&props)?
            .with_keys(&keys)?
            .with_absolute_axis(&axis(Axis::ABS_X, 0, 65535, 200))?
            .with_absolute_axis(&axis(Axis::ABS_Y, 0, 65535, 300))?
            .with_absolute_axis(&axis(Axis::ABS_PRESSURE, 0, PRESSURE, 0))?
            .with_absolute_axis(&axis(Axis::ABS_TILT_X, -90, 90, 57))?
            .with_absolute_axis(&axis(Axis::ABS_TILT_Y, -90, 90, 57))?
            .build()?;
        Ok(Self { dev, tablet: Tablet::default() })
    }

    pub fn set(&mut self, pen: PenState) -> Result<()> {
        for frame in self.tablet.frames(pen) { self.dev.emit(&frame)?; }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(frames: &[Vec<Ev>]) -> Vec<Vec<(u16, i32)>> {
        frames.iter().map(|frame| frame.iter().filter(|ev| ev.event_type() == evdev::EventType::KEY).map(|ev| (ev.code(), ev.value())).collect()).collect()
    }

    fn axis(frames: &[Vec<Ev>], code: Axis) -> i32 {
        frames.last().unwrap().iter().find(|ev| ev.event_type() == evdev::EventType::ABSOLUTE && ev.code() == code.0).unwrap().value()
    }

    const PEN: u16 = KeyCode::BTN_TOOL_PEN.0;
    const RUBBER: u16 = KeyCode::BTN_TOOL_RUBBER.0;
    const TOUCH: u16 = KeyCode::BTN_TOUCH.0;
    const STYLUS: u16 = KeyCode::BTN_STYLUS.0;

    #[test]
    fn a_stroke_hovers_presses_and_leaves() {
        let mut tablet = Tablet::default();
        let hover = PenState { x: 100, y: 200, near: true, ..Default::default() };
        let frames = tablet.frames(hover);
        assert_eq!(keys(&frames), [vec![(PEN, 1)]]);
        assert_eq!((axis(&frames, Axis::ABS_X), axis(&frames, Axis::ABS_Y), axis(&frames, Axis::ABS_PRESSURE)), (100, 200, 0));
        let press = PenState { touching: true, pressure: 65535, tilt_x: -30, tilt_y: 127, ..hover };
        let frames = tablet.frames(press);
        assert_eq!(keys(&frames), [vec![(TOUCH, 1)]]);
        assert_eq!((axis(&frames, Axis::ABS_PRESSURE), axis(&frames, Axis::ABS_TILT_X), axis(&frames, Axis::ABS_TILT_Y)), (PRESSURE, -30, 90));
        assert_eq!(axis(&tablet.frames(PenState { pressure: 0, ..press }), Axis::ABS_PRESSURE), 1, "the lightest touch still draws");
        assert_eq!(keys(&tablet.frames(PenState { button: true, ..press })), [vec![(STYLUS, 1)]]);
        assert_eq!(keys(&tablet.frames(PenState::default())), [vec![(TOUCH, 0), (STYLUS, 0), (PEN, 0)]]);
        assert!(tablet.frames(PenState::default()).is_empty(), "gone already");
    }

    #[test]
    fn the_eraser_is_another_tool() {
        let mut tablet = Tablet::default();
        let draw = PenState { near: true, touching: true, pressure: 9000, ..Default::default() };
        tablet.frames(draw);
        assert_eq!(keys(&tablet.frames(PenState { eraser: true, ..draw })), [vec![(TOUCH, 0), (PEN, 0)], vec![(RUBBER, 1), (TOUCH, 1)]]);
    }

    /// Makes the tablet beside the real ones for a moment, and sends nothing from it.
    #[test]
    #[ignore = "needs uinput and a Plasma session"]
    fn kwin_takes_it_for_a_drawing_tablet() {
        let mut pen = Pen::new().unwrap();
        let sys = super::super::sysname(&mut pen.dev).unwrap();
        assert!(super::super::kwin_found(&sys), "KWin did not list {sys}");
        let property = |name: &str| {
            let out = std::process::Command::new("busctl").args(["--user", "get-property", "org.kde.KWin", &format!("/org/kde/KWin/InputDevice/{sys}"),
                "org.kde.KWin.InputDevice", name]).output().unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        assert_eq!(property("name"), "s \"Streetlight pen\"");
        assert_eq!(property("tabletTool"), "b true");
        assert_eq!(property("touch"), "b false");
    }
}
