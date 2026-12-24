//! A DualSense's own HID reports, which the host writes for the controller it presents and the
//! Linux viewer reads from a real one. Layouts follow the kernel's `hid-playstation` driver and
//! SDL's `SDL_hidapi_ps5.c`; the report descriptor and feature reports are a USB DualSense's, as
//! inputtino (MIT) records them.

use crate::control::{GamepadState, pad_buttons as pb};

pub const VENDOR_SONY: u16 = 0x054c;
pub const PRODUCT_DUALSENSE: u16 = 0x0ce6;
pub const PRODUCT_DUALSENSE_EDGE: u16 = 0x0df2;

pub const INPUT_REPORT_USB: u8 = 0x01;
pub const INPUT_REPORT_BT: u8 = 0x31;
pub const INPUT_REPORT_LEN: usize = 64;
pub const OUTPUT_REPORT_USB: u8 = 0x02;
pub const OUTPUT_REPORT_BT: u8 = 0x31;
pub const OUTPUT_REPORT_USB_LEN: usize = 48;
pub const OUTPUT_REPORT_BT_LEN: usize = 78;
pub const FEATURE_CALIBRATION: u8 = 0x05;
pub const FEATURE_PAIRING: u8 = 0x09;
pub const FEATURE_FIRMWARE: u8 = 0x20;
/// The touchpad's size in its own units
pub const TOUCHPAD_SIZE: (u16, u16) = (1920, 1080);

const STANDARD_GRAVITY: f32 = 9.80665;

/// A USB DualSense's report descriptor.
pub const USB_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x35,
    0x09, 0x33, 0x09, 0x34, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x06, 0x81, 0x02, 0x06,
    0x00, 0xFF, 0x09, 0x20, 0x95, 0x01, 0x81, 0x02, 0x05, 0x01, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07,
    0x35, 0x00, 0x46, 0x3B, 0x01, 0x65, 0x14, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, 0x65, 0x00, 0x05,
    0x09, 0x19, 0x01, 0x29, 0x0F, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0F, 0x81, 0x02, 0x06,
    0x00, 0xFF, 0x09, 0x21, 0x95, 0x0D, 0x81, 0x02, 0x06, 0x00, 0xFF, 0x09, 0x22, 0x15, 0x00, 0x26,
    0xFF, 0x00, 0x75, 0x08, 0x95, 0x34, 0x81, 0x02, 0x85, 0x02, 0x09, 0x23, 0x95, 0x2F, 0x91, 0x02,
    0x85, 0x05, 0x09, 0x33, 0x95, 0x28, 0xB1, 0x02, 0x85, 0x08, 0x09, 0x34, 0x95, 0x2F, 0xB1, 0x02,
    0x85, 0x09, 0x09, 0x24, 0x95, 0x13, 0xB1, 0x02, 0x85, 0x0A, 0x09, 0x25, 0x95, 0x1A, 0xB1, 0x02,
    0x85, 0x20, 0x09, 0x26, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x21, 0x09, 0x27, 0x95, 0x04, 0xB1, 0x02,
    0x85, 0x22, 0x09, 0x40, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x80, 0x09, 0x28, 0x95, 0x3F, 0xB1, 0x02,
    0x85, 0x81, 0x09, 0x29, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x82, 0x09, 0x2A, 0x95, 0x09, 0xB1, 0x02,
    0x85, 0x83, 0x09, 0x2B, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0x84, 0x09, 0x2C, 0x95, 0x3F, 0xB1, 0x02,
    0x85, 0x85, 0x09, 0x2D, 0x95, 0x02, 0xB1, 0x02, 0x85, 0xA0, 0x09, 0x2E, 0x95, 0x01, 0xB1, 0x02,
    0x85, 0xE0, 0x09, 0x2F, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0xF0, 0x09, 0x30, 0x95, 0x3F, 0xB1, 0x02,
    0x85, 0xF1, 0x09, 0x31, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0xF2, 0x09, 0x32, 0x95, 0x0F, 0xB1, 0x02,
    0x85, 0xF4, 0x09, 0x35, 0x95, 0x3F, 0xB1, 0x02, 0x85, 0xF5, 0x09, 0x36, 0x95, 0x03, 0xB1, 0x02,
    0xC0,
];

