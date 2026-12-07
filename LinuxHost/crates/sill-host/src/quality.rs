//! What a stream runs at, from the host's settings (kind 16/17), the devices' viewports and what
//! the screen can give: frame rate, bitrate, sharpness ("capture scale") and the encoder's
//! speed preference. The Mac's rules (`StreamCoordinator.streamRate`, `streamBitrate`,
//! `CaptureScale.effective`, `restartNeeded`), as pure functions.

use crate::config;

/// The lowest frame rate a device's wish takes the stream to.
pub const MIN_FPS: u32 = 24;
/// The fastest the software encoder is asked to go.
pub const SOFTWARE_MAX_FPS: u32 = 60;

/// What the coordinator asks the screen for; the screen holds it to what it can do
/// ([`held`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wanted {
    /// Frames per second.
    pub fps: u32,
    /// Bits per second at 60 fps (the settings' knob; [`bitrate_at`] scales it).
    pub bitrate: u32,
    /// Pixels per logical pixel wanted: 2 ("Retina": the screen's own) or 1 ("Standard").
    pub capture_scale: f64,
    /// Prefer encoding speed over quality.
    pub prioritize_speed: bool,
}

impl Wanted {
    /// From the settings and the frame rates the devices' viewports ask for (`None`: a device
    /// that said none, counted as 60).
    pub fn from_settings(stream: &config::Stream, device_fps: impl IntoIterator<Item = Option<i64>>) -> Wanted {
        Wanted {
            fps: wanted_fps(stream.max_fps, device_fps),
            bitrate: u32::try_from(stream.bitrate).unwrap_or(15_000_000),
            capture_scale: stream.capture_scale,
            prioritize_speed: stream.prioritize_speed,
        }
    }

    /// Whether a running stream must start again for `self` (a new rate, sharpness or speed);
    /// a new bitrate alone is changed while it runs.
    pub fn needs_restart_from(&self, running: &Wanted) -> bool {
        self.fps != running.fps
            || (self.capture_scale - running.capture_scale).abs() > f64::EPSILON
            || self.prioritize_speed != running.prioritize_speed
    }
}

/// The settings' cap, held to what the devices want: the fastest device's rate (60 for one
/// that says nothing), never under [`MIN_FPS`].
pub fn wanted_fps(max_fps: i64, device_fps: impl IntoIterator<Item = Option<i64>>) -> u32 {
    let fastest = device_fps.into_iter().map(|f| f.unwrap_or(60)).max().unwrap_or(60);
    let wanted = max_fps.min(fastest.max(i64::from(MIN_FPS)));
    u32::try_from(wanted.clamp(i64::from(MIN_FPS), 240)).unwrap_or(60)
}

/// What the screen runs `wanted` at: no faster than the monitor refreshes (Mutter sends no more)
/// and than [`SOFTWARE_MAX_FPS`] in software; no sharper than the source's own pixels, and at
/// most 1 in software (the Mac's rule: the software encoder gets Standard).
pub fn held(wanted: Wanted, refresh_hz: Option<f64>, software: bool) -> Wanted {
    let mut fps = wanted.fps;
    if let Some(hz) = refresh_hz.filter(|hz| hz.is_finite() && *hz >= 1.0) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a refresh rate
        let hz = hz.round() as u32;
        fps = fps.min(hz.max(MIN_FPS));
    }
    if software {
        fps = fps.min(SOFTWARE_MAX_FPS);
    }
    let capture_scale = if software { wanted.capture_scale.min(1.0) } else { wanted.capture_scale };
    Wanted { fps, capture_scale, ..wanted }
}

/// The encoder's bitrate for the knob at `fps`: the knob is per 60 fps, so each frame keeps its
/// share of bits at 120.
pub fn bitrate_at(knob: u32, fps: u32) -> u32 {
    u32::try_from(u64::from(knob) * u64::from(fps) / 60).unwrap_or(u32::MAX)
}

/// The size to scale a source of `pixels` at `source_scale` pixels per logical pixel to, so it
/// runs at `capture_scale` (the knob held to the source's own: `min`); `None` when it runs at its
/// own size. Sides are even.
pub fn scaled(pixels: (u32, u32), source_scale: f64, capture_scale: f64) -> Option<(u32, u32)> {
    let ok = |s: f64| s.is_finite() && s > 0.0;
    if !ok(source_scale) || !ok(capture_scale) || capture_scale >= source_scale - 1e-6 {
        return None;
    }
    let factor = capture_scale / source_scale;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // smaller than the source
    let side = |v: u32| {
        let s = (f64::from(v) * factor).round() as u32;
        (s + s % 2).max(2)
    };
    Some((side(pixels.0), side(pixels.1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_follows_the_fastest_device_under_the_cap() {
        assert_eq!(wanted_fps(120, [Some(120), Some(60)]), 120, "a ProMotion iPad");
        assert_eq!(wanted_fps(60, [Some(120)]), 60, "the cap");
        assert_eq!(wanted_fps(120, [None]), 60, "a device that says nothing counts as 60");
        assert_eq!(wanted_fps(120, []), 60);
        assert_eq!(wanted_fps(120, [Some(10)]), MIN_FPS, "Low Power Mode, held to 24");
    }

    #[test]
    fn the_screen_holds_the_rate_and_sharpness() {
        let w = Wanted { fps: 120, bitrate: 15_000_000, capture_scale: 2.0, prioritize_speed: false };
        assert_eq!(held(w, Some(60.0), false).fps, 60, "a 60 Hz monitor gives no more");
        assert_eq!(held(w, Some(143.9), false).fps, 120);
        assert_eq!(held(w, None, true).fps, 60, "software");
        assert!((held(w, None, true).capture_scale - 1.0).abs() < f64::EPSILON, "software runs Standard");
    }

    #[test]
    fn the_bitrate_is_per_sixty_frames() {
        assert_eq!(bitrate_at(15_000_000, 60), 15_000_000);
        assert_eq!(bitrate_at(15_000_000, 120), 30_000_000);
        assert_eq!(bitrate_at(150_000_000, 240), 600_000_000);
    }

    #[test]
    fn standard_scales_a_sharp_source_down() {
        assert_eq!(scaled((2560, 1600), 4.0 / 3.0, 2.0), None, "Retina: the source's own pixels");
        assert_eq!(scaled((2560, 1600), 4.0 / 3.0, 1.0), Some((1920, 1200)), "Standard on a 133 % monitor");
        assert_eq!(scaled((1600, 1200), 2.0, 1.0), Some((800, 600)));
        assert_eq!(scaled((1280, 800), 1.0, 1.0), None, "a 100 % monitor is Standard already");
        assert_eq!(scaled((501, 301), 2.0, 1.0), Some((252, 152)), "even sides");
    }

    #[test]
    fn rate_sharpness_and_speed_restart_the_bitrate_does_not() {
        let w = Wanted { fps: 60, bitrate: 15_000_000, capture_scale: 2.0, prioritize_speed: false };
        assert!(!Wanted { bitrate: 40_000_000, ..w }.needs_restart_from(&w));
        assert!(Wanted { fps: 120, ..w }.needs_restart_from(&w));
        assert!(Wanted { capture_scale: 1.0, ..w }.needs_restart_from(&w));
        assert!(Wanted { prioritize_speed: true, ..w }.needs_restart_from(&w));
    }
}
