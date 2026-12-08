//! The host's control interface on the session bus, so `sill-linux pair`, `sill-linux remote` and
//! the status menu (the GNOME Shell extension's top-bar icon) drive a running host.
//!
//! Name `io.github.shinben0327.SillLinux`, object `/io/github/shinben0327/SillLinux`, interface
//! `io.github.shinben0327.SillLinux1`. Only processes of the same user can reach the session bus.
//!
//! The status menu reads `Status` (the D-Bus method), a JSON object ([`Status`]), again at each
//! `Changed` signal, which follows [`Host::changes`] at most every [`CHANGED_SPACING`].

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use tokio::sync::mpsc;

use sill_core::host::Host;
use sill_core::menu::{self, RemoteStatus, Status};
use sill_core::remote::Change;
use sill_core::session::Event;

/// The `Changed` signal comes at most this often.
pub const CHANGED_SPACING: Duration = Duration::from_millis(250);

/// The bus name.
pub const BUS_NAME: &str = "io.github.shinben0327.SillLinux";
/// The object path.
pub const OBJECT_PATH: &str = "/io/github/shinben0327/SillLinux";
/// The interface.
pub const INTERFACE: &str = "io.github.shinben0327.SillLinux1";

/// The served object.
#[derive(Debug)]
pub struct Control {
    host: Arc<Host>,
    events: mpsc::Sender<Event>,
}

#[zbus::interface(name = "io.github.shinben0327.SillLinux1")]
impl Control {
    /// Opens a pairing window (or shows the open one again); its code is shown by the host.
    fn open_pairing(&self) -> String {
        menu::open_pairing(&self.host)
    }

    /// Closes the pairing window.
    fn cancel_pairing(&self) {
        self.host.cancel_pairing();
    }

    /// Remote Access as it is now.
    fn remote_status(&self) -> RemoteStatus {
        menu::remote_status(&self.host)
    }

    /// Turns Remote Access on or off; `port` 0 keeps the port.
    fn set_remote_access(&self, on: bool, port: u16) -> zbus::fdo::Result<()> {
        self.change(&Change::Access(on, (port != 0).then_some(port)))
    }

    /// The internet switch.
    fn set_internet_access(&self, on: bool) -> zbus::fdo::Result<()> {
        self.change(&Change::Internet(on))
    }

    /// The address name; empty clears it.
    fn set_address_name(&self, name: &str) -> zbus::fdo::Result<()> {
        self.change(&Change::AddressName(name.into()))
    }

    /// What the status menu shows: [`Status`] as JSON.
    fn status(&self) -> String {
        serde_json::to_string(&status(&self.host)).unwrap_or_default()
    }

    /// Changes one stream setting, as a device's Settings would: `maxFps` (60, 120), `bitrate`
    /// (bits per second), `captureScale` (1, 2), `prioritizeSpeed` or `sendAudio` (0, 1).
    async fn set_stream_setting(&self, key: &str, value: f64) -> zbus::fdo::Result<()> {
        menu::set_stream_setting(&self.host, key, value).map_err(zbus::fdo::Error::InvalidArgs)?;
        let _ = self.events.send(Event::SettingsChanged).await;
        Ok(())
    }

    /// The Virtual Desktop as the Desktop's last stop, or not.
    async fn set_virtual_desktop(&self, on: bool) -> zbus::fdo::Result<()> {
        menu::set_virtual_desktop(&self.host, on).map_err(zbus::fdo::Error::Failed)?;
        let _ = self.events.send(Event::SettingsChanged).await;
        Ok(())
    }

    /// Unpairs a device by its key or name.
    fn remove_device(&self, which: &str) -> zbus::fdo::Result<u32> {
        let gone = self.host.remove_devices(which).map_err(|e| zbus::fdo::Error::Failed(format!("{e:#}")))?;
        Ok(u32::try_from(gone.len()).unwrap_or(u32::MAX))
    }

    /// Starts the host at login, or not (the systemd user unit, [`crate::service`]).
    async fn set_launch_at_login(&self, on: bool) -> zbus::fdo::Result<()> {
        crate::service::set_enabled(on).await.map_err(|e| zbus::fdo::Error::Failed(format!("{e:#}")))?;
        self.host.changed();
        Ok(())
    }

    /// Quits the host, as Ctrl-C would.
    fn quit(&self) {
        self.host.request_quit();
    }

    /// The host's name.
    #[zbus(property)]
    fn name(&self) -> String {
        self.host.name()
    }

