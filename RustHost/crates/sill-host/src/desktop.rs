//! The desktop's windows and apps as the coordinator sees them: a list that changes, actions on
//! a window, launching an app (`WindowCatalog` and `WindowSizer` on the Mac).
//!
//! [`Desktop`] is the backend: [`GnomeDesktop`] asks the Sill GNOME Shell extension
//! ([`crate::shell`]); [`NoDesktop`] has nothing; tests use a fake. [`Catalog`] is the
//! coordinator's copy of the list, which gives each window the small, stable ID devices name it
//! by.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use anyhow::Result;
use sill_protocol::messages::WindowInfo;
use tokio::sync::mpsc;

use crate::apps::Apps;
use crate::pointer::PointerEvent;
use crate::shell::{Shell, ShellWindow};

/// One window, as a backend reports it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DesktopWindow {
    /// The backend's ID (Mutter's window ID), what [`crate::screen::Target::Window`] streams.
    pub key: u64,
    /// The title.
    pub title: String,
    /// The app's ID (the `.desktop` file ID without `.desktop`).
    pub app_id: String,
    /// The app's name.
    pub app_name: String,
    /// Width in logical pixels.
    pub width: i32,
    /// Height in logical pixels.
    pub height: i32,
    /// The frame's left edge in logical pixels.
    pub x: i32,
    /// The frame's top edge in logical pixels.
    pub y: i32,
    /// Maximized now.
    pub maximized: bool,
    /// The frame's top left from the window's buffer's, in logical pixels: the width of the
    /// shadows a client draws around its window (0 for a full-screen or maximized one).
    pub frame_offset: (i32, i32),
    /// Full screen now.
    pub fullscreen: bool,
    /// Its monitor's scale: pixels per logical pixel.
    pub scale: f64,
    /// On screen: not minimized, and on the workspace shown.
    pub on_screen: bool,
}

impl DesktopWindow {
    /// Its frame for [`crate::fit`].
    pub fn frame(&self) -> crate::fit::Frame {
        let rect = crate::shell::Rect { x: self.x, y: self.y, width: self.width, height: self.height };
        crate::fit::Frame { rect, maximized: self.maximized }
    }
}

impl From<&ShellWindow> for DesktopWindow {
    fn from(w: &ShellWindow) -> DesktopWindow {
        DesktopWindow {
            key: w.id,
            title: w.title.clone(),
            app_id: w.app_id.clone(),
            app_name: w.app_name.clone(),
            width: w.frame.width,
            height: w.frame.height,
            x: w.frame.x,
            y: w.frame.y,
            maximized: w.maximized,
            frame_offset: (w.frame.x - w.buffer.x, w.frame.y - w.buffer.y),
            fullscreen: w.fullscreen,
            scale: w.scale,
            on_screen: !w.minimized && w.on_active_workspace,
        }
    }
}

/// What to do to a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    /// Bring it forward and focus it (a minimized window comes back).
    Activate,
    /// Ask it to close.
    Close,
    /// Minimize it.
    Minimize,
    /// Enter or leave full screen.
    Fullscreen(bool),
    /// Maximize or restore it.
    Maximize(bool),
    /// Place its frame (logical pixels), leaving full screen or maximized first.
    Place(crate::shell::Rect),
}

/// Work a backend does outside the coordinator's task.
pub type Work<T> = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

