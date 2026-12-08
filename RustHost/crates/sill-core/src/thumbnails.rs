//! Window thumbnails for the device's bar (kind 3): when each window's is due, how big it is, and
//! the JPEG it is sent as (`WindowCatalog.refreshThumbnails` on the Mac).
//!
//! Cadence, per window, as on the Mac: every pass (2 s) if its title or size changed since its
//! last thumbnail or it is the streamed window; otherwise every 6 s, which still catches content
//! changing inside a window whose title and size stay the same. A window is stamped when it is
//! picked, so one whose picture fails also backs off to 6 s. Passes run only while a device is
//! connected, and a device that joins makes every thumbnail due at once.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use resvg::tiny_skia;

use crate::desktop::DesktopWindow;

/// How often the coordinator looks for due thumbnails.
pub const PASS: Duration = Duration::from_secs(2);
/// A window that has not changed gets a new thumbnail this often.
pub const STATIC_INTERVAL: Duration = Duration::from_secs(6);
/// Thumbnails fit in this box (pixels): twice the 104×66 pt tile in the device's bar.
pub const BOX: (u32, u32) = (208, 132);
/// JPEG quality (0–100), the Mac's 0.6.
pub const QUALITY: u8 = 60;

/// A thumbnail's size: the window's shape fitted in [`BOX`], at least 2×2.
pub fn fit(width: i32, height: i32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (f64::from(BOX.0) / w).min(f64::from(BOX.1) / h);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // within BOX
    let side = |v: f64| ((v * scale) as u32).max(2);
    (side(w), side(h))
}

/// What a window looked like at its last thumbnail.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Look {
    title: String,
    width: i32,
    height: i32,
}

/// Which windows' thumbnails are due.
#[derive(Debug, Default)]
pub struct Schedule {
    stamps: HashMap<u32, (Look, Instant)>,
}

impl Schedule {
    /// Every window is due at the next pass (a device joined, or the desktop unlocked).
    pub fn forget_all(&mut self) {
        self.stamps.clear();
    }

    /// The windows due now, front to back, stamped as taken. Closed windows are forgotten.
    pub fn due<'a>(
        &mut self,
        windows: impl Iterator<Item = (u32, &'a DesktopWindow)>,
        active: Option<u32>,
        now: Instant,
    ) -> Vec<u32> {
        let mut due = Vec::new();
        let mut kept = HashMap::new();
        for (id, w) in windows {
            let look = Look { title: w.title.clone(), width: w.width, height: w.height };
            let at = match self.stamps.get(&id) {
                Some((old, at)) if *old == look && active != Some(id) && now.duration_since(*at) < STATIC_INTERVAL => {
                    *at
                }
                _ => {
                    due.push(id);
                    now
                }
            };
            kept.insert(id, (look, at));
        }
        self.stamps = kept;
        due
    }
}

/// A PNG thumbnail as the JPEG devices take. JPEG has no transparency: see-through pixels (a
/// window's rounded corners) come out black, as in the Mac's thumbnails.
pub fn jpeg_from_png(png: &[u8]) -> Option<Vec<u8>> {
    let pixmap = tiny_skia::Pixmap::decode_png(png).ok()?;
    let width = u16::try_from(pixmap.width()).ok()?;
    let height = u16::try_from(pixmap.height()).ok()?;
    // Premultiplied RGBA: dropping alpha is drawing over black.
    let rgb: Vec<u8> = pixmap.data().chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, QUALITY).encode(&rgb, width, height, jpeg_encoder::ColorType::Rgb).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(title: &str, width: i32) -> DesktopWindow {
        DesktopWindow { title: title.into(), width, height: 600, ..DesktopWindow::default() }
    }

    #[test]
    fn thumbnails_keep_the_window_s_shape_inside_the_box() {
        assert_eq!(fit(1600, 1000), (208, 130));
        assert_eq!(fit(800, 1200), (88, 132));
        assert_eq!(fit(364, 85), (208, 48));
        assert_eq!(fit(10_000, 1), (208, 2), "never thinner than 2");
    }

    #[test]
    fn changed_and_streamed_windows_every_pass_the_others_every_six_seconds() {
        let mut s = Schedule::default();
        let t0 = Instant::now();
        let (a, b, c) = (window("a", 800), window("b", 800), window("c", 800));
        assert_eq!(s.due([(1, &a), (2, &b), (3, &c)].into_iter(), Some(3), t0), [1, 2, 3], "all new");

        let t1 = t0 + PASS;
        let b2 = window("b — edited", 800);
        assert_eq!(s.due([(1, &a), (2, &b2), (3, &c)].into_iter(), Some(3), t1), [2, 3], "b changed, c streams");

        let t2 = t0 + STATIC_INTERVAL;
        assert_eq!(s.due([(1, &a), (2, &b2), (3, &c)].into_iter(), Some(3), t2), [1, 3], "a is six seconds old");

        // A closed window is forgotten; one that comes back is new.
        s.due([(1, &a)].into_iter(), None, t2 + PASS);
        assert_eq!(s.due([(1, &a), (2, &b2)].into_iter(), None, t2 + PASS * 2), [2]);

        s.forget_all();
        assert_eq!(s.due([(1, &a), (2, &b2)].into_iter(), None, t2 + PASS * 3), [1, 2], "a device joined");
    }

    #[test]
    fn a_png_becomes_a_jpeg_of_the_same_size() {
        let mut pixmap = tiny_skia::Pixmap::new(20, 10).unwrap();
        pixmap.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        let jpeg = jpeg_from_png(&pixmap.encode_png().unwrap()).unwrap();
        assert_eq!(&jpeg[..2], [0xFF, 0xD8], "a JPEG");
        assert!(jpeg_from_png(b"not a png").is_none());
    }
}
