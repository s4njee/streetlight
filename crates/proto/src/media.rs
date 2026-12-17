//! Media packet header (see docs/PROTOCOL.md).

pub const MAGIC: u8 = 0x5A;
pub const HEADER_LEN: usize = 24;
pub const TAG_LEN: usize = 16;
/// Default shard payload. 24 hdr + 1400 + 16 tag = 1440 B, fits a 1500 MTU over IPv4/IPv6 UDP.
pub const DEFAULT_SHARD_BYTES: u16 = 1400;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Video = 0,
    Audio = 1,
    /// Client → host hole-punch / address discovery. Payload = session token.
    Probe = 2,
}

impl StreamKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Video),
            1 => Some(Self::Audio),
            2 => Some(Self::Probe),
            _ => None,
        }
    }
}

pub mod flags {
    pub const KEYFRAME: u8 = 1 << 0;
    pub const END_OF_STREAM: u8 = 1 << 1;
    pub const NEW_CAPTURE: u8 = 1 << 2;
    pub const REPEATED_CAPTURE: u8 = 1 << 3;
    /// On a probe: the token is encrypted, and the frame number counts probes.
    pub const SEALED_PROBE: u8 = 1 << 4;
}

/// How the frame entered the encoder. Hosts that do not supply this leave both flags clear.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameOrigin {
    #[default]
    Unknown,
    Capture,
    Refresh,
}

