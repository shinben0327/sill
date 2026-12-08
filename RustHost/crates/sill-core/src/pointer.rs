//! The desktop's pointer on the devices (`PointerControl` and `PointerWatch` on the Mac,
//! docs/pointer-visibility-plan.md).
//!
//! A device draws the pointer itself, so it moves with no round trip: the picture is captured
//! without it, its shape goes to devices as kind 14 whenever it changes, and where it is goes as
//! kind 26 to every device but the one moving it. That device draws it where its own input put it.
//!
//! Who moves it is decided from its position alone ([`Control`]): any input (kind 8) hands it to
//! the device that sent it; a read at least [`MIN_MOVE`] from the last position that counted is
//! the desktop's own mouse (or another program warping it), unless it falls within [`SETTLE`]
//! seconds of a device's pointer input, whose own motion lands then. A device that leaves while
//! moving it hands it back to the desktop.
//!
//! The coordinator samples it each [`TICK`], and at the stream's frame rate while it moves over
//! the source and some device is sent it ([`sampler_interval`]); a device is sent a kind 26 only
//! when what it would get changed.
//!
//! Pure: times are seconds on any monotonic clock, positions logical pixels.

use std::collections::HashMap;
use std::time::Duration;

use sill_protocol::messages::{InputEvent, MacPointer};

use crate::session::SessionId;

/// Seconds after a device's pointer input during which a move is taken for that input's own.
pub const SETTLE: f64 = 0.25;
/// Logical pixels from the last position that counted; reads carry fractions of a pixel.
pub const MIN_MOVE: f64 = 0.5;
/// Seconds without a change after which the pointer counts as still.
pub const STILL_AFTER: f64 = 0.1;
/// How often the pointer is sampled while a source streams (the Mac's link tick).
pub const TICK: Duration = Duration::from_millis(30);

/// What the desktop reports of its pointer ([`crate::desktop::Desktop::pointer`]).
#[derive(Debug, Clone, PartialEq)]
pub enum PointerEvent {
    /// It is here now, in the desktop's logical pixels.
    Moved(f64, f64),
    /// Its picture changed.
    Shape(Sprite),
}

/// The pointer's picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Sprite {
    /// PNG at the picture's own pixels.
    pub png: Vec<u8>,
    /// The hotspot in logical pixels from the top left.
    pub hotspot: (f64, f64),
    /// The size in logical pixels.
    pub size: (f64, f64),
}

impl Sprite {
    /// As kind 14 carries it (sizes in points: logical pixels).
    #[allow(clippy::cast_possible_truncation)] // a pointer's few dozen pixels
    pub fn blob(&self) -> Vec<u8> {
        sill_protocol::blobs::encode_cursor_shape(&sill_protocol::blobs::CursorShape {
            hotspot: (self.hotspot.0 as f32, self.hotspot.1 as f32),
            size: (self.size.0 as f32, self.size.1 as f32),
            png: &self.png,
        })
    }
}

/// Who moves the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Controller {
    /// The desktop: its own mouse or trackpad, or a program that warped it.
    Desktop,
    /// The device whose input was read last.
    Device(SessionId),
}

/// Who moves the pointer, judged from its reads and the devices' input.
#[derive(Debug, Clone)]
pub struct Control {
    controller: Controller,
    /// Motion before this may be a device's own: input read and still landing.
    sill_until: f64,
    /// The last position that counted: where a device's motion left the pointer, or the last real
    /// move. `None` until the first read.
    last: Option<(f64, f64)>,
    /// The read before, and when it was taken.
    previous: Option<(f64, f64)>,
    previous_at: f64,
    /// When a read last differed from the one before it.
    changed_at: f64,
}

impl Default for Control {
    fn default() -> Control {
        Control {
            controller: Controller::Desktop,
            sill_until: f64::NEG_INFINITY,
            last: None,
            previous: None,
            previous_at: f64::NEG_INFINITY,
            changed_at: f64::NEG_INFINITY,
        }
    }
}

impl Control {
    /// Who moves it now. At first nobody has driven: the desktop.
    pub fn controller(&self) -> Controller {
        self.controller
    }

    /// A kind 8 read from `device`: it has the pointer now; one that can move the pointer
    /// ([`moves_pointer`]) opens the settle.
    pub fn input_arrived(&mut self, device: SessionId, moves_pointer: bool, now: f64) {
        self.controller = Controller::Device(device);
        if moves_pointer {
            self.sill_until = self.sill_until.max(now + SETTLE);
        }
    }

