//! Binary image payloads: kind 3 thumbnails and kind 4 app icons (`ImageBlob` in
//! `Sources/StreamProtocol/Switcher.swift`).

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_round_trip() {
        let bytes = encode_thumbnail(0x0102_0304, &[0xFF, 0xD8]);
        assert_eq!(bytes, [1, 2, 3, 4, 0xFF, 0xD8]);
        assert_eq!(
            decode_thumbnail(&bytes),
            Some((0x0102_0304, &[0xFF, 0xD8][..]))
        );
        assert_eq!(decode_thumbnail(&[1, 2, 3, 4]), None);
    }

    #[test]
    fn icon_round_trip() {
        let bytes = encode_icon("org.gnome.Nautilus", &[0x89, b'P']).unwrap();
        assert_eq!(&bytes[..2], &[0, 18]);
        assert_eq!(
            decode_icon(&bytes),
            Some(("org.gnome.Nautilus", &[0x89, b'P'][..]))
        );
        assert_eq!(decode_icon(&[0, 2, b'a', b'b']), None, "no image bytes");
        assert_eq!(decode_icon(&[0, 9, b'a']), None, "truncated id");
    }
}
