//! Binary image payloads: kind 3 thumbnails and kind 4 app icons (`ImageBlob` in
//! `Sources/StreamProtocol/Switcher.swift`), and kind 14 cursor shapes (`CursorShapeBlob` in
//! `Sources/StreamProtocol/Viewport.swift`).

/// Kind 3: a window's thumbnail, `window_id` (u32 BE) then JPEG bytes.
pub fn encode_thumbnail(window_id: u32, jpeg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + jpeg.len());
    out.extend_from_slice(&window_id.to_be_bytes());
    out.extend_from_slice(jpeg);
    out
}

/// Parses a kind 3 payload: `None` unless there is at least one image byte.
pub fn decode_thumbnail(bytes: &[u8]) -> Option<(u32, &[u8])> {
    if bytes.len() <= 4 {
        return None;
    }
    Some((u32::from_be_bytes(bytes[..4].try_into().ok()?), &bytes[4..]))
}

/// Kind 4: an app's icon, the bundle ID (u16 BE length + UTF-8) then PNG bytes. `None` for an ID
/// over 65,535 bytes.
pub fn encode_icon(bundle_id: &str, png: &[u8]) -> Option<Vec<u8>> {
    let id = bundle_id.as_bytes();
    let mut out = Vec::with_capacity(2 + id.len() + png.len());
    out.extend_from_slice(&u16::try_from(id.len()).ok()?.to_be_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(png);
    Some(out)
}

/// Parses a kind 4 payload: `None` unless the ID is UTF-8 and at least one image byte follows.
pub fn decode_icon(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let len = usize::from(u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?));
    if bytes.len() <= 2 + len {
        return None;
    }
    let id = std::str::from_utf8(&bytes[2..2 + len]).ok()?;
    Some((id, &bytes[2 + len..]))
}

/// The pointer's picture as kind 14 carries it.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorShape<'a> {
    /// The hotspot, in points (logical pixels) from the picture's top left.
    pub hotspot: (f32, f32),
    /// The picture's size in points; the PNG has its own pixels (usually 2× on a Retina device).
    pub size: (f32, f32),
    /// The picture.
    pub png: &'a [u8],
}

/// Kind 14: hot x, hot y, width, height as `f32` big-endian, then PNG bytes.
pub fn encode_cursor_shape(shape: &CursorShape<'_>) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + shape.png.len());
    for v in [shape.hotspot.0, shape.hotspot.1, shape.size.0, shape.size.1] {
        out.extend_from_slice(&v.to_bits().to_be_bytes());
    }
    out.extend_from_slice(shape.png);
    out
}

/// Parses a kind 14 payload: `None` unless at least one image byte follows the 16.
pub fn decode_cursor_shape(bytes: &[u8]) -> Option<CursorShape<'_>> {
    if bytes.len() <= 16 {
        return None;
    }
    let f = |i: usize| f32::from_bits(u32::from_be_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap_or_default()));
    Some(CursorShape { hotspot: (f(0), f(1)), size: (f(2), f(3)), png: &bytes[16..] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_round_trip() {
        let bytes = encode_thumbnail(0x0102_0304, &[0xFF, 0xD8]);
        assert_eq!(bytes, [1, 2, 3, 4, 0xFF, 0xD8]);
        assert_eq!(decode_thumbnail(&bytes), Some((0x0102_0304, &[0xFF, 0xD8][..])));
        assert_eq!(decode_thumbnail(&[1, 2, 3, 4]), None);
    }

    #[test]
    fn icon_round_trip() {
        let bytes = encode_icon("org.gnome.Nautilus", &[0x89, b'P']).unwrap();
        assert_eq!(&bytes[..2], &[0, 18]);
        assert_eq!(decode_icon(&bytes), Some(("org.gnome.Nautilus", &[0x89, b'P'][..])));
        assert_eq!(decode_icon(&[0, 2, b'a', b'b']), None, "no image bytes");
        assert_eq!(decode_icon(&[0, 9, b'a']), None, "truncated id");
    }

    #[test]
    fn cursor_shape_round_trip() {
        let shape = CursorShape { hotspot: (4.0, 4.5), size: (24.0, 24.0), png: &[0x89, b'P', b'N', b'G'] };
        let bytes = encode_cursor_shape(&shape);
        assert_eq!(&bytes[..8], &[0x40, 0x80, 0, 0, 0x40, 0x90, 0, 0], "f32 big-endian: 4.0, 4.5");
        assert_eq!(bytes.len(), 20);
        assert_eq!(decode_cursor_shape(&bytes), Some(shape));
        assert_eq!(decode_cursor_shape(&bytes[..16]), None, "no picture");
    }
}
