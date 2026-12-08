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
//!
//! A locked screen ([`crate::lock`]) shows nothing of itself: at the lock the window list loses
//! its windows and says why, a streamed window gives way to the Desktop (the lock screen, or off
//! console a black placeholder) and is remembered, the clipboard, thumbnails, icons, the app
//! list, the pointer and gestures stop, and only a paired device types (at the lock screen). At
//! the unlock what was withheld is sent, and the remembered window streams again.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sill_protocol::blobs;
use sill_protocol::framing::{now_seconds, Kind, Message};
use sill_protocol::messages::{
    self, ClientStats, Hello, HostSettingsChange, HostSettingsState, InputEvent, LaunchApp, RunningStream,
    StreamSource, TrackpadGesture, Viewport, WindowAction as WireWindowAction, WindowCommand, WindowList,
};
use sill_protocol::video::ParameterSets;
use tokio::sync::{mpsc, oneshot};

use crate::apps::Apps;
use crate::clipboard::{self, Hub, HubEvent};
use crate::desktop::{Catalog, Desktop, DesktopWindow, WindowAction};
use crate::fit::{self, Fits, Restore};
use crate::gesture;
use crate::host::{Door, Host};
use crate::input::{self, Geometry, InputHandle};
use crate::lock::{self, Gate, Picture, Reading, Refusal, Request};
use crate::origin::Origin;
use crate::pointer::{self, Area, Feed, PointerEvent};
use crate::quality::{self, Wanted};
use crate::screen::{self, Running, Screen, Target};
use crate::session::{Event, FrameFate, SessionHandle, SessionId};
use crate::thumbnails::{self, Schedule};
use crate::video::CaptureEvent;

/// A device may ask for a keyframe (kind 44) at most this often.
const KEYFRAME_REQUEST_SPACING: Duration = Duration::from_secs(1);
/// How long after the sound failed to start, or ended by itself, it is tried again.
const SOUND_RETRY: Duration = Duration::from_secs(10);
/// Unwritten sound messages a session may hold before new ones are dropped (the Mac's
/// `audioCapHome` and `audioCapRemote`: 1 s, and 16 s for a slow remote link).
const AUDIO_CAP_HOME: usize = 100;
/// How long a device has to play some of the sound before the other cookie form is tried.
const SOUND_HEARD_WITHIN: Duration = Duration::from_secs(8);
const AUDIO_CAP_REMOTE: usize = 1500;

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
    /// Its gestures of the last second ([`gesture::admits`]).
    gestures: Vec<Instant>,
    /// The sound epoch whose format it has (kind 43).
    audio_epoch: Option<u32>,
    /// Its stats reports while the sound ran, for the log's line about what it hears.
    sound_reports: u32,
    /// It has the installed apps and their icons (a device that joins while the screen is
    /// locked gets them at the unlock).
    catalog_sent: bool,
}

/// The stream that runs, or is starting.
enum Stream {
    Idle,
    Starting { generation: u64, source: StreamSource, wanted: Wanted, pointer_apart: bool, picture: Picture },
    Running(Live),
}

