//! Plays a viewer's DualSense for scripts/dualsense.sh: a uhid controller the kernel driver runs,
//! held at A and up on the d-pad with the left stick half right, turning at one radian per second
//! about its y axis (yaw) at 250 reports a second, at 40% charge. It prints what is written to it,
//! which is what the viewer passes on from the host's games: `LIGHT r g b player` and
//! `MOTORS strong weak`. It touches nothing else, and doesn't use its touchpad.
//! `cargo run --release -p streetlight-host --example fake_dualsense -- SECONDS`

use std::time::{Duration, Instant};

use streetlight_host::input::dualsense::VirtualDualSense;
use streetlight_proto::control::{GamepadState, PadMotion, pad_buttons as pb};

fn main() -> anyhow::Result<()> {
    let seconds: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(30);
    let mut pad = VirtualDualSense::with_phys(0, false, "fake-viewer/pad0")?;
    println!("READY {}", pad.hidraw().map(|p| p.display().to_string()).unwrap_or_default());
    pad.battery(40, false)?;
    let start = Instant::now();
    let (mut light, mut motors) = (None, (0, 0));
    while start.elapsed() < Duration::from_secs(seconds) {
        pad.set_state(&GamepadState { id: 0, buttons: pb::A | pb::UP, lx: 16384, ..Default::default() })?;
        pad.motion(&PadMotion { id: 0, timestamp_us: start.elapsed().as_micros() as u32, gyro: [0.0, 1.0, 0.0], accel: [0.0, 9.80665, 0.0] })?;
        let requests = pad.requests();
        if requests.light != light {
            light = requests.light;
            if let Some(([r, g, b], player)) = light { println!("LIGHT {r} {g} {b} {player}"); }
        }
        if requests.motors != motors {
            motors = requests.motors;
            println!("MOTORS {} {}", motors.0, motors.1);
        }
        drop(requests);
        std::thread::sleep(Duration::from_millis(4));
    }
    Ok(())
}
