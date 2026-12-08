//! A streamed window sized to the device's panel, and put back afterwards (`WindowSizer` and
//! `WindowRestore` on the Mac, issue #57 there).
//!
//! A device says how big its panel is and at what text scale it wants the window (kind 9,
//! `Viewport.scale`: device points per desktop point). The streamed window is resized to the
//! panel divided by that scale, its top left kept (GNOME Shell keeps it on its monitor). A window
//! in full screen is left alone, and so is every window when the device gives no scale.
//!
//! When the window stops streaming it goes back to its own size, and to its old place unless it
//! was moved meanwhile. A window someone resized meanwhile is left as it is: their size wins. A
//! window that was maximized is maximized again.
//!
//! Pure: [`Fits`] decides, the coordinator acts through the desktop.

use std::collections::HashMap;

use sill_protocol::messages::Viewport;

/// A rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    /// Left.
    pub x: i32,
    /// Top.
    pub y: i32,
    /// Width.
    pub width: i32,
    /// Height.
    pub height: i32,
}

/// Sizes within this many logical pixels count as the same (apps round, snap to a grid).
pub const TOLERANCE: i32 = 2;

/// A window's frame and whether it is maximized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Frame {
    /// The frame in logical pixels.
    pub rect: Rect,
    /// Maximized.
    pub maximized: bool,
}

/// The size a device's panel asks for, in desktop logical pixels; `None` when it gives no text
/// scale (leave windows alone).
pub fn target(viewport: &Viewport) -> Option<(i32, i32)> {
    let scale = viewport.scale.filter(|s| s.is_finite() && *s > 0.0)?;
    #[allow(clippy::cast_possible_truncation)] // the viewport's sides and scales are held to sane ranges
    let side = |points: f64| (points / scale).round().clamp(1.0, 16_384.0) as i32;
    Some((side(viewport.width), side(viewport.height)))
}

fn same_size(a: Rect, b: Rect) -> bool {
    (a.width - b.width).abs() <= TOLERANCE && (a.height - b.height).abs() <= TOLERANCE
}

/// What to do to put a window back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restore {
    /// Place its frame here.
    Place(Rect),
    /// Maximize it.
    Maximize,
}

#[derive(Debug, Clone)]
struct Entry {
    /// The frame before the first fit.
    before: Frame,
    /// The frame the window took after the last fit, once seen.
    after: Option<Rect>,
    /// Someone changed its size after it took ours: it is theirs now.
    touched: bool,
}

/// The windows this host has sized.
#[derive(Debug, Default)]
pub struct Fits {
    entries: HashMap<u64, Entry>,
}

impl Fits {
    /// The frame to give window `key` so it fits `size`, or `None` to leave it (full screen,
    /// already that size). A window fitted before keeps the frame it had before the first fit.
    pub fn fit(&mut self, key: u64, now: Frame, fullscreen: bool, size: (i32, i32)) -> Option<Rect> {
        if fullscreen {
            return None;
        }
        let wanted = Rect { x: now.rect.x, y: now.rect.y, width: size.0, height: size.1 };
        if same_size(now.rect, wanted) && !now.maximized {
            return None;
        }
        let entry = self.entries.entry(key).or_insert(Entry { before: now, after: None, touched: false });
        entry.after = None;
        entry.touched = false;
        Some(wanted)
    }

    /// A window's frame as the desktop lists it now: the size it took after a fit, or a size
    /// someone gave it later.
    pub fn observe(&mut self, key: u64, now: Rect) {
        let Some(entry) = self.entries.get_mut(&key) else { return };
        match entry.after {
            None if !same_size(now, entry.before.rect) || entry.before.maximized => entry.after = Some(now),
            Some(after) if !same_size(now, after) => entry.touched = true,
            // Moved only, or not changed: `restore` compares its place with the one it took.
            Some(_) | None => {}
        }
    }

    /// Forgets a window that closed.
    pub fn forget(&mut self, key: u64) {
        self.entries.remove(&key);
    }

    /// Whether this host sized `key` and has not put it back.
    pub fn holds(&self, key: u64) -> bool {
        self.entries.contains_key(&key)
    }

    /// What puts back every sized window but `keep`, given where each is now (`None`: gone).
    /// Their entries are dropped.
    pub fn restore(&mut self, keep: Option<u64>, now: impl Fn(u64) -> Option<Rect>) -> Vec<(u64, Restore)> {
        let keys: Vec<u64> = self.entries.keys().copied().filter(|k| Some(*k) != keep).collect();
        let mut out = Vec::new();
        for key in keys {
            let Some(entry) = self.entries.remove(&key) else { continue };
            let (Some(current), Some(after)) = (now(key), entry.after) else { continue };
            if entry.touched || !same_size(current, after) {
                continue; // resized by someone since: theirs
            }
            if entry.before.maximized {
                out.push((key, Restore::Maximize));
                continue;
            }
            // Its own size; its old place unless it was moved meanwhile.
            let moved = (current.x, current.y) != (after.x, after.y);
            let (x, y) = if moved { (current.x, current.y) } else { (entry.before.rect.x, entry.before.rect.y) };
            out.push((key, Restore::Place(Rect { x, y, ..entry.before.rect })));
        }
        out.sort_by_key(|(k, _)| *k);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect { x, y, width, height }
    }