/// Gyro counts for one degree per second, and accelerometer counts for one g, on the
/// controller the host presents. A real DualSense is close to both.
const GYRO_PER_DEG_S: f32 = 16.384;
const ACCEL_PER_G: f32 = 8192.0;

/// The calibration feature report the host's controller answers with: no bias, ±16384 counts
/// for ±1000°/s and ±8192 for ±1 g, which `Calibration::parse` turns back into the constants above.
pub fn calibration_report() -> [u8; 41] {
    let mut r = [0u8; 41];
    r[0] = FEATURE_CALIBRATION;
    let mut put = |at: usize, v: i16| r[at..at + 2].copy_from_slice(&v.to_le_bytes());
    // Pitch, yaw and roll: plus then minus
    for at in [7, 11, 15] { put(at, 16384); put(at + 2, -16384); }
    put(19, 1000);
    put(21, 1000);
    for at in [23, 27, 31] { put(at, 8192); put(at + 2, -8192); }
    r
}

/// The firmware feature report a USB DualSense answers with.
pub const FIRMWARE_REPORT: [u8; 64] = [
    0x20, 0x4A, 0x75, 0x6E, 0x20, 0x31, 0x39, 0x20, 0x32, 0x30, 0x32, 0x33, 0x31, 0x34, 0x3A, 0x34,
    0x37, 0x3A, 0x33, 0x34, 0x03, 0x00, 0x44, 0x00, 0x08, 0x02, 0x00, 0x01, 0x36, 0x00, 0x00, 0x01,
    0xC1, 0xC8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x54, 0x01, 0x00, 0x00,
    0x14, 0x00, 0x00, 0x00, 0x0B, 0x00, 0x01, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// The pairing feature report, which holds the controller's address (stored backwards). The
/// kernel refuses a second controller with the same one.
pub fn pairing_report(mac: [u8; 6]) -> [u8; 20] {
    let mut r = [0x09, 0, 0, 0, 0, 0, 0, 0x08, 0x25, 0x00, 0x1E, 0x00, 0xEE, 0x74, 0xD0, 0xBC, 0, 0, 0, 0];
    for (i, b) in mac.iter().rev().enumerate() { r[1 + i] = *b; }
    r
}

/// Turns a controller's raw motion counts into degrees per second and g.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Calibration {
    pub gyro_bias: [i16; 3],
    pub gyro_scale: [f32; 3],
    pub accel_bias: [i16; 3],
    pub accel_scale: [f32; 3],
}

impl Default for Calibration {
    fn default() -> Self {
        Self { gyro_bias: [0; 3], gyro_scale: [1.0 / GYRO_PER_DEG_S; 3], accel_bias: [0; 3], accel_scale: [1.0 / ACCEL_PER_G; 3] }
    }
}

impl Calibration {
    /// Reads the calibration feature report the way SDL does, falling back to typical values
    /// for a controller whose numbers make no sense (as SDL does too).
    pub fn parse(report: &[u8]) -> Self {
        let default = Self::default();
        if report.len() < 35 || report[0] != FEATURE_CALIBRATION { return default; }
        let at = |i: usize| i16::from_le_bytes([report[i], report[i + 1]]) as f32;
        let speed = at(19) + at(21);
        let mut c = default;
        for axis in 0..3 {
            c.gyro_bias[axis] = at(1 + axis * 2) as i16;
            let range = at(7 + axis * 4) - at(9 + axis * 4);
            c.gyro_scale[axis] = speed / range;
            let (plus, minus) = (at(23 + axis * 4), at(25 + axis * 4));
            c.accel_bias[axis] = (plus - (plus - minus) / 2.0) as i16;
            c.accel_scale[axis] = 2.0 / (plus - minus);
        }
        let sane = (0..3).all(|a| {
            let gyro = c.gyro_scale[a] * GYRO_PER_DEG_S;
            let accel = c.accel_scale[a] * ACCEL_PER_G;
            c.gyro_bias[a].unsigned_abs() <= 1024 && c.accel_bias[a].unsigned_abs() <= 1024
                && (0.5..=1.5).contains(&gyro) && (0.5..=1.5).contains(&accel)
        });
        if sane { c } else { default }
    }

