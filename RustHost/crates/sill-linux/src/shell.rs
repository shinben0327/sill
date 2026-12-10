//! The windows of the desktop, through the Sill Linux GNOME Shell extension
//! (`RustHost/gnome-extension/`): list, focus, close, minimize, full screen, maximize, move and
//! resize, launch an app; and the pointer (where it is, its picture) and the shell's views for
//! trackpad gestures. On the Mac these are the Accessibility and CGWindowList calls of
//! `WindowCatalog`, `AppWindows` and `WindowSizer`, `NSCursor` and the gestures' shortcuts.
//!
//! GNOME on Wayland lets no ordinary process see or arrange other applications' windows; GNOME
//! Shell can, so the extension exports a small D-Bus service and [`Shell`] is its client. A window
//! is named by Mutter's window ID, which `RecordWindow` takes too ([`crate::mutter::Source::Window`]).
//!
//! The extension's files are compiled into the binary ([`EXTENSION_FILES`]), so
//! `sill-linux extension install` puts the matching version in place ([`install`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context as _, Result};
use sill_core::fit::Rect;
use zbus::zvariant::OwnedValue;

/// The extension's UUID (its folder's name).
pub const EXTENSION_UUID: &str = "sill-linux@shinben0327.github.io";

/// The interface version this host speaks (the extension's `Version` property).
pub const EXTENSION_VERSION: u32 = 4;

