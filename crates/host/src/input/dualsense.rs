//! A DualSense made through uhid. The kernel's `hid-playstation` driver takes it for a USB
//! controller and makes its gamepad, motion sensor and touchpad devices, and Steam Input reads
//! its hidraw node, so games see the gyro, touchpad, light bar and battery as on a real one.
//! Needs write access to /dev/uhid (packaging/60-streetlight-uinput.rules).

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use streetlight_proto::control::{GamepadState, PadMotion};
use streetlight_proto::dualsense::{self as ds, InputReport, OutputReport};

const UHID: &str = "/dev/uhid";
const EVENT_SIZE: usize = 4380;
const DESTROY: u32 = 1;
const OUTPUT: u32 = 6;
const GET_REPORT: u32 = 9;
const GET_REPORT_REPLY: u32 = 10;
const CREATE2: u32 = 11;
const INPUT2: u32 = 12;
const SET_REPORT: u32 = 13;
const SET_REPORT_REPLY: u32 = 14;
const BUS_USB: u16 = 0x03;
/// The name games and the desktop see. One name for every pad, so KWin keeps a single entry.
pub const NAME: &str = "Streetlight DualSense";
/// Where the host's controllers say they're connected. Viewers leave out controllers with it, so
/// a viewer on the host's computer doesn't send them back.
pub const PHYS_PREFIX: &str = "streetlight/";
/// Gyro readings older than this are dropped from later reports, so a stalled network can't
/// leave a game turning.
const MOTION_STALE: Duration = Duration::from_millis(100);

/// Whether this user may make uhid devices.
pub fn available() -> bool {
    std::fs::OpenOptions::new().read(true).write(true).open(UHID).is_ok()
}

/// What the game last asked of the controller.
#[derive(Debug, Default)]
pub struct Requests {
    /// Strong and weak motors, 0..=255
    pub motors: (u8, u8),
    pub light: Option<([u8; 3], u8)>,
}

pub struct VirtualDualSense {
    file: Arc<File>,
    report: InputReport,
    counter: u8,
    motion_at: Option<Instant>,
    /// The contact number each finger on the touchpad has, which goes up per touch
    contacts: [Option<u8>; 2],
    next_contact: u8,
    requests: Arc<Mutex<Requests>>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    mac: [u8; 6],
    inputs: Vec<PathBuf>,
}

fn event(kind: u32) -> Vec<u8> {
    let mut e = vec![0u8; EVENT_SIZE];
    e[..4].copy_from_slice(&kind.to_ne_bytes());
    e
}

fn put_str(buf: &mut [u8], s: &str) {
    let n = s.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&s.as_bytes()[..n]);
}

fn mac_text(mac: [u8; 6]) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

impl VirtualDualSense {
    pub fn new(id: u8, edge: bool) -> Result<Self> {
        Self::with_phys(id, edge, &format!("{PHYS_PREFIX}pad{id}"))
    }

