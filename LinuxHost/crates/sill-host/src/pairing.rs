//! The pairing window's rules, as the Mac host's `PairingWindow` and `AskLimits` keep them
//! (docs/remote-access-plan.md §4.6, docs/home-pairing-plan.md §4.7). Pure: no clock (`now` is
//! passed in, from a monotonic clock) and no I/O, so every rule is unit-tested here.
//!
//! - A window is open for 5 minutes, for one device, with a fresh QR secret and 12-digit code.
//! - At most five wrong proofs; after the 1st–4th, the next is taken 1, 2, 4, then 8 s later; the
//!   same source may try once per 5 s. The fifth wrong proof closes the window ("stopped").
//! - Devices may open a window by asking (kind 19 "ask" at the home door) at most three times in
//!   ten minutes; a device whose window was stopped or cancelled is kept quiet for ten minutes, by
//!   key and by address group.

use std::collections::HashMap;

use sill_protocol::identity::Fingerprint;
use sill_protocol::messages::{pair_method, pair_reason};
use sill_protocol::pairing::proof;

/// Seconds a window stays open.
pub const LIFETIME: f64 = 300.0;
/// Wrong proofs a window takes.
pub const MAX_FAILURES: u32 = 5;
/// Seconds between two tries from one source.
pub const SOURCE_SPACING: f64 = 5.0;
/// Seconds before the next try after the 1st, 2nd, 3rd and 4th wrong proof.
pub const SPACING: [f64; 4] = [1.0, 2.0, 4.0, 8.0];

/// Why a window closed (`PairingWindow.CloseReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// A device paired with it.
    Used,
    /// Its time ran out.
    Expired,
    /// Five wrong proofs.
    Stopped,
    /// The person at the host closed it.
    Cancelled,
    /// The device whose ask opened it gave up.
    Withdrawn,
    /// No window was ever opened.
    None,
}

/// Who opened a window by asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAsk {
    /// The asking key.
    pub fingerprint: Fingerprint,
    /// Its address as the log shows it.
    pub source: String,
}

/// An open window.
#[derive(Clone)]
pub struct Open {
    /// The QR path's key.
    pub secret: [u8; 16],
    /// The typed path's 12 digits.
    pub code: String,
    /// The code's PBKDF2 key, once derived (600,000 rounds take a moment, so it is derived off
    /// the event loop and set with [`PairingWindow::set_code_key`]).
    pub code_key: Option<[u8; 32]>,
    /// When it expires.
    pub expires_at: f64,
    /// Wrong proofs so far.
    pub failures: u32,
    /// No proof is taken before this.
    pub next_allowed_at: f64,
    /// The last try per source.
    pub last_attempt_by_source: HashMap<String, f64>,
    /// Set when a device's ask opened it.
    pub by_device: Option<DeviceAsk>,
    /// Whether the remote door takes its proofs (opened by the person at the host, not by an ask).
    pub for_remote: bool,
}

impl std::fmt::Debug for Open {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the secret or the code.
        f.debug_struct("Open")
            .field("expires_at", &self.expires_at)
            .field("failures", &self.failures)
            .field("by_device", &self.by_device.is_some())
            .field("for_remote", &self.for_remote)
            .finish_non_exhaustive()
    }
}

/// What one proof got (`PairingWindow.Verdict`).
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// The proof holds: send this proof_M. The window is now closed (used).
    Accept {
        /// proof_M.
        host_proof: [u8; 32],
    },
    /// A wrong proof; this many tries are left.
    Reject {
        /// Tries left.
        tries_left: u32,
    },
    /// Not now (too soon, or the code's key is not derived yet); nothing counted.
    Busy {
        /// Seconds to wait.
        retry_after: f64,
    },
    /// No window, or it just closed.
    Closed(CloseReason),
}

/// One pairing window (`PairingWindow`).
#[derive(Debug, Clone)]
pub struct PairingWindow {
    state: Result<Open, CloseReason>,
}

impl Default for PairingWindow {
    fn default() -> Self {
        PairingWindow {
            state: Err(CloseReason::None),
        }
    }
}

impl PairingWindow {
    /// The open window, if any.
    pub fn current(&self) -> Option<&Open> {
        self.state.as_ref().ok()
    }

    /// Whether a window is open.
    pub fn is_open(&self) -> bool {
        self.state.is_ok()
    }

    /// Why the window is closed, when it is.
    pub fn close_reason(&self) -> Option<CloseReason> {
        self.state.as_ref().err().copied()
    }

