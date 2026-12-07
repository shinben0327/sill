//! The host's control interface on the session bus, so `sill-linux pair`, `sill-linux cancel`
//! and (later) a GNOME Shell extension can drive a running host.
//!
//! Name `io.github.saffsanity.SillLinux`, object `/io/github/saffsanity/SillLinux`, interface
//! `io.github.saffsanity.SillLinux1`. Only processes of the same user can reach the session bus.

use std::sync::Arc;

use anyhow::{Context as _, Result};

use crate::host::Host;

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
}

/// Asks a running host to open a pairing window.
pub async fn ask_open_pairing() -> Result<String> {
    let connection = zbus::Connection::session().await?;
    let proxy = RemoteProxy::new(&connection).await?;
    proxy
        .open_pairing()
        .await
        .context("no sill-linux host is running")
}

/// Asks a running host to close its pairing window.
pub async fn ask_cancel_pairing() -> Result<()> {
    let connection = zbus::Connection::session().await?;
    let proxy = RemoteProxy::new(&connection).await?;
    proxy
        .cancel_pairing()
        .await
        .context("no sill-linux host is running")
}
