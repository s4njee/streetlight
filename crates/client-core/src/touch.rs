//! A controller drawn on a touch screen (GAME-6): where its sticks and buttons are, what the fingers
//! on them mean, and aiming by turning the device. The viewer draws it and passes on touches.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use streetlight_proto::control::{GamepadState, pad_buttons as pb};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control { LeftStick, RightStick, Dpad, A, B, X, Y, Lb, Rb, Lt, Rt, Ls, Rs, Back, Start, Guide }

impl Control {
    /// How far from its middle it reaches at size 1, in the points the viewer lays out in
    fn radius(self) -> f32 {
        match self {
            Self::LeftStick | Self::RightStick => 64.0,
            Self::Dpad => 60.0,
            Self::A | Self::B | Self::X | Self::Y => 27.0,
            Self::Lt | Self::Rt | Self::Lb | Self::Rb => 28.0,
            Self::Ls | Self::Rs | Self::Back | Self::Start | Self::Guide => 21.0,
        }
    }

    fn button(self) -> u32 {
        match self {
            Self::A => pb::A, Self::B => pb::B, Self::X => pb::X, Self::Y => pb::Y,
            Self::Lb => pb::LB, Self::Rb => pb::RB, Self::Ls => pb::LS, Self::Rs => pb::RS,
            Self::Back => pb::BACK, Self::Start => pb::START, Self::Guide => pb::GUIDE,
            _ => 0,
        }
    }

    /// A finger can roll from one of these to the next, as a thumb does.
    fn rolls(self) -> bool { matches!(self, Self::A | Self::B | Self::X | Self::Y) }
}

/// One control: its middle's distance from the left and top edges, or when negative from the right
/// and bottom ones, so that a layout fits a screen of any shape.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub control: Control,
    pub x: f32,
    pub y: f32,
    #[serde(default = "one")]
    pub size: f32,
}

fn one() -> f32 { 1.0 }

