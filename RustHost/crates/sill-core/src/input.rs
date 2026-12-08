//! A device's input on the desktop (`InputInjector` on the Mac): kind 8 in, Mutter's
//! `RemoteDesktop` calls out.
//!
//! Two halves:
//! - **Pure translation**: [`Pointer`] (positions, buttons, scrolling) and [`crate::keys::Keyboard`]
//!   (keys, text) turn [`InputEvent`]s into [`Action`]s. Unit-tested here.
//! - **The input task** ([`spawn`]): owns that state, applies the actions in order through an
//!   [`InputSink`] (Mutter's session for the running stream, or a fake in tests), and lets go of
//!   what a device holds when it leaves or goes silent.
//!
//! # Positions
//!
//! A device sends positions as fractions (0…1) of the video frame; they become the stream's own
//! pixels, which `NotifyPointerMotionAbsolute(stream, x, y)` takes, held to the last pixel row and
//! column (`InputLanding`). Mutter places them on the monitor, window or virtual monitor.
//!
//! # Scrolling
//!
//! A device brackets a finger scroll with `.scrollGesture` phases and then sends the momentum it
//! computed itself, because AppKit expects the coast from the trackpad. Linux applications coast
//! by themselves when a finger scroll ends (GTK, Firefox, Chromium: measured, a finger scroll's
//! end made GTK 4 coast), so here the finger's deltas go as a finger scroll, its end as the
//! scroll's finish, and the device's momentum is not sent: each application coasts with its own
//! physics, and none coasts twice. Deltas outside a gesture (a wheel, an older device) go as
//! continuous scrolling, which never coasts. A gesture whose end never comes is finished after
//! two quiet seconds, as on the Mac.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sill_protocol::messages::{InputEvent, PointerAction, ScrollPhase};
use tokio::sync::mpsc;

use crate::keys::{self, CommandKey, Device, KeyAction, Keyboard, TextEntry};
use crate::session::Shared;

/// Evdev button codes.
pub mod button {
    /// The left button.
    pub const LEFT: i32 = 0x110;
    /// The right button.
    pub const RIGHT: i32 = 0x111;
}

/// `NotifyPointerAxis` flags (Mutter's `MetaRemoteDesktopNotifyAxisFlags`).
pub mod axis {
    /// The end of a finger scroll: the application may coast.
    pub const FINISH: u32 = 1;
    /// A wheel.
    pub const SOURCE_WHEEL: u32 = 2;
    /// A finger on a touchpad.
    pub const SOURCE_FINGER: u32 = 4;
    /// Continuous scrolling that never coasts.
    pub const SOURCE_CONTINUOUS: u32 = 8;
}

/// One thing to do on the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// Move the pointer to `x`, `y` in the stream's pixels.
    Motion {
        /// Pixels from the left.
        x: f64,
        /// Pixels from the top.
        y: f64,
    },
    /// Move the pointer by `dx`, `dy` logical pixels.
    Nudge {
        /// Right.
        dx: f64,
        /// Down.
        dy: f64,
    },
    /// Press or release a button ([`button`]).
    Button {
        /// The evdev code.
        code: i32,
        /// Down or up.
        down: bool,
    },
    /// Scroll by `dx`, `dy` logical pixels (positive: toward the end of the document, so the
    /// content moves up or left) with [`axis`] flags.
    Axis {
        /// Horizontal.
        dx: f64,
        /// Vertical.
        dy: f64,
        /// Source and finish flags.
        flags: u32,
    },
    /// A key.
    Key(KeyAction),
}

/// Where actions go: the platform's injector for the running stream (Mutter's session on GNOME).
pub trait InputSink: Send + Sync {
    /// Applies `actions` in order.
    fn apply(&self, actions: Vec<Action>) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + '_>>;

    /// How it takes typed text with no key ([`TextEntry`]; GNOME's Unicode entry by default).
    fn text_entry(&self) -> TextEntry {
        TextEntry::UnicodeEntry
    }
}

/// The geometry input lands in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// The stream's size in pixels.
    pub width: u32,
    /// The stream's size in pixels.
    pub height: u32,
    /// Stream pixels per logical pixel (2 on a monitor at 200 %).
    pub scale: f64,
    /// Where the stream's top left is in the pixels the desktop takes positions in (a window's
    /// frame inside Mutter's larger picture of it); `(0, 0)` for a monitor.
    pub origin: (u32, u32),
}