    fn frame(r: Rect) -> Frame {
        Frame { rect: r, maximized: false }
    }

    fn viewport(width: f64, height: f64, scale: Option<f64>) -> Viewport {
        Viewport { width, height, scale, local_cursor: None, fps: None, room: None, screen: None }
    }

    #[test]
    fn the_panel_at_the_text_scale_and_nothing_without_one() {
        assert_eq!(target(&viewport(390.0, 700.0, Some(1.0))), Some((390, 700)));
        assert_eq!(target(&viewport(390.0, 700.0, Some(0.75))), Some((520, 933)), "smaller text: a bigger window");
        assert_eq!(target(&viewport(390.0, 700.0, None)), None);
    }

    #[test]
    fn fits_then_goes_back_to_its_size_and_place() {
        let mut fits = Fits::default();
        let before = rect(100, 80, 1200, 800);
        let asked = fits.fit(7, frame(before), false, (390, 700));
        assert_eq!(asked, Some(rect(100, 80, 390, 700)), "top left kept");
        fits.observe(7, rect(100, 80, 390, 700));
        assert!(fits.holds(7));
        assert_eq!(fits.restore(None, |_| Some(rect(100, 80, 390, 700))), [(7, Restore::Place(before))]);
        assert!(!fits.holds(7));
    }

    #[test]
    fn a_window_moved_meanwhile_keeps_its_place_and_one_resized_is_left() {
        let mut fits = Fits::default();
        let before = rect(100, 80, 1200, 800);
        fits.fit(1, frame(before), false, (390, 700));
        fits.observe(1, rect(100, 80, 390, 700));
        fits.observe(1, rect(300, 200, 390, 700)); // dragged
        assert_eq!(
            fits.restore(None, |_| Some(rect(300, 200, 390, 700))),
            [(1, Restore::Place(rect(300, 200, 1200, 800)))]
        );

        fits.fit(2, frame(before), false, (390, 700));
        fits.observe(2, rect(100, 80, 390, 700));
        fits.observe(2, rect(100, 80, 640, 700)); // someone made it wider
        assert_eq!(fits.restore(None, |_| Some(rect(100, 80, 640, 700))), []);
    }

    #[test]
    fn refits_keep_the_first_frame_and_the_streamed_window_is_kept() {
        let mut fits = Fits::default();
        let before = rect(0, 0, 1200, 800);
        fits.fit(1, frame(before), false, (390, 700));
        fits.observe(1, rect(0, 0, 390, 700));
        // The device rotates: a new size, the same way back.
        assert_eq!(fits.fit(1, frame(rect(0, 0, 390, 700)), false, (844, 390)), Some(rect(0, 0, 844, 390)));
        fits.observe(1, rect(0, 0, 844, 390));
        assert_eq!(fits.restore(Some(1), |_| Some(rect(0, 0, 844, 390))), [], "still streamed");
        assert_eq!(fits.restore(None, |_| Some(rect(0, 0, 844, 390))), [(1, Restore::Place(before))]);
    }

    #[test]
    fn full_screen_same_size_refused_gone_and_maximized() {
        let mut fits = Fits::default();
        assert_eq!(fits.fit(1, frame(rect(0, 0, 800, 600)), true, (390, 700)), None, "full screen: left alone");
        assert_eq!(fits.fit(2, frame(rect(0, 0, 391, 699)), false, (390, 700)), None, "already that size");

        // An app that refuses the size: nothing to put back.
        fits.fit(3, frame(rect(0, 0, 800, 600)), false, (390, 700));
        fits.observe(3, rect(0, 0, 800, 600));
        // A window that closed: nothing to put back.
        fits.fit(4, frame(rect(0, 0, 800, 600)), false, (390, 700));
        fits.observe(4, rect(0, 0, 390, 700));
        // A maximized window is resized, and maximized again afterwards.
        let maximized = Frame { rect: rect(0, 32, 1280, 768), maximized: true };
        assert_eq!(
            fits.fit(5, maximized, false, (1280, 768)),
            Some(rect(0, 32, 1280, 768)),
            "unmaximized even at its size"
        );
        fits.observe(5, rect(0, 32, 1280, 768));
        let now = |k| match k {
            3 => Some(rect(0, 0, 800, 600)),
            5 => Some(rect(0, 32, 1280, 768)),
            _ => None,
        };
        assert_eq!(fits.restore(None, now), [(5, Restore::Maximize)]);
    }
}
