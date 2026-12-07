//! The coordinator: one task that owns what all sessions share — the catalog (windows, apps,
//! icons), what streams, the settings — and answers each session's messages
//! (`StreamCoordinator` on the Mac).
//!
//! It runs as an actor: sessions send it [`Event`]s, it replies through their handles. Nothing
//! here blocks; starting a stream (D-Bus calls, a GStreamer pipeline) runs in a task that
//! reports back, and the encoder's access units arrive on a channel.
//!
//! One stream serves every device, as on the Mac: a device that picks a source moves everyone to
//! it. Each device's link is paced on its own (`session::Shared::offer_frame`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sill_protocol::blobs;
use sill_protocol::framing::{now_seconds, Kind, Message};
use sill_protocol::messages::{
    self, AppInfo, ClientStats, Hello, HostSettingsChange, HostSettingsState, InputEvent, RunningStream, StreamSource,
    Viewport, WindowInfo, WindowList,
};
use sill_protocol::video::ParameterSets;
use tokio::sync::mpsc;

use crate::capture::CaptureEvent;
use crate::host::{Door, Host};
use crate::input::{self, Geometry, InputHandle};
use crate::screen::{self, Running, Screen, Target};
use crate::session::{Event, FrameFate, SessionHandle, SessionId};

/// What the coordinator needs to know about the desktop's windows and apps. The GNOME backend
/// implements it (M4); tests and hosts without it use [`NoDesktop`].
pub trait Desktop: Send {
    /// The windows a device may stream, front to back.
    fn windows(&self) -> Vec<WindowInfo>;
    /// The installed apps for the drawer.
    fn apps(&self) -> Vec<AppInfo>;
    /// An app's icon as PNG.
    fn icon(&self, app_id: &str) -> Option<Vec<u8>>;
}

/// A desktop with no windows and no apps.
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
}

/// A device may ask for a keyframe (kind 44) at most this often.
const KEYFRAME_REQUEST_SPACING: Duration = Duration::from_secs(1);

/// A keyframe asked for and not seen within this is asked for again.
const KEYFRAME_REASK: Duration = Duration::from_millis(500);

/// One session as the coordinator keeps it.
#[derive(Debug)]
struct Client {
    handle: SessionHandle,
    hello: Option<Hello>,
    viewport: Option<Viewport>,
    stats: Option<ClientStats>,
    last_settings: Option<HostSettingsState>,
    last_keyframe_request: Option<Instant>,
}

/// The stream that runs, or is starting.
enum Stream {
    Idle,
    Starting { generation: u64, source: StreamSource },
    Running(Live),
}

/// A stream that runs.
struct Live {
    generation: u64,
    source: StreamSource,
    running: Box<dyn Running>,
    /// The newest parameter sets, as the kind 0 message a device gets before a keyframe.
    parameter_sets: Option<Message>,
    /// When a keyframe was last asked for and none has come since.
    keyframe_asked: Option<Instant>,
    /// The encoded size, known from the first picture on.
    size: Option<(u32, u32)>,
}

impl Live {
    /// Asks the encoder for a keyframe.
    fn ask_keyframe(&mut self) {
        tracing::debug!("keyframe asked for");
        self.running.request_keyframe();
        self.keyframe_asked = Some(Instant::now());
    }

    /// Asks again if a device still waits and the last request went unanswered for a while (an
    /// encoder may drop a request it gets mid-frame).
    fn ask_keyframe_again_if_unanswered(&mut self) {
        if self.keyframe_asked.is_none_or(|t| t.elapsed() >= KEYFRAME_REASK) {
            self.ask_keyframe();
        }
    }
}

/// Results of work done outside the coordinator's task.
enum Internal {
    Started { generation: u64, result: anyhow::Result<Box<dyn Running>> },
}

