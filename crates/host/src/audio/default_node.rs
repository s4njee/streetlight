//! The PC's default sound output and input, taken for a stream and given back. A note on disk lets
//! the next host give it back when this one died ([`DefaultNode::recover`]): WirePlumber remembers
//! the choice, and would go back to our node with the next stream.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use pipewire as pw;

const JSON: &str = "Spa:String:JSON";

pub(super) struct DefaultNode {
    /// For messages: output or input
    pub(super) what: &'static str,
    /// WirePlumber's choice of default, the one a user sets in the desktop's sound settings
    key: &'static str,
    /// Our node
    pub(super) node: &'static str,
    file: &'static str,
}

/// The node games play into
pub(super) const SINK: DefaultNode = DefaultNode { what: "output", key: "default.configured.audio.sink", node: "streetlight-surround", file: "default-sink.json" };
/// The node games record from (GAME-10)
pub(super) const SOURCE: DefaultNode = DefaultNode { what: "input", key: "default.configured.audio.source", node: "streetlight-microphone", file: "default-source.json" };

/// Runs the loop until PipeWire has answered everything sent so far, or half a second.
pub(super) fn roundtrip(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) {
    let Ok(seq) = core.sync(0) else { return };
    let done = mainloop.clone();
    let _listener = core
        .add_listener_local()
        .done(move |id, at| {
            if id == pw::core::PW_ID_CORE && at == seq {
                done.quit();
            }
        })
        .register();
    let late = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| late.quit());
    if timer.update_timer(Some(Duration::from_millis(500)), None).into_result().is_ok() {
        mainloop.run();
    }
}

impl DefaultNode {
    /// The default to give back: none rather than ours, left by a host that did not stop.
    fn restorable(&self, previous: Option<String>) -> Option<String> {
        previous.filter(|value| !value.contains(&format!("\"{}\"", self.node)))
    }

    /// The PC's default-device metadata, and the default chosen in it.
    fn configured(&self, mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> Result<(pw::metadata::Metadata, Option<String>)> {
        let registry = core.get_registry_rc()?;
        let found = Rc::new(RefCell::new(None::<pw::metadata::Metadata>));
        let weak = registry.downgrade();
        let bound = found.clone();
        let _globals = registry
            .add_listener_local()
            .global(move |object| {
                let named_default = object.props.and_then(|props| props.get("metadata.name")) == Some("default");
                if object.type_ == pw::types::ObjectType::Metadata && named_default
                    && let Some(registry) = weak.upgrade()
                    && let Ok(metadata) = registry.bind::<pw::metadata::Metadata, _>(object)
                {
                    *bound.borrow_mut() = Some(metadata);
                }
            })
            .register();
        roundtrip(mainloop, core);
        let metadata = found.borrow_mut().take().context("no default-device metadata: is WirePlumber running?")?;
        let previous = Rc::new(RefCell::new(None::<String>));
        let seen = previous.clone();
        let wanted = self.key;
        let listener = metadata
            .add_listener_local()
            .property(move |subject, key, _, value| {
                if subject == pw::core::PW_ID_CORE && key == Some(wanted) {
                    *seen.borrow_mut() = value.map(str::to_owned);
                }
                0
            })
            .register();
        roundtrip(mainloop, core);
        drop(listener);
        let previous = previous.take();
        Ok((metadata, previous))
    }

    fn note_path(&self) -> std::path::PathBuf { crate::config::config_dir().join(self.file) }

    /// Writes down the default to give back (null when none was chosen).
    fn note(&self, previous: Option<&str>) -> Result<()> {
        let path = self.note_path();
        std::fs::create_dir_all(path.parent().context("no folder")?)?;
        Ok(std::fs::write(path, serde_json::to_vec(&previous)?)?)
    }

    fn set(&self, metadata: &pw::metadata::Metadata, value: Option<&str>) {
        metadata.set_property(pw::core::PW_ID_CORE, self.key, value.map(|_| JSON), value);
    }

    /// Gives the PC its default back when a host died before it could. For a host's start, before
    /// any stream. A default chosen since then stays.
    pub(super) fn recover(&self) -> Result<()> {
        let path = self.note_path();
        let Ok(bytes) = std::fs::read(&path) else { return Ok(()) };
        let previous = self.restorable(serde_json::from_slice(&bytes).unwrap_or_default());
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let (metadata, now) = self.configured(&mainloop, &core)?;
        if now.is_some() && self.restorable(now).is_none() {
            self.set(&metadata, previous.as_deref());
            roundtrip(&mainloop, &core);
            tracing::info!("gave the PC its default sound {} back after a host that did not stop", self.what);
        }
        Ok(std::fs::remove_file(path)?)
    }
}

/// The PC's default while ours stands in for it; dropping this gives it back.
pub(super) struct ChosenDefault {
    which: &'static DefaultNode,
    metadata: pw::metadata::Metadata,
    /// The PC's configured default before, to give back
    previous: Option<String>,
    chosen: Cell<bool>,
    mainloop: pw::main_loop::MainLoopRc,
    core: pw::core::CoreRc,
}

impl ChosenDefault {
    /// Reads the default as it is, without changing it.
    pub(super) fn prepare(which: &'static DefaultNode, mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) -> Result<Self> {
        let (metadata, previous) = which.configured(mainloop, core)?;
        Ok(Self { which, metadata, previous: which.restorable(previous), chosen: Cell::new(false), mainloop: mainloop.clone(), core: core.clone() })
    }

    /// Makes our node, which exists by now, the default.
    pub(super) fn choose(&self) {
        // Before the default changes: a host that dies right after can still give it back.
        if let Err(error) = self.which.note(self.previous.as_deref()) {
            tracing::warn!("a crash could leave the PC's default sound {} changed: {error:#}", self.which.what);
        }
        self.chosen.set(true);
        self.which.set(&self.metadata, Some(&format!("{{\"name\":\"{}\"}}", self.which.node)));
        roundtrip(&self.mainloop, &self.core);
    }
}

impl Drop for ChosenDefault {
    fn drop(&mut self) {
        if !self.chosen.get() { return; }
        self.which.set(&self.metadata, self.previous.as_deref());
        roundtrip(&self.mainloop, &self.core);
        let _ = std::fs::remove_file(self.which.note_path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_left_by_a_host_that_did_not_stop_is_not_given_back() {
        assert_eq!(SINK.restorable(Some("{\"name\":\"alsa_output.hdmi\"}".into())).as_deref(), Some("{\"name\":\"alsa_output.hdmi\"}"));
        assert_eq!(SINK.restorable(Some("{\"name\":\"streetlight-surround\"}".into())), None);
        assert_eq!(SOURCE.restorable(Some("{\"name\":\"streetlight-microphone\"}".into())), None);
        assert_eq!(SINK.restorable(None), None);
    }
}