/// The extension's files, as `install` writes them (paths inside its folder).
pub const EXTENSION_FILES: [(&str, &str); 6] = [
    ("metadata.json", include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/metadata.json")),
    ("extension.js", include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/extension.js")),
    ("indicator.js", include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/indicator.js")),
    (
        "icons/sill-symbolic.svg",
        include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/icons/sill-symbolic.svg"),
    ),
    (
        "icons/sill-connected-symbolic.svg",
        include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/icons/sill-connected-symbolic.svg"),
    ),
    (
        "icons/sill-streaming-symbolic.svg",
        include_str!("../../../gnome-extension/sill-linux@shinben0327.github.io/icons/sill-streaming-symbolic.svg"),
    ),
];

#[zbus::proxy(
    interface = "io.github.shinben0327.SillLinux.Shell1",
    default_service = "io.github.shinben0327.SillLinux.Shell",
    default_path = "/io/github/shinben0327/SillLinux/Shell"
)]
trait Service {
    fn list_windows(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;
    fn activate(&self, id: u64) -> zbus::Result<bool>;
    fn close(&self, id: u64) -> zbus::Result<bool>;
    fn minimize(&self, id: u64) -> zbus::Result<bool>;
    fn set_fullscreen(&self, id: u64, fullscreen: bool) -> zbus::Result<bool>;
    fn set_maximized(&self, id: u64, maximized: bool) -> zbus::Result<bool>;
    fn move_resize(&self, id: u64, x: i32, y: i32, width: i32, height: i32) -> zbus::Result<bool>;
    fn launch_app(&self, app_id: &str) -> zbus::Result<bool>;
    fn thumbnail(&self, id: u64, width: u32, height: u32) -> zbus::Result<Vec<u8>>;
    fn pointer(&self) -> zbus::Result<(f64, f64)>;
    fn cursor_sprite(&self) -> zbus::Result<(Vec<u8>, f64, f64, f64, f64)>;
    fn watch_pointer(&self, watch: bool) -> zbus::Result<()>;
    fn gesture(&self, gesture: &str) -> zbus::Result<String>;
    #[zbus(signal)]
    fn windows_changed(&self) -> zbus::Result<()>;
    #[zbus(signal)]
    fn pointer_moved(&self, x: f64, y: f64) -> zbus::Result<()>;
    #[zbus(signal)]
    fn cursor_changed(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn version(&self) -> zbus::Result<u32>;
}

/// One window as the extension lists it (its state flags mirror the extension's dictionary).
#[derive(Debug, Clone, PartialEq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct ShellWindow {
    /// Mutter's window ID.
    pub id: u64,
    /// The title.
    pub title: String,
    /// The `.desktop` file ID without `.desktop`, or the window's application ID.
    pub app_id: String,
    /// The app's name.
    pub app_name: String,
    /// The owning process.
    pub pid: i32,
    /// Has the keyboard focus.
    pub focused: bool,
    /// Minimized.
    pub minimized: bool,
    /// Full screen.
    pub fullscreen: bool,
    /// Maximized.
    pub maximized: bool,
    /// The frame: the window as a person sees it.
    pub frame: Rect,
    /// The buffer: the frame and the shadows its client draws around it (the frame when the
    /// extension does not say).
    pub buffer: Rect,
    /// The monitor's index.
    pub monitor: i32,
    /// The workspace's index; -1 on every workspace.
    pub workspace: i32,
    /// On the workspace shown now.
    pub on_active_workspace: bool,
    /// Its monitor's scale (1 when the extension does not say).
    pub scale: f64,
}

impl ShellWindow {
    /// Reads one entry of `ListWindows`; `None` without an ID. Missing fields take their
    /// defaults, so a newer extension's extra fields and an older one's missing ones both work.
    pub fn from_dict(dict: &HashMap<String, OwnedValue>) -> Option<ShellWindow> {
        fn get<T: TryFrom<OwnedValue>>(dict: &HashMap<String, OwnedValue>, key: &str) -> Option<T> {
            dict.get(key).and_then(|v| v.try_clone().ok()).and_then(|v| T::try_from(v).ok())
        }
        let s = |key| get::<String>(dict, key).unwrap_or_default();
        let b = |key| get::<bool>(dict, key).unwrap_or(false);
        let i = |key| get::<i32>(dict, key).unwrap_or(0);
        Some(ShellWindow {
            id: get::<u64>(dict, "id")?,
            title: s("title"),
            app_id: s("app_id"),
            app_name: s("app_name"),
            pid: i("pid"),
            focused: b("focused"),
            minimized: b("minimized"),
            fullscreen: b("fullscreen"),
            maximized: b("maximized"),
            frame: Rect { x: i("x"), y: i("y"), width: i("width"), height: i("height") },
            buffer: if dict.contains_key("buffer_width") {
                Rect { x: i("buffer_x"), y: i("buffer_y"), width: i("buffer_width"), height: i("buffer_height") }
            } else {
                Rect { x: i("x"), y: i("y"), width: i("width"), height: i("height") }
            },
            monitor: i("monitor"),
            workspace: get::<i32>(dict, "workspace").unwrap_or(-1),
            on_active_workspace: b("on_active_workspace"),
            scale: get::<f64>(dict, "scale").filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0),
        })
    }
}

/// A connection to the extension's service.
#[derive(Debug, Clone)]
pub struct Shell {
    proxy: ServiceProxy<'static>,
}

impl Shell {
    /// Connects, and checks that the extension runs and speaks this host's version.
    pub async fn connect() -> Result<Shell> {
        let connection = zbus::Connection::session().await?;
        let proxy = ServiceProxy::new(&connection).await?;
        let version = proxy.version().await.map_err(|_| {
            anyhow!("the Sill Linux GNOME Shell extension is not running (`sill-linux extension install`, then log out and in)")
        })?;
        if version < EXTENSION_VERSION {
            return Err(anyhow!(
                "the GNOME Shell extension is version {version}, this host needs {EXTENSION_VERSION}: run `sill-linux extension install`, then log out and in"
            ));
        }
        Ok(Shell { proxy })
    }

    /// The windows, front to back.
    pub async fn windows(&self) -> Result<Vec<ShellWindow>> {
        Ok(self.proxy.list_windows().await?.iter().filter_map(ShellWindow::from_dict).collect())
    }

    /// A stream that yields each time the windows change.
    pub async fn changes(&self) -> Result<impl futures_util::Stream<Item = ()> + use<>> {
        use futures_util::StreamExt as _;
        Ok(self.proxy.receive_windows_changed().await?.map(|_| ()))
    }

    /// Brings a window forward and focuses it. `false`: no such window.
    pub async fn activate(&self, id: u64) -> Result<bool> {
        Ok(self.proxy.activate(id).await?)
    }

    /// Asks a window to close (it may ask to save first).
    pub async fn close(&self, id: u64) -> Result<bool> {
        Ok(self.proxy.close(id).await?)
    }

    /// Minimizes a window.
    pub async fn minimize(&self, id: u64) -> Result<bool> {
        Ok(self.proxy.minimize(id).await?)
    }

    /// Makes a window full screen, or not.
    pub async fn set_fullscreen(&self, id: u64, fullscreen: bool) -> Result<bool> {
        Ok(self.proxy.set_fullscreen(id, fullscreen).await?)
    }

    /// Maximizes a window, or not.
    pub async fn set_maximized(&self, id: u64, maximized: bool) -> Result<bool> {
        Ok(self.proxy.set_maximized(id, maximized).await?)
    }

    /// Places a window's frame (logical pixels), leaving full screen or maximized first.
    pub async fn move_resize(&self, id: u64, frame: Rect) -> Result<bool> {
        Ok(self.proxy.move_resize(id, frame.x, frame.y, frame.width, frame.height).await?)
    }

    /// A picture of a window's frame scaled to `width`×`height` on the GPU, as PNG; `None` for a
    /// window that is gone or has nothing to show (minimized).
    pub async fn thumbnail(&self, id: u64, width: u32, height: u32) -> Result<Option<Vec<u8>>> {
        let png = self.proxy.thumbnail(id, width, height).await?;
        Ok((!png.is_empty()).then_some(png))
    }

    /// Where the pointer is, in logical pixels.
    pub async fn pointer(&self) -> Result<(f64, f64)> {
        Ok(self.proxy.pointer().await?)
    }

    /// The pointer's picture; `None` while it is hidden.
    pub async fn cursor_sprite(&self) -> Result<Option<sill_core::pointer::Sprite>> {
        let (png, hot_x, hot_y, width, height) = self.proxy.cursor_sprite().await?;
        Ok((!png.is_empty()).then_some(sill_core::pointer::Sprite {
            png,
            hotspot: (hot_x, hot_y),
            size: (width, height),
        }))
    }

    /// Starts or stops the pointer's signals for this connection ([`Shell::pointer_moves`],
    /// [`Shell::cursor_changes`]); the extension stops them too when the connection closes.
    pub async fn watch_pointer(&self, watch: bool) -> Result<()> {
        Ok(self.proxy.watch_pointer(watch).await?)
    }

    /// Where the pointer moves, while watched.
    pub async fn pointer_moves(&self) -> Result<impl futures_util::Stream<Item = (f64, f64)> + use<>> {
        use futures_util::StreamExt as _;
        let moves = self.proxy.receive_pointer_moved().await?;
        Ok(moves.filter_map(|signal| std::future::ready(signal.args().ok().map(|a| (a.x, a.y)))))
    }

    /// A stream that yields each time the pointer's picture changes, while watched.
    pub async fn cursor_changes(&self) -> Result<impl futures_util::Stream<Item = ()> + use<>> {
        use futures_util::StreamExt as _;
        Ok(self.proxy.receive_cursor_changed().await?.map(|_| ()))
    }

    /// A trackpad gesture (kind 28's name) as the shell's own views and workspaces; what it did,
    /// in words for the log.
    pub async fn gesture(&self, gesture: &str) -> Result<String> {
        Ok(self.proxy.gesture(gesture).await?)
    }

    /// Opens an app by its `.desktop` ID, or brings it forward. `false`: not installed.
    pub async fn launch_app(&self, app_id: &str) -> Result<bool> {
        Ok(self.proxy.launch_app(app_id).await?)
    }
}

// MARK: Installing

/// Where this user's extensions live: `$XDG_DATA_HOME/gnome-shell/extensions`.
pub fn extensions_dir() -> Result<PathBuf> {
    let data = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/share"),
    };
    Ok(data.join("gnome-shell/extensions"))
}

