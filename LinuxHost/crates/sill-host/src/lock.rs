//! A locked screen shows nothing of itself (`LockPolicy` on the Mac, docs/locked-mac-plan.md): what
//! the witnesses say of this session's screen, how they make one reading, and what each reading
//! lets devices see and do. Pure, but for [`Gate`], the reading shared with every session.
//!
//! - **Three readings** ([`Reading`]): unlocked; this session's screen locked (on the console, the
//!   lock screen up); off console (another user's session, the login screen, or no session on the
//!   seat). An unknown counts as locked: a witness not read yet, or one that cannot be read.
//! - **The witnesses** ([`Witnesses`]; read by [`crate::console`]), any one saying locked wins:
//!   logind's graphical session for this user (`Active`: on the console; `LockedHint`: GNOME Shell
//!   says its lock screen is up), GNOME's `org.gnome.ScreenSaver` (`GetActive`: the shield is up,
//!   locked or about to be), and for tests a file that can only make it stricter.
//! - **The effective reading** ([`Reader`]): a lock, and a change between the two locked readings,
//!   at once; an unlock once every witness has said unlocked for [`SETTLE`]. The first reading with
//!   every witness read is taken as it is.
//! - **What each reading allows** ([`allowed`]): unlocked, everything; locked, nothing but a
//!   placeholder that says so ([`Reading::placeholder_words`]), and no input. The Mac streams its lock
//!   screen instead, where a paired device types the password; GNOME Shell cannot be captured
//!   there ([`LOCK_SCREEN_STREAMS`]).
//! - **What leaves the host** ([`withheld`]): while locked no picture but the placeholder, no
//!   thumbnail, icon, app list, sound, clipboard, pointer or pointer shape.
//! - **A device's requests** ([`decide`]), judged by the stricter of the reading at their arrival
//!   and now, so nothing sent while locked acts after the unlock.
//! - **What devices are shown** ([`list`]): the window list without windows, saying `locked` and,
//!   off console, `offConsole`; a device covers its picture and says why.
//!
//! Unlocked, nothing is changed: the list is the one given, every request is taken, nothing is
//! withheld. The Mac's off-console view (a switch to show this session to look at while another
//! user has the screen) is not offered here.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sill_protocol::framing::Kind;
use sill_protocol::messages::{StreamSource, WindowList};
use tokio::sync::Notify;

/// What this session's screen is, in the order of what each keeps from the devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reading {
    /// This session is on the console and its screen is unlocked.
    Unlocked = 0,
    /// This session is on the console with its lock screen up.
    ScreenLocked = 1,
    /// Another user's session, the login screen, or no session at all is on the console.
    OffConsole = 2,
}

impl Reading {
    /// Anything but unlocked.
    pub fn locked(self) -> bool {
        self != Reading::Unlocked
    }

    /// The more restrictive of two readings: a device's request is judged by the reading at its
    /// arrival and the reading now.
    #[must_use]
    pub fn restrictive(self, other: Reading) -> Reading {
        self.max(other)
    }

    /// The host's line when the reading becomes this one.
    pub fn line(self) -> &'static str {
        match self {
            Reading::Unlocked => "Unlocked: this computer's screen is unlocked; devices see its windows again.",
            Reading::ScreenLocked => {
                "Locked: this computer's screen is locked; devices see none of it, and nothing they send is \
                 posted, until it is unlocked here."
            }
            Reading::OffConsole => {
                "Locked: another user, or the login screen, is on this computer's screen; devices see none of this \
                 session, and nothing they send is posted, until it is back."
            }
        }
    }

    /// What the placeholder shows while the reading is this one (none unlocked): the device
    /// covers no picture for a locked screen, since a Mac streams its lock screen, so the
    /// placeholder says it itself.
    pub fn placeholder_words(self, name: &str) -> Option<String> {
        match self {
            Reading::Unlocked => None,
            Reading::ScreenLocked => Some(format!("{name} is locked\nUnlock it at the computer to continue")),
            Reading::OffConsole => {
                Some(format!("Another user is on {name}'s screen\nThis session shows again when it is back"))
            }
        }
    }

    fn from_u8(v: u8) -> Reading {
        match v {
            0 => Reading::Unlocked,
            1 => Reading::ScreenLocked,
            _ => Reading::OffConsole,
        }
    }
}