    /// Radians per second and metres per second squared, from raw counts.
    pub fn motion(&self, gyro: [i16; 3], accel: [i16; 3]) -> ([f32; 3], [f32; 3]) {
        let g = std::array::from_fn(|a| (gyro[a] as f32 - self.gyro_bias[a] as f32) * self.gyro_scale[a] * (std::f32::consts::PI / 180.0));
        let x = std::array::from_fn(|a| (accel[a] as f32 - self.accel_bias[a] as f32) * self.accel_scale[a] * STANDARD_GRAVITY);
        (g, x)
    }
}

/// Raw counts for the controller the host presents (`calibration_report`).
pub fn raw_motion(gyro: [f32; 3], accel: [f32; 3]) -> ([i16; 3], [i16; 3]) {
    let count = |v: f32| v.round().clamp(-32767.0, 32767.0) as i16;
    (gyro.map(|v| count(v.to_degrees() * GYRO_PER_DEG_S)), accel.map(|v| count(v / STANDARD_GRAVITY * ACCEL_PER_G)))
}

/// Everything in one input report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputReport {
    pub buttons: u32,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u8,
    pub rt: u8,
    pub gyro: [i16; 3],
    pub accel: [i16; 3],
    /// In units of a third of a microsecond
    pub sensor_time: u32,
    /// Each finger's contact number and position in touchpad units
    pub touch: [Option<(u8, u16, u16)>; 2],
    /// Low four bits: tenths of charge; high four: 0 discharging, 1 charging, 2 full
    pub battery: u8,
}

impl Default for InputReport {
    fn default() -> Self {
        // At rest on a table: one g up
        Self { buttons: 0, lx: 0, ly: 0, rx: 0, ry: 0, lt: 0, rt: 0, gyro: [0; 3], accel: [0, ACCEL_PER_G as i16, 0],
            sensor_time: 0, touch: [None; 2], battery: 0x2A }
    }
}

const FACE: [(u32, u8); 4] = [(pb::X, 0x10), (pb::A, 0x20), (pb::B, 0x40), (pb::Y, 0x80)];
const SHOULDER: [(u32, u8); 6] = [(pb::LB, 0x01), (pb::RB, 0x02), (pb::BACK, 0x10), (pb::START, 0x20), (pb::LS, 0x40), (pb::RS, 0x80)];
const SYSTEM: [(u32, u8); 7] = [(pb::GUIDE, 0x01), (pb::TOUCHPAD, 0x02), (pb::MISC, 0x04),
    (pb::LEFT_PADDLE2, 0x10), (pb::RIGHT_PADDLE2, 0x20), (pb::LEFT_PADDLE1, 0x40), (pb::RIGHT_PADDLE1, 0x80)];
/// The d-pad's directions in hat order, starting north and going clockwise
const HAT: [u32; 8] = [pb::UP, pb::UP | pb::RIGHT, pb::RIGHT, pb::DOWN | pb::RIGHT, pb::DOWN, pb::DOWN | pb::LEFT, pb::LEFT, pb::UP | pb::LEFT];
const DPAD: u32 = pb::UP | pb::DOWN | pb::LEFT | pb::RIGHT;

fn stick_byte(v: i16) -> u8 { ((v as i32 + 32768) >> 8) as u8 }
fn stick_value(b: u8) -> i16 { ((b as i32 - 128) * 32767 / 127).clamp(-32768, 32767) as i16 }
/// Stick y grows downward in the report and upward in `GamepadState`.
fn flip(v: i16) -> i16 { v.saturating_neg().max(-32767) }

impl InputReport {
    pub fn set_state(&mut self, s: &GamepadState) {
        (self.buttons, self.lx, self.ly, self.rx, self.ry, self.lt, self.rt) = (s.buttons, s.lx, s.ly, s.rx, s.ry, s.lt, s.rt);
    }

    pub fn state(&self, id: u8) -> GamepadState {
        GamepadState { id, buttons: self.buttons, lx: self.lx, ly: self.ly, rx: self.rx, ry: self.ry, lt: self.lt, rt: self.rt }
    }

