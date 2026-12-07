//! The clipboard, shared with devices (kind 32; the Mac's `HostClipboard` and `ClipboardPolicy`,
//! docs/clipboard-plan.md).
//!
//! - A device subscribes with any kind 32 (an empty one when it connects, while its Share
//!   Clipboard switch is on) and stops with `{"stop":true}`. A device that leaves is forgotten.
//! - While one subscribes, text copied on the desktop goes to every subscriber. What was on the
//!   clipboard when the first subscribed is never sent: only what is copied while one shares it.
//! - A device's text becomes the desktop's clipboard, and goes to every other subscriber.
//! - A device's subscriptions and texts are taken at most [`PER_SECOND`] times a second (each can
//!   replace the clipboard); a stop always.
//! - `share_clipboard = false` in the settings: the window lists say nothing, and kind 32 is
//!   ignored.
//! - What was copied is never logged.
//!
//! The desktop's side is a [`Board`]: [`GnomeBoard`] is a remote-desktop session of Mutter's with
//! no screen ([`crate::mutter::ClipboardSession`]), open while anyone subscribes; Mutter tells it
//! of each copy and asks it for its text when an app pastes. [`Hub`] keeps the subscribers and
//! decides; the coordinator sends what it returns.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use futures_util::StreamExt as _;
use sill_protocol::framing::caps;
use sill_protocol::messages::{self, Clipboard};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

use crate::desktop::Work;
use crate::mutter::{ClipboardSession, ClipboardSignal};
use crate::session::SessionId;

/// `WindowList.clipboard` from a host that takes and sends text (`ClipboardPolicy.generation`).
pub const GENERATION: i64 = 1;
/// A device's subscriptions and texts a second, at most.
pub const PER_SECOND: usize = 4;
/// How long a copy's text may take to arrive (an app that promised it and is slow, or stuck).
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// The text types this host reads, best first: UTF-8 under its Wayland and X11 names.
pub const READ_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// The types a device's text is offered as (every app finds one it takes).
pub const OFFER_TYPES: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING", "TEXT"];

/// The best type of [`READ_TYPES`] a copy offers; `None` when it has no text (an image).
pub fn text_type(offered: &[String]) -> Option<&'static str> {
    READ_TYPES.into_iter().find(|t| offered.iter().any(|o| o.eq_ignore_ascii_case(t)))
}

/// A kind 32 that sets the other side's clipboard to `text`; `None` when the text is empty or too
/// long (`ClipboardPolicy.payload`).
pub fn payload(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() > Clipboard::MAX_TEXT_BYTES {
        return None;
    }
    let data = messages::encode(&Clipboard { text: Some(text.to_owned()), ..Clipboard::default() });
    (data.len() <= caps::MAX_CLIENT_PAYLOAD).then_some(data)
}

/// Why a device's kind 32 did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not a `Clipboard`'s JSON.
    Undecodable,
    /// Text longer than [`Clipboard::MAX_TEXT_BYTES`].
    TooLong,
    /// Past [`PER_SECOND`].
    Rate,
}

/// What a device's kind 32 asks (`ClipboardPolicy.FromDevice`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromDevice {
    /// Send this device the desktop's copies from now on.
    Subscribe,
    /// The same, and this text becomes the desktop's clipboard.
    Set(String),
    /// Send this device nothing more.
    Stop,
    /// Nothing.
    Refuse(Refusal),
}

/// `stop` wins; text that is not empty sets; anything else (`{}`, an image alone) subscribes.
pub fn from_device(payload: &[u8]) -> FromDevice {
    let Some(clip) = messages::decode::<Clipboard>(payload) else { return FromDevice::Refuse(Refusal::Undecodable) };
    if clip.stop == Some(true) {
        return FromDevice::Stop;
    }
    match clip.text {
        Some(text) if text.len() > Clipboard::MAX_TEXT_BYTES => FromDevice::Refuse(Refusal::TooLong),
        Some(text) if !text.is_empty() => FromDevice::Set(text),
        _ => FromDevice::Subscribe,
    }
}

