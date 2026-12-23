//! The viewer's microphone on the PC (GAME-10): a PipeWire source that games and calls record
//! from. It's the PC's default input while the microphone is on, and the PC's own comes back after,
//! as with the temporary sinks beside it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;

use super::default_node::{ChosenDefault, SOURCE};

const RATE: usize = super::SAMPLE_RATE as usize;
/// Sound kept waiting, against packets that come unevenly: 30 ms
const READY: usize = RATE * 30 / 1000;
/// More than this is delay: 100 ms
const MOST: usize = RATE / 10;

/// The sound on its way from the viewer to whatever records
#[derive(Default)]
struct Waiting {
    samples: VecDeque<f32>,
    /// Enough has come to play without a gap
    ready: bool,
}

impl Waiting {
    fn push(&mut self, samples: &[f32]) {
        self.samples.extend(samples);
        if self.samples.len() > MOST { self.samples.drain(..self.samples.len() - READY); }
    }

    fn pull(&mut self, out: &mut [f32]) {
        self.ready |= self.samples.len() >= READY.max(out.len());
        if !self.ready { return out.fill(0.0); }
        for sample in out {
            *sample = self.samples.pop_front().unwrap_or_else(|| {
                self.ready = false;
                0.0
            });
        }
    }
}

pub struct Microphone {
    waiting: Arc<Mutex<Waiting>>,
    stop: Option<pw::channel::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Microphone {
    /// Makes the source, named for `viewer`, and the PC's default input.
    pub fn start(viewer: &str) -> Result<Self> {
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        let (stop, stopped) = pw::channel::channel::<()>();
        let (ready, started) = std::sync::mpsc::channel::<Result<()>>();
        let (sound, description) = (waiting.clone(), format!("{viewer} (Streetlight microphone)"));
        let thread = thread::Builder::new().name("microphone".into()).spawn(move || {
            if let Err(error) = run(stopped, sound, &description, &ready) { let _ = ready.send(Err(error)); }
        })?;
        started.recv().context("the microphone's thread died")??;
        Ok(Self { waiting, stop: Some(stop), thread: Some(thread) })
    }

    /// Mono, 48 kHz
    pub fn push(&self, samples: &[f32]) { self.waiting.lock().unwrap().push(samples); }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() { let _ = stop.send(()); }
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

fn run(stop: pw::channel::Receiver<()>, sound: Arc<Mutex<Waiting>>, description: &str, ready: &std::sync::mpsc::Sender<Result<()>>) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let default = ChosenDefault::prepare(&SOURCE, &mainloop, &core)?;
    let quit = mainloop.clone();
    let _stop = stop.attach(mainloop.loop_(), move |_| quit.quit());
    let stream = pw::stream::StreamRc::new(core.clone(), "streetlight-microphone", pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CLASS => "Audio/Source",
        *pw::keys::NODE_NAME => SOURCE.node,
        *pw::keys::NODE_DESCRIPTION => description,
        *pw::keys::NODE_LATENCY => "240/48000",
        "node.virtual" => "true",
        "audio.position" => "[ MONO ]",
    })?;
    let _listener = stream.add_local_listener_with_user_data((sound, vec![0f32; 0]))
        .process(|stream, (sound, samples)| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let wanted = buffer.requested() as usize;
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let Some(bytes) = data.data() else { return };
            let room = bytes.len() / 4;
            let frames = if wanted == 0 { room.min(480) } else { room.min(wanted) };
            samples.resize(frames, 0.0);
            sound.lock().unwrap().pull(samples);
            for (bytes, sample) in bytes.chunks_exact_mut(4).zip(samples.iter()) { bytes.copy_from_slice(&sample.to_le_bytes()); }
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 4;
            *chunk.size_mut() = (frames * 4) as u32;
        })
        .register()?;
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(super::SAMPLE_RATE);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let object = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(object))
        .context("the microphone's format")?.0.into_inner();
    let mut params = [Pod::from_bytes(&bytes).context("the microphone's format")?];
    stream.connect(spa::utils::Direction::Output, None,
        pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS, &mut params)?;
    default.choose();
    let _ = ready.send(Ok(()));
    mainloop.run();
    // The PC's own input is back before this one goes.
    drop(default);
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_waits_until_enough_has_come_and_never_piles_up() {
        let mut waiting = Waiting::default();
        let mut out = [1.0; 480];
        waiting.push(&[0.5; 480]);
        waiting.pull(&mut out);
        assert_eq!(out, [0.0; 480], "10 ms isn't enough to start");
        waiting.push(&[0.5; 960]);
        waiting.pull(&mut out);
        assert_eq!(out, [0.5; 480]);
        waiting.push(&vec![0.25; RATE]);
        assert_eq!(waiting.samples.len(), READY, "old sound is dropped");
        for _ in 0..3 { waiting.pull(&mut out); }
        waiting.pull(&mut out);
        assert!(out == [0.0; 480] && !waiting.ready, "silence, and a fresh start");
    }
}