/// The coordinator's state.
pub struct Coordinator {
    host: Arc<Host>,
    desktop: Box<dyn Desktop>,
    screen: Arc<dyn Screen>,
    clients: HashMap<SessionId, Client>,
    active: StreamSource,
    stream: Stream,
    generation: u64,
    capture_tx: mpsc::Sender<(u64, CaptureEvent)>,
    capture_rx: Option<mpsc::Receiver<(u64, CaptureEvent)>>,
    internal_tx: mpsc::Sender<Internal>,
    internal_rx: Option<mpsc::Receiver<Internal>>,
    /// `WindowList.launchID`: one per launch, so a device knows two connections reach one host.
    launch_id: String,
    /// The input task: kind 8 goes there, in order.
    input: InputHandle,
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
    /// A coordinator for `host` showing `desktop` and streaming from `screen`.
    pub fn new(host: Arc<Host>, desktop: Box<dyn Desktop>, screen: Arc<dyn Screen>) -> Coordinator {
        let (capture_tx, capture_rx) = mpsc::channel(8);
        let (internal_tx, internal_rx) = mpsc::channel(8);
        let input = input::spawn(host.config().input.command_key);
        Coordinator {
            host,
            desktop,
            screen,
            clients: HashMap::new(),
            active: StreamSource::None {},
            stream: Stream::Idle,
            generation: 0,
            capture_tx,
            capture_rx: Some(capture_rx),
            internal_tx,
            internal_rx: Some(internal_rx),
            launch_id: uuid_string(),
            input,
        }
    }

