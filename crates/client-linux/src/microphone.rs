//! This computer's microphone, sent to the host (GAME-10). It's recorded only while the host says
//! the microphone is on.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use streetlight_client_core::Client;

/// Counts the times it was turned on, so that a recording from before never goes on beside a new one
static TURNED_ON: AtomicU64 = AtomicU64::new(0);

/// Turns the microphone on: the host first, then the recording. Blocks for a moment.
pub fn turn_on(client: &Arc<Client>) -> Result<()> {
    client.set_microphone(true)?;
    let turn = TURNED_ON.fetch_add(1, Ordering::AcqRel) + 1;
    let (weak, (ready, started)) = (Arc::downgrade(client), mpsc::channel());
    let recording = std::thread::Builder::new().name("microphone".into()).spawn(move || record(&weak, turn, &ready));
    let result = recording.context("start recording").and_then(|_| started.recv().context("the recording died")?);
    if result.is_err() { let _ = client.set_microphone(false); }
    result
}

pub fn turn_off(client: &Client) -> Result<()> { client.set_microphone(false) }

/// Records until the microphone is off, on a thread of its own: cpal's streams stay on one.
fn record(client: &Weak<Client>, turn: u64, ready: &mpsc::Sender<Result<()>>) {
    let stream = match open(client.clone()) {
        Ok(stream) => stream,
        Err(error) => { let _ = ready.send(Err(error)); return; }
    };
    let _ = ready.send(Ok(()));
    while TURNED_ON.load(Ordering::Acquire) == turn && client.upgrade().is_some_and(|c| c.microphone()) {
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(stream);
}

fn open(client: Weak<Client>) -> Result<cpal::Stream> {
    let device = cpal::default_host().default_input_device().context("this computer has no microphone")?;
    let build = |buffer_size| {
        let client = client.clone();
        let config = cpal::StreamConfig { channels: 1, sample_rate: cpal::SampleRate(48_000), buffer_size };
        device.build_input_stream(&config, move |pcm: &[f32], _| { if let Some(client) = client.upgrade() { client.push_microphone(pcm); } },
            |error| tracing::warn!("the microphone: {error}"), None)
    };
    // 10 ms at a time, with room for PipeWire's own cycle of up to 1024 samples and a late wake-up.
    let stream = build(cpal::BufferSize::Fixed(1920)).or_else(|_| build(cpal::BufferSize::Default)).context("this computer's microphone can't be opened")?;
    stream.play().context("this computer's microphone can't be started")?;
    Ok(stream)
}
