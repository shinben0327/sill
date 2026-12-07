//! GNOME's own remote-desktop APIs: `org.gnome.Mutter.RemoteDesktop` (input, clipboard) and
//! `org.gnome.Mutter.ScreenCast` (a monitor, a window, or a virtual monitor as a PipeWire stream).
//!
//! These are the private Mutter interfaces gnome-remote-desktop uses. A process in the user's
//! session may call them without a permission prompt; Mutter exports each session object to the
//! connection that made it alone, so one [`zbus::Connection`] holds a whole session.
//!
//! A [`ClipboardSession`] is a remote-desktop session with no screen, for the clipboard alone: it
//! lives while devices share the clipboard, whether or not anything streams.
//!
//! A [`Session`] links one remote-desktop session with one screen-cast session, so input can be
//! aimed at a stream's own coordinates (`NotifyPointerMotionAbsolute(stream, x, y)`), as
//! gnome-remote-desktop does.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use anyhow::{bail, Context as _, Result};
use futures_util::StreamExt as _;
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::input::{Action, InputSink};
use crate::keys::KeyAction;

#[zbus::proxy(
    interface = "org.gnome.Mutter.RemoteDesktop",
    default_service = "org.gnome.Mutter.RemoteDesktop",
    default_path = "/org/gnome/Mutter/RemoteDesktop"
)]
trait RemoteDesktop {
    fn create_session(&self) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(interface = "org.gnome.Mutter.RemoteDesktop.Session", default_service = "org.gnome.Mutter.RemoteDesktop")]
