//! Bounded delivery to the Android decode worker. No JVM objects or borrowed
//! decoder buffers are retained by Rust.
use std::{collections::VecDeque, sync::Mutex};

use streetlight_client_core::VideoFrame;

const VIDEO_LIMIT: usize = 8;
const VIDEO_BYTES: usize = 8 * 1024 * 1024;
const AUDIO_LIMIT: usize = 24;
const AUDIO_PACKET_BYTES: usize = 4096;

/// The first five signed 64-bit values of the shared little-endian buffer.
pub(crate) const HEADER_BYTES: usize = 40;
pub(crate) const NO_PACKET: i32 = 0;
pub(crate) const STALE: i32 = -1;
pub(crate) const RESIZE: i32 = -2;

#[derive(Default)]
pub(crate) struct Media {
    queue: Mutex<Queue>,
}

#[derive(Default)]
struct Queue {
    generation: i64,
    video: VecDeque<VideoFrame>,
    video_bytes: usize,
    audio: VecDeque<Option<Vec<u8>>>,
    waiting_for_key: bool,
}

impl Media {
    pub(crate) fn reset(&self, generation: i64) {
        *self.queue.lock().unwrap() = Queue {
            generation,
            waiting_for_key: true,
            ..Queue::default()
        };
    }

    /// Returns true once per overflow episode so the producer can ask for a
    /// keyframe. Never keep a suffix whose reference frames have been dropped.
    pub(crate) fn push_video(&self, generation: i64, frame: VideoFrame) -> bool {
        let mut q = self.queue.lock().unwrap();
        if generation == 0 || generation != q.generation || frame.data.is_empty() {
            return false;
        }
        let size = frame.data.len();
        if q.waiting_for_key && !frame.keyframe {
            return false;
        }
        let overflow = size > VIDEO_BYTES
            || q.video.len() >= VIDEO_LIMIT
            || q.video_bytes + size > VIDEO_BYTES;
        if overflow {
            let request = !q.waiting_for_key;
            q.video.clear();
            q.video_bytes = 0;
            q.waiting_for_key = true;
            if size > VIDEO_BYTES || !frame.keyframe {
                return request;
            }
        }
        q.waiting_for_key = false;
        q.video_bytes += size;
        q.video.push_back(frame);
        false
    }

    pub(crate) fn push_audio(&self, generation: i64, packet: Option<&[u8]>) {
        let mut q = self.queue.lock().unwrap();
        if generation == 0
            || generation != q.generation
            || packet.is_some_and(|p| p.is_empty() || p.len() > AUDIO_PACKET_BYTES)
        {
            return;
        }
        if q.audio.len() >= AUDIO_LIMIT {
            q.audio.pop_front();
        }
        q.audio.push_back(packet.map(<[u8]>::to_vec));
    }

    pub(crate) fn clear_video(&self, generation: i64) -> bool {
        let mut q = self.queue.lock().unwrap();
        if generation == 0 || generation != q.generation {
            return false;
        }
        q.video.clear();
        q.video_bytes = 0;
        q.waiting_for_key = true;
        true
    }

