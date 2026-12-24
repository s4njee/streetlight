//! Decoding the host's sound, for every viewer: stereo Opus, or 5.1 and 7.1 multistream Opus
//! (GAME-9), into interleaved 48 kHz `f32` in WAVE speaker order (FL FR FC LFE RL RR SL SR).

use anyhow::{Result, bail};
use streetlight_proto::audio::Layout;

pub const SAMPLE_RATE: u32 = 48_000;
/// Every packet is 5 ms.
pub const PACKET_FRAMES: usize = 240;

/// The layout to ask a host for, given how many speakers the viewer's output has.
pub fn layout_for_speakers(speakers: u32) -> Layout {
    match speakers {
        8.. => Layout::Surround71,
        6 | 7 => Layout::Surround51,
        _ => Layout::Stereo,
    }
}

pub struct OpusDecoder {
    channels: usize,
    inner: Inner,
}

enum Inner {
    Stereo(opus::Decoder),
    Surround(opus::MSDecoder),
}

impl OpusDecoder {
    /// For a stream of `channels`, as the host's `StreamInfo::audio_channels` says.
    pub fn new(channels: u8) -> Result<Self> {
        let Some(layout) = Layout::from_channels(channels) else { bail!("no Opus layout has {channels} channels") };
        let inner = match layout {
            Layout::Stereo => Inner::Stereo(opus::Decoder::new(SAMPLE_RATE, opus::Channels::Stereo)?),
            _ => {
                let (streams, coupled, mapping) = layout.opus();
                Inner::Surround(opus::MSDecoder::new(SAMPLE_RATE, streams, coupled, mapping)?)
            }
        };
        Ok(Self { channels: usize::from(channels), inner })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes one packet into `pcm`, interleaved, and returns the frames written. An empty
    /// packet stands in for a lost one: 5 ms of concealment.
    pub fn decode(&mut self, packet: &[u8], pcm: &mut [f32]) -> Result<usize> {
        let end = if packet.is_empty() { (PACKET_FRAMES * self.channels).min(pcm.len()) } else { pcm.len() };
        let pcm = &mut pcm[..end];
        Ok(match &mut self.inner {
            Inner::Stereo(dec) => dec.decode_float(packet, pcm, packet.is_empty())?,
            Inner::Surround(dec) => dec.decode_float(packet, pcm, false)?,
        })
    }

    /// Like [`Self::decode`], as 16-bit samples.
    pub fn decode_i16(&mut self, packet: &[u8], pcm: &mut [i16]) -> Result<usize> {
        let end = if packet.is_empty() { (PACKET_FRAMES * self.channels).min(pcm.len()) } else { pcm.len() };
        let pcm = &mut pcm[..end];
        Ok(match &mut self.inner {
            Inner::Stereo(dec) => dec.decode(packet, pcm, packet.is_empty())?,
            Inner::Surround(dec) => dec.decode(packet, pcm, false)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes 100 ms with a tone on `speaker` only, as a host would, and returns each
    /// channel's loudest decoded sample after the codec has settled.
    fn peaks(layout: Layout, speaker: usize) -> Vec<f32> {
        let channels = usize::from(layout.channels());
        let (streams, coupled, mapping) = layout.opus();
        let mut enc = opus::MSEncoder::new(SAMPLE_RATE, streams, coupled, mapping, opus::Application::LowDelay).unwrap();
        let mut dec = OpusDecoder::new(layout.channels()).unwrap();
        let mut peaks = vec![0f32; channels];
        for round in 0..20 {
            let mut pcm = vec![0f32; PACKET_FRAMES * channels];
            for (i, frame) in pcm.chunks_exact_mut(channels).enumerate() {
                // 200 Hz: low enough for the LFE channel to carry.
                frame[speaker] = (std::f32::consts::TAU * (round * PACKET_FRAMES + i) as f32 / 240.0).sin() * 0.5;
            }
            let mut packet = [0u8; 4000];
            let n = enc.encode_float(&pcm, &mut packet).unwrap();
            let mut out = vec![0f32; 5760 * channels];
            assert_eq!(dec.decode(&packet[..n], &mut out).unwrap(), PACKET_FRAMES);
            if round > 10 {
                for frame in out[..PACKET_FRAMES * channels].chunks_exact(channels) {
                    for (peak, s) in peaks.iter_mut().zip(frame) { *peak = peak.max(s.abs()); }
                }
            }
        }
        assert_eq!(dec.decode(&[], &mut vec![0f32; 5760 * channels]).unwrap(), PACKET_FRAMES, "a lost packet");
        peaks
    }

    #[test]
    fn each_speaker_comes_out_where_it_went_in() {
        for layout in [Layout::Stereo, Layout::Surround51, Layout::Surround71] {
            for speaker in 0..usize::from(layout.channels()) {
                let peaks = peaks(layout, speaker);
                let loudest = peaks.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
                assert_eq!(loudest, speaker, "{layout:?}: {peaks:?}");
                assert!(peaks[speaker] > 0.2, "{layout:?}: {peaks:?}");
            }
        }
    }

    #[test]
    fn sixteen_bit_too_and_only_layouts_opus_has() {
        let mut dec = OpusDecoder::new(6).unwrap();
        assert_eq!(dec.decode_i16(&[], &mut [0i16; 5760 * 6]).unwrap(), PACKET_FRAMES);
        assert!(OpusDecoder::new(4).is_err());
        assert_eq!([1, 2, 5, 6, 7, 8, 16].map(|n| layout_for_speakers(n).channels()), [2, 2, 2, 6, 6, 8, 8]);
    }

    /// Sound comes from the host, so any packet may arrive (TRUST-5).
    #[test]
    fn noise_is_refused_or_decoded_within_bounds() {
        use rand::{Rng, SeedableRng};
        let mut random = rand::rngs::StdRng::seed_from_u64(5);
        for channels in [2u8, 6, 8] {
            let mut decoder = OpusDecoder::new(channels).unwrap();
            let mut pcm = vec![0f32; 5760 * usize::from(channels)];
            for _ in 0..4000 {
                let packet: Vec<u8> = (0..random.random_range(0..300)).map(|_| random.random()).collect();
                if let Ok(frames) = decoder.decode(&packet, &mut pcm) { assert!(frames <= 5760); }
            }
        }
    }
}
