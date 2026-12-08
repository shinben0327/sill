//! Which top-level windows Sill lists, what they are called, and which app each belongs to
//! (`WindowCatalog`'s filters on the Mac, the extension's window list on GNOME). Pure: the
//! Windows calls that gather a window's facts are in `desktop`, the apps' in `apps`.
//!
//! A window is listed when the taskbar would show it: visible, titled, not a child, not owned
//! and not a tool window (unless it asks for a taskbar button), and not cloaked, except by the
//! shell for being on another virtual desktop (listed, not on screen). The shell cloaks other
//! windows too (a suspended packaged app's frame, its content window, the touch keyboard's host):
//! those belong to no virtual desktop, so they are not listed. Positions are physical
//! pixels from Windows (this process is per-monitor DPI aware) and logical pixels for core: the
//! window's monitor's DPI over 96 is its scale.
//!
//! Apps are named by the ID the Start menu's "All apps" folder (`shell:AppsFolder`) gives them:
//! a packaged app's `Family!App`, a desktop app's AppUserModelID or its program's path. A window
//! names its app by the AppUserModelID it sets, or else by its program, which the folder's
//! shortcut targets lead back to the app's ID; that is how a launched app's window is found.

use std::collections::HashMap;

use sill_core::desktop::DesktopWindow;
use sill_core::fit::Rect;

use crate::keys::PixelRect;

/// `WS_CHILD`.
pub const WS_CHILD: u32 = 0x4000_0000;
/// `WS_CAPTION`.
pub const WS_CAPTION: u32 = 0x00C0_0000;
/// `WS_EX_TOOLWINDOW`.
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
/// `WS_EX_APPWINDOW`.
pub const WS_EX_APPWINDOW: u32 = 0x0004_0000;
/// `WS_EX_NOACTIVATE`.
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
/// `DWM_CLOAKED_SHELL`: cloaked by the shell, as windows on another virtual desktop are.
pub const DWM_CLOAKED_SHELL: u32 = 0x2;

/// Which virtual desktop a window is on (`IVirtualDesktopManager`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VirtualDesktop {
    /// This one (or not asked: only a cloaked window's is).
    #[default]
    This,
    /// Another one.
    Other,
    /// None (the desktop's ID is null): a window the shell keeps out of sight.
    None,
}

/// What Windows says about one top-level window.
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // what Windows answers: one flag per question
pub struct WindowFacts {
    /// Its handle, the key core names it by.
    pub handle: u64,
    /// The title.
    pub title: String,
    /// `IsWindowVisible`.
    pub visible: bool,
    /// `GWL_STYLE`.
    pub style: u32,
    /// `GWL_EXSTYLE`.
    pub ex_style: u32,
    /// It has an owner window (a dialog's parent).
    pub owned: bool,
    /// `DWMWA_CLOAKED`: 0, or why it is cloaked.
    pub cloaked: u32,
    /// Its virtual desktop (asked only of a window the shell cloaks).
    pub desktop: VirtualDesktop,
    /// `IsIconic`.
    pub minimized: bool,
    /// `IsZoomed`.
    pub maximized: bool,
    /// `GetWindowRect`: the window with its invisible resize borders.
    pub window: PixelRect,
    /// `DWMWA_EXTENDED_FRAME_BOUNDS`: the frame as seen.
    pub frame: PixelRect,
    /// Where it goes when restored (`GetWindowPlacement`), for a minimized window.
    pub normal: PixelRect,
    /// Its monitor.
    pub monitor: PixelRect,
    /// Its monitor's DPI (96 is 100 %).
    pub dpi: u32,
    /// The AppUserModelID it sets, if any.
    pub app_user_model_id: Option<String>,
    /// Its process's program.
    pub program: Option<String>,
    /// It is this process's own (the tray's, a pairing window).
    pub ours: bool,
}

impl WindowFacts {
    /// Whether the taskbar would show it.
    pub fn listed(&self) -> bool {
        let app_window = self.ex_style & WS_EX_APPWINDOW != 0;
        self.visible
            && !self.ours
            && !self.title.trim().is_empty()
            && self.style & WS_CHILD == 0
            && (!self.owned || app_window)
            && (self.ex_style & WS_EX_TOOLWINDOW == 0 || app_window)
            && self.ex_style & WS_EX_NOACTIVATE == 0
            && (self.cloaked == 0 || (self.cloaked == DWM_CLOAKED_SHELL && self.desktop == VirtualDesktop::Other))
    }

