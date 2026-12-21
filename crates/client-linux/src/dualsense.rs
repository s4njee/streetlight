//! DualSense controllers read through their hidraw nodes, which carry what the kernel's evdev
//! devices split three ways or leave out: motion, touchpad, battery and an Edge's paddles. Each
//! controller gets a thread that forwards every report as it arrives, so the host's games get
//! the gyro at the controller's own rate. Steam's udev rules let the seat's user open them.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use streetlight_client_core::{Client, GamepadLight, GamepadRumble, InputEvent};
use streetlight_proto::control::{PadKind, PadMotion};
use streetlight_proto::dualsense::{self as ds, Calibration, InputReport, OutputReport};

/// A DualSense found in sysfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub node: PathBuf,
    pub bluetooth: bool,
    pub edge: bool,
}

/// DualSenses on this computer. Leaves out the ones a Streetlight host made, which the viewer
/// would otherwise send back to a host on the same computer.
pub fn find() -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir("/sys/class/hidraw") else { return Vec::new() };
    let mut found: Vec<Found> = entries.flatten().filter_map(|entry| {
        let uevent = std::fs::read_to_string(entry.path().join("device/uevent")).ok()?;
        let field = |key: &str| uevent.lines().find_map(|l| l.strip_prefix(key).map(str::to_owned));
        // The host's own (its input::dualsense::PHYS_PREFIX)
        if field("HID_PHYS=").is_some_and(|phys| phys.starts_with("streetlight/")) { return None; }
        let id = field("HID_ID=")?;
        let mut parts = id.split(':').map(|p| u32::from_str_radix(p, 16).ok());
        let (bus, vendor, product) = (parts.next()??, parts.next()??, parts.next()??);
        let dualsense = vendor == u32::from(ds::VENDOR_SONY)
            && [ds::PRODUCT_DUALSENSE, ds::PRODUCT_DUALSENSE_EDGE].map(u32::from).contains(&product);
        (dualsense && matches!(bus, 0x03 | 0x05)).then(|| Found {
            node: Path::new("/dev").join(entry.file_name()),
            bluetooth: bus == 0x05,
            edge: product == u32::from(ds::PRODUCT_DUALSENSE_EDGE),
        })
    }).collect();
    found.sort_by(|a, b| a.node.cmp(&b.node));
    found
}

/// HIDIOCGFEATURE for a buffer of `len` bytes
fn get_feature(file: &File, buf: &mut [u8]) -> std::io::Result<usize> {
    let request = (3u64 << 30) | ((buf.len() as u64) << 16) | ((b'H' as u64) << 8) | 0x07;
    // SAFETY: the kernel writes at most buf.len() bytes, which the request encodes.
    let n = unsafe { libc::ioctl(file.as_raw_fd(), request as _, buf.as_mut_ptr()) };
    if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
}

/// The part of a controller that host feedback is written to.
pub struct Output {
    file: Arc<File>,
    bluetooth: bool,
    /// When the host's last rumble command runs out
    rumble_until: Mutex<Option<Instant>>,
}

impl Output {
    fn write(&self, report: OutputReport) {
        let result = if self.bluetooth { (&*self.file).write_all(&report.encode_bt()) } else { (&*self.file).write_all(&report.encode_usb()) };
        if let Err(error) = result { tracing::debug!(%error, "write to a DualSense"); }
    }

    pub fn light(&self, light: &GamepadLight) {
        self.write(OutputReport { lightbar: Some(light.rgb), player: Some(light.player), ..Default::default() });
    }

    pub fn rumble(&self, command: &GamepadRumble) {
        let on = command.duration_ms > 0 && (command.low, command.high) != (0, 0);
        *self.rumble_until.lock().unwrap() = on.then(|| Instant::now() + Duration::from_millis(command.duration_ms.into()));
        let level = |v: u16| if on { (v >> 8) as u8 } else { 0 };
        self.write(OutputReport { motors: Some((level(command.low), level(command.high))), ..Default::default() });
    }