/// When turning the device moves the right stick
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gyro {
    #[default]
    Off,
    /// While the left trigger is held
    Aiming,
    Always,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TouchLayout {
    pub controls: Vec<Place>,
    pub gyro: Gyro,
    /// 1 pushes the stick all the way when the device turns 140° in a second.
    pub gyro_speed: f32,
}

impl Default for TouchLayout {
    fn default() -> Self {
        use Control::*;
        let controls = [
            (Lt, 55.0, 42.0), (Lb, 55.0, 104.0), (Ls, 122.0, 104.0), (Back, 122.0, 42.0),
            (LeftStick, 95.0, -125.0), (Dpad, 232.0, -72.0),
            (Rt, -55.0, 42.0), (Rb, -55.0, 104.0), (Rs, -122.0, 104.0), (Start, -122.0, 42.0),
            (Y, -105.0, -192.0), (X, -157.0, -140.0), (B, -53.0, -140.0), (A, -105.0, -88.0),
            (RightStick, -252.0, -72.0),
        ].map(|(control, x, y)| Place { control, x, y, size: 1.0 }).to_vec();
        Self { controls, gyro: Gyro::Off, gyro_speed: 1.0 }
    }
}

impl TouchLayout {
    /// As it can be used: each control once, at a size and place that make sense.
    pub fn checked(mut self) -> Self {
        let mut seen = Vec::new();
        self.controls.retain_mut(|place| {
            let good = place.x.is_finite() && place.y.is_finite() && place.size.is_finite() && !seen.contains(&place.control);
            seen.push(place.control);
            place.size = place.size.clamp(0.5, 2.5);
            good
        });
        self.gyro_speed = if self.gyro_speed.is_finite() { self.gyro_speed.clamp(0.2, 5.0) } else { 1.0 };
        self
    }
}

#[derive(Debug, Clone, Copy)]
struct Finger { control: Control, x: f32, y: f32 }

/// The controller on screen, while it's in use
#[derive(Default)]
pub struct TouchPad {
    layout: TouchLayout,
    /// The size of the screen it's on, in points
    area: (f32, f32),
    fingers: BTreeMap<u64, Finger>,
    /// Where the gyro has the right stick, -1...1
    aim: (f32, f32),
}

impl TouchPad {
    pub fn new(layout: TouchLayout) -> Self { Self { layout: layout.checked(), ..Default::default() } }

    pub fn resize(&mut self, width: f32, height: f32) { self.area = (width, height); }

    /// The middle of a control and how far it reaches. Whatever the layout says, all of it is on screen.
    fn spot(&self, place: &Place) -> (f32, f32, f32) {
        let radius = place.control.radius() * place.size;
        let at = |v: f32, length: f32| (if v < 0.0 { length + v } else { v }).min(length - radius).max(radius);
        (at(place.x, self.area.0), at(place.y, self.area.1), radius)
    }

    /// The middle of the layout's `index`th control and how far it reaches, for drawing it
    pub fn drawn(&self, index: usize) -> Option<(f32, f32, f32)> { Some(self.spot(self.layout.controls.get(index)?)) }

    /// The control under a point: the nearest of those it's on or just beside.
    pub fn hit(&self, x: f32, y: f32) -> Option<Control> { self.nearest(x, y, |_| true) }

    fn nearest(&self, x: f32, y: f32, wanted: impl Fn(Control) -> bool) -> Option<Control> {
        self.layout.controls.iter().filter(|place| wanted(place.control)).filter_map(|place| {
            let (cx, cy, radius) = self.spot(place);
            let away = (x - cx).hypot(y - cy) / radius;
            (away <= 1.2).then_some((place.control, away))
        }).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(control, _)| control)
    }

    /// A finger came down. False when it's on no control, so the touch is for the picture.
    pub fn down(&mut self, finger: u64, x: f32, y: f32) -> bool {
        let Some(control) = self.hit(x, y) else { return false };
        self.fingers.insert(finger, Finger { control, x, y });
        true
    }

    pub fn moved(&mut self, finger: u64, x: f32, y: f32) {
        let Some(Finger { control, .. }) = self.fingers.get(&finger).copied() else { return };
        let control = if control.rolls() { self.nearest(x, y, Control::rolls).unwrap_or(control) } else { control };
        self.fingers.insert(finger, Finger { control, x, y });
    }

    pub fn up(&mut self, finger: u64) { self.fingers.remove(&finger); }

    /// The device turns at these rates in rad/s about its own axes: right, up and out of the screen
    /// when held upright. `turns` is how many quarters it's turned to the left from there.
    pub fn turned(&mut self, rates: [f32; 3], turns: u8) {
        let [x, y, _] = rates;
        let (right, up) = match turns % 4 { 0 => (x, y), 1 => (-y, x), 2 => (-x, -y), _ => (y, -x) };
        // Turning to the right is backwards about the axis that points up.
        let (across, lift) = (-up, right);
        let rate = across.hypot(lift);
        self.aim = (0.0, 0.0);
        // A hand is never quite still, and games ignore a stick that has barely moved.
        if !rate.is_finite() || rate < 0.03 { return; }
        let push = 0.2 + 0.8 * (rate * self.layout.gyro_speed / 2.443).min(1.0);
        self.aim = (across / rate * push, lift / rate * push);
    }

    /// All fingers are gone, and the device is still.
    pub fn clear(&mut self) { self.fingers.clear(); self.aim = (0.0, 0.0); }

    pub fn state(&self, id: u8) -> GamepadState {
        let mut state = GamepadState { id, buttons: 0, lx: 0, ly: 0, rx: 0, ry: 0, lt: 0, rt: 0 };
        let mut right = (0.0, 0.0);
        let axis = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0) as i16;
        for finger in self.fingers.values() {
            let Some(place) = self.layout.controls.iter().find(|place| place.control == finger.control) else { continue };
            let (cx, cy, radius) = self.spot(place);
            // Right and up, 1 at three quarters of the way to the edge
            let (x, y) = ((finger.x - cx) / (radius * 0.75), (cy - finger.y) / (radius * 0.75));
            let far = x.hypot(y);
            let (x, y) = if far > 1.0 { (x / far, y / far) } else { (x, y) };
            match finger.control {
                Control::LeftStick => (state.lx, state.ly) = (axis(x), axis(y)),
                Control::RightStick => right = (x, y),
                Control::Lt => state.lt = 255,
                Control::Rt => state.rt = 255,
                // Eight ways: both arrows where neither is clearly meant
                Control::Dpad if far > 0.25 => {
                    let (sideways, upright) = (x.abs() > 0.414 * y.abs(), y.abs() > 0.414 * x.abs());
                    if sideways { state.buttons |= if x > 0.0 { pb::RIGHT } else { pb::LEFT }; }
                    if upright { state.buttons |= if y > 0.0 { pb::UP } else { pb::DOWN }; }
                }
                control => state.buttons |= control.button(),
            }
        }
        if self.layout.gyro == Gyro::Always || (self.layout.gyro == Gyro::Aiming && state.lt > 0) {
            right = (right.0 + self.aim.0, right.1 + self.aim.1);
        }
        (state.rx, state.ry) = (axis(right.0), axis(right.1));
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(layout: TouchLayout) -> TouchPad {
        let mut pad = TouchPad::new(layout);
        pad.resize(844.0, 390.0);
        pad
    }

    #[test]
    fn the_usual_layout_fits_a_phone_without_overlaps() {
        let pad = pad(TouchLayout::default());
        let spots: Vec<_> = pad.layout.controls.iter().map(|p| (p.control, pad.spot(p))).collect();
        for (i, (a, (x, y, r))) in spots.iter().enumerate() {
            assert!(x - r >= 0.0 && x + r <= 844.0 && y - r >= 0.0 && y + r <= 390.0, "{a:?} is on screen");
            for (b, (x2, y2, r2)) in &spots[i + 1..] { assert!((x - x2).hypot(y - y2) >= r + r2 - 2.0, "{a:?} and {b:?}"); }
        }
    }

    #[test]
    fn fingers_press_buttons_and_push_sticks() {
        let mut pad = pad(TouchLayout::default());
        assert!(!pad.down(1, 422.0, 180.0), "the middle of the picture");
        // A, then rolling up and left to X; the left stick all the way right; the left trigger
        assert!(pad.down(1, 739.0, 302.0));
        assert_eq!(pad.state(3).buttons, pb::A);
        pad.moved(1, 690.0, 252.0);
        assert_eq!(pad.state(3).buttons, pb::X);
        assert!(pad.down(2, 95.0, 265.0));
        assert_eq!((pad.state(3).lx, pad.state(3).ly), (0, 0));
        pad.moved(2, 400.0, 265.0);
        assert_eq!((pad.state(3).lx, pad.state(3).ly), (32767, 0));
        assert!(pad.down(4, 55.0, 42.0));
        assert_eq!((pad.state(3).lt, pad.state(3).id), (255, 3));
        // Up and right on the arrows
        assert!(pad.down(5, 262.0, 288.0));
        assert_eq!(pad.state(3).buttons, pb::X | pb::UP | pb::RIGHT);
        pad.up(5);
        pad.up(1);
        pad.clear();
        assert_eq!(pad.state(3), GamepadState { id: 3, buttons: 0, lx: 0, ly: 0, rx: 0, ry: 0, lt: 0, rt: 0 });
    }

    #[test]
    fn turning_the_device_aims() {
        let mut pad = pad(TouchLayout { gyro: Gyro::Aiming, ..Default::default() });
        // Held on its left side, turned right: backwards about the axis that is up now, its x.
        pad.turned([-2.443, 0.0, 0.0], 1);
        assert_eq!(pad.state(0).rx, 0, "not until the trigger is held");
        pad.down(1, 55.0, 42.0);
        assert_eq!((pad.state(0).rx, pad.state(0).ry), (32767, 0));
        // Its back tilted up, held upright
        pad.turned([0.5, 0.0, 0.0], 0);
        assert!(pad.state(0).ry > 6553 && pad.state(0).ry < 16000 && pad.state(0).rx == 0);
        pad.turned([0.01, 0.01, 3.0], 0);
        assert_eq!((pad.state(0).rx, pad.state(0).ry), (0, 0));
    }

    #[test]
    fn a_layout_is_made_usable() {
        let layout: TouchLayout = serde_json::from_str(r#"{"controls":[{"control":"a","x":9000,"y":-9000,"size":99},{"control":"a","x":1,"y":1}],"gyro":"always","gyro_speed":0}"#).unwrap();
        let mut pad = pad(layout);
        assert_eq!((pad.layout.controls.len(), pad.layout.controls[0].size, pad.layout.gyro_speed), (1, 2.5, 0.2));
        assert!(pad.down(1, 844.0 - 67.0, 67.0));
    }
}