// MARK: The witnesses

/// logind's graphical session for this user (`/org/freedesktop/login1/user/self`'s `Display`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Seat {
    /// Not read yet.
    #[default]
    NotRead,
    /// logind did not answer (in time).
    Unreadable,
    /// This user has no graphical session (logged out at the seat; a host started over SSH).
    NoSession,
    /// The session as logind has it.
    Session {
        /// It is the seat's foreground session: on the console. A fast user switch, or the login
        /// screen, makes it inactive.
        active: bool,
        /// GNOME Shell says its lock screen is up (`SetLockedHint`).
        locked_hint: bool,
    },
}

/// GNOME Shell's screen shield (`org.gnome.ScreenSaver.GetActive`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shield {
    /// Not read yet.
    #[default]
    NotRead,
    /// Nobody answers for `org.gnome.ScreenSaver` (in time): no GNOME Shell, or it is restarting.
    Unreadable,
    /// Up (locked, or blanked and about to lock) or down.
    Up(bool),
}

/// What the witnesses said at one look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Witnesses {
    /// logind.
    pub seat: Seat,
    /// GNOME Shell.
    pub shield: Shield,
    /// TEST ONLY: `SILL_TEST_LOCKED_FILE`'s reading ([`file_reading`]); it can only make the
    /// reading stricter, never unlock.
    pub test: Option<Reading>,
}

impl Witnesses {
    /// The reading they make, `None` until every witness has been read. A witness that cannot be
    /// read counts as locked: logind's as off console (nothing says this session has the screen),
    /// the shield's as the screen locked.
    pub fn reading(&self) -> Option<Reading> {
        let seat = match self.seat {
            Seat::NotRead => return None,
            Seat::Unreadable | Seat::NoSession | Seat::Session { active: false, .. } => Reading::OffConsole,
            Seat::Session { active: true, locked_hint } => {
                if locked_hint {
                    Reading::ScreenLocked
                } else {
                    Reading::Unlocked
                }
            }
        };
        let shield = match self.shield {
            Shield::NotRead => return None,
            Shield::Unreadable | Shield::Up(true) => Reading::ScreenLocked,
            Shield::Up(false) => Reading::Unlocked,
        };
        Some(seat.restrictive(shield).restrictive(self.test.unwrap_or(Reading::Unlocked)))
    }
}

/// `SILL_TEST_LOCKED_FILE`'s contents: `1` says the screen is locked, `2` that this session is
/// off console (white space around either); anything else, or no file, says nothing.
pub fn file_reading(contents: Option<&str>) -> Option<Reading> {
    match contents.map(str::trim) {
        Some("1") => Some(Reading::ScreenLocked),
        Some("2") => Some(Reading::OffConsole),
        _ => None,
    }
}

// MARK: The effective reading

/// An unlock counts once every witness has said so for this long. GNOME raises its lock screen
/// at once, but a lock and its unlock can cross (a resume from suspend), and a window shown for
/// that moment would be out: the Mac's settle, kept.
pub const SETTLE: Duration = Duration::from_secs(2);

/// How often the witnesses are read while a device is connected; their signals change the
/// reading at once, this catches a lost signal and the test file.
pub const POLL: Duration = Duration::from_secs(1);

/// The effective reading from the witnesses' ([`Witnesses::reading`]) over time.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reader {
    taken: Option<Reading>,
    unlocked_since: Option<Instant>,
}

