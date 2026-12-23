//! This viewer's microphone on the PC (GAME-10): what the platform records goes out as Opus
//! datagrams, 10 ms each, while the host says the microphone is on.

use streetlight_proto::control::{MICROPHONE_FRAME, microphone_packet};

/// Clear speech, and little beside a video stream
const BITRATE: i32 = 48_000;

pub(crate) struct Sender {
    encoder: opus::Encoder,
    waiting: Vec<f32>,
    number: u32,
}

impl Sender {
    pub(crate) fn new() -> Result<Self, opus::Error> {
        let mut encoder = opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip)?;
        encoder.set_bitrate(opus::Bitrate::Bits(BITRATE))?;
        Ok(Self { encoder, waiting: Vec::new(), number: 0 })
    }

    /// Takes mono 48 kHz sound in pieces of any length and hands `send` each packet it fills.
    pub(crate) fn push(&mut self, pcm: &[f32], mut send: impl FnMut(Vec<u8>)) {
        self.waiting.extend_from_slice(pcm);
        let mut frames = self.waiting.chunks_exact(MICROPHONE_FRAME);
        for frame in &mut frames {
            if let Ok(opus) = self.encoder.encode_vec_float(frame, 1000) { send(microphone_packet(self.number, &opus)); }
            self.number = self.number.wrapping_add(1);
        }
        self.waiting = frames.remainder().to_vec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_of_any_length_goes_out_in_numbered_packets() {
        let mut sender = Sender::new().unwrap();
        let mut sent = Vec::new();
        for _ in 0..3 { sender.push(&[0.1; 700], |packet| sent.push(packet)); }
        let numbers: Vec<u32> = sent.iter().map(|p| streetlight_proto::control::microphone_sound(p).unwrap().0).collect();
        assert_eq!(numbers, [0, 1, 2, 3]);
        assert_eq!(sender.waiting.len(), 2100 - 4 * MICROPHONE_FRAME);
    }
}
