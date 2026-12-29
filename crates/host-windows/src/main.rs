//! streetlight-host-windows: shares a signed-in Windows desktop and its games (HOST-4).
#[cfg(windows)] mod audio;
#[cfg(windows)] mod capture;
#[cfg(windows)] mod encode;
#[cfg(windows)] mod gamepad;
#[cfg(windows)] mod held;
#[cfg(windows)] mod host;
#[cfg(windows)] mod input;
#[cfg(windows)] mod platform;
#[cfg(windows)] mod steam;

#[cfg(windows)]
fn main() -> anyhow::Result<()> { host::main() }

#[cfg(not(windows))]
fn main() {
    eprintln!("streetlight-host-windows runs on Windows. On Linux, use streetlight-host.");
    std::process::exit(1);
}
