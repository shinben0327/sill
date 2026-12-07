//! The coordinator: one task that owns what all sessions share — the catalog (windows, apps,
//! icons), what streams, the settings — and answers each session's messages
//! (`StreamCoordinator` on the Mac).
//!
//! It runs as an actor: sessions send it [`Event`]s, it replies through their handles. Nothing
//! here blocks; the desktop backends ([`Desktop`]) do their slow work elsewhere and report back.

use std::collections::HashMap;
use std::sync::Arc;

use sill_protocol::blobs;
use sill_protocol::framing::{Kind, Message};
use sill_protocol::messages::{
    self, AppInfo, ClientStats, Hello, HostSettingsChange, HostSettingsState, StreamSource,
    Viewport, WindowInfo, WindowList,
};
use tokio::sync::mpsc;

use crate::host::{Door, Host};
use crate::session::{Event, SessionHandle, SessionId};

/// What the coordinator needs from the desktop. The GNOME backend implements it from M2 on; tests
/// and the first milestone use [`NoDesktop`].
pub trait Desktop: Send {
    /// The windows a device may stream, front to back.
    fn windows(&self) -> Vec<WindowInfo>;
    /// The installed apps for the drawer.
    fn apps(&self) -> Vec<AppInfo>;
    /// An app's icon as PNG.
    fn icon(&self, app_id: &str) -> Option<Vec<u8>>;
    /// Whether the desktop itself can stream (a monitor is there to record).
    fn can_stream_desktop(&self) -> bool;
}

/// A desktop with nothing on it.
#[derive(Debug, Default)]
pub struct NoDesktop;

impl Desktop for NoDesktop {
    fn windows(&self) -> Vec<WindowInfo> {
        Vec::new()
    }
    fn apps(&self) -> Vec<AppInfo> {
        Vec::new()
    }
    fn icon(&self, _app_id: &str) -> Option<Vec<u8>> {
        None
    }
    fn can_stream_desktop(&self) -> bool {
        false
    }
}

/// One session as the coordinator keeps it.
#[derive(Debug)]
struct Client {
    handle: SessionHandle,
    hello: Option<Hello>,
    viewport: Option<Viewport>,
    stats: Option<ClientStats>,
    last_settings: Option<HostSettingsState>,
}

/// The coordinator's state.
pub struct Coordinator {
    host: Arc<Host>,
    desktop: Box<dyn Desktop>,
    clients: HashMap<SessionId, Client>,
    active: StreamSource,
    /// `WindowList.launchID`: one per launch, so a device knows two connections reach one host.
    launch_id: String,
}

/// A random UUID (version 4) as Swift's `UUID().uuidString` writes it: upper-case hex.
pub fn uuid_string() -> String {
    let mut b: [u8; 16] = sill_protocol::pairing::random_bytes();
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let hex: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        hex[0..4].concat(),
        hex[4..6].concat(),
        hex[6..8].concat(),
        hex[8..10].concat(),
        hex[10..16].concat()
    )
}

impl Coordinator {
    /// A coordinator for `host` showing `desktop`.
    pub fn new(host: Arc<Host>, desktop: Box<dyn Desktop>) -> Coordinator {
        Coordinator {
            host,
            desktop,
            clients: HashMap::new(),
            active: StreamSource::None {},
            launch_id: uuid_string(),
        }
    }

    /// Runs until every sender of `events` is gone.
    pub async fn run(mut self, mut events: mpsc::Receiver<Event>) {
        while let Some(event) = events.recv().await {
            match event {
                Event::Joined(handle) => self.joined(handle),
                Event::Received(id, message) => self.received(id, &message),
                Event::Left(id) => self.left(id),
            }
        }
    }

    fn window_list(&self) -> WindowList {
        WindowList {
            mac_name: self.host.name(),
            windows: self.desktop.windows(),
            active: self.active,
            launch_id: Some(self.launch_id.clone()),
            host_version: Some(env!("CARGO_PKG_VERSION").into()),
            protocol: Some(messages::PROTOCOL_CURRENT),
            ..WindowList::default()
        }
    }

    fn settings_state(&self, client: &Client, answering: Option<i64>) -> HostSettingsState {
        let config = self.host.config();
        HostSettingsState {
            settings: config.stream.to_wire(),
            persistent: true,
            virtual_display_available: false,
            virtual_display_note: Some("Not available on Linux yet.".into()),
            software_encoder: false,
            stream: None,
            answering,
            audio_note: None,
            session_paired: Some(self.host.is_paired(&client.handle.info.fingerprint)),
            virtual_desktop_state: None,
        }
    }

    /// The catalog, in the Mac's order: 2, 16, 18, then icons (4) and the app list (5).
    fn joined(&mut self, handle: SessionHandle) {
        let info = &handle.info;
        let who = self.host.paired_device(&info.fingerprint).map_or_else(
            || "an unpaired device".to_owned(),
            |d| d.display_name().to_owned(),
        );
        tracing::info!(
            "session {}: {who} {} ({})",
            info.id,
            info.origin.words(),
            info.peer
        );
        if info.paired {
            self.host.session_started(&info.fingerprint);
        }
        let mut client = Client {
            handle,
            hello: None,
            viewport: None,
            stats: None,
            last_settings: None,
        };
        let h = &client.handle;
        let ok = h.send_json(Kind::WindowList, &self.window_list())
            && {
                let state = self.settings_state(&client, None);
                let sent = client.handle.send_json(Kind::HostSettings, &state);
                client.last_settings = Some(state);
                sent
            }
            && client
                .handle
                .send_json(Kind::MacInfo, &self.host.signed_mac_info(Vec::new()));
        if ok {
            let apps = self.desktop.apps();
            for app in &apps {
                if let Some(png) = self.desktop.icon(&app.bundle_id) {
                    if let Some(payload) = blobs::encode_icon(&app.bundle_id, &png) {
                        client.handle.send(Message::new(Kind::AppIcon, payload));
                    }
                }
            }
            client.handle.send_json(Kind::AppList, &apps);
        }
        self.clients.insert(client.handle.info.id, client);
    }