/// A desktop's windows and apps.
pub trait Desktop: Send + Sync {
    /// Sends the whole window list, front to back, now and each time it changes, until `updates`
    /// closes or the backend goes away.
    fn watch(&self, updates: mpsc::Sender<Vec<DesktopWindow>>) -> Work<()>;
    /// Acts on a window. `false`: no such window.
    fn act(&self, key: u64, action: WindowAction) -> Work<bool>;
    /// Opens an app, or brings it forward. `false`: not installed.
    fn launch(&self, app_id: &str) -> Work<bool>;
    /// Looks for the installed apps and their icons (a fresh look each call).
    fn apps(&self) -> Work<Apps>;
    /// A window's thumbnail of `width`×`height` pixels as JPEG; `None` when it has none now.
    fn thumbnail(&self, key: u64, width: u32, height: u32) -> Work<Option<Vec<u8>>>;
    /// Whether [`Desktop::pointer`] reports the pointer, so devices can draw it themselves.
    fn reports_pointer(&self) -> bool {
        false
    }
    /// Sends where the pointer is and its picture, now and each time either changes, until
    /// `events` closes.
    fn pointer(&self, _events: mpsc::Sender<PointerEvent>) -> Work<()> {
        Box::pin(async { Ok(()) })
    }
    /// Whether it takes trackpad gestures ([`Desktop::gesture`]).
    fn takes_gestures(&self) -> bool {
        false
    }
    /// A trackpad gesture (kind 28's name); what it did, in words for the log.
    fn gesture(&self, _gesture: &str) -> Work<String> {
        Box::pin(async { Ok("nothing: this desktop takes no gestures".to_owned()) })
    }
}

/// A desktop with no windows and no apps.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoDesktop;

impl Desktop for NoDesktop {
    fn watch(&self, _updates: mpsc::Sender<Vec<DesktopWindow>>) -> Work<()> {
        Box::pin(async { Ok(()) })
    }
    fn act(&self, _key: u64, _action: WindowAction) -> Work<bool> {
        Box::pin(async { Ok(false) })
    }
    fn launch(&self, _app_id: &str) -> Work<bool> {
        Box::pin(async { Ok(false) })
    }
    fn apps(&self) -> Work<Apps> {
        Box::pin(async { Ok(Apps::default()) })
    }
    fn thumbnail(&self, _key: u64, _width: u32, _height: u32) -> Work<Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }
}

/// GNOME without the extension: no windows, but the installed apps, opened with `gio launch`,
/// so a device's Apps drawer still lists and opens them.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlainDesktop;

impl Desktop for PlainDesktop {
    fn watch(&self, _updates: mpsc::Sender<Vec<DesktopWindow>>) -> Work<()> {
        Box::pin(async { Ok(()) })
    }
    fn act(&self, _key: u64, _action: WindowAction) -> Work<bool> {
        Box::pin(async { Ok(false) })
    }
    fn launch(&self, app_id: &str) -> Work<bool> {
        let app_id = app_id.to_owned();
        Box::pin(async move {
            let Some(path) = crate::apps::Places::from_env().desktop_file(&app_id) else { return Ok(false) };
            let status = tokio::process::Command::new("gio")
                .arg("launch")
                .arg(&path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await?;
            Ok(status.success())
        })
    }
    fn apps(&self) -> Work<Apps> {
        Box::pin(async { Ok(tokio::task::spawn_blocking(|| crate::apps::Places::from_env().apps()).await?) })
    }
    fn thumbnail(&self, _key: u64, _width: u32, _height: u32) -> Work<Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }
}

/// The GNOME desktop, through the Sill GNOME Shell extension.
#[derive(Debug, Clone)]
pub struct GnomeDesktop {
    shell: Shell,
}

impl GnomeDesktop {
    /// Connects to the extension; fails when it does not run (the error says how to install it).
    pub async fn connect() -> Result<GnomeDesktop> {
        Ok(GnomeDesktop { shell: Shell::connect().await? })
    }
}

fn snapshot(windows: &[ShellWindow]) -> Vec<DesktopWindow> {
    windows.iter().map(DesktopWindow::from).collect()
}

