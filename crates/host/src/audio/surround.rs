//! A temporary surround sink (GAME-9), for a viewer that asks for more channels than the PC's
//! own sink has. PipeWire's loopback module makes a 5.1 or 7.1 `Audio/Sink` that becomes the
//! default while the stream lasts, so games open surround streams on it; its other end plays
//! into the PC's sink, downmixed, so the PC keeps its sound. The host captures the new sink.
//!
//! The module lives in the capture thread's PipeWire context, so it goes when the capture does,
//! even when the host dies. The PC's own default comes back when the capture stops.

use std::cell::RefCell;
use std::ffi::CString;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use pipewire as pw;
use streetlight_proto::audio::Layout;

/// The node games play into.
pub(super) const NODE: &str = "streetlight-surround";
/// WirePlumber's choice of default, the one a user sets in the desktop's sound settings.
const CONFIGURED: &str = "default.configured.audio.sink";
const JSON: &str = "Spa:String:JSON";

pub(super) struct VirtualSink {
    module: NonNull<pw::sys::pw_impl_module>,
    metadata: pw::metadata::Metadata,
    /// The PC's configured default before, to give back
    previous: Option<String>,
    mainloop: pw::main_loop::MainLoopRc,
    core: pw::core::CoreRc,
}

fn positions(layout: Layout) -> &'static str {
    match layout {
        Layout::Stereo => "[ FL FR ]",
        Layout::Surround51 => "[ FL FR FC LFE RL RR ]",
        Layout::Surround71 => "[ FL FR FC LFE RL RR SL SR ]",
    }
}

/// The loopback module's arguments: a sink in `layout`, played into `output`.
pub(super) fn module_args(layout: Layout, output: &str) -> String {
    let label = match layout {
        Layout::Stereo => "stereo",
        Layout::Surround51 => "5.1",
        Layout::Surround71 => "7.1",
    };
    let output = serde_json::to_string(output).unwrap_or_default();
    format!(
        "{{ node.description = \"Streetlight {label}\" audio.rate = 48000 audio.channels = {channels} \
         audio.position = {positions} \
         capture.props = {{ node.name = \"{NODE}\" media.class = \"Audio/Sink\" \
         node.description = \"Streetlight {label}\" }} \
         playback.props = {{ node.name = \"{NODE}.output\" target.object = {output} \
         node.dont-reconnect = true node.dont-fallback = true stream.dont-remix = false }} }}",
        channels = layout.channels(),
        positions = positions(layout),
    )
}

/// The default to give back: none rather than one of ours, left by a host that did not stop.
fn restorable(previous: Option<String>) -> Option<String> {
    previous.filter(|value| !value.contains(&format!("\"{NODE}\"")))
}

/// Runs the loop until PipeWire has answered everything sent so far, or half a second.
fn roundtrip(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) {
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

impl VirtualSink {
    /// Makes the sink, playing into `output` (the PC's sink now), and makes it the default.
    pub(super) fn start(
        mainloop: &pw::main_loop::MainLoopRc,
        context: &pw::context::ContextRc,
        core: &pw::core::CoreRc,
        layout: Layout,
        output: &str,
    ) -> Result<Self> {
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
        let listener = metadata
            .add_listener_local()
            .property(move |subject, key, _, value| {
                if subject == pw::core::PW_ID_CORE && key == Some(CONFIGURED) {
                    *seen.borrow_mut() = value.map(str::to_owned);
                }
                0
            })
            .register();
        roundtrip(mainloop, core);
        drop(listener);
        let previous = restorable(previous.take());

        let name = CString::new("libpipewire-module-loopback")?;
        let args = CString::new(module_args(layout, output))?;
        // SAFETY: the context outlives the module, which `Drop` destroys first.
        let module = unsafe {
            pw::sys::pw_context_load_module(context.as_raw_ptr(), name.as_ptr(), args.as_ptr(), std::ptr::null_mut())
        };
        let module = NonNull::new(module).context("PipeWire did not load its loopback module")?;
        metadata.set_property(pw::core::PW_ID_CORE, CONFIGURED, Some(JSON), Some(&format!("{{\"name\":\"{NODE}\"}}")));
        roundtrip(mainloop, core);
        tracing::info!("{} sink for the stream, played into {output}", layout.channels());
        Ok(Self { module, metadata, previous, mainloop: mainloop.clone(), core: core.clone() })
    }
}

impl Drop for VirtualSink {
    fn drop(&mut self) {
        let previous = self.previous.as_deref();
        self.metadata.set_property(pw::core::PW_ID_CORE, CONFIGURED, previous.map(|_| JSON), previous);
        roundtrip(&self.mainloop, &self.core);
        // SAFETY: loaded in `start` and destroyed only here.
        unsafe { pw::sys::pw_impl_module_destroy(self.module.as_ptr()) };
        roundtrip(&self.mainloop, &self.core);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sink_has_the_layouts_speakers_and_plays_into_the_pcs_sink() {
        let args = module_args(Layout::Surround71, "alsa_output.hdmi \"x\"");
        assert!(args.contains("audio.channels = 8 audio.position = [ FL FR FC LFE RL RR SL SR ]"), "{args}");
        assert!(args.contains("target.object = \"alsa_output.hdmi \\\"x\\\"\""), "{args}");
        assert!(args.contains("node.name = \"streetlight-surround\" media.class = \"Audio/Sink\""), "{args}");
        assert!(module_args(Layout::Surround51, "s").contains("audio.channels = 6 audio.position = [ FL FR FC LFE RL RR ]"));
    }

    #[test]
    fn a_default_left_by_a_host_that_did_not_stop_is_not_given_back() {
        assert_eq!(restorable(Some("{\"name\":\"alsa_output.hdmi\"}".into())).as_deref(), Some("{\"name\":\"alsa_output.hdmi\"}"));
        assert_eq!(restorable(Some("{\"name\":\"streetlight-surround\"}".into())), None);
        assert_eq!(restorable(None), None);
    }
}
