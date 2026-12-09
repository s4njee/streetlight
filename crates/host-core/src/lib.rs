//! Shared Streetlight host protocol and UDP media. No desktop or encoder SDKs.
pub mod adaptive;
pub mod chat;
pub mod control;
pub mod media;
pub mod storage;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod transfer;
#[cfg(feature = "desktop-ffi")]
mod desktop;
