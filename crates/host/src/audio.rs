//! Desktop audio: the PipeWire default-sink monitor, as Opus (5 ms frames, low delay) or as
//! interleaved 48 kHz PCM for hosts that encode it themselves (host-core's desktop service).

use std::thread;

use anyhow::{Context, Result};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;
use streetlight_proto::audio::{Layout, Speaker};

#[path = "audio/layout.rs"]
mod layout;
#[path = "audio/surround.rs"]
mod surround;
#[path = "audio/default_node.rs"]
mod default_node;
#[path = "audio/microphone.rs"]
mod microphone;
pub use microphone::Microphone;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// 5 ms @ 48 kHz.
pub const FRAME_SAMPLES: usize = 240;

pub struct AudioCapture {
    stop: Option<pw::channel::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

/// What the capture thread hands out.
enum Output {
    /// One Opus packet and the host monotonic µs it was encoded.
    Opus(Box<dyn FnMut(Vec<u8>, u64) + Send>),
    /// Interleaved PCM and the host monotonic µs.
    Pcm(Box<dyn FnMut(&[f32], u64) + Send>),
}

impl AudioCapture {
    /// Captures the default sink's monitor as 5 ms Opus packets.
    pub fn start(sink: impl FnMut(Vec<u8>, u64) + Send + 'static) -> Result<Self> {
        Self::start_with(Output::Opus(Box::new(sink)), Layout::Stereo, false, false)
    }

    /// Captures the default sink's monitor as interleaved stereo 48 kHz `f32` PCM, in chunks of at
    /// most 8192 samples (4096 frames).
    pub fn start_pcm(sink: impl FnMut(&[f32], u64) + Send + 'static) -> Result<Self> {
        Self::start_pcm_layout(Layout::Stereo, sink)
    }

    pub fn start_pcm_layout(layout: Layout, sink: impl FnMut(&[f32], u64) + Send + 'static) -> Result<Self> {
        Self::start_with(Output::Pcm(Box::new(sink)), layout, false, false)
    }

    /// Like [`Self::start_pcm_layout`], but when the PC's sink has fewer channels than `layout`
    /// and `virtual_sink` allows, games play into a temporary sink in `layout` instead (GAME-9).
    /// With `private`, they always do, and nothing plays at the PC (DESK-9): when that can't be
    /// had, this fails rather than play there.
    pub fn start_pcm_surround(layout: Layout, virtual_sink: bool, private: bool, sink: impl FnMut(&[f32], u64) + Send + 'static) -> Result<Self> {
        Self::start_with(Output::Pcm(Box::new(sink)), layout, virtual_sink, private)
    }

    /// For a host's start: gives the PC its default output and input back if the last host died with ours.
    pub fn recover_default() {
        for node in [&default_node::SINK, &default_node::SOURCE] {
            if let Err(error) = node.recover() {
                tracing::warn!("could not give the PC its default sound {} back: {error:#}", node.what);
            }
        }
    }

    pub fn default_channels() -> u8 {
        layout::default_sink().map_or(2, |sink| sink.layout.channels())
    }

    /// The most channels a stream can have: 7.1 when a temporary sink can make up for the PC's.
    pub fn capacity(virtual_sink: bool) -> u8 {
        if virtual_sink { Layout::Surround71.channels() } else { Self::default_channels() }
    }

