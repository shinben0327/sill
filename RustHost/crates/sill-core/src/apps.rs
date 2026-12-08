//! The installed apps as a platform lists them, for a device's "All apps" drawer (kind 5) and
//! their icons (kind 4) (`InstalledApps` and the catalog's icons on the Mac).

use std::collections::HashMap;

use resvg::tiny_skia;
use sill_protocol::messages::AppInfo;

/// Icons are this many pixels square.
pub const ICON_SIZE: u32 = 64;

/// The apps and their icons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Apps {
    /// By name, case ignored.
    pub list: Vec<AppInfo>,
    /// PNGs by app ID.
    pub icons: HashMap<String, Vec<u8>>,
}

/// An icon as Windows draws one (rows top first, BGRA with premultiplied alpha) as a PNG of
/// [`ICON_SIZE`] pixels square, the picture centred. A picture whose alpha is 0 everywhere has
/// none (old icons drawn without it) and is opaque.
pub fn png_from_bgra(width: u32, height: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    let dimensions = tiny_skia::IntSize::from_wh(width, height)?;
    if bgra.len() != usize::try_from(u64::from(width) * u64::from(height) * 4).ok()? {
        return None;
    }
    let opaque = bgra.chunks_exact(4).all(|p| p[3] == 0);
    let rgba: Vec<u8> = bgra
        .chunks_exact(4)
        .flat_map(|p| {
            let a = if opaque { 255 } else { p[3] };
            // Premultiplied: no channel above its alpha.
            [p[2].min(a), p[1].min(a), p[0].min(a), a]
        })
        .collect();
    let image = tiny_skia::Pixmap::from_vec(rgba, dimensions)?;
    let mut out = tiny_skia::Pixmap::new(ICON_SIZE, ICON_SIZE)?;
    #[allow(clippy::cast_precision_loss)] // icon sizes
    let (w, h, side) = (width as f32, height as f32, ICON_SIZE as f32);
    let scale = (side / w).min(side / h);
    let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    let at = tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, (side - w * scale) / 2.0, (side - h * scale) / 2.0);
    out.draw_pixmap(0, 0, image.as_ref(), &paint, at, None);
    out.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_windows_icon_becomes_a_square_png_and_one_without_alpha_is_opaque() {
        // 2×1: a blue pixel and a half-transparent red one (premultiplied).
        let png = png_from_bgra(2, 1, &[255, 0, 0, 255, 0, 0, 128, 128]).unwrap();
        let back = tiny_skia::Pixmap::decode_png(&png).unwrap();
        assert_eq!((back.width(), back.height()), (ICON_SIZE, ICON_SIZE));
        let at = |x: u32, y: u32| back.pixel(x, y).unwrap();
        assert_eq!(at(0, 0).alpha(), 0, "letterboxed above");
        assert_eq!((at(5, 32).blue(), at(5, 32).alpha()), (255, 255));
        assert!(at(60, 32).alpha() < 255 && at(60, 32).red() > 0);

        let png = png_from_bgra(1, 1, &[10, 20, 30, 0]).unwrap();
        let back = tiny_skia::Pixmap::decode_png(&png).unwrap();
        assert_eq!(back.pixel(32, 32).unwrap().alpha(), 255, "no alpha anywhere: opaque");

        assert!(png_from_bgra(2, 2, &[0; 4]).is_none(), "too few bytes");
    }
}