    /// The host is about to move the pointer itself (not for a device): the settle opens, and
    /// whoever has it keeps it.
    pub fn host_moved(&mut self, now: f64) {
        self.sill_until = self.sill_until.max(now + SETTLE);
    }

    /// One read of the pointer's position. True when the desktop took the pointer with it.
    ///
    /// Within the settle the read becomes the last position that counted, so the settle ends
    /// where the device's motion left it. After it, a read at least [`MIN_MOVE`] from that
    /// position is the desktop's; a smaller one changes nothing, so a slow drag adds up. The first
    /// read, and one more than [`SETTLE`] after the one before, only sets the position: the
    /// pointer was not watched in between.
    pub fn read(&mut self, p: (f64, f64), now: f64) -> bool {
        let watched = now - self.previous_at <= SETTLE;
        if watched && self.previous.is_some_and(|before| before != p) {
            self.changed_at = now;
        }
        self.previous = Some(p);
        self.previous_at = now;
        let Some(from) = self.last.filter(|_| watched) else {
            self.last = Some(p);
            return false;
        };
        if now < self.sill_until {
            self.last = Some(p);
            return false;
        }
        if (p.0 - from.0).hypot(p.1 - from.1) < MIN_MOVE {
            return false;
        }
        self.last = Some(p);
        let handed_over = self.controller != Controller::Desktop;
        self.controller = Controller::Desktop;
        handed_over
    }

    /// A device left; if it was moving the pointer, the desktop has it again.
    pub fn left(&mut self, device: SessionId) {
        if self.controller == Controller::Device(device) {
            self.controller = Controller::Desktop;
        }
    }

    /// Whether it moves, whoever moves it: a read differed from the one before it within
    /// [`STILL_AFTER`].
    pub fn is_moving(&self, now: f64) -> bool {
        now - self.changed_at <= STILL_AFTER
    }
}

/// Whether an input can move the pointer, and so opens the settle: a pointer, scroll or
/// scroll-gesture event. Keys and typed text cannot.
pub fn moves_pointer(event: &InputEvent) -> bool {
    matches!(event, InputEvent::Pointer { .. } | InputEvent::Scroll { .. } | InputEvent::ScrollGesture { .. })
}

/// A rectangle in the desktop's logical pixels: what the streamed picture shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    /// Left.
    pub x: f64,
    /// Top.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// Where `p` is in `area` as kind 26 carries it: fractions rounded to 4 places, and inside when
/// both are at least 0 and below 1, judged before rounding (the far edges are the next monitor's,
/// or past a window). An empty or non-finite area, or a non-finite point, is never inside.
pub fn fraction(p: (f64, f64), area: Area) -> (f64, f64, bool) {
    // As CGRect does: a negative size reaches back from its origin.
    let (x0, width) = if area.width < 0.0 { (area.x + area.width, -area.width) } else { (area.x, area.width) };
    let (y0, height) = if area.height < 0.0 { (area.y + area.height, -area.height) } else { (area.y, area.height) };
    let finite = [x0, y0, width, height, p.0, p.1].iter().all(|v| v.is_finite());
    if !finite || width == 0.0 || height == 0.0 {
        return (0.0, 0.0, false);
    }
    let x = (p.0 - x0) / width;
    let y = (p.1 - y0) / height;
    let inside = (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y);
    (MacPointer::rounded(x), MacPointer::rounded(y), inside)
}

/// One sample: where the pointer is in the source, who moves it, and whether it moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// Kind 26's fractions.
    pub x: f64,
    /// Kind 26's fractions.
    pub y: f64,
    /// Over the source (and for a window, the window on screen).
    pub inside: bool,
    /// Who moves it.
    pub controller: Controller,
    /// It moves ([`Control::is_moving`]).
    pub moving: bool,
}

impl Reading {
    /// The kind 26 for `device`, whose input messages the host has read `seen` of: `None` while it
    /// moves the pointer; x and y only while inside.
    pub fn report(&self, device: SessionId, seen: i64) -> Option<MacPointer> {
        if self.controller == Controller::Device(device) {
            return None;
        }
        Some(if self.inside {
            MacPointer { x: Some(self.x), y: Some(self.y), inside: Some(true), seen: Some(seen) }
        } else {
            MacPointer { inside: Some(false), seen: Some(seen), ..MacPointer::default() }
        })
    }
}