impl Desktop for GnomeDesktop {
    fn watch(&self, updates: mpsc::Sender<Vec<DesktopWindow>>) -> Work<()> {
        use futures_util::StreamExt as _;
        let shell = self.shell.clone();
        Box::pin(async move {
            // Subscribe first, so no change between the first list and the subscription is lost.
            let mut changes = shell.changes().await?;
            let mut last = snapshot(&shell.windows().await?);
            updates.send(last.clone()).await?;
            while changes.next().await.is_some() {
                let now = snapshot(&shell.windows().await?);
                // The extension signals for things the catalog does not show (focus, position).
                if now != last {
                    updates.send(now.clone()).await?;
                    last = now;
                }
            }
            Ok(())
        })
    }

    fn act(&self, key: u64, action: WindowAction) -> Work<bool> {
        let shell = self.shell.clone();
        Box::pin(async move {
            match action {
                WindowAction::Activate => shell.activate(key).await,
                WindowAction::Close => shell.close(key).await,
                WindowAction::Minimize => shell.minimize(key).await,
                WindowAction::Fullscreen(on) => shell.set_fullscreen(key, on).await,
                WindowAction::Maximize(on) => shell.set_maximized(key, on).await,
                WindowAction::Place(frame) => shell.move_resize(key, frame).await,
            }
        })
    }

    fn launch(&self, app_id: &str) -> Work<bool> {
        let shell = self.shell.clone();
        let app_id = app_id.to_owned();
        Box::pin(async move { shell.launch_app(&app_id).await })
    }

    fn apps(&self) -> Work<Apps> {
        Box::pin(async { Ok(tokio::task::spawn_blocking(|| crate::apps::Places::from_env().apps()).await?) })
    }

    fn thumbnail(&self, key: u64, width: u32, height: u32) -> Work<Option<Vec<u8>>> {
        let shell = self.shell.clone();
        Box::pin(async move {
            let Some(png) = shell.thumbnail(key, width, height).await? else { return Ok(None) };
            Ok(tokio::task::spawn_blocking(move || crate::thumbnails::jpeg_from_png(&png)).await?)
        })
    }

    fn reports_pointer(&self) -> bool {
        true
    }

    fn pointer(&self, events: mpsc::Sender<PointerEvent>) -> Work<()> {
        let shell = self.shell.clone();
        Box::pin(async move {
            // Subscribed before watching, so nothing between the first read and the signals is lost.
            let moves = shell.pointer_moves().await?;
            let changes = shell.cursor_changes().await?;
            shell.watch_pointer(true).await?;
            let result = report_pointer(&shell, moves, changes, &events).await;
            let _ = shell.watch_pointer(false).await;
            result
        })
    }

    fn takes_gestures(&self) -> bool {
        true
    }

    fn gesture(&self, gesture: &str) -> Work<String> {
        let shell = self.shell.clone();
        let gesture = gesture.to_owned();
        Box::pin(async move { shell.gesture(&gesture).await })
    }
}

/// The pointer's first place and picture, then each move and new picture, until `events` closes.
/// A move that finds the channel full is dropped (the next one says where it is); a picture waits.
async fn report_pointer(
    shell: &Shell,
    moves: impl futures_util::Stream<Item = (f64, f64)>,
    changes: impl futures_util::Stream<Item = ()>,
    events: &mpsc::Sender<PointerEvent>,
) -> Result<()> {
    use futures_util::StreamExt as _;
    let (x, y) = shell.pointer().await?;
    events.send(PointerEvent::Moved(x, y)).await?;
    if let Some(sprite) = shell.cursor_sprite().await? {
        events.send(PointerEvent::Shape(sprite)).await?;
    }
    let (mut moves, mut changes) = (std::pin::pin!(moves), std::pin::pin!(changes));
    loop {
        tokio::select! {
            () = events.closed() => return Ok(()),
            Some((x, y)) = moves.next() => {
                let _ = events.try_send(PointerEvent::Moved(x, y));
            }
            Some(()) = changes.next() => {
                if let Some(sprite) = shell.cursor_sprite().await? {
                    events.send(PointerEvent::Shape(sprite)).await?;
                }
            }
            else => return Ok(()),
        }
    }
}