    /// Opens a fresh window, replacing any other.
    pub fn open(&mut self, secret: [u8; 16], code: String, now: f64, by_device: Option<DeviceAsk>) {
        let for_remote = by_device.is_none();
        self.state = Ok(Open {
            secret,
            code,
            code_key: None,
            expires_at: now + LIFETIME,
            failures: 0,
            next_allowed_at: 0.0,
            last_attempt_by_source: HashMap::new(),
            by_device,
            for_remote,
        });
    }

    /// Sets the code's derived key, ignored if the window has moved on to another code.
    pub fn set_code_key(&mut self, key: [u8; 32], code: &str) {
        if let Ok(open) = &mut self.state {
            if open.code == code {
                open.code_key = Some(key);
            }
        }
    }

    /// Closes the window for `reason` (no-op when closed).
    pub fn close(&mut self, reason: CloseReason) {
        if self.state.is_ok() {
            self.state = Err(reason);
        }
    }

    /// Closes it as expired when its time is up; whether it did.
    pub fn expire_if_due(&mut self, now: f64) -> bool {
        if matches!(&self.state, Ok(open) if now >= open.expires_at) {
            self.state = Err(CloseReason::Expired);
            return true;
        }
        false
    }

    /// Judges one proof. `device` and `host` are the fingerprints of the TLS session it came on,
    /// never anything the message says; `source` is the connection's address.
    pub fn try_proof(
        &mut self,
        method: &str,
        proof_bytes: &[u8],
        device: &Fingerprint,
        host: &Fingerprint,
        source: &str,
        now: f64,
    ) -> Verdict {
        let open = match &mut self.state {
            Ok(open) => open,
            Err(reason) => return Verdict::Closed(*reason),
        };
        if now >= open.expires_at {
            self.state = Err(CloseReason::Expired);
            return Verdict::Closed(CloseReason::Expired);
        }
        if now < open.next_allowed_at {
            return Verdict::Busy {
                retry_after: open.next_allowed_at - now,
            };
        }
        if let Some(&last) = open.last_attempt_by_source.get(source) {
            if now - last < SOURCE_SPACING {
                return Verdict::Busy {
                    retry_after: SOURCE_SPACING - (now - last),
                };
            }
        }
        let key: Option<Vec<u8>> = match method {
            pair_method::QR => Some(open.secret.to_vec()),
            pair_method::CODE => match open.code_key {
                Some(k) => Some(k.to_vec()),
                None => return Verdict::Busy { retry_after: 1.0 },
            },
            _ => None, // an unknown method never matches: a wrong proof
        };
        open.last_attempt_by_source.insert(source.to_owned(), now);
        if let Some(key) = key {
            if proof::is_valid_device_proof(proof_bytes, &key, device, host) {
                let host_proof = proof::host_proof(&key, host, device);
                self.state = Err(CloseReason::Used);
                return Verdict::Accept { host_proof };
            }
        }
        open.failures += 1;
        if open.failures >= MAX_FAILURES {
            self.state = Err(CloseReason::Stopped);
            return Verdict::Closed(CloseReason::Stopped);
        }
        let step = (open.failures as usize - 1).min(SPACING.len() - 1);
        open.next_allowed_at = now + SPACING[step];
        Verdict::Reject {
            tries_left: MAX_FAILURES - open.failures,
        }
    }
}

/// Kind 20's reason for a proof turned away by a closed window (`PairingWindow.closedReason`).
pub fn closed_reason(reason: CloseReason, stopped_by_this_proof: bool) -> &'static str {
    match reason {
        CloseReason::Stopped if stopped_by_this_proof => pair_reason::STOPPED,
        CloseReason::Expired => pair_reason::EXPIRED,
        _ => pair_reason::CLOSED,
    }
}

/// How often devices may put a code up by asking (`AskLimits`).
#[derive(Debug, Clone, Default)]
pub struct AskLimits {
    opened_at: Vec<f64>,
    quiet_keys: HashMap<Fingerprint, f64>,
    quiet_sources: HashMap<String, f64>,
}

impl AskLimits {
    /// Seconds a device stays quiet after its window was stopped or cancelled.
    pub const QUIET_FOR: f64 = 600.0;
    /// The span over which device-opened windows are counted.
    pub const SPAN: f64 = 600.0;
    /// Device-opened windows allowed per span.
    pub const MAX_WINDOWS: usize = 3;

    /// The address group a source is kept quiet by: an IPv6 address's /64, else the address.
    pub fn quiet_key(source: &str) -> String {
        let bare = source.split('%').next().unwrap_or(source);
        match bare.parse::<std::net::Ipv6Addr>() {
            Ok(v6) => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
            Err(_) => bare.to_owned(),
        }
    }

