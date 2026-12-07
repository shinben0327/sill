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
use serde::Serialize;
use tokio::sync::mpsc;

use crate::host::{Host, HostEvent};
use crate::remote::Change;
use crate::session::Event;

/// The `Changed` signal comes at most this often.
pub const CHANGED_SPACING: Duration = Duration::from_millis(250);

/// What the status menu shows, as `Status` (the D-Bus method) sends it (JSON, camelCase).
#[derive(Debug, Serialize)]
#[allow(clippy::struct_excessive_bools)] // one per switch the menu shows
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The name devices show.
    pub name: String,
    /// This host's version.
    pub version: String,
    /// The devices connected now.
    pub connected: Vec<ConnectedStatus>,
    /// What streams, in words.
    pub streaming: Option<String>,
    /// The paired devices.
    pub paired: Vec<PairedStatus>,
    /// The open pairing window.
    pub pairing: Option<PairingStatus>,
    /// "unlocked", "locked" or "offConsole".
    pub lock: &'static str,
    /// Remote Access is on.
    pub remote_access: bool,
    /// The remote door listens (0: it does not).
    pub remote_listening: u16,
    /// The internet switch.
    pub internet: bool,
    /// The stream settings.
    pub max_fps: i64,
    /// Bits per second.
    pub bitrate: i64,
    /// 2 ("Retina") or 1 ("Standard").
    pub capture_scale: f64,
    /// The encoder's fastest preset.
    pub prioritize_speed: bool,
    /// The Desktop's last stop is the Virtual Desktop.
    pub virtual_desktop: bool,
    /// Send Audio.
    pub send_audio: bool,
    /// This build can send sound (the cargo feature `sound`).
    pub sound_available: bool,
    /// The systemd user unit starts the host at login.
    pub launch_at_login: bool,
}

/// A connected device.
#[derive(Debug, Serialize)]
pub struct ConnectedStatus {
    /// Its name.
    pub name: String,
    /// Where it comes from, in words.
    pub origin: String,
}

/// A paired device.
#[derive(Debug, Serialize)]
pub struct PairedStatus {
    /// Its name.
    pub name: String,
    /// Its key (base64url), for the D-Bus method `RemoveDevice`.
    pub key: String,
}

/// An open pairing window.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    /// The 12 digits, grouped.
    pub code: String,
    /// The QR code as an SVG document.
    pub qr_svg: String,
    /// Seconds left.
    pub seconds_left: u64,
    /// The device that asked, when one did.
    pub asked_by: Option<String>,
}

/// Remote Access as `RemoteStatus` reports it: on, the configured port, the port the door listens
/// on (0: it does not), the internet switch, the address name, and the addresses as (host, port
/// (0: the remote port), kind, via).
pub type RemoteStatus = (bool, u16, u16, bool, String, Vec<(String, u16, String, String)>);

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
        let open = self.host.pairing_open();
        if open {
            self.host.offer();
            String::new()
        } else {
            sill_protocol::pairing::code::grouped(&self.host.open_pairing(None))
        }
    }

    /// Closes the pairing window.
    fn cancel_pairing(&self) {
        self.host.cancel_pairing();
    }

    /// Remote Access as it is now.
    fn remote_status(&self) -> RemoteStatus {
        let config = self.host.config();
        let addresses =
            self.host.addresses().into_iter().map(|a| (a.host, a.port.unwrap_or(0), a.kind, a.via)).collect();
        let listening = self.host.reach().listening.unwrap_or(0);
        (config.remote_access, config.remote_port, listening, config.internet, config.address_name, addresses)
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
        let mut wanted = self.host.config().stream.to_wire();
        #[allow(clippy::cast_possible_truncation)] // checked by `accept`, which drops what is out of range
        match key {
            "maxFps" => wanted.max_fps = value as i64,
            "bitrate" => wanted.bitrate = value as i64,
            "captureScale" => wanted.capture_scale = value,
            "prioritizeSpeed" => wanted.prioritize_speed = value != 0.0,
            "sendAudio" => wanted.send_audio = Some(value != 0.0),
            _ => return Err(zbus::fdo::Error::InvalidArgs(format!("no stream setting \"{key}\""))),
        }
        self.host
            .update_config(|c| c.stream.accept(&wanted))
            .map_err(|e| zbus::fdo::Error::Failed(format!("{e:#}")))?;
        let _ = self.events.send(Event::SettingsChanged).await;
        Ok(())
    }

    /// The Virtual Desktop as the Desktop's last stop, or not.
    async fn set_virtual_desktop(&self, on: bool) -> zbus::fdo::Result<()> {
        self.host.update_config(|c| c.virtual_desktop = on).map_err(|e| zbus::fdo::Error::Failed(format!("{e:#}")))?;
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
        let mut refused = None;
        self.host
            .update_config(|c| refused = change.apply(c).err())
            .map_err(|e| zbus::fdo::Error::Failed(format!("{e:#}")))?;
        refused.map_or(Ok(()), |why| Err(zbus::fdo::Error::InvalidArgs(why)))
    }
}

/// What the status menu shows now.
pub fn status(host: &Host) -> Status {
    let config = host.config();
    let activity = host.activity();
    let pairing = match host.pairing_offer() {
        Some(HostEvent::PairingOffer { code, url, seconds_left, asked_by }) => Some(PairingStatus {
            code: sill_protocol::pairing::code::grouped(&code),
            qr_svg: crate::ui::qr_svg(&url).unwrap_or_default(),
            seconds_left,
            asked_by,
        }),
        _ => None,
    };
    Status {
        name: host.name(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        connected: activity.devices.into_iter().map(|d| ConnectedStatus { name: d.name, origin: d.origin }).collect(),
        streaming: activity.streaming,
        paired: host
            .devices()
            .into_iter()
            .map(|d| PairedStatus { name: d.display_name().to_owned(), key: d.fingerprint })
            .collect(),
        pairing,
        lock: match host.gate().reading() {
            crate::lock::Reading::Unlocked => "unlocked",
            crate::lock::Reading::ScreenLocked => "locked",
            crate::lock::Reading::OffConsole => "offConsole",
        },
        remote_access: config.remote_access,
        remote_listening: host.reach().listening.unwrap_or(0),
        internet: config.internet,
        max_fps: config.stream.max_fps,
        bitrate: config.stream.bitrate,
        capture_scale: config.stream.capture_scale,
        prioritize_speed: config.stream.prioritize_speed,
        virtual_desktop: config.virtual_desktop,
        send_audio: config.stream.send_audio,
        sound_available: crate::sound::AVAILABLE,
        launch_at_login: crate::service::enabled(),
    }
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
