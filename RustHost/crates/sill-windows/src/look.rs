//! How the tray looks (`StatusGlyph` on the Mac, the GNOME menu's icon): Sill's glyph in each
//! state, drawn in the taskbar's colour, and the tooltip. Pure: the tray itself is `tray`.

use sill_core::menu::{status_line, Status};

/// The glyph in each state: idle, a device connected, streaming (the GNOME extension's icons,
/// drawn from Sill.app's menu bar glyph).
pub const GLYPHS: [&str; 3] = [
    include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/icons/sill-symbolic.svg"),
    include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/icons/sill-connected-symbolic.svg"),
    include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/icons/sill-streaming-symbolic.svg"),
];

/// Sill's app icon (the iPhone app's and the site's), for the pairing window's title bar and
/// taskbar button.
pub const APP_ICON: &str = include_str!("../../../../design/AppIcon.svg");

/// The app icon's corner radius over its side: the rounded square the Mac and iPhone mask it
/// with (the picture itself is square to its edges).
const APP_ICON_CORNER: f64 = 0.2237;

/// [`APP_ICON`] drawn by [`sill_core::ui::render_svg`] (premultiplied RGBA, `side`×`side`) as
/// an icon's BGRA: straight alpha, its corners rounded (smoothly, a pixel's coverage at a time).
pub fn app_icon_pixels(rgba: &[u8], side: u32) -> Vec<u8> {
    let n = f64::from(side);
    let r = n * APP_ICON_CORNER;
    rgba.chunks_exact(4)
        .enumerate()
        .flat_map(|(i, p)| {
            let index = u32::try_from(i).unwrap_or(u32::MAX);
            // Pixel centres; the distance past a corner's circle, inside the corner's square.
            let (x, y) = (f64::from(index % side.max(1)) + 0.5, f64::from(index / side.max(1)) + 0.5);
            let dx = (r - x).max(x - (n - r)).max(0.0);
            let dy = (r - y).max(y - (n - r)).max(0.0);
            let coverage = (r - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // within 0..=255
            let alpha = (f64::from(p[3]) * coverage).round() as u8;
            let straight = |c: u8| {
                if p[3] == 0 {
                    0
                } else {
                    u8::try_from(u32::from(c) * 255 / u32::from(p[3])).unwrap_or(255)
                }
            };
            [straight(p[2]), straight(p[1]), straight(p[0]), alpha]
        })
        .collect()
}

/// The sizes in `Sill.ico`, the icon `Sill.exe` carries (Explorer, the Start menu, the taskbar
/// and Alt+Tab, at 100 % to 400 %).
pub const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

/// An `.ico` file of `images` (each its side and straight-alpha BGRA, rows top first, as
/// [`app_icon_pixels`] makes), each as an uncompressed 32-bit bitmap.
pub fn ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let u16le = |v: usize| u16::try_from(v).unwrap_or(u16::MAX).to_le_bytes();
    let u32le = |v: usize| u32::try_from(v).unwrap_or(u32::MAX).to_le_bytes();
    // A bitmap's header, its pixels bottom row first, then its AND mask (1 bit a pixel, rows
    // padded to 32 bits), all clear: the alpha says what shows.
    let bitmaps: Vec<Vec<u8>> = images
        .iter()
        .map(|(side, bgra)| {
            let side = *side as usize;
            let mask = side.div_ceil(32) * 4 * side;
            let mut b = Vec::with_capacity(40 + bgra.len() + mask);
            b.extend(u32le(40));
            b.extend(u32le(side));
            b.extend(u32le(side * 2)); // the pixels' and the mask's heights together
            b.extend(u16le(1));
            b.extend(u16le(32));
            b.extend(u32le(0)); // BI_RGB
            b.extend(u32le(bgra.len() + mask));
            b.extend([0; 16]);
            for row in bgra.chunks_exact(side * 4).rev() {
                b.extend_from_slice(row);
            }
            b.resize(b.len() + mask, 0);
            b
        })
        .collect();
    let mut out = Vec::new();
    out.extend(u16le(0));
    out.extend(u16le(1)); // an icon
    out.extend(u16le(images.len()));
    let mut offset = 6 + 16 * images.len();
    for ((side, _), bitmap) in images.iter().zip(&bitmaps) {
        let byte = u8::try_from(*side).unwrap_or(0); // 256 is written 0
        out.extend([byte, byte, 0, 0]);
        out.extend(u16le(1));
        out.extend(u16le(32));
        out.extend(u32le(bitmap.len()));
        out.extend(u32le(offset));
        offset += bitmap.len();
    }
    for bitmap in bitmaps {
        out.extend(bitmap);
    }
    out
}

/// Which of [`GLYPHS`] shows `status`.
pub fn glyph(status: &Status) -> usize {
    match (status.connected.is_empty(), status.streaming.is_some()) {
        (true, _) => 0,
        (false, false) => 1,
        (false, true) => 2,
    }
}

/// The tooltip: the title and the status line, within the 127 characters Windows keeps.
pub fn tooltip(status: &Status) -> String {
    let full = format!("Sill · {}\n{}", status.name, status_line(status));
    let mut units = 0;
    full.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 127
        })
        .collect()
}

