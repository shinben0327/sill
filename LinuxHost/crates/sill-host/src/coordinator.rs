//! The coordinator: one task that owns what all sessions share — the catalog (windows, apps,
//! icons; [`crate::desktop`]), what streams, the settings — and answers each session's messages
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
    self, ClientStats, Hello, HostSettingsChange, HostSettingsState, InputEvent, LaunchApp, RunningStream,
    StreamSource, Viewport, WindowAction as WireWindowAction, WindowCommand, WindowList,
};
use sill_protocol::video::ParameterSets;
use tokio::sync::mpsc;

use crate::apps::Apps;
use crate::capture::CaptureEvent;
use crate::desktop::{Catalog, Desktop, DesktopWindow, WindowAction};
use crate::fit::{self, Fits, Restore};
use crate::host::{Door, Host};
use crate::input::{self, Geometry, InputHandle};
use crate::screen::{self, Running, Screen, Target};
use crate::session::{Event, FrameFate, SessionHandle, SessionId};
use crate::thumbnails::{self, Schedule};

/// A device may ask for a keyframe (kind 44) at most this often.
const KEYFRAME_REQUEST_SPACING: Duration = Duration::from_secs(1);

/// How long after a launch (kind 7) the app's first new window is streamed to the device that
/// asked: an app that opens no window by then is left alone.
const LAUNCH_PICKS_FOR: Duration = Duration::from_secs(30);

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

/// A window's stream starts again at its new size once the size has been still this long, so a
/// drag-resize makes one restart and not one per step.
const RESIZE_SETTLE: Duration = Duration::from_millis(300);

/// Waits until `when`, or forever without one.
async fn sleep_until(when: Option<tokio::time::Instant>) {
    match when {
        Some(when) => tokio::time::sleep_until(when).await,
        None => std::future::pending().await,
    }
}

/// Results of work done outside the coordinator's task.
enum Internal {
    Started { generation: u64, result: anyhow::Result<Box<dyn Running>> },
    Apps(Apps),
    Thumbnail { id: u32, jpeg: Vec<u8> },
    ThumbnailsDone,
}

/// A device that joins looks again for installed apps when the last look is older than this.
const APPS_LOOK_AGAIN: Duration = Duration::from_secs(60);

/// An app a device launched, whose first new window that device gets (the Mac's `pendingLaunch`).
struct PendingLaunch {
    app_id: String,
    asker: SessionId,
    since: Instant,
}