/// A stream that runs.
struct Live {
    generation: u64,
    source: StreamSource,
    running: Box<dyn Running>,
    /// What it was asked to run at (before the screen held it to what it can do).
    wanted: Wanted,
    /// The newest parameter sets, as the kind 0 message a device gets before a keyframe.
    parameter_sets: Option<Message>,
    /// When a keyframe was last asked for and none has come since.
    keyframe_asked: Option<Instant>,
    /// The encoded size, known from the first picture on.
    size: Option<(u32, u32)>,
    /// What it shows, as the lock weighs it.
    picture: Picture,
    /// The pointer is left out of the picture (devices draw it).
    pointer_apart: bool,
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

/// A stream Mutter ended this long before the screen read locked was ended by the lock screen.
const ENDED_BY_LOCK: Duration = Duration::from_secs(5);

/// A window's stream starts again at its new size once the size has been still this long, so a
/// drag-resize makes one restart and not one per step.
const RESIZE_SETTLE: Duration = Duration::from_millis(300);
/// A second launch of the same app from the same device within this is the same launch.
const LAUNCH_REPEAT: Duration = Duration::from_secs(3);
/// How long a new window is left alone before it is streamed, raised, sized or photographed.
/// GNOME Shell crashed (signal 11 in `meta_multi_texture_get_n_planes`, 2026-12-07) when a window
/// an app had just opened was screencast and resized at once, before it had drawn a frame.
const NEW_WINDOW_SETTLE: Duration = Duration::from_millis(1500);

/// How long after the Virtual Desktop stops its monitor still counts as this host's if a look
/// still lists it: Mutter removes it a moment after the stream ends.
const VIRTUAL_GONE_WITHIN: Duration = Duration::from_secs(5);

/// The virtual monitors there were before this host's Virtual Desktop started, and when it
/// stopped (`None` while it streams).
#[derive(Debug, Clone)]
struct VirtualWatch {
    before: Vec<String>,
    stopped: Option<Instant>,
}

/// Waits until `when`, or forever without one.
async fn sleep_until(when: Option<tokio::time::Instant>) {
    match when {
        Some(when) => tokio::time::sleep_until(when).await,
        None => std::future::pending().await,
    }
}

/// Results of work done outside the coordinator's task.
enum Internal {
    Started {
        generation: u64,
        result: anyhow::Result<Box<dyn Running>>,
    },
    Apps(Apps),
    /// The monitors, from a look ([`Coordinator::look_for_displays`]).
    Displays(Vec<crate::displays::Display>),
    Thumbnail {
        id: u32,
        jpeg: Vec<u8>,
    },
    ThumbnailsDone,
    /// The desktop's pointer, from the watch of that generation.
    Pointer {
        generation: u64,
        event: PointerEvent,
    },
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
    /// When each window first appeared ([`NEW_WINDOW_SETTLE`]); the first list's are old.
    appeared: HashMap<u32, Instant>,
    windows_seen: bool,
    /// A pick of a window too new to stream yet: the device, the source, when it is due.
    pick_due: Option<(SessionId, StreamSource, tokio::time::Instant)>,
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
    /// The devices that share the clipboard (kind 32).
    clipboard: Hub,
    clipboard_rx: Option<mpsc::Receiver<HubEvent>>,
    /// The pointer for devices that draw it ([`crate::pointer`]), its picture as kind 14 carries
    /// it, and the watch of the desktop's pointer while a stream leaves it out of the picture
    /// (dropping `stop` ends it).
    pointer: Feed,
    pointer_shape: Option<Vec<u8>>,
    pointer_watch: Option<PointerWatch>,
    /// The clock the pointer's times are read on.
    epoch: Instant,
    /// The lock's reading, shared with every task, and the reading this coordinator last acted on.
    gate: Arc<Gate>,
    lock: Reading,
    /// The window that streamed when the screen locked (or that a launch would have picked
    /// meanwhile): it streams again after the unlock, if it is still there.
    comes_back: Option<u32>,
    /// The window whose stream Mutter last ended, and when: GNOME's lock screen ends every capture
    /// a moment before the witnesses say locked, and that window comes back after the unlock.
    ended: Option<(u32, Instant)>,
    /// The sound while it runs ([`crate::sound`]), its epoch and that epoch's format message.
    sound: Option<Box<dyn Send>>,
    /// Where the sound comes from (the platform's; none by default).
    sound_source: Arc<dyn crate::sound::SoundSource>,
    sound_epoch: u32,
    sound_format: Option<(u32, Message)>,
    sound_tx: mpsc::Sender<crate::sound::SoundOut>,
    sound_rx: Option<mpsc::Receiver<crate::sound::SoundOut>>,
    /// When the sound last failed to start or ended by itself: it is tried again after
    /// [`SOUND_RETRY`].
    sound_failed: Option<Instant>,
    /// When the running sound started, the cookie its format carries, and whether a device has
    /// played any of it this run (then the cookie is kept).
    sound_started: Option<Instant>,
    sound_cookie: crate::sound::Cookie,
    sound_heard: Option<crate::sound::Cookie>,
    /// The Desktop's stops ([`crate::displays`]), from the last look at the monitors.
    stops: Vec<crate::displays::Stop>,
    /// The monitors at the last look.
    monitors: Vec<crate::displays::Display>,
    /// The virtual monitors there were when this host's Virtual Desktop started, kept while it
    /// streams and until its monitor is seen gone after ([`VirtualWatch`]), and those it made
    /// ([`crate::displays::own_virtual`]), never stops.
    virtual_before: Option<VirtualWatch>,
    own_virtual: Vec<String>,
    /// The stop a device stepped to (kind 47), by its key, while a device is connected.
    desktop_choice: Option<String>,
    /// While the screen is locked, the installed apps and icons the devices last got, when a
    /// look found others meanwhile: the difference goes at the unlock.
    apps_withheld: Option<Apps>,
    /// When each kind of refusal was last logged (one line a minute each).
    refused: HashMap<Refusal, Instant>,
}

/// A watch of the desktop's pointer.
struct PointerWatch {
    generation: u64,
    _stop: oneshot::Sender<()>,
    /// When to sample next.
    due: tokio::time::Instant,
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

/// A device's hello (kind 23), logged.
fn read_hello(id: SessionId, payload: &[u8]) -> Option<Hello> {
    let hello = messages::decode::<Hello>(payload)?;
    tracing::info!(
        "session {id}: Sill {} (build {}), protocol {}, {}",
        hello.app_version.as_deref().unwrap_or("?"),
        hello.build.as_deref().unwrap_or("?"),
        hello.protocol.unwrap_or(0),
        hello.device.as_deref().map(|d| sill_protocol::text::label(d, 64)).unwrap_or_default()
    );
    Some(hello)
}

/// What a device's message asks, as the lock weighs it; `None` for a pick that does not decode.
fn lock_request(message: &Message) -> Option<Request> {
    Some(match message.kind {
        Kind::Input => Request::Input,
        Kind::Gesture => Request::Gesture,
        Kind::WindowCommand => Request::WindowCommand,
        Kind::LaunchApp => Request::Launch,
        Kind::SelectSource => Request::Pick(messages::decode::<StreamSource>(&message.payload)?),
        Kind::Clipboard => match clipboard::from_device(&message.payload) {
            clipboard::FromDevice::Set(_) => Request::ClipboardText,
            _ => Request::Other,
        },
        _ => Request::Other,
    })
}

/// A device's stats (kind 12): kept, and while the sound runs, every 10th report (about 10 s)
/// says in the log what the device does with it, the only sign a host has that it is heard.
fn note_stats(id: SessionId, client: &mut Client, payload: &[u8], sound_running: bool) {
    let Some(stats) = messages::decode::<ClientStats>(payload) else { return };
    tracing::debug!("session {id}: {} fps, frame age {} ms, rtt {} ms", stats.fps, stats.frame_age_ms, stats.rtt_ms);
    if sound_running && plays_sound(client) {
        client.sound_reports += 1;
        if client.sound_reports % 10 == 1 {
            match stats.audio_behind_ms {
                Some(ms) => tracing::info!(
                    "session {id}: the sound plays {ms} ms behind the picture ({} packets late)",
                    stats.audio_late.unwrap_or(0)
                ),
                None => {
                    tracing::info!(
                        "session {id}: the device has played none of the sound yet (muted, or nothing reached it)"
                    );
                }
            }
        }
    }
    client.stats = Some(stats);
}

/// Whether a device plays the sound this host makes (its hello lists AAC-ELD).
fn plays_sound(client: &Client) -> bool {
    let offered = client.hello.as_ref().and_then(|h| h.audio.as_deref());
    sill_protocol::audio::choose_codec(offered, &[sill_protocol::audio::AAC_ELD]).is_some()
}

/// The Virtual Desktop's size in pixels, as the Mac sizes its own (VirtualDesktopSize.swift): the
/// device's panel in points, each side rounded; grown by one factor until the shorter side is 800
/// (most windows do not fit a shorter screen), shrunk until the longer is at most 4096; even
/// sides. Mutter shows a virtual monitor at scale 1, so a point is a pixel here (the Mac's is
/// two). 1920×1080 before a device says.
fn virtual_size(viewport: Option<&Viewport>) -> (u32, u32) {
    const FALLBACK: (u32, u32) = (1920, 1080);
    let Some(v) = viewport else { return FALLBACK };
    let (w, h) = (v.width.round(), v.height.round());
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return FALLBACK;
    }
    let grow = (800.0 / w.min(h)).max(1.0);
    let shrink = (4096.0 / (w.max(h) * grow)).min(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
    let side = |x: f64| ((x * grow * shrink).round().clamp(800.0, 4096.0) as u32) & !1;
    (side(w), side(h))
}

/// Every icon (kind 4), then the installed apps (kind 5).
fn all_apps(apps: &Apps) -> Vec<Message> {
    changed_apps(&Apps::default(), apps)
}

/// The icons that are new or changed from `old` to `new`, then the list if it changed.
fn changed_apps(old: &Apps, new: &Apps) -> Vec<Message> {
    let mut out: Vec<Message> = new
        .icons
        .iter()
        .filter(|(id, png)| old.icons.get(*id) != Some(*png))
        .filter_map(|(id, png)| blobs::encode_icon(id, png))
        .map(|payload| Message::new(Kind::AppIcon, payload))
        .collect();
    if new.list != old.list || old == &Apps::default() {
        out.push(Message::new(Kind::AppList, messages::encode(&new.list)));
    }
    out
}

impl Coordinator {
    /// A coordinator for `host` showing `desktop` and streaming from `screen`.
    pub fn new(host: Arc<Host>, desktop: Arc<dyn Desktop>, screen: Arc<dyn Screen>) -> Coordinator {
        let (capture_tx, capture_rx) = mpsc::channel(8);
        let (internal_tx, internal_rx) = mpsc::channel(8);
        let (sound_tx, sound_rx) = mpsc::channel(64);
        let input = input::spawn(host.config().input.command_key);
        let (clipboard, clipboard_rx) = Hub::new(Arc::new(clipboard::NoBoard), false);
        let gate = host.gate();
        let lock = gate.reading();
        Coordinator {
            host,
            desktop,
            catalog: Catalog::default(),
            pending_launch: None,
            appeared: HashMap::new(),
            windows_seen: false,
            pick_due: None,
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
            clipboard,
            clipboard_rx: Some(clipboard_rx),
            pointer: Feed::default(),
            pointer_shape: None,
            pointer_watch: None,
            epoch: Instant::now(),
            gate,
            lock,
            comes_back: None,
            ended: None,
            sound: None,
            sound_source: Arc::new(crate::sound::NoSound),
            sound_epoch: 0,
            sound_format: None,
            sound_tx,
            sound_rx: Some(sound_rx),
            sound_failed: None,
            sound_started: None,
            sound_cookie: crate::sound::Cookie::default(),
            sound_heard: None,
            stops: Vec::new(),
            monitors: Vec::new(),
            virtual_before: None,
            own_virtual: Vec::new(),
            desktop_choice: None,
            apps_withheld: None,
            refused: HashMap::new(),
        }
    }

