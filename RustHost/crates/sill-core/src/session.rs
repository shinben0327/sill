//! One device's session: a reader and a writer around a TLS stream, joined to the coordinator.
//!
//! - The reader parses messages (refusing any header over the client cap), answers pings at
//!   once (round-trip time is measured with them, so they skip the coordinator), and hands the
//!   rest to the coordinator.
//! - The writer sends what the coordinator queues, and keeps the device's Wi-Fi awake while a
//!   session is live with an empty kind 13 every 30 ms, skipped right after anything else went out
//!   (`StreamServer.tick` on the Mac).
//! - Video frames do not queue: with more than two frames unwritten, a delta is dropped and the
//!   session waits for the next keyframe, which the coordinator then asks the encoder for (every
//!   later delta references the dropped one, so sending them anyway shows as flicker). This is
//!   the Mac's `StreamServer.broadcast` rule: latency beats quality.
//! - The lock's [`Gate`] has the last word: while the screen reads locked the writer drops what
//!   [`lock::withheld`] lists (thumbnails, icons, the app list, sound, the clipboard, the pointer
//!   and its shape), whatever was queued before the coordinator heard of the lock; and the reader
//!   stamps each message with the reading at its arrival, so nothing sent while locked acts
//!   after the unlock.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sill_protocol::framing::{caps, Kind, Message, MessageReader};
use sill_protocol::identity::Fingerprint;
use sill_protocol::messages::{self, Goodbye};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{mpsc, Notify};

use crate::host::Door;
use crate::lock::{self, Gate, Reading};
use crate::origin::Origin;

/// How often a live session ticks.
pub const TICK_INTERVAL: Duration = Duration::from_millis(30);
/// Input this recent keeps a session live without a stream.
pub const INPUT_RECENCY: Duration = Duration::from_secs(3);
/// How long a closing session waits for the device to close after a goodbye.
pub const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// Control messages a session may have queued before it is dropped as stuck.
pub const QUEUE_DEPTH: usize = 512;

/// A session's number, unique for the host's life.
pub type SessionId = u64;

/// What the door learned about the connection.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// Its number.
    pub id: SessionId,
    /// The door it came in on.
    pub door: Door,
    /// The device's address.
    pub peer: SocketAddr,
    /// Where it comes from.
    pub origin: Origin,
    /// Whether it comes from this machine itself.
    pub from_this_host: bool,
    /// The device's key.
    pub fingerprint: Fingerprint,
    /// Whether that key is paired.
    pub paired: bool,
}

impl SessionInfo {
    /// The device's address without the port.
    pub fn ip(&self) -> IpAddr {
        crate::origin::unmapped(self.peer.ip())
    }
}

/// What the coordinator sends a session.
#[derive(Debug)]
pub enum Outbound {
    /// A message.
    Message(Message),
    /// Kind 22, then close.
    Goodbye(Goodbye),
}

/// Unwritten frames a session may hold before it drops a delta.
pub const MAX_INFLIGHT_FRAMES: usize = 2;

/// What happened to a frame offered to a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFate {
    /// Queued to be written.
    Queued,
    /// Not sent: the session waits for a keyframe.
    Withheld,
    /// A delta dropped because the link is behind; the session now waits for a keyframe, and the
    /// encoder should make one.
    DroppedWantsKeyframe,
}

#[derive(Debug)]
struct Frames {
    pending: std::collections::VecDeque<Message>,
    needs_keyframe: bool,
}

/// Shared between a session's tasks and the coordinator.
#[derive(Debug)]
pub struct Shared {
    /// A stream is running for this session.
    pub streaming: AtomicBool,
    /// Milliseconds since the session began at the last input.
    last_input_ms: AtomicU64,
    /// Milliseconds since `created` when anything (a ping too) last came from the device.
    heard_ms: AtomicU64,
    created: Instant,
    frames: Mutex<Frames>,
    frame_ready: Notify,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            streaming: AtomicBool::new(false),
            last_input_ms: AtomicU64::new(0),
            heard_ms: AtomicU64::new(0),
            created: Instant::now(),
            frames: Mutex::new(Frames { pending: std::collections::VecDeque::new(), needs_keyframe: true }),
            frame_ready: Notify::new(),
        }
    }
}

impl Shared {
    /// How long since anything came from the device.
    pub fn silent_for(&self) -> Duration {
        self.created.elapsed().saturating_sub(Duration::from_millis(self.heard_ms.load(Ordering::Relaxed)))
    }

