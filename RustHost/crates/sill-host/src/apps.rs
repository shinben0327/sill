//! The installed apps for a device's "All apps" drawer (kind 5) and their icons (kind 4), from the
//! desktop entries (`.desktop` files) the way GNOME's app grid finds them (`InstalledApps` and the
//! catalog's icons on the Mac).
//!
//! An app's ID is its desktop file ID without `.desktop` (`org.gnome.TextEditor`), which is also
//! what the GNOME Shell extension reports for a window's app, so a device groups windows under
//! their app, and what `LaunchApp` opens.
//!
//! Icons follow the freedesktop icon theme lookup in a simplified form: the current theme, the
//! themes it inherits from, `hicolor`, then `/usr/share/pixmaps`; within a theme, a PNG of at
//! least [`ICON_SIZE`] pixels, else an SVG, else the largest PNG. They are rendered to
//! [`ICON_SIZE`]-pixel PNGs, as the Mac sends.
//!
//! Everything here is blocking file I/O: run it with `spawn_blocking`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use resvg::{tiny_skia, usvg};
use sill_protocol::messages::AppInfo;

/// Icons are this many pixels square.
pub const ICON_SIZE: u32 = 64;

/// The apps and their icons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Apps {
    /// By name, case ignored.
    pub list: Vec<AppInfo>,
    /// PNGs by app ID.
    pub icons: HashMap<String, Vec<u8>>,
}

/// One desktop entry worth listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The desktop file ID without `.desktop`.
    pub id: String,
    /// The name, in the user's language where the entry has it.
    pub name: String,
    /// The `Icon` key: a theme icon name or an absolute path.
    pub icon: Option<String>,
}

/// Where to look, from the environment.
#[derive(Debug, Clone)]
pub struct Places {
    /// `$XDG_DATA_HOME` then each of `$XDG_DATA_DIRS`, earlier wins.
    pub data_dirs: Vec<PathBuf>,
    /// The desktop's names in `$XDG_CURRENT_DESKTOP` (`ubuntu`, `GNOME`).
    pub desktops: Vec<String>,
    /// The user's language, most specific first (`en_GB`, `en`).
    pub languages: Vec<String>,
    /// The icon theme (`org.gnome.desktop.interface icon-theme`).
    pub icon_theme: String,
    /// `$PATH`, for `TryExec`.
    pub path: Vec<PathBuf>,
}

