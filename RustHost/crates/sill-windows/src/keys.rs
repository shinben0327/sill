//! Core's input in Windows' terms, pure so it is tested on any machine: evdev key codes as
//! keyboard scan codes (`SendInput` with `KEYEVENTF_SCANCODE`, so the layout decides the
//! character, as a USB keyboard does), mouse buttons as `MOUSEEVENTF_*` flags, scroll pixels as
//! wheel units, and stream positions as `SendInput`'s 0–65535 virtual-desktop coordinates.

/// A key as `SendInput` takes it: its set-1 scan code and whether it is an extended key
/// (`E0`-prefixed, `KEYEVENTF_EXTENDEDKEY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scan {
    /// The scan code.
    pub code: u16,
    /// `E0`-prefixed.
    pub extended: bool,
}

/// What a trackpad gesture from a device does on Windows (`GestureChords` on the Mac, the
/// extension's views on GNOME): the keys of Windows' own shortcut, pressed in order and let go
/// in reverse (evdev codes, as [`scan_code`] takes), and what it opens, for the log. As Windows'
/// own touchpad gestures: three fingers up for Task View, down for the desktop.
///
/// | Gesture | Mac | Windows |
/// |---|---|---|
/// | swipe up | Mission Control | Task View (Win+Tab) |
/// | swipe down | App Exposé | show the desktop (Win+D; Windows has no App Exposé) |
/// | swipe left / right | the Space on the right / left | the virtual desktop on the right / left (Ctrl+Win+→ / ←) |
/// | pinch | Apps | Start (Win) |
/// | spread | Show Desktop | show the desktop (Win+D) |
pub fn gesture_chord(gesture: &str) -> Option<(&'static [u32], &'static str)> {
    const META: u32 = 125;
    const CTRL: u32 = 29;
    const TAB: u32 = 15;
    const D: u32 = 32;
    const LEFT: u32 = 105;
    const RIGHT: u32 = 106;
    Some(match gesture {
        "swipeUp" => (&[META, TAB], "Task View"),
        "swipeDown" | "spread" => (&[META, D], "the desktop"),
        "swipeLeft" => (&[CTRL, META, RIGHT], "the virtual desktop on the right"),
        "swipeRight" => (&[CTRL, META, LEFT], "the virtual desktop on the left"),
        "pinch" => (&[META], "Start"),
        _ => return None,
    })
}

/// The scan code of an evdev key code (`KEY_*` in `linux/input-event-codes.h`, what core's
/// keyboard makes from a HID usage). Codes 1–88 are set 1's own; the rest are mapped by hand.
/// `None` for a key Windows has no scan code for.
pub fn scan_code(evdev: u32) -> Option<Scan> {
    let plain = |code| Some(Scan { code, extended: false });
    let extended = |code| Some(Scan { code, extended: true });
    match evdev {
        // Escape (1) to F10 (68), Num Lock, Scroll Lock, the keypad, non-US \, F11, F12.
        1..=83 | 86..=88 => plain(u16::try_from(evdev).ok()?),
        89 => plain(0x73),                                           // Ro
        92 => plain(0x79),                                           // Henkan
        93 => plain(0x70),                                           // Katakana/Hiragana
        94 => plain(0x7B),                                           // Muhenkan
        96 => extended(0x1C),                                        // keypad Enter
        97 => extended(0x1D),                                        // Right Ctrl
        98 => extended(0x35),                                        // keypad /
        99 => extended(0x37),                                        // Print Screen
        100 => extended(0x38),                                       // Right Alt
        102 => extended(0x47),                                       // Home
        103 => extended(0x48),                                       // Up
        104 => extended(0x49),                                       // Page Up
        105 => extended(0x4B),                                       // Left
        106 => extended(0x4D),                                       // Right
        107 => extended(0x4F),                                       // End
        108 => extended(0x50),                                       // Down
        109 => extended(0x51),                                       // Page Down
        110 => extended(0x52),                                       // Insert
        111 => extended(0x53),                                       // Delete
        113 => extended(0x20),                                       // Mute
        114 => extended(0x2E),                                       // Volume Down
        115 => extended(0x30),                                       // Volume Up
        116 => extended(0x5E),                                       // Power
        117 => plain(0x59),                                          // keypad =
        119 => plain(0x45), // Pause: its make code without Ctrl's E1 1D, which Windows reads as Pause
        122 => plain(0x72), // Hangeul
        123 => plain(0x71), // Hanja
        124 => plain(0x7D), // Yen
        125 => extended(0x5B), // Left Windows
        126 => extended(0x5C), // Right Windows
        127 => extended(0x5D), // Menu (Compose)
        163 => extended(0x19), // Next Track
        164 => extended(0x22), // Play/Pause
        165 => extended(0x10), // Previous Track
        166 => extended(0x24), // Stop
        183..=193 => plain(0x64 + u16::try_from(evdev - 183).ok()?), // F13–F23
        194 => plain(0x76), // F24
        _ => None,
    }
}

