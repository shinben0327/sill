//! The monitors as core sees them (`SillDisplays` on the Mac, Mutter's display settings on
//! GNOME): what Windows says about each, as core's [`Display`], and which one a Desktop stop
//! names. Pure: the Windows calls that gather the facts are in `screen`.
//!
//! A monitor's connector is Windows' device name (`\\.\DISPLAY1`), its name for people "Display
//! 1" as Windows' Settings numbers them. Positions are physical pixels (this process is per-monitor
//! DPI aware); a monitor's area in logical pixels is its rectangle over its own scale.

use sill_core::displays::{Display, Monitor};
use sill_core::pointer::Area;

use crate::keys::PixelRect;

/// What Windows says about one monitor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorFacts {
    /// Its `HMONITOR`, what the capture takes.
    pub handle: u64,
    /// Its device name, `\\.\DISPLAY1`.
    pub device: String,
    /// Where it is on the virtual desktop.
    pub rect: PixelRect,
    /// The primary monitor (the taskbar's clock, the sign-in screen).
    pub primary: bool,
    /// Its DPI (96 is 100 %).
    pub dpi: u32,
    /// Its refresh rate, when Windows says (0 and 1 mean "the hardware's default").
    pub refresh_hz: u32,
}

impl MonitorFacts {
    /// Pixels per logical pixel.
    pub fn scale(&self) -> f64 {
        if self.dpi == 0 {
            1.0
        } else {
            f64::from(self.dpi) / 96.0
        }
    }

    /// Its size in pixels.
    pub fn pixels(&self) -> (u32, u32) {
        (u32::try_from(self.rect.width).unwrap_or(0), u32::try_from(self.rect.height).unwrap_or(0))
    }

    /// Its refresh rate, when known.
    pub fn refresh(&self) -> Option<f64> {
        (self.refresh_hz > 1).then(|| f64::from(self.refresh_hz))
    }

    /// It as core's [`Display`].
    pub fn display(&self) -> Display {
        let scale = self.scale();
        Display {
            connector: self.device.clone(),
            name: label(&self.device),
            primary: self.primary,
            monitor: Monitor {
                scale,
                refresh_hz: self.refresh(),
                pixels: Some(self.pixels()),
                area: Some(Area {
                    x: f64::from(self.rect.x) / scale,
                    y: f64::from(self.rect.y) / scale,
                    width: f64::from(self.rect.width) / scale,
                    height: f64::from(self.rect.height) / scale,
                }),
            },
        }
    }
}

/// `\\.\DISPLAY2` → `Display 2`; another name as it is.
pub fn label(device: &str) -> String {
    let name = device.trim_start_matches(r"\\.\");
    match name.strip_prefix("DISPLAY") {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("Display {n}"),
        _ => name.to_owned(),
    }
}

/// The monitor a Desktop stop names: by connector, or the primary one for `""`.
pub fn pick<'a>(monitors: &'a [MonitorFacts], connector: &str) -> Option<&'a MonitorFacts> {
    if connector.is_empty() {
        monitors.iter().find(|m| m.primary).or_else(|| monitors.first())
    } else {
        monitors.iter().find(|m| m.device.eq_ignore_ascii_case(connector))
    }
}

/// The monitor that holds most of `rect` (a window's), or the primary one.
pub fn holding(monitors: &[MonitorFacts], rect: PixelRect) -> Option<&MonitorFacts> {
    let overlap = |m: &MonitorFacts| {
        let w = (rect.x + rect.width).min(m.rect.x + m.rect.width) - rect.x.max(m.rect.x);
        let h = (rect.y + rect.height).min(m.rect.y + m.rect.height) - rect.y.max(m.rect.y);
        i64::from(w.max(0)) * i64::from(h.max(0))
    };
    monitors.iter().filter(|m| overlap(m) > 0).max_by_key(|m| overlap(m)).or_else(|| pick(monitors, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> Vec<MonitorFacts> {
        vec![
            MonitorFacts {
                handle: 1,
                device: r"\\.\DISPLAY1".into(),
                rect: PixelRect { x: 0, y: 0, width: 3840, height: 2160 },
                primary: true,
                dpi: 192,
                refresh_hz: 60,
            },
            MonitorFacts {
                handle: 2,
                device: r"\\.\DISPLAY2".into(),
                rect: PixelRect { x: 3840, y: 0, width: 1920, height: 1080 },
                primary: false,
                dpi: 96,
                refresh_hz: 1,
            },
        ]
    }

    #[test]
    fn a_monitor_as_core_sees_it() {
        let d = two()[0].display();
        assert_eq!((d.connector.as_str(), d.name.as_str(), d.primary), (r"\\.\DISPLAY1", "Display 1", true));
        assert_eq!(d.monitor.pixels, Some((3840, 2160)));
        assert_eq!(d.monitor.refresh_hz, Some(60.0));
        assert_eq!(d.monitor.area, Some(Area { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 }));
        assert_eq!(two()[1].display().monitor.refresh_hz, None, "1 Hz is the hardware's default");
        assert_eq!(label("WinDisc"), "WinDisc");
    }

    #[test]
    fn a_stop_names_its_monitor_and_a_window_lands_on_the_one_holding_most_of_it() {
        let m = two();
        assert_eq!(pick(&m, "").map(|m| m.handle), Some(1));
        assert_eq!(pick(&m, r"\\.\display2").map(|m| m.handle), Some(2));
        assert_eq!(pick(&m, r"\\.\DISPLAY9"), None);
        let straddling = PixelRect { x: 3000, y: 100, width: 1500, height: 500 };
        assert_eq!(holding(&m, straddling).map(|m| m.handle), Some(1), "840 px on the first, 660 on the second");
        let off = PixelRect { x: -5000, y: 0, width: 10, height: 10 };
        assert_eq!(holding(&m, off).map(|m| m.handle), Some(1), "off every monitor: the primary");
    }
}
