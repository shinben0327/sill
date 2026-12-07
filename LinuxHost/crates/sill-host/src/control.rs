//! The host's control interface on the session bus, so `sill-linux pair`, `sill-linux cancel`
//! and (later) a GNOME Shell extension can drive a running host.
//!
//! Name `io.github.saffsanity.SillLinux`, object `/io/github/saffsanity/SillLinux`, interface
//! `io.github.saffsanity.SillLinux1`. Only processes of the same user can reach the session bus.

use std::sync::Arc;

use anyhow::{Context as _, Result};

use crate::host::Host;
use crate::remote::Change;

/// Remote Access as `RemoteStatus` reports it: on, the configured port, the port the door listens
/// on (0: it does not), the internet switch, the address name, and the addresses as (host, port
/// (0: the remote port), kind, via).
pub type RemoteStatus = (bool, u16, u16, bool, String, Vec<(String, u16, String, String)>);

/// The bus name.
pub const BUS_NAME: &str = "io.github.saffsanity.SillLinux";
/// The object path.
pub const OBJECT_PATH: &str = "/io/github/saffsanity/SillLinux";

/// The served object.
#[derive(Debug)]
pub struct Control {
    host: Arc<Host>,
}

#[zbus::interface(name = "io.github.saffsanity.SillLinux1")]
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

/// Serves [`Control`] until the returned connection drops.
pub async fn serve(host: Arc<Host>) -> Result<zbus::Connection> {
    zbus::connection::Builder::session()?
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, Control { host })?
        .build()
        .await
        .context("another sill-linux may already be running (the D-Bus name is taken)")
}

#[zbus::proxy(
    interface = "io.github.saffsanity.SillLinux1",
    default_service = "io.github.saffsanity.SillLinux",
    default_path = "/io/github/saffsanity/SillLinux"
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