/// Whether a subscription or text at `now` is taken, given the times of the ones taken before
/// (the last second's are kept, with this one when taken).
pub fn admits(arrivals: &mut Vec<Instant>, now: Instant) -> bool {
    arrivals.retain(|t| now.saturating_duration_since(*t) < Duration::from_secs(1));
    if arrivals.len() >= PER_SECOND {
        return false;
    }
    arrivals.push(now);
    true
}

// MARK: The desktop's side

/// The desktop's clipboard.
pub trait Board: Send + Sync {
    /// Whether this desktop has one devices can share.
    fn available(&self) -> bool;
    /// Starts sharing it: every text copied on the desktop from now on (not what this host set)
    /// comes on `copies`, until the returned handle is dropped.
    fn open(&self, copies: mpsc::Sender<String>) -> Work<Box<dyn OpenBoard>>;
}

/// A clipboard being shared. Dropping it stops.
pub trait OpenBoard: Send {
    /// Makes `text` the desktop's clipboard.
    fn set(&self, text: String);
}

/// No clipboard (no desktop session, and tests that need none).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoBoard;

impl Board for NoBoard {
    fn available(&self) -> bool {
        false
    }
    fn open(&self, _copies: mpsc::Sender<String>) -> Work<Box<dyn OpenBoard>> {
        Box::pin(async { Err(anyhow!("no clipboard here")) })
    }
}

/// GNOME's clipboard, through Mutter's remote-desktop interface.
#[derive(Debug, Default, Clone, Copy)]
pub struct GnomeBoard;

impl Board for GnomeBoard {
    fn available(&self) -> bool {
        true
    }

    fn open(&self, copies: mpsc::Sender<String>) -> Work<Box<dyn OpenBoard>> {
        Box::pin(async move {
            let session = ClipboardSession::start().await?;
            let signals = session.signals().await?;
            let (set_tx, set_rx) = mpsc::unbounded_channel();
            tokio::spawn(serve(session, signals, set_rx, copies));
            Ok(Box::new(GnomeOpen { set: set_tx }) as Box<dyn OpenBoard>)
        })
    }
}

struct GnomeOpen {
    set: mpsc::UnboundedSender<String>,
}

impl OpenBoard for GnomeOpen {
    fn set(&self, text: String) {
        let _ = self.set.send(text);
    }
}

