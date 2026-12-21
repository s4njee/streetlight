//! Bounds-checked parser for native-endian SPA cursor metadata (including row padding).
use streetlight_proto::cursor::Bitmap;
#[derive(Debug)]
pub struct Update {
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub bitmap: Option<Bitmap>,
    /// The pointer's new image is empty or fully transparent: an app hid it, as a game does when
    /// it takes the mouse. The image stays blank until the next one.
    pub blank: bool,
}
fn u32_at(b: &[u8], n: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(n..n + 4)?.try_into().ok()?))
}
fn i32_at(b: &[u8], n: usize) -> Option<i32> {
    Some(u32_at(b, n)? as i32)
}
/// A plain arrow, for a pointer the host draws no image of: gamescope's, and the test pattern's.
pub fn arrow() -> Bitmap {
    let mut rgba = vec![0u8; 32 * 32 * 4];
    for y in 1..28 {
        for x in 1..=(y / 2 + 1) {
            let border = x == 1 || x == y / 2 + 1 || y == 27;
            let shade = if border { 0 } else { 255 };
            rgba[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4].copy_from_slice(&[shade, shade, shade, 255]);
        }
    }
    Bitmap { epoch: 0, id: 0, width: 32, height: 32, hotspot_x: 1, hotspot_y: 1, rgba }
}

pub fn parse(b: &[u8], bgra: u32, rgba: u32) -> Option<Update> {
    if b.len() < 28 {
        return None;
    }
    let id = u32_at(b, 0)?;
    if id == 0 {
        // KWin's mark for a pointer that isn't on this stream: elsewhere, or hidden by KWin itself.
        return Some(Update { x: -1, y: -1, visible: false, bitmap: None, blank: false });
    }
    let (x, y) = (i32_at(b, 8)?, i32_at(b, 12)?);
    let mut out = Update {
        x,
        y,
        visible: x >= 0 && y >= 0,
        bitmap: None,
        blank: false,
    };
    let offset = u32_at(b, 24)? as usize;
    if offset == 0 {
        return Some(out);
    }
    if offset < 28 {
        return None;
    }
    let bitmap = b.get(offset..)?;
    let format = u32_at(bitmap, 0)?;
    if format == 0 {
        return Some(out);
    }
    let pixels = u32_at(bitmap, 16)? as usize;
    if pixels == 0 {
        out.visible = false;
        return Some(out);
    }
    let (width, height) = (u32_at(bitmap, 4)?, u32_at(bitmap, 8)?);
    if width == 0 || height == 0 {
        // KWin sends a 0×0 image for an app's empty pointer.
        out.blank = true;
        return Some(out);
    }
    let stride = i32_at(bitmap, 12)?;
    if pixels < 20
        || width == 0
        || height == 0
        || width > 256
        || height > 256
        || stride < (width * 4) as i32
    {
        return None;
    }
    if format != bgra && format != rgba {
        return None;
    }
    let mut data = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..height as usize {
        let start = pixels.checked_add(row.checked_mul(stride as usize)?)?;
        let line = bitmap.get(start..start.checked_add(width as usize * 4)?)?;
        for pixel in line.as_chunks::<4>().0 {
            if format == bgra {
                data.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
            } else {
                data.extend_from_slice(pixel);
            }
        }
    }
    let bitmap = Bitmap {
        epoch: 0,
        id,
        width,
        height,
        hotspot_x: i32_at(b, 16)?,
        hotspot_y: i32_at(b, 20)?,
        rgba: data,
    };
    if !bitmap.valid() {
        return None;
    }
    if bitmap.rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
        // X11 games hide the pointer with a transparent one.
        out.blank = true;
        return Some(out);
    }
    out.bitmap = Some(bitmap);
    Some(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_padded_rows_and_checks_offsets_shapes_and_truncation() {
        let mut b = vec![0u8; 60];
        for (at, v) in [
            (0, 1),
            (8, 10),
            (12, 20),
            (24, 28),
            (28, 7),
            (32, 1),
            (36, 1),
            (40, 8),
            (44, 20),
        ] {
            b[at..at + 4].copy_from_slice(&u32::to_ne_bytes(v));
        }
        b[48..52].copy_from_slice(&[1, 2, 3, 255]);
        let u = parse(&b, 7, 8).unwrap();
        assert_eq!((u.x, u.y), (10, 20));
        assert_eq!(u.bitmap.unwrap().rgba, [3, 2, 1, 255]);
        for length in 0..52 {
            assert!(parse(&b[..length], 7, 8).is_none());
        }
        b[44..48].copy_from_slice(&0u32.to_ne_bytes());
        assert!(!parse(&b, 7, 8).unwrap().visible);
        b[24..28].copy_from_slice(&0u32.to_ne_bytes());
        assert!(parse(&b, 7, 8).unwrap().bitmap.is_none());
        b[0..4].fill(0);
        let gone = parse(&b, 7, 8).unwrap();
        assert!(!gone.visible && !gone.blank && (gone.x, gone.y) == (-1, -1), "not on this stream");
    }

    /// An app's empty pointer comes as KWin's 0×0 image, an X11 game's as a transparent one.
    #[test]
    fn empty_and_transparent_pointers_are_blank() {
        let image = |width: u32, alpha: u8| {
            let mut b = vec![0u8; 52];
            for (at, v) in [(0, 1), (8, 10), (12, 20), (24, 28), (28, 7), (32, width), (36, width), (40, 4), (44, 20)] {
                b[at..at + 4].copy_from_slice(&u32::to_ne_bytes(v));
            }
            b[48..52].copy_from_slice(&[9, 9, 9, alpha]);
            b
        };
        for b in [image(0, 255), image(1, 0)] {
            let u = parse(&b, 7, 8).unwrap();
            assert!(u.blank && u.visible && u.bitmap.is_none() && (u.x, u.y) == (10, 20));
        }
        let shown = parse(&image(1, 255), 7, 8).unwrap();
        assert!(!shown.blank && shown.bitmap.is_some());
    }
}
