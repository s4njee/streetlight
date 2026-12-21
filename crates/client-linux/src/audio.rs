//! Opus → low-latency playback (cpal / ALSA, which routes through PipeWire on Pi OS), in stereo,
//! 5.1 or 7.1 (GAME-9).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use streetlight_client_core::audio::OpusDecoder;

pub static DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const RATE: u32 = 48_000;
/// Target queue depth; above MAX we drop old samples to cap latency.
const TARGET_MS: usize = 20;
const MAX_MS: usize = 60;

/// The speakers of the default output: 2, 6 or 8. `SL_AUDIO_CHANNELS` decides when set;
/// otherwise the sound server's default sink does, since ALSA's `default` takes any count.
pub fn speakers() -> u8 {
    let chosen = std::env::var("SL_AUDIO_CHANNELS").ok().and_then(|v| v.parse::<u8>().ok());
    let speakers = chosen.unwrap_or_else(|| default_sink_channels().unwrap_or(2));
    streetlight_client_core::audio::layout_for_speakers(u32::from(speakers)).channels()
}

/// The default sink's channels, from PipeWire's or PulseAudio's `pactl`.
fn default_sink_channels() -> Option<u8> {
    let run = |args: &[&str]| {
        let out = std::process::Command::new("timeout").arg("2").arg("pactl").args(args)
            .env("LC_ALL", "C").stderr(std::process::Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let default = run(&["get-default-sink"])?;
    sink_channels(&run(&["-f", "json", "list", "sinks"])?, &default)
}

fn sink_channels(json: &str, name: &str) -> Option<u8> {
    let sinks: Vec<serde_json::Value> = serde_json::from_str(json).ok()?;
    let sink = sinks.iter().find(|sink| sink["name"] == name)?;
    u8::try_from(sink["channel_map"].as_str()?.split(',').count()).ok()
}

/// Where each channel of the stream (WAVE order: FL FR FC LFE RL RR SL SR) goes in ALSA's
/// order (FL FR RL RR FC LFE SL SR), which cpal plays in, through PipeWire's ALSA plugin too.
fn alsa_slots(channels: usize) -> &'static [usize] {
    match channels {
        6 => &[0, 1, 4, 5, 2, 3],
        8 => &[0, 1, 4, 5, 2, 3, 6, 7],
        _ => &[0, 1],
    }
}

pub struct AudioOut {
    dec: OpusDecoder,
    channels: usize,
    wave: Vec<f32>,
    queue: Arc<Mutex<VecDeque<f32>>>,
    pcm: Vec<f32>,
    underruns: Arc<AtomicU64>,
    errors: Arc<AtomicU64>,
    _stream: cpal::Stream,
}

// cpal::Stream is !Send on some backends; we only ever touch it from the media thread
// that created it, and on Linux/ALSA it is Send-safe.
unsafe impl Send for AudioOut {}

impl AudioOut {
    /// Plays `channels` (2, 6 or 8), as the host agreed to send.
    pub fn new(channels: usize) -> Result<Self> {
        let channels = if alsa_slots(channels).len() == channels { channels } else { 2 };
        let host = cpal::default_host();
        let dev = host
            .default_output_device()
            .context("no audio output device")?;
        let cfg = cpal::StreamConfig {
            channels: channels as u16,
            sample_rate: cpal::SampleRate(RATE),
            buffer_size: cpal::BufferSize::Fixed(240),
        };
        let queue = Arc::new(Mutex::new(VecDeque::<f32>::with_capacity(RATE as usize)));
        let q = queue.clone();
        let underruns = Arc::new(AtomicU64::new(0));
        let errors = Arc::new(AtomicU64::new(0));
        let under = underruns.clone();
        let err_count = errors.clone();
        let mut primed = false;
        let stream = dev
            .build_output_stream(
                &cfg,
                move |out: &mut [f32], _| {
                    let mut q = q.lock().unwrap();
                    let target = RATE as usize * channels * TARGET_MS / 1000;
                    if !primed && q.len() < target.max(out.len()) {
                        out.fill(0.0);
                        return;
                    }
                    primed = true;
                    if q.len() < out.len() { under.fetch_add(1, Ordering::Relaxed); }
                    for s in out.iter_mut() {
                        *s = q.pop_front().unwrap_or_else(|| {
                            primed = false;
                            0.0
                        });
                    }
                },
                move |e| { if err_count.fetch_add(1, Ordering::Relaxed) == 0 { tracing::warn!("audio output failed: {e}; disabling playback"); } },
                None,
            )
            .inspect(|_| {
                tracing::info!("audio output: {channels} channels, fixed 240-frame buffer at 48000 Hz (5 ms)");
            })
            .or_else(|e| {
                tracing::info!("audio output: fixed buffer unavailable ({e}); using device default");
                // Some devices refuse a fixed buffer; fall back to the default size.
                let q = queue.clone();
                let under = underruns.clone();
                let err_count = errors.clone();
                let mut primed = false;
                dev.build_output_stream(
                    &cpal::StreamConfig {
                        buffer_size: cpal::BufferSize::Default,
                        ..cfg.clone()
                    },
                    move |out: &mut [f32], _| {
                        let mut q = q.lock().unwrap();
                        if !primed && q.len() < (RATE as usize * channels * TARGET_MS / 1000).max(out.len()) { out.fill(0.0); return; }
                        primed = true;
                        if q.len() < out.len() { under.fetch_add(1, Ordering::Relaxed); primed = false; }
                        for s in out.iter_mut() {
                            *s = q.pop_front().unwrap_or(0.0);
                        }
                    },
                    move |e| { if err_count.fetch_add(1, Ordering::Relaxed) == 0 { tracing::warn!("audio output failed: {e}; disabling playback"); } },
                    None,
                )
            })?;
        stream.play()?;
        Ok(Self {
            dec: OpusDecoder::new(channels as u8)?,
            channels,
            wave: vec![0.0; 5760 * channels],
            queue,
            pcm: vec![0.0; 5760 * channels],
            underruns,
            errors,
            _stream: stream,
        })
    }

    pub fn counters(&self) -> (u64, u64) {
        (self.underruns.load(Ordering::Relaxed), self.errors.load(Ordering::Relaxed))
    }

    pub fn failed(&self) -> bool { self.errors.load(Ordering::Relaxed) != 0 }

    pub fn push(&mut self, packet: &[u8]) {
        if self.failed() { return; }
        let channels = self.channels;
        let out = if packet.is_empty() { &mut self.wave[..240 * channels] } else { &mut self.wave };
        let Ok(n) = self.dec.decode(packet, out) else {
            return;
        };
        let slots = alsa_slots(channels);
        for (wave, alsa) in self.wave[..n * channels].chunks_exact(channels).zip(self.pcm.chunks_exact_mut(channels)) {
            for (sample, &slot) in wave.iter().zip(slots) {
                alsa[slot] = *sample;
            }
        }
        let mut q = self.queue.lock().unwrap();
        q.extend(&self.pcm[..n * channels]);
        let max = RATE as usize * channels * MAX_MS / 1000;
        if q.len() > max {
            let excess = q.len() - RATE as usize * channels * TARGET_MS / 1000;
            q.drain(..excess);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_sinks_speakers_pick_the_layout() {
        let json = r#"[{"name":"hdmi","channel_map":"front-left,front-right"},
            {"name":"avr","channel_map":"front-left,front-right,front-center,lfe,rear-left,rear-right,side-left,side-right"}]"#;
        assert_eq!(sink_channels(json, "avr"), Some(8));
        assert_eq!(sink_channels(json, "hdmi"), Some(2));
        assert_eq!(sink_channels(json, "gone"), None);
    }

    #[test]
    fn a_surround_packet_lands_on_alsas_speakers() {
        use streetlight_proto::audio::Layout;
        for (layout, alsa) in [(Layout::Surround51, [0, 1, 4, 5, 2, 3].as_slice()), (Layout::Surround71, &[0, 1, 4, 5, 2, 3, 6, 7])] {
            let channels = usize::from(layout.channels());
            let (streams, coupled, mapping) = layout.opus();
            let mut enc = opus::MSEncoder::new(48_000, streams, coupled, mapping, opus::Application::LowDelay).unwrap();
            let mut dec = OpusDecoder::new(layout.channels()).unwrap();
            // Each speaker in turn: a tone on stream channel `wave` comes out on ALSA slot `alsa[wave]`.
            for wave in 0..channels {
                let mut pcm = vec![0f32; 240 * channels];
                let mut packet = [0u8; 4000];
                let mut out = vec![0f32; 240 * channels];
                let mut peaks = vec![0f32; channels];
                for round in 0..20 {
                    for (i, frame) in pcm.chunks_exact_mut(channels).enumerate() {
                        frame[wave] = (std::f32::consts::TAU * (round * 240 + i) as f32 / 48.0).sin() * 0.5;
                    }
                    let n = enc.encode_float(&pcm, &mut packet).unwrap();
                    assert_eq!(dec.decode(&packet[..n], &mut out).unwrap(), 240);
                    let mut placed = vec![0f32; out.len()];
                    for (wave_frame, alsa_frame) in out.chunks_exact(channels).zip(placed.chunks_exact_mut(channels)) {
                        for (sample, &slot) in wave_frame.iter().zip(alsa_slots(channels)) { alsa_frame[slot] = *sample; }
                    }
                    if round > 10 {
                        for frame in placed.chunks_exact(channels) {
                            for (peak, s) in peaks.iter_mut().zip(frame) { *peak = peak.max(s.abs()); }
                        }
                    }
                }
                let loudest = peaks.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
                assert_eq!(loudest, alsa[wave], "{layout:?} channel {wave}: {peaks:?}");
            }
            assert_eq!(dec.decode(&[], &mut vec![0f32; 240 * channels]).unwrap(), 240, "a lost packet is concealed");
        }
    }

    #[test]
    fn opus_conceals_one_five_ms_packet_and_resumes() {
        let mut enc = opus::Encoder::new(
            48_000,
            opus::Channels::Stereo,
            opus::Application::LowDelay,
        )
        .unwrap();
        let mut dec = opus::Decoder::new(48_000, opus::Channels::Stereo).unwrap();
        let mut packet = [0u8; 4000];
        let pcm: Vec<_> = (0..240)
            .flat_map(|i| {
                let v = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.01;
                [v, v]
            })
            .collect();
        let n = enc.encode_float(&pcm, &mut packet).unwrap();
        let mut output = [0f32; 480];
        assert_eq!(
            dec.decode_float(&packet[..n], &mut output, false).unwrap(),
            240
        );
        assert_eq!(dec.decode_float(&[], &mut output, true).unwrap(), 240);
        assert!(output.iter().all(|v| v.is_finite()));
        assert_eq!(
            dec.decode_float(&packet[..n], &mut output, false).unwrap(),
            240
        );
    }
}
