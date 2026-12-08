//! Whether this session's screen is locked, or another user's is on the console (`SessionLock` on
//! the Mac): one task reads the witnesses, makes the effective reading ([`sill_core::lock::Reader`]),
//! sets the [`Gate`](sill_core::lock::Gate) the moment it changes, prints its line, and tells the
//! coordinator ([`Event::LockChanged`]).
//!
//! | Witness | How | Says |
//! |---|---|---|
//! | logind | the system bus: `/org/freedesktop/login1/user/self`'s `Display` session, its `Active` and `LockedHint` | on the console or not; GNOME Shell's lock screen up |
//! | GNOME Shell | the session bus: `org.gnome.ScreenSaver.GetActive` | the screen shield up |
//! | TEST ONLY | the file `SILL_TEST_LOCKED_FILE` names | `1` locked, `2` off console; never unlocks |
//!
//! Each is read afresh at every look, within [`READ_BOUND`] (or [`SLOW_READ_BOUND`] asked again);
//! one that does not answer counts as locked. A look happens at start, at any signal from either (logind's `PropertiesChanged`, the
//! shield's `ActiveChanged`, GNOME Shell coming or going on the bus), when the coordinator asks (a
//! stream Mutter ended: the lock screen stops every capture), when a settle ends, every
//! [`lock::POLL`] while a device is connected (or the test file is named), and every
//! [`IDLE_POLL`] otherwise.
//!
//! The test file can only make the reading stricter, so honouring it in every build gives
//! nothing away: it lets a test (or a person trying the iPhone app's cover) lock the host without
//! locking the desktop.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::SelectAll;
use futures_util::StreamExt as _;
use tokio::sync::mpsc;
use zbus::zvariant::OwnedObjectPath;

use sill_core::host::Host;
use sill_core::lock::{self, Reader, Reading, Seat, Shield, Witnesses};
use sill_core::session::Event;

/// A witness that takes longer than this to answer is asked again, with [`SLOW_READ_BOUND`].
pub const READ_BOUND: Duration = Duration::from_millis(500);
/// A witness that does not answer the second time within this counts as locked. GNOME Shell
/// stalls for a second or more while monitors come and go (a virtual monitor removed): one
/// late answer then is not a lock (2026-12-07, a Virtual Desktop step read as locked).
pub const SLOW_READ_BOUND: Duration = Duration::from_secs(2);
/// How often the witnesses are read with no device connected (their signals do the rest).
pub const IDLE_POLL: Duration = Duration::from_secs(30);

#[zbus::proxy(
    interface = "org.freedesktop.login1.User",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1/user/self"
)]
trait LoginUser {
    /// The user's graphical session: its ID and object path (`""` and `/` without one).
    #[zbus(property)]
    fn display(&self) -> zbus::Result<(String, OwnedObjectPath)>;
}

#[zbus::proxy(interface = "org.freedesktop.login1.Session", default_service = "org.freedesktop.login1")]
trait LoginSession {
    /// The seat's foreground session.
    #[zbus(property)]
    fn active(&self) -> zbus::Result<bool>;
    /// The desktop says its lock screen is up.
    #[zbus(property)]
    fn locked_hint(&self) -> zbus::Result<bool>;
}

#[zbus::proxy(
    interface = "org.gnome.ScreenSaver",
    default_service = "org.gnome.ScreenSaver",
    default_path = "/org/gnome/ScreenSaver"
)]
trait ScreenSaver {
    fn get_active(&self) -> zbus::Result<bool>;
}

/// The two buses and the signals that wake a look.
#[derive(Default)]
struct Buses {
    system: Option<zbus::Connection>,
    session: Option<zbus::Connection>,
    signals: SelectAll<zbus::MessageStream>,
}

impl Buses {
    /// Connects what is not connected, with its signals.
    async fn connect(&mut self) {
        if self.system.is_none() {
            match zbus::Connection::system().await {
                Ok(c) => {
                    let rule = zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender("org.freedesktop.login1")
                        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
                        .and_then(|b| b.member("PropertiesChanged"))
                        .map(zbus::match_rule::Builder::build);
                    self.watch(&c, rule).await;
                    self.system = Some(c);
                }
                Err(e) => tracing::debug!("lock: no system bus: {e}"),
            }
        }
        if self.session.is_none() {
            match zbus::Connection::session().await {
                Ok(c) => {
                    let shield = zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .interface("org.gnome.ScreenSaver")
                        .and_then(|b| b.member("ActiveChanged"))
                        .map(zbus::match_rule::Builder::build);
                    self.watch(&c, shield).await;
                    let owner = zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender("org.freedesktop.DBus")
                        .and_then(|b| b.member("NameOwnerChanged"))
                        .and_then(|b| b.add_arg("org.gnome.ScreenSaver"))
                        .map(zbus::match_rule::Builder::build);
                    self.watch(&c, owner).await;
                    self.session = Some(c);
                }
                Err(e) => tracing::debug!("lock: no session bus: {e}"),
            }
        }
    }

