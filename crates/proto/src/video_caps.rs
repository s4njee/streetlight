//! Hardware profiles exchanged by peers that advertise VIDEO_CAPABILITIES.
use serde::{Deserialize, Serialize};

use crate::control::Codec;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoProfile {
    H264ConstrainedBaseline,
    H264Main,
    H264High,
    HevcMain,
    HevcMain10,
    Av1Main8,
    Av1Main10,
}

impl VideoProfile {
    pub const ALL: [Self; 7] = [
        Self::H264ConstrainedBaseline,
        Self::H264Main,
        Self::H264High,
        Self::HevcMain,
        Self::HevcMain10,
        Self::Av1Main8,
        Self::Av1Main10,
    ];

    pub fn codec(self) -> Codec {
        match self {
            Self::H264ConstrainedBaseline | Self::H264Main | Self::H264High => Codec::H264,
            Self::HevcMain | Self::HevcMain10 => Codec::Hevc,
            Self::Av1Main8 | Self::Av1Main10 => Codec::Av1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::H264ConstrainedBaseline => "H.264 Constrained Baseline",
            Self::H264Main => "H.264 Main",
            Self::H264High => "H.264 High",
            Self::HevcMain => "HEVC Main",
            Self::HevcMain10 => "HEVC Main 10",
            Self::Av1Main8 | Self::Av1Main10 => "AV1 Main",
        }
    }

    pub fn bit_depth(self) -> u8 {
        match self {
            Self::HevcMain10 | Self::Av1Main10 => 10,
            _ => 8,
        }
    }
}

/// Rank shared hardware profiles at the requested sample depth.
pub fn common_sdr(
    encoder: &[VideoProfile],
    decoder: &[VideoProfile],
    bit_depth: u8,
) -> Vec<VideoProfile> {
    use VideoProfile::*;
    [
        Av1Main10,
        Av1Main8,
        HevcMain10,
        HevcMain,
        H264High,
        H264Main,
        H264ConstrainedBaseline,
    ]
    .into_iter()
    .filter(|profile| {
        profile.bit_depth() == bit_depth && encoder.contains(profile) && decoder.contains(profile)
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersects_profiles_and_bit_depth_before_ranking_codecs() {
        use VideoProfile::*;
        assert_eq!(
            common_sdr(
                &[H264High, Av1Main8, HevcMain],
                &[H264High, HevcMain, Av1Main8],
                8,
            ),
            [Av1Main8, HevcMain, H264High]
        );
        assert_eq!(
            common_sdr(
                &[Av1Main10, HevcMain10, H264High],
                &[Av1Main8, HevcMain10, H264Main],
                8,
            ),
            []
        );
        assert_eq!(
            common_sdr(&[Av1Main8, HevcMain10], &[Av1Main10, HevcMain10], 10),
            [HevcMain10]
        );
    }
}