impl Places {
    /// This session's places.
    pub fn from_env() -> Places {
        let var = |name| std::env::var(name).ok().filter(|v: &String| !v.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let mut data_dirs = Vec::new();
        if let Some(dir) = var("XDG_DATA_HOME").map(PathBuf::from).or_else(|| home.map(|h| h.join(".local/share"))) {
            data_dirs.push(dir);
        }
        let dirs = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        data_dirs.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
        let desktops = var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').map(str::to_owned).collect();
        let locale = var("LC_ALL").or_else(|| var("LC_MESSAGES")).or_else(|| var("LANG")).unwrap_or_default();
        let path = var("PATH").unwrap_or_default().split(':').map(PathBuf::from).collect();
        Places { data_dirs, desktops, languages: languages(&locale), icon_theme: icon_theme(), path }
    }

    /// Lists the apps and renders their icons.
    pub fn apps(&self) -> Apps {
        let entries = self.entries();
        let themes = self.theme_chain();
        let mut icons = HashMap::new();
        for entry in &entries {
            let Some(icon) = &entry.icon else { continue };
            if let Some(png) = self.find_icon(icon, &themes).and_then(|path| render(&path)) {
                icons.insert(entry.id.clone(), png);
            }
        }
        let list = entries.into_iter().map(|e| AppInfo { name: e.name, bundle_id: e.id }).collect();
        Apps { list, icons }
    }

    /// The entries to list, sorted by name.
    pub fn entries(&self) -> Vec<Entry> {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for dir in &self.data_dirs {
            let apps = dir.join("applications");
            for (id, path) in desktop_files(&apps) {
                // The first directory's file with an ID wins, listed or not (a user's copy that
                // hides a system app hides it).
                if !seen.insert(id.clone()) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else { continue };
                if let Some(entry) = self.parse(&id, &text) {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by_cached_key(|e| (e.name.to_lowercase(), e.id.clone()));
        entries
    }

    /// The desktop file of the app `id` (as [`Places::entries`] names it): the first directory's.
    pub fn desktop_file(&self, id: &str) -> Option<PathBuf> {
        self.data_dirs
            .iter()
            .flat_map(|dir| desktop_files(&dir.join("applications")))
            .find_map(|(found, path)| (found == id).then_some(path))
    }

    /// An entry to list, or `None` for one GNOME's app grid would not show.
    pub fn parse(&self, id: &str, text: &str) -> Option<Entry> {
        let keys = main_group(text);
        let get = |key: &str| keys.get(key).map(String::as_str);
        let truthy = |key: &str| get(key) == Some("true");
        if get("Type") != Some("Application") || truthy("NoDisplay") || truthy("Hidden") {
            return None;
        }
        let ours = |list: &str| list.split(';').any(|d| self.desktops.iter().any(|ours| ours.eq_ignore_ascii_case(d)));
        if get("OnlyShowIn").is_some_and(|l| !ours(l)) || get("NotShowIn").is_some_and(ours) {
            return None;
        }
        if let Some(program) = get("TryExec") {
            if !self.can_run(program) {
                return None;
            }
        }
        let name = self
            .languages
            .iter()
            .find_map(|lang| get(&format!("Name[{lang}]")))
            .or_else(|| get("Name"))
            .filter(|n| !n.trim().is_empty())?;
        let icon = get("Icon").map(str::trim).filter(|i| !i.is_empty()).map(str::to_owned);
        Some(Entry { id: id.to_owned(), name: name.trim().to_owned(), icon })
    }

    fn can_run(&self, program: &str) -> bool {
        let program = Path::new(program);
        if program.is_absolute() {
            return program.is_file();
        }
        self.path.iter().any(|dir| dir.join(program).is_file())
    }

    /// The theme, the themes it inherits from (depth first, each once), then `hicolor`.
    pub fn theme_chain(&self) -> Vec<String> {
        let mut chain = Vec::new();
        let mut todo = vec![self.icon_theme.clone()];
        while let Some(theme) = todo.pop() {
            if theme.is_empty() || chain.contains(&theme) {
                continue;
            }
            let inherits = self
                .data_dirs
                .iter()
                .find_map(|d| std::fs::read_to_string(d.join("icons").join(&theme).join("index.theme")).ok())
                .and_then(|text| text.lines().find_map(|l| l.strip_prefix("Inherits=").map(|v| v.trim().to_owned())))
                .unwrap_or_default();
            chain.push(theme);
            todo.extend(inherits.split(',').rev().map(|t| t.trim().to_owned()));
        }
        chain.retain(|t| t != "hicolor");
        chain.push("hicolor".into());
        chain
    }

    /// The file for an `Icon` value.
    pub fn find_icon(&self, icon: &str, themes: &[String]) -> Option<PathBuf> {
        if Path::new(icon).is_absolute() {
            return Path::new(icon).is_file().then(|| PathBuf::from(icon));
        }
        for theme in themes {
            let candidates: Vec<Candidate> = self
                .data_dirs
                .iter()
                .map(|d| d.join("icons").join(theme))
                .filter(|dir| dir.is_dir())
                .flat_map(|dir| theme_candidates(&dir, icon))
                .collect();
            if let Some(best) = best(&candidates) {
                return Some(best);
            }
        }
        self.data_dirs
            .iter()
            .map(|d| d.join("pixmaps"))
            .chain([PathBuf::from("/usr/share/pixmaps")])
            .find_map(|dir| ["png", "svg"].iter().map(|ext| dir.join(format!("{icon}.{ext}"))).find(|p| p.is_file()))
    }
}

/// `en_GB.UTF-8@euro` → `en_GB@euro`, `en_GB`, `en@euro`, `en` (the desktop entry spec's order).
fn languages(locale: &str) -> Vec<String> {
    let (rest, modifier) = match locale.split_once('@') {
        Some((r, m)) => (r, Some(m)),
        None => (locale, None),
    };
    let rest = rest.split('.').next().unwrap_or_default();
    if rest.is_empty() || rest == "C" || rest == "POSIX" {
        return Vec::new();
    }
    let (lang, country) = match rest.split_once('_') {
        Some((l, c)) => (l, Some(c)),
        None => (rest, None),
    };
    let mut out = Vec::new();
    if let (Some(c), Some(m)) = (country, modifier) {
        out.push(format!("{lang}_{c}@{m}"));
    }
    if let Some(c) = country {
        out.push(format!("{lang}_{c}"));
    }
    if let Some(m) = modifier {
        out.push(format!("{lang}@{m}"));
    }
    out.push(lang.to_owned());
    out
}

/// The icon theme GNOME uses, through `gsettings` (which every GNOME has); Adwaita without it.
fn icon_theme() -> String {
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Adwaita".into())
}

/// The `[Desktop Entry]` group's keys.
fn main_group(text: &str) -> HashMap<String, String> {
    let mut keys = HashMap::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
            continue;
        }
        if !inside || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            keys.entry(k.trim().to_owned()).or_insert_with(|| v.trim().to_owned());
        }
    }
    keys
}

/// The desktop files under `dir` with their IDs: the path below `dir` with `/` as `-`, without
/// `.desktop` (`kde4/kate.desktop` → `kde4-kate`).
fn desktop_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(folder) = todo.pop() {
        let Ok(read) = std::fs::read_dir(&folder) else { continue };
        let mut entries: Vec<_> = read.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                todo.push(path);
            } else if path.extension().is_some_and(|e| e == "desktop") {
                let Ok(relative) = path.strip_prefix(dir) else { continue };
                let id = relative.with_extension("").to_string_lossy().replace('/', "-");
                out.push((id, path));
            }
        }
    }
    out
}