/// A glyph drawn by [`sill_core::ui::render_svg`] (premultiplied RGBA, any colour) as an icon's
/// BGRA in one colour, white on a dark taskbar and black on a light one, its shape in alpha.
pub fn icon_pixels(rgba: &[u8], light_taskbar: bool) -> Vec<u8> {
    let ink = if light_taskbar { 0 } else { 255 };
    rgba.chunks_exact(4).flat_map(|p| [ink, ink, ink, p[3]]).collect()
}

/// An opaque picture's premultiplied RGBA as the BGRA Windows draws.
pub fn bgra(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sill_core::menu::{ConnectedStatus, Facts};

    fn status() -> Status {
        let temp = tempfile::tempdir().unwrap();
        let host = sill_core::host::Host::load(sill_core::store::Store::open(temp.path()).unwrap()).unwrap();
        let mut s = sill_core::menu::status(&host, Facts::default());
        s.lock = "unlocked";
        s
    }

    #[tokio::test]
    async fn the_glyph_and_tooltip_follow_the_state() {
        let mut s = status();
        s.name = "Desk".into();
        assert_eq!((glyph(&s), tooltip(&s).as_str()), (0, "Sill · Desk\nNo device paired yet"));
        s.connected = vec![ConnectedStatus { name: "iPhone".into(), origin: "home".into() }];
        assert_eq!(glyph(&s), 1);
        s.streaming = Some("Notepad".into());
        assert_eq!(glyph(&s), 2);
        s.name = "é".repeat(200);
        assert_eq!(tooltip(&s).encode_utf16().count(), 127, "cut to what Windows keeps");
    }

    #[test]
    fn every_glyph_draws_and_takes_the_taskbar_s_colour() {
        for svg in GLYPHS {
            let rgba = sill_core::ui::render_svg(svg, 16, 16).unwrap();
            assert!(rgba.chunks(4).any(|p| p[3] > 0), "something drawn");
            let dark = icon_pixels(&rgba, false);
            assert!(dark.chunks(4).all(|p| p[..3] == [255, 255, 255]));
            assert_eq!(
                dark.chunks(4).map(|p| p[3]).collect::<Vec<_>>(),
                rgba.chunks(4).map(|p| p[3]).collect::<Vec<_>>()
            );
            assert!(icon_pixels(&rgba, true).chunks(4).all(|p| p[..3] == [0, 0, 0]));
        }
        assert_eq!(bgra(&[1, 2, 3, 255]), [3, 2, 1, 255]);
    }

    #[test]
    fn the_app_icon_draws_with_rounded_corners() {
        let side = 32;
        let rgba = sill_core::ui::render_svg(APP_ICON, side, side).unwrap();
        let px = app_icon_pixels(&rgba, side);
        let at = |x: u32, y: u32| &px[usize::try_from((y * side + x) * 4).unwrap()..][..4];
        assert_eq!(at(0, 0)[3], 0, "a corner is cut away");
        assert_eq!(at(31, 31)[3], 0);
        assert_eq!(at(16, 0)[3], 255, "an edge's middle is kept");
        assert_eq!(at(16, 16)[3], 255);
        // Premultiplied half-transparent red becomes straight red, in BGRA.
        assert_eq!(app_icon_pixels(&[128, 0, 0, 128], 1)[..3], [0, 0, 255]);
    }

    #[test]
    fn an_ico_holds_each_bitmap_bottom_row_first() {
        // 2×2: a top row of blue, a bottom row of red; and a 256 entry.
        let small = [[255, 0, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255], [0, 0, 255, 255]].concat();
        let file = ico(&[(2, small), (256, vec![7; 256 * 256 * 4])]);
        let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(file[..6], [0, 0, 1, 0, 2, 0]);
        assert_eq!(file[6..8], [2, 2], "the first entry's size");
        assert_eq!(file[22..24], [0, 0], "256 is written 0");
        let (size, at) = (u32_at(6 + 8), u32_at(6 + 12));
        assert_eq!(at, 6 + 32);
        assert_eq!(size, 40 + 16 + 8, "header, pixels, a mask of two 4-byte rows");
        assert_eq!((u32_at(at + 4), u32_at(at + 8)), (2, 4), "the height counts the mask");
        assert_eq!(file[at + 40..at + 44], [0, 0, 255, 255], "the bottom row (red) first");
        assert_eq!(file[at + 48..at + 52], [255, 0, 0, 255]);
        assert_eq!(u32_at(6 + 16 + 12), at + size, "the next bitmap follows");
        assert_eq!(file.len(), at + size + u32_at(6 + 16 + 8));
    }

    /// Writes `Sill.ico` (what `build.rs` puts in `Sill.exe`) from [`APP_ICON`]; run after the
    /// icon changes: `cargo test -p sill-windows --lib -- --ignored write_sill_ico`.
    #[test]
    #[ignore = "writes Sill.ico; run by hand when the app icon changes"]
    fn write_sill_ico() {
        let images: Vec<(u32, Vec<u8>)> = ICO_SIZES
            .iter()
            .map(|&side| (side, app_icon_pixels(&sill_core::ui::render_svg(APP_ICON, side, side).unwrap(), side)))
            .collect();
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/Sill.ico"), ico(&images)).unwrap();
    }
}