    /// Pixels per logical pixel.
    pub fn scale(&self) -> f64 {
        if self.dpi == 0 {
            1.0
        } else {
            f64::from(self.dpi) / 96.0
        }
    }

    /// Full screen: no title bar, not maximized, and covering its monitor.
    pub fn fullscreen(&self) -> bool {
        !self.maximized && self.style & WS_CAPTION == 0 && self.window == self.monitor
    }

    /// The window as core sees it, its app found in `apps`.
    pub fn desktop_window(&self, apps: &AppIndex) -> DesktopWindow {
        let scale = self.scale();
        let logical = |v: i32| {
            #[allow(clippy::cast_possible_truncation)] // a screen's pixels
            let v = (f64::from(v) / scale).round() as i32;
            v
        };
        let fullscreen = self.fullscreen();
        let rect = if self.minimized { self.normal } else { self.frame };
        let frame_offset = if self.minimized || self.maximized || fullscreen {
            (0, 0)
        } else {
            (logical(self.frame.x - self.window.x).max(0), logical(self.frame.y - self.window.y).max(0))
        };
        let (app_id, app_name) = apps.resolve(self.app_user_model_id.as_deref(), self.program.as_deref());
        DesktopWindow {
            key: self.handle,
            title: self.title.clone(),
            app_id,
            app_name,
            width: logical(rect.width),
            height: logical(rect.height),
            x: logical(rect.x),
            y: logical(rect.y),
            maximized: self.maximized,
            frame_offset,
            fullscreen,
            scale,
            on_screen: !self.minimized && self.cloaked == 0,
        }
    }
}

/// Where to put a window (`SetWindowPos`, physical pixels, borders included) so its frame lands
/// on `frame` (logical pixels) at `scale`, its invisible borders as they are now (`window`
/// around `seen`).
pub fn placement(frame: Rect, scale: f64, window: PixelRect, seen: PixelRect) -> PixelRect {
    #[allow(clippy::cast_possible_truncation)] // a screen's pixels
    let physical = |v: i32| (f64::from(v) * scale).round() as i32;
    let left = (seen.x - window.x).max(0);
    let top = (seen.y - window.y).max(0);
    let right = ((window.x + window.width) - (seen.x + seen.width)).max(0);
    let bottom = ((window.y + window.height) - (seen.y + seen.height)).max(0);
    PixelRect {
        x: physical(frame.x) - left,
        y: physical(frame.y) - top,
        width: physical(frame.width) + left + right,
        height: physical(frame.height) + top + bottom,
    }
}

/// One entry of the "All apps" folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppEntry {
    /// Its ID: the folder's parsing name.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The program its shortcut starts, if it is a desktop app's.
    pub target: Option<String>,
}

impl AppEntry {
    /// Whether devices see it: not an uninstaller, and not a document, a web link or a help
    /// file the Start menu also lists.
    pub fn worth_listing(&self) -> bool {
        if self.name.trim().is_empty() || self.name.to_lowercase().contains("uninstall") {
            return false;
        }
        let path = self.target.as_deref().or_else(|| looks_like_a_path(&self.id).then_some(self.id.as_str()));
        path.is_none_or(|p| p.to_lowercase().ends_with(".exe"))
    }
}

fn looks_like_a_path(id: &str) -> bool {
    let b = id.as_bytes();
    id.starts_with('{') || id.starts_with("\\\\") || (b.len() > 2 && b[1] == b':') || id.contains("://")
}

/// A folder's parsing name that starts with a known folder's GUID
/// (`{1AC14E77-…}\notepad.exe`) as a path, `folder` saying where each GUID is.
pub fn expand_known_folder(id: &str, folder: impl Fn(&str) -> Option<String>) -> Option<String> {
    let close = id.find('}')?;
    if !id.starts_with('{') {
        return None;
    }
    let rest = id[close + 1..].trim_start_matches('\\');
    let base = folder(&id[..=close])?;
    Some(format!("{}\\{rest}", base.trim_end_matches('\\')))
}