/// A gesture whose end never comes is finished after this long with no traffic.
const GESTURE_IDLE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Scroll {
    /// Bare deltas.
    Idle,
    /// Fingers down; `moved` once a delta went out.
    Gesture { moved: bool },
    /// The device's coast, which is not sent (the application coasts).
    Momentum,
}

/// The pointer as the devices left it.
#[derive(Debug)]
pub struct Pointer {
    geometry: Geometry,
    last: Option<(f64, f64)>,
    left: Option<Device>,
    right: Option<Device>,
    scroll: Scroll,
    last_scroll: Instant,
}

impl Pointer {
    /// The stream's new size; what is down stays down.
    pub fn resize(&mut self, geometry: Geometry) {
        self.geometry = geometry;
        self.last = None; // the next motion is sent even if it lands on the old pixel
    }

    /// A pointer with nothing down in `geometry`.
    pub fn new(geometry: Geometry) -> Pointer {
        Pointer { geometry, last: None, left: None, right: None, scroll: Scroll::Idle, last_scroll: Instant::now() }
    }

    /// Whether a button is down.
    pub fn any_down(&self) -> bool {
        self.left.is_some() || self.right.is_some()
    }

    /// The stream pixel a device's fraction lands on; `None` for a position that is not a number.
    fn place(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let w = f64::from(self.geometry.width.max(1));
        let h = f64::from(self.geometry.height.max(1));
        let (ox, oy) = (f64::from(self.geometry.origin.0), f64::from(self.geometry.origin.1));
        Some(((x * w).clamp(0.0, w - 1.0) + ox, (y * h).clamp(0.0, h - 1.0) + oy))
    }

    fn move_to(&mut self, x: f64, y: f64, out: &mut Vec<Action>) -> bool {
        let Some(p) = self.place(x, y) else { return false };
        if self.last != Some(p) {
            self.last = Some(p);
            out.push(Action::Motion { x: p.0, y: p.1 });
        }
        true
    }

    /// `.pointer(action, x, y)`.
    pub fn pointer(&mut self, action: PointerAction, x: f64, y: f64, device: Device) -> Vec<Action> {
        let mut out = Vec::new();
        if !self.move_to(x, y, &mut out) {
            return out;
        }
        let (slot, code, down) = match action {
            PointerAction::Move => return out,
            PointerAction::LeftDown => (&mut self.left, button::LEFT, true),
            PointerAction::LeftUp => (&mut self.left, button::LEFT, false),
            PointerAction::RightDown => (&mut self.right, button::RIGHT, true),
            PointerAction::RightUp => (&mut self.right, button::RIGHT, false),
        };
        // A down while down (a lost up) or an up while up sends nothing: Mutter counts presses.
        if down != slot.is_some() {
            *slot = down.then_some(device);
            out.push(Action::Button { code, down });
        } else if down {
            *slot = Some(device);
        }
        out
    }

    /// `.scroll(x, y, dx, dy)`: `dx`, `dy` are fractions of the frame the content moves.
    pub fn scroll(&mut self, x: f64, y: f64, dx: f64, dy: f64) -> Vec<Action> {
        let mut out = Vec::new();
        if !dx.is_finite() || !dy.is_finite() || !self.move_to(x, y, &mut out) {
            return out;
        }
        self.last_scroll = Instant::now();
        // The device's sign is the content's motion; Linux's is the view's.
        let g = self.geometry;
        let dx = -dx * f64::from(g.width) / g.scale;
        let dy = -dy * f64::from(g.height) / g.scale;
        let flags = match self.scroll {
            Scroll::Momentum => return out,
            Scroll::Gesture { .. } => {
                self.scroll = Scroll::Gesture { moved: true };
                axis::SOURCE_FINGER
            }
            Scroll::Idle => axis::SOURCE_CONTINUOUS,
        };
        out.push(Action::Axis { dx, dy, flags });
        out
    }

    /// `.scrollGesture(phase, x, y)`.
    pub fn scroll_gesture(&mut self, phase: ScrollPhase, x: f64, y: f64) -> Vec<Action> {
        let mut out = Vec::new();
        self.move_to(x, y, &mut out);
        self.last_scroll = Instant::now();
        match phase {
            ScrollPhase::Began => {
                self.finish(&mut out);
                self.scroll = Scroll::Gesture { moved: false };
            }
            ScrollPhase::Ended => {
                self.finish(&mut out);
                self.scroll = Scroll::Idle;
            }
            ScrollPhase::MomentumBegan => {
                self.finish(&mut out);
                self.scroll = Scroll::Momentum;
            }
            ScrollPhase::MomentumEnded => self.scroll = Scroll::Idle,
        }
        out
    }