/// Runs a clipboard session until its handle is dropped (then stops it) or Mutter ends it.
async fn serve(
    session: ClipboardSession,
    mut signals: impl futures_util::Stream<Item = ClipboardSignal> + Unpin,
    mut set: mpsc::UnboundedReceiver<String>,
    copies: mpsc::Sender<String>,
) {
    let session = std::sync::Arc::new(session);
    // The text this session offers now, for apps that paste it.
    let mut offered: Option<std::sync::Arc<str>> = None;
    loop {
        tokio::select! {
            text = set.recv() => {
                let Some(text) = text else { break };
                match session.offer(&OFFER_TYPES).await {
                    Ok(()) => offered = Some(text.into()),
                    Err(e) => tracing::warn!("could not set the clipboard: {e:#}"),
                }
            }
            signal = signals.next() => match signal {
                None => {
                    tracing::warn!("the clipboard session ended");
                    break;
                }
                Some(ClipboardSignal::Owner(change)) if change.ours => {}
                Some(ClipboardSignal::Owner(change)) => {
                    offered = None;
                    let Some(mime) = text_type(&change.mime_types) else { continue };
                    // In order: a read finishes before the next copy's (Mutter takes one at a time).
                    match tokio::time::timeout(READ_TIMEOUT, read(&session, mime)).await {
                        Ok(Ok(Some(text))) => {
                            if copies.send(text).await.is_err() {
                                break;
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(e)) => tracing::debug!("could not read a copy: {e:#}"),
                        Err(_) => tracing::debug!("a copy's text did not come within {READ_TIMEOUT:?}"),
                    }
                }
                Some(ClipboardSignal::Transfer { mime_type, serial }) => {
                    let text = offered.clone().filter(|_| OFFER_TYPES.iter().any(|t| t.eq_ignore_ascii_case(&mime_type)));
                    let session = std::sync::Arc::clone(&session);
                    // Each paste on its own: a slow app does not hold up the next copy.
                    tokio::spawn(async move { transfer(&session, serial, text.as_deref()).await });
                }
            },
        }
    }
    session.stop().await;
}

/// A copy's text: at most [`Clipboard::MAX_TEXT_BYTES`] and one more byte, so a longer one is
/// known to be too long (and is then sent as nothing). `None` for text that is not UTF-8.
async fn read(session: &ClipboardSession, mime: &str) -> Result<Option<String>> {
    let fd = session.read(mime).await?;
    let mut pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(fd)?;
    let mut bytes = Vec::new();
    let limit = u64::try_from(Clipboard::MAX_TEXT_BYTES + 1).unwrap_or(u64::MAX);
    (&mut pipe).take(limit).read_to_end(&mut bytes).await?;
    Ok(String::from_utf8(bytes).ok())
}

/// Answers an app that pastes this session's text.
async fn transfer(session: &ClipboardSession, serial: u32, text: Option<&str>) {
    let Some(text) = text else {
        let _ = session.written(serial, false).await;
        return;
    };
    let wrote = async {
        let fd = session.write(serial).await?;
        let mut pipe = tokio::net::unix::pipe::Sender::from_owned_fd(fd)?;
        pipe.write_all(text.as_bytes()).await?;
        pipe.flush().await?;
        anyhow::Ok(())
    };
    let ok = match tokio::time::timeout(READ_TIMEOUT, wrote).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            tracing::debug!("could not paste: {e:#}");
            false
        }
        Err(_) => false,
    };
    let _ = session.written(serial, ok).await;
}

// MARK: The subscribers

/// What the hub hears from its board's tasks.
pub enum HubEvent {
    /// The board opened, or did not.
    Opened {
        /// Which opening.
        generation: u64,
        /// The board, or why not.
        result: Result<Box<dyn OpenBoard>>,
    },
    /// Text copied on the desktop.
    Copied {
        /// Which opening's board.
        generation: u64,
        /// The text.
        text: String,
    },
    /// The board's session ended by itself (Mutter stops remote-desktop sessions when GNOME
    /// inhibits remote access, as at the lock screen).
    Ended {
        /// Which opening's board.
        generation: u64,
    },
    /// Time to open the board again, after it ended or would not open.
    Retry {
        /// The generation it ended or failed at.
        generation: u64,
    },
}

/// How long after the board's session ended it opens again.
const REOPEN_AFTER_END: Duration = Duration::from_secs(1);
/// How long after the board would not open it is tried again.
const REOPEN_AFTER_FAILURE: Duration = Duration::from_secs(10);

enum State {
    Closed,
    /// Opening; the newest device text waits for it.
    Opening {
        pending: Option<String>,
    },
    Open(Box<dyn OpenBoard>),
}

/// Messages for devices: to whom, which kind 32.
pub type Outgoing = Vec<(SessionId, Vec<u8>)>;

/// The devices that share the clipboard, and the board while any does.
pub struct Hub {
    board: std::sync::Arc<dyn Board>,
    enabled: bool,
    /// In the order they subscribed.
    subscribers: Vec<SessionId>,
    arrivals: HashMap<SessionId, Vec<Instant>>,
    state: State,
    generation: u64,
    events: mpsc::Sender<HubEvent>,
    /// The screen is locked ([`crate::lock`]): the board stays closed, so nothing is read from
    /// or written to the desktop's clipboard; subscriptions are kept for the unlock.
    locked: bool,
}

