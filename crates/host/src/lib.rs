//! The Linux host: KWin and portal capture (`capture`, `video`), the VA-API encoder (`encode`),
//! PipeWire audio (`audio`) and uinput/libei input (`input`). The `streetlight-host` daemon and
//! other hosts (xv's Linux backend) use them as a library.
use streetlight_host_core::adaptive;
mod app;
pub mod hdr;
pub mod audio;
pub mod capture;
mod clipboard;
pub mod config;
pub mod desktop;
pub mod encode;
mod files;
pub mod gpu;
pub mod input;
pub use streetlight_host_core::media;
mod placement;
pub mod server;
pub mod setup;
pub mod video;
pub mod web;