    /// A USB input report. `counter` goes up by one per report.
    pub fn encode(&self, counter: u8) -> [u8; INPUT_REPORT_LEN] {
        let mut r = [0u8; INPUT_REPORT_LEN];
        r[0] = INPUT_REPORT_USB;
        let p = &mut r[1..];
        p[0] = stick_byte(self.lx);
        p[1] = stick_byte(flip(self.ly));
        p[2] = stick_byte(self.rx);
        p[3] = stick_byte(flip(self.ry));
        p[4] = self.lt;
        p[5] = self.rt;
        p[6] = counter;
        let hat = HAT.iter().position(|&d| self.buttons & DPAD == d).unwrap_or(8) as u8;
        let bits = |table: &[(u32, u8)]| table.iter().filter(|(bit, _)| self.buttons & bit != 0).fold(0, |a, (_, b)| a | b);
        p[7] = hat | bits(&FACE);
        p[8] = bits(&SHOULDER) | if self.lt > 0 { 0x04 } else { 0 } | if self.rt > 0 { 0x08 } else { 0 };
        p[9] = bits(&SYSTEM);
        for a in 0..3 {
            p[15 + a * 2..17 + a * 2].copy_from_slice(&self.gyro[a].to_le_bytes());
            p[21 + a * 2..23 + a * 2].copy_from_slice(&self.accel[a].to_le_bytes());
        }
        p[27..31].copy_from_slice(&self.sensor_time.to_le_bytes());
        for (i, finger) in self.touch.iter().enumerate() {
            let t = &mut p[32 + i * 4..36 + i * 4];
            match *finger {
                Some((contact, x, y)) => {
                    let (x, y) = (x.min(TOUCHPAD_SIZE.0 - 1), y.min(TOUCHPAD_SIZE.1 - 1));
                    t.copy_from_slice(&[contact & 0x7f, x as u8, ((x >> 8) as u8 & 0x0f) | ((y as u8 & 0x0f) << 4), (y >> 4) as u8]);
                }
                None => t[0] = 0x80,
            }
        }
        p[52] = self.battery;
        // Connected by cable
        p[53] = 0x08;
        r
    }

    /// Reads a USB report or a Bluetooth one in the full format the kernel driver switches to.
    pub fn decode(report: &[u8]) -> Option<Self> {
        let p = match *report.first()? {
            INPUT_REPORT_USB if report.len() >= INPUT_REPORT_LEN => &report[1..],
            INPUT_REPORT_BT if report.len() >= 2 + 54 => &report[2..],
            _ => return None,
        };
        let mut buttons = HAT.get(usize::from(p[7] & 0x0f)).copied().unwrap_or(0);
        let mut bits = |byte: u8, table: &[(u32, u8)]| for (bit, mask) in table { if byte & mask != 0 { buttons |= bit; } };
        bits(p[7], &FACE);
        bits(p[8], &SHOULDER);
        bits(p[9], &SYSTEM);
        let le = |i: usize| i16::from_le_bytes([p[i], p[i + 1]]);
        let finger = |i: usize| {
            let t = &p[32 + i * 4..36 + i * 4];
            (t[0] & 0x80 == 0).then(|| (t[0] & 0x7f, t[1] as u16 | ((t[2] as u16 & 0x0f) << 8), (t[2] >> 4) as u16 | ((t[3] as u16) << 4)))
        };
        Some(Self {
            buttons,
            lx: stick_value(p[0]),
            ly: flip(stick_value(p[1])),
            rx: stick_value(p[2]),
            ry: flip(stick_value(p[3])),
            lt: p[4],
            rt: p[5],
            gyro: [le(15), le(17), le(19)],
            accel: [le(21), le(23), le(25)],
            sensor_time: u32::from_le_bytes([p[27], p[28], p[29], p[30]]),
            touch: [finger(0), finger(1)],
            battery: p[52],
        })
    }

    /// Charge in percent and whether it's charging
    pub fn charge(&self) -> (u8, bool) {
        let status = self.battery >> 4;
        let percent = match status { 2 => 100, _ => ((self.battery & 0x0f) * 10 + 5).min(100) };
        (percent, status == 1)
    }

    pub fn set_charge(&mut self, percent: u8, charging: bool) {
        let status = if percent >= 100 { 2 } else { charging as u8 };
        self.battery = (status << 4) | (percent.min(100) / 10);
    }
}

/// What an output report asks of the controller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutputReport {
    /// Strong (left) and weak (right) motors, 0..=255
    pub motors: Option<(u8, u8)>,
    pub lightbar: Option<[u8; 3]>,
    pub player: Option<u8>,
}

