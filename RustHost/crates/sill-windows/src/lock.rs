//! Whether this Windows session has the screen and is unlocked (`SessionLock` on the Mac, logind
//! and GNOME's shield on Linux), read from Remote Desktop Services' session information
//! (`WTSSessionInfoEx`): its connect state (active: this session is on the console or a live
//! Remote Desktop connection) and its lock flag. Read every [`lock::POLL`] while a device is
//! connected and every [`IDLE_POLL`] otherwise, and at once when a device comes or asks.

use std::sync::Arc;
use std::time::Duration;

use sill_core::host::Host;
use sill_core::lock::{self, Reader, Reading};
use sill_core::session::Event;
use tokio::sync::mpsc;

/// How often the session is read while no device is connected.
pub const IDLE_POLL: Duration = Duration::from_secs(30);

/// What Remote Desktop Services says of this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    /// It could not be read.
    Unreadable,
    /// It was read.
    Read {
        /// `WTSActive`: it has the screen (the console, or a connected Remote Desktop client).
        active: bool,
        /// `SessionFlags`: `WTS_SESSIONSTATE_LOCK` (0), `WTS_SESSIONSTATE_UNLOCK` (1) or unknown (-1).
        flags: i32,
    },
}

/// `SessionFlags` saying the session is locked (from Windows 10 on; Windows 7 had them swapped).
pub const WTS_SESSIONSTATE_LOCK: i32 = 0;

/// The reading a session makes. What cannot be read counts as locked: an unreadable session as off
/// console, an unknown lock flag as locked.
pub fn reading(session: Session) -> Reading {
    match session {
        Session::Unreadable | Session::Read { active: false, .. } => Reading::OffConsole,
        Session::Read { active: true, flags: 1 } => Reading::Unlocked,
        Session::Read { active: true, .. } => Reading::ScreenLocked,
    }
}

#[cfg(windows)]
#[allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds
fn look() -> Session {
    use windows::core::PWSTR;
    use windows::Win32::System::RemoteDesktop::{
        WTSActive, WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW, WTS_CURRENT_SERVER_HANDLE,
        WTS_CURRENT_SESSION,
    };
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: Windows allocates `buffer` (`bytes` long), freed below with WTSFreeMemory.
    let read = unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &raw mut buffer,
            &raw mut bytes,
        )
    };
    if read.is_err() || buffer.is_null() || (bytes as usize) < std::mem::size_of::<WTSINFOEXW>() {
        return Session::Unreadable;
    }
    // SAFETY: Windows wrote a WTSINFOEXW at `buffer`; level 1 is the only level there is.
    let session = unsafe {
        let info = buffer.0.cast::<WTSINFOEXW>().read_unaligned();
        let one = info.Data.WTSInfoExLevel1;
        Session::Read { active: one.SessionState == WTSActive, flags: one.SessionFlags }
    };
    // SAFETY: `buffer` came from WTSQuerySessionInformationW.
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    session
}

#[cfg(not(windows))]
fn look() -> Session {
    Session::Unreadable
}

/// Follows the session for as long as the host runs.
pub async fn run(host: Arc<Host>, events: mpsc::Sender<Event>) {
    let gate = host.gate();
    let mut reader = Reader::default();
    let mut said: Option<Reading> = None;
    loop {
        let session = tokio::task::spawn_blocking(look).await.unwrap_or(Session::Unreadable);
        let (now, settle_at) = reader.observe(Some(reading(session)), std::time::Instant::now());
        if let Some(r) = now {
            let changed = gate.set(r);
            if changed {
                host.changed();
            }
            if said != Some(r) && (said.is_some() || r.locked()) {
                tracing::info!("{}", r.line());
            }
            said = Some(r);
            if changed && events.send(Event::LockChanged).await.is_err() {
                return;
            }
        }
        let poll = if gate.devices() > 0 { lock::POLL } else { IDLE_POLL };
        let settle = async {
            match settle_at {
                Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = gate.devices_changed() => {}
            () = gate.look_asked() => {}
            () = tokio::time::sleep(poll) => {}
            () = settle => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_reads_as_the_mac_reads_its_console() {
        assert_eq!(reading(Session::Read { active: true, flags: 1 }), Reading::Unlocked);
        assert_eq!(reading(Session::Read { active: true, flags: WTS_SESSIONSTATE_LOCK }), Reading::ScreenLocked);
        assert_eq!(reading(Session::Read { active: true, flags: -1 }), Reading::ScreenLocked, "unknown is locked");
        assert_eq!(reading(Session::Read { active: false, flags: 1 }), Reading::OffConsole, "switched away");
        assert_eq!(reading(Session::Unreadable), Reading::OffConsole);
    }
}
