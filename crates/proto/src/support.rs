//! What the program did lately, for a support file (UX-4). Nothing private can get into it: an
//! event keeps the place in the source that logged it, and its numbers and yes-or-no fields. The
//! message itself, and any text, may name a device, an address or a file, so neither is kept.
use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

const KEPT: usize = 400;
static LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Keeps events for [`log`]. Add it to the program's subscriber, or call [`install`].
pub struct Recorder;

impl<S: tracing::Subscriber> Layer<S> for Recorder {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        let about = event.metadata();
        if *about.level() > tracing::Level::INFO || !about.target().starts_with("streetlight") { return; }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() % 86_400;
        let mut line = format!("{:02}:{:02}:{:02} UTC {} {}:{}", now / 3600, now / 60 % 60, now % 60, about.level(),
            about.file().unwrap_or("?").replace('\\', "/"), about.line().unwrap_or(0));
        event.record(&mut Numbers(&mut line));
        let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
        if log.len() == KEPT { log.pop_front(); }
        log.push_back(line);
    }
}

struct Numbers<'a>(&'a mut String);

impl Numbers<'_> {
    fn add(&mut self, field: &Field, value: impl std::fmt::Display) {
        const SECRET: [&str; 6] = ["pin", "key", "token", "secret", "addr", "port"];
        if !SECRET.iter().any(|word| field.name().contains(word)) { let _ = write!(self.0, " {}={value}", field.name()); }
    }
}

impl Visit for Numbers<'_> {
    fn record_u64(&mut self, field: &Field, value: u64) { self.add(field, value); }
    fn record_i64(&mut self, field: &Field, value: i64) { self.add(field, value); }
    fn record_f64(&mut self, field: &Field, value: f64) { self.add(field, value); }
    fn record_bool(&mut self, field: &Field, value: bool) { self.add(field, value); }
    fn record_str(&mut self, _: &Field, _: &str) {}
    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

/// Starts keeping events in a program that has no subscriber of its own, such as the apps.
pub fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| { let _ = tracing_subscriber::registry().with(Recorder).try_init(); });
}

/// The latest events, oldest first.
pub fn log() -> Vec<String> { LOG.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect() }

#[cfg(test)]
mod tests {
    #[test]
    fn text_never_gets_in() {
        use tracing_subscriber::layer::SubscriberExt;
        let subscriber = tracing_subscriber::registry().with(super::Recorder);
        tracing::subscriber::with_default(subscriber, || {
            let error = anyhow::anyhow!("no route to 192.168.1.77");
            tracing::info!(frames = 12, live = true, pin = 4321, key_id = 99, peer = "Dana's iPad", ?error, "paired with {} at {}", "Dana's iPad", "192.168.1.77");
            tracing::debug!(frames = 5555, "too fine");
        });
        let log = super::log().join("\n");
        assert!(log.contains("crates/proto/src/support.rs:") && log.contains("frames=12") && log.contains("live=true"), "{log}");
        for private in ["Dana", "192.168", "4321", "99", "paired", "route", "5555"] { assert!(!log.contains(private), "{private} in {log}"); }
    }
}