impl FrameOrigin {
    pub fn flags(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Capture => flags::NEW_CAPTURE,
            Self::Refresh => flags::REPEATED_CAPTURE,
        }
    }

    pub fn from_flags(bits: u8) -> Self {
        match bits & (flags::NEW_CAPTURE | flags::REPEATED_CAPTURE) {
            flags::NEW_CAPTURE => Self::Capture,
            flags::REPEATED_CAPTURE => Self::Refresh,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaHeader {
    pub stream: StreamKind,
    pub shard_index: u16,
    pub frame_number: u32,
    pub data_shards: u16,
    pub parity_shards: u16,
    pub frame_bytes: u32,
    pub capture_us: u32,
    pub shard_bytes: u16,
    pub flags: u8,
}

impl MediaHeader {
    pub fn write(&self, out: &mut [u8]) {
        out[0] = MAGIC;
        out[1] = self.stream as u8;
        out[2..4].copy_from_slice(&self.shard_index.to_le_bytes());
        out[4..8].copy_from_slice(&self.frame_number.to_le_bytes());
        out[8..10].copy_from_slice(&self.data_shards.to_le_bytes());
        out[10..12].copy_from_slice(&self.parity_shards.to_le_bytes());
        out[12..16].copy_from_slice(&self.frame_bytes.to_le_bytes());
        out[16..20].copy_from_slice(&self.capture_us.to_le_bytes());
        out[20..22].copy_from_slice(&self.shard_bytes.to_le_bytes());
        out[22] = self.flags;
        out[23] = 0;
    }

    pub fn read(buf: &[u8]) -> Option<Self> {
        if buf.len() < HEADER_LEN || buf[0] != MAGIC {
            return None;
        }
        let u16_at = |i: usize| u16::from_le_bytes([buf[i], buf[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
        Some(Self {
            stream: StreamKind::from_u8(buf[1])?,
            shard_index: u16_at(2),
            frame_number: u32_at(4),
            data_shards: u16_at(8),
            parity_shards: u16_at(10),
            frame_bytes: u32_at(12),
            capture_us: u32_at(16),
            shard_bytes: u16_at(20),
            flags: buf[22],
        })
    }

    /// 96-bit GCM nonce, unique per (stream, frame, shard) within a session key.
    pub fn nonce(&self) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[0] = self.stream as u8;
        n[2..4].copy_from_slice(&self.shard_index.to_le_bytes());
        n[4..8].copy_from_slice(&self.frame_number.to_le_bytes());
        n
    }

    pub fn total_shards(&self) -> usize {
        self.data_shards as usize + self.parity_shards as usize
    }
}

/// A probe tells the host where to send a stream's video and audio: the host answers the
/// address a valid probe came from. Viewers send one every 500 ms.
pub const PROBE_LEN: usize = HEADER_LEN + 16;
/// A sealed probe also carries the tag.
pub const SEALED_PROBE_LEN: usize = PROBE_LEN + TAG_LEN;

fn probe_header(counter: u32, flags: u8) -> MediaHeader {
    MediaHeader { stream: StreamKind::Probe, shard_index: 0, frame_number: counter, data_shards: 1,
        parity_shards: 0, frame_bytes: 16, capture_us: 0, shard_bytes: 16, flags }
}

/// The original probe: the stream's token in the clear. Anyone who sees one can send a copy
/// from somewhere else, so hosts accept it only from the viewer's control address.
pub fn plain_probe(token: &[u8; 16]) -> [u8; PROBE_LEN] {
    let mut packet = [0; PROBE_LEN];
    probe_header(0, 0).write(&mut packet);
    packet[HEADER_LEN..].copy_from_slice(token);
    packet
}

/// The token encrypted with the stream's key (`SEALED_PROBE`, negotiated). `counter` is the
/// nonce, and must grow with every probe of a stream: the host refuses one that doesn't, so a
/// copy is worthless. The packet depends only on the counter, so even a repeated counter
/// can't reveal anything.
pub fn sealed_probe(cipher: &crate::crypto::MediaCipher, token: &[u8; 16], counter: u32) -> [u8; SEALED_PROBE_LEN] {
    let mut packet = [0; SEALED_PROBE_LEN];
    let header = probe_header(counter, flags::SEALED_PROBE);
    header.write(&mut packet);
    packet[HEADER_LEN..PROBE_LEN].copy_from_slice(token);
    cipher.seal(&header, &mut packet);
    packet
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Plain,
    /// With its counter
    Sealed(u32),
}

/// Which kind of probe `packet` is, if it carries this stream's `token`. Decrypts in place.
pub fn check_probe(packet: &mut [u8], token: &[u8; 16], cipher: &crate::crypto::MediaCipher) -> Option<Probe> {
    let header = MediaHeader::read(packet).filter(|h| h.stream == StreamKind::Probe)?;
    if header.flags & flags::SEALED_PROBE != 0 {
        if packet.len() != SEALED_PROBE_LEN { return None; }
        let body = cipher.open(&header, packet)?;
        return same(body, token).then_some(Probe::Sealed(header.frame_number));
    }
    // Older hosts compared the first 16 bytes after the header and ignored the rest.
    (packet.len() >= PROBE_LEN && same(&packet[HEADER_LEN..PROBE_LEN], token)).then_some(Probe::Plain)
}

/// Compares in constant time.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::MediaCipher;

    #[test]
    fn probes_carry_the_token_and_only_sealed_ones_hide_it() {
        let (key, token) = ([3; 16], [9; 16]);
        let cipher = MediaCipher::new(&key);
        let mut plain = plain_probe(&token);
        assert_eq!(check_probe(&mut plain, &token, &cipher), Some(Probe::Plain));
        assert_eq!(check_probe(&mut plain_probe(&[8; 16]), &token, &cipher), None);

        let sealed = sealed_probe(&cipher, &token, 7);
        assert!(!sealed.windows(16).any(|w| w == token), "the token is on the wire");
        assert_eq!(check_probe(&mut { sealed }, &token, &cipher), Some(Probe::Sealed(7)));
        assert_eq!(sealed_probe(&cipher, &token, 7), sealed, "the same counter gives the same packet");
        // Another stream's key, a changed counter, a changed body, a cut packet
        assert_eq!(check_probe(&mut { sealed }, &token, &MediaCipher::new(&[4; 16])), None);
        for (at, bit) in [(4, 1), (HEADER_LEN + 3, 0x80), (SEALED_PROBE_LEN - 1, 1)] {
            let mut changed = sealed;
            changed[at] ^= bit;
            assert_eq!(check_probe(&mut changed, &token, &cipher), None, "byte {at}");
        }
        assert_eq!(check_probe(&mut { sealed }[..PROBE_LEN], &token, &cipher), None);
        // A sealed probe can't pass as a plain one: it says it's sealed.
        let mut unflagged = sealed;
        unflagged[22] = 0;
        assert_eq!(check_probe(&mut unflagged, &token, &cipher), None);
    }
}
