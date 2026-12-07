//! GNOME's own remote-desktop APIs: `org.gnome.Mutter.RemoteDesktop` (input, clipboard) and
//! `org.gnome.Mutter.ScreenCast` (a monitor, a window, or a virtual monitor as a PipeWire stream).
//!
//! These are the private Mutter interfaces gnome-remote-desktop uses. A process in the user's
//! session may call them without a permission prompt; Mutter exports each session object to the
//! connection that made it alone, so one [`zbus::Connection`] holds a whole session.
//!
//! A [`Session`] links one remote-desktop session with one screen-cast session, so input can be
//! aimed at a stream's own coordinates (`NotifyPointerMotionAbsolute(stream, x, y)`), as
//! gnome-remote-desktop does.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use anyhow::{bail, Context as _, Result};
use futures_util::StreamExt as _;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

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
    #[zbus(signal)]
    fn closed(&self) -> zbus::Result<()>;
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
        Ok(Session { remote, stream_path: stream_path.to_string(), node_id })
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

/// The primary monitor's scale (2 at 200 %): stream pixels per logical pixel of a monitor stream.
/// 1 when Mutter does not say.
pub async fn primary_scale() -> f64 {
    async fn read() -> zbus::Result<f64> {
        let connection = zbus::Connection::session().await?;
        let (_, _, logical, _) = DisplayConfigProxy::new(&connection).await?.get_current_state().await?;
        Ok(logical.iter().find(|m| m.4).or(logical.first()).map_or(1.0, |m| m.2))
    }
    read().await.ok().filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0)
}