    /// A controller that says it's connected at `phys`.
    pub fn with_phys(id: u8, edge: bool, phys: &str) -> Result<Self> {
        let file = Arc::new(std::fs::OpenOptions::new().read(true).write(true).open(UHID)
            .with_context(|| format!("open {UHID} (install packaging/60-streetlight-uinput.rules)"))?);
        // Locally administered, and different per process and pad: the kernel refuses a second
        // controller with an address it already has.
        let pid = std::process::id();
        let mac = [0x02, 0x53, (pid >> 8) as u8, pid as u8, edge as u8, id];
        let product = if edge { ds::PRODUCT_DUALSENSE_EDGE } else { ds::PRODUCT_DUALSENSE };
        let mut e = event(CREATE2);
        put_str(&mut e[4..132], NAME);
        put_str(&mut e[132..196], phys);
        put_str(&mut e[196..260], &mac_text(mac));
        e[260..262].copy_from_slice(&(ds::USB_DESCRIPTOR.len() as u16).to_ne_bytes());
        e[262..264].copy_from_slice(&BUS_USB.to_ne_bytes());
        e[264..268].copy_from_slice(&(ds::VENDOR_SONY as u32).to_ne_bytes());
        e[268..272].copy_from_slice(&(product as u32).to_ne_bytes());
        e[272..276].copy_from_slice(&0x0100u32.to_ne_bytes());
        e[280..280 + ds::USB_DESCRIPTOR.len()].copy_from_slice(ds::USB_DESCRIPTOR);
        (&*file).write_all(&e).context("create the DualSense")?;

        let requests = Arc::new(Mutex::new(Requests::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (file, requests, stop) = (file.clone(), requests.clone(), stop.clone());
            std::thread::Builder::new().name(format!("dualsense{id}")).spawn(move || answer(&file, mac, &requests, &stop))?
        };
        let mut pad = Self { file, report: InputReport::default(), counter: 0, motion_at: None, contacts: [None; 2], next_contact: 0,
            requests, stop, reader: Some(reader), mac, inputs: Vec::new() };
        pad.inputs = pad.wait_for_driver();
        tracing::info!("gamepad {id} is a {} ({} devices)", if edge { "DualSense Edge" } else { "DualSense" }, pad.inputs.len());
        for dir in &pad.inputs {
            if std::fs::read_to_string(dir.join("name")).is_ok_and(|n| n.trim_end().ends_with("Touchpad")) {
                keep_touchpad_from_desktop(dir);
            }
        }
        Ok(pad)
    }

    /// Waits until the kernel driver has made the controller's input devices, so the first
    /// report isn't lost. Returns their sysfs directories.
    fn wait_for_driver(&self) -> Vec<PathBuf> {
        let uniq = mac_text(self.mac);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let found = input_dirs(&uniq);
            if found.len() >= 3 || Instant::now() > deadline {
                if found.len() < 3 { tracing::warn!("the DualSense driver made {} of its 3 devices", found.len()); }
                return found;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn send(&mut self) -> Result<()> {
        if self.motion_at.is_some_and(|at| at.elapsed() > MOTION_STALE) {
            self.report.gyro = [0; 3];
            self.motion_at = None;
        }
        self.counter = self.counter.wrapping_add(1);
        let report = self.report.encode(self.counter);
        let mut e = event(INPUT2);
        e[4..6].copy_from_slice(&(report.len() as u16).to_ne_bytes());
        e[6..6 + report.len()].copy_from_slice(&report);
        (&*self.file).write_all(&e).context("send a DualSense report")
    }

    pub fn set_state(&mut self, state: &GamepadState) -> Result<()> {
        self.report.set_state(state);
        self.send()
    }

    pub fn motion(&mut self, m: &PadMotion) -> Result<()> {
        (self.report.gyro, self.report.accel) = ds::raw_motion(m.gyro, m.accel);
        // The report counts thirds of a microsecond.
        self.report.sensor_time = m.timestamp_us.wrapping_mul(3);
        self.motion_at = Some(Instant::now());
        self.send()
    }

    pub fn touchpad(&mut self, fingers: [Option<(u16, u16)>; 2]) -> Result<()> {
        let (w, h) = ds::TOUCHPAD_SIZE;
        for (i, finger) in fingers.iter().enumerate() {
            self.report.touch[i] = finger.map(|(x, y)| {
                let contact = *self.contacts[i].get_or_insert_with(|| {
                    self.next_contact = (self.next_contact + 1) & 0x7f;
                    self.next_contact
                });
                (contact, (x as u32 * (w as u32 - 1) / 65535) as u16, (y as u32 * (h as u32 - 1) / 65535) as u16)
            });
            if finger.is_none() { self.contacts[i] = None; }
        }
        self.send()
    }

    pub fn battery(&mut self, percent: u8, charging: bool) -> Result<()> {
        self.report.set_charge(percent, charging);
        self.send()
    }

    pub fn requests(&self) -> std::sync::MutexGuard<'_, Requests> {
        self.requests.lock().unwrap()
    }

    /// The kernel's input devices for it (sysfs), once its driver made them
    pub fn inputs(&self) -> &[PathBuf] { &self.inputs }

    /// Its hidraw node, which Steam reads
    pub fn hidraw(&self) -> Option<PathBuf> {
        let hid = self.inputs.first()?.parent()?.parent()?;
        let node = std::fs::read_dir(hid.join("hidraw")).ok()?.flatten().next()?.file_name();
        Some(Path::new("/dev").join(node))
    }

    /// Its touchpad's evdev name, such as event21
    pub fn touchpad_event(&self) -> Option<String> {
        self.inputs.iter().find(|dir| std::fs::read_to_string(dir.join("name")).is_ok_and(|n| n.trim_end().ends_with("Touchpad")))
            .and_then(|dir| event_name(dir))
    }
}

fn event_name(input: &Path) -> Option<String> {
    std::fs::read_dir(input).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).find(|n| n.starts_with("event"))
}

impl Drop for VirtualDualSense {
    fn drop(&mut self) {
        let _ = (&*self.file).write_all(&event(DESTROY));
        self.stop.store(true, Ordering::Release);
        if let Some(reader) = self.reader.take() { let _ = reader.join(); }
    }
}

/// The sysfs input directories the kernel made for the controller with this address.
fn input_dirs(uniq: &str) -> Vec<PathBuf> {
    let Ok(devices) = std::fs::read_dir("/sys/devices/virtual/misc/uhid") else { return Vec::new() };
    devices.flatten()
        .filter_map(|d| std::fs::read_dir(d.path().join("input")).ok())
        .flat_map(|inputs| inputs.flatten().map(|i| i.path()))
        .filter(|p| std::fs::read_to_string(p.join("uniq")).is_ok_and(|u| u.trim_end() == uniq))
        .collect()
}

/// The desktop would otherwise take the controller's touchpad for a laptop's and move the
/// host's pointer with it. Games read it directly, so they still get it.
fn keep_touchpad_from_desktop(input: &Path) {
    let Some(event) = event_name(input) else { return };
    let path = format!("/org/kde/KWin/InputDevice/{event}");
    for _ in 0..40 {
        let set = std::process::Command::new("busctl")
            .args(["--user", "--timeout=1", "set-property", "org.kde.KWin", &path, "org.kde.KWin.InputDevice", "enabled", "b", "false"])
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .status().is_ok_and(|s| s.success());
        if set {
            tracing::debug!("kept {event}, the DualSense touchpad, from moving the desktop pointer");
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    tracing::debug!("KWin has no {event}; nothing to keep the DualSense touchpad from");
}

/// Answers the kernel and Steam for as long as the controller exists: feature reports they ask
/// for (they wait up to five seconds on each), and the output reports games send.
fn answer(file: &File, mac: [u8; 6], requests: &Mutex<Requests>, stop: &AtomicBool) {
    let mut buf = vec![0u8; EVENT_SIZE];
    while !stop.load(Ordering::Acquire) {
        let mut fd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: the fd stays open for as long as `file` is borrowed.
        if unsafe { libc::poll(&mut fd, 1, 100) } <= 0 || fd.revents & libc::POLLIN == 0 { continue; }
        let n = match (&*file).read(&mut buf) {
            Ok(n) if n >= 4 => n,
            Ok(_) => continue,
            Err(error) => { tracing::debug!(%error, "read uhid"); std::thread::sleep(Duration::from_millis(50)); continue; }
        };
        let e = &buf[..n];
        let kind = u32::from_ne_bytes([e[0], e[1], e[2], e[3]]);
        let u32_at = |i: usize| u32::from_ne_bytes([e[i], e[i + 1], e[i + 2], e[i + 3]]);
        let reply = match kind {
            GET_REPORT if n >= 10 => {
                let (id, number) = (u32_at(4), e[8]);
                let data: Option<Vec<u8>> = match number {
                    ds::FEATURE_CALIBRATION => Some(ds::calibration_report().to_vec()),
                    ds::FEATURE_PAIRING => Some(ds::pairing_report(mac).to_vec()),
                    ds::FEATURE_FIRMWARE => Some(ds::FIRMWARE_REPORT.to_vec()),
                    _ => None,
                };
                let mut r = event(GET_REPORT_REPLY);
                r[4..8].copy_from_slice(&id.to_ne_bytes());
                match data {
                    Some(data) => {
                        r[10..12].copy_from_slice(&(data.len() as u16).to_ne_bytes());
                        r[12..12 + data.len()].copy_from_slice(&data);
                    }
                    None => {
                        tracing::debug!("DualSense feature report {number:#04x} isn't emulated");
                        r[8..10].copy_from_slice(&(libc::EIO as u16).to_ne_bytes());
                    }
                }
                Some(r)
            }
            SET_REPORT if n >= 8 => {
                let mut r = event(SET_REPORT_REPLY);
                r[4..8].copy_from_slice(&u32_at(4).to_ne_bytes());
                Some(r)
            }
            OUTPUT if n >= 4 + 4096 + 2 => {
                let size = usize::from(u16::from_ne_bytes([e[4 + 4096], e[4 + 4097]])).min(4096);
                if let Some(out) = OutputReport::decode(&e[4..4 + size]) {
                    let mut r = requests.lock().unwrap();
                    if let Some(motors) = out.motors { r.motors = motors; }
                    if out.lightbar.is_some() || out.player.is_some() {
                        let (rgb, player) = r.light.unwrap_or(([0; 3], 0));
                        r.light = Some((out.lightbar.unwrap_or(rgb), out.player.unwrap_or(player)));
                    }
                }
                None
            }
            _ => None,
        };
        if let Some(reply) = reply && let Err(error) = (&*file).write_all(&reply) {
            tracing::debug!(%error, "answer uhid");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::control::pad_buttons as pb;

    fn get_feature(file: &File, buf: &mut [u8]) -> usize {
        let request = (3u64 << 30) | ((buf.len() as u64) << 16) | ((b'H' as u64) << 8) | 0x07;
        // SAFETY: the kernel writes at most buf.len() bytes, which the request encodes.
        let n = unsafe { libc::ioctl(file.as_raw_fd(), request as _, buf.as_mut_ptr()) };
        assert!(n >= 0, "{}", std::io::Error::last_os_error());
        n as usize
    }

    /// Reads reports until one satisfies `done`.
    fn read_until(file: &File, done: impl Fn(&InputReport) -> bool) -> InputReport {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut buf = [0u8; 64];
        loop {
            assert!(Instant::now() < deadline, "no such report");
            let mut fd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: as above
            if unsafe { libc::poll(&mut fd, 1, 100) } <= 0 { continue; }
            let n = (&*file).read(&mut buf).unwrap();
            if let Some(report) = InputReport::decode(&buf[..n]) && done(&report) { return report; }
        }
    }

    /// Makes a DualSense on this computer and reads it back through hidraw, as Steam Input does,
    /// and writes to it as Steam does. Needs write access to /dev/uhid; it presses nothing that
    /// reaches the desktop, as KWin is told to ignore its touchpad first.
    #[test]
    #[ignore]
    fn steam_reads_what_the_viewer_sent_and_its_writes_come_back() {
        let mut pad = VirtualDualSense::with_phys(5, false, "streetlight-test/pad5").unwrap();
        assert_eq!(pad.inputs().len(), 3, "gamepad, motion sensors and touchpad");
        let touchpad = pad.touchpad_event().unwrap();
        let enabled = std::process::Command::new("busctl").args(["--user", "get-property", "org.kde.KWin",
            &format!("/org/kde/KWin/InputDevice/{touchpad}"), "org.kde.KWin.InputDevice", "enabled"]).output().unwrap();
        let enabled = String::from_utf8_lossy(&enabled.stdout).trim().to_owned();
        assert!(enabled == "b false" || enabled.is_empty(), "KWin would move the pointer with it: {enabled}");
        let file = std::fs::OpenOptions::new().read(true).write(true).open(pad.hidraw().unwrap()).unwrap();
        let mut feature = [0u8; 64];
        feature[0] = ds::FEATURE_CALIBRATION;
        let n = get_feature(&file, &mut feature);
        assert_eq!(&feature[..n], &ds::calibration_report()[..]);

        pad.set_state(&GamepadState { id: 5, buttons: pb::B | pb::DOWN | pb::TOUCHPAD, lx: -32768, ry: 32767, lt: 200, ..Default::default() }).unwrap();
        pad.motion(&PadMotion { id: 5, timestamp_us: 1_000_000, gyro: [0.0, 1.5, -0.5], accel: [0.0, 9.80665, 0.0] }).unwrap();
        pad.touchpad([Some((32768, 65535)), None]).unwrap();
        pad.battery(40, true).unwrap();
        let report = read_until(&file, |r| r.battery >> 4 == 1);
        assert_eq!(report.buttons, pb::B | pb::DOWN | pb::TOUCHPAD);
        assert_eq!((report.lx, report.lt), (-32767, 200));
        assert!(report.ry > 32000);
        let (gyro, accel) = ds::Calibration::parse(&feature[..n]).motion(report.gyro, report.accel);
        assert!((gyro[1] - 1.5).abs() < 0.01 && (gyro[2] + 0.5).abs() < 0.01 && (accel[1] - 9.80665).abs() < 0.01, "{gyro:?} {accel:?}");
        assert_eq!(report.sensor_time, 3_000_000);
        assert_eq!(report.touch[0].map(|(_, x, y)| (x, y)), Some((959, 1079)));
        assert_eq!(report.charge(), (45, true));

        // Steam's own writes: a light bar and motors
        let mut out = OutputReport { motors: Some((200, 50)), lightbar: Some([9, 8, 7]), player: Some(0x04) }.encode_usb();
        (&file).write_all(&out).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while pad.requests().light != Some(([9, 8, 7], 0x04)) || pad.requests().motors != (200, 50) {
            assert!(Instant::now() < deadline, "{:?}", pad.requests());
            std::thread::sleep(Duration::from_millis(10));
        }
        out = OutputReport { motors: Some((0, 0)), ..Default::default() }.encode_usb();
        (&file).write_all(&out).unwrap();
        while pad.requests().motors != (0, 0) {
            assert!(Instant::now() < deadline, "the motors never stopped");
            std::thread::sleep(Duration::from_millis(10));
        }
        let hid = pad.inputs()[0].parent().unwrap().parent().unwrap().to_path_buf();
        drop(pad);
        assert!(!hid.exists(), "the controller is gone with its owner");
    }
}