impl Reader {
    /// The witnesses said `raw` at `now`: the effective reading (`None` until every witness has
    /// been read), and when to look again for a settle under way.
    pub fn observe(&mut self, raw: Option<Reading>, now: Instant) -> (Option<Reading>, Option<Instant>) {
        let Some(raw) = raw else {
            self.unlocked_since = None;
            return (self.taken, None);
        };
        match self.taken {
            // The first reading is taken as it is: a host that starts unlocked waits for nothing.
            None => {
                self.taken = Some(raw);
                self.unlocked_since = None;
            }
            Some(taken) if raw.locked() || !taken.locked() => {
                self.taken = Some(raw);
                self.unlocked_since = None;
            }
            // Locked, and the witnesses say unlocked: once they have said so for the settle.
            Some(_) => {
                let since = *self.unlocked_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= SETTLE {
                    self.taken = Some(Reading::Unlocked);
                    self.unlocked_since = None;
                } else {
                    return (self.taken, Some(since + SETTLE));
                }
            }
        }
        (self.taken, None)
    }
}

// MARK: What each reading allows

/// Who types at the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Every session.
    Everyone,
    /// Only a paired session: the owner types the password at the lock screen.
    Paired,
    /// Nobody.
    Nobody,
}

/// What a reading lets devices see and do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one switch per thing the table lists
pub struct Allowed {
    /// The Desktop's monitor streams (at a locked screen, the lock screen itself); else the
    /// placeholder, a black still.
    pub display: bool,
    /// Windows: listed, picked, captured, sized, their thumbnails and buttons.
    pub windows: bool,
    /// The installed apps, their icons, and launching them.
    pub apps: bool,
    /// The clipboard, either way.
    pub clipboard: bool,
    /// The desktop's pointer (kind 26) and its shape (kind 14), and reading either.
    pub pointer: bool,
    /// Gestures (kind 28).
    pub gestures: bool,
    /// Who types.
    pub input: Input,
}

/// Whether the lock screen streams while this session's screen is locked, so a device sees it
/// and a paired device types the password there; else the placeholder, and nobody types.
///
/// Off on GNOME, where it cannot be done: GNOME Shell inhibits remote access whenever its session
/// mode does not allow screencasts, which its lock screen (`unlock-dialog`) does not (`main.js`,
/// `_sessionUpdated`, GNOME Shell 50). Mutter then stops every ScreenCast and RemoteDesktop
/// session, this host's included, and refuses new ones until the unlock; only a headless shell is
/// spared. The Mac streams its lock screen (its owner's choice of 2026-10-31). Off console the
/// placeholder streams whatever this says: a capture from this session would show this session,
/// never the other user's screen.
pub const LOCK_SCREEN_STREAMS: bool = false;

/// What `r` allows.
pub fn allowed(r: Reading) -> Allowed {
    match r {
        Reading::Unlocked => Allowed {
            display: true,
            windows: true,
            apps: true,
            clipboard: true,
            pointer: true,
            gestures: true,
            input: Input::Everyone,
        },
        Reading::ScreenLocked => Allowed {
            display: LOCK_SCREEN_STREAMS,
            windows: false,
            apps: false,
            clipboard: false,
            pointer: false,
            gestures: false,
            input: if LOCK_SCREEN_STREAMS { Input::Paired } else { Input::Nobody },
        },
        Reading::OffConsole => Allowed {
            display: false,
            windows: false,
            apps: false,
            clipboard: false,
            pointer: false,
            gestures: false,
            input: Input::Nobody,
        },
    }
}

/// Whether a session's input lands at `r`; `paired`: its key is on the trust list now.
pub fn takes_input(r: Reading, paired: bool) -> bool {
    match allowed(r).input {
        Input::Everyone => true,
        Input::Paired => paired,
        Input::Nobody => false,
    }
}

// MARK: What leaves the host

/// What a frame (kinds 0 and 1) shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    /// The black still that stands for a locked screen.
    Placeholder,
    /// The Desktop's monitor.
    Display,
    /// A window.
    Window,
}