    pub(crate) fn poll(&self, generation: i64, out: &mut [u8], audio: bool) -> i32 {
        debug_assert!(out.len() >= HEADER_BYTES);
        let mut q = self.queue.lock().unwrap();
        if generation == 0 || generation != q.generation {
            return STALE;
        }
        let (bytes, meta) = if audio {
            let Some(packet) = q.audio.front() else {
                return NO_PACKET;
            };
            let bytes = packet.as_deref().unwrap_or_default();
            (
                bytes,
                [bytes.len() as i64, i64::from(packet.is_none()), 0, 0, 0],
            )
        } else {
            let Some(packet) = q.video.front() else {
                return NO_PACKET;
            };
            (
                &packet.data[..],
                [
                    packet.data.len() as i64,
                    i64::from(packet.keyframe),
                    i64::from(packet.frame_number),
                    packet.received_us as i64,
                    // How long from now to show it, or -1 for as soon as it's decoded (GAME-8)
                    if packet.show_us == 0 { -1 } else { packet.show_us.saturating_sub(streetlight_client_core::now_us()) as i64 },
                ],
            )
        };
        for (dest, value) in out[..HEADER_BYTES].chunks_exact_mut(8).zip(meta) {
            dest.copy_from_slice(&value.to_le_bytes());
        }
        let written = HEADER_BYTES + bytes.len();
        if out.len() < written {
            return RESIZE;
        }
        out[HEADER_BYTES..written].copy_from_slice(bytes);
        if audio {
            q.audio.pop_front();
        } else {
            q.video_bytes -= q.video.pop_front().unwrap().data.len();
        }
        written as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(keyframe: bool, frame_number: u32, size: usize) -> VideoFrame {
        VideoFrame {
            keyframe,
            frame_number,
            data: vec![0x42; size],
            capture_us: 0,
            received_us: 123,
            show_us: 0,
        }
    }

    #[test]
    fn full_queue_discards_dependents_until_keyframe() {
        let media = Media::default();
        media.reset(1);
        assert!(!media.push_video(1, frame(false, 0, 32)));
        media.push_video(1, frame(true, 1, 32));
        for i in 2..=VIDEO_LIMIT {
            assert!(!media.push_video(1, frame(false, i as u32, 32)));
        }
        assert!(media.push_video(1, frame(false, 9, 32)));
        assert!(!media.push_video(1, frame(false, 10, 32)));
        let mut out = [0; HEADER_BYTES + 32];
        assert_eq!(media.poll(1, &mut out, false), NO_PACKET);
        media.push_video(1, frame(true, 11, 32));
        assert_eq!(media.poll(1, &mut out, false), HEADER_BYTES as i32 + 32);
        assert_eq!(i64::from_le_bytes(out[16..24].try_into().unwrap()), 11);
    }

    #[test]
    fn resizing_preserves_packet_and_reset_rejects_stale_producers() {
        let media = Media::default();
        media.reset(5);
        media.push_video(5, frame(true, 1, 33));
        let mut header = [0; HEADER_BYTES];
        assert_eq!(media.poll(5, &mut header, false), RESIZE);
        assert_eq!(i64::from_le_bytes(header[..8].try_into().unwrap()), 33);
        assert_eq!(media.poll(5, &mut [0; 80], false), HEADER_BYTES as i32 + 33);
        media.reset(6);
        media.push_video(5, frame(true, 2, 33));
        assert_eq!(media.poll(5, &mut header, false), STALE);
        assert_eq!(media.poll(6, &mut header, false), NO_PACKET);
    }

    #[test]
    fn bytes_and_audio_are_bounded_and_loss_marker_survives() {
        let media = Media::default();
        media.reset(8);
        media.push_video(8, frame(true, 1, VIDEO_BYTES));
        assert!(media.push_video(8, frame(false, 2, 1)));
        assert!(media.queue.lock().unwrap().video.is_empty());
        for _ in 0..AUDIO_LIMIT + 3 {
            media.push_audio(8, Some(&[1, 2]));
        }
        media.push_audio(8, None);
        assert_eq!(media.queue.lock().unwrap().audio.len(), AUDIO_LIMIT);
        let mut out = [0; HEADER_BYTES + 32];
        for _ in 1..AUDIO_LIMIT {
            assert_eq!(media.poll(8, &mut out, true), HEADER_BYTES as i32 + 2);
        }
        assert_eq!(media.poll(8, &mut out, true), HEADER_BYTES as i32);
        assert_eq!(i64::from_le_bytes(out[8..16].try_into().unwrap()), 1);
    }
}

/// 5 ms of 7.1, the most a packet holds.
const PCM_SAMPLES: usize = 240 * 8;
pub(crate) const PCM_BUFFER_BYTES: usize = HEADER_BYTES + PCM_SAMPLES * 2;

pub(crate) struct AudioDecoder {
    /// The stream's channels (2, 6 or 8), for the generation that started with them
    layout: (i64, u8),
    decoder: Option<(i64, streetlight_client_core::audio::OpusDecoder)>,
}

impl Default for AudioDecoder {
    fn default() -> Self {
        Self { layout: (0, 2), decoder: None }
    }
}

impl AudioDecoder {
    /// The layout the host agreed to for `generation`.
    pub(crate) fn prepare(&mut self, generation: i64, channels: u8) {
        self.layout = (generation, channels);
    }