/// `MOUSEINPUT` flags and data for a button going down or up: (`dwFlags`, `mouseData`). `None`
/// for a button Windows has no flag for.
pub fn button(evdev: i32, down: bool) -> Option<(u32, u32)> {
    const LEFT: (u32, u32) = (0x0002, 0x0004);
    const RIGHT: (u32, u32) = (0x0008, 0x0010);
    const MIDDLE: (u32, u32) = (0x0020, 0x0040);
    const X: (u32, u32) = (0x0080, 0x0100);
    let ((press, release), data) = match evdev {
        0x110 => (LEFT, 0),
        0x111 => (RIGHT, 0),
        0x112 => (MIDDLE, 0),
        0x113 => (X, 1), // BTN_SIDE: back, XBUTTON1
        0x114 => (X, 2), // BTN_EXTRA: forward, XBUTTON2
        _ => return None,
    };
    Some((if down { press } else { release }, data))
}

/// One wheel notch.
pub const WHEEL_DELTA: f64 = 120.0;
/// Logical pixels a notch scrolls: about three lines of text, as Windows scrolls by default.
pub const PIXELS_PER_NOTCH: f64 = 48.0;

/// Scroll pixels into wheel units, carrying what is short of one unit to the next scroll.
#[derive(Debug, Default, Clone, Copy)]
pub struct Wheel {
    rest: (f64, f64),
}

impl Wheel {
    /// Core's scroll (`dx`, `dy` logical pixels, positive toward the document's end) as
    /// (`MOUSEEVENTF_HWHEEL`, `MOUSEEVENTF_WHEEL`) deltas: Windows' vertical wheel is positive
    /// away from the person, so toward the start.
    pub fn take(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        let x = self.rest.0 + dx * WHEEL_DELTA / PIXELS_PER_NOTCH;
        let y = self.rest.1 - dy * WHEEL_DELTA / PIXELS_PER_NOTCH;
        #[allow(clippy::cast_possible_truncation)] // a scroll is far from i32's range
        let (wx, wy) = (x.trunc() as i32, y.trunc() as i32);
        self.rest = (x - f64::from(wx), y - f64::from(wy));
        (wx, wy)
    }

    /// Forgets what was carried (a finger scroll ended).
    pub fn reset(&mut self) {
        self.rest = (0.0, 0.0);
    }
}

/// A rectangle in physical pixels on the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PixelRect {
    /// Left.
    pub x: i32,
    /// Top.
    pub y: i32,
    /// Width.
    pub width: i32,
    /// Height.
    pub height: i32,
}