    /// Whether the key or the address is quiet now.
    pub fn quiet(&self, fingerprint: &Fingerprint, source: &str, now: f64) -> bool {
        [
            self.quiet_keys.get(fingerprint),
            self.quiet_sources.get(&Self::quiet_key(source)),
        ]
        .into_iter()
        .flatten()
        .any(|&at| now - at < Self::QUIET_FOR)
    }

    /// Device-opened windows within the span.
    pub fn recent_windows(&self, now: f64) -> usize {
        self.opened_at
            .iter()
            .filter(|&&at| now - at < Self::SPAN)
            .count()
    }

    /// A device's ask opened a window.
    pub fn opened(&mut self, now: f64) {
        self.opened_at.retain(|&at| now - at < Self::SPAN);
        self.opened_at.push(now);
    }

    /// A device-opened window was stopped or cancelled: keep its asker quiet.
    pub fn closed_unused(&mut self, fingerprint: Fingerprint, source: &str, now: f64) {
        self.quiet_keys
            .retain(|_, &mut at| now - at < Self::QUIET_FOR);
        self.quiet_sources
            .retain(|_, &mut at| now - at < Self::QUIET_FOR);
        self.quiet_keys.insert(fingerprint, now);
        self.quiet_sources.insert(Self::quiet_key(source), now);
    }
}

/// The ask rule's verdict (`DoorPolicy.Ask`, without the Mac's USB cable case).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// The code is on the host's screen (a new window if `opened`).
    Shown {
        /// Whether this ask opened it.
        opened: bool,
    },
    /// Pair from the host itself (`why`: "this host", "quiet", "often").
    OpenOnHost(&'static str),
    /// The host's screen is locked.
    Locked,
}

/// What the ask rule weighs.
#[derive(Debug, Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct AskFacts {
    /// The host's screen is unlocked.
    pub unlocked: bool,
    /// A window is already open.
    pub window_open: bool,
    /// The ask came from this machine itself.
    pub from_this_host: bool,
    /// The asker is being kept quiet ([`AskLimits::quiet`]).
    pub quiet: bool,
    /// Device-opened windows in the span ([`AskLimits::recent_windows`]).
    pub recent_device_windows: usize,
}

/// The ask rule (`DoorPolicy.ask`).
pub fn ask(facts: AskFacts) -> Ask {
    if !facts.unlocked {
        Ask::Locked
    } else if facts.window_open {
        Ask::Shown { opened: false }
    } else if facts.from_this_host {
        Ask::OpenOnHost("this host")
    } else if facts.quiet {
        Ask::OpenOnHost("quiet")
    } else if facts.recent_device_windows >= AskLimits::MAX_WINDOWS {
        Ask::OpenOnHost("often")
    } else {
        Ask::Shown { opened: true }
    }
}