    /// Decode on Android's audio worker, not on the Rust transport receiver: one 5 ms Opus
    /// packet at 48 kHz, in stereo, 5.1 or 7.1 (GAME-9), as interleaved 16-bit WAVE order,
    /// which is AudioTrack's order for those channel masks.
    pub(crate) fn poll(
        &mut self,
        media: &Media,
        generation: i64,
        output: &mut [u8],
    ) -> anyhow::Result<i32> {
        let mut encoded = [0u8; HEADER_BYTES + AUDIO_PACKET_BYTES];
        let count = media.poll(generation, &mut encoded, true);
        if count <= 0 {
            return Ok(count);
        }
        if self.decoder.as_ref().is_none_or(|(at, _)| *at != generation) {
            let channels = if self.layout.0 == generation { self.layout.1 } else { 2 };
            self.decoder = Some((generation, streetlight_client_core::audio::OpusDecoder::new(channels)?));
        }
        let payload = &encoded[HEADER_BYTES..count as usize];
        let mut pcm = [0i16; PCM_SAMPLES];
        let decoder = &mut self.decoder.as_mut().unwrap().1;
        let channels = decoder.channels();
        // An empty payload is a lost packet: 5 ms of concealment.
        let samples = decoder.decode_i16(payload, &mut pcm)? * channels;
        let peak = pcm[..samples]
            .iter()
            .map(|s| i64::from(s.unsigned_abs()))
            .max()
            .unwrap_or(0);
        let meta = [(samples * 2) as i64, i64::from(payload.is_empty()), peak, 0, 0];
        for (bytes, field) in output[..HEADER_BYTES].chunks_exact_mut(8).zip(meta) {
            bytes.copy_from_slice(&field.to_le_bytes());
        }
        for (bytes, sample) in output[HEADER_BYTES..]
            .chunks_exact_mut(2)
            .zip(pcm.into_iter().take(samples))
        {
            bytes.copy_from_slice(&sample.to_le_bytes());
        }
        Ok((HEADER_BYTES + samples * 2) as i32)
    }
}

#[cfg(test)]
mod audio_tests {
    use super::*;

    #[test]
    fn decodes_stereo_and_conceals_a_missing_packet_without_crossing_generations() {
        let queue = Media::default();
        queue.reset(40);
        let mut enc =
            opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::LowDelay)
                .unwrap();
        let mut samples = [0i16; 240 * 2];
        for (i, stereo) in samples.chunks_exact_mut(2).enumerate() {
            stereo.fill(((std::f32::consts::TAU * i as f32 / 48.0).sin() * 12000.0) as i16);
        }
        let mut packet = [0; 1024];
        let size = enc.encode(&samples, &mut packet).unwrap();
        queue.push_audio(40, Some(&packet[..size]));
        queue.push_audio(40, None);
        let mut dec = AudioDecoder::default();
        let mut output = [0; PCM_BUFFER_BYTES];
        assert_eq!(
            dec.poll(&queue, 40, &mut output).unwrap(),
            (HEADER_BYTES + 240 * 2 * 2) as i32
        );
        assert!(i64::from_le_bytes(output[16..24].try_into().unwrap()) > 100);
        assert_eq!(
            dec.poll(&queue, 40, &mut output).unwrap(),
            (HEADER_BYTES + 240 * 2 * 2) as i32
        );
        assert_eq!(i64::from_le_bytes(output[8..16].try_into().unwrap()), 1);
        queue.reset(41);
        assert_eq!(dec.poll(&queue, 40, &mut output).unwrap(), STALE);
    }

    #[test]
    fn decodes_the_layout_the_host_agreed_to_for_that_stream_only() {
        use streetlight_proto::audio::Layout;
        let queue = Media::default();
        queue.reset(50);
        let (streams, coupled, mapping) = Layout::Surround71.opus();
        let mut enc = opus::MSEncoder::new(48_000, streams, coupled, mapping, opus::Application::LowDelay).unwrap();
        let mut pcm = [0f32; 240 * 8];
        for (i, frame) in pcm.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            frame[7] = (std::f32::consts::TAU * i as f32 / 48.0).sin() * 0.4;
        }
        let mut packet = [0; 4000];
        let size = enc.encode_float(&pcm, &mut packet).unwrap();
        let mut dec = AudioDecoder::default();
        dec.prepare(50, 8);
        let mut output = [0; PCM_BUFFER_BYTES];
        for _ in 0..4 {
            queue.push_audio(50, Some(&packet[..size]));
            assert_eq!(dec.poll(&queue, 50, &mut output).unwrap(), PCM_BUFFER_BYTES as i32, "5 ms of 7.1");
        }
        let samples: Vec<i16> = output[HEADER_BYTES..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        let peak = |channel: usize| samples.as_chunks::<8>().0.iter().map(|f| f[channel].unsigned_abs()).max().unwrap();
        assert!(peak(7) > 4000 && (0..7).all(|c| peak(c) < 1000), "only side right: {:?}", (0..8).map(peak).collect::<Vec<_>>());

        // The next stream was not prepared: stereo.
        queue.reset(51);
        queue.push_audio(51, None);
        assert_eq!(dec.poll(&queue, 51, &mut output).unwrap(), (HEADER_BYTES + 240 * 2 * 2) as i32);
    }
}