    /// Ends a finger scroll that moved.
    fn finish(&mut self, out: &mut Vec<Action>) {
        if self.scroll == (Scroll::Gesture { moved: true }) {
            out.push(Action::Axis { dx: 0.0, dy: 0.0, flags: axis::SOURCE_FINGER | axis::FINISH });
            self.scroll = Scroll::Gesture { moved: false };
        }
    }

    /// Called now and then: finishes a gesture that went quiet, or forgets a coast that did.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if self.scroll != Scroll::Idle && now.duration_since(self.last_scroll) >= GESTURE_IDLE {
            self.finish(&mut out);
            if self.scroll == Scroll::Momentum {
                self.scroll = Scroll::Idle;
            }
        }
        out
    }

    /// A device left: the ups of the buttons it holds.
    pub fn release(&mut self, device: Device) -> Vec<Action> {
        let mut out = Vec::new();
        for (slot, code) in [(&mut self.left, button::LEFT), (&mut self.right, button::RIGHT)] {
            if *slot == Some(device) {
                *slot = None;
                out.push(Action::Button { code, down: false });
            }
        }
        out
    }
}

// MARK: The task

/// A device whose keys are down and who has not been heard from for this long has them let go:
/// a held key repeats in the application until its up comes, and a stalled link must not type
/// on. A device pings four times a second.
const SILENCE: Duration = Duration::from_secs(1);

/// How often the task checks for silence and quiet gestures.
const TICK: Duration = Duration::from_millis(250);

enum Command {
    Event { device: Device, shared: Arc<Shared>, event: InputEvent },
    Left(Device),
    Target(Option<(Arc<dyn InputSink>, Geometry)>),
    Resize(Geometry),
    CommandKey(CommandKey),
}

/// The coordinator's handle on the input task.
#[derive(Clone)]
pub struct InputHandle {
    tx: mpsc::Sender<Command>,
}

impl std::fmt::Debug for InputHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InputHandle")
    }
}

/// How long input waits after the warm-up (100 ms was enough in every measurement).
const WARM_UP_SETTLE: Duration = Duration::from_millis(150);

/// Queued input waiting for Mutter; past it, input is dropped (Mutter is stuck).
const QUEUE: usize = 1024;

impl InputHandle {
    fn send(&self, command: Command) {
        if self.tx.try_send(command).is_err() {
            tracing::warn!("input dropped: the desktop is not taking input");
        }
    }

    /// A device's input.
    pub fn event(&self, device: Device, shared: Arc<Shared>, event: InputEvent) {
        self.send(Command::Event { device, shared, event });
    }

    /// A device left: what it holds goes up.
    pub fn left(&self, device: Device) {
        self.let_go(device);
    }

    /// What `device` holds goes up, and a held key stops repeating: it left, or the lock no
    /// longer lets it type ([`crate::lock::takes_input`]).
    pub fn let_go(&self, device: Device) {
        self.send(Command::Left(device));
    }

    /// Where input lands from now on (`None`: nothing streams, input is dropped).
    pub fn target(&self, target: Option<(Arc<dyn InputSink>, Geometry)>) {
        self.send(Command::Target(target));
    }

    /// The same stream at a new size (a streamed window was resized): positions map to the new
    /// size, and what is held stays held.
    pub fn resize(&self, geometry: Geometry) {
        self.send(Command::Resize(geometry));
    }

    /// What ⌘ maps to.
    pub fn command_key(&self, command: CommandKey) {
        self.send(Command::CommandKey(command));
    }
}

/// Starts the input task.
pub fn spawn(command: CommandKey) -> InputHandle {
    let (tx, rx) = mpsc::channel(QUEUE);
    tokio::spawn(run(rx, command));
    InputHandle { tx }
}

struct Target {
    sink: Arc<dyn InputSink>,
    pointer: Pointer,
}