/// The coordinator's copy of the window list. Devices name a window by a `u32` that must stay
/// the same for the window's life; Mutter's IDs are `u64`, so each window gets the next number
/// when it first appears, and the number is never reused while the host runs.
#[derive(Debug, Default)]
pub struct Catalog {
    windows: Vec<(u32, DesktopWindow)>,
    ids: HashMap<u64, u32>,
    next: u32,
}

impl Catalog {
    /// Takes a new list. Returns whether what devices see changed.
    pub fn update(&mut self, windows: Vec<DesktopWindow>) -> bool {
        let mut ids = HashMap::with_capacity(windows.len());
        let mut numbered = Vec::with_capacity(windows.len());
        for w in windows {
            if ids.contains_key(&w.key) {
                continue; // listed twice: the first (frontmost) counts
            }
            let id = self.ids.get(&w.key).copied().unwrap_or_else(|| {
                self.next += 1;
                self.next
            });
            ids.insert(w.key, id);
            numbered.push((id, w));
        }
        self.ids = ids;
        let changed = numbered != self.windows;
        self.windows = numbered;
        changed
    }

    /// The list as devices get it (kind 2's `windows`).
    pub fn infos(&self) -> Vec<WindowInfo> {
        self.windows
            .iter()
            .map(|(id, w)| WindowInfo {
                id: *id,
                title: w.title.clone(),
                app_name: w.app_name.clone(),
                bundle_id: w.app_id.clone(),
                width: w.width.into(),
                height: w.height.into(),
            })
            .collect()
    }

    /// The window a device names.
    pub fn get(&self, id: u32) -> Option<&DesktopWindow> {
        self.windows.iter().find(|(i, _)| *i == id).map(|(_, w)| w)
    }

    /// The device's name for a backend's window.
    pub fn id_of(&self, key: u64) -> Option<u32> {
        self.ids.get(&key).copied()
    }

    /// Every window, with its ID.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &DesktopWindow)> {
        self.windows.iter().map(|(id, w)| (*id, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(key: u64, title: &str) -> DesktopWindow {
        DesktopWindow { key, title: title.into(), app_id: "org.gnome.TextEditor".into(), ..DesktopWindow::default() }
    }

    #[test]
    fn a_window_keeps_its_id_and_ids_are_never_reused() {
        let mut c = Catalog::default();
        assert!(c.update(vec![window(900, "a"), window(5_000_000_000, "b")]));
        let ids: Vec<u32> = c.infos().iter().map(|w| w.id).collect();
        assert_eq!(ids, [1, 2], "small numbers, front to back");
        assert_eq!(c.id_of(5_000_000_000), Some(2), "a u64 key gets a u32 ID");

        // b comes forward and a new window c opens: same IDs, the new one gets 3.
        assert!(c.update(vec![window(5_000_000_000, "b"), window(7, "c"), window(900, "a")]));
        let ids: Vec<u32> = c.infos().iter().map(|w| w.id).collect();
        assert_eq!(ids, [2, 3, 1]);

        // a closes, then a new window takes Mutter's old key: a new ID, not a's.
        c.update(vec![window(5_000_000_000, "b"), window(7, "c")]);
        assert_eq!(c.get(1), None);
        c.update(vec![window(900, "again")]);
        assert_eq!(c.id_of(900), Some(4));
    }

    #[test]
    fn says_whether_devices_see_a_change() {
        let mut c = Catalog::default();
        assert!(c.update(vec![window(1, "a")]));
        assert!(!c.update(vec![window(1, "a")]), "the same list");
        assert!(c.update(vec![window(1, "a — edited")]), "a new title");
        assert!(!c.update(vec![window(1, "a — edited"), window(1, "a — edited")]), "a key twice counts once");
        assert_eq!(c.get(1).map(|w| w.title.as_str()), Some("a — edited"));
        assert_eq!(c.infos()[0].bundle_id, "org.gnome.TextEditor");
    }
}
