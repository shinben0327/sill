//! What the person at the host sees: the pairing code and QR code in the terminal, and a desktop
//! notification (`org.freedesktop.Notifications`) when a device asks to pair or pairs.

use qrcode::render::unicode;
use qrcode::QrCode;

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