    /// Shares `board` with devices that ask, unless the settings say not to (`share_clipboard`).
    #[must_use]
    pub fn with_clipboard(mut self, board: Arc<dyn clipboard::Board>) -> Coordinator {
        let (mut hub, rx) = Hub::new(board, self.host.config().share_clipboard);
        hub.set_locked(!lock::allowed(self.lock).clipboard);
        self.clipboard = hub;
        self.clipboard_rx = Some(rx);
        self
    }

    /// The coordinator with the platform's sound ([`crate::sound::SoundSource`]).
    #[must_use]
    pub fn with_sound(mut self, source: Arc<dyn crate::sound::SoundSource>) -> Coordinator {
        self.sound_source = source;
        self
    }

    /// Runs until every sender of `events` is gone.
    pub async fn run(mut self, mut events: mpsc::Receiver<Event>) {
        let mut capture = self.capture_rx.take().expect("run once");
        let mut internal = self.internal_rx.take().expect("run once");
        let mut clipboard = self.clipboard_rx.take().expect("run once");
        let mut sound = self.sound_rx.take().expect("run once");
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
                    Some(Event::Received(id, message, arrived)) => self.received(id, &message, arrived),
                    Some(Event::Left(id)) => self.left(id),
                    Some(Event::MacInfoChanged) => self.send_mac_info(),
                    Some(Event::SettingsChanged) => {
                        self.look_for_displays(); // the Virtual Desktop's switch
                        self.requalify();
                        self.publish_settings();
                    }
                    Some(Event::LockChanged) => self.lock_changed(),
                    Some(Event::CutOff { reason, internet_only }) => self.cut_off(reason, internet_only),
                    Some(Event::Shutdown) => {
                        self.shut_down().await;
                        return;
                    }
                    None => break,
                },
                Some((generation, event)) = capture.recv() => self.captured(generation, event),
                Some(list) = windows.recv() => self.windows_changed(list),
                () = sleep_until(self.resize_due) => self.restart_resized(),
                () = sleep_until(self.pick_due.map(|p| p.2)) => {
                    if let Some((id, source, _)) = self.pick_due.take() {
                        if self.clients.contains_key(&id) {
                            self.select(id, source);
                        }
                    }
                }
                () = sleep_until(self.pointer_watch.as_ref().map(|w| w.due)) => self.sample_pointer(),
                Some(event) = clipboard.recv() => {
                    let out = self.clipboard.event(event);
                    self.send_clipboard(out);
                }
                _ = thumbnail_pass.tick() => self.take_thumbnails(),
                Some(out) = sound.recv() => self.sound_out(out),
                Some(work) = internal.recv() => match work {
                    Internal::Started { generation, result } => self.started(generation, result),
                    Internal::Apps(apps) => self.apps_found(apps),
                    Internal::Displays(displays) => self.displays_found(&displays),
                    Internal::Thumbnail { id, jpeg } => self.thumbnail_taken(id, &jpeg),
                    Internal::ThumbnailsDone => self.thumbnails_busy = false,
                    Internal::Pointer { generation, event } => self.pointer_event(generation, event),
                },
            }
            self.follow_sound();
        }
        self.stop_stream();
    }

    /// The window list as devices are shown it at the lock's reading ([`lock::list`]).
    fn window_list(&self) -> WindowList {
        let mut list = WindowList {
            mac_name: self.host.name(),
            windows: self.catalog.infos(),
            active: self.active,
            launch_id: Some(self.launch_id.clone()),
            host_version: Some(env!("CARGO_PKG_VERSION").into()),
            protocol: Some(messages::PROTOCOL_CURRENT),
            // A held key repeats (the application repeats it, as Wayland clients do), so a device
            // may send a hardware keyboard's keys as keys (`KeyRepeat.generation`).
            key_repeat: Some(1),
            clipboard: self.clipboard.advertised(),
            gestures: self.desktop.takes_gestures().then_some(messages::GESTURE_GENERATION),
            ..WindowList::default()
        };
        if let Some((count, at, names, virtual_at)) =
            crate::displays::fields(&self.stops, self.desktop_choice.as_deref(), self.lock.locked())
        {
            list.desktop_displays = Some(count);
            list.desktop_display = Some(at);
            list.desktop_display_names = Some(names);
            list.desktop_virtual = virtual_at;
        }
        lock::list(list, self.lock)
    }

    fn settings_state(&self, client: &Client, answering: Option<i64>) -> HostSettingsState {
        let config = self.host.config();
        let software_encoder = matches!(&self.stream, Stream::Running(live) if live.running.software_encoder());
        let stream = match &self.stream {
            Stream::Running(live @ Live { size: Some((width, height)), .. }) => {
                let ran = live.running.running();
                Some(RunningStream {
                    width: (*width).into(),
                    height: (*height).into(),
                    fps: ran.fps.into(),
                    mbps: (i64::from(quality::bitrate_at(ran.bitrate, ran.fps)) + 500_000) / 1_000_000,
                    on_virtual_display: false,
                })
            }
            _ => None,
        };
        let virtual_unavailable = self.screen.virtual_desktop_unavailable();
        let mut settings = config.stream.to_wire();
        settings.virtual_desktop = Some(config.virtual_desktop && virtual_unavailable.is_none());
        let shown = matches!(self.active, StreamSource::Desktop {})
            && crate::displays::shown(&self.stops, self.desktop_choice.as_deref())
                == self.stops.iter().position(|s| *s == crate::displays::Stop::Virtual).unwrap_or(usize::MAX);
        HostSettingsState {
            settings,
            persistent: true,
            virtual_display_available: false,
            virtual_display_note: Some("Not available on Linux yet.".into()),
            software_encoder,
            stream,
            answering,
            audio_note: self.sound_source.unavailable(),
            session_paired: Some(self.host.is_paired(&client.handle.info.fingerprint)),
            virtual_desktop_state: Some(messages::VirtualDesktopState {
                available: virtual_unavailable.is_none(),
                note: virtual_unavailable,
                shown,
                size: None,
                hz: None,
            }),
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
            gestures: Vec::new(),
            audio_epoch: None,
            sound_reports: 0,
            catalog_sent: false,
        };
        let ok = client.handle.send_json(Kind::WindowList, &self.window_list())
            && {
                let state = self.settings_state(&client, None);
                let sent = client.handle.send_json(Kind::HostSettings, &state);
                client.last_settings = Some(state);
                sent
            }
            && client.handle.send_json(Kind::MacInfo, &self.host.signed_mac_info());
        // Locked, the icons and the apps wait for the unlock.
        if ok && lock::allowed(self.lock).apps {
            for message in all_apps(&self.apps) {
                client.handle.send(message);
            }
            client.catalog_sent = true;
            if let (Some(shape), Some(_)) = (&self.pointer_shape, &self.pointer_watch) {
                client.handle.send(Message::new(Kind::CursorShape, shape.clone()));
            }
        }
        // Every thumbnail again, for the new device, at the next pass.
        self.thumbnails.forget_all();
        if self.apps_looked.is_none_or(|t| t.elapsed() >= APPS_LOOK_AGAIN) {
            self.look_for_apps(); // an app installed since shows up a moment later
        }
        self.look_for_displays(); // a monitor plugged in since is a stop
                                  // Joining a running stream: its picture starts at the next keyframe, asked for now.
        if let Stream::Running(live) = &mut self.stream {
            client.handle.shared.streaming.store(true, std::sync::atomic::Ordering::Relaxed);
            live.ask_keyframe();
        }
        self.clients.insert(client.handle.info.id, client);
        self.gate.set_devices(self.clients.len());
        self.take_thumbnails(); // the new device's bar fills now, not at the next pass
        self.enforce_lock(false); // locked: the placeholder (or the lock screen) streams for it
    }

    /// Kind 18 to every device, issued now (`RemoteAccess.broadcastIfChanged`).
    fn send_mac_info(&self) {
        let info = self.host.signed_mac_info();
        for client in self.clients.values() {
            client.handle.send_json(Kind::MacInfo, &info);
        }
    }

    /// Ends the remote sessions (only those from the internet with `internet_only`) with goodbye
    /// `reason`; home sessions are never touched.
    fn cut_off(&self, reason: &'static str, internet_only: bool) {
        let why = if internet_only { "Internet access off" } else { "Remote access off" };
        for client in self.clients.values() {
            let info = &client.handle.info;
            if info.door != Door::Remote || (internet_only && info.origin != Origin::Internet) {
                continue;
            }
            let name = self
                .host
                .paired_device(&info.fingerprint)
                .map_or_else(|| "a device".to_owned(), |d| d.display_name().to_owned());
            tracing::info!("{why}: disconnecting {name} at {}.", info.peer);
            client.handle.goodbye(messages::Goodbye {
                reason: reason.into(),
                message: None,
                minimum_version: None,
                reconnect: None,
            });
        }
    }

    fn left(&mut self, id: SessionId) {
        self.input.left(id);
        self.clipboard.left(id);
        self.pointer.left(id);
        if let Some(client) = self.clients.remove(&id) {
            tracing::info!("session {id}: ended ({})", client.handle.info.peer);
        }
        self.report_activity();
        self.gate.set_devices(self.clients.len());
        if self.clients.is_empty() {
            self.comes_back = None; // nothing comes back for the next device
            self.desktop_choice = None; // and the next session begins on the primary monitor
        }
        if self.clients.is_empty() && !matches!(self.stream, Stream::Idle) {
            tracing::info!("no device left; the stream stops");
            self.stop_stream();
            self.nothing_streams();
        } else {
            self.requalify(); // the fastest device may have left
        }
    }

    /// Whether the lock lets session `id` do `request`, judged at the reading the message
    /// `arrived` at and the reading now ([`lock::decide_at`]); a refusal is logged once a minute
    /// for each kind.
    fn admits(&mut self, id: SessionId, request: Request, arrived: Reading) -> bool {
        let now = self.lock.restrictive(self.gate.reading());
        if !arrived.restrictive(now).locked() {
            return true; // unlocked: everything is taken (and no trust list is read per event)
        }
        let Some(client) = self.clients.get(&id) else { return false };
        let paired = self.host.is_paired(&client.handle.info.fingerprint);
        let Err(why) = lock::decide_at(request, arrived, now, paired) else {
            return true;
        };
        let now = Instant::now();
        if self.refused.get(&why).is_none_or(|t| now.duration_since(*t) >= Duration::from_secs(60)) {
            self.refused.insert(why, now);
            tracing::info!("Locked: dropped {} from session {id} (one line a minute).", why.words());
        }
        false
    }

    fn received(&mut self, id: SessionId, message: &Message, arrived: Reading) {
        let Some(request) = lock_request(message) else { return };
        if !self.admits(id, request, arrived) {
            if let (Request::Pick(_), Some(client)) = (request, self.clients.get(&id)) {
                // The device learns what streams (its list has no windows to pick anyway).
                client.handle.send_json(Kind::WindowList, &self.window_list());
            }
            return;
        }
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        match message.kind {
            Kind::Hello => {
                if let Some(hello) = read_hello(id, &message.payload) {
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
                    self.requalify(); // a device's new frame rate
                }
            }
            Kind::ClientStats => {
                note_stats(id, client, &message.payload, self.sound.is_some());
                self.check_heard();
            }
            Kind::Input => {
                let event = messages::decode::<InputEvent>(&message.payload);
                // Every kind 8 counts toward the pointer's `seen`, decoded or not.
                let now = self.epoch.elapsed().as_secs_f64();
                self.pointer.input(id, event.as_ref().is_some_and(pointer::moves_pointer), now);
                if let Some(event) = event {
                    self.input.event(id, Arc::clone(&client.handle.shared), event);
                }
            }
            Kind::NextDisplay if !arrived.locked() => self.next_display(id),
            Kind::Gesture => {
                if let Some(g) = messages::decode::<TrackpadGesture>(&message.payload) {
                    if gesture::admits(&mut client.gestures, Instant::now()) {
                        self.gesture(id, &g);
                    } else {
                        tracing::debug!("session {id}: a gesture past {} a second, dropped", gesture::PER_SECOND);
                    }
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
                if let Request::Pick(source) = request {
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
            Kind::Clipboard => {
                let out = self.clipboard.received(id, &message.payload, Instant::now());
                self.send_clipboard(out);
            }
            kind => tracing::debug!("session {id}: {kind:?} not handled yet"),
        }
    }

    /// Kind 28: the desktop does what the gesture asks, in a task; the result is logged.
    fn gesture(&self, id: SessionId, g: &TrackpadGesture) {
        let what = gesture::spoken(&g.gesture, g.fingers);
        if !self.desktop.takes_gestures() {
            tracing::info!("session {id}: gesture {what}, which this desktop does not take");
            return;
        }
        let work = self.desktop.gesture(&g.gesture);
        tokio::spawn(async move {
            match work.await {
                Ok(did) => tracing::info!("session {id}: gesture {what} → {did}"),
                Err(e) => tracing::warn!("session {id}: gesture {what} failed: {e:#}"),
            }
        });
    }

    // MARK: The pointer

    /// Starts watching the desktop's pointer for the stream of `generation`, in place of any watch.
    fn watch_pointer(&mut self, generation: u64) {
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let (events_tx, mut events_rx) = mpsc::channel::<PointerEvent>(16);
        let work = self.desktop.pointer(events_tx);
        tokio::spawn(async move {
            if let Err(e) = work.await {
                tracing::warn!("the pointer's watch stopped: {e:#}");
            }
        });
        // Forwards its events, tagged, until the watch is dropped (`stop`), which closes the
        // desktop's channel and so ends its watch.
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_rx => return,
                    event = events_rx.recv() => match event {
                        Some(event) => {
                            if internal.send(Internal::Pointer { generation, event }).await.is_err() {
                                return;
                            }
                        }
                        None => return,
                    },
                }
            }
        });
        self.pointer.restart();
        self.pointer_watch =
            Some(PointerWatch { generation, _stop: stop_tx, due: tokio::time::Instant::now() + pointer::TICK });
    }

    fn pointer_event(&mut self, generation: u64, event: PointerEvent) {
        if self.pointer_watch.as_ref().is_none_or(|w| w.generation != generation) {
            return;
        }
        match event {
            PointerEvent::Moved(x, y) => self.pointer.moved((x, y)),
            PointerEvent::Shape(sprite) => {
                let blob = sprite.blob();
                if self.pointer_shape.as_ref() == Some(&blob) {
                    return;
                }
                let message = Message::new(Kind::CursorShape, blob.clone());
                self.pointer_shape = Some(blob);
                self.clients.retain(|_, c| c.handle.send(message.clone()));
            }
        }
    }

    /// Where the streamed picture is on the desktop, and whether it shows: a monitor's place, or
    /// the streamed window's frame as it is now (cropped from its buffer, at its scale).
    fn pointer_area(&self) -> Option<(Area, bool)> {
        let Stream::Running(live) = &self.stream else { return None };
        if let Some(area) = live.running.area() {
            return Some((area, true));
        }
        let StreamSource::Window { id } = live.source else { return None };
        let w = self.catalog.get(id)?;
        let (width, height) = live.running.input_size()?;
        let scale = live.running.scale();
        let origin = live.running.origin();
        let area = Area {
            x: f64::from(w.x - w.frame_offset.0) + f64::from(origin.0) / scale,
            y: f64::from(w.y - w.frame_offset.1) + f64::from(origin.1) / scale,
            width: f64::from(width) / scale,
            height: f64::from(height) / scale,
        };
        Some((area, w.on_screen))
    }

    /// A sample of the pointer: each device that should hear of a change gets a kind 26.
    fn sample_pointer(&mut self) {
        let Some(watch) = &self.pointer_watch else { return };
        let generation = watch.generation;
        let Some((area, on_screen)) = self.pointer_area() else {
            if let Some(w) = self.pointer_watch.as_mut() {
                w.due = tokio::time::Instant::now() + pointer::TICK;
            }
            return;
        };
        let fps = match &self.stream {
            Stream::Running(live) if live.generation == generation => live.running.running().fps.max(1),
            _ => 60,
        };
        let devices: Vec<SessionId> = self.clients.keys().copied().collect();
        let now = self.epoch.elapsed().as_secs_f64();
        let frame = Duration::from_secs(1) / fps;
        let sample = self.pointer.sample(area, on_screen, &devices, frame, now);
        for (id, report) in sample.reports {
            if let Some(client) = self.clients.get(&id) {
                client.handle.send_json(Kind::MacPointer, &report);
            }
        }
        if let Some(w) = self.pointer_watch.as_mut() {
            w.due = tokio::time::Instant::now() + sample.next;
        }
    }

    /// Sends kind 32s the clipboard hub decided on.
    fn send_clipboard(&self, out: clipboard::Outgoing) {
        for (id, payload) in out {
            if let Some(client) = self.clients.get(&id) {
                client.handle.send(Message::new(Kind::Clipboard, payload));
            }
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

    /// A look's result: new icons and a changed list go to every device (while the screen is
    /// locked, at the unlock).
    fn apps_found(&mut self, apps: Apps) {
        self.apps_looking = false;
        if apps == self.apps {
            return;
        }
        tracing::info!("{} installed apps, {} with icons", apps.list.len(), apps.icons.len());
        let old = std::mem::replace(&mut self.apps, apps);
        if !lock::allowed(self.lock).apps {
            self.apps_withheld.get_or_insert(old);
            return;
        }
        let messages = changed_apps(&old, &self.apps);
        self.clients.retain(|_, c| messages.iter().all(|m| c.handle.send(m.clone())));
    }

    /// At the unlock: the installed apps and icons to each device that joined while locked, and
    /// what changed meanwhile to the others.
    fn send_withheld_apps(&mut self) {
        let changed = self.apps_withheld.take().map(|old| changed_apps(&old, &self.apps)).unwrap_or_default();
        let all = all_apps(&self.apps);
        for client in self.clients.values_mut() {
            let messages = if client.catalog_sent { &changed } else { &all };
            for m in messages {
                client.handle.send(m.clone());
            }
            client.catalog_sent = true;
        }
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
        if self.clients.is_empty() || self.thumbnails_busy || !lock::allowed(self.lock).windows {
            return;
        }
        let active = match self.active {
            StreamSource::Window { id } => Some(id),
            _ => None,
        };
        let now = Instant::now();
        let (appeared, settle) = (&self.appeared, NEW_WINDOW_SETTLE);
        let settled = |id: &u32| appeared.get(id).is_none_or(|t| *t + settle <= now);
        let due: Vec<(u32, u64, (u32, u32))> = self
            .thumbnails
            .due(self.catalog.iter().filter(|(id, _)| settled(id)), active, Instant::now())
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
        // Taken before a lock: dropped, and taken again after the unlock.
        if self.catalog.get(id).is_none() || !lock::allowed(self.lock.restrictive(self.gate.reading())).windows {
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
        let now = Instant::now();
        let old = now.checked_sub(NEW_WINDOW_SETTLE).unwrap_or(now);
        let first = !self.windows_seen;
        let ids: Vec<u32> = self.catalog.iter().map(|(id, _)| id).collect();
        self.appeared.retain(|id, _| ids.contains(id));
        for id in ids {
            self.appeared.entry(id).or_insert(if first { old } else { now });
        }
        self.windows_seen = true;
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
        // The same app again from the same device while its first launch is still opening (a
        // second tap): once is enough; two launches at once opened two windows.
        if self
            .pending_launch
            .as_ref()
            .is_some_and(|p| p.app_id == app_id && p.asker == id && p.since.elapsed() < LAUNCH_REPEAT)
        {
            tracing::info!("session {id}: {app_id} is still opening; launched once");
            return;
        }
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
        self.report_activity();
    }

    /// Tells the host what it is doing, for the status menu: who is connected, what streams.
    fn report_activity(&self) {
        let mut clients: Vec<&Client> = self.clients.values().collect();
        clients.sort_by_key(|c| c.handle.info.id);
        let devices = clients
            .iter()
            .map(|c| {
                let info = &c.handle.info;
                let name = self.host.paired_device(&info.fingerprint).map_or_else(
                    || c.hello.as_ref().and_then(|h| h.device.clone()).unwrap_or_else(|| "A device".to_owned()),
                    |d| d.display_name().to_owned(),
                );
                crate::host::Connected { name, origin: info.origin.words().to_owned() }
            })
            .collect();
        let streaming = match (&self.stream, self.active) {
            (Stream::Idle, _) | (_, StreamSource::None {}) => None,
            _ if self.picture() == Some(Picture::Placeholder) => Some("the locked screen's placeholder".to_owned()),
            (_, StreamSource::Desktop {}) => Some("the Desktop".to_owned()),
            (_, StreamSource::Window { id }) => {
                Some(self.catalog.get(id).map_or_else(|| "a window".to_owned(), |w| w.title.clone()))
            }
        };
        self.host.set_activity(crate::host::Activity { devices, streaming });
    }

    // MARK: The stream

    /// What `source` streams from.
    ///
    /// The Desktop is the primary monitor for now. The Mac's Desktop has stops (each display, then
    /// the Virtual Desktop, a display the device's size: `DesktopDisplays.swift`,
    /// `docs/virtual-desktop-plan.md`); Mutter makes both (`RecordMonitor` per connector,
    /// `RecordVirtual`, [`Target::Virtual`]), and they come with M5.
    ///
    /// Locked ([`lock::allowed`]), no window streams, and the Desktop is the placeholder (or the
    /// lock screen, where it can be captured).
    fn target(&self, source: StreamSource) -> Option<Target> {
        let allowed = lock::allowed(self.lock);
        match source {
            StreamSource::None {} => None,
            StreamSource::Window { .. } if !allowed.windows => None,
            StreamSource::Desktop {} if !allowed.display => {
                Some(Target::Placeholder(self.lock.placeholder_words(&self.host.name()).unwrap_or_default()))
            }
            StreamSource::Window { id } => self.catalog.get(id).map(|w| Target::Window {
                key: w.key,
                frame: Some(crate::video::Frame { offset: w.frame_offset, size: (w.width, w.height) }),
                scale: w.scale,
            }),
            StreamSource::Desktop {} => Some(self.desktop_target()),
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
        if let StreamSource::Window { id: window } = source {
            if let Some(due) = self.unsettled(window) {
                tracing::info!("session {id}: window {window} is new; it streams once it has settled");
                self.pick_due = Some((id, source, tokio::time::Instant::from_std(due)));
                return;
            }
        }
        self.pick_due = None; // a later pick replaces one that waits
        let Some(target) = self.target(source) else {
            tracing::info!("session {id}: asked for {source:?}, which is not there");
            if let Some(client) = self.clients.get(&id) {
                client.handle.send_json(Kind::WindowList, &self.window_list());
            }
            return;
        };
        tracing::info!("session {id}: streams {source:?} ({target:?})");
        self.start(source, target, true);
        self.broadcast_list();
    }

    /// When window `id` will have settled, if it is too new to touch now ([`NEW_WINDOW_SETTLE`]).
    fn unsettled(&self, id: u32) -> Option<Instant> {
        let due = *self.appeared.get(&id)? + NEW_WINDOW_SETTLE;
        (due > Instant::now()).then_some(due)
    }

    /// Streams `source` again, as a restart: nothing comes forward on the desktop.
    fn restart(&mut self, source: StreamSource) {
        if let Some(target) = self.target(source) {
            tracing::info!("streams {source:?} ({target:?})");
            self.start(source, target, false);
        }
        self.broadcast_list();
    }

    /// Starts streaming `source` from `target`, in place of what streams; a window comes
    /// forward with `raise` (a pick, not a restart).
    fn start(&mut self, source: StreamSource, target: Target, raise: bool) {
        // The Virtual Desktop's monitor is this host's own, never a stop: the virtual monitors
        // there are before it starts are not.
        // After it stops, a look can still list its monitor, which Mutter removes a moment later
        // (2026-12-07: "Meta-0" showed as a stop for a second, and a device stepped to it).
        if matches!(target, Target::Virtual { .. }) {
            if let Some(watch) = &mut self.virtual_before {
                watch.stopped = None;
            } else {
                let before = self.monitors.iter().filter(|d| crate::displays::is_virtual(d));
                let before = before.map(|d| d.connector.clone()).collect();
                self.virtual_before = Some(VirtualWatch { before, stopped: None });
            }
        } else {
            self.virtual_stopped();
        }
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
        if let (Target::Window { key, .. }, true) = (&target, raise) {
            self.act(*key, WindowAction::Activate);
        }
        self.stop_stream();
        self.generation += 1;
        let generation = self.generation;
        let wanted = self.wanted();
        // Devices draw the pointer where the desktop reports it and the picture has a place on
        // the desktop (a monitor, a window); otherwise it is drawn into the frames.
        // Locked, the pointer is the lock screen's own, in its picture, and nothing of it is read.
        let pointer_apart = self.desktop.reports_pointer()
            && lock::allowed(self.lock).pointer
            && matches!(target, Target::Monitor(_) | Target::Window { .. });
        let picture = match target {
            Target::Placeholder(_) => Picture::Placeholder,
            Target::Window { .. } => Picture::Window,
            Target::Monitor(_) | Target::Virtual { .. } => Picture::Display,
        };
        self.stream = Stream::Starting { generation, source, wanted, pointer_apart, picture };
        self.active = source;
        self.window_size = match source {
            StreamSource::Window { id } => self.catalog.get(id).map(|w| (w.width, w.height)),
            _ => None,
        };
        self.resize_due = None;
        let request = screen::Request { target, wanted, pointer_apart };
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
            self.start(source, target, false);
        }
    }

    fn started(&mut self, generation: u64, result: anyhow::Result<Box<dyn Running>>) {
        let Stream::Starting { generation: want, source, wanted, pointer_apart, picture } = self.stream else {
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
                let ran = running.running();
                tracing::info!(
                    "{} fps, {} Mbps, sharpness {}{}",
                    ran.fps,
                    quality::bitrate_at(ran.bitrate, ran.fps) / 1_000_000,
                    ran.capture_scale,
                    if ran.prioritize_speed { ", speed first" } else { "" }
                );
                let mut live = Live {
                    generation,
                    source,
                    running,
                    wanted,
                    parameter_sets: None,
                    keyframe_asked: None,
                    size: None,
                    picture,
                    pointer_apart,
                };
                live.ask_keyframe();
                self.stream = Stream::Running(live);
                if pointer_apart {
                    self.watch_pointer(generation);
                }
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
                // The last word before a frame leaves: a picture the lock does not allow (encoded
                // after the gate locked, before this coordinator switched the stream) goes nowhere.
                if lock::withheld(Kind::Frame, Some(live.picture), self.lock.restrictive(self.gate.reading())) {
                    tracing::debug!("lock: withheld a frame of {:?}", live.picture);
                    return;
                }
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
                    // Positions land in the source's pixels, which are not the encoded ones when
                    // the picture is scaled down (Standard).
                    let (width, height) = live.running.input_size().unwrap_or((width, height));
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
                // Perhaps the lock screen, which ends every capture: the witnesses are read now.
                if let StreamSource::Window { id } = self.active {
                    self.ended = Some((id, Instant::now()));
                }
                self.gate.look_now();
                self.stop_stream();
                self.nothing_streams();
                self.broadcast_list();
            }
        }
    }

    fn stop_stream(&mut self) {
        let was_running = matches!(self.stream, Stream::Running(_));
        self.stream = Stream::Idle; // dropping a Running stops its pipeline and session
        self.pointer_watch = None; // and dropping the watch ends it
        self.virtual_stopped();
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

    // MARK: The sound

    /// Whether the sound should run: this build has it, Send Audio is on, something streams, the
    /// screen is unlocked, and a connected device plays AAC-ELD.
    fn sound_wanted(&self) -> bool {
        self.sound_source.unavailable().is_none()
            && matches!(self.stream, Stream::Running(_))
            && !self.lock.locked()
            && self.clients.values().any(plays_sound)
            && self.host.config().stream.send_audio
    }

    /// Starts or stops the sound to match [`Self::sound_wanted`] (after every event).
    fn follow_sound(&mut self) {
        match (self.sound_wanted(), self.sound.is_some()) {
            (true, false) if self.sound_failed.is_none_or(|t| t.elapsed() >= SOUND_RETRY) => {
                self.sound_epoch = (self.sound_epoch + 1) & 0xFFFF;
                match self.sound_source.start(self.sound_epoch, self.sound_cookie, self.sound_tx.clone()) {
                    Ok(sound) => {
                        self.sound_started = Some(Instant::now());
                        tracing::info!("sound: the desktop's, AAC-ELD 48 kHz stereo, epoch {}", self.sound_epoch);
                        self.sound = Some(sound);
                        self.sound_failed = None;
                    }
                    Err(e) => {
                        tracing::warn!("sound: {e:#}");
                        self.sound_failed = Some(Instant::now());
                    }
                }
            }
            (false, true) => {
                tracing::info!("sound: stopped");
                self.sound = None;
            }
            _ => {}
        }
    }

    /// A device's stats came: if a device has played some of the sound, its cookie is right; if
    /// none has after [`SOUND_HEARD_WITHIN`] of sending, the sound starts again with the other
    /// cookie form ([`crate::sound::Cookie`]), once a run. A device muted plays none either, and
    /// then the change costs only a new epoch.
    fn check_heard(&mut self) {
        if self.sound.is_none() || self.sound_heard.is_some() {
            return;
        }
        if self.clients.values().any(|c| c.stats.as_ref().is_some_and(|s| s.audio_behind_ms.is_some())) {
            tracing::info!("sound: a device plays it (cookie: {:?})", self.sound_cookie);
            self.sound_heard = Some(self.sound_cookie);
            return;
        }
        let due = self.sound_started.is_some_and(|t| t.elapsed() >= SOUND_HEARD_WITHIN);
        if due && self.sound_cookie == crate::sound::Cookie::Descriptor {
            tracing::info!("sound: no device has played any of it; trying the bare AudioSpecificConfig as the cookie");
            self.sound_cookie = crate::sound::Cookie::Bare;
            self.sound = None; // follow_sound starts it again, a new epoch with the new cookie
        }
    }

    /// What the sound made: the epoch's format, kept for devices that join it; a packet, to every
    /// device that plays sound, the format first to one that has not had it.
    fn sound_out(&mut self, out: crate::sound::SoundOut) {
        use crate::sound::SoundOut;
        match out {
            SoundOut::Format { epoch, message } => self.sound_format = Some((epoch, message)),
            SoundOut::Packet { epoch, message } => {
                if self.sound.is_none() || epoch != self.sound_epoch {
                    return;
                }
                let Some((format_epoch, format)) = &self.sound_format else { return };
                for client in self.clients.values_mut().filter(|c| plays_sound(c)) {
                    if client.audio_epoch != Some(epoch) {
                        if *format_epoch != epoch {
                            continue;
                        }
                        client.handle.shared.offer_audio(format.clone(), usize::MAX);
                        client.audio_epoch = Some(epoch);
                    }
                    let cap = match client.handle.info.origin {
                        crate::origin::Origin::Vpn | crate::origin::Origin::Internet => AUDIO_CAP_REMOTE,
                        _ => AUDIO_CAP_HOME,
                    };
                    client.handle.shared.offer_audio(message.clone(), cap);
                }
            }
            SoundOut::Ended(why) => {
                tracing::warn!("sound: ended: {why}");
                self.sound = None;
                self.sound_failed = Some(Instant::now());
            }
        }
    }

    // MARK: The Desktop's stops

    /// Looks at the monitors again (at the start, when a device joins, at a step, when the
    /// settings change); the stops follow when the look comes back.
    fn look_for_displays(&self) {
        let internal = self.internal_tx.clone();
        let look = self.screen.displays();
        tokio::spawn(async move {
            let _ = internal.send(Internal::Displays(look.await)).await;
        });
    }

    /// The Virtual Desktop stopped streaming, if it did: its monitor is watched until it is gone.
    fn virtual_stopped(&mut self) {
        if let Some(watch) = self.virtual_before.as_mut() {
            watch.stopped.get_or_insert_with(Instant::now);
        }
    }

    fn displays_found(&mut self, displays: &[crate::displays::Display]) {
        let before = self.virtual_before.as_ref().map(|w| w.before.as_slice());
        self.own_virtual = crate::displays::own_virtual(displays, before, &self.own_virtual);
        // Stopped, and its monitor gone (or long enough ago that a new one is another app's).
        if let Some(stopped) = self.virtual_before.as_ref().and_then(|w| w.stopped) {
            if self.own_virtual.is_empty() || stopped.elapsed() >= VIRTUAL_GONE_WITHIN {
                self.virtual_before = None;
                self.own_virtual.clear();
            }
        }
        self.monitors = displays.to_vec();
        let virtual_desktop = self.host.config().virtual_desktop && self.screen.virtual_desktop_unavailable().is_none();
        let stops = crate::displays::stops(displays, virtual_desktop, &self.own_virtual);
        if stops != self.stops {
            tracing::info!(
                "the Desktop's stops: {}",
                stops.iter().map(crate::displays::Stop::key).collect::<Vec<_>>().join(", ")
            );
            self.stops = stops;
            self.broadcast_list();
        }
    }

    /// What the Desktop streams: the stop shown, a monitor or the Virtual Desktop at the device's
    /// size; the primary monitor before the first look.
    fn desktop_target(&self) -> Target {
        let at = crate::displays::shown(&self.stops, self.desktop_choice.as_deref());
        match self.stops.get(at) {
            Some(crate::displays::Stop::Monitor { connector, .. }) => Target::Monitor(connector.clone()),
            Some(crate::displays::Stop::Virtual) => {
                let (width, height) = virtual_size(self.viewport.as_ref());
                Target::Virtual { width, height }
            }
            None => Target::Monitor(String::new()),
        }
    }

    /// Kind 47: the Desktop moves to its next stop, while it streams and the screen is unlocked.
    fn next_display(&mut self, id: SessionId) {
        if self.active != (StreamSource::Desktop {}) || self.lock.locked() {
            return;
        }
        let Some(key) = crate::displays::next(&self.stops, self.desktop_choice.as_deref()) else { return };
        tracing::info!("session {id}: the Desktop moves to {key}");
        self.desktop_choice = Some(key);
        self.restart(StreamSource::Desktop {});
        self.broadcast_list();
        self.look_for_displays();
    }

    // MARK: The lock

    /// What streams, or is starting, as the lock weighs it.
    fn picture(&self) -> Option<Picture> {
        match &self.stream {
            Stream::Idle => None,
            Stream::Starting { picture, .. } | Stream::Running(Live { picture, .. }) => Some(*picture),
        }
    }

    /// The lock's reading changed ([`crate::console`]): acted on as it is now, so two changes
    /// that came before this ran make one; and also when nothing changed but what streams does
    /// not fit it ([`lock::reconciles`]).
    fn lock_changed(&mut self) {
        let now = self.gate.reading();
        let was = std::mem::replace(&mut self.lock, now);
        if now == was && !lock::reconciles(now, self.picture()) {
            return;
        }
        let allowed = lock::allowed(now);
        self.clipboard.set_locked(!allowed.clipboard);
        if now.locked() {
            // A launch asked for before the lock picks nothing now; what a device holds down goes
            // up unless it may still type (a paired device at the lock screen).
            self.pending_launch = None;
            for (id, client) in &self.clients {
                if !lock::takes_input(now, self.host.is_paired(&client.handle.info.fingerprint)) {
                    self.input.let_go(*id);
                }
            }
            // The window streaming, or the one whose stream the lock screen ended a moment ago.
            let ended = self.ended.take().filter(|(_, at)| at.elapsed() < ENDED_BY_LOCK);
            match (self.active, ended) {
                (StreamSource::Window { id }, _) | (StreamSource::None {}, Some((id, _))) if !was.locked() => {
                    self.comes_back = Some(id);
                }
                _ => {}
            }
            self.broadcast_list(); // the windows go now
                                   // The placeholder's words follow the reading (locked, or another user's screen).
            let words_changed = was.locked() && self.picture() == Some(Picture::Placeholder);
            self.enforce_lock(words_changed);
        } else {
            self.after_unlock();
        }
    }

    /// Locked: no picture of this session streams but what the reading allows. A window gives
    /// way (it is put back, if this host sized it) to the Desktop, which is the lock screen, or
    /// off console the placeholder; with a device connected and nothing streaming, that too, so
    /// its keyframe replaces every device's last picture.
    fn enforce_lock(&mut self, again: bool) {
        if !self.lock.locked() || self.clients.is_empty() {
            return;
        }
        let wanted = if lock::allowed(self.lock).display { Picture::Display } else { Picture::Placeholder };
        if !again && self.active == (StreamSource::Desktop {}) && self.picture() == Some(wanted) {
            return;
        }
        tracing::info!("the screen is locked: the Desktop streams {wanted:?}");
        self.restart(StreamSource::Desktop {});
    }

    /// Unlocked (after the settle): the icons and apps withheld, the window list, every thumbnail
    /// again; then in place of the lock's Desktop the window that streamed at the lock, if it is
    /// still there, else the Desktop itself (the placeholder, or the lock screen with its pointer
    /// in the picture, gives way to the monitor). Nothing when a device picked something since.
    fn after_unlock(&mut self) {
        self.send_withheld_apps();
        self.thumbnails.forget_all();
        self.broadcast_list();
        self.take_thumbnails();
        let back = self.comes_back.take();
        if self.clients.is_empty() || self.active != (StreamSource::Desktop {}) {
            return;
        }
        let pointer_apart = self.desktop.reports_pointer();
        let fits = match &self.stream {
            Stream::Running(live) => live.picture == Picture::Display && live.pointer_apart == pointer_apart,
            Stream::Starting { picture, pointer_apart: apart, .. } => {
                *picture == Picture::Display && *apart == pointer_apart
            }
            Stream::Idle => false,
        };
        match back.filter(|id| self.catalog.get(*id).is_some()) {
            Some(id) => self.restart(StreamSource::Window { id }),
            None if !fits => self.restart(StreamSource::Desktop {}),
            None => {}
        }
    }

    // MARK: Settings

    fn change_settings(&mut self, id: SessionId, change: &HostSettingsChange) {
        let current = self.host.config().stream.to_wire();
        let wanted = change.applied_to(&current);
        // The Virtual Desktop's switch, from a paired device alone (the device's ledger, rule 11).
        let paired = self.clients.get(&id).is_some_and(|c| self.host.is_paired(&c.handle.info.fingerprint));
        let virtual_desktop = change.virtual_desktop.filter(|_| paired);
        let turned_on = virtual_desktop == Some(true)
            && !self.host.config().virtual_desktop
            && self.screen.virtual_desktop_unavailable().is_none();
        if let Err(e) = self.host.update_config(|c| {
            c.stream.accept(&wanted);
            if let Some(on) = virtual_desktop {
                c.virtual_desktop = on;
            }
        }) {
            tracing::warn!("could not save the settings: {e:#}");
        }
        if virtual_desktop.is_some() {
            self.look_for_displays();
        }
        if turned_on && !self.lock.locked() {
            // Turned on, it shows at once: the Desktop, on its last stop.
            self.desktop_choice = Some(crate::displays::VIRTUAL.into());
            self.stops = crate::displays::with_virtual(&self.stops);
            self.restart(StreamSource::Desktop {});
            self.broadcast_list();
        }
        self.requalify();
        // The answer to that device alone, then the new state to every device it changed.
        if let Some(client) = self.clients.get(&id) {
            let state = self.settings_state(client, change.token);
            client.handle.send_json(Kind::HostSettings, &state);
        }
        self.publish_settings();
    }

    /// What a stream should run at now: the settings and the devices' frame rates.
    fn wanted(&self) -> Wanted {
        let config = self.host.config();
        Wanted::from_settings(&config.stream, self.clients.values().map(|c| c.viewport.as_ref().and_then(|v| v.fps)))
    }

    /// Settings or devices changed: a stream whose rate, sharpness or speed no longer matches
    /// starts again (one restart, as on the Mac); a new bitrate is changed while it runs.
    fn requalify(&mut self) {
        let wanted = self.wanted();
        let current = match &mut self.stream {
            Stream::Idle => return,
            Stream::Starting { wanted: w, .. } => *w,
            Stream::Running(live) => {
                if live.wanted.bitrate != wanted.bitrate {
                    live.running.set_bitrate(wanted.bitrate);
                    live.wanted.bitrate = wanted.bitrate;
                }
                live.wanted
            }
        };
        if wanted.needs_restart_from(&current) {
            if let Some(target) = self.target(self.active) {
                tracing::info!("the stream starts again at {} fps, sharpness {}", wanted.fps, wanted.capture_scale);
                self.start(self.active, target, false);
            }
        }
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

    #[test]
    fn the_virtual_desktop_is_the_device_s_panel_at_least_800_on_its_shorter_side() {
        let panel = |width, height| sill_protocol::messages::Viewport {
            width,
            height,
            scale: None,
            local_cursor: None,
            fps: None,
            room: None,
            screen: None,
        };
        assert_eq!(super::virtual_size(Some(&panel(1133.0, 744.0))), (1218, 800), "an iPad mini, as on the Mac");
        assert_eq!(super::virtual_size(Some(&panel(377.0, 235.0))), (1282, 800), "an iPhone upright");
        assert_eq!(super::virtual_size(Some(&panel(3000.0, 2000.0))), (3000, 2000), "kept");
        assert_eq!(super::virtual_size(Some(&panel(8000.0, 1000.0))), (4096, 800), "too long: each side held");
        assert_eq!(super::virtual_size(None), (1920, 1080));
    }
}