/// An icon file in a theme and the pixels it has (`None`: scalable).
#[derive(Debug, Clone, PartialEq)]
struct Candidate {
    path: PathBuf,
    pixels: Option<u32>,
}

/// The icon's files in one theme folder, in either layout themes use, `48x48/apps/name.png`
/// (also `48x48@2x`, `scalable`) or `apps/48/name.png`, and in any context (an app's icon is
/// usually in `apps`, but some entries name one from `categories` or `legacy`). Symbolic icons and
/// the size-capped scalable folders (`scalable-max-32`) are skipped.
fn theme_candidates(theme: &Path, icon: &str) -> Vec<Candidate> {
    let subfolders = |dir: &Path| -> Vec<(String, PathBuf)> {
        let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
        read.flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect()
    };
    let is_size = |name: &str| name == "scalable" || size_pixels(name).is_some();
    let mut out = Vec::new();
    for (first, first_path) in subfolders(theme) {
        for (second, dir) in subfolders(&first_path) {
            let size = if is_size(&first) { &first } else { &second };
            if !is_size(size) || [&first, &second].iter().any(|n| n.contains("symbolic") || n.contains("max")) {
                continue;
            }
            for ext in ["png", "svg"] {
                let path = dir.join(format!("{icon}.{ext}"));
                if path.is_file() {
                    let pixels = if ext == "svg" { None } else { Some(size_pixels(size).unwrap_or(0)) };
                    out.push(Candidate { path, pixels });
                }
            }
        }
    }
    out
}

/// `48x48` → 48, `48x48@2x` → 96, `48` → 48, `scalable` → `None`.
fn size_pixels(name: &str) -> Option<u32> {
    let (size, factor) = match name.split_once('@') {
        Some((s, f)) => (s, f.trim_end_matches('x').parse::<u32>().ok()?),
        None => (name, 1),
    };
    let first = size.split('x').next()?;
    first.parse::<u32>().ok().map(|n| n * factor)
}