/// Kind 20's reason for an ask verdict.
pub fn ask_reason(verdict: &Ask) -> &'static str {
    match verdict {
        Ask::Shown { .. } => pair_reason::SHOWN,
        Ask::OpenOnHost(_) => pair_reason::OPEN_ON_MAC,
        Ask::Locked => pair_reason::LOCKED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE: Fingerprint = [1; 32];
    const HOST: Fingerprint = [2; 32];

    fn open_window(now: f64) -> PairingWindow {
        let mut w = PairingWindow::default();
        w.open([0x22; 16], "482913557208".into(), now, None);
        w
    }

    fn good_qr_proof() -> [u8; 32] {
        proof::device_proof(&[0x22; 16], &DEVICE, &HOST)
    }

    #[test]
    fn qr_proof_pairs_once() {
        let mut w = open_window(0.0);
        let verdict = w.try_proof("qr", &good_qr_proof(), &DEVICE, &HOST, "a", 1.0);
        assert_eq!(
            verdict,
            Verdict::Accept {
                host_proof: proof::host_proof(&[0x22; 16], &HOST, &DEVICE)
            }
        );
        assert_eq!(
            w.try_proof("qr", &good_qr_proof(), &DEVICE, &HOST, "a", 10.0),
            Verdict::Closed(CloseReason::Used)
        );
    }

    #[test]
    fn code_needs_its_key_then_pairs() {
        let mut w = open_window(0.0);
        let key = proof::code_key("482913557208", &HOST).unwrap();
        let p = proof::device_proof(&key, &DEVICE, &HOST);
        assert_eq!(
            w.try_proof("code", &p, &DEVICE, &HOST, "a", 1.0),
            Verdict::Busy { retry_after: 1.0 }
        );
        w.set_code_key([9; 32], "000000000000");
        assert!(
            w.current().unwrap().code_key.is_none(),
            "a key for another code is ignored"
        );
        w.set_code_key(key, "482913557208");
        assert!(matches!(
            w.try_proof("code", &p, &DEVICE, &HOST, "a", 2.0),
            Verdict::Accept { .. }
        ));
    }

    #[test]
    fn wrong_proofs_are_spaced_and_stop_at_five() {
        let mut w = open_window(0.0);
        let mut now = 0.0;
        let bad = [0u8; 32];
        for (i, wait) in [1.0, 2.0, 4.0, 8.0].iter().enumerate() {
            let source = format!("s{i}");
            let left = MAX_FAILURES - 1 - u32::try_from(i).unwrap();
            assert_eq!(
                w.try_proof("qr", &bad, &DEVICE, &HOST, &source, now),
                Verdict::Reject { tries_left: left }
            );
            assert!(matches!(
                w.try_proof("qr", &bad, &DEVICE, &HOST, "other", now + wait - 0.5),
                Verdict::Busy { .. }
            ));
            now += wait;
        }
        assert_eq!(
            w.try_proof("qr", &bad, &DEVICE, &HOST, "s9", now),
            Verdict::Closed(CloseReason::Stopped)
        );
        assert_eq!(closed_reason(CloseReason::Stopped, true), "stopped");
        assert_eq!(closed_reason(CloseReason::Stopped, false), "closed");
    }

    #[test]
    fn same_source_waits_five_seconds_and_unknown_methods_count() {
        let mut w = open_window(0.0);
        assert_eq!(
            w.try_proof("future", &good_qr_proof(), &DEVICE, &HOST, "a", 0.0),
            Verdict::Reject { tries_left: 4 }
        );
        assert!(
            matches!(w.try_proof("qr", &good_qr_proof(), &DEVICE, &HOST, "a", 3.0), Verdict::Busy { retry_after } if (retry_after - 2.0).abs() < 1e-9)
        );
        assert!(matches!(
            w.try_proof("qr", &good_qr_proof(), &DEVICE, &HOST, "a", 5.0),
            Verdict::Accept { .. }
        ));
    }

    #[test]
    fn a_relay_key_does_not_pair() {
        let mut w = open_window(0.0);
        let relay: Fingerprint = [7; 32];
        assert_eq!(
            w.try_proof("qr", &good_qr_proof(), &DEVICE, &relay, "a", 0.0),
            Verdict::Reject { tries_left: 4 }
        );
    }

    #[test]
    fn expiry() {
        let mut w = open_window(0.0);
        assert!(!w.expire_if_due(299.0));
        assert_eq!(
            w.try_proof("qr", &good_qr_proof(), &DEVICE, &HOST, "a", 300.0),
            Verdict::Closed(CloseReason::Expired)
        );
        assert_eq!(closed_reason(CloseReason::Expired, false), "expired");
    }

    #[test]
    fn ask_rule_and_limits() {
        let mut limits = AskLimits::default();
        let unlocked = AskFacts {
            unlocked: true,
            ..AskFacts::default()
        };
        assert_eq!(ask(AskFacts::default()), Ask::Locked);
        assert_eq!(
            ask(AskFacts {
                window_open: true,
                recent_device_windows: 9,
                ..unlocked
            }),
            Ask::Shown { opened: false }
        );
        assert_eq!(
            ask(AskFacts {
                from_this_host: true,
                ..unlocked
            }),
            Ask::OpenOnHost("this host")
        );
        assert_eq!(
            ask(AskFacts {
                quiet: true,
                ..unlocked
            }),
            Ask::OpenOnHost("quiet")
        );
        assert_eq!(ask(unlocked), Ask::Shown { opened: true });
        for t in [0.0, 1.0, 2.0] {
            limits.opened(t);
        }
        assert_eq!(
            ask(AskFacts {
                recent_device_windows: limits.recent_windows(3.0),
                ..unlocked
            }),
            Ask::OpenOnHost("often")
        );
        assert_eq!(limits.recent_windows(600.5), 2);
        limits.closed_unused(DEVICE, "fd00:1:2:3::5%eth0", 10.0);
        assert!(limits.quiet(&[9; 32], "fd00:1:2:3::99", 20.0), "same /64");
        assert!(limits.quiet(&DEVICE, "10.0.0.1", 20.0), "same key");
        assert!(!limits.quiet(&DEVICE, "10.0.0.1", 611.0));
        assert_eq!(ask_reason(&Ask::Shown { opened: true }), "shown");
    }
}
