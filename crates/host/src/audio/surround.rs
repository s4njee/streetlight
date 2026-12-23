//! A temporary surround sink (GAME-9), for a viewer that asks for more channels than the PC's
//! own sink has. PipeWire's loopback module makes a 5.1 or 7.1 `Audio/Sink` that becomes the
//! default while the stream lasts, so games open surround streams on it; its other end plays
//! into the PC's sink, downmixed, so the PC keeps its sound. The host captures the new sink.
//!
//! For private sound (DESK-9) the sink plays nowhere instead: a null sink, in stereo too.
//!
//! Either lives in the capture thread's PipeWire context, so it goes when the capture does, even
//! when the host dies. The PC's own default comes back when the capture stops ([`ChosenDefault`]).

use std::ffi::CString;
use std::ptr::NonNull;

use anyhow::{Context, Result};
use pipewire as pw;
use streetlight_proto::audio::Layout;

use super::default_node::{ChosenDefault, SINK, roundtrip};

/// The node games play into.
const NODE: &str = SINK.node;

/// What makes the sink.
enum Maker {
    Loopback(NonNull<pw::sys::pw_impl_module>),
    /// Goes when its proxy does
    Null(#[allow(dead_code)] pw::node::Node),
}

pub(super) struct VirtualSink {
    maker: Option<Maker>,
    /// Until this is dropped, which `Drop` does before the sink goes
    default: Option<ChosenDefault>,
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

impl VirtualSink {
    /// Makes the sink, playing into `output` (the PC's sink now) or nowhere, and makes it the default.
    pub(super) fn start(
        mainloop: &pw::main_loop::MainLoopRc,
        context: &pw::context::ContextRc,
        core: &pw::core::CoreRc,
        layout: Layout,
        output: Option<&str>,
    ) -> Result<Self> {
        let default = ChosenDefault::prepare(&SINK, mainloop, core)?;
        let maker = match output {
            Some(output) => {
                let name = CString::new("libpipewire-module-loopback")?;
                let args = CString::new(module_args(layout, output))?;
                // SAFETY: the context outlives the module, which `Drop` destroys first.
                let module = unsafe {
                    pw::sys::pw_context_load_module(context.as_raw_ptr(), name.as_ptr(), args.as_ptr(), std::ptr::null_mut())
                };
                Maker::Loopback(NonNull::new(module).context("PipeWire did not load its loopback module")?)
            }
            None => Maker::Null(core.create_object("adapter", &pw::properties::properties! {
                "factory.name" => "support.null-audio-sink",
                "node.name" => NODE,
                "node.description" => "Streetlight (sound on the viewer only)",
                "media.class" => "Audio/Sink",
                "audio.rate" => "48000",
                "audio.position" => positions(layout),
                "object.linger" => "false",
            }).context("PipeWire did not make a sink")?),
        };
        default.choose();
        tracing::info!("{} sink for the stream, played into {}", layout.channels(), output.unwrap_or("nothing at the PC"));
        Ok(Self { maker: Some(maker), default: Some(default), mainloop: mainloop.clone(), core: core.clone() })
    }
}

impl Drop for VirtualSink {
    fn drop(&mut self) {
        drop(self.default.take());
        match self.maker.take() {
            // SAFETY: loaded in `start` and destroyed only here.
            Some(Maker::Loopback(module)) => unsafe { pw::sys::pw_impl_module_destroy(module.as_ptr()) },
            null => drop(null),
        }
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
}
