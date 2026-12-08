//! The Desktop's stops (`DesktopDisplays` on the Mac, issue #91, docs/virtual-desktop-plan.md):
//! which monitor the Desktop streams when there is more than one, and the Virtual Desktop after
//! them. Pure.
//!
//! - **The stops** ([`stops`]): every monitor Mutter lists, left to right and then top to bottom
//!   (ties by connector, so the order never flips between looks), turned so the primary monitor
//!   comes first; then, while its switch is on, the Virtual Desktop, a monitor made for the device
//!   at its size. "Desktop 1" is always the primary monitor.
//! - **The stop shown** ([`shown`]): the one a device stepped to, by its key (a connector, or
//!   [`VIRTUAL`]), while it is still a stop; else the first.
//! - **A step** (kind 47, [`next`]): the stop after the one shown, wrapping.
//! - **What devices are told** ([`fields`]): with two stops or more, unlocked, how many, which one
//!   (from 1), their names and which is the Virtual Desktop; nothing otherwise, and a device then
//!   sends no kind 47.

/// A monitor as the desktop has it now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    /// Stream pixels per logical pixel (2 at 200 %).
    pub scale: f64,
    /// Its mode's refresh rate in Hz, when Mutter says.
    pub refresh_hz: Option<f64>,
    /// Its mode's size in pixels, when Mutter says.
    pub pixels: Option<(u32, u32)>,
    /// Where it is in the desktop's logical pixels (the pointer's and the windows' space), when
    /// its size is known.
    pub area: Option<crate::pointer::Area>,
}

/// A monitor as the desktop lists it: one of the Desktop's stops.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    /// Its connector (`eDP-1`, `DP-2`): how ScreenCast's `RecordMonitor` names it.
    pub connector: String,
    /// Its name for people (`display-name`: "Built-in display", "DELL U2723QE"); empty when none.
    pub name: String,
    /// GNOME's primary monitor (the one with the top bar).
    pub primary: bool,
    /// Its scale, mode and place.
    pub monitor: Monitor,
}

/// The Virtual Desktop's key among the stops.
pub const VIRTUAL: &str = "virtual";

/// One of the Desktop's stops.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    /// A monitor, by its connector.
    Monitor {
        /// Its connector (`DP-2`).
        connector: String,
        /// Its name for people.
        name: String,
    },
    /// The Virtual Desktop, made at the device's size when it streams.
    Virtual,
}

impl Stop {
    /// Its key: the connector, or [`VIRTUAL`].
    pub fn key(&self) -> &str {
        match self {
            Stop::Monitor { connector, .. } => connector,
            Stop::Virtual => VIRTUAL,
        }
    }

    /// Its name for people ("Virtual Desktop" for the Virtual Desktop).
    pub fn name(&self) -> &str {
        match self {
            Stop::Monitor { name, .. } => name,
            Stop::Virtual => "Virtual Desktop",
        }
    }
}

/// A virtual monitor: Mutter names every one `Meta-0`, `Meta-1`…, this host's (the Virtual
/// Desktop's while it streams) and another app's (a remote desktop's extra screen) alike.
pub fn is_virtual(display: &Display) -> bool {
    display.connector.starts_with("Meta-")
}

/// The virtual monitors this host made: those listed now that were not there before its Virtual
/// Desktop started (`before`), and those it already knew as its own that are still listed (a look
/// can come before or after Mutter removes one). Mutter says nothing of who made a virtual monitor,
/// so this is how it is told, as the Mac tells its own display by the identity it gave it.
pub fn own_virtual(displays: &[Display], before: Option<&[String]>, known: &[String]) -> Vec<String> {
    displays
        .iter()
        .filter(|d| is_virtual(d))
        .map(|d| d.connector.clone())
        .filter(|c| known.contains(c) || before.is_some_and(|b| !b.contains(c)))
        .collect()
}

/// The stops, in the cycle's order: the screens, never a virtual monitor this host made (`own`,
/// [`own_virtual`]; another app's is a screen, as on the Mac), then the Virtual Desktop while its
/// switch is on.
pub fn stops(displays: &[Display], virtual_desktop: bool, own: &[String]) -> Vec<Stop> {
    let mut sorted: Vec<&Display> = displays.iter().filter(|d| !own.contains(&d.connector)).collect();
    let place = |d: &Display| d.monitor.area.map_or((0.0, 0.0), |a| (a.x, a.y));
    sorted.sort_by(|a, b| {
        let (pa, pb) = (place(a), place(b));
        pa.0.total_cmp(&pb.0).then(pa.1.total_cmp(&pb.1)).then_with(|| a.connector.cmp(&b.connector))
    });
    if let Some(first) = sorted.iter().position(|d| d.primary) {
        sorted.rotate_left(first);
    }
    let mut out: Vec<Stop> =
        sorted.into_iter().map(|d| Stop::Monitor { connector: d.connector.clone(), name: d.name.clone() }).collect();
    if virtual_desktop {
        out.push(Stop::Virtual);
    }
    out
}

/// `stops` with the Virtual Desktop last, if it is not there yet (its switch just turned on,
/// before the next look).
pub fn with_virtual(stops: &[Stop]) -> Vec<Stop> {
    let mut out = stops.to_vec();
    if !out.contains(&Stop::Virtual) {
        out.push(Stop::Virtual);
    }
    out
}