    fn heard(&self) {
        #[allow(clippy::cast_possible_truncation)] // 584 million years
        self.heard_ms.store(self.created.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// Offers one frame. `parameter_sets` is the stream's current kind 0, sent ahead of the
    /// keyframe that starts (or restarts) a session's picture.
    pub fn offer_frame(&self, parameter_sets: Option<&Message>, frame: Message) -> FrameFate {
        let mut f = self.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let fate = if f.needs_keyframe {
            match (frame.is_keyframe, parameter_sets) {
                (true, Some(ps)) => {
                    f.pending.push_back(ps.clone());
                    f.pending.push_back(frame);
                    f.needs_keyframe = false;
                    FrameFate::Queued
                }
                _ => FrameFate::Withheld,
            }
        } else if !frame.is_keyframe
            && f.pending.iter().filter(|m| m.kind == Kind::Frame).count() >= MAX_INFLIGHT_FRAMES
        {
            f.needs_keyframe = true;
            FrameFate::DroppedWantsKeyframe
        } else {
            f.pending.push_back(frame);
            FrameFate::Queued
        };
        drop(f);
        if fate == FrameFate::Queued {
            self.frame_ready.notify_one();
        }
        fate
    }

    /// Offers one sound message (kind 43), unless the session already holds `cap` of them
    /// unwritten (its link is behind; the Mac's `audioCapHome`); `false` when dropped.
    pub fn offer_audio(&self, message: Message, cap: usize) -> bool {
        let mut f = self.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if f.pending.iter().filter(|m| m.kind == Kind::Audio).count() >= cap {
            return false;
        }
        f.pending.push_back(message);
        drop(f);
        self.frame_ready.notify_one();
        true
    }

    /// The session's picture restarts (a new source, or the device asked, kind 44): nothing is
    /// sent until the next keyframe.
    pub fn restart_picture(&self) {
        let mut f = self.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f.pending.retain(|m| !matches!(m.kind, Kind::Frame | Kind::ParameterSets));
        f.needs_keyframe = true;
    }

    fn take_frames(&self) -> Vec<Message> {
        self.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pending.drain(..).collect()
    }
}

/// The coordinator's handle on a session.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    /// What the door learned.
    pub info: SessionInfo,
    /// The control queue.
    pub out: mpsc::Sender<Outbound>,
    /// Flags and the frame slot.
    pub shared: Arc<Shared>,
}

impl SessionHandle {
    /// Queues a message; `false` when the session is gone or stuck (its queue is full), and the
    /// coordinator then drops it.
    pub fn send(&self, message: Message) -> bool {
        self.out.try_send(Outbound::Message(message)).is_ok()
    }

    /// Queues a JSON payload of `kind`.
    pub fn send_json<T: serde::Serialize>(&self, kind: Kind, value: &T) -> bool {
        self.send(Message::new(kind, messages::encode(value)))
    }

    /// Queues kind 22 and the close.
    pub fn goodbye(&self, goodbye: Goodbye) {
        let _ = self.out.try_send(Outbound::Goodbye(goodbye));
    }
}

/// What a session tells the coordinator.
#[derive(Debug)]
pub enum Event {
    /// A session began.
    Joined(SessionHandle),
    /// A message came (never a ping: the session answers those), with the lock's reading when it
    /// arrived.
    Received(SessionId, Message, Reading),
    /// A session ended.
    Left(SessionId),
    /// The host is quitting: the coordinator stops the stream, puts back the windows it sized,
    /// and returns.
    Shutdown,
    /// The lock's reading changed (the platform's lock witnesses); the coordinator acts on the reading as it
    /// is when it gets this.
    LockChanged,
    /// Kind 18 changed (Remote Access, its port, the addresses, the name): every device gets it
    /// again ([`crate::remote`]).
    MacInfoChanged,
    /// The stream settings were changed at the host (the status menu): the stream follows them
    /// and the devices' Settings show them.
    SettingsChanged,
    /// The remote sessions end with goodbye `reason`: all of them, or with `internet_only` those
    /// that came from the internet (Remote Access or the internet switch went off).
    CutOff {
        /// `remoteOff` or `internetOff`.
        reason: &'static str,
        /// Only sessions from the internet.
        internet_only: bool,
    },
}

/// Runs one session to its end; `gate` is the host's lock reading.
pub async fn run<S>(stream: S, info: SessionInfo, events: mpsc::Sender<Event>, gate: Arc<Gate>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let id = info.id;
    let (out_tx, out_rx) = mpsc::channel(QUEUE_DEPTH);
    let shared = Arc::new(Shared::default());
    let began = Instant::now();
    let handle = SessionHandle { info, out: out_tx.clone(), shared: Arc::clone(&shared) };
    if events.send(Event::Joined(handle)).await.is_err() {
        return;
    }
    let (read_half, write_half) = tokio::io::split(stream);
    let writer = tokio::spawn(write_loop(write_half, out_rx, Arc::clone(&shared), began, Arc::clone(&gate)));
    let reader = read_loop(read_half, id, &events, &out_tx, &shared, began, &gate);
    tokio::select! {
        why = reader => tracing::debug!("session {id}: reader ended: {why}"),
        () = closed(&out_tx) => {}
    }
    drop(out_tx);
    let _ = events.send(Event::Left(id)).await;
    // Let the writer finish what it was sending (a goodbye) before the stream drops.
    let _ = tokio::time::timeout(CLOSE_WAIT, writer).await;
}

async fn closed(out: &mpsc::Sender<Outbound>) {
    out.closed().await;
}

async fn read_loop<R: AsyncRead>(
    read_half: R,
    id: SessionId,
    events: &mpsc::Sender<Event>,
    out: &mpsc::Sender<Outbound>,
    shared: &Shared,
    began: Instant,
    gate: &Gate,
) -> String {
    tokio::pin!(read_half);
    let mut reader = MessageReader::new(caps::MAX_CLIENT_PAYLOAD);
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = match read_half.read(&mut buffer).await {
            Ok(0) => return "closed by the device".into(),
            Ok(n) => n,
            Err(e) => return format!("read error: {e}"),
        };
        reader.push(&buffer[..n]);
        loop {
            let message = match reader.next_message() {
                Ok(Some(m)) => m,
                Ok(None) => break,
                Err(e) => return format!("refused: {e}"),
            };
            shared.heard();
            match message.kind {
                Kind::Ping => {
                    let pong = Message::new(Kind::Pong, message.payload);
                    if out.try_send(Outbound::Message(pong)).is_err() {
                        return "queue full".into();
                    }
                }
                Kind::Unknown(k) => tracing::trace!("session {id}: skipped kind {k}"),
                kind => {
                    if matches!(kind, Kind::Input | Kind::Gesture) {
                        #[allow(clippy::cast_possible_truncation)]
                        shared.last_input_ms.store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                    }
                    if events.send(Event::Received(id, message, gate.reading())).await.is_err() {
                        return "coordinator gone".into();
                    }
                }
            }
        }
    }
}

