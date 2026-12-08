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
}
