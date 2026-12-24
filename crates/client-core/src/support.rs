//! The viewer's part of a support file (UX-4): versions, the last stream's numbers and the latest
//! events, without anything that names a person, a device or a place.
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::Stats;
pub use streetlight_proto::support::Recorder;

static LAST: Mutex<Option<Stats>> = Mutex::new(None);

pub(crate) fn start() { streetlight_proto::support::install(); }

pub(crate) fn note(stats: &Stats) { *LAST.lock().unwrap() = Some(stats.clone()); }

/// Everything here is safe to show to someone else. Keep it so: no names, addresses, keys or text
/// from either computer.
pub fn report() -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "system": format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        "last_stream": *LAST.lock().unwrap(),
        "events": streetlight_proto::support::log(),
    })
}