const FLAG0_RUMBLE: u8 = 0x01;
const FLAG0_HAPTICS_SELECT: u8 = 0x02;
const FLAG1_LIGHTBAR: u8 = 0x04;
const FLAG1_PLAYER: u8 = 0x10;
const FLAG2_RUMBLE: u8 = 0x04;

impl OutputReport {
    /// Reads the parts this module knows of a USB report, or a Bluetooth one as the kernel or SDL
    /// sends it.
    pub fn decode(report: &[u8]) -> Option<Self> {
        let common = match *report.first()? {
            OUTPUT_REPORT_USB if report.len() >= OUTPUT_REPORT_USB_LEN => &report[1..],
            // The kernel puts a tag byte (0x10) after its sequence byte; SDL doesn't.
            OUTPUT_REPORT_BT if report.len() >= OUTPUT_REPORT_BT_LEN => if report[1] & 0x0f == 0 && report[2] == 0x10 { &report[3..] } else { &report[2..] },
            _ => return None,
        };
        let (flag0, flag1, flag2) = (common[0], common[1], common[38]);
        Some(Self {
            motors: (flag0 & FLAG0_RUMBLE != 0 || flag2 & FLAG2_RUMBLE != 0).then_some((common[3], common[2])),
            lightbar: (flag1 & FLAG1_LIGHTBAR != 0).then_some([common[44], common[45], common[46]]),
            player: (flag1 & FLAG1_PLAYER != 0).then_some(common[43] & 0x1f),
        })
    }

    fn common(&self) -> [u8; 47] {
        let mut c = [0u8; 47];
        if let Some((strong, weak)) = self.motors {
            c[0] |= FLAG0_RUMBLE | FLAG0_HAPTICS_SELECT;
            (c[3], c[2]) = (strong, weak);
        }
        if let Some(rgb) = self.lightbar {
            c[1] |= FLAG1_LIGHTBAR;
            c[44..47].copy_from_slice(&rgb);
        }
        if let Some(player) = self.player {
            c[1] |= FLAG1_PLAYER;
            c[43] = player & 0x1f;
        }
        c
    }

    pub fn encode_usb(&self) -> [u8; OUTPUT_REPORT_USB_LEN] {
        let mut r = [0u8; OUTPUT_REPORT_USB_LEN];
        r[0] = OUTPUT_REPORT_USB;
        r[1..48].copy_from_slice(&self.common());
        r
    }