    fn start_with(output: Output, layout: Layout, virtual_sink: bool, private: bool) -> Result<Self> {
        let (stop_tx, stop_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let thread = thread::Builder::new().name("audio".into()).spawn(move || {
            if let Err(e) = run(stop_rx, output, layout, virtual_sink, private, &ready_tx) {
                let _ = ready_tx.send(Err(e));
            }
        })?;
        ready_rx.recv().context("audio thread died")??;
        Ok(Self { stop: Some(stop_tx), thread: Some(thread) })
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Ud {
    output: Output,
    enc: opus::Encoder,
    pcm: Vec<f32>,
    out: Vec<u8>,
}

fn run(stop: pw::channel::Receiver<()>, output: Output, layout: Layout, virtual_sink: bool, private: bool, ready: &std::sync::mpsc::Sender<Result<()>>) -> Result<()> {
    let channels = usize::from(layout.channels());
    let pc_sink = layout::default_sink_named();
    let pc_channels = pc_sink.as_ref().and_then(|(_, sink)| *sink).map_or(2, |sink| sink.layout.channels());
    let surround_for = pc_sink.as_ref().filter(|_| virtual_sink && layout.channels() > pc_channels).map(|(name, _)| name.clone());
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let surround = if private {
        Some(surround::VirtualSink::start(&mainloop, &context, &core, layout, None)
            .context("the sound can't be kept from the PC's speakers")?)
    } else {
        surround_for.and_then(|pc| {
            surround::VirtualSink::start(&mainloop, &context, &core, layout, Some(&pc))
                .inspect_err(|e| tracing::warn!("no surround sink, capturing the PC's own: {e:#}"))
                .ok()
        })
    };
    let side_surround = surround.is_none() && layout == Layout::Surround51
        && pc_sink.as_ref().and_then(|(_, sink)| *sink).is_some_and(|sink| sink.side_surround);
    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Game",
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        *pw::keys::NODE_LATENCY => "240/48000",
    };
    if surround.is_some() {
        props.insert(*pw::keys::TARGET_OBJECT, default_node::SINK.node);
    }
    let stream = pw::stream::StreamRc::new(core.clone(), "streetlight-audio", props)?;
    let ml = mainloop.clone();
    let _s = stop.attach(mainloop.loop_(), move |_| ml.quit());

    let mut enc = opus::Encoder::new(SAMPLE_RATE, opus::Channels::Stereo, opus::Application::LowDelay)?;
    enc.set_bitrate(opus::Bitrate::Bits(256_000))?;
    let ud = Ud { output, enc, pcm: Vec::with_capacity(FRAME_SAMPLES * channels * 4), out: vec![0; 4000] };

    let _listener = stream
        .add_local_listener_with_user_data(ud)
        .process(move |stream, ud| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let d = &mut datas[0];
            let offset = d.chunk().offset() as usize;
            let size = d.chunk().size() as usize;
            let Some(bytes) = d.data() else { return };
            let Some(bytes) = bytes.get(offset..offset.saturating_add(size).min(bytes.len())) else { return };
            let bytes = &bytes[..bytes.len() / (4 * channels) * (4 * channels)];
            ud.pcm.extend(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
            match &mut ud.output {
                Output::Pcm(sink) => {
                    let now = streetlight_proto::now_us();
                    let whole = ud.pcm.len() / channels * channels;
                    for chunk in ud.pcm[..whole].chunks(4096 * channels) { sink(chunk, now); }
                    ud.pcm.drain(..whole);
                }
                Output::Opus(sink) => {
                    let frame = FRAME_SAMPLES * CHANNELS;
                    let mut off = 0;
                    while ud.pcm.len() - off >= frame {
                        match ud.enc.encode_float(&ud.pcm[off..off + frame], &mut ud.out) {
                            Ok(n) => sink(ud.out[..n].to_vec(), streetlight_proto::now_us()),
                            Err(e) => tracing::debug!("opus: {e}"),
                        }
                        off += frame;
                    }
                    ud.pcm.drain(..off);
                }
            }
        })
        .register()?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(channels as u32);
    let mut pos = [0; spa::param::audio::MAX_CHANNELS];
    for (pos, &speaker) in pos.iter_mut().zip(layout.speakers()) {
        use spa::sys::*;
        *pos = match speaker {
            Speaker::FrontLeft => SPA_AUDIO_CHANNEL_FL,
            Speaker::FrontRight => SPA_AUDIO_CHANNEL_FR,
            Speaker::Center => SPA_AUDIO_CHANNEL_FC,
            Speaker::Lfe => SPA_AUDIO_CHANNEL_LFE,
            Speaker::RearLeft if side_surround => SPA_AUDIO_CHANNEL_SL,
            Speaker::RearRight if side_surround => SPA_AUDIO_CHANNEL_SR,
            Speaker::RearLeft => SPA_AUDIO_CHANNEL_RL,
            Speaker::RearRight => SPA_AUDIO_CHANNEL_RR,
            Speaker::SideLeft => SPA_AUDIO_CHANNEL_SL,
            Speaker::SideRight => SPA_AUDIO_CHANNEL_SR,
        };
    }
    info.set_position(pos);
    let obj = pw::spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &pw::spa::pod::Value::Object(obj))
        .unwrap()
        .0
        .into_inner();
    let mut params = [Pod::from_bytes(&bytes).unwrap()];
    stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    let _ = ready.send(Ok(()));
    mainloop.run();
    // Give the PC its default back while the loop is still here to say so.
    let _ = stream.disconnect();
    drop(surround);
    Ok(())
}
