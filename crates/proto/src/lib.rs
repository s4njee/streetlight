//! Streetlight wire protocol, shared by host and clients.

pub mod control;
pub mod audio;
pub mod video_caps;
pub mod hdr;
pub mod invite;
pub mod cursor;
pub mod crypto;
pub mod display_layout;
pub mod dualsense;
pub mod fec;
pub mod media;
#[cfg(feature = "net")]
pub mod net;
pub mod pair;
pub mod routes;
#[cfg(feature = "support")]
pub mod support;
pub mod transfer;
#[cfg(feature = "net")]
pub mod wake;

/// Microseconds on CLOCK_MONOTONIC (host timestamps in media packets).
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub fn now_us() -> u64 {
    let mut ts = [0i64; 2];
    // SAFETY: clock_gettime writes a timespec (two longs on 64-bit targets).
    unsafe extern "C" {
        fn clock_gettime(clk: i32, ts: *mut [i64; 2]) -> i32;
    }
    unsafe {
        clock_gettime(1, &mut ts);
        let [s, ns] = ts;
        (s as u64) * 1_000_000 + (ns as u64) / 1000
    }
}

/// A process-local monotonic epoch. The viewer estimates its offset via QUIC pings.
#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
pub fn now_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}