/// Where stream pixel (`x`, `y`) of a stream showing `shown` (its picture `stream` pixels big) is,
/// in `SendInput`'s absolute coordinates over `desktop` (the virtual screen,
/// `MOUSEEVENTF_VIRTUALDESK`): 0 at its left or top edge, 65535 at its right or bottom.
pub fn absolute(x: f64, y: f64, stream: (u32, u32), shown: PixelRect, desktop: PixelRect) -> (i32, i32) {
    let scale = |v: f64, size: u32, length: i32| {
        if size == 0 {
            0.0
        } else {
            v * f64::from(length) / f64::from(size)
        }
    };
    let px = f64::from(shown.x) + scale(x, stream.0, shown.width);
    let py = f64::from(shown.y) + scale(y, stream.1, shown.height);
    let norm = |p: f64, origin: i32, length: i32| {
        let span = f64::from((length - 1).max(1));
        #[allow(clippy::cast_possible_truncation)] // clamped to 0–65535
        let v = ((p - f64::from(origin)) * 65535.0 / span).round().clamp(0.0, 65535.0) as i32;
        v
    };
    (norm(px, desktop.x, desktop.width), norm(py, desktop.y, desktop.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_their_scan_codes() {
        let plain = |code| Some(Scan { code, extended: false });
        let extended = |code| Some(Scan { code, extended: true });
        assert_eq!(scan_code(1), plain(0x01)); // Escape
        assert_eq!(scan_code(30), plain(0x1E)); // A
        assert_eq!(scan_code(28), plain(0x1C)); // Return
        assert_eq!(scan_code(29), plain(0x1D)); // Left Ctrl
        assert_eq!(scan_code(87), plain(0x57)); // F11
        assert_eq!(scan_code(96), extended(0x1C)); // keypad Enter, not Return
        assert_eq!(scan_code(97), extended(0x1D)); // Right Ctrl
        assert_eq!(scan_code(103), extended(0x48)); // Up, not keypad 8
        assert_eq!(scan_code(111), extended(0x53)); // Delete, not keypad .
        assert_eq!(scan_code(125), extended(0x5B)); // Left Windows
        assert_eq!(scan_code(183), plain(0x64)); // F13
        assert_eq!(scan_code(194), plain(0x76)); // F24
        assert_eq!(scan_code(84), None);
        assert_eq!(scan_code(0), None);
    }

    #[test]
    fn every_key_core_makes_has_a_scan_code() {
        for usage in 0..=0xFFu16 {
            if let Some(code) = sill_core::keys::evdev_code(usage) {
                // Power (0x66) has one too; only keys no PC keyboard sends are left out.
                assert!(scan_code(code).is_some(), "HID usage {usage:#04x} (evdev {code})");
            }
        }
    }

    #[test]
    fn buttons_have_their_flags() {
        assert_eq!(button(0x110, true), Some((0x0002, 0)));
        assert_eq!(button(0x110, false), Some((0x0004, 0)));
        assert_eq!(button(0x111, true), Some((0x0008, 0)));
        assert_eq!(button(0x113, true), Some((0x0080, 1)));
        assert_eq!(button(0x114, false), Some((0x0100, 2)));
        assert_eq!(button(0x115, true), None);
    }

    #[test]
    fn scrolls_become_wheel_units_with_the_rest_carried() {
        let mut wheel = Wheel::default();
        assert_eq!(wheel.take(0.0, 48.0), (0, -120), "a notch down");
        assert_eq!(wheel.take(0.0, -48.0), (0, 120), "a notch up");
        assert_eq!(wheel.take(24.0, 0.0), (60, 0), "half a notch right");
        // 0.3 px is 0.75 units: nothing, then the carried parts add up.
        assert_eq!(wheel.take(0.0, 0.3), (0, 0));
        assert_eq!(wheel.take(0.0, 0.3), (0, -1));
        wheel.reset();
        assert_eq!(wheel.take(0.0, 0.3), (0, 0));
    }

    #[test]
    fn stream_positions_land_on_the_virtual_desktop() {
        let desktop = PixelRect { x: -1920, y: 0, width: 1920 + 2560, height: 1440 };
        let primary = PixelRect { x: 0, y: 0, width: 2560, height: 1440 };
        // The primary monitor streamed at half size: its middle is the middle of the monitor.
        let (x, y) = absolute(640.0, 360.0, (1280, 720), primary, desktop);
        let px = -1920.0 + f64::from(x) * f64::from(desktop.width - 1) / 65535.0;
        let py = f64::from(y) * f64::from(desktop.height - 1) / 65535.0;
        assert!((px - 1280.0).abs() < 1.0 && (py - 720.0).abs() < 1.0, "({px}, {py})");
        // The desktop's corners are its ends, and beyond them is clamped.
        assert_eq!(absolute(0.0, 0.0, (1920, 1440), PixelRect { x: -1920, ..primary }, desktop), (0, 0));
        assert_eq!(absolute(1e6, 1e6, (1, 1), primary, desktop), (65535, 65535));
    }

    #[test]
    fn gestures_are_windows_own_shortcuts() {
        for g in ["swipeUp", "swipeDown", "swipeLeft", "swipeRight", "pinch", "spread"] {
            let (keys, _) = gesture_chord(g).unwrap();
            assert!(keys.iter().all(|k| scan_code(*k).is_some()), "{g}: every key has a scan code");
            assert!(keys.contains(&125), "{g}: with the Windows key");
        }
        assert_eq!(gesture_chord("swipeUp").unwrap().0, [125, 15]);
        assert_eq!(gesture_chord("swipeLeft").unwrap().0, [29, 125, 106], "to the right, as the Mac's Spaces");
        assert!(gesture_chord("twirl").is_none());
    }
}