async fn run(mut rx: mpsc::Receiver<Command>, command: CommandKey) {
    let mut keyboard = Keyboard::new(command);
    let mut target: Option<Target> = None;
    let mut devices: HashMap<Device, Arc<Shared>> = HashMap::new();
    // Set when the actions about to go are the warm-up, after which input waits a moment.
    let mut settle = false;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let actions = tokio::select! {
            command = rx.recv() => match command {
                None => return,
                Some(Command::Event { device, shared, event }) => {
                    devices.insert(device, shared);
                    let Some(t) = target.as_mut() else { continue };
                    translate(&mut keyboard, &mut t.pointer, device, event)
                }
                Some(Command::Left(device)) => {
                    devices.remove(&device);
                    let mut out: Vec<Action> = keyboard.release(device).into_iter().map(Action::Key).collect();
                    if let Some(t) = target.as_mut() {
                        out.extend(t.pointer.release(device));
                    }
                    out
                }
                Some(Command::Target(next)) => {
                    // A new Mutter session has new virtual devices with nothing down.
                    keyboard.reset();
                    if let Some((sink, _)) = &next {
                        keyboard.set_text_entry(sink.text_entry());
                    }
                    target = next.map(|(sink, geometry)| Target { sink, pointer: Pointer::new(geometry) });
                    settle = target.is_some();
                    warm_up()
                }
                Some(Command::Resize(geometry)) => {
                    if let Some(target) = target.as_mut() {
                        target.pointer.resize(geometry);
                    }
                    continue;
                }
                Some(Command::CommandKey(c)) => {
                    keyboard.set_command_key(c);
                    continue;
                }
            },
            _ = tick.tick() => {
                let mut out = Vec::new();
                for device in keyboard.holders() {
                    if devices.get(&device).is_some_and(|s| s.silent_for() >= SILENCE) {
                        tracing::info!("session {device}: silent with keys down; they go up");
                        out.extend(keyboard.release(device).into_iter().map(Action::Key));
                    }
                }
                if let Some(t) = target.as_mut() {
                    out.extend(t.pointer.tick(Instant::now()));
                }
                out
            }
        };
        if actions.is_empty() {
            continue;
        }
        if let Some(t) = &target {
            tracing::trace!("input: {actions:?}");
            if let Err(e) = t.sink.apply(actions).await {
                tracing::debug!("input not applied: {e:#}");
            }
        }
        if std::mem::take(&mut settle) {
            tokio::time::sleep(WARM_UP_SETTLE).await; // input meanwhile waits in the queue
        }
    }
}

/// What makes a new session's virtual devices, changing nothing.
///
/// Mutter makes a remote desktop session's virtual keyboard and pointer at their first events,
/// and events that come while it does are lost (measured in a headless GNOME Shell: the first key
/// typed vanished; a click as the first pointer event, or right after the keyboard's first event,
/// never arrived). A Shift tap and a pointer nudge there and back make both, and input waits
/// [`WARM_UP_SETTLE`] after them.
fn warm_up() -> Vec<Action> {
    vec![
        Action::Key(KeyAction::Key { code: keys::code::LEFT_SHIFT, down: true }),
        Action::Key(KeyAction::Key { code: keys::code::LEFT_SHIFT, down: false }),
        Action::Nudge { dx: 1.0, dy: 0.0 },
        Action::Nudge { dx: -1.0, dy: 0.0 },
    ]
}