async fn write_loop<W: AsyncWrite>(
    write_half: W,
    mut out: mpsc::Receiver<Outbound>,
    shared: Arc<Shared>,
    began: Instant,
    gate: Arc<Gate>,
) {
    tokio::pin!(write_half);
    let mut last_sent = Instant::now();
    let mut ticker = tokio::time::interval(TICK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let live = |shared: &Shared| {
        let last_input = Duration::from_millis(shared.last_input_ms.load(Ordering::Relaxed));
        let input_recent = last_input > Duration::ZERO && began.elapsed().saturating_sub(last_input) < INPUT_RECENCY;
        shared.streaming.load(Ordering::Relaxed) || input_recent
    };
    loop {
        let batch: Vec<Message> = tokio::select! {
            biased;
            next = out.recv() => match next {
                Some(Outbound::Message(m)) => vec![m],
                Some(Outbound::Goodbye(g)) => {
                    let bytes = Message::new(Kind::Goodbye, messages::encode(&g)).to_bytes().unwrap_or_default();
                    let _ = write_half.write_all(&bytes).await;
                    let _ = write_half.flush().await;
                    let _ = write_half.shutdown().await;
                    return;
                }
                None => {
                    let _ = write_half.shutdown().await;
                    return;
                }
            },
            () = shared.frame_ready.notified() => shared.take_frames(),
            _ = ticker.tick() => {
                if live(&shared) && last_sent.elapsed() >= TICK_INTERVAL {
                    vec![Message::new(Kind::Tick, Vec::new())]
                } else {
                    continue;
                }
            }
        };
        let reading = gate.reading();
        for message in batch {
            if lock::withheld(message.kind, None, reading) {
                tracing::debug!("lock: withheld a {:?} queued before the lock", message.kind);
                continue;
            }
            let Ok(bytes) = message.to_bytes() else {
                continue;
            };
            if write_half.write_all(&bytes).await.is_err() {
                return;
            }
        }
        if write_half.flush().await.is_err() {
            return;
        }
        last_sent = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_wait_for_a_keyframe_and_drop_deltas_when_behind() {
        let shared = Shared::default();
        let frame =
            |key: bool, n: u8| Message { kind: Kind::Frame, timestamp: 0.0, is_keyframe: key, payload: vec![n] };
        let ps = Message::new(Kind::ParameterSets, vec![4, 0]);
        assert_eq!(shared.offer_frame(Some(&ps), frame(false, 1)), FrameFate::Withheld);
        assert_eq!(shared.offer_frame(None, frame(true, 2)), FrameFate::Withheld, "no parameter sets yet");
        assert_eq!(shared.offer_frame(Some(&ps), frame(true, 3)), FrameFate::Queued);
        assert_eq!(shared.offer_frame(Some(&ps), frame(false, 4)), FrameFate::Queued);
        assert_eq!(shared.offer_frame(Some(&ps), frame(false, 5)), FrameFate::DroppedWantsKeyframe);
        assert_eq!(shared.offer_frame(Some(&ps), frame(false, 6)), FrameFate::Withheld);
        let taken = shared.take_frames();
        assert_eq!(taken.iter().map(|m| m.kind).collect::<Vec<_>>(), [Kind::ParameterSets, Kind::Frame, Kind::Frame]);
        assert_eq!(shared.offer_frame(Some(&ps), frame(true, 7)), FrameFate::Queued);
        shared.restart_picture();
        assert!(shared.take_frames().is_empty());
        assert_eq!(shared.offer_frame(Some(&ps), frame(false, 8)), FrameFate::Withheld);
    }
}