trait RemoteDesktopSession {
    fn start(&self) -> zbus::Result<()>;
    fn stop(&self) -> zbus::Result<()>;
    fn notify_keyboard_keycode(&self, keycode: u32, state: bool) -> zbus::Result<()>;
    fn notify_keyboard_keysym(&self, keysym: u32, state: bool) -> zbus::Result<()>;
    fn notify_pointer_button(&self, button: i32, state: bool) -> zbus::Result<()>;
    fn notify_pointer_axis(&self, dx: f64, dy: f64, flags: u32) -> zbus::Result<()>;
    fn notify_pointer_axis_discrete(&self, axis: u32, steps: i32) -> zbus::Result<()>;
    fn notify_pointer_motion_absolute(&self, stream: &str, x: f64, y: f64) -> zbus::Result<()>;
    fn notify_pointer_motion_relative(&self, dx: f64, dy: f64) -> zbus::Result<()>;
    fn enable_clipboard(&self, options: HashMap<&str, Value<'_>>) -> zbus::Result<()>;
    fn set_selection(&self, options: HashMap<&str, Value<'_>>) -> zbus::Result<()>;
    fn selection_read(&self, mime_type: &str) -> zbus::Result<OwnedFd>;
    fn selection_write(&self, serial: u32) -> zbus::Result<OwnedFd>;
    fn selection_write_done(&self, serial: u32, success: bool) -> zbus::Result<()>;
    #[zbus(signal)]
    fn closed(&self) -> zbus::Result<()>;
    /// The clipboard has a new owner: `mime-types` (as) it offers, `session-is-owner` (b) when
    /// it is this session.
    #[zbus(signal)]
    fn selection_owner_changed(&self, options: HashMap<String, OwnedValue>) -> zbus::Result<()>;
    /// An app pastes what this session offered: answer with `SelectionWrite(serial)`.
    #[zbus(signal)]
    fn selection_transfer(&self, mime_type: String, serial: u32) -> zbus::Result<()>;
    #[zbus(property)]
    fn session_id(&self) -> zbus::Result<String>;
}

#[zbus::proxy(
    interface = "org.gnome.Mutter.ScreenCast",
    default_service = "org.gnome.Mutter.ScreenCast",
    default_path = "/org/gnome/Mutter/ScreenCast"
)]
trait ScreenCast {
    fn create_session(&self, properties: HashMap<&str, Value<'_>>) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(interface = "org.gnome.Mutter.ScreenCast.Session", default_service = "org.gnome.Mutter.ScreenCast")]
trait ScreenCastSession {
    fn record_monitor(&self, connector: &str, properties: HashMap<&str, Value<'_>>) -> zbus::Result<OwnedObjectPath>;
    fn record_window(&self, properties: HashMap<&str, Value<'_>>) -> zbus::Result<OwnedObjectPath>;
    fn record_virtual(&self, properties: HashMap<&str, Value<'_>>) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(interface = "org.gnome.Mutter.ScreenCast.Stream", default_service = "org.gnome.Mutter.ScreenCast")]
trait ScreenCastStream {
    #[zbus(signal, name = "PipeWireStreamAdded")]
    fn pipewire_stream_added(&self, node_id: u32) -> zbus::Result<()>;
    #[zbus(property)]
    fn parameters(&self) -> zbus::Result<HashMap<String, OwnedValue>>;
}

/// How the pointer appears in the stream (`cursor-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorMode {
    /// Not drawn.
    Hidden = 0,
    /// Drawn into the frames.
    Embedded = 1,
    /// Sent as stream metadata.
    Metadata = 2,
}

/// What to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A monitor by connector name (`""`: the primary monitor).
    Monitor(String),
    /// A new virtual monitor; its size is what the PipeWire consumer asks for.
    Virtual,
    /// One window by Mutter's window ID.
    Window(u64),
}

/// A linked remote-desktop and screen-cast session with one stream.
pub struct Session {
    remote: RemoteDesktopSessionProxy<'static>,
    stream_path: String,
    /// The PipeWire node to read frames from.
    pub node_id: u32,
    /// The stream's size in logical pixels (its `size` parameter): a window's picture is its
    /// monitor's logical size.
    pub size: Option<(i32, i32)>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("stream", &self.stream_path)
            .field("node_id", &self.node_id)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Creates the sessions, records `source`, starts, and waits for the PipeWire node.
    pub async fn start(source: &Source, cursor: CursorMode) -> Result<Session> {
        let connection = zbus::Connection::session().await?;
        let rd = RemoteDesktopProxy::new(&connection)
            .await
            .context("GNOME's remote desktop interface is not there (is this a GNOME session?)")?;
        let rd_path = rd.create_session().await.context("creating a remote desktop session")?;
        let remote = RemoteDesktopSessionProxy::builder(&connection).path(rd_path)?.build().await?;
        let session_id = remote.session_id().await?;

        let sc = ScreenCastProxy::new(&connection).await?;
        let sc_path = sc
            .create_session(HashMap::from([("remote-desktop-session-id", Value::from(session_id.as_str()))]))
            .await
            .context("creating a screen cast session")?;
        let cast = ScreenCastSessionProxy::builder(&connection).path(sc_path)?.build().await?;
        let props = || HashMap::from([("cursor-mode", Value::from(cursor as u32))]);
        let stream_path = match source {
            Source::Monitor(connector) => cast.record_monitor(connector, props()).await,
            Source::Virtual => cast.record_virtual(props()).await,
            Source::Window(id) => {
                let mut p = props();
                p.insert("window-id", Value::from(*id));
                cast.record_window(p).await
            }
        }
        .with_context(|| format!("recording {source:?}"))?;
        let stream = ScreenCastStreamProxy::builder(&connection).path(stream_path.clone())?.build().await?;
        let mut added = stream.receive_pipewire_stream_added().await?;
        remote.start().await.context("starting the session")?;
        let node_id = match tokio::time::timeout(std::time::Duration::from_secs(5), added.next()).await {
            Ok(Some(signal)) => signal.args()?.node_id,
            Ok(None) => bail!("the stream ended before it began"),
            Err(_) => bail!("no PipeWire stream within 5 s"),
        };
        let size = stream.parameters().await.ok().and_then(|p| {
            let size = p.get("size")?;
            <(i32, i32)>::try_from(size.try_clone().ok()?).ok()
        });
        Ok(Session { remote, stream_path: stream_path.to_string(), node_id, size })
    }

    /// The stream's object path, which input calls name.
    pub fn stream(&self) -> &str {
        &self.stream_path
    }

    /// Ends the sessions (the virtual monitor, if any, goes away).
    pub async fn stop(&self) {
        let _ = self.remote.stop().await;
    }
}

impl InputSink for Session {
    fn apply(&self, actions: Vec<Action>) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let r = &self.remote;
            for action in actions {
                match action {
                    Action::Motion { x, y } => r.notify_pointer_motion_absolute(&self.stream_path, x, y).await?,
                    Action::Nudge { dx, dy } => r.notify_pointer_motion_relative(dx, dy).await?,
                    Action::Button { code, down } => r.notify_pointer_button(code, down).await?,
                    Action::Axis { dx, dy, flags } => r.notify_pointer_axis(dx, dy, flags).await?,
                    Action::Key(KeyAction::Key { code, down }) => r.notify_keyboard_keycode(code, down).await?,
                    Action::Key(KeyAction::Keysym { sym, down }) => r.notify_keyboard_keysym(sym, down).await?,
                }
            }
            Ok(())
        })
    }
}

#[zbus::proxy(
    interface = "org.gnome.Mutter.DisplayConfig",
    default_service = "org.gnome.Mutter.DisplayConfig",
    default_path = "/org/gnome/Mutter/DisplayConfig"
)]
trait DisplayConfig {
    #[allow(clippy::type_complexity)]
    fn get_current_state(
        &self,
    ) -> zbus::Result<(
        u32,
        Vec<(
            (String, String, String, String),
            Vec<(String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>)>,
            HashMap<String, OwnedValue>,
        )>,
        Vec<(i32, i32, f64, u32, bool, Vec<(String, String, String, String)>, HashMap<String, OwnedValue>)>,
        HashMap<String, OwnedValue>,
    )>;
}

