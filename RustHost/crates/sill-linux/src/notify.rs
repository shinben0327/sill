//! What the person at the host sees: the pairing code and QR code in the terminal, and a desktop
//! notification (`org.freedesktop.Notifications`) when a device asks to pair or pairs.

use std::sync::Arc;

use sill_core::host::Host;
use sill_core::ui::announce;
use tokio::sync::broadcast::error::RecvError;

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: std::collections::HashMap<&str, zbus::zvariant::Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;
}

/// Sends desktop notifications, replacing its last one.
#[derive(Debug, Default)]
pub struct Notifier {
    connection: Option<zbus::Connection>,
    last: u32,
}

impl Notifier {
    /// Shows `summary` and `body`; quietly nothing without a desktop session.
    pub async fn show(&mut self, summary: &str, body: &str) {
        if self.connection.is_none() {
            self.connection = zbus::Connection::session().await.ok();
        }
        let Some(connection) = &self.connection else {
            return;
        };
        let Ok(proxy) = NotificationsProxy::new(connection).await else {
            return;
        };
        // Sill's icon once `sill-linux install` has put it in the icon theme; the desktop entry's
        // name, for GNOME to show the notification as the app's.
        let icon = if crate::service::icon_installed() { crate::service::ICON } else { "video-display" };
        let hints = std::collections::HashMap::from([(
            "desktop-entry",
            zbus::zvariant::Value::from(crate::service::DESKTOP_ENTRY.trim_end_matches(".desktop")),
        )]);
        if let Ok(id) = proxy.notify("Sill", self.last, icon, summary, body, &[], hints, 0).await {
            self.last = id;
        }
    }
}

/// Prints and notifies host events until the host goes away.
pub async fn run(host: Arc<Host>, notify: bool) {
    let mut events = host.subscribe();
    let mut notifier = Notifier::default();
    loop {
        let event = match events.recv().await {
            Ok(e) => e,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        let Some(said) = announce(&event) else { continue };
        println!("{}", said.text);
        if let (true, Some((summary, body))) = (notify, said.notice) {
            notifier.show(&summary, &body).await;
        }
    }
}
