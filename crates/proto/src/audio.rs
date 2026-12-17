//! PCM order and Opus multistream parameters implied by `StreamInfo::audio_channels`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    FrontLeft,
    FrontRight,
    Center,
    Lfe,
    RearLeft,
    RearRight,
    SideLeft,
    SideRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Layout {
    Stereo = 2,
    Surround51 = 6,
    Surround71 = 8,
}

impl Layout {
    pub fn from_channels(channels: u8) -> Option<Self> {
        match channels {
            2 => Some(Self::Stereo),
            6 => Some(Self::Surround51),
            8 => Some(Self::Surround71),
            _ => None,
        }
    }

    pub fn within_capacity(channels: u8) -> Option<Self> {
        [Self::Surround71, Self::Surround51, Self::Stereo]
            .into_iter()
            .find(|layout| layout.channels() <= channels)
    }

    pub const fn channels(self) -> u8 {
        self as u8
    }

    /// Host and viewer PCM use ascending WAVE speaker order. For 5.1, a side
    /// surround pair can fill the two surround slots in place of the rear pair.
    pub fn speakers(self) -> &'static [Speaker] {
        use Speaker::*;
        const ORDER: [Speaker; 8] = [
            FrontLeft, FrontRight, Center, Lfe, RearLeft, RearRight, SideLeft, SideRight,
        ];
        &ORDER[..usize::from(self.channels())]
    }

    /// Opus streams, coupled streams, and PCM-to-coded channel indices.
    /// The family 1 Opus mapping is permuted from Vorbis to `speakers()` order.
    pub const fn opus(self) -> (u8, u8, &'static [u8]) {
        match self {
            Self::Stereo => (1, 1, &[0, 1]),
            Self::Surround51 => (4, 2, &[0, 1, 4, 5, 2, 3]),
            Self::Surround71 => (5, 3, &[0, 1, 6, 7, 4, 5, 2, 3]),
        }
    }
}