/// The best file: the smallest PNG of at least [`ICON_SIZE`] pixels, else an SVG, else the
/// largest PNG.
fn best(candidates: &[Candidate]) -> Option<PathBuf> {
    let big = candidates.iter().filter(|c| c.pixels.is_some_and(|p| p >= ICON_SIZE)).min_by_key(|c| c.pixels);
    let svg = candidates.iter().find(|c| c.pixels.is_none());
    let any = candidates.iter().filter(|c| c.pixels.is_some()).max_by_key(|c| c.pixels);
    big.or(svg).or(any).map(|c| c.path.clone())
}

/// An icon file as an [`ICON_SIZE`]-pixel PNG, its shape kept and centred.
pub fn render(path: &Path) -> Option<Vec<u8>> {
    let data = std::fs::read(path).ok()?;
    let mut out = tiny_skia::Pixmap::new(ICON_SIZE, ICON_SIZE)?;
    #[allow(clippy::cast_precision_loss)]
    let side = ICON_SIZE as f32;
    if path.extension().is_some_and(|e| e == "svg") {
        let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).ok()?;
        let s = tree.size();
        let scale = side / s.width().max(s.height());
        let dx = (side - s.width() * scale) / 2.0;
        let dy = (side - s.height() * scale) / 2.0;
        resvg::render(&tree, tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut out.as_mut());
    } else {
        let image = tiny_skia::Pixmap::decode_png(&data).ok()?;
        #[allow(clippy::cast_precision_loss)]
        let (w, h) = (image.width() as f32, image.height() as f32);
        let scale = side / w.max(h);
        let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        let transform =
            tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, (side - w * scale) / 2.0, (side - h * scale) / 2.0);
        out.draw_pixmap(0, 0, image.as_ref(), &paint, transform, None);
    }
    out.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(dir: &Path) -> Places {
        Places {
            data_dirs: vec![dir.join("home"), dir.join("system")],
            desktops: vec!["ubuntu".into(), "GNOME".into()],
            languages: languages("de_DE.UTF-8"),
            icon_theme: "Yaru-dark".into(),
            path: vec![dir.join("bin")],
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="red"/></svg>"#;

    #[test]
    fn languages_follow_the_spec_order() {
        assert_eq!(languages("sr_RS.UTF-8@latin"), ["sr_RS@latin", "sr_RS", "sr@latin", "sr"]);
        assert_eq!(languages("en_GB.UTF-8"), ["en_GB", "en"]);
        assert!(languages("C.UTF-8").is_empty());
    }

    #[test]
    fn lists_what_the_app_grid_shows_by_name_and_the_user_s_copy_wins() {
        let dir = tempfile::tempdir().unwrap();
        let p = places(dir.path());
        let apps = dir.path().join("system/applications");
        write(&apps.join("org.gnome.TextEditor.desktop"), "[Desktop Entry]\nType=Application\nName=Text Editor\nName[de]=Texteditor\nIcon=org.gnome.TextEditor\n[Desktop Action new]\nName=New Window\n");
        write(&apps.join("zeta.desktop"), "[Desktop Entry]\nType=Application\nName=alpha\n");
        write(&apps.join("hidden.desktop"), "[Desktop Entry]\nType=Application\nName=Hidden\nNoDisplay=true\n");
        write(&apps.join("kde.desktop"), "[Desktop Entry]\nType=Application\nName=KDE only\nOnlyShowIn=KDE;\n");
        write(&apps.join("notgnome.desktop"), "[Desktop Entry]\nType=Application\nName=Not here\nNotShowIn=GNOME;\n");
        write(&apps.join("missing.desktop"), "[Desktop Entry]\nType=Application\nName=Missing\nTryExec=nothere\n");
        write(&apps.join("link.desktop"), "[Desktop Entry]\nType=Link\nName=A link\n");
        write(&apps.join("kde4/kate.desktop"), "[Desktop Entry]\nType=Application\nName=Kate\nTryExec=kate\n");
        write(&dir.path().join("bin/kate"), "");
        // The user's copy hides a system app.
        write(&apps.join("ads.desktop"), "[Desktop Entry]\nType=Application\nName=Ads\n");
        write(
            &dir.path().join("home/applications/ads.desktop"),
            "[Desktop Entry]\nType=Application\nName=Ads\nHidden=true\n",
        );

        let listed: Vec<(String, String)> = p.entries().into_iter().map(|e| (e.id, e.name)).collect();
        let want = [("zeta", "alpha"), ("kde4-kate", "Kate"), ("org.gnome.TextEditor", "Texteditor")];
        assert_eq!(listed, want.map(|(a, b)| (a.to_owned(), b.to_owned())));
    }

    #[test]
    fn icons_come_from_the_theme_chain_and_render_square() {
        let dir = tempfile::tempdir().unwrap();
        let p = places(dir.path());
        let icons = dir.path().join("system/icons");
        write(&icons.join("Yaru-dark/index.theme"), "[Icon Theme]\nInherits=Yaru,hicolor\n");
        write(&icons.join("Yaru/index.theme"), "[Icon Theme]\nInherits=hicolor\n");
        assert_eq!(p.theme_chain(), ["Yaru-dark", "Yaru", "hicolor"]);

        // Yaru has a 32 px PNG and a 128 px one; hicolor an SVG: the 128 px PNG wins.
        let png = |side: u32| tiny_skia::Pixmap::new(side, side).unwrap().encode_png().unwrap();
        std::fs::create_dir_all(icons.join("Yaru/32x32/apps")).unwrap();
        std::fs::write(icons.join("Yaru/32x32/apps/editor.png"), png(32)).unwrap();
        std::fs::create_dir_all(icons.join("Yaru/64x64@2x/apps")).unwrap();
        std::fs::write(icons.join("Yaru/64x64@2x/apps/editor.png"), png(128)).unwrap();
        write(&icons.join("hicolor/scalable/apps/editor.svg"), SVG);
        write(&icons.join("hicolor/scalable/apps/drawing.svg"), SVG);
        write(&icons.join("hicolor/symbolic/apps/drawing.svg"), SVG);
        let chain = p.theme_chain();
        assert_eq!(p.find_icon("editor", &chain), Some(icons.join("Yaru/64x64@2x/apps/editor.png")));
        assert_eq!(p.find_icon("drawing", &chain), Some(icons.join("hicolor/scalable/apps/drawing.svg")));
        assert_eq!(p.find_icon("nothing", &chain), None);
        // Another context, and the apps/<size> layout.
        std::fs::create_dir_all(icons.join("Yaru/256x256/categories")).unwrap();
        std::fs::write(icons.join("Yaru/256x256/categories/locale.png"), png(256)).unwrap();
        assert_eq!(p.find_icon("locale", &chain), Some(icons.join("Yaru/256x256/categories/locale.png")));
        std::fs::create_dir_all(icons.join("hicolor/apps/96")).unwrap();
        std::fs::write(icons.join("hicolor/apps/96/old.png"), png(96)).unwrap();
        assert_eq!(p.find_icon("old", &chain), Some(icons.join("hicolor/apps/96/old.png")));

        // A 16×8 SVG becomes a 64×64 PNG with the shape centred: red in the middle, clear above.
        let out =
            tiny_skia::Pixmap::decode_png(&render(&icons.join("hicolor/scalable/apps/drawing.svg")).unwrap()).unwrap();
        assert_eq!((out.width(), out.height()), (ICON_SIZE, ICON_SIZE));
        assert_eq!(out.pixel(32, 32).unwrap().red(), 255);
        assert_eq!(out.pixel(32, 4).unwrap().alpha(), 0);
    }

    #[test]
    fn size_folders() {
        assert_eq!(size_pixels("48x48"), Some(48));
        assert_eq!(size_pixels("48x48@2x"), Some(96));
        assert_eq!(size_pixels("256"), Some(256));
        assert_eq!(size_pixels("scalable"), None);
    }
}
