//! Bonjour: advertising the home door as `_sill._tcp` through Avahi's D-Bus API (the Mac's
//! `NWListener.Service`).
//!
//! The TXT record carries `r`, a recognition tag made fresh for every registration (a device that
//! paired recognises this host by it whatever its name), and `p`, `"1"` while pairing is required
//! at home and `"0"` while any device may start a session (`HomeDoorTXT`).

use anyhow::{Context as _, Result};
use futures_util::StreamExt as _;
use sill_protocol::pairing::{home_door_txt, recognition_tag};
use zbus::zvariant::OwnedObjectPath;

#[zbus::proxy(
    interface = "org.freedesktop.Avahi.Server",
    default_service = "org.freedesktop.Avahi",
    default_path = "/"
)]
trait AvahiServer {
    #[zbus(name = "EntryGroupNew")]
    fn entry_group_new(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(name = "GetAlternativeServiceName")]
    fn get_alternative_service_name(&self, name: &str) -> zbus::Result<String>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Avahi.EntryGroup",
    default_service = "org.freedesktop.Avahi"
)]
trait AvahiEntryGroup {
    #[allow(clippy::too_many_arguments)]
    #[zbus(name = "AddService")]
    fn add_service(
        &self,
        interface: i32,
        protocol: i32,
        flags: u32,
        name: &str,
        service_type: &str,
        domain: &str,
        host: &str,
        port: u16,
        txt: Vec<Vec<u8>>,
    ) -> zbus::Result<()>;
    #[zbus(name = "Commit")]
    fn commit(&self) -> zbus::Result<()>;
    #[zbus(name = "Reset")]
    fn reset(&self) -> zbus::Result<()>;
    #[zbus(name = "Free")]
    fn free(&self) -> zbus::Result<()>;
    #[zbus(signal, name = "StateChanged")]
    fn state_changed(&self, state: i32, error: String) -> zbus::Result<()>;
}

const AVAHI_IF_UNSPEC: i32 = -1;
const AVAHI_PROTO_UNSPEC: i32 = -1;
const STATE_ESTABLISHED: i32 = 2;
const STATE_COLLISION: i32 = 3;
const STATE_FAILURE: i32 = 4;

/// The TXT record for one registration.
pub fn txt_record(recognition_key: &[u8; 32], require_pairing: bool) -> Vec<Vec<u8>> {
    vec![
        format!(
            "{}={}",
            recognition_tag::TXT_KEY,
            recognition_tag::make(recognition_key, None)
        )
        .into_bytes(),
        format!(
            "{}={}",
            home_door_txt::KEY,
            home_door_txt::value(require_pairing)
        )
        .into_bytes(),
    ]
}

/// A registered service; dropping it does not unregister (Avahi frees the group when this
/// process's D-Bus connection closes), [`Advertisement::withdraw`] does.
#[derive(Debug)]
pub struct Advertisement {
    group: AvahiEntryGroupProxy<'static>,
    /// The name it got (Avahi may have added " #2" for a collision).
    pub name: String,
}

impl Advertisement {
    /// Registers `name` on `port` with `txt`, taking an alternative name on a collision.
    pub async fn register(name: &str, port: u16, txt: Vec<Vec<u8>>) -> Result<Advertisement> {
        let connection = zbus::Connection::system()
            .await
            .context("connecting to the system bus")?;
        let server = AvahiServerProxy::new(&connection).await?;
        let path = server
            .entry_group_new()
            .await
            .context("Avahi is not running (sudo systemctl enable --now avahi-daemon)")?;
        let group = AvahiEntryGroupProxy::builder(&connection)
            .path(path)?
            .build()
            .await?;
        let mut states = group.receive_state_changed().await?;
        let mut name = name.to_owned();
        for _ in 0..10 {
            group
                .add_service(
                    AVAHI_IF_UNSPEC,
                    AVAHI_PROTO_UNSPEC,
                    0,
                    &name,
                    sill_protocol::SERVICE_TYPE,
                    "",
                    "",
                    port,
                    txt.clone(),
                )
                .await
                .context("adding the service")?;
            group.commit().await?;
            loop {
                let Some(signal) = states.next().await else {
                    anyhow::bail!("Avahi went away")
                };
                let args = signal.args()?;
                match args.state {
                    STATE_ESTABLISHED => {
                        tracing::info!(
                            "advertising \"{name}\" ({}) on port {port}",
                            sill_protocol::SERVICE_TYPE
                        );
                        return Ok(Advertisement { group, name });
                    }
                    STATE_COLLISION => {
                        let next = server.get_alternative_service_name(&name).await?;
                        tracing::info!(
                            "the name \"{name}\" is taken on this network; using \"{next}\""
                        );
                        name = next;
                        group.reset().await?;
                        break;
                    }
                    STATE_FAILURE => anyhow::bail!("Avahi failed to register: {}", args.error),
                    _ => {}
                }
            }
        }
        anyhow::bail!("no free service name after 10 tries")
    }

    /// Unregisters.
    pub async fn withdraw(self) {
        let _ = self.group.free().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_has_a_fresh_matching_tag_and_the_door() {
        let key = [5u8; 32];
        let a = txt_record(&key, true);
        let b = txt_record(&key, false);
        let tag = |t: &[Vec<u8>]| String::from_utf8(t[0][2..].to_vec()).unwrap();
        assert!(recognition_tag::matches(&tag(&a), &key));
        assert_ne!(tag(&a), tag(&b), "a fresh nonce every registration");
        assert_eq!(a[1], b"p=1");
        assert_eq!(b[1], b"p=0");
    }
}