/// The apps by ID and by program, to name a window's app.
#[derive(Debug, Clone, Default)]
pub struct AppIndex {
    names: HashMap<String, String>,
    by_program: HashMap<String, (String, String)>,
}

impl AppIndex {
    /// The index of `entries`. Of several apps that start the same program (Windows PowerShell,
    /// and a prompt that runs it with arguments), the plainest names it: one whose name holds the
    /// program's, the shortest such, else the first.
    pub fn new(entries: &[AppEntry]) -> AppIndex {
        let mut index = AppIndex::default();
        let plainness = |name: &str, program: &str| {
            let holds = name.to_lowercase().contains(&program_name(program).to_lowercase());
            (!holds, name.chars().count())
        };
        for e in entries {
            index.names.entry(e.id.clone()).or_insert_with(|| e.name.clone());
            if let Some(target) = &e.target {
                let candidate = (e.id.clone(), e.name.clone());
                index
                    .by_program
                    .entry(target.to_lowercase())
                    .and_modify(|held| {
                        if plainness(&e.name, target) < plainness(&held.1, target) {
                            held.clone_from(&candidate);
                        }
                    })
                    .or_insert(candidate);
            }
        }
        index
    }

    /// The app ID and name of a window that sets `app_user_model_id` and runs `program`. A
    /// program no app starts is its own ID, named after its file.
    pub fn resolve(&self, app_user_model_id: Option<&str>, program: Option<&str>) -> (String, String) {
        let fallback_name = || program.map(program_name).unwrap_or_default();
        if let Some(id) = app_user_model_id.filter(|id| !id.is_empty()) {
            let name = self.names.get(id).cloned().unwrap_or_else(fallback_name);
            return (id.to_owned(), name);
        }
        match program {
            Some(p) => {
                self.by_program.get(&p.to_lowercase()).cloned().unwrap_or_else(|| (p.to_owned(), program_name(p)))
            }
            None => (String::new(), String::new()),
        }
    }
}