/// How soon to sample after a sample that read this: every frame of the stream while the pointer
/// moves over the source and some device is sent it, when that is sooner than the tick; `None`
/// otherwise (the tick samples). Off the source every device is told the same `inside: false`, so
/// sampling faster there sends nothing.
pub fn sampler_interval(
    moving: bool,
    inside: bool,
    watched: bool,
    frame: Duration,
    tick: Duration,
) -> Option<Duration> {
    (moving && inside && watched && frame < tick).then_some(frame)
}

/// The pointer as the coordinator follows it for its devices: who moves it, where it was last
/// reported, and per device how many inputs were read and what it was last sent.
#[derive(Debug, Default)]
pub struct Feed {
    control: Control,
    position: Option<(f64, f64)>,
    devices: HashMap<SessionId, Sent>,
}

#[derive(Debug, Default)]
struct Sent {
    /// Kind 8 messages read from it.
    seen: i64,
    /// The last kind 26 it was sent.
    last: Option<MacPointer>,
}

/// What a sample sends, and when the next is due.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// A kind 26 for each device whose report changed.
    pub reports: Vec<(SessionId, MacPointer)>,
    /// How soon to sample again.
    pub next: Duration,
}

impl Feed {
    /// A kind 8 from `device` (every one counts toward `seen`, decoded or not); `moves`: it can
    /// move the pointer ([`moves_pointer`]).
    pub fn input(&mut self, device: SessionId, moves: bool, now: f64) {
        self.devices.entry(device).or_default().seen += 1;
        self.control.input_arrived(device, moves, now);
    }

    /// A device left.
    pub fn left(&mut self, device: SessionId) {
        self.devices.remove(&device);
        self.control.left(device);
    }

    /// The desktop reported the pointer here.
    pub fn moved(&mut self, p: (f64, f64)) {
        self.position = Some(p);
    }

    /// A new stream: every device is told where the pointer is again, and the position is read
    /// afresh.
    pub fn restart(&mut self) {
        self.position = None;
        for sent in self.devices.values_mut() {
            sent.last = None;
        }
    }