    /// Runs until every sender of `events` is gone.
    pub async fn run(mut self, mut events: mpsc::Receiver<Event>) {
        let mut capture = self.capture_rx.take().expect("run once");
        let mut internal = self.internal_rx.take().expect("run once");
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(Event::Joined(handle)) => self.joined(handle),
                    Some(Event::Received(id, message)) => self.received(id, &message),
                    Some(Event::Left(id)) => self.left(id),
                    None => break,
                },
                Some((generation, event)) = capture.recv() => self.captured(generation, event),
                Some(work) = internal.recv() => match work {
                    Internal::Started { generation, result } => self.started(generation, result),
                },
            }
        }
        self.stop_stream();
    }

    fn window_list(&self) -> WindowList {
        WindowList {
            mac_name: self.host.name(),
            windows: self.desktop.windows(),
            active: self.active,
            launch_id: Some(self.launch_id.clone()),
            host_version: Some(env!("CARGO_PKG_VERSION").into()),
            protocol: Some(messages::PROTOCOL_CURRENT),
            // A held key repeats (the application repeats it, as Wayland clients do), so a device
            // may send a hardware keyboard's keys as keys (`KeyRepeat.generation`).
            key_repeat: Some(1),
            ..WindowList::default()
        }
    }

    fn settings_state(&self, client: &Client, answering: Option<i64>) -> HostSettingsState {
        let config = self.host.config();
        let software_encoder = matches!(&self.stream, Stream::Running(live) if live.running.software_encoder());
        let stream = match &self.stream {
            Stream::Running(Live { size: Some((width, height)), .. }) => Some(RunningStream {
                width: (*width).into(),
                height: (*height).into(),
                fps: config.stream.max_fps,
                mbps: (config.stream.bitrate + 500_000) / 1_000_000,
                on_virtual_display: false,
            }),
            _ => None,
        };
        HostSettingsState {
            settings: config.stream.to_wire(),
            persistent: true,
            virtual_display_available: false,
            virtual_display_note: Some("Not available on Linux yet.".into()),
            software_encoder,
            stream,
            answering,
            audio_note: None,
            session_paired: Some(self.host.is_paired(&client.handle.info.fingerprint)),
            virtual_desktop_state: None,
        }
    }

    // MARK: Sessions

    /// The catalog, in the Mac's order: 2, 16, 18, then icons (4) and the app list (5).
    fn joined(&mut self, handle: SessionHandle) {
        let info = &handle.info;
        let who = self
            .host
            .paired_device(&info.fingerprint)
            .map_or_else(|| "an unpaired device".to_owned(), |d| d.display_name().to_owned());
        tracing::info!("session {}: {who} {} ({})", info.id, info.origin.words(), info.peer);
        if info.paired {
            self.host.session_started(&info.fingerprint);
        }
        let mut client = Client {
            handle,
            hello: None,
            viewport: None,
            stats: None,
            last_settings: None,
            last_keyframe_request: None,
        };
        let ok = client.handle.send_json(Kind::WindowList, &self.window_list())
            && {
                let state = self.settings_state(&client, None);
                let sent = client.handle.send_json(Kind::HostSettings, &state);
                client.last_settings = Some(state);
                sent
            }
            && client.handle.send_json(Kind::MacInfo, &self.host.signed_mac_info(Vec::new()));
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
        // Joining a running stream: its picture starts at the next keyframe, asked for now.
        if let Stream::Running(live) = &mut self.stream {
            client.handle.shared.streaming.store(true, std::sync::atomic::Ordering::Relaxed);
            live.ask_keyframe();
        }
        self.clients.insert(client.handle.info.id, client);
    }

    fn left(&mut self, id: SessionId) {
        self.input.left(id);
        if let Some(client) = self.clients.remove(&id) {
            tracing::info!("session {id}: ended ({})", client.handle.info.peer);
        }
        if self.clients.is_empty() && !matches!(self.stream, Stream::Idle) {
            tracing::info!("no device left; the stream stops");
            self.stop_stream();
            self.active = StreamSource::None {};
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
                        hello.device.as_deref().map(|d| sill_protocol::text::label(d, 64)).unwrap_or_default()
                    );
                    client.hello = Some(hello);
                }
            }
            Kind::Viewport => {
                if let Some(v) = messages::decode::<Viewport>(&message.payload).and_then(|v| v.held()) {
                    tracing::debug!("session {id}: viewport {}×{} @{:?}", v.width, v.height, v.scale);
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
            Kind::Input => {
                if let Some(event) = messages::decode::<InputEvent>(&message.payload) {
                    self.input.event(id, Arc::clone(&client.handle.shared), event);
                }
            }
            Kind::KeyframeRequest => {
                let now = Instant::now();
                if client.last_keyframe_request.is_none_or(|t| now - t >= KEYFRAME_REQUEST_SPACING) {
                    client.last_keyframe_request = Some(now);
                    client.handle.shared.restart_picture();
                    if let Stream::Running(live) = &mut self.stream {
                        live.ask_keyframe();
                    }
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
                    let name = client.hello.as_ref().and_then(|h| h.device.clone()).unwrap_or_default();
                    self.host.pairing_wanted(&info.fingerprint, &name, info.ip(), info.origin, info.from_this_host);
                }
            }
            kind => tracing::debug!("session {id}: {kind:?} not handled yet"),
        }
    }

    fn broadcast_list(&mut self) {
        let payload = messages::encode(&self.window_list());
        self.clients.retain(|_, c| c.handle.send(Message::new(Kind::WindowList, payload.clone())));
    }

    // MARK: The stream

    /// What `source` streams from.
    ///
    /// The Desktop is the primary monitor for now. The Mac's Desktop has stops (each display, then
    /// the Virtual Desktop, a display the device's size: `DesktopDisplays.swift`,
    /// `docs/virtual-desktop-plan.md`); Mutter makes both (`RecordMonitor` per connector,
    /// `RecordVirtual`, [`Target::Virtual`]), and they come with M5.
    fn target(&self, source: StreamSource) -> Option<Target> {
        match source {
            StreamSource::None {} => None,
            StreamSource::Window { id } => {
                self.desktop.windows().iter().any(|w| w.id == id).then_some(Target::Window(u64::from(id)))
            }
            StreamSource::Desktop {} => Some(Target::Monitor),
        }
    }

    fn select(&mut self, id: SessionId, source: StreamSource) {
        let current = match &self.stream {
            Stream::Idle => None,
            Stream::Starting { source, .. } | Stream::Running(Live { source, .. }) => Some(*source),
        };
        if current == Some(source) {
            // The same source again: this device's picture restarts at a fresh keyframe.
            if let (Some(client), Stream::Running(live)) = (self.clients.get(&id), &mut self.stream) {
                client.handle.shared.restart_picture();
                live.ask_keyframe();
            }
            self.broadcast_list();
            return;
        }
        if source == (StreamSource::None {}) {
            tracing::info!("session {id}: stops the stream");
            self.stop_stream();
            self.active = source;
            self.broadcast_list();
            return;
        }
        let Some(target) = self.target(source) else {
            tracing::info!("session {id}: asked for {source:?}, which is not there");
            if let Some(client) = self.clients.get(&id) {
                client.handle.send_json(Kind::WindowList, &self.window_list());
            }
            return;
        };
        tracing::info!("session {id}: streams {source:?} ({target:?})");
        self.stop_stream();
        self.generation += 1;
        let generation = self.generation;
        self.stream = Stream::Starting { generation, source };
        self.active = source;
        let config = self.host.config();
        let request = screen::Request {
            target,
            bitrate: u32::try_from(config.stream.bitrate).unwrap_or(15_000_000),
            fps: u32::try_from(config.stream.max_fps).unwrap_or(60),
        };
        // Tag every event of this stream with its generation, so a late frame of an old stream
        // is never sent as the new one's.
        let (events_tx, mut events_rx) = mpsc::channel::<CaptureEvent>(8);
        let capture_tx = self.capture_tx.clone();
        tokio::spawn(async move {
            while let Some(event) = events_rx.recv().await {
                if capture_tx.send((generation, event)).await.is_err() {
                    return;
                }
            }
        });
        let starting = self.screen.start(request, events_tx);
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            let result = starting.await;
            let _ = internal.send(Internal::Started { generation, result }).await;
        });
        self.broadcast_list();
    }

    fn started(&mut self, generation: u64, result: anyhow::Result<Box<dyn Running>>) {
        let Stream::Starting { generation: want, source } = self.stream else {
            return;
        };
        if want != generation {
            return; // superseded; dropping `result` stops it
        }
        match result {
            Ok(running) => {
                tracing::info!("streaming {source:?}");
                for client in self.clients.values() {
                    client.handle.shared.restart_picture();
                    client.handle.shared.streaming.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                let mut live =
                    Live { generation, source, running, parameter_sets: None, keyframe_asked: None, size: None };
                live.ask_keyframe();
                self.stream = Stream::Running(live);
            }
            Err(e) => {
                tracing::warn!("could not stream {source:?}: {e:#}");
                self.stream = Stream::Idle;
                self.active = StreamSource::None {};
                self.broadcast_list();
            }
        }
    }

    fn captured(&mut self, generation: u64, event: CaptureEvent) {
        let Stream::Running(live) = &mut self.stream else {
            tracing::trace!("a picture before the stream is running, dropped");
            return;
        };
        if live.generation != generation {
            return;
        }
        match event {
            CaptureEvent::Frame(unit) => {
                if let Some(ps) = unit.parameter_sets.as_ref().and_then(ParameterSets::encode) {
                    if live.parameter_sets.as_ref().is_none_or(|old| old.payload != ps) {
                        live.parameter_sets = Some(Message::new(Kind::ParameterSets, ps));
                    }
                }
                let mut settled = false;
                if unit.is_keyframe {
                    live.keyframe_asked = None;
                    if live.size.is_none() {
                        live.size = live.running.size();
                        settled = live.size.is_some();
                    }
                }
                let size_now = live.size;
                let frame = Message {
                    kind: Kind::Frame,
                    timestamp: now_seconds(),
                    is_keyframe: unit.is_keyframe,
                    payload: unit.frame,
                };
                // A device whose link fell behind, or that waits for a picture to start, needs a
                // keyframe: ask at once for a new need, and again if an old one went unanswered.
                let (mut fresh_need, mut waiting) = (false, false);
                for client in self.clients.values() {
                    match client.handle.shared.offer_frame(live.parameter_sets.as_ref(), frame.clone()) {
                        FrameFate::DroppedWantsKeyframe => fresh_need = true,
                        FrameFate::Withheld => waiting = true,
                        FrameFate::Queued => {}
                    }
                }
                if fresh_need {
                    live.ask_keyframe();
                } else if waiting {
                    live.ask_keyframe_again_if_unanswered();
                }
                if settled {
                    self.publish_settings(); // the devices' Settings show what runs
                    if let (Stream::Running(live), Some((width, height))) = (&self.stream, size_now) {
                        let target = live
                            .running
                            .input()
                            .map(|sink| (sink, Geometry { width, height, scale: live.running.scale() }));
                        self.input.target(target);
                    }
                }
            }
            CaptureEvent::Ended(why) => {
                tracing::warn!("the stream ended: {why}");
                self.stop_stream();
                self.active = StreamSource::None {};
                self.broadcast_list();
            }
        }
    }

    fn stop_stream(&mut self) {
        let was_running = matches!(self.stream, Stream::Running(_));
        self.stream = Stream::Idle; // dropping a Running stops its pipeline and session
        if was_running {
            self.input.target(None);
        }
        for client in self.clients.values() {
            client.handle.shared.streaming.store(false, std::sync::atomic::Ordering::Relaxed);
            client.handle.shared.restart_picture();
        }
        if was_running {
            self.publish_settings();
        }
    }

    // MARK: Settings

    fn change_settings(&mut self, id: SessionId, change: &HostSettingsChange) {
        let current = self.host.config().stream.to_wire();
        let wanted = change.applied_to(&current);
        match self.host.update_config(|c| c.stream.accept(&wanted)) {
            Ok(config) => {
                if let Stream::Running(live) = &self.stream {
                    live.running.set_bitrate(u32::try_from(config.stream.bitrate).unwrap_or(15_000_000));
                }
            }
            Err(e) => tracing::warn!("could not save the settings: {e:#}"),
        }
        // The answer to that device alone, then the new state to every device it changed.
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
        assert!(u.chars().all(|c| c == '-' || c.is_ascii_digit() || c.is_ascii_uppercase()));
        assert_ne!(u, super::uuid_string());
    }
}