/// The coordinator's state.
pub struct Coordinator {
    host: Arc<Host>,
    desktop: Arc<dyn Desktop>,
    /// The windows as devices see them, from the desktop's updates.
    catalog: Catalog,
    pending_launch: Option<PendingLaunch>,
    /// The installed apps and their icons, from the desktop's last look.
    apps: Apps,
    /// When the last look started (`None`: never), and whether one is under way.
    apps_looked: Option<Instant>,
    apps_looking: bool,
    /// The last viewport a device sent: the size a streamed window is fitted to.
    viewport: Option<Viewport>,
    /// The windows this host resized, to put back.
    fits: Fits,
    /// Which thumbnails are due, and whether a pass is under way.
    thumbnails: Schedule,
    thumbnails_busy: bool,
    /// The streamed window's size when its stream started.
    window_size: Option<(i32, i32)>,
    /// When to restart a resized window's stream (once its size has been still for a moment).
    resize_due: Option<tokio::time::Instant>,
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
    pub fn new(host: Arc<Host>, desktop: Arc<dyn Desktop>, screen: Arc<dyn Screen>) -> Coordinator {
        let (capture_tx, capture_rx) = mpsc::channel(8);
        let (internal_tx, internal_rx) = mpsc::channel(8);
        let input = input::spawn(host.config().input.command_key);
        Coordinator {
            host,
            desktop,
            catalog: Catalog::default(),
            pending_launch: None,
            apps: Apps::default(),
            apps_looked: None,
            apps_looking: false,
            viewport: None,
            fits: Fits::default(),
            thumbnails: Schedule::default(),
            thumbnails_busy: false,
            window_size: None,
            resize_due: None,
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
        let (windows_tx, mut windows) = mpsc::channel(8);
        let watch = self.desktop.watch(windows_tx);
        tokio::spawn(async move {
            if let Err(e) = watch.await {
                tracing::warn!("the window list stopped: {e:#}");
            }
        });
        self.look_for_apps();
        let mut thumbnail_pass = tokio::time::interval(thumbnails::PASS);
        thumbnail_pass.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(Event::Joined(handle)) => self.joined(handle),
                    Some(Event::Received(id, message)) => self.received(id, &message),
                    Some(Event::Left(id)) => self.left(id),
                    Some(Event::Shutdown) => {
                        self.shut_down().await;
                        return;
                    }
                    None => break,
                },
                Some((generation, event)) = capture.recv() => self.captured(generation, event),
                Some(list) = windows.recv() => self.windows_changed(list),
                () = sleep_until(self.resize_due) => self.restart_resized(),
                _ = thumbnail_pass.tick() => self.take_thumbnails(),
                Some(work) = internal.recv() => match work {
                    Internal::Started { generation, result } => self.started(generation, result),
                    Internal::Apps(apps) => self.apps_found(apps),
                    Internal::Thumbnail { id, jpeg } => self.thumbnail_taken(id, &jpeg),
                    Internal::ThumbnailsDone => self.thumbnails_busy = false,
                },
            }
        }
        self.stop_stream();
    }

    fn window_list(&self) -> WindowList {
        WindowList {
            mac_name: self.host.name(),
            windows: self.catalog.infos(),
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
            for (id, png) in &self.apps.icons {
                if let Some(payload) = blobs::encode_icon(id, png) {
                    client.handle.send(Message::new(Kind::AppIcon, payload));
                }
            }
            client.handle.send_json(Kind::AppList, &self.apps.list);
        }
        // Every thumbnail again, for the new device, at the next pass.
        self.thumbnails.forget_all();
        if self.apps_looked.is_none_or(|t| t.elapsed() >= APPS_LOOK_AGAIN) {
            self.look_for_apps(); // an app installed since shows up a moment later
        }
        // Joining a running stream: its picture starts at the next keyframe, asked for now.
        if let Stream::Running(live) = &mut self.stream {
            client.handle.shared.streaming.store(true, std::sync::atomic::Ordering::Relaxed);
            live.ask_keyframe();
        }
        self.clients.insert(client.handle.info.id, client);
        self.take_thumbnails(); // the new device's bar fills now, not at the next pass
    }

    fn left(&mut self, id: SessionId) {
        self.input.left(id);
        if let Some(client) = self.clients.remove(&id) {
            tracing::info!("session {id}: ended ({})", client.handle.info.peer);
        }
        if self.clients.is_empty() && !matches!(self.stream, Stream::Idle) {
            tracing::info!("no device left; the stream stops");
            self.stop_stream();
            self.nothing_streams();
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
                    client.viewport = Some(v.clone());
                    self.viewport = Some(v);
                    if let StreamSource::Window { id } = self.active {
                        self.fit_window(id);
                    }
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
            Kind::WindowCommand => {
                if let Some(command) = messages::decode::<WindowCommand>(&message.payload) {
                    self.window_command(id, command);
                }
            }
            Kind::LaunchApp => {
                if let Some(launch) = messages::decode::<LaunchApp>(&message.payload) {
                    self.launch(id, launch.bundle_id);
                }
            }
            kind => tracing::debug!("session {id}: {kind:?} not handled yet"),
        }
    }

    // MARK: Apps

    /// Starts a look for installed apps, unless one is under way.
    fn look_for_apps(&mut self) {
        if self.apps_looking {
            return;
        }
        self.apps_looking = true;
        self.apps_looked = Some(Instant::now());
        let look = self.desktop.apps();
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            let apps = match look.await {
                Ok(apps) => apps,
                Err(e) => {
                    tracing::warn!("could not list the installed apps: {e:#}");
                    Apps::default()
                }
            };
            let _ = internal.send(Internal::Apps(apps)).await;
        });
    }

    /// A look's result: new icons and a changed list go to every device.
    fn apps_found(&mut self, apps: Apps) {
        self.apps_looking = false;
        if apps == self.apps {
            return;
        }
        tracing::info!("{} installed apps, {} with icons", apps.list.len(), apps.icons.len());
        let mut messages: Vec<Message> = apps
            .icons
            .iter()
            .filter(|(id, png)| self.apps.icons.get(*id) != Some(*png))
            .filter_map(|(id, png)| blobs::encode_icon(id, png))
            .map(|payload| Message::new(Kind::AppIcon, payload))
            .collect();
        if apps.list != self.apps.list {
            messages.push(Message::new(Kind::AppList, messages::encode(&apps.list)));
        }
        self.apps = apps;
        self.clients.retain(|_, c| messages.iter().all(|m| c.handle.send(m.clone())));
    }

    // MARK: Sizing windows

    /// Nothing streams any more: the sized windows go back.
    fn nothing_streams(&mut self) {
        self.active = StreamSource::None {};
        self.put_windows_back(None);
    }

    /// Sizes window `id` to the last viewport (`fit`), if a device asked for a size.
    fn fit_window(&mut self, id: u32) {
        let (Some(size), Some(window)) = (self.viewport.as_ref().and_then(fit::target), self.catalog.get(id)) else {
            return;
        };
        let Some(frame) = self.fits.fit(window.key, window.frame(), window.fullscreen, size) else { return };
        tracing::info!("window {id}: sized to the device, {}×{}", frame.width, frame.height);
        self.act(window.key, WindowAction::Place(frame));
    }

    /// Puts back every window this host sized but `keep` (`fit::Fits::restore`).
    fn put_windows_back(&mut self, keep: Option<u64>) {
        for (key, action) in self.restorations(keep) {
            self.act(key, action);
        }
    }

    /// What puts back every sized window but `keep`, logged.
    fn restorations(&mut self, keep: Option<u64>) -> Vec<(u64, WindowAction)> {
        let catalog = &self.catalog;
        let now = |key| catalog.iter().find(|(_, w)| w.key == key).map(|(_, w)| w.frame().rect);
        let restores = self.fits.restore(keep, now);
        restores
            .into_iter()
            .map(|(key, restore)| {
                let id = self.catalog.id_of(key).unwrap_or_default();
                tracing::info!("window {id}: put back ({restore:?})");
                let action = match restore {
                    Restore::Place(frame) => WindowAction::Place(frame),
                    Restore::Maximize => WindowAction::Maximize(true),
                };
                (key, action)
            })
            .collect()
    }

    /// The host quits: the stream stops and the sized windows go back before it returns (at most
    /// a second each, so a hung shell cannot hold the exit).
    async fn shut_down(&mut self) {
        self.stop_stream();
        self.active = StreamSource::None {};
        for (key, action) in self.restorations(None) {
            let work = self.desktop.act(key, action);
            if !matches!(tokio::time::timeout(Duration::from_secs(1), work).await, Ok(Ok(_))) {
                tracing::warn!("could not put window {key} back");
            }
        }
    }

    /// Acts on a window in a task of its own, logging a failure.
    fn act(&self, key: u64, action: WindowAction) {
        let work = self.desktop.act(key, action);
        tokio::spawn(async move {
            if let Err(e) = work.await {
                tracing::warn!("window {key}: {action:?} failed: {e:#}");
            }
        });
    }

    // MARK: Thumbnails

    /// A pass: the due windows' thumbnails, one after another, in a task of their own.
    fn take_thumbnails(&mut self) {
        if self.clients.is_empty() || self.thumbnails_busy {
            return;
        }
        let active = match self.active {
            StreamSource::Window { id } => Some(id),
            _ => None,
        };
        let due: Vec<(u32, u64, (u32, u32))> = self
            .thumbnails
            .due(self.catalog.iter(), active, Instant::now())
            .into_iter()
            .filter_map(|id| self.catalog.get(id).map(|w| (id, w.key, thumbnails::fit(w.width, w.height))))
            .collect();
        if due.is_empty() {
            return;
        }
        self.thumbnails_busy = true;
        let desktop = Arc::clone(&self.desktop);
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            for (id, key, (width, height)) in due {
                match desktop.thumbnail(key, width, height).await {
                    Ok(Some(jpeg)) => {
                        if internal.send(Internal::Thumbnail { id, jpeg }).await.is_err() {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => tracing::debug!("no thumbnail for window {id}: {e:#}"),
                }
            }
            let _ = internal.send(Internal::ThumbnailsDone).await;
        });
    }

    /// A thumbnail, to every device, if its window is still there.
    fn thumbnail_taken(&mut self, id: u32, jpeg: &[u8]) {
        if self.catalog.get(id).is_none() {
            return;
        }
        let message = Message::new(Kind::Thumbnail, blobs::encode_thumbnail(id, jpeg));
        self.clients.retain(|_, c| c.handle.send(message.clone()));
    }

    // MARK: Windows

    /// A new window list from the desktop.
    fn windows_changed(&mut self, list: Vec<DesktopWindow>) {
        let before: Vec<u32> = self.catalog.iter().map(|(id, _)| id).collect();
        if !self.catalog.update(list) {
            return;
        }
        // Sized windows: the size each took, or one someone gave it since.
        for (_, w) in self.catalog.iter() {
            if self.fits.holds(w.key) {
                self.fits.observe(w.key, w.frame().rect);
            }
        }
        if let StreamSource::Window { id } = self.active {
            match self.catalog.get(id) {
                // The streamed window closed: the stream stops, as on the Mac.
                None => {
                    tracing::info!("window {id} closed; the stream stops");
                    self.stop_stream();
                    self.nothing_streams();
                }
                // Resized: Mutter's window stream keeps the size it started with (the window drawn
                // in a corner of it), so a new stream starts once the size settles.
                Some(w) if self.window_size.is_some_and(|size| size != (w.width, w.height)) => {
                    self.resize_due = Some(tokio::time::Instant::now() + RESIZE_SETTLE);
                }
                Some(_) => self.resize_due = None,
            }
        }
        // A launched app's first new window goes to the device that launched it.
        if let Some(pending) = self.pending_launch.take() {
            let new = self.catalog.iter().find(|(id, w)| w.app_id == pending.app_id && !before.contains(id));
            match new {
                Some((id, _)) if self.clients.contains_key(&pending.asker) => {
                    tracing::info!("session {}: {} opened window {id}", pending.asker, pending.app_id);
                    self.select(pending.asker, StreamSource::Window { id });
                    return; // select sends the list
                }
                // Its device left, or the app opened none in time: nothing to pick.
                Some(_) => {}
                None if pending.since.elapsed() >= LAUNCH_PICKS_FOR => {}
                None => self.pending_launch = Some(pending),
            }
        }
        self.broadcast_list();
    }

    /// Kind 15: a window's close, minimize or full-screen button, from the bar's menu.
    fn window_command(&mut self, id: SessionId, command: WindowCommand) {
        let Some(window) = self.catalog.get(command.id) else {
            tracing::info!("session {id}: {:?} for window {}, which is not there", command.action, command.id);
            return;
        };
        let action = match command.action {
            WireWindowAction::Close => WindowAction::Close,
            WireWindowAction::Minimize => WindowAction::Minimize,
            WireWindowAction::FullScreen => WindowAction::Fullscreen(!window.fullscreen),
        };
        let work = self.desktop.act(window.key, action);
        let window_id = command.id;
        tokio::spawn(async move {
            match work.await {
                Ok(true) => tracing::info!("session {id}: window {window_id}: {action:?}"),
                Ok(false) => tracing::info!("session {id}: window {window_id}: {action:?}, but it is gone"),
                Err(e) => tracing::warn!("session {id}: window {window_id}: {action:?} failed: {e:#}"),
            }
        });
        // The result shows in the next window list, which the desktop sends when it happens.
    }

    /// Kind 7: open an app; its first new window streams to this device.
    fn launch(&mut self, id: SessionId, app_id: String) {
        let work = self.desktop.launch(&app_id);
        self.pending_launch = Some(PendingLaunch { app_id: app_id.clone(), asker: id, since: Instant::now() });
        tokio::spawn(async move {
            match work.await {
                Ok(true) => tracing::info!("session {id}: launched {app_id}"),
                Ok(false) => tracing::info!("session {id}: no app {app_id} to launch"),
                Err(e) => tracing::warn!("session {id}: launching {app_id} failed: {e:#}"),
            }
        });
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
            StreamSource::Window { id } => self.catalog.get(id).map(|w| Target::Window {
                key: w.key,
                crop: Some(screen::window_crop(w.frame_offset, (w.width, w.height), w.scale)),
                scale: w.scale,
            }),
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
            self.nothing_streams();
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
        self.start(source, target);
        self.broadcast_list();
    }

    /// Starts streaming `source` from `target`, in place of what streams.
    fn start(&mut self, source: StreamSource, target: Target) {
        // Windows this host sized go back, but the one that streams next.
        let keep = match target {
            Target::Window { key, .. } => Some(key),
            _ => None,
        };
        self.put_windows_back(keep);
        if let StreamSource::Window { id } = source {
            self.fit_window(id);
        }
        // A streamed window comes forward, so the device's clicks land on it and not on a window
        // that covers it (the Mac's regular mode does the same).
        if let Target::Window { key, .. } = target {
            self.act(key, WindowAction::Activate);
        }
        self.stop_stream();
        self.generation += 1;
        let generation = self.generation;
        self.stream = Stream::Starting { generation, source };
        self.active = source;
        self.window_size = match source {
            StreamSource::Window { id } => self.catalog.get(id).map(|w| (w.width, w.height)),
            _ => None,
        };
        self.resize_due = None;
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
    }

    /// The streamed window's size settled at a new one: a stream of the new size starts.
    fn restart_resized(&mut self) {
        self.resize_due = None;
        let source = self.active;
        if let Some(target) = self.target(source) {
            tracing::info!("the streamed window was resized; its stream starts again at the new size");
            self.start(source, target);
        }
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
                self.nothing_streams();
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
                // The size is read at keyframes: the first settles it, and a later one may bring a
                // new size (a streamed window resized; the encoder starts over with a keyframe).
                let mut resized = None; // Some(first time?)
                if unit.is_keyframe {
                    live.keyframe_asked = None;
                    let size = live.running.size();
                    if size.is_some() && size != live.size {
                        resized = Some(live.size.is_none());
                        live.size = size;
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
                if let (Some(first), Stream::Running(live), Some((width, height))) = (resized, &self.stream, size_now) {
                    let geometry =
                        Geometry { width, height, scale: live.running.scale(), origin: live.running.origin() };
                    if first {
                        self.input.target(live.running.input().map(|sink| (sink, geometry)));
                    } else {
                        tracing::info!("the stream is now {width}×{height}");
                        self.input.resize(geometry);
                    }
                    self.publish_settings(); // the devices' Settings show what runs
                }
            }
            CaptureEvent::Ended(why) => {
                tracing::warn!("the stream ended: {why}");
                self.stop_stream();
                self.nothing_streams();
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
