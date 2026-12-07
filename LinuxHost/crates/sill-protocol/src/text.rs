//! Text a peer supplies about itself (a device's name and model) before it reaches a log line or
//! the host's UI: `SafeText` in `Sources/StreamProtocol/SafeText.swift`.

use unicode_segmentation::UnicodeSegmentation as _;

/// The longest label kept, in characters (grapheme clusters).
pub const LABEL_LIMIT: usize = 64;

/// Whether `c` is a format character (Unicode general category Cf), or a private-use or
/// noncharacter code point, which a label drops. The list is Unicode 15's Cf set.
fn is_dropped_format(c: char) -> bool {
    matches!(u32::from(c),
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F
        // private use
        | 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD
        // noncharacters
        | 0xFDD0..=0xFDEF | 0xFFFE..=0xFFFF)
}

/// `text` as a one-line label (`SafeText.label`): every kind of whitespace becomes one space,
/// control and format characters (bidirectional overrides, zero-width characters) are removed,
/// runs of spaces collapse, the ends are trimmed, and at most `limit` grapheme clusters are kept.
/// Empty when nothing printable was sent.
pub fn label(text: &str, limit: usize) -> String {
    let mut out = String::with_capacity(text.len().min(limit * 4));
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if c.is_control() || is_dropped_format(c) {
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    if out.graphemes(true).count() > limit {
        out = out.graphemes(true).take(limit).collect();
        while out.ends_with(' ') {
            out.pop();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_like_safetext() {
        assert_eq!(label("  iPad\n\tPro  ", LABEL_LIMIT), "iPad Pro");
        assert_eq!(label("i\u{202E}daP", LABEL_LIMIT), "idaP");
        assert_eq!(label("a\u{200B}b\u{00A0}c", LABEL_LIMIT), "ab c");
        assert_eq!(label("\u{0007}\u{FEFF}", LABEL_LIMIT), "");
        assert_eq!(label("abcdef", 3), "abc");
        assert_eq!(label("ab cd", 3), "ab");
        let accented = "e\u{301}";
        assert_eq!(
            label(&accented.repeat(3), 2),
            accented.repeat(2),
            "a letter keeps its combining mark"
        );
        // As in Swift, U+200D ZERO WIDTH JOINER is a format character and is dropped, so a joined
        // emoji family falls apart into its members.
        assert_eq!(label("👨\u{200D}👩", 64), "👨👩");
    }
}