/// Writes the extension's files into `dir/<uuid>/`, replacing what is there. Returns the folder.
pub fn write_extension(dir: &Path) -> Result<PathBuf> {
    let folder = dir.join(EXTENSION_UUID);
    std::fs::create_dir_all(&folder).with_context(|| format!("making {}", folder.display()))?;
    for (name, text) in EXTENSION_FILES {
        let path = folder.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("making {}", parent.display()))?;
        }
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(folder)
}

#[zbus::proxy(
    interface = "org.gnome.Shell.Extensions",
    default_service = "org.gnome.Shell.Extensions",
    default_path = "/org/gnome/Shell/Extensions"
)]
trait ShellExtensions {
    fn enable_extension(&self, uuid: &str) -> zbus::Result<bool>;
    fn get_extension_info(&self, uuid: &str) -> zbus::Result<HashMap<String, OwnedValue>>;
    /// GNOME's switch for every extension the user installed (the Extensions app's main switch).
    #[zbus(property)]
    fn user_extensions_enabled(&self) -> zbus::Result<bool>;
}

/// The command that turns GNOME's switch for user extensions back on.
pub const USER_EXTENSIONS_ON: &str = "gsettings set org.gnome.shell disable-user-extensions false";

/// Why the extension does not run, when GNOME Shell can say: every user extension switched off,
/// the extension not installed, not enabled, or failed. `None` when it cannot tell.
pub async fn why_not_running() -> Option<String> {
    let connection = zbus::Connection::session().await.ok()?;
    let extensions = ShellExtensionsProxy::new(&connection).await.ok()?;
    if extensions.user_extensions_enabled().await == Ok(false) {
        return Some(format!(
            "GNOME has every extension you installed switched off (the Extensions app's main switch), this \
             host's too: turn them on in the Extensions app, or run `{USER_EXTENSIONS_ON}`"
        ));
    }
    let info = extensions.get_extension_info(EXTENSION_UUID).await.ok()?;
    if info.is_empty() {
        return Some("the extension is not installed: run `sill-linux extension install`, then log out and in".into());
    }
    let number = |key: &str| info.get(key).and_then(|v| f64::try_from(v).ok());
    let enabled = info.get("enabled").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
    let error = info.get("error").and_then(|v| <&str>::try_from(v).ok()).unwrap_or("").to_owned();
    Some(match number("state") {
        _ if !enabled => "the extension is installed but not enabled: run `sill-linux extension install`".into(),
        // GNOME Shell's ExtensionState: 3 ERROR, 4 OUT_OF_DATE.
        Some(s) if (s - 3.0).abs() < 0.5 => format!("the extension failed to start: {error}"),
        Some(s) if (s - 4.0).abs() < 0.5 => "the extension does not support this GNOME Shell version".into(),
        _ => "the extension is enabled but not loaded yet: log out and in".into(),
    })
}

