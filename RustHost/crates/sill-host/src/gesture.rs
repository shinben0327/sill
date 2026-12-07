//! Trackpad gestures from devices (kind 28, `GestureChords` on the Mac,
//! docs/trackpad-gestures-plan.md). A device recognizes a three- or four-finger swipe, pinch or
//! spread on its glass and names it; the desktop decides what it does
//! ([`crate::desktop::Desktop::gesture`]). On GNOME the extension opens the shell's own views:
//!
//! | Gesture | Mac | GNOME |
//! |---|---|---|
//! | swipe up | Mission Control | the overview |
//! | swipe down | App Exposé | closes the overview or the apps (GNOME has no App Exposé) |
//! | swipe left / right | the Space on the right / left | the workspace on the right / left |
//! | pinch | Apps | the app grid, or brings back what a spread put away |
//! | spread | Show Desktop | closes the app grid, or minimizes the workspace's windows |
//!
//! The extension reads what the shell shows, so unlike the Mac it needs no memory of the view its
//! last gesture opened. A device sends gestures only to a host whose window list says `gestures`
//! 1; each connection may send [`PER_SECOND`] a second (a stroke makes one), the rest are dropped.

use std::time::{Duration, Instant};

/// Gestures a connection may send in a second.
pub const PER_SECOND: usize = 4;

/// Whether a gesture at `now` is taken, given the times of the ones taken before (the last
/// second's are kept, with this one when taken).
pub fn admits(arrivals: &mut Vec<Instant>, now: Instant) -> bool {
    arrivals.retain(|t| now.saturating_duration_since(*t) < Duration::from_secs(1));
    if arrivals.len() >= PER_SECOND {
        return false;
    }
    arrivals.push(now);
    true
}

/// A gesture's name for the log: "swipe up", …; an unknown name quoted, as letters and digits
/// only, at most 32 (it is the device's own text).
pub fn spoken(gesture: &str, fingers: Option<i64>) -> String {
    let name = match gesture {
        "swipeUp" => "swipe up".to_owned(),
        "swipeDown" => "swipe down".to_owned(),
        "swipeLeft" => "swipe left".to_owned(),
        "swipeRight" => "swipe right".to_owned(),
        "pinch" => "pinch".to_owned(),
        "spread" => "spread".to_owned(),
        other => format!("\"{}\"", other.chars().filter(char::is_ascii_alphanumeric).take(32).collect::<String>()),
    };
    if fingers == Some(4) {
        format!("{name}, four fingers")
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_a_second_per_connection() {
        let start = Instant::now();
        let mut arrivals = Vec::new();
        for i in 0..4 {
            assert!(admits(&mut arrivals, start + Duration::from_millis(i * 100)));
        }
        assert!(!admits(&mut arrivals, start + Duration::from_millis(500)), "the fifth in a second");
        assert!(admits(&mut arrivals, start + Duration::from_millis(1_000)), "the first has aged out");
    }

    #[test]
    fn names_for_the_log() {
        assert_eq!(spoken("swipeUp", Some(3)), "swipe up");
        assert_eq!(spoken("pinch", Some(4)), "pinch, four fingers");
        assert_eq!(spoken("rm -rf /; \u{202e}twirl", None), "\"rmrftwirl\"");
        assert_eq!(spoken(&"a".repeat(100), None).len(), 34, "32 letters and the quotes");
    }
}