    /// One sample against `area` (the streamed picture; `on_screen`: for a window, whether it
    /// shows), for `devices` (every one connected), at a stream of one frame per `frame`.
    pub fn sample(&mut self, area: Area, on_screen: bool, devices: &[SessionId], frame: Duration, now: f64) -> Sample {
        let Some(p) = self.position else {
            return Sample { reports: Vec::new(), next: TICK };
        };
        self.control.read(p, now);
        let (x, y, inside) = fraction(p, area);
        let controller = self.control.controller();
        let reading = Reading { x, y, inside: inside && on_screen, controller, moving: self.control.is_moving(now) };
        let watched = devices.iter().any(|d| controller != Controller::Device(*d));
        let mut reports = Vec::new();
        for device in devices {
            let sent = self.devices.entry(*device).or_default();
            let Some(report) = reading.report(*device, sent.seen) else { continue };
            // Only a change of place counts: a new `seen` alone is no news.
            let same = sent.last.is_some_and(|l| MacPointer { seen: report.seen, ..l } == report);
            if !same {
                sent.last = Some(report);
                reports.push((*device, report));
            }
        }
        let next = sampler_interval(reading.moving, reading.inside, watched, frame, TICK).unwrap_or(TICK);
        Sample { reports, next }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: SessionId = 1;
    const B: SessionId = 2;

    #[test]
    fn the_desktop_has_it_at_first_and_a_still_pointer_changes_nothing() {
        let mut c = Control::default();
        assert_eq!(c.controller(), Controller::Desktop);
        assert!(!c.read((100.0, 100.0), 10.0), "the first read hands nothing over");
        assert!(!c.read((100.0, 100.0), 10.03));
        assert!(!c.read((200.0, 100.0), 10.06) && c.controller() == Controller::Desktop, "no hand-over to itself");
    }

    #[test]
    fn a_pointer_input_settles_then_the_desktop_takes_it_from_where_it_was_left() {
        let mut c = Control::default();
        c.read((100.0, 100.0), 0.97);
        c.input_arrived(A, true, 1.0);
        assert_eq!(c.controller(), Controller::Device(A));
        assert!(!c.read((400.0, 100.0), 1.03), "the device's own move within the settle");
        assert!(!c.read((420.0, 110.0), 1.20) && c.controller() == Controller::Device(A));
        assert!(!c.read((420.0, 110.0), 1.25), "the settle over, the pointer where it was left");
        assert!(!c.read((420.3, 110.0), 1.28), "0.3 px from it");
        assert!(!c.read((420.49, 110.0), 1.31));
        assert!(c.read((420.5, 110.0), 1.34), "0.5 px: the desktop's move");
        assert_eq!(c.controller(), Controller::Desktop);
        assert!(!c.read((430.0, 110.0), 1.37), "a hand-over happens once");
    }

    #[test]
    fn the_settle_ends_at_its_edge_and_runs_to_the_latest_end() {
        let mut c = Control::default();
        c.read((0.0, 0.0), 1.99);
        c.input_arrived(A, true, 2.0);
        c.read((0.0, 0.0), 2.01);
        assert!(!c.read((50.0, 0.0), 2.2499) && c.controller() == Controller::Device(A));
        assert!(c.read((60.0, 0.0), 2.25), "at 2.25 the settle is over");

        let mut c = Control::default();
        c.read((0.0, 0.0), 2.99);
        c.input_arrived(A, true, 3.0);
        c.host_moved(3.1);
        c.host_moved(3.0);
        c.read((0.0, 0.0), 3.2);
        assert!(!c.read((40.0, 0.0), 3.3), "a later note extends it");
        assert!(!c.read((45.0, 0.0), 3.34), "an earlier one does not cut it short");
        assert!(c.read((50.0, 0.0), 3.36));
    }

    #[test]
    fn jitter_never_hands_over_and_a_slow_drift_adds_up() {
        let mut c = Control::default();
        c.read((500.0, 300.0), 0.0);
        c.input_arrived(A, false, 0.01);
        let mut any = false;
        for i in 1..=200 {
            let d = if i % 2 == 0 { 0.3 } else { -0.3 };
            any |= c.read((500.0 + d, 300.0 - d), 0.01 + f64::from(i) * 0.03);
        }
        assert!(!any && c.controller() == Controller::Device(A), "±0.3 px for 6 s");

        let mut c = Control::default();
        c.read((100.0, 100.0), 0.0);
        c.input_arrived(A, false, 0.01);
        assert!(!c.read((100.2, 100.0), 0.03));
        assert!(!c.read((100.4, 100.0), 0.06));
        assert!(c.read((100.6, 100.0), 0.09), "0.6 px from where it started");
    }

    #[test]
    fn keys_hand_it_over_without_a_settle() {
        let mut c = Control::default();
        c.read((200.0, 200.0), 0.0);
        let key = InputEvent::Key { hid_usage: 4, down: true, modifiers: 0 };
        c.input_arrived(A, moves_pointer(&key), 0.02);
        assert_eq!(c.controller(), Controller::Device(A));
        assert!(c.read((201.0, 200.0), 0.03), "the desktop's move just after a key is the desktop's");
    }

    #[test]
    fn the_last_device_has_it_and_a_leaving_driver_hands_it_back() {
        let mut c = Control::default();
        c.read((0.0, 0.0), 0.0);
        c.input_arrived(A, false, 0.01);
        c.input_arrived(B, false, 0.02);
        assert_eq!(c.controller(), Controller::Device(B));
        c.left(A);
        assert_eq!(c.controller(), Controller::Device(B), "another device leaving");
        c.left(B);
        assert_eq!(c.controller(), Controller::Desktop);
    }

    #[test]
    fn a_read_after_a_gap_starts_afresh() {
        let mut c = Control::default();
        c.read((100.0, 100.0), 0.0);
        c.input_arrived(A, false, 0.01);
        c.read((100.0, 100.0), 0.03);
        assert!(!c.read((900.0, 500.0), 1.0) && c.controller() == Controller::Device(A));
        assert!(c.read((901.0, 500.0), 1.03), "the next read's move counts from there");

        let mut c = Control::default();
        c.read((0.0, 0.0), 5.0);
        c.input_arrived(A, false, 5.01);
        assert!(c.read((10.0, 0.0), 5.25), "exactly SETTLE after the read before: watched");
        let mut d = Control::default();
        d.read((0.0, 0.0), 5.0);
        d.input_arrived(A, false, 5.01);
        assert!(!d.read((10.0, 0.0), 5.2501), "just after: afresh");
    }

    #[test]
    fn moving_lasts_a_tenth_of_a_second_after_a_change() {
        let mut c = Control::default();
        assert!(!c.is_moving(0.0));
        c.read((0.0, 0.0), 1.0);
        c.read((0.0, 0.0), 1.03);
        assert!(!c.is_moving(1.03), "the same point again");
        c.read((0.1, 0.0), 1.06);
        assert!(c.is_moving(1.06) && c.is_moving(1.159) && !c.is_moving(1.161));
        c.read((310.0, 0.0), 2.0);
        assert!(!c.is_moving(2.0), "a change across a gap is not motion");
    }

    #[test]
    fn pointer_scroll_and_gesture_inputs_move_the_pointer() {
        use sill_protocol::messages::{PointerAction, ScrollPhase};
        assert!(moves_pointer(&InputEvent::Pointer { action: PointerAction::Move, x: 0.25, y: 0.5 }));
        assert!(moves_pointer(&InputEvent::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: 0.1 }));
        assert!(moves_pointer(&InputEvent::ScrollGesture { phase: ScrollPhase::Began, x: 0.5, y: 0.5 }));
        assert!(!moves_pointer(&InputEvent::Text { text: "a".into() }));
        assert!(!moves_pointer(&InputEvent::Key { hid_usage: 44, down: false, modifiers: 1 << 20 }));
    }

