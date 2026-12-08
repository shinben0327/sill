//! GNOME's desktop for [`sill_core::desktop`] (`WindowCatalog` and Accessibility on the Mac):
//! the windows, their actions and the pointer through the Sill GNOME Shell extension
//! ([`crate::shell`]), the apps from desktop entries ([`crate::apps`]); the apps alone when the
//! extension is not on.

use anyhow::Result;
use sill_core::apps::Apps;
use sill_core::desktop::{Desktop, DesktopWindow, WindowAction, Work};
use sill_core::pointer::PointerEvent;
use tokio::sync::mpsc;

use crate::shell::{Shell, ShellWindow};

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
            Ok(tokio::task::spawn_blocking(move || sill_core::thumbnails::jpeg_from_png(&png)).await?)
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
