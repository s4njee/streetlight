//! Host services, shared with in-process integration tests.
use streetlight_host_core::adaptive;
mod app;
pub mod hdr;
mod audio;
pub mod capture;
mod clipboard;
pub mod config;
pub mod encode;
mod files;
mod gpu;
pub mod input;
pub use streetlight_host_core::media;
mod placement;
pub mod server;
pub mod video;
pub mod web;