/// What installing found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// The shell runs the extension now.
    Running,
    /// The files are in place and enabled; GNOME Shell on Wayland loads a new extension at the
    /// next login.
    AfterLogin,
    /// Installed and enabled, but GNOME has every user extension switched off
    /// ([`USER_EXTENSIONS_ON`] turns them on).
    UserExtensionsOff,
}

/// Installs this binary's extension for the user and enables it.
pub async fn install() -> Result<Installed> {
    let folder = write_extension(&extensions_dir()?)?;
    tracing::info!("wrote {}", folder.display());
    let connection = zbus::Connection::session().await?;
    let extensions = ShellExtensionsProxy::new(&connection).await?;
    // A shell that already knows the extension (an update) enables it at once; one that does not
    // keeps the request in its settings and loads it at the next login.
    let _ = extensions.enable_extension(EXTENSION_UUID).await;
    enable_in_settings()?;
    let running = match Shell::connect().await {
        Ok(shell) => shell.proxy.version().await.is_ok_and(|v| v >= EXTENSION_VERSION),
        Err(_) => false,
    };
    if !running && extensions.user_extensions_enabled().await == Ok(false) {
        return Ok(Installed::UserExtensionsOff);
    }
    Ok(if running { Installed::Running } else { Installed::AfterLogin })
}

/// Adds the UUID to `org.gnome.shell enabled-extensions` (through `gsettings`, which every GNOME
/// has), so the next login loads it.
fn enable_in_settings() -> Result<()> {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.shell", "enabled-extensions"])
        .output()
        .context("running gsettings")?;
    let current = String::from_utf8_lossy(&out.stdout);
    let Some(updated) = with_uuid(current.trim(), EXTENSION_UUID) else { return Ok(()) };
    let status = std::process::Command::new("gsettings")
        .args(["set", "org.gnome.shell", "enabled-extensions", &updated])
        .status()
        .context("running gsettings")?;
    if !status.success() {
        return Err(anyhow!("gsettings could not enable the extension"));
    }
    Ok(())
}