/// Whether a message of `kind` is kept from devices at `r`. `picture` is what a frame or its
/// parameter sets show; `None` where that is not known (a session's writer), where frames are
/// left to the coordinator, which stops a stream the reading does not allow.
pub fn withheld(kind: Kind, picture: Option<Picture>, r: Reading) -> bool {
    if !r.locked() {
        return false;
    }
    match kind {
        Kind::Frame | Kind::ParameterSets => match picture {
            None | Some(Picture::Placeholder) => false,
            Some(Picture::Display) => !allowed(r).display,
            Some(Picture::Window) => true,
        },
        Kind::Thumbnail
        | Kind::AppIcon
        | Kind::AppList
        | Kind::Audio
        | Kind::Clipboard
        | Kind::CursorShape
        | Kind::MacPointer => true,
        _ => false,
    }
}

// MARK: A device's requests

/// What a device asks, as the lock weighs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Kind 6: a window, the Desktop or nothing.
    Pick(StreamSource),
    /// Kind 7.
    Launch,
    /// Kind 15: a window's close, minimize or full-screen button.
    WindowCommand,
    /// Kind 28.
    Gesture,
    /// Kind 32 with text: a device's paste.
    ClipboardText,
    /// Kind 8.
    Input,
    /// Anything else: subscriptions, settings (17), the viewport (9), a keyframe (44), Pair This
    /// Device (21, whose ask answers `locked` by itself), the hello, stats.
    Other,
}

/// Why the lock refused a request, one line each a minute at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// A window picked.
    Pick,
    /// An app launched.
    Launch,
    /// A window's button.
    WindowCommand,
    /// A gesture.
    Gesture,
    /// A device's clipboard text.
    Clipboard,
    /// Input.
    Input,
}

impl Refusal {
    /// What the line says was dropped.
    pub fn words(self) -> &'static str {
        match self {
            Refusal::Pick => "a window picked",
            Refusal::Launch => "an app launched",
            Refusal::WindowCommand => "a window's button",
            Refusal::Gesture => "a gesture",
            Refusal::Clipboard => "a device's clipboard text",
            Refusal::Input => "an input event",
        }
    }
}

/// The lock's answer.
pub type Decision = Result<(), Refusal>;

/// `request` at `r`; `paired`: the session's key is on the trust list now. Locked, a pick of the
/// Desktop (which streams the lock screen or the placeholder) or of nothing is taken; input from
/// whom the reading lets type; the rest of the subscriptions and settings; nothing else.
pub fn decide(request: Request, r: Reading, paired: bool) -> Decision {
    if !r.locked() {
        return Ok(());
    }
    match request {
        Request::Pick(StreamSource::Window { .. }) => Err(Refusal::Pick),
        Request::Pick(_) | Request::Other => Ok(()),
        Request::Launch => Err(Refusal::Launch),
        Request::WindowCommand => Err(Refusal::WindowCommand),
        Request::Gesture => Err(Refusal::Gesture),
        Request::ClipboardText => Err(Refusal::Clipboard),
        Request::Input => {
            if takes_input(r, paired) {
                Ok(())
            } else {
                Err(Refusal::Input)
            }
        }
    }
}

/// `request` judged at the reading it arrived at and at the reading now, the stricter winning:
/// nothing sent while the screen read locked acts after an unlock, and nothing that arrived
/// unlocked acts after a lock.
pub fn decide_at(request: Request, arrived: Reading, now: Reading, paired: bool) -> Decision {
    decide(request, arrived.restrictive(now), paired)
}

// MARK: What devices are shown

/// The window list a device is sent at `r`: locked, no windows, no `clipboard` (a device offers
/// no paste and sends no kind 32), no displays (one stop: no kind 47), `locked` and, off console,
/// `offConsole` (`gestures` stays, as on the Mac: one sent is refused); unlocked, `list` as it is, both left out, so the bytes are what they were.
#[must_use]
pub fn list(mut list: WindowList, r: Reading) -> WindowList {
    if !r.locked() {
        return list;
    }
    list.windows = Vec::new();
    list.clipboard = None;
    list.desktop_displays = None;
    list.desktop_display = None;
    list.desktop_display_names = None;
    list.desktop_virtual = None;
    list.locked = Some(true);
    list.off_console = (r == Reading::OffConsole).then_some(true);
    list
}