impl Hub {
    /// A hub on `board`, sharing when `enabled`; its events come on the receiver, for
    /// [`Hub::event`].
    pub fn new(board: std::sync::Arc<dyn Board>, enabled: bool) -> (Hub, mpsc::Receiver<HubEvent>) {
        let (events, rx) = mpsc::channel(16);
        let hub = Hub {
            board,
            enabled,
            subscribers: Vec::new(),
            arrivals: HashMap::new(),
            state: State::Closed,
            generation: 0,
            events,
            locked: false,
        };
        (hub, rx)
    }

    /// The window lists' `clipboard`: the generation while devices may share it.
    pub fn advertised(&self) -> Option<i64> {
        (self.enabled && self.board.available()).then_some(GENERATION)
    }

    /// A device's kind 32 at `now`.
    pub fn received(&mut self, id: SessionId, message: &[u8], now: Instant) -> Outgoing {
        if self.advertised().is_none() {
            return Vec::new();
        }
        let mut ask = from_device(message);
        if matches!(ask, FromDevice::Subscribe | FromDevice::Set(_))
            && !admits(self.arrivals.entry(id).or_default(), now)
        {
            ask = FromDevice::Refuse(Refusal::Rate);
        }
        match ask {
            FromDevice::Subscribe => {
                self.subscribe(id);
                Vec::new()
            }
            FromDevice::Set(_) if self.locked => {
                self.subscribe(id);
                Vec::new()
            }
            FromDevice::Set(text) => {
                self.subscribe(id);
                let out = payload(&text).map_or_else(Vec::new, |data| {
                    self.subscribers.iter().filter(|s| **s != id).map(|s| (*s, data.clone())).collect()
                });
                match &mut self.state {
                    State::Open(board) => board.set(text),
                    State::Opening { pending } => *pending = Some(text),
                    State::Closed => {}
                }
                out
            }
            FromDevice::Stop => {
                if self.subscribers.contains(&id) {
                    tracing::info!("session {id}: stops sharing the clipboard");
                }
                self.unsubscribe(id);
                Vec::new()
            }
            FromDevice::Refuse(why) => {
                tracing::debug!("session {id}: a clipboard message ignored ({why:?})");
                Vec::new()
            }
        }
    }

    /// The screen locked or unlocked: locked, the board closes (its look at the desktop's
    /// clipboard stops) and no text goes either way; unlocked, it opens again for the devices
    /// still subscribed. A device's text is refused before it reaches the hub
    /// ([`crate::lock::decide`]).
    pub fn set_locked(&mut self, locked: bool) {
        if self.locked == locked {
            return;
        }
        self.locked = locked;
        if locked {
            if !matches!(self.state, State::Closed) {
                self.state = State::Closed; // dropping the board stops its session
                self.generation += 1;
            }
        } else if !self.subscribers.is_empty() && matches!(self.state, State::Closed) {
            self.open();
        }
    }

    /// A device left.
    pub fn left(&mut self, id: SessionId) {
        self.arrivals.remove(&id);
        self.unsubscribe(id);
    }

    /// Whether `id` shares the clipboard.
    pub fn subscribes(&self, id: SessionId) -> bool {
        self.subscribers.contains(&id)
    }