    /// SDL's form of the Bluetooth report, which checks itself with a CRC.
    pub fn encode_bt(&self) -> [u8; OUTPUT_REPORT_BT_LEN] {
        let mut r = [0u8; OUTPUT_REPORT_BT_LEN];
        r[0] = OUTPUT_REPORT_BT;
        r[1] = 0x02;
        r[2..49].copy_from_slice(&self.common());
        let crc = crc32(&[&[0xA2], &r[..OUTPUT_REPORT_BT_LEN - 4]]);
        r[OUTPUT_REPORT_BT_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
        r
    }
}

/// CRC-32 (IEEE) over several pieces.
pub fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= *byte as u32;
        for _ in 0..8 { crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg()); }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_reports_round_trip() {
        let mut report = InputReport::default();
        for (buttons, lx, ly) in [(0, 0, 0), (pb::A | pb::UP | pb::LEFT | pb::GUIDE | pb::RIGHT_PADDLE1, 32767, -32768),
            (pb::Y | pb::DOWN | pb::RIGHT | pb::TOUCHPAD | pb::LEFT_PADDLE2 | pb::START | pb::RS, -32768, 32767)] {
            report.set_state(&GamepadState { id: 0, buttons, lx, ly, rx: -1000, ry: 1000, lt: 7, rt: 255 });
            report.gyro = [-32767, 5, 32767];
            report.accel = [1, -2, 8192];
            report.sensor_time = 0xDEAD_BEEF;
            report.touch = [Some((5, 1919, 1079)), None];
            report.set_charge(57, true);
            let back = InputReport::decode(&report.encode(9)).unwrap();
            let s = back.state(4);
            assert_eq!(s.buttons, buttons);
            assert_eq!((s.lt, s.rt), (7, 255));
            for (a, b) in [(s.lx, lx), (s.ly, ly), (s.rx, -1000), (s.ry, 1000)] {
                assert!((a as i32 - b as i32).abs() <= 256, "{a} vs {b}");
            }
            assert_eq!((back.gyro, back.accel, back.sensor_time, back.touch), (report.gyro, report.accel, report.sensor_time, report.touch));
            assert_eq!(back.charge(), (55, true));
        }
        let mut idle = InputReport::default();
        idle.set_charge(100, false);
        assert_eq!(InputReport::decode(&idle.encode(0)).unwrap().charge(), (100, false));
        // The neutral hat is 8, and digital triggers follow the analogue ones.
        let bytes = InputReport::default().encode(0);
        assert_eq!((bytes[8] & 0x0f, bytes[9]), (8, 0));
        // A Bluetooth report is the same two bytes further on.
        let mut bt = vec![INPUT_REPORT_BT, 0];
        bt.extend_from_slice(&report.encode(1)[1..]);
        bt.extend_from_slice(&[0; 14]);
        assert_eq!(InputReport::decode(&bt), InputReport::decode(&report.encode(1)));
    }

    #[test]
    fn motion_survives_the_presented_calibration() {
        let calibration = Calibration::parse(&calibration_report());
        let near = |a: Calibration, b: Calibration| (0..3).all(|i| a.gyro_bias[i] == b.gyro_bias[i] && a.accel_bias[i] == b.accel_bias[i]
            && (a.gyro_scale[i] / b.gyro_scale[i] - 1.0).abs() < 1e-5 && (a.accel_scale[i] / b.accel_scale[i] - 1.0).abs() < 1e-5);
        assert!(near(calibration, Calibration::default()), "{calibration:?}");
        let (gyro, accel) = ([1.0, -2.5, 0.01], [0.0, 9.80665, -19.6]);
        let (raw_gyro, raw_accel) = raw_motion(gyro, accel);
        assert_eq!(raw_accel[1], 8192);
        let (g, a) = calibration.motion(raw_gyro, raw_accel);
        for i in 0..3 {
            assert!((g[i] - gyro[i]).abs() < 0.002, "{g:?}");
            assert!((a[i] - accel[i]).abs() < 0.002, "{a:?}");
        }
        // SDL's own check: gyro within half of 64 per (1024 per °/s), accel within half of 1.
        let speed = 2000.0 * 1024.0 / 32768.0;
        assert!((1.0f32 - speed / 64.0).abs() < 0.5);
        // A controller with nonsense numbers gets typical ones.
        let mut bad = calibration_report();
        bad[7..9].copy_from_slice(&1i16.to_le_bytes());
        assert!(near(Calibration::parse(&bad), Calibration::default()));
        assert_eq!(Calibration::parse(&bad), Calibration::default(), "falls back to the very same values");
        // A real one with a bias
        let mut real = calibration_report();
        real[1..3].copy_from_slice(&(-3i16).to_le_bytes());
        let c = Calibration::parse(&real);
        assert_eq!(c.motion([-3, 0, 0], [0; 3]).0[0], 0.0);
    }

    #[test]
    fn output_reports_from_the_kernel_sdl_and_the_viewer() {
        let wanted = OutputReport { motors: Some((200, 10)), lightbar: Some([1, 2, 3]), player: Some(0x04) };
        assert_eq!(OutputReport::decode(&wanted.encode_usb()), Some(wanted));
        assert_eq!(OutputReport::decode(&wanted.encode_bt()), Some(wanted));
        // The kernel's Bluetooth form: sequence, tag, then the same fields
        let mut kernel = [0u8; OUTPUT_REPORT_BT_LEN];
        kernel[0] = OUTPUT_REPORT_BT;
        kernel[2] = 0x10;
        kernel[3..50].copy_from_slice(&wanted.common());
        assert_eq!(OutputReport::decode(&kernel), Some(wanted));
        // The newer rumble flag the kernel uses on recent firmware
        let mut v2 = OutputReport { motors: Some((1, 2)), ..Default::default() }.encode_usb();
        v2[1] = FLAG0_HAPTICS_SELECT;
        v2[39] = FLAG2_RUMBLE;
        assert_eq!(OutputReport::decode(&v2).unwrap().motors, Some((1, 2)));
        assert_eq!(OutputReport::decode(&OutputReport::default().encode_usb()), Some(OutputReport::default()));
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(pairing_report([1, 2, 3, 4, 5, 6])[1..7], [6, 5, 4, 3, 2, 1]);
    }
}