    /// Stops the motors once the last command ran out without a renewal.
    pub fn expire(&self) {
        let mut until = self.rumble_until.lock().unwrap();
        if until.is_some_and(|at| Instant::now() >= at) {
            *until = None;
            drop(until);
            self.write(OutputReport { motors: Some((0, 0)), ..Default::default() });
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if self.rumble_until.get_mut().unwrap().is_some() {
            self.write(OutputReport { motors: Some((0, 0)), ..Default::default() });
        }
    }
}

/// What one report changed, as events for the host.
#[derive(Debug, Default)]
pub struct Tracker {
    last: Option<InputReport>,
}

impl Tracker {
    pub fn events(&mut self, id: u8, kind: PadKind, report: &InputReport, calibration: &Calibration) -> Vec<InputEvent> {
        let (gyro, accel) = calibration.motion(report.gyro, report.accel);
        let mut events = vec![InputEvent::PadMotion(PadMotion { id, timestamp_us: report.sensor_time / 3, gyro, accel })];
        let last = self.last.replace(*report);
        if last.is_none_or(|l| l.state(id) != report.state(id)) {
            events.push(InputEvent::PadState { kind, state: report.state(id) });
        }
        let (w, h) = ds::TOUCHPAD_SIZE;
        let touch = |r: &InputReport| r.touch.map(|f| f.map(|(_, x, y)| ((x as u32 * 65535 / (w as u32 - 1)).min(65535) as u16,
            (y as u32 * 65535 / (h as u32 - 1)).min(65535) as u16)));
        if last.is_none_or(|l| touch(&l) != touch(report)) {
            events.push(InputEvent::PadTouchpad { id, fingers: touch(report) });
        }
        if last.is_none_or(|l| l.charge() != report.charge()) {
            let (percent, charging) = report.charge();
            events.push(InputEvent::PadBattery { id, percent, charging });
        }
        events
    }
}

/// Opens a controller and forwards its reports as pad `id` until `stop`, the client going
/// away, or the controller being unplugged; then reports it gone. Returns where feedback goes.
pub fn spawn(found: &Found, id: u8, client: Weak<Client>, stop: Arc<AtomicBool>, gone: impl FnOnce() + Send + 'static) -> std::io::Result<Arc<Output>> {
    let file = Arc::new(std::fs::OpenOptions::new().read(true).write(true).open(&found.node)?);
    let mut feature = [0u8; 64];
    feature[0] = ds::FEATURE_CALIBRATION;
    // Asking for it also switches a Bluetooth controller to its full reports.
    let calibration = match get_feature(&file, &mut feature) {
        Ok(n) => Calibration::parse(&feature[..n]),
        Err(error) => { tracing::warn!(%error, "read a DualSense's calibration"); Calibration::default() }
    };
    let kind = if found.edge { PadKind::DualSenseEdge } else { PadKind::DualSense };
    let output = Arc::new(Output { file: file.clone(), bluetooth: found.bluetooth, rumble_until: Mutex::new(None) });
    tracing::info!("gamepad {id} is a {kind:?} on {}{}", found.node.display(), if found.bluetooth { " (Bluetooth)" } else { "" });
    std::thread::Builder::new().name(format!("dualsense{id}")).spawn(move || {
        let mut tracker = Tracker::default();
        let mut buf = [0u8; 128];
        while !stop.load(Ordering::Relaxed) {
            let mut fd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: the fd stays open for as long as `file` lives.
            let ready = unsafe { libc::poll(&mut fd, 1, 100) };
            if ready < 0 || fd.revents & (libc::POLLERR | libc::POLLHUP) != 0 { break; }
            if ready == 0 { continue; }
            let n = match (&*file).read(&mut buf) {
                Ok(n) => n,
                Err(error) => { tracing::debug!(%error, "read a DualSense"); break; }
            };
            let Some(report) = InputReport::decode(&buf[..n]) else { continue };
            let Some(client) = client.upgrade() else { return };
            for event in tracker.events(id, kind, &report, &calibration) { client.send_input(event); }
        }
        if let Some(client) = client.upgrade() { client.send_input(InputEvent::GamepadDisconnected { id }); }
        gone();
    })?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::control::{GamepadState, pad_buttons as pb};

    #[test]
    fn reports_become_motion_every_time_and_the_rest_on_change() {
        let mut tracker = Tracker::default();
        let calibration = Calibration::parse(&ds::calibration_report());
        let mut report = InputReport::default();
        report.set_state(&GamepadState { id: 0, buttons: pb::A, ..Default::default() });
        report.gyro = ds::raw_motion([1.0, 0.0, 0.0], [0.0; 3]).0;
        report.sensor_time = 3000;
        report.touch = [Some((1, 1919, 0)), None];
        let first = tracker.events(2, PadKind::DualSense, &report, &calibration);
        assert!(matches!(first[0], InputEvent::PadMotion(PadMotion { id: 2, timestamp_us: 1000, gyro, .. }) if (gyro[0] - 1.0).abs() < 0.01));
        assert!(matches!(first[1], InputEvent::PadState { kind: PadKind::DualSense, state } if state.buttons == pb::A && state.id == 2));
        assert!(matches!(first[2], InputEvent::PadTouchpad { id: 2, fingers: [Some((65535, 0)), None] }));
        assert!(matches!(first[3], InputEvent::PadBattery { id: 2, percent: 100, charging: false }));
        assert_eq!(tracker.events(2, PadKind::DualSense, &report, &calibration).len(), 1, "an unchanged report is only motion");
        report.touch = [None; 2];
        report.set_charge(30, true);
        let next = tracker.events(2, PadKind::DualSense, &report, &calibration);
        assert!(matches!(next[1], InputEvent::PadTouchpad { fingers: [None, None], .. }));
        assert!(matches!(next[2], InputEvent::PadBattery { percent: 35, charging: true, .. }));
    }
}