fn translate(keyboard: &mut Keyboard, pointer: &mut Pointer, device: Device, event: InputEvent) -> Vec<Action> {
    match event {
        InputEvent::Pointer { action, x, y } => pointer.pointer(action, x, y, device),
        InputEvent::Scroll { x, y, dx, dy } => pointer.scroll(x, y, dx, dy),
        InputEvent::ScrollGesture { phase, x, y } => pointer.scroll_gesture(phase, x, y),
        InputEvent::Text { text } => keyboard.text(&text, device).into_iter().map(Action::Key).collect(),
        InputEvent::Key { hid_usage, down, modifiers } => {
            keyboard.key(hid_usage, down, modifiers, device).into_iter().map(Action::Key).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pointer() -> Pointer {
        Pointer::new(Geometry { width: 2560, height: 1600, scale: 2.0, origin: (0, 0) })
    }

    #[test]
    fn positions_are_fractions_of_the_frame_held_to_the_last_pixel() {
        let mut p = pointer();
        assert_eq!(p.pointer(PointerAction::Move, 0.5, 0.25, 1), [Action::Motion { x: 1280.0, y: 400.0 }]);
        assert_eq!(p.pointer(PointerAction::Move, 0.5, 0.25, 1), [], "no move to where it is");
        assert_eq!(p.pointer(PointerAction::Move, 1.0, 1.5, 1), [Action::Motion { x: 2559.0, y: 1599.0 }]);
        assert_eq!(p.pointer(PointerAction::Move, f64::NAN, 0.0, 1), []);
    }

    #[test]
    fn a_resized_stream_maps_to_its_new_size_and_keeps_a_held_button() {
        let mut p = pointer();
        p.pointer(PointerAction::LeftDown, 0.5, 0.5, 1);
        p.resize(Geometry { width: 1000, height: 500, scale: 1.0, origin: (14, 12) });
        assert_eq!(
            p.pointer(PointerAction::Move, 0.5, 0.5, 1),
            [Action::Motion { x: 514.0, y: 262.0 }],
            "a window's frame starts past its shadows"
        );
        assert_eq!(
            p.pointer(PointerAction::LeftUp, 0.5, 0.5, 1),
            [Action::Button { code: button::LEFT, down: false }],
            "the drag ends with its up"
        );
    }

    #[test]
    fn buttons_go_down_once_and_up_on_leaving() {
        let mut p = pointer();
        let down = p.pointer(PointerAction::LeftDown, 0.0, 0.0, 1);
        assert_eq!(down, [Action::Motion { x: 0.0, y: 0.0 }, Action::Button { code: button::LEFT, down: true }]);
        assert_eq!(p.pointer(PointerAction::LeftDown, 0.0, 0.0, 1), [], "a lost up");
        assert_eq!(p.pointer(PointerAction::RightUp, 0.0, 0.0, 1), [], "never down");
        p.pointer(PointerAction::RightDown, 0.0, 0.0, 2);
        assert_eq!(p.release(1), [Action::Button { code: button::LEFT, down: false }]);
        assert!(p.any_down());
        assert_eq!(p.release(2), [Action::Button { code: button::RIGHT, down: false }]);
    }

    #[test]
    fn a_finger_scroll_finishes_and_the_device_coast_is_not_sent() {
        let mut p = pointer();
        p.pointer(PointerAction::Move, 0.5, 0.5, 1);
        assert_eq!(p.scroll_gesture(ScrollPhase::Began, 0.5, 0.5), []);
        // Content down by a tenth of the frame: the view up by 160 px, 80 logical px.
        assert_eq!(p.scroll(0.5, 0.5, 0.0, 0.1), [Action::Axis { dx: -0.0, dy: -80.0, flags: axis::SOURCE_FINGER }]);
        let finish = Action::Axis { dx: 0.0, dy: 0.0, flags: axis::SOURCE_FINGER | axis::FINISH };
        assert_eq!(p.scroll_gesture(ScrollPhase::Ended, 0.5, 0.5), [finish]);
        assert_eq!(p.scroll_gesture(ScrollPhase::MomentumBegan, 0.5, 0.5), []);
        assert_eq!(p.scroll(0.5, 0.5, 0.0, 0.05), [], "the application coasts");
        assert_eq!(p.scroll_gesture(ScrollPhase::MomentumEnded, 0.5, 0.5), []);
        // Outside a gesture: continuous, never coasting.
        assert_eq!(
            p.scroll(0.5, 0.5, 0.01, 0.0),
            [Action::Axis { dx: -12.8, dy: -0.0, flags: axis::SOURCE_CONTINUOUS }]
        );
        // A gesture that never moved finishes nothing.
        p.scroll_gesture(ScrollPhase::Began, 0.5, 0.5);
        assert_eq!(p.scroll_gesture(ScrollPhase::Ended, 0.5, 0.5), []);
    }

    #[test]
    fn a_quiet_gesture_is_finished() {
        let mut p = pointer();
        p.scroll_gesture(ScrollPhase::Began, 0.5, 0.5);
        p.scroll(0.5, 0.5, 0.0, 0.1);
        assert_eq!(p.tick(Instant::now()), []);
        let later = Instant::now() + GESTURE_IDLE;
        assert_eq!(p.tick(later), [Action::Axis { dx: 0.0, dy: 0.0, flags: axis::SOURCE_FINGER | axis::FINISH }]);
        // Deltas that resume start a new finger scroll.
        assert_eq!(p.scroll(0.5, 0.5, 0.0, 0.1)[0], Action::Axis { dx: -0.0, dy: -80.0, flags: axis::SOURCE_FINGER });
    }
}