    /// An event from the board's tasks.
    pub fn event(&mut self, event: HubEvent) -> Outgoing {
        match event {
            HubEvent::Opened { generation, result } => {
                if generation != self.generation || !matches!(self.state, State::Opening { .. }) {
                    return Vec::new(); // closed meanwhile: dropping it stops it
                }
                match result {
                    Ok(board) => {
                        if let State::Opening { pending: Some(text) } =
                            std::mem::replace(&mut self.state, State::Closed)
                        {
                            board.set(text);
                        }
                        self.state = State::Open(board);
                    }
                    Err(e) => {
                        tracing::warn!(
                            "the clipboard cannot be shared: {e:#}; trying again in {REOPEN_AFTER_FAILURE:?}"
                        );
                        self.state = State::Closed;
                        self.retry_later(REOPEN_AFTER_FAILURE);
                    }
                }
                Vec::new()
            }
            HubEvent::Ended { generation } => {
                if generation == self.generation && matches!(self.state, State::Open(_)) {
                    tracing::info!("the clipboard session ended; opening it again");
                    self.state = State::Closed;
                    self.retry_later(REOPEN_AFTER_END);
                }
                Vec::new()
            }
            HubEvent::Retry { generation } => {
                if generation == self.generation
                    && matches!(self.state, State::Closed)
                    && !self.locked
                    && !self.subscribers.is_empty()
                {
                    self.open();
                }
                Vec::new()
            }
            HubEvent::Copied { generation, text } => {
                if generation != self.generation || !matches!(self.state, State::Open(_)) {
                    return Vec::new();
                }
                let Some(data) = payload(&text) else {
                    tracing::debug!("a copy not sent ({} bytes)", text.len());
                    return Vec::new();
                };
                self.subscribers.iter().map(|s| (*s, data.clone())).collect()
            }
        }
    }

    fn subscribe(&mut self, id: SessionId) {
        if self.subscribers.contains(&id) {
            return;
        }
        tracing::info!("session {id}: shares the clipboard");
        self.subscribers.push(id);
        if matches!(self.state, State::Closed) && !self.locked {
            self.open();
        }
    }

    fn unsubscribe(&mut self, id: SessionId) {
        self.subscribers.retain(|s| *s != id);
        if self.subscribers.is_empty() && !matches!(self.state, State::Closed) {
            self.state = State::Closed; // dropping the board stops its session
            self.generation += 1;
        }
    }

