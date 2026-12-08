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
}
