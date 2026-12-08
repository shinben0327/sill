//! A stream's pictures as the coordinator sees them: what a running capture reports, and where a
//! window's frame is in the picture a desktop gives of it. No encoder or desktop here: each
//! platform's capture fills these in.

use sill_protocol::video::AccessUnit;

/// What the pipeline reports.
#[derive(Debug)]
pub enum CaptureEvent {
    /// One encoded picture.
    Frame(AccessUnit),
    /// The pipeline stopped (an error, or the stream ended).
    Ended(String),
}

/// The part of the source to keep, in source pixels: a window's frame, without the shadows
/// around it, inside the larger picture Mutter sends for a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    /// From the left edge.
    pub left: u32,
    /// From the top edge.
    pub top: u32,
    /// Width kept.
    pub width: u32,
    /// Height kept.
    pub height: u32,
}

impl Crop {
    /// `videocrop`'s four edges for a source of `width`×`height`: the region moved and cut to fit
    /// inside it, and even (4:2:0 video halves both directions).
    pub fn edges(self, width: u32, height: u32) -> [u32; 4] {
        let fit = |offset: u32, kept: u32, total: u32| {
            let kept = kept.min(total) & !1;
            let offset = offset.min(total - kept) & !1;
            (offset, total - kept - offset)
        };
        let (left, right) = fit(self.left, self.width, width);
        let (top, bottom) = fit(self.top, self.height, height);
        [left, right, top, bottom]
    }
}

/// A window's frame in Mutter's picture of it, in logical pixels: `offset` is its top left from
/// the window's buffer's (the shadows' width), `size` the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// The frame's top left from the buffer's.
    pub offset: (i32, i32),
    /// The frame's size.
    pub size: (i32, i32),
}

/// Where a window's frame is in the source's pixels, and the source's pixels per logical pixel
/// ([`place`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    /// The part kept, as `videocrop` keeps it (even, inside the source).
    pub crop: Crop,
    /// The source's pixels per logical pixel.
    pub scale: f64,
}

/// Where `frame` is in a window's picture of `source` pixels, `picture_width` logical pixels
/// wide (`None`: at `scale`).
///
/// Mutter draws a window into its picture at a whole scale, the monitor's rounded up (2 on a
/// monitor at 133 %), in a picture of the monitor's logical size at that scale, so the frame's
/// place in it is not its place at the monitor's own scale (2026-12-07: the device saw the top
/// left two thirds of each window, "zoomed in").
pub fn place(frame: Frame, source: (u32, u32), picture_width: Option<i32>, scale: f64) -> Placed {
    let scale = picture_width.filter(|w| *w > 0 && source.0 > 0).map_or(scale, |w| f64::from(source.0) / f64::from(w));
    let wanted = crate::screen::window_crop(frame.offset, frame.size, scale);
    let [left, right, top, bottom] = wanted.edges(source.0, source.1);
    let crop =
        Crop { left, top, width: source.0.saturating_sub(left + right), height: source.1.saturating_sub(top + bottom) };
    Placed { crop, scale }
}

#[cfg(test)]
mod crop_tests {
    use super::{place, Crop, Frame};

    #[test]
    fn a_window_is_found_at_the_scale_mutter_drew_it() {
        // A maximised window on a 2560×1600 monitor at 133 % (1920×1200 logical): Mutter's
        // picture is 3840×2400, the window in it at 2.
        let frame = Frame { offset: (0, 0), size: (1871, 1168) };
        let placed = place(frame, (3840, 2400), Some(1920), 4.0 / 3.0);
        assert!((placed.scale - 2.0).abs() < 1e-9);
        assert_eq!(placed.crop, Crop { left: 0, top: 0, width: 3742, height: 2336 });
        // With shadows around it, at 1.
        let frame = Frame { offset: (14, 12), size: (364, 85) };
        let placed = place(frame, (1280, 800), Some(1280), 1.0);
        assert_eq!(placed.crop, Crop { left: 14, top: 12, width: 364, height: 86 });
        // The picture's width unknown: the scale given.
        assert!((place(frame, (2560, 1600), None, 2.0).scale - 2.0).abs() < 1e-9);
    }

    #[test]
    fn a_crop_fits_inside_the_source_and_is_even() {
        let frame = Crop { left: 14, top: 12, width: 364, height: 86 };
        assert_eq!(frame.edges(1280, 800), [14, 1280 - 14 - 364, 12, 800 - 12 - 86]);
        let odd = Crop { left: 15, top: 13, width: 365, height: 87 };
        assert_eq!(odd.edges(1280, 800), [14, 1280 - 14 - 364, 12, 800 - 12 - 86], "even, never past the region");
        let off_edge = Crop { left: 1200, top: 0, width: 200, height: 900 };
        assert_eq!(off_edge.edges(1280, 800), [1080, 0, 0, 0], "moved back inside");
    }
}