    /// 2,000 runs of random inputs, notes, leaves and reads against the rules' invariants.
    #[test]
    fn random_runs_keep_the_invariants() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        #[allow(clippy::cast_precision_loss)]
        let mut unit = move || (next() >> 11) as f64 / (1u64 << 53) as f64;
        for _ in 0..2_000 {
            let mut c = Control::default();
            let (mut t, mut p) = (0.0, (500.0, 500.0));
            let mut settle_end = f64::NEG_INFINITY;
            for _ in 0..60 {
                t += 0.001 + unit() * 0.4;
                let before = c.controller();
                let pick = unit();
                if pick < 0.2 {
                    let who = if unit() < 0.5 { A } else { B };
                    let moves = unit() < 0.5;
                    c.input_arrived(who, moves, t);
                    if moves {
                        settle_end = settle_end.max(t + SETTLE);
                    }
                    assert_eq!(c.controller(), Controller::Device(who));
                } else if pick < 0.3 {
                    c.host_moved(t);
                    settle_end = settle_end.max(t + SETTLE);
                    assert_eq!(c.controller(), before);
                } else if pick < 0.4 {
                    let who = if unit() < 0.5 { A } else { B };
                    c.left(who);
                    let want = if before == Controller::Device(who) { Controller::Desktop } else { before };
                    assert_eq!(c.controller(), want);
                } else {
                    p = if unit() < 0.125 {
                        (unit() * 3000.0, unit() * 2000.0)
                    } else {
                        (p.0 + unit() * 3.0 - 1.5, p.1 + unit() * 3.0 - 1.5)
                    };
                    let handed = c.read(p, t);
                    if t < settle_end {
                        assert!(!handed && c.controller() == before, "a read inside the settle");
                    }
                    assert_eq!(handed, before != Controller::Desktop && c.controller() == Controller::Desktop);
                    if !handed {
                        assert_eq!(c.controller(), before);
                    }
                }
            }
        }
    }

    fn frac(p: (f64, f64), area: Area) -> (f64, f64, bool) {
        fraction(p, area)
    }

    #[test]
    fn the_fraction_kind_26_carries() {
        let pattern = Area { x: 0.0, y: 0.0, width: 1512.0, height: 949.0 };
        assert_eq!(frac((756.0, 474.5), pattern), (0.5, 0.5, true));
        assert_eq!(frac((1134.0, 237.25), pattern), (0.75, 0.25, true));
        assert_eq!(frac((-40.0, 474.5), pattern), (-0.0265, 0.5, false));
        assert_eq!(frac((0.0, 0.0), pattern), (0.0, 0.0, true), "the top-left corner is inside");
        assert_eq!(frac((1511.99, 948.99), pattern), (1.0, 1.0, true), "the last column and row, rounded to 1");
        assert_eq!(frac((1512.0, 949.0), pattern), (1.0, 1.0, false), "the far corner is the next monitor's");
        assert_eq!(frac((1512.0, 474.5), pattern), (1.0, 0.5, false));
        assert_eq!(frac((1512.02, 400.0), pattern), (1.0, 0.4215, false), "judged before rounding");
        let window = Area { x: 100.0, y: 200.0, width: 400.0, height: 300.0 };
        assert_eq!(frac((300.0, 350.0), window), (0.5, 0.5, true));
        assert_eq!(frac((50.0, 350.0), window), (-0.125, 0.5, false));
        assert_eq!(frac((504.0, 1.0), pattern), (0.3333, 0.0011, true), "4 places");
        let flipped = Area { x: 1512.0, y: 949.0, width: -1512.0, height: -949.0 };
        assert_eq!(frac((756.0, 474.5), flipped), (0.5, 0.5, true), "negative sizes");
        assert!(!frac((0.0, 0.0), Area { width: 0.0, ..pattern }).2, "empty");
        assert!(!frac((f64::NAN, 10.0), pattern).2 && !frac((10.0, f64::INFINITY), pattern).2);
        assert!(!frac((10.0, 5.0), Area { width: f64::INFINITY, ..pattern }).2, "infinite width");
        let second = Area { x: 1512.0, y: 0.0, width: 1920.0, height: 1080.0 };
        assert_eq!(frac((1512.0, 474.5), second), (0.0, 0.4394, true), "the second monitor's first column");
    }

    #[test]
    fn a_device_is_sent_nothing_while_it_drives_and_no_place_off_the_stream() {
        let over = Reading { x: 0.4213, y: 0.1873, inside: true, controller: Controller::Device(A), moving: false };
        assert_eq!(over.report(A, 5), None, "the driver draws its own");
        assert_eq!(
            over.report(B, 7),
            Some(MacPointer { x: Some(0.4213), y: Some(0.1873), inside: Some(true), seen: Some(7) })
        );
        let off = Reading { inside: false, controller: Controller::Desktop, ..over };
        assert_eq!(off.report(A, 5), Some(MacPointer { inside: Some(false), seen: Some(5), ..MacPointer::default() }));
    }

    #[test]
    fn the_sampler_runs_at_the_frame_rate_only_while_it_moves_over_a_watched_source() {
        let frame = Duration::from_micros(8_333);
        assert_eq!(sampler_interval(true, true, true, frame, TICK), Some(frame));
        assert_eq!(sampler_interval(false, true, true, frame, TICK), None);
        assert_eq!(sampler_interval(true, false, true, frame, TICK), None, "off the source");
        assert_eq!(sampler_interval(true, true, false, frame, TICK), None, "nobody watches");
        assert_eq!(sampler_interval(true, true, true, Duration::from_millis(40), TICK), None, "slower than the tick");
    }

    #[test]
    fn the_feed_tells_each_device_but_the_driver_only_what_changed() {
        let screen = Area { x: 0.0, y: 0.0, width: 1000.0, height: 500.0 };
        let frame = Duration::from_micros(16_667);
        let mut feed = Feed::default();
        assert!(feed.sample(screen, true, &[A, B], frame, 0.0).reports.is_empty(), "no position yet");
        feed.moved((500.0, 250.0));
        let s = feed.sample(screen, true, &[A, B], frame, 0.03);
        let at = |seen| MacPointer { x: Some(0.5), y: Some(0.5), inside: Some(true), seen: Some(seen) };
        assert_eq!(s.reports, [(A, at(0)), (B, at(0))]);
        assert_eq!(s.next, TICK, "still: the tick");
        assert!(feed.sample(screen, true, &[A, B], frame, 0.06).reports.is_empty(), "nothing changed");

        // A drives: it is sent nothing; B sees the pointer move, sampled at the frame rate.
        feed.input(A, true, 0.07);
        feed.moved((600.0, 250.0));
        let s = feed.sample(screen, true, &[A, B], frame, 0.09);
        let b = MacPointer { x: Some(0.6), ..at(0) };
        assert_eq!(s.reports, [(B, b)]);
        assert_eq!(s.next, frame, "moving over a watched source");
        // A alone: nobody watches, so the tick.
        feed.moved((610.0, 250.0));
        assert_eq!(feed.sample(screen, true, &[A], frame, 0.1).next, TICK);

        // The window goes off screen: B is told, without a place.
        let s = feed.sample(screen, false, &[A, B], frame, 0.12);
        assert_eq!(s.reports, [(B, MacPointer { inside: Some(false), seen: Some(0), ..MacPointer::default() })]);

        // After the settle the desktop's mouse moves: A is told too, with its count of inputs.
        feed.sample(screen, true, &[A, B], frame, 0.33);
        feed.moved((700.0, 100.0));
        let s = feed.sample(screen, true, &[A, B], frame, 0.36);
        assert_eq!(s.reports.len(), 2);
        assert_eq!(s.reports[0], (A, MacPointer { x: Some(0.7), y: Some(0.2), inside: Some(true), seen: Some(1) }));

        feed.restart();
        feed.moved((700.0, 100.0));
        assert_eq!(
            feed.sample(screen, true, &[A, B], frame, 0.39).reports.len(),
            2,
            "a new stream tells everyone again"
        );
        feed.left(A);
        assert_eq!(feed.control.controller(), Controller::Desktop);
    }
}