    fn open(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        self.state = State::Opening { pending: None };
        let (copies_tx, mut copies) = mpsc::channel::<String>(4);
        let opening = self.board.open(copies_tx);
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = opening.await;
            let opened = result.is_ok();
            if events.send(HubEvent::Opened { generation, result }).await.is_err() || !opened {
                return;
            }
            while let Some(text) = copies.recv().await {
                if events.send(HubEvent::Copied { generation, text }).await.is_err() {
                    return;
                }
            }
            // The board's session is over: by itself, or because the hub dropped it (then this
            // generation is old and the hub ignores it).
            let _ = events.send(HubEvent::Ended { generation }).await;
        });
    }

    /// Sends [`HubEvent::Retry`] for this generation after `after`.
    fn retry_later(&self, after: Duration) {
        let generation = self.generation;
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = events.send(HubEvent::Retry { generation }).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn a_device_s_message_subscribes_sets_or_stops() {
        assert_eq!(from_device(b"{}"), FromDevice::Subscribe);
        assert_eq!(from_device(br#"{"text":""}"#), FromDevice::Subscribe, "empty text subscribes");
        assert_eq!(from_device(br#"{"image":"AAAA"}"#), FromDevice::Subscribe, "an image alone subscribes");
        assert_eq!(from_device(br#"{"text":"hi"}"#), FromDevice::Set("hi".into()));
        assert_eq!(from_device(br#"{"text":"hi","stop":true}"#), FromDevice::Stop, "stop wins");
        assert_eq!(from_device(b"nope"), FromDevice::Refuse(Refusal::Undecodable));
        let long = messages::encode(&Clipboard {
            text: Some("x".repeat(Clipboard::MAX_TEXT_BYTES + 1)),
            ..Clipboard::default()
        });
        assert_eq!(from_device(&long), FromDevice::Refuse(Refusal::TooLong));
    }

    #[test]
    fn text_goes_out_unless_empty_or_too_long() {
        assert_eq!(payload("hé").as_deref(), Some(r#"{"text":"hé"}"#.as_bytes()));
        assert_eq!(payload(""), None);
        assert_eq!(payload(&"x".repeat(Clipboard::MAX_TEXT_BYTES + 1)), None);
        assert!(payload(&"x".repeat(Clipboard::MAX_TEXT_BYTES)).is_some());
    }

    #[test]
    fn the_best_text_type_and_none_for_an_image() {
        let types = |t: &[&str]| t.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            text_type(&types(&["TEXT", "text/plain", "text/plain;charset=utf-8"])),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(text_type(&types(&["STRING", "UTF8_STRING"])), Some("UTF8_STRING"));
        assert_eq!(text_type(&types(&["image/png"])), None);
        assert_eq!(text_type(&[]), None);
    }

    #[test]
    fn four_a_second() {
        let t0 = Instant::now();
        let mut arrivals = Vec::new();
        for i in 0..4 {
            assert!(admits(&mut arrivals, t0 + Duration::from_millis(i * 10)));
        }
        assert!(!admits(&mut arrivals, t0 + Duration::from_millis(500)));
        assert!(admits(&mut arrivals, t0 + Duration::from_millis(1001)), "the first left the second");
    }

    /// A board that keeps what it is told and hands out its copies channel.
    #[derive(Default)]
    struct FakeBoard {
        set: Arc<Mutex<Vec<String>>>,
        copies: Arc<Mutex<Option<mpsc::Sender<String>>>>,
        opened: Arc<Mutex<usize>>,
        dropped: Arc<Mutex<usize>>,
    }
    struct FakeOpen(Arc<Mutex<Vec<String>>>, Arc<Mutex<usize>>);
    impl OpenBoard for FakeOpen {
        fn set(&self, text: String) {
            self.0.lock().unwrap().push(text);
        }
    }
    impl Drop for FakeOpen {
        fn drop(&mut self) {
            *self.1.lock().unwrap() += 1;
        }
    }
    impl Board for FakeBoard {
        fn available(&self) -> bool {
            true
        }
        fn open(&self, copies: mpsc::Sender<String>) -> Work<Box<dyn OpenBoard>> {
            *self.copies.lock().unwrap() = Some(copies);
            *self.opened.lock().unwrap() += 1;
            let open = FakeOpen(Arc::clone(&self.set), Arc::clone(&self.dropped));
            Box::pin(async move { Ok(Box::new(open) as Box<dyn OpenBoard>) })
        }
    }

    #[tokio::test]
    async fn copies_go_to_subscribers_and_a_device_s_text_to_the_others() {
        let board = Arc::new(FakeBoard::default());
        let (mut hub, mut events) = Hub::new(Arc::clone(&board) as Arc<dyn Board>, true);
        assert_eq!(hub.advertised(), Some(GENERATION));
        let now = Instant::now();

        // Device 1 subscribes; its text is set once the board opens, and goes to no one else yet.
        assert!(hub.received(1, b"{}", now).is_empty());
        assert!(hub.received(1, br#"{"text":"early"}"#, now).is_empty());
        let opened = events.recv().await.unwrap();
        assert!(hub.event(opened).is_empty());
        assert_eq!(*board.set.lock().unwrap(), ["early"]);

        // Device 2 subscribes; a copy on the desktop goes to both, in the order they came.
        hub.received(2, b"{}", now);
        let desktop = board.copies.lock().unwrap().clone().unwrap();
        desktop.send("copied".into()).await.unwrap();
        let out = hub.event(events.recv().await.unwrap());
        let copied = br#"{"text":"copied"}"#.to_vec();
        assert_eq!(out, [(1, copied.clone()), (2, copied)]);

        // Device 2's text goes to the desktop and to device 1, not back to 2.
        let out = hub.received(2, br#"{"text":"from two"}"#, now);
        assert_eq!(out, [(1, br#"{"text":"from two"}"#.to_vec())]);
        assert_eq!(board.set.lock().unwrap().last().map(String::as_str), Some("from two"));

        // Both stop or leave: the board closes; a new subscriber opens it again.
        hub.received(1, br#"{"stop":true}"#, now);
        assert!(!hub.subscribes(1));
        assert_eq!(*board.dropped.lock().unwrap(), 0);
        hub.left(2);
        assert_eq!(*board.dropped.lock().unwrap(), 1, "no one left: closed");
        hub.received(3, b"{}", now);
        assert_eq!(*board.opened.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn off_or_too_fast_does_nothing() {
        let board = Arc::new(FakeBoard::default());
        let (mut hub, _events) = Hub::new(Arc::clone(&board) as Arc<dyn Board>, false);
        assert_eq!(hub.advertised(), None);
        hub.received(1, b"{}", Instant::now());
        assert!(!hub.subscribes(1), "off: ignored");
        assert_eq!(*board.opened.lock().unwrap(), 0);

        let (mut hub, mut events) = Hub::new(Arc::clone(&board) as Arc<dyn Board>, true);
        let now = Instant::now();
        hub.received(1, b"{}", now);
        hub.event(events.recv().await.unwrap());
        for i in 0..3 {
            hub.received(1, format!(r#"{{"text":"{i}"}}"#).as_bytes(), now);
        }
        hub.received(1, br#"{"text":"fifth"}"#, now);
        assert_eq!(*board.set.lock().unwrap(), ["0", "1", "2"], "the fifth in a second is refused");
        hub.received(1, br#"{"stop":true}"#, now);
        assert!(!hub.subscribes(1), "a stop is never refused");
        assert_eq!(hub.advertised(), Some(GENERATION));
        assert!(!NoBoard.available());
    }

    #[tokio::test]
    async fn locked_the_board_closes_and_opens_again_at_the_unlock() {
        let board = Arc::new(FakeBoard::default());
        let (mut hub, mut events) = Hub::new(Arc::clone(&board) as Arc<dyn Board>, true);
        let now = Instant::now();
        hub.received(1, b"{}", now);
        hub.event(events.recv().await.unwrap());
        let desktop = board.copies.lock().unwrap().clone().unwrap();

        hub.set_locked(true);
        assert_eq!(*board.dropped.lock().unwrap(), 1, "closed: nothing is read");
        desktop.send("secret".into()).await.unwrap();
        let stale = events.recv().await.unwrap();
        assert!(hub.event(stale).is_empty(), "a copy made while locked goes to nobody");
        hub.received(2, b"{}", now);
        assert!(hub.received(2, br#"{"text":"pasted"}"#, now).is_empty(), "no text goes anywhere");
        assert!(board.set.lock().unwrap().is_empty());
        assert_eq!(*board.opened.lock().unwrap(), 1, "a subscriber while locked opens nothing");
        assert!(hub.subscribes(1) && hub.subscribes(2), "kept for the unlock");

        hub.set_locked(false);
        assert_eq!(*board.opened.lock().unwrap(), 2, "open again for the subscribers");
        hub.event(events.recv().await.unwrap());
        let desktop = board.copies.lock().unwrap().clone().unwrap();
        desktop.send("after".into()).await.unwrap();
        let out = hub.event(events.recv().await.unwrap());
        assert_eq!(out.len(), 2);
    }

    #[tokio::test]
    async fn a_session_that_ends_by_itself_opens_again() {
        let board = Arc::new(FakeBoard::default());
        let (mut hub, mut events) = Hub::new(Arc::clone(&board) as Arc<dyn Board>, true);
        hub.received(1, b"{}", Instant::now());
        hub.event(events.recv().await.unwrap());
        // Mutter ends it (GNOME inhibited remote access): its copies end.
        board.copies.lock().unwrap().take();
        let ended = events.recv().await.unwrap();
        assert!(matches!(ended, HubEvent::Ended { .. }));
        hub.event(ended);
        let retry = tokio::time::timeout(Duration::from_secs(3), events.recv()).await.unwrap().unwrap();
        assert!(matches!(retry, HubEvent::Retry { .. }));
        hub.event(retry);
        assert_eq!(*board.opened.lock().unwrap(), 2, "opened again for its subscriber");
        hub.event(events.recv().await.unwrap());
        let desktop = board.copies.lock().unwrap().clone().unwrap();
        desktop.send("after".into()).await.unwrap();
        assert_eq!(hub.event(events.recv().await.unwrap()).len(), 1, "copies flow again");
    }
}
