//! What the person at the host sees: the pairing code and QR code in the terminal, and a desktop
//! notification (`org.freedesktop.Notifications`) when a device asks to pair or pairs.

use std::sync::Arc;

use qrcode::render::unicode;
use qrcode::QrCode;
use tokio::sync::broadcast::error::RecvError;

use crate::host::{Host, HostEvent};
use crate::pairing::CloseReason;

/// The QR code of `text` as terminal text (two rows of modules per line).
pub fn qr_text(text: &str) -> Option<String> {
    let code = QrCode::new(text.as_bytes()).ok()?;
    Some(
        code.render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build(),
    )
}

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
        if let Ok(id) = proxy
            .notify(
                "Sill",
                self.last,
                "video-display",
                summary,
                body,
                &[],
                std::collections::HashMap::new(),
                0,
            )
            .await
        {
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
        match event {
            HostEvent::PairingOffer {
                code,
                url,
                seconds_left,
                asked_by,
            } => {
                let grouped = sill_protocol::pairing::code::grouped(&code);
                let minutes = seconds_left.div_ceil(60);
                let who = asked_by
                    .as_deref()
                    .map(|n| format!("{n} asks to pair. "))
                    .unwrap_or_default();
                println!("\n{who}Pair a device with this code (open for {minutes} min):\n\n    {grouped}\n");
                if asked_by.is_none() {
                    if let Some(qr) = qr_text(&url) {
                        println!("or scan this in Sill on the iPhone or iPad:\n{qr}");
                    }
                }
                if notify {
                    notifier
                        .show(
                            &format!("{who}Pairing code"),
                            &format!("Type {grouped} in Sill on your device."),
                        )
                        .await;
                }
            }
            HostEvent::PairingWrongCode { tries_left } => {
                println!(
                    "A wrong code was typed ({tries_left} {} left).",
                    if tries_left == 1 { "try" } else { "tries" }
                );
            }
            HostEvent::PairingClosed(reason) => {
                let why = match reason {
                    CloseReason::Used => "Pairing done.",
                    CloseReason::Expired => "The pairing code expired.",
                    CloseReason::Stopped => "Pairing stopped after five wrong codes.",
                    CloseReason::Cancelled => "Pairing cancelled.",
                    CloseReason::Withdrawn => "The device no longer needs the code.",
                    CloseReason::None => continue,
                };
                println!("{why}");
            }
            HostEvent::Paired { name } => {
                println!("Paired {name}.");
                if notify {
                    notifier
                        .show(
                            "Paired",
                            &format!("{name} can now use this computer with Sill."),
                        )
                        .await;
                }
            }
        }
    }
}