    /// The host's Mac ID.
    #[zbus(property, name = "MacID")]
    fn mac_id(&self) -> String {
        self.host.identity().mac_id()
    }
}

impl Control {
    fn change(&self, change: &Change) -> zbus::fdo::Result<()> {
        menu::change_remote(&self.host, change).map_err(zbus::fdo::Error::InvalidArgs)
    }
}

/// What the menu shows now, with what this platform knows.
pub fn status(host: &Host) -> Status {
    menu::status(
        host,
        menu::Facts { sound_available: sill_media::sound::AVAILABLE, launch_at_login: crate::service::enabled() },
    )
}

/// Serves [`Control`] until the returned connection drops, with its `Changed` signal.
pub async fn serve(host: Arc<Host>, events: mpsc::Sender<Event>) -> Result<zbus::Connection> {
    let mut changes = host.changes();
    let connection = zbus::connection::Builder::session()?
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, Control { host, events })?
        .build()
        .await
        .context("another sill-linux may already be running (the D-Bus name is taken)")?;
    let signals = connection.clone();
    tokio::spawn(async move {
        // `Changed`, no arguments: something `Status` shows changed. Sent by hand (zbus's
        // `#[zbus(signal)]` would add undocumented helpers); the status menu names it itself.
        while changes.changed().await.is_ok() {
            if signals.emit_signal(None::<()>, OBJECT_PATH, INTERFACE, "Changed", &()).await.is_err() {
                return;
            }
            tokio::time::sleep(CHANGED_SPACING).await;
        }
    });
    Ok(connection)
}

#[zbus::proxy(
    interface = "io.github.shinben0327.SillLinux1",
    default_service = "io.github.shinben0327.SillLinux",
    default_path = "/io/github/shinben0327/SillLinux"
)]
trait Remote {
    fn open_pairing(&self) -> zbus::Result<String>;
    fn cancel_pairing(&self) -> zbus::Result<()>;
    fn remote_status(&self) -> zbus::Result<RemoteStatus>;
    fn set_remote_access(&self, on: bool, port: u16) -> zbus::Result<()>;
    fn set_internet_access(&self, on: bool) -> zbus::Result<()>;
    fn set_address_name(&self, name: &str) -> zbus::Result<()>;
}

/// The running host's control interface, when a host runs.
async fn running_host() -> Option<RemoteProxy<'static>> {
    let connection = zbus::Connection::session().await.ok()?;
    let owned = zbus::fdo::DBusProxy::new(&connection).await.ok()?.name_has_owner(BUS_NAME.try_into().ok()?).await;
    if !owned.unwrap_or(false) {
        return None;
    }
    RemoteProxy::new(&connection).await.ok()
}

/// Whether a host runs (its name is on the session bus).
pub async fn host_running() -> bool {
    running_host().await.is_some()
}

/// The running host's Remote Access, or `None` when no host runs.
///
/// # Errors
///
/// The host did not answer.
pub async fn ask_remote_status() -> Result<Option<RemoteStatus>> {
    let Some(proxy) = running_host().await else { return Ok(None) };
    Ok(Some(proxy.remote_status().await?))
}

/// Makes `change` on the running host; `false` when no host runs.
///
/// # Errors
///
/// The host refused the change (its message says why) or did not answer.
pub async fn ask_remote_change(change: &Change) -> Result<bool> {
    let Some(proxy) = running_host().await else { return Ok(false) };
    let answer = match change {
        Change::Access(on, port) => proxy.set_remote_access(*on, port.unwrap_or(0)).await,
        Change::Internet(on) => proxy.set_internet_access(*on).await,
        Change::AddressName(name) => proxy.set_address_name(name).await,
    };
    match answer {
        Ok(()) => Ok(true),
        Err(zbus::Error::MethodError(_, Some(why), _)) => anyhow::bail!(why),
        Err(e) => Err(e.into()),
    }
}

/// Asks a running host to open a pairing window.
pub async fn ask_open_pairing() -> Result<String> {
    let connection = zbus::Connection::session().await?;
    let proxy = RemoteProxy::new(&connection).await?;
    proxy.open_pairing().await.context("no sill-linux host is running")
}

/// Asks a running host to close its pairing window.
pub async fn ask_cancel_pairing() -> Result<()> {
    let connection = zbus::Connection::session().await?;
    let proxy = RemoteProxy::new(&connection).await?;
    proxy.cancel_pairing().await.context("no sill-linux host is running")
}