/// The placeholder's size in pixels: the monitor's own size in logical pixels (its shape), even,
/// at least 64 on a side; 1280×800 without one.
pub fn placeholder_size(monitor: Option<(f64, f64)>) -> (u32, u32) {
    let Some((w, h)) = monitor.filter(|(w, h)| w.is_finite() && h.is_finite() && *w >= 1.0 && *h >= 1.0) else {
        return (1280, 800);
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 1..=8192
    let side = |v: f64| (v.min(8192.0) as u32 & !1).max(64);
    (side(w), side(h))
}

// MARK: The stream

/// Whether the coordinator acts at `r` although `r` is the reading it last acted on: changes
/// coalesce (a lock and an unlock both before it ran), and what streams does not fit `r` (a
/// window, or the monitor off console, while locked; the placeholder while unlocked).
pub fn reconciles(r: Reading, streams: Option<Picture>) -> bool {
    match streams {
        Some(Picture::Window) => r.locked(),
        Some(Picture::Display) => !allowed(r).display,
        Some(Picture::Placeholder) => !r.locked(),
        None => false,
    }
}

// MARK: The gate

/// The reading every task reads: the coordinator, each session's reader (a request's arrival) and
/// writer (the last word on what leaves), the pairing ask. Set by [`crate::console`] the moment
/// a witness changes it; off console until the witnesses have been read.
#[derive(Debug)]
pub struct Gate {
    reading: AtomicU8,
    devices: AtomicUsize,
    devices_changed: Notify,
    look: Notify,
}

impl Default for Gate {
    fn default() -> Self {
        Gate {
            reading: AtomicU8::new(Reading::OffConsole as u8),
            devices: AtomicUsize::new(0),
            devices_changed: Notify::new(),
            look: Notify::new(),
        }
    }
}

impl Gate {
    /// The reading now.
    pub fn reading(&self) -> Reading {
        Reading::from_u8(self.reading.load(Ordering::SeqCst))
    }

    /// Sets the reading; whether it changed.
    pub fn set(&self, r: Reading) -> bool {
        self.reading.swap(r as u8, Ordering::SeqCst) != r as u8
    }

    /// The devices connected (the coordinator's count); the witnesses are polled while any is.
    pub fn devices(&self) -> usize {
        self.devices.load(Ordering::Relaxed)
    }

    /// The coordinator's count changed.
    pub fn set_devices(&self, n: usize) {
        if self.devices.swap(n, Ordering::Relaxed) != n {
            self.devices_changed.notify_one();
        }
    }

    /// Waits for the count to change.
    pub async fn devices_changed(&self) {
        self.devices_changed.notified().await;
    }

    /// Asks the witnesses to be read now: a stream Mutter ended may be the lock screen coming up.
    pub fn look_now(&self) {
        self.look.notify_one();
    }

    /// Waits for [`Gate::look_now`].
    pub async fn look_asked(&self) {
        self.look.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Seat = Seat::Session { active: true, locked_hint: false };
    const HINTED: Seat = Seat::Session { active: true, locked_hint: true };
    const AWAY: Seat = Seat::Session { active: false, locked_hint: false };

    fn w(seat: Seat, shield: Shield) -> Witnesses {
        Witnesses { seat, shield, test: None }
    }

    #[test]
    fn any_witness_saying_locked_wins_and_an_unknown_counts_as_locked() {
        use Reading::{OffConsole, ScreenLocked, Unlocked};
        assert_eq!(w(ON, Shield::Up(false)).reading(), Some(Unlocked));
        assert_eq!(w(HINTED, Shield::Up(false)).reading(), Some(ScreenLocked));
        assert_eq!(w(ON, Shield::Up(true)).reading(), Some(ScreenLocked), "the shield alone");
        assert_eq!(w(ON, Shield::Unreadable).reading(), Some(ScreenLocked), "no shell to ask");
        assert_eq!(w(AWAY, Shield::Up(false)).reading(), Some(OffConsole), "a fast user switch");
        assert_eq!(w(AWAY, Shield::Up(true)).reading(), Some(OffConsole), "the stricter");
        assert_eq!(w(Seat::NoSession, Shield::Up(false)).reading(), Some(OffConsole));
        assert_eq!(w(Seat::Unreadable, Shield::Up(false)).reading(), Some(OffConsole));
        assert_eq!(w(Seat::NotRead, Shield::Up(false)).reading(), None, "every witness read first");
        assert_eq!(w(ON, Shield::NotRead).reading(), None);
        // Every combination: the reading is never less strict than any witness's.
        let seats = [ON, HINTED, AWAY, Seat::NoSession, Seat::Unreadable];
        let shields = [Shield::Up(false), Shield::Up(true), Shield::Unreadable];
        let tests = [None, Some(Unlocked), Some(ScreenLocked), Some(OffConsole)];
        for seat in seats {
            for shield in shields {
                for test in tests {
                    let r = Witnesses { seat, shield, test }.reading().unwrap();
                    assert!(r >= test.unwrap_or(Unlocked), "the test file only makes it stricter");
                    if seat != ON || shield != Shield::Up(false) {
                        assert!(r.locked(), "{seat:?} {shield:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_test_file_says_locked_or_off_console_or_nothing() {
        assert_eq!(file_reading(Some(" 1\n")), Some(Reading::ScreenLocked));
        assert_eq!(file_reading(Some("2")), Some(Reading::OffConsole));
        assert_eq!(file_reading(Some("0")), None);
        assert_eq!(file_reading(Some("")), None);
        assert_eq!(file_reading(None), None);
    }

    #[test]
    fn a_lock_counts_at_once_an_unlock_after_the_settle() {
        use Reading::{OffConsole, ScreenLocked, Unlocked};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut r = Reader::default();
        assert_eq!(r.observe(None, at(0)), (None, None), "unknown until every witness is read");
        assert_eq!(r.observe(Some(Unlocked), at(10)), (Some(Unlocked), None), "the first taken as it is");
        assert_eq!(r.observe(Some(ScreenLocked), at(20)), (Some(ScreenLocked), None));
        assert_eq!(r.observe(Some(OffConsole), at(30)), (Some(OffConsole), None), "locked to locked at once");
        assert_eq!(r.observe(Some(Unlocked), at(1000)), (Some(OffConsole), Some(at(3000))));
        assert_eq!(r.observe(Some(Unlocked), at(2999)), (Some(OffConsole), Some(at(3000))));
        assert_eq!(r.observe(Some(Unlocked), at(3000)), (Some(Unlocked), None));
        // A flap (unlocked a moment, then locked again) never unlocks.
        r.observe(Some(ScreenLocked), at(4000));
        assert_eq!(r.observe(Some(Unlocked), at(4100)).0, Some(ScreenLocked));
        assert_eq!(r.observe(Some(ScreenLocked), at(5300)), (Some(ScreenLocked), None));
        assert_eq!(r.observe(Some(Unlocked), at(6000)), (Some(ScreenLocked), Some(at(8000))), "the settle again");
        // A witness that goes unread meanwhile starts the settle over.
        assert_eq!(r.observe(None, at(7000)), (Some(ScreenLocked), None));
        assert_eq!(r.observe(Some(Unlocked), at(7500)), (Some(ScreenLocked), Some(at(9500))));
        // Locked first: the first reading is taken as it is.
        let mut r = Reader::default();
        assert_eq!(r.observe(Some(OffConsole), at(0)), (Some(OffConsole), None));
    }

    #[test]
    fn what_each_reading_allows() {
        let unlocked = allowed(Reading::Unlocked);
        assert!(unlocked.display && unlocked.windows && unlocked.apps && unlocked.clipboard);
        assert!(unlocked.pointer && unlocked.gestures && unlocked.input == Input::Everyone);
        let locked = allowed(Reading::ScreenLocked);
        assert_eq!(locked.display, LOCK_SCREEN_STREAMS, "the lock screen streams where it can be captured");
        assert!(!locked.windows && !locked.apps && !locked.clipboard && !locked.pointer && !locked.gestures);
        let at_lock = if LOCK_SCREEN_STREAMS { Input::Paired } else { Input::Nobody };
        assert_eq!(locked.input, at_lock);
        let away = allowed(Reading::OffConsole);
        assert!(!away.display && !away.windows && !away.apps && !away.clipboard && !away.pointer && !away.gestures);
        assert_eq!(away.input, Input::Nobody);
        assert!(takes_input(Reading::Unlocked, false));
        assert_eq!(takes_input(Reading::ScreenLocked, true), LOCK_SCREEN_STREAMS, "the owner, at a lock screen shown");
        assert!(!takes_input(Reading::ScreenLocked, false));
        assert!(!takes_input(Reading::OffConsole, true));
    }

    #[test]
    fn nothing_of_the_desktop_leaves_while_locked_but_the_lock_screen_and_the_placeholder() {
        use Reading::{OffConsole, ScreenLocked, Unlocked};
        let catalog = [Kind::Thumbnail, Kind::AppIcon, Kind::AppList];
        let console = [Kind::Audio, Kind::Clipboard, Kind::CursorShape, Kind::MacPointer];
        let always = [Kind::WindowList, Kind::HostSettings, Kind::MacInfo, Kind::Pong, Kind::Tick, Kind::Goodbye];
        for kind in catalog.iter().chain(&console).chain(&always) {
            assert!(!withheld(*kind, None, Unlocked), "{kind:?} unlocked");
        }
        for r in [ScreenLocked, OffConsole] {
            for kind in catalog.iter().chain(&console) {
                assert!(withheld(*kind, None, r), "{kind:?} at {r:?}");
            }
            for kind in always {
                assert!(!withheld(kind, None, r), "{kind:?} at {r:?}");
            }
            for kind in [Kind::Frame, Kind::ParameterSets] {
                assert!(withheld(kind, Some(Picture::Window), r));
                assert!(!withheld(kind, Some(Picture::Placeholder), r));
            }
        }
        assert_eq!(
            withheld(Kind::Frame, Some(Picture::Display), ScreenLocked),
            !LOCK_SCREEN_STREAMS,
            "the lock screen"
        );
        assert!(withheld(Kind::Frame, Some(Picture::Display), OffConsole), "this session's desktop, off console");
        assert!(!withheld(Kind::Frame, Some(Picture::Window), Unlocked));
    }

    #[test]
    fn requests_while_locked() {
        use Reading::{OffConsole, ScreenLocked, Unlocked};
        let window = Request::Pick(StreamSource::Window { id: 7 });
        for r in [ScreenLocked, OffConsole] {
            assert_eq!(decide(window, r, true), Err(Refusal::Pick));
            assert_eq!(decide(Request::Pick(StreamSource::Desktop {}), r, false), Ok(()));
            assert_eq!(decide(Request::Pick(StreamSource::None {}), r, false), Ok(()));
            assert_eq!(decide(Request::Launch, r, true), Err(Refusal::Launch));
            assert_eq!(decide(Request::WindowCommand, r, true), Err(Refusal::WindowCommand));
            assert_eq!(decide(Request::Gesture, r, true), Err(Refusal::Gesture));
            assert_eq!(decide(Request::ClipboardText, r, true), Err(Refusal::Clipboard));
            assert_eq!(decide(Request::Other, r, false), Ok(()));
            assert_eq!(decide(Request::Input, r, false), Err(Refusal::Input));
        }
        assert_eq!(
            decide(Request::Input, ScreenLocked, true).is_ok(),
            LOCK_SCREEN_STREAMS,
            "the owner types the password"
        );
        assert_eq!(decide(Request::Input, OffConsole, true), Err(Refusal::Input));
        for request in [window, Request::Launch, Request::Gesture, Request::ClipboardText, Request::Input] {
            assert_eq!(decide(request, Unlocked, false), Ok(()));
            // Sent while locked, handled after the unlock; or the other way round.
            assert!(decide_at(request, ScreenLocked, Unlocked, false).is_err(), "{request:?}");
            assert!(decide_at(request, Unlocked, OffConsole, false).is_err(), "{request:?}");
        }
    }

    #[test]
    fn a_locked_list_has_no_windows_and_says_why() {
        let full = WindowList {
            mac_name: "Desk".into(),
            windows: vec![sill_protocol::messages::WindowInfo {
                id: 3,
                title: "Notes".into(),
                app_name: "Text Editor".into(),
                bundle_id: "org.gnome.TextEditor".into(),
                width: 800,
                height: 600,
            }],
            active: StreamSource::Window { id: 3 },
            clipboard: Some(1),
            gestures: Some(1),
            key_repeat: Some(1),
            ..WindowList::default()
        };
        assert_eq!(list(full.clone(), Reading::Unlocked), full, "unlocked, as it is");
        let locked = list(full.clone(), Reading::ScreenLocked);
        assert!(locked.windows.is_empty() && locked.clipboard.is_none());
        assert_eq!((locked.locked, locked.off_console), (Some(true), None));
        assert_eq!((locked.mac_name.as_str(), locked.key_repeat, locked.gestures), ("Desk", Some(1), Some(1)));
        let json = String::from_utf8(sill_protocol::messages::encode(&locked)).unwrap();
        assert!(json.contains("\"locked\":true") && !json.contains("offConsole"), "{json}");
        let away = list(full, Reading::OffConsole);
        assert_eq!((away.locked, away.off_console), (Some(true), Some(true)));
        let json = String::from_utf8(sill_protocol::messages::encode(&away)).unwrap();
        assert!(json.contains("\"offConsole\":true"), "{json}");
    }

    #[test]
    fn what_streams_is_set_right_when_changes_coalesce() {
        use Reading::{OffConsole, ScreenLocked, Unlocked};
        assert!(reconciles(ScreenLocked, Some(Picture::Window)) && reconciles(OffConsole, Some(Picture::Window)));
        assert_eq!(reconciles(ScreenLocked, Some(Picture::Display)), !LOCK_SCREEN_STREAMS, "the lock screen");
        assert!(reconciles(OffConsole, Some(Picture::Display)));
        assert!(reconciles(Unlocked, Some(Picture::Placeholder)));
        assert!(!reconciles(Unlocked, Some(Picture::Window)) && !reconciles(Unlocked, Some(Picture::Display)));
        assert!(!reconciles(OffConsole, Some(Picture::Placeholder)) && !reconciles(OffConsole, None));
    }

    #[test]
    fn the_placeholder_says_why() {
        assert_eq!(Reading::Unlocked.placeholder_words("Desk"), None);
        let locked = Reading::ScreenLocked.placeholder_words("Desk").unwrap();
        let away = Reading::OffConsole.placeholder_words("Desk").unwrap();
        assert!(locked.starts_with("Desk is locked"), "{locked}");
        assert!(away.contains("Another user") && locked != away);
    }

    #[test]
    fn the_placeholder_has_the_monitor_s_shape() {
        assert_eq!(placeholder_size(Some((1707.0, 1067.0))), (1706, 1066));
        assert_eq!(placeholder_size(Some((10.0, 3000.0))), (64, 3000));
        assert_eq!(placeholder_size(Some((f64::NAN, 800.0))), (1280, 800));
        assert_eq!(placeholder_size(None), (1280, 800));
    }

    #[test]
    fn the_gate_starts_off_console_and_says_when_it_changed() {
        let gate = Gate::default();
        assert_eq!(gate.reading(), Reading::OffConsole, "nothing read yet");
        assert!(gate.set(Reading::Unlocked));
        assert!(!gate.set(Reading::Unlocked));
        assert_eq!(gate.reading(), Reading::Unlocked);
        assert!(Reading::OffConsole.line().contains("another user"));
    }
}