/// The index of the stop shown: the chosen one while it is a stop, else the first.
pub fn shown(stops: &[Stop], choice: Option<&str>) -> usize {
    choice.and_then(|key| stops.iter().position(|s| s.key() == key)).unwrap_or(0)
}

/// The key of the stop after the one shown (kind 47); `None` with fewer than two stops.
pub fn next(stops: &[Stop], choice: Option<&str>) -> Option<String> {
    if stops.len() < 2 {
        return None;
    }
    Some(stops[(shown(stops, choice) + 1) % stops.len()].key().to_owned())
}

/// The window list's fields: `desktopDisplays`, `desktopDisplay` (from 1), `desktopDisplayNames`
/// and `desktopVirtual`, with two stops or more and unlocked; `None` otherwise.
pub fn fields(stops: &[Stop], choice: Option<&str>, locked: bool) -> Option<(i64, i64, Vec<String>, Option<i64>)> {
    if stops.len() < 2 || locked {
        return None;
    }
    let count = i64::try_from(stops.len()).ok()?;
    let at = i64::try_from(shown(stops, choice)).ok()? + 1;
    let names = stops.iter().map(|s| s.name().to_owned()).collect();
    let virtual_at = stops.iter().position(|s| *s == Stop::Virtual).and_then(|i| i64::try_from(i).ok()).map(|i| i + 1);
    Some((count, at, names, virtual_at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::displays::Monitor;
    use crate::pointer::Area;

    fn display(connector: &str, x: f64, y: f64, primary: bool) -> Display {
        Display {
            connector: connector.into(),
            name: format!("{connector} screen"),
            primary,
            monitor: Monitor {
                scale: 1.0,
                refresh_hz: None,
                pixels: None,
                area: Some(Area { x, y, width: 1920.0, height: 1080.0 }),
            },
        }
    }

    #[test]
    fn the_primary_first_then_to_its_right_wrapping_then_the_virtual_desktop() {
        let left = display("DP-1", -1920.0, 0.0, false);
        let laptop = display("eDP-1", 0.0, 0.0, true);
        let right = display("DP-2", 1920.0, 0.0, false);
        let below = display("HDMI-1", 0.0, 1080.0, false);
        let made = display("Meta-0", 3840.0, 0.0, false);
        let all = [right.clone(), below, laptop, left, made];
        let keys: Vec<String> = stops(&all, true, &["Meta-0".into()]).iter().map(|s| s.key().to_owned()).collect();
        assert_eq!(keys, ["eDP-1", "HDMI-1", "DP-2", "DP-1", "virtual"], "left to right, then top to bottom");
        assert_eq!(stops(&[right], false, &[]).len(), 1);
    }

    #[test]
    fn only_the_virtual_monitor_this_host_made_is_left_out() {
        let laptop = display("eDP-1", 0.0, 0.0, true);
        let theirs = display("Meta-0", 1920.0, 0.0, false);
        let ours = display("Meta-1", 3840.0, 0.0, false);
        let before = ["Meta-0".to_owned()];
        let all = [laptop.clone(), theirs.clone(), ours.clone()];
        let own = own_virtual(&all, Some(&before), &[]);
        assert_eq!(own, ["Meta-1"], "made since the Virtual Desktop started");
        let keys: Vec<String> = stops(&all, false, &own).iter().map(|s| s.key().to_owned()).collect();
        assert_eq!(keys, ["eDP-1", "Meta-0"], "another app's virtual monitor is a screen");
        assert_eq!(own_virtual(&all, None, &own), ["Meta-1"], "stopped, but still listed: still ours");
        assert!(own_virtual(&[laptop, theirs], None, &own).is_empty(), "gone: forgotten");
    }

    #[test]
    fn a_step_goes_to_the_next_and_wraps() {
        let all = stops(&[display("eDP-1", 0.0, 0.0, true), display("DP-2", 1920.0, 0.0, false)], true, &[]);
        assert_eq!(shown(&all, None), 0);
        assert_eq!(next(&all, None).as_deref(), Some("DP-2"));
        assert_eq!(next(&all, Some("DP-2")).as_deref(), Some("virtual"));
        assert_eq!(next(&all, Some("virtual")).as_deref(), Some("eDP-1"));
        assert_eq!(shown(&all, Some("gone")), 0, "a stop that went: the first");
        assert_eq!(next(&all[..1], None), None, "one stop: no step");
    }

    #[test]
    fn devices_hear_of_two_stops_or_more_and_not_while_locked() {
        let one = stops(&[display("eDP-1", 0.0, 0.0, true)], false, &[]);
        assert_eq!(fields(&one, None, false), None);
        let two = stops(&[display("eDP-1", 0.0, 0.0, true)], true, &[]);
        let (count, at, names, virtual_at) = fields(&two, Some(VIRTUAL), false).unwrap();
        assert_eq!((count, at, virtual_at), (2, 2, Some(2)));
        assert_eq!(names, ["eDP-1 screen", "Virtual Desktop"]);
        assert_eq!(fields(&two, None, true), None, "locked");
    }
}