    async fn watch(&mut self, connection: &zbus::Connection, rule: zbus::Result<zbus::MatchRule<'static>>) {
        let stream = match rule {
            Ok(rule) => zbus::MessageStream::for_match_rule(rule, connection, Some(8)).await,
            Err(e) => Err(e),
        };
        match stream {
            Ok(s) => self.signals.push(s),
            // Without the signal the polls still look; a lock is then seen within a poll.
            Err(e) => tracing::warn!("lock: cannot watch a witness's signals ({e}); reading it every second instead"),
        }
    }

    /// Waits for the next signal; a bus that went away is connected again at the next look.
    async fn next_signal(&mut self) {
        if self.signals.is_empty() {
            return std::future::pending().await;
        }
        if !matches!(self.signals.next().await, Some(Ok(_))) {
            tracing::debug!("lock: a bus went away");
            *self = Buses::default();
        }
    }

    /// logind's witness.
    async fn seat(&self) -> Seat {
        let Some(c) = &self.system else { return Seat::Unreadable };
        let read = || async {
            let user = LoginUserProxy::builder(c).cache_properties(zbus::proxy::CacheProperties::No).build().await?;
            let (id, path) = user.display().await?;
            if id.is_empty() || path.as_str() == "/" {
                return Ok::<_, zbus::Error>(Seat::NoSession);
            }
            let session = LoginSessionProxy::builder(c)
                .path(path)?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await?;
            Ok(Seat::Session { active: session.active().await?, locked_hint: session.locked_hint().await? })
        };
        match patiently(read, "logind").await {
            Some(Ok(seat)) => seat,
            Some(Err(e)) => {
                tracing::debug!("lock: logind: {e}");
                Seat::Unreadable
            }
            None => Seat::Unreadable,
        }
    }

    /// GNOME Shell's witness.
    async fn shield(&self) -> Shield {
        let Some(c) = &self.session else { return Shield::Unreadable };
        let read = || async { ScreenSaverProxy::new(c).await?.get_active().await };
        match patiently(read, "org.gnome.ScreenSaver").await {
            Some(Ok(up)) => Shield::Up(up),
            Some(Err(e)) => {
                tracing::debug!("lock: org.gnome.ScreenSaver: {e}");
                Shield::Unreadable
            }
            None => Shield::Unreadable,
        }
    }
}

/// `read`'s answer within [`READ_BOUND`], or within [`SLOW_READ_BOUND`] asked again; `None` when
/// neither came.
async fn patiently<T, F: std::future::Future<Output = T>>(read: impl Fn() -> F, who: &str) -> Option<T> {
    if let Ok(answer) = tokio::time::timeout(READ_BOUND, read()).await {
        return Some(answer);
    }
    tracing::debug!("lock: {who} is slow to answer; asking again");
    tokio::time::timeout(SLOW_READ_BOUND, read()).await.ok()
}

/// Reads every witness once.
async fn look(buses: &Buses, test_file: Option<&PathBuf>) -> Witnesses {
    let (seat, shield) = tokio::join!(buses.seat(), buses.shield());
    let test = test_file.and_then(|f| lock::file_reading(std::fs::read_to_string(f).ok().as_deref()));
    Witnesses { seat, shield, test }
}

/// Follows the witnesses for as long as the host runs.
pub async fn run(host: Arc<Host>, events: mpsc::Sender<Event>) {
    let gate = host.gate();
    let test_file = std::env::var_os("SILL_TEST_LOCKED_FILE").map(PathBuf::from);
    if let Some(f) = &test_file {
        tracing::info!("lock: also reading {} (TEST ONLY: 1 locked, 2 another user)", f.display());
    }
    let mut buses = Buses::default();
    let mut reader = Reader::default();
    let mut said: Option<Reading> = None;
    let mut last: Option<Witnesses> = None;
    loop {
        buses.connect().await;
        let witnesses = look(&buses, test_file.as_ref()).await;
        if last != Some(witnesses) {
            tracing::debug!("lock: {witnesses:?}");
            last = Some(witnesses);
        }
        let (reading, settle_at) = reader.observe(witnesses.reading(), std::time::Instant::now());
        if let Some(r) = reading {
            let changed = gate.set(r);
            if changed {
                host.changed(); // the status menu says it
            }
            // Every change has its line, but the first reading's when it is unlocked.
            if said != Some(r) && (said.is_some() || r.locked()) {
                tracing::info!("{}", r.line());
            }
            said = Some(r);
            if changed && events.send(Event::LockChanged).await.is_err() {
                return;
            }
        }
        let poll = if gate.devices() > 0 || test_file.is_some() { lock::POLL } else { IDLE_POLL };
        let settle = async {
            match settle_at {
                Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = buses.next_signal() => {}
            () = gate.devices_changed() => {}
            () = gate.look_asked() => {}
            () = tokio::time::sleep(poll) => {}
            () = settle => {}
        }
    }
}
