//! What the person at the host sees, for every platform: the pairing QR code as terminal text and
//! as SVG, and what is said about each host event ([`announce`]), which a platform prints and
//! shows as a notification.

use qrcode::render::unicode;
use qrcode::QrCode;

use crate::host::HostEvent;
use crate::pairing::CloseReason;

/// The QR code of `text` as terminal text (two rows of modules per line).
pub fn qr_text(text: &str) -> Option<String> {
    let code = QrCode::new(text.as_bytes()).ok()?;
    Some(
        code.render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build(),
    )
}

/// The QR code of `text` as an SVG document (dark on white), for the status menu.
pub fn qr_svg(text: &str) -> Option<String> {
    let code = QrCode::new(text.as_bytes()).ok()?;
    Some(code.render::<qrcode::render::svg::Color<'_>>().min_dimensions(256, 256).quiet_zone(true).build())
}

/// An SVG document drawn `width`×`height` pixels, stretched to fill them: rows top first, RGBA
/// with premultiplied alpha (for a platform that draws pictures itself, as Windows' tray icon and
/// pairing window do).
pub fn render_svg(svg: &str, width: u32, height: u32) -> Option<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    let size = tree.size();
    #[allow(clippy::cast_precision_loss)] // picture sizes
    let transform = tiny_skia::Transform::from_scale(width as f32 / size.width(), height as f32 / size.height());
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap.take())
}

/// What the host says about a host event: in the terminal, and as a desktop notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    /// For the terminal (the pairing code with its QR code, a line).
    pub text: String,
    /// For a notification: its summary and body.
    pub notice: Option<(String, String)>,
}

/// What to say about `event`; nothing for a pairing window closed for no reason worth a line.
pub fn announce(event: &HostEvent) -> Option<Announcement> {
    let plain = |text: &str| Some(Announcement { text: text.to_owned(), notice: None });
    match event {
        HostEvent::PairingOffer { code, url, seconds_left, asked_by } => {
            let grouped = sill_protocol::pairing::code::grouped(code);
            let minutes = seconds_left.div_ceil(60);
            let who = asked_by.as_deref().map(|n| format!("{n} asks to pair. ")).unwrap_or_default();
            let qr = asked_by.is_none().then(|| qr_text(url)).flatten();
            let scan = qr.map(|qr| format!("\nor scan this in Sill on the iPhone or iPad:\n{qr}")).unwrap_or_default();
            let text =
                format!("\n{who}Pair a device with this code (open for {minutes} min):\n\n    {grouped}\n{scan}");
            let notice = (format!("{who}Pairing code"), format!("Type {grouped} in Sill on your device."));
            Some(Announcement { text, notice: Some(notice) })
        }
        HostEvent::PairingWrongCode { tries_left } => plain(&format!(
            "A wrong code was typed ({tries_left} {} left).",
            if *tries_left == 1 { "try" } else { "tries" }
        )),
        HostEvent::PairingClosed(reason) => plain(match reason {
            CloseReason::Used => "Pairing done.",
            CloseReason::Expired => "The pairing code expired.",
            CloseReason::Stopped => "Pairing stopped after five wrong codes.",
            CloseReason::Cancelled => "Pairing cancelled.",
            CloseReason::Withdrawn => "The device no longer needs the code.",
            CloseReason::None => return None,
        }),
        HostEvent::Paired { name } => Some(Announcement {
            text: format!("Paired {name}."),
            notice: Some(("Paired".into(), format!("{name} can now use this computer with Sill."))),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_svg_draws_to_pixels() {
        let svg = qr_svg("https://example.com/pair").unwrap();
        let pixels = render_svg(&svg, 64, 64).unwrap();
        assert_eq!(pixels.len(), 64 * 64 * 4);
        assert_eq!(&pixels[..4], [255, 255, 255, 255], "the quiet zone is white");
        assert!(pixels.chunks(4).any(|p| p[..3] == [0, 0, 0]), "and the code dark");
        assert!(render_svg("not svg", 8, 8).is_none());
    }
}