/// A monitor as Mutter has it now.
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

/// A logical monitor's rectangle in the desktop's coordinates: at `(x, y)`, its mode's `pixels`
/// turned by `transform` (1, 3, 5 and 7 are a quarter turn) and divided by `scale` when the
/// layout is logical (`layout-mode` 1, GNOME's on Wayland), not when it is physical (2).
pub fn logical_area(
    x: i32,
    y: i32,
    pixels: (u32, u32),
    scale: f64,
    transform: u32,
    physical: bool,
) -> crate::pointer::Area {
    let (w, h) = if transform % 2 == 1 { (pixels.1, pixels.0) } else { pixels };
    let divide = if physical || !(scale.is_finite() && scale > 0.0) { 1.0 } else { scale };
    crate::pointer::Area {
        x: f64::from(x),
        y: f64::from(y),
        width: f64::from(w) / divide,
        height: f64::from(h) / divide,
    }
}

/// A monitor as Mutter's display settings list it: one of the Desktop's stops.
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

const UNKNOWN: Monitor = Monitor { scale: 1.0, refresh_hz: None, pixels: None, area: None };

/// Every logical monitor, as Mutter has them now (the first of a mirrored set; none when Mutter
/// does not answer).
pub async fn displays() -> Vec<Display> {
    async fn read() -> zbus::Result<Vec<Display>> {
        let connection = zbus::Connection::session().await?;
        let (_, monitors, logical, props) = DisplayConfigProxy::new(&connection).await?.get_current_state().await?;
        let physical = props.get("layout-mode").and_then(|v| u32::try_from(v).ok()) == Some(2);
        Ok(logical
            .iter()
            .filter_map(|l| {
                let connector = l.5.first()?.0.clone();
                let found = monitors.iter().find(|m| m.0 .0 == connector);
                let mode = found.and_then(|m| {
                    m.1.iter().find(|mode| mode.6.get("is-current").is_some_and(|v| bool::try_from(v).unwrap_or(false)))
                });
                let name = found
                    .and_then(|m| m.2.get("display-name"))
                    .and_then(|v| <&str>::try_from(v).ok())
                    .unwrap_or_default()
                    .to_owned();
                let pixels = mode.and_then(|m| Some((u32::try_from(m.1).ok()?, u32::try_from(m.2).ok()?)));
                let scale = if l.2.is_finite() && l.2 > 0.0 { l.2 } else { 1.0 };
                let monitor = Monitor {
                    scale,
                    refresh_hz: mode.map(|m| m.3),
                    pixels,
                    area: pixels.map(|p| logical_area(l.0, l.1, p, scale, l.3, physical)),
                };
                Some(Display { connector, name, primary: l.4, monitor })
            })
            .collect())
    }
    read().await.unwrap_or_default()
}

/// The monitor on `connector`, or the primary one for `""` (or one that is gone); scale 1 and
/// nothing else known when Mutter does not say.
pub async fn monitor(connector: &str) -> Monitor {
    let displays = displays().await;
    displays
        .iter()
        .find(|d| !connector.is_empty() && d.connector == connector)
        .or_else(|| displays.iter().find(|d| d.primary))
        .or(displays.first())
        .map_or(UNKNOWN, |d| d.monitor)
}

/// The primary monitor (scale 1 and nothing else known when Mutter does not say).
pub async fn primary_monitor() -> Monitor {
    monitor("").await
}

/// A remote-desktop session for the clipboard alone (`EnableClipboard`, `SetSelection`,
/// `SelectionRead`, `SelectionWrite`), as gnome-remote-desktop uses it. Mutter ends it when it is
/// stopped or its connection closes.
pub struct ClipboardSession {
    remote: RemoteDesktopSessionProxy<'static>,
}

impl std::fmt::Debug for ClipboardSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardSession").finish_non_exhaustive()
    }
}

/// A change of the clipboard's owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerChange {
    /// What the new owner offers.
    pub mime_types: Vec<String>,
    /// The owner is this session (what it set itself).
    pub ours: bool,
}