/// `C:\Windows\System32\notepad.exe` → `Notepad`.
pub fn program_name(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let mut chars = stem.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A window and its frame (`window` around `seen`, physical pixels) as `PrintWindow` draws them
/// for a window at `window_dpi` on a monitor at `monitor_dpi`: a program that is not DPI aware
/// is drawn at its own, unscaled size, in the bitmap's top left.
pub fn as_drawn(window: PixelRect, seen: PixelRect, window_dpi: u32, monitor_dpi: u32) -> (PixelRect, PixelRect) {
    if window_dpi == 0 || monitor_dpi == 0 || window_dpi == monitor_dpi {
        return (window, seen);
    }
    let k = f64::from(window_dpi) / f64::from(monitor_dpi);
    #[allow(clippy::cast_possible_truncation)] // a screen's pixels
    let at = |v: i32| (f64::from(v) * k).round() as i32;
    let drawn = PixelRect { x: window.x, y: window.y, width: at(window.width), height: at(window.height) };
    let frame = PixelRect {
        x: window.x + at(seen.x - window.x),
        y: window.y + at(seen.y - window.y),
        width: at(seen.width),
        height: at(seen.height),
    };
    (drawn, frame)
}

/// The part of a window's picture (`width` pixels wide, of `window`) inside `seen`.
pub fn crop(data: &[u8], width: u32, window: PixelRect, seen: PixelRect) -> Option<(u32, u32, Vec<u8>)> {
    let x0 = usize::try_from((seen.x - window.x).max(0)).ok()?;
    let y0 = usize::try_from((seen.y - window.y).max(0)).ok()?;
    let w = usize::try_from(seen.width.min(window.width)).ok()?;
    let h = usize::try_from(seen.height.min(window.height)).ok()?;
    let stride = usize::try_from(width).ok()? * 4;
    let mut out = Vec::with_capacity(w * h * 4);
    for row in y0..y0 + h {
        out.extend_from_slice(data.get(row * stride + x0 * 4..row * stride + (x0 + w) * 4)?);
    }
    Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS_10_BORDERS: PixelRect = PixelRect { x: 93, y: 100, width: 814, height: 607 };
    const SEEN: PixelRect = PixelRect { x: 100, y: 100, width: 800, height: 600 };

    fn editor() -> WindowFacts {
        WindowFacts {
            handle: 0x1234,
            title: "notes.txt - Notepad".into(),
            visible: true,
            style: WS_CAPTION,
            window: WINDOWS_10_BORDERS,
            frame: SEEN,
            monitor: PixelRect { x: 0, y: 0, width: 2560, height: 1440 },
            dpi: 96,
            program: Some(r"C:\Windows\System32\notepad.exe".into()),
            ..WindowFacts::default()
        }
    }

    #[test]
    fn listed_as_the_taskbar_shows_them() {
        assert!(editor().listed());
        let not = |change: fn(&mut WindowFacts), why: &str| {
            let mut w = editor();
            change(&mut w);
            assert!(!w.listed(), "{why}");
        };
        not(|w| w.visible = false, "hidden");
        not(|w| w.title = "  ".into(), "untitled");
        not(|w| w.owned = true, "a dialog");
        not(|w| w.ex_style = WS_EX_TOOLWINDOW, "a tool window");
        not(|w| w.ex_style = WS_EX_NOACTIVATE, "never takes focus");
        not(|w| w.cloaked = 1, "cloaked by its app (a suspended packaged app)");
        not(|w| w.ours = true, "the host's own");
        not(|w| w.style |= WS_CHILD, "a child");

        let mut w = editor();
        w.owned = true;
        w.ex_style = WS_EX_TOOLWINDOW | WS_EX_APPWINDOW;
        assert!(w.listed(), "asks for a taskbar button");
        not(|w| w.cloaked = DWM_CLOAKED_SHELL, "cloaked by the shell on this desktop");
        not(
            |w| {
                w.cloaked = DWM_CLOAKED_SHELL;
                w.desktop = VirtualDesktop::None;
            },
            "cloaked by the shell on no desktop (a suspended app's frame, the touch keyboard's host)",
        );

        let mut w = editor();
        w.cloaked = DWM_CLOAKED_SHELL;
        w.desktop = VirtualDesktop::Other;
        assert!(w.listed(), "on another virtual desktop");
        assert!(!w.desktop_window(&AppIndex::default()).on_screen);
    }

    #[test]
    fn a_window_in_logical_pixels_with_its_borders_as_the_frame_offset() {
        let mut w = editor();
        w.dpi = 192;
        let d = w.desktop_window(&AppIndex::default());
        assert_eq!((d.x, d.y, d.width, d.height), (50, 50, 400, 300));
        assert!((d.scale - 2.0).abs() < f64::EPSILON);
        assert_eq!(d.frame_offset, (4, 0), "7 px of invisible border at the left, none at the top");
        assert!(d.on_screen && !d.maximized && !d.fullscreen);
        assert_eq!((d.app_id.as_str(), d.app_name.as_str()), (r"C:\Windows\System32\notepad.exe", "Notepad"));
    }

    #[test]
    fn minimized_windows_report_where_they_come_back_and_full_screen_has_no_borders() {
        let mut w = editor();
        w.minimized = true;
        w.frame = PixelRect { x: -32000, y: -32000, width: 160, height: 28 };
        w.normal = SEEN;
        let d = w.desktop_window(&AppIndex::default());
        assert_eq!((d.x, d.width, d.frame_offset, d.on_screen), (100, 800, (0, 0), false));

        let mut w = editor();
        w.style = 0;
        w.window = w.monitor;
        w.frame = w.monitor;
        let d = w.desktop_window(&AppIndex::default());
        assert!(d.fullscreen && !d.maximized);
        assert_eq!(d.frame_offset, (0, 0));
    }

    #[test]
    fn placing_keeps_the_invisible_borders_outside_the_frame() {
        let to = Rect { x: 10, y: 20, width: 600, height: 400 };
        assert_eq!(placement(to, 1.0, WINDOWS_10_BORDERS, SEEN), PixelRect { x: 3, y: 20, width: 614, height: 407 });
        assert_eq!(placement(to, 1.5, SEEN, SEEN), PixelRect { x: 15, y: 30, width: 900, height: 600 }, "no borders");
    }

    #[test]
    fn apps_worth_listing() {
        let app = |id: &str, name: &str, target: Option<&str>| AppEntry {
            id: id.into(),
            name: name.into(),
            target: target.map(Into::into),
        };
        assert!(app("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "Calculator", None).worth_listing());
        assert!(app("Microsoft.Windows.Explorer", "File Explorer", None).worth_listing());
        assert!(
            app("308046B0AF4A39CB", "Firefox", Some(r"C:\Program Files\Mozilla Firefox\firefox.exe")).worth_listing()
        );
        assert!(app(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe", "Notepad", None).worth_listing());
        assert!(!app("Vendor.App", "Uninstall Vendor App", Some(r"C:\x\unins000.exe")).worth_listing());
        assert!(!app(r"C:\Program Files\App\README.txt", "Read me", None).worth_listing());
        assert!(!app("https://example.com/help", "Help", None).worth_listing());
        assert!(!app("x", "Manual", Some(r"C:\x\manual.chm")).worth_listing());
    }

    #[test]
    fn known_folders_expand_to_paths() {
        let folder =
            |guid: &str| (guid == "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}").then(|| r"C:\Windows\System32".to_owned());
        assert_eq!(
            expand_known_folder(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe", folder).as_deref(),
            Some(r"C:\Windows\System32\notepad.exe")
        );
        assert_eq!(expand_known_folder(r"{00000000-0000-0000-0000-000000000000}\x.exe", folder), None);
        assert_eq!(expand_known_folder("Microsoft.Windows.Explorer", folder), None);
    }

    #[test]
    fn a_window_names_its_app_by_its_id_or_by_the_program_an_app_starts() {
        let apps = AppIndex::new(&[
            AppEntry {
                id: "308046B0AF4A39CB".into(),
                name: "Firefox".into(),
                target: Some(r"C:\Program Files\Mozilla Firefox\firefox.exe".into()),
            },
            AppEntry {
                id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
                name: "Calculator".into(),
                target: None,
            },
        ]);
        assert_eq!(
            apps.resolve(None, Some(r"c:\program files\mozilla firefox\FIREFOX.EXE")),
            ("308046B0AF4A39CB".into(), "Firefox".into()),
            "the program, case ignored"
        );
        assert_eq!(
            apps.resolve(
                Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
                Some(r"C:\Windows\System32\ApplicationFrameHost.exe")
            ),
            ("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(), "Calculator".into()),
            "its AppUserModelID first"
        );
        assert_eq!(apps.resolve(None, Some(r"D:\tools\putty.exe")), (r"D:\tools\putty.exe".into(), "Putty".into()));
        assert_eq!(apps.resolve(None, None), (String::new(), String::new()));
    }

    #[test]
    fn a_picture_is_cut_to_its_frame() {
        // 4×3 pixels, each its index in every byte; the frame is the middle 2×2 of the top two rows' right.
        let data: Vec<u8> = (0u8..12).flat_map(|i| [i; 4]).collect();
        let window = PixelRect { x: 10, y: 10, width: 4, height: 3 };
        let seen = PixelRect { x: 11, y: 10, width: 2, height: 2 };
        let (w, h, out) = crop(&data, 4, window, seen).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(out.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [1, 2, 5, 6]);
        assert!(crop(&data[..20], 4, window, seen).is_none(), "too short");
    }

    #[test]
    fn a_program_that_is_not_dpi_aware_is_drawn_at_its_own_size() {
        // 1328×890 on a 150 % monitor, 11 px of invisible border at the left: drawn at 96 DPI.
        let window = PixelRect { x: 450, y: 300, width: 1350, height: 900 };
        let seen = PixelRect { x: 461, y: 300, width: 1328, height: 889 };
        let (w, f) = as_drawn(window, seen, 96, 144);
        assert_eq!((w.width, w.height), (900, 600));
        assert_eq!(f, PixelRect { x: 457, y: 300, width: 885, height: 593 });
        assert_eq!(as_drawn(window, seen, 144, 144), (window, seen), "a DPI-aware window as it is");
    }
}