    fn left(&mut self, id: SessionId) {
        if let Some(client) = self.clients.remove(&id) {
            tracing::info!("session {id}: ended ({})", client.handle.info.peer);
        }
    }

    fn received(&mut self, id: SessionId, message: &Message) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        match message.kind {
            Kind::Hello => {
                if let Some(hello) = messages::decode::<Hello>(&message.payload) {
                    tracing::info!(
                        "session {id}: Sill {} (build {}), protocol {}, {}",
                        hello.app_version.as_deref().unwrap_or("?"),
                        hello.build.as_deref().unwrap_or("?"),
                        hello.protocol.unwrap_or(0),
                        hello
                            .device
                            .as_deref()
                            .map(|d| sill_protocol::text::label(d, 64))
                            .unwrap_or_default()
                    );
                    client.hello = Some(hello);
                }
            }
            Kind::Viewport => {
                if let Some(v) =
                    messages::decode::<Viewport>(&message.payload).and_then(|v| v.held())
                {
                    tracing::debug!(
                        "session {id}: viewport {}×{} @{:?}",
                        v.width,
                        v.height,
                        v.scale
                    );
                    client.viewport = Some(v);
                }
            }
            Kind::ClientStats => {
                if let Some(stats) = messages::decode::<ClientStats>(&message.payload) {
                    tracing::debug!(
                        "session {id}: {} fps, frame age {} ms, rtt {} ms",
                        stats.fps,
                        stats.frame_age_ms,
                        stats.rtt_ms
                    );
                    client.stats = Some(stats);
                }
            }
            Kind::SelectSource => {
                if let Some(source) = messages::decode::<StreamSource>(&message.payload) {
                    self.select(id, source);
                }
            }
            Kind::ChangeSettings => {
                if let Some(change) = messages::decode::<HostSettingsChange>(&message.payload) {
                    self.change_settings(id, &change);
                }
            }
            Kind::PairingWanted => {
                let info = client.handle.info.clone();
                if info.door == Door::Home && !info.paired {
                    let name = client
                        .hello
                        .as_ref()
                        .and_then(|h| h.device.clone())
                        .unwrap_or_default();
                    self.host.pairing_wanted(
                        &info.fingerprint,
                        &name,
                        info.ip(),
                        info.origin,
                        info.from_this_host,
                    );
                }
            }
            kind => tracing::debug!("session {id}: {kind:?} not handled yet"),
        }
    }

    fn select(&mut self, id: SessionId, source: StreamSource) {
        let valid = match source {
            StreamSource::None {} => true,
            StreamSource::Desktop {} => self.desktop.can_stream_desktop(),
            StreamSource::Window { id: wid } => self.desktop.windows().iter().any(|w| w.id == wid),
        };
        if !valid {
            tracing::info!("session {id}: asked for {source:?}, which is not available");
            if let Some(client) = self.clients.get(&id) {
                client
                    .handle
                    .send_json(Kind::WindowList, &self.window_list());
            }
            return;
        }
        self.active = source;
        tracing::info!("session {id}: streams {source:?}");
        self.broadcast_list();
    }

    fn broadcast_list(&mut self) {
        let list = self.window_list();
        let payload = messages::encode(&list);
        self.clients.retain(|_, c| {
            c.handle
                .send(Message::new(Kind::WindowList, payload.clone()))
        });
    }

    fn change_settings(&mut self, id: SessionId, change: &HostSettingsChange) {
        let current = self.host.config().stream.to_wire();
        let wanted = change.applied_to(&current);
        if let Err(e) = self.host.update_config(|c| c.stream.accept(&wanted)) {
            tracing::warn!("could not save the settings: {e:#}");
        }
        // The answer to that device alone, then the new state to every other device it changed.
        if let Some(client) = self.clients.get(&id) {
            let state = self.settings_state(client, change.token);
            client.handle.send_json(Kind::HostSettings, &state);
        }
        self.publish_settings();
    }

    fn publish_settings(&mut self) {
        let ids: Vec<SessionId> = self.clients.keys().copied().collect();
        for id in ids {
            let Some(client) = self.clients.get(&id) else {
                continue;
            };
            let state = self.settings_state(client, None);
            if client.last_settings.as_ref() != Some(&state) {
                client.handle.send_json(Kind::HostSettings, &state);
                if let Some(c) = self.clients.get_mut(&id) {
                    c.last_settings = Some(state);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uuid_shape() {
        let u = super::uuid_string();
        assert_eq!(u.len(), 36);
        assert_eq!(u.as_bytes()[14], b'4');
        assert!(u
            .chars()
            .all(|c| c == '-' || c.is_ascii_digit() || c.is_ascii_uppercase()));
        assert_ne!(u, super::uuid_string());
    }
}