/// What the clipboard session hears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardSignal {
    /// Someone copied (or this session set the selection).
    Owner(OwnerChange),
    /// An app pastes what this session offers, as `mime_type`; answer `serial`.
    Transfer {
        /// The type wanted.
        mime_type: String,
        /// The transfer to answer.
        serial: u32,
    },
}

impl ClipboardSession {
    /// Creates and starts the session, and enables its clipboard.
    pub async fn start() -> Result<ClipboardSession> {
        let connection = zbus::Connection::session().await?;
        let rd = RemoteDesktopProxy::new(&connection)
            .await
            .context("GNOME's remote desktop interface is not there (is this a GNOME session?)")?;
        let path = rd.create_session().await.context("creating a remote desktop session")?;
        let remote = RemoteDesktopSessionProxy::builder(&connection).path(path)?.build().await?;
        remote.start().await.context("starting the clipboard session")?;
        remote.enable_clipboard(HashMap::new()).await.context("enabling the clipboard")?;
        Ok(ClipboardSession { remote })
    }

    /// The clipboard's changes and paste requests, as they come; ends with the session.
    pub async fn signals(&self) -> Result<impl futures_util::Stream<Item = ClipboardSignal> + Send + Unpin + use<>> {
        let owners = self.remote.receive_selection_owner_changed().await?.filter_map(|signal| async move {
            let options = signal.args().ok()?.options;
            // Mutter sends `(as)`, an array in a tuple; a bare `as` is taken too.
            let mime_types = options
                .get("mime-types")
                .and_then(|v| {
                    let tuple = <(Vec<String>,)>::try_from(v.try_clone().ok()?).ok().map(|(t,)| t);
                    tuple.or_else(|| Vec::<String>::try_from(v.try_clone().ok()?).ok())
                })
                .unwrap_or_default();
            let ours = options.get("session-is-owner").is_some_and(|v| bool::try_from(v).unwrap_or(false));
            Some(ClipboardSignal::Owner(OwnerChange { mime_types, ours }))
        });
        let transfers = self.remote.receive_selection_transfer().await?.filter_map(|signal| async move {
            let args = signal.args().ok()?;
            Some(ClipboardSignal::Transfer { mime_type: args.mime_type, serial: args.serial })
        });
        Ok(futures_util::stream::select(Box::pin(owners), Box::pin(transfers)))
    }

    /// Offers `mime_types` as this session's clipboard; apps that paste ask through
    /// [`ClipboardSignal::Transfer`].
    pub async fn offer(&self, mime_types: &[&str]) -> Result<()> {
        let types: Vec<&str> = mime_types.to_vec();
        self.remote.set_selection(HashMap::from([("mime-types", Value::from(types))])).await?;
        Ok(())
    }

    /// The clipboard's contents as `mime_type`: a pipe the owner writes into.
    pub async fn read(&self, mime_type: &str) -> Result<std::os::fd::OwnedFd> {
        Ok(self.remote.selection_read(mime_type).await?.into())
    }

    /// The pipe to write transfer `serial`'s contents into; then [`ClipboardSession::written`].
    pub async fn write(&self, serial: u32) -> Result<std::os::fd::OwnedFd> {
        Ok(self.remote.selection_write(serial).await?.into())
    }

    /// Says transfer `serial` is done (`false`: nothing was written).
    pub async fn written(&self, serial: u32, success: bool) -> Result<()> {
        self.remote.selection_write_done(serial, success).await?;
        Ok(())
    }

    /// Ends the session.
    pub async fn stop(&self) {
        let _ = self.remote.stop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::Area;

    #[test]
    fn a_monitor_s_area_in_the_desktop_s_coordinates() {
        let at = |x, y, width, height| Area { x, y, width, height };
        assert_eq!(logical_area(0, 0, (2560, 1600), 2.0, 0, false), at(0.0, 0.0, 1280.0, 800.0), "200 %, logical");
        assert_eq!(logical_area(1280, 0, (1280, 800), 1.25, 0, false), at(1280.0, 0.0, 1024.0, 640.0));
        assert_eq!(logical_area(0, 0, (2560, 1600), 2.0, 0, true), at(0.0, 0.0, 2560.0, 1600.0), "physical layout");
        assert_eq!(logical_area(0, 0, (1920, 1080), 1.0, 1, false), at(0.0, 0.0, 1080.0, 1920.0), "a quarter turn");
        assert_eq!(logical_area(0, 0, (1920, 1080), f64::NAN, 0, false), at(0.0, 0.0, 1920.0, 1080.0));
    }
}