/// A GVariant string list (`['a', 'b']`, `@as []`) with `uuid` added; `None` if it is there.
fn with_uuid(list: &str, uuid: &str) -> Option<String> {
    let inner = list.trim_start_matches("@as").trim().trim_start_matches('[').trim_end_matches(']');
    let mut items: Vec<String> =
        inner.split(',').map(|s| s.trim().trim_matches('\'').to_owned()).filter(|s| !s.is_empty()).collect();
    if items.iter().any(|s| s == uuid) {
        return None;
    }
    items.push(uuid.to_owned());
    Some(format!("[{}]", items.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    #[test]
    fn reads_a_window_dictionary() {
        let mut dict: HashMap<String, OwnedValue> = HashMap::new();
        let mut put = |k: &str, v: Value<'_>| {
            dict.insert(k.to_owned(), v.try_to_owned().unwrap());
        };
        put("id", Value::U64(7));
        put("title", Value::from("Notes — Text Editor"));
        put("app_id", Value::from("org.gnome.TextEditor"));
        put("focused", Value::Bool(true));
        put("width", Value::I32(800));
        put("future_field", Value::from("ignored"));
        let w = ShellWindow::from_dict(&dict).unwrap();
        assert_eq!((w.id, w.title.as_str(), w.app_id.as_str()), (7, "Notes — Text Editor", "org.gnome.TextEditor"));
        assert!(w.focused && !w.minimized);
        assert_eq!(w.frame, Rect { x: 0, y: 0, width: 800, height: 0 });
        assert_eq!(w.workspace, -1, "missing: on every workspace");
        assert!((w.scale - 1.0).abs() < f64::EPSILON, "missing: scale 1");
        assert!(ShellWindow::from_dict(&HashMap::new()).is_none(), "no ID");
    }

    #[test]
    fn adds_the_uuid_to_the_enabled_list_once() {
        assert_eq!(with_uuid("@as []", "x@y").as_deref(), Some("['x@y']"));
        assert_eq!(with_uuid("['a@b', 'c@d']", "x@y").as_deref(), Some("['a@b', 'c@d', 'x@y']"));
        assert_eq!(with_uuid("['a@b', 'x@y']", "x@y"), None);
    }

    #[test]
    fn writes_the_extension_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = write_extension(dir.path()).unwrap();
        let metadata: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(folder.join("metadata.json")).unwrap()).unwrap();
        assert_eq!(metadata["uuid"], EXTENSION_UUID, "the folder's name is the UUID");
        let js = std::fs::read_to_string(folder.join("extension.js")).unwrap();
        assert!(js.contains(&format!("const VERSION = {EXTENSION_VERSION};")), "the extension speaks our version");
        assert!(folder.join("icons/sill-symbolic.svg").is_file(), "Sill's glyph");
    }

    #[test]
    fn gnome_knows_the_glyphs_for_svg() {
        // GNOME Shell (through gdk-pixbuf and shared-mime-info) takes a file for SVG only with
        // `<svg` in its first 256 bytes; a glyph that it does not shows as an empty top-bar button.
        for (path, text) in EXTENSION_FILES.iter().filter(|(path, _)| path.starts_with("icons/")) {
            assert!(text.find("<svg").is_some_and(|at| at < 256), "{path} starts with something else");
        }
    }

    #[test]
    fn every_file_of_the_extension_is_installed() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../gnome-extension").join(EXTENSION_UUID);
        let mut on_disk = Vec::new();
        let mut dirs = vec![source.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    on_disk.push(path.strip_prefix(&source).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        on_disk.sort();
        let mut listed: Vec<&str> = EXTENSION_FILES.iter().map(|(name, _)| *name).collect();
        listed.sort_unstable();
        assert_eq!(on_disk, listed, "EXTENSION_FILES lists the folder's files");
    }
}
