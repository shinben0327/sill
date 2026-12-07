//! The host's shared state: who it is, whom it trusts, its settings, and its pairing window.
//!
//! One [`Host`] is shared (in an `Arc`) by the doors, the sessions and the coordinator. Trust
//! decisions read it under short locks and never across an `.await`. This gathers what the Mac
//! host spreads over `RemoteAccess`, `TrustBox` and `DoorPolicy`.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use anyhow::Result;
use sill_protocol::identity::{base64url, Fingerprint, Identity, MacInfo, SignedMacInfo};
use sill_protocol::messages::{pair_method, pair_reason, PairRequest, PairResult};
use sill_protocol::pairing::{code, proof, random_bytes, PairLink};
use sill_protocol::text;
use tokio::sync::broadcast;

use crate::config::Config;
use crate::origin::Origin;
use crate::pairing::{
    self, Ask, AskFacts, AskLimits, CloseReason, DeviceAsk, PairingWindow, Verdict,
};
use crate::store::{PairedDevice, Store};

/// Which listener a connection came in on (`DoorPolicy.Door`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Door {
    /// Bonjour, an ephemeral port, the local network.
    Home,
    /// The configured port, for VPN addresses.
    Remote,
}

/// Something the person at the host should see. The terminal UI and desktop notifications
/// subscribe ([`Host::subscribe`]).
#[derive(Debug, Clone)]
pub enum HostEvent {
    /// A pairing window opened (or was shown again): show the code and the QR code.
    PairingOffer {
        /// The 12 digits.
        code: String,
        /// The QR code's content.
        url: String,
        /// Seconds the window has left.
        seconds_left: u64,
        /// The device that asked, when one did.
        asked_by: Option<String>,
    },
    /// The window closed.
    PairingClosed(CloseReason),
    /// A wrong code came in.
    PairingWrongCode {
        /// Tries left.
        tries_left: u32,
    },
    /// A device paired.
    Paired {
        /// Its name.
        name: String,
    },
}

#[derive(Debug, Default)]
struct PairingState {
    window: PairingWindow,
    limits: AskLimits,
    asked_by: Option<String>,
}

/// The shared state.
pub struct Host {
    identity: Identity,
    recognition_key: [u8; 32],
    store: Store,
    config: Mutex<Config>,
    devices: Mutex<Vec<PairedDevice>>,
    pairing: Mutex<PairingState>,
    events: broadcast::Sender<HostEvent>,
    started: Instant,
    /// The remote door's port once it listens (`None` while it does not).
    remote_port_listening: Mutex<Option<u16>>,
    /// Tests: judge asks from this machine as a device's (`SILL_TEST_ASK_AS_DEVICE` on the Mac).
    pub asks_from_this_host_allowed: bool,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic elsewhere must not take trust decisions down with it: the data is still sound.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Host {
    /// Loads (or makes) everything from `store`.
    pub fn load(store: Store) -> Result<Arc<Host>> {
        Host::load_with(store, false)
    }

    /// [`Host::load`], with `asks_from_this_host_allowed` set (a test that pairs a device running
    /// on this very machine).
    pub fn load_with(store: Store, asks_from_this_host_allowed: bool) -> Result<Arc<Host>> {
        let identity = store.identity()?;
        let recognition_key = store.recognition_key()?;
        let config = Config::load(&store)?;
        let devices = store.paired_devices()?;
        let (events, _) = broadcast::channel(64);
        Ok(Arc::new(Host {
            identity,
            recognition_key,
            store,
            config: Mutex::new(config),
            devices: Mutex::new(devices),
            pairing: Mutex::new(PairingState::default()),
            events,
            started: Instant::now(),
            remote_port_listening: Mutex::new(None),
            asks_from_this_host_allowed,
        }))
    }

    /// Who this host is.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The Bonjour recognition key.
    pub fn recognition_key(&self) -> &[u8; 32] {
        &self.recognition_key
    }

    /// A copy of the settings.
    pub fn config(&self) -> Config {
        lock(&self.config).clone()
    }

    /// Changes the settings and saves them.
    pub fn update_config(&self, change: impl FnOnce(&mut Config)) -> Result<Config> {
        let mut config = lock(&self.config);
        change(&mut config);
        config.save(&self.store)?;
        Ok(config.clone())
    }

    /// The name devices show.
    pub fn name(&self) -> String {
        lock(&self.config).display_name()
    }

    /// Events for the person at the host.
    pub fn subscribe(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    fn emit(&self, event: HostEvent) {
        let _ = self.events.send(event);
    }

    /// Seconds on a monotonic clock (the pairing window's).
    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Records the remote door's port once it listens.
    pub fn set_remote_port_listening(&self, port: Option<u16>) {
        *lock(&self.remote_port_listening) = port;
    }

    // MARK: Trust

    /// The paired devices.
    pub fn devices(&self) -> Vec<PairedDevice> {
        lock(&self.devices).clone()
    }

    /// The paired device with this key.
    pub fn paired_device(&self, fingerprint: &Fingerprint) -> Option<PairedDevice> {
        lock(&self.devices)
            .iter()
            .find(|d| d.fingerprint_bytes().as_ref() == Some(fingerprint))
            .cloned()
    }

    /// Whether this key is paired.
    pub fn is_paired(&self, fingerprint: &Fingerprint) -> bool {
        self.paired_device(fingerprint).is_some()
    }

    /// Removes a paired device by fingerprint (base64url) or by name; the removed ones.
    pub fn remove_devices(&self, which: &str) -> Result<Vec<PairedDevice>> {
        let mut devices = lock(&self.devices);
        let (gone, kept): (Vec<_>, Vec<_>) = devices
            .iter()
            .cloned()
            .partition(|d| d.fingerprint == which || d.name == which);
        if !gone.is_empty() {
            self.store.save_paired_devices(&kept)?;
            *devices = kept;
        }
        Ok(gone)
    }

    /// Notes that a paired device's session started.
    pub fn session_started(&self, fingerprint: &Fingerprint) {
        let mut devices = lock(&self.devices);
        let key = base64url::encode(fingerprint);
        if let Some(d) = devices.iter_mut().find(|d| d.fingerprint == key) {
            d.last_connected = Some(sill_protocol::framing::now_seconds());
            if let Err(e) = self.store.save_paired_devices(&devices) {
                tracing::warn!("could not save the paired devices: {e:#}");
            }
        }
    }

    /// The TLS handshake's decision (`DoorPolicy.trusts`): `sill/1` for a paired key, and at home
    /// for any key while pairing is not required; `sill-pair/1` always at home, and at the remote
    /// door only while a window the person at the host opened is up.
    pub fn trusts(&self, door: Door, alpn: &[u8], fingerprint: &Fingerprint) -> bool {
        if alpn == sill_protocol::ALPN_SESSION {
            let paired = self.is_paired(fingerprint);
            match door {
                Door::Home => paired || !lock(&self.config).require_pairing,
                Door::Remote => paired && lock(&self.config).remote_access,
            }
        } else if alpn == sill_protocol::ALPN_PAIRING {
            match door {
                Door::Home => true,
                Door::Remote => lock(&self.pairing)
                    .window
                    .current()
                    .is_some_and(|w| w.for_remote),
            }
        } else {
            false
        }
    }

    // MARK: Kind 18

    /// The signed host info for kind 18, issued now.
    pub fn signed_mac_info(
        &self,
        addresses: Vec<sill_protocol::identity::MacAddress>,
    ) -> SignedMacInfo {
        let config = self.config();
        let port = lock(&self.remote_port_listening).unwrap_or(config.remote_port);
        let info = MacInfo {
            v: 1,
            mac_id: self.identity.mac_id(),
            name: config.display_name(),
            issued_at: sill_protocol::framing::now_seconds(),
            remote_access: config.remote_access,
            remote_port: port,
            internet: config.internet,
            addresses,
        };
        SignedMacInfo::sign(&info, &self.identity)
    }

    // MARK: Pairing

    /// Opens a pairing window for the person at the host (or for a device's ask), and starts
    /// deriving the code's key. Returns the code.
    pub fn open_pairing(self: &Arc<Self>, by_device: Option<(DeviceAsk, String)>) -> String {
        let code = code::generate();
        let secret: [u8; 16] = random_bytes();
        let now = self.now();
        {
            let mut p = lock(&self.pairing);
            let (ask, name) = by_device.map_or((None, None), |(a, n)| (Some(a), Some(n)));
            if ask.is_some() {
                p.limits.opened(now);
            }
            p.window.open(secret, code.clone(), now, ask);
            p.asked_by = name;
        }
        let host = Arc::clone(self);
        let derive_code = code.clone();
        let fingerprint = *self.identity.fingerprint();
        tokio::task::spawn_blocking(move || {
            if let Some(key) = proof::code_key(&derive_code, &fingerprint) {
                lock(&host.pairing).window.set_code_key(key, &derive_code);
            }
        });
        self.offer();
        code
    }

    /// Shows the open window again (its code, QR content and time left).
    pub fn offer(&self) {
        let p = lock(&self.pairing);
        let Some(w) = p.window.current() else { return };
        let config = lock(&self.config);
        let port = lock(&self.remote_port_listening).unwrap_or(config.remote_port);
        let addresses = if w.for_remote && config.remote_access {
            crate::origin::Interfaces::read()
                .vpn_addresses()
                .iter()
                .map(|a| address_text(a.ip))
                .collect()
        } else {
            Vec::new()
        };
        let link = PairLink::new(
            *self.identity.fingerprint(),
            w.secret,
            &config.display_name(),
            port,
            addresses,
        );
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let seconds_left = (w.expires_at - self.now()).max(0.0) as u64;
        self.emit(HostEvent::PairingOffer {
            code: w.code.clone(),
            url: link.url(),
            seconds_left,
            asked_by: p.asked_by.clone(),
        });
    }

    /// Whether a pairing window is open.
    pub fn pairing_open(&self) -> bool {
        lock(&self.pairing).window.is_open()
    }

    /// Closes the window (the person at the host cancelled it).
    pub fn cancel_pairing(&self) {
        let mut p = lock(&self.pairing);
        if let Some(ask) = p.window.current().and_then(|w| w.by_device.clone()) {
            let now = self.now();
            p.limits.closed_unused(ask.fingerprint, &ask.source, now);
        }
        if p.window.is_open() {
            p.window.close(CloseReason::Cancelled);
            drop(p);
            self.emit(HostEvent::PairingClosed(CloseReason::Cancelled));
        }
    }

    /// Closes the window when its time is up (called every second).
    pub fn expire_pairing(&self) {
        let now = self.now();
        if lock(&self.pairing).window.expire_if_due(now) {
            self.emit(HostEvent::PairingClosed(CloseReason::Expired));
        }
    }

    /// Answers one kind 19. `device` is the TLS session's peer key, never the message's.
    pub fn answer_pair_request(
        self: &Arc<Self>,
        door: Door,
        request: &PairRequest,
        device: &Fingerprint,
        source: IpAddr,
        origin: Origin,
        from_this_host: bool,
    ) -> PairResult {
        let closed = || PairResult {
            ok: false,
            reason: Some(pair_reason::CLOSED.into()),
            ..PairResult::default()
        };
        if request.v != 1 {
            return closed();
        }
        let from = source.to_string();
        if request.method == pair_method::CANCEL {
            if door == Door::Home {
                self.withdraw(device);
            }
            return closed();
        }
        if request.method == pair_method::ASK {
            if door == Door::Remote {
                return closed();
            }
            return self.ask(request, device, &from, origin, from_this_host);
        }
        let host_fp = *self.identity.fingerprint();
        let now = self.now();
        let mut p = lock(&self.pairing);
        if door == Door::Remote && p.window.current().is_some_and(|w| !w.for_remote) {
            return closed();
        }
        let was_open = p.window.is_open();
        let asker = p.window.current().and_then(|w| w.by_device.clone());
        let proof_bytes = base64url::decode(&request.proof).unwrap_or_default();
        match p
            .window
            .try_proof(&request.method, &proof_bytes, device, &host_fp, &from, now)
        {
            Verdict::Accept { host_proof } => {
                drop(p);
                self.complete_pairing(request, device, origin, &host_proof)
            }
            Verdict::Reject { tries_left } => {
                drop(p);
                tracing::info!("pairing: a wrong code from {from} ({tries_left} left)");
                self.emit(HostEvent::PairingWrongCode { tries_left });
                PairResult {
                    ok: false,
                    reason: Some(pair_reason::CODE.into()),
                    tries_left: Some(tries_left.into()),
                    ..PairResult::default()
                }
            }
            Verdict::Busy { retry_after } => PairResult {
                ok: false,
                reason: Some(pair_reason::BUSY.into()),
                retry_after: Some((retry_after * 10.0).ceil() / 10.0),
                ..PairResult::default()
            },
            Verdict::Closed(reason) => {
                if was_open && reason == CloseReason::Stopped {
                    if let Some(ask) = asker {
                        p.limits.closed_unused(ask.fingerprint, &ask.source, now);
                    }
                }
                drop(p);
                if was_open && matches!(reason, CloseReason::Stopped | CloseReason::Expired) {
                    self.emit(HostEvent::PairingClosed(reason));
                }
                PairResult {
                    ok: false,
                    reason: Some(pairing::closed_reason(reason, was_open).into()),
                    ..PairResult::default()
                }
            }
        }
    }

    /// Saves a device whose proof held and builds its kind 20 ok.
    fn complete_pairing(
        &self,
        request: &PairRequest,
        device: &Fingerprint,
        origin: Origin,
        host_proof: &[u8; 32],
    ) -> PairResult {
        let name = text::label(&request.name, text::LABEL_LIMIT);
        let model = request
            .model
            .as_deref()
            .map(|m| text::label(m, text::LABEL_LIMIT))
            .filter(|m| !m.is_empty());
        let record = PairedDevice {
            fingerprint: base64url::encode(device),
            name: name.clone(),
            model,
            paired_at: sill_protocol::framing::now_seconds(),
            method: request.method.clone(),
            last_connected: None,
        };
        if let Err(e) = self.save_paired(record.clone()) {
            tracing::error!("pairing {name}: could not save the paired devices: {e:#}");
            return PairResult {
                ok: false,
                reason: Some(pair_reason::OPEN_ON_MAC.into()),
                ..PairResult::default()
            };
        }
        let how = if request.method == pair_method::QR {
            "the QR code"
        } else {
            "the code"
        };
        tracing::info!(
            "paired {} {} with {how}",
            record.display_name(),
            origin.words()
        );
        self.emit(HostEvent::Paired {
            name: record.display_name().to_owned(),
        });
        self.emit(HostEvent::PairingClosed(CloseReason::Used));
        PairResult {
            ok: true,
            proof: Some(base64url::encode(host_proof)),
            mac_id: Some(self.identity.mac_id()),
            name: Some(self.name()),
            recognition_key: Some(base64url::encode(&self.recognition_key)),
            ..PairResult::default()
        }
    }

    fn save_paired(&self, device: PairedDevice) -> Result<()> {
        let mut devices = lock(&self.devices);
        let mut next: Vec<PairedDevice> = devices
            .iter()
            .filter(|d| d.fingerprint != device.fingerprint)
            .cloned()
            .collect();
        next.push(device);
        self.store.save_paired_devices(&next)?;
        *devices = next;
        Ok(())
    }

    fn withdraw(&self, device: &Fingerprint) {
        let mut p = lock(&self.pairing);
        let mine = p.window.current().is_some_and(|w| {
            !w.for_remote
                && w.by_device
                    .as_ref()
                    .is_some_and(|a| &a.fingerprint == device)
        });
        if mine {
            p.window.close(CloseReason::Withdrawn);
            drop(p);
            tracing::info!("pairing: the device no longer needs its code; the window closed");
            self.emit(HostEvent::PairingClosed(CloseReason::Withdrawn));
        }
    }

    fn ask(
        self: &Arc<Self>,
        request: &PairRequest,
        device: &Fingerprint,
        display: &str,
        origin: Origin,
        from_this_host: bool,
    ) -> PairResult {
        let name = {
            let n = text::label(&request.name, text::LABEL_LIMIT);
            if n.is_empty() {
                "A device".to_owned()
            } else {
                n
            }
        };
        let now = self.now();
        let verdict = {
            let p = lock(&self.pairing);
            pairing::ask(AskFacts {
                unlocked: true, // TODO(M5): the session's lock state (org.gnome.ScreenSaver)
                window_open: p.window.is_open(),
                from_this_host: from_this_host && !self.asks_from_this_host_allowed,
                quiet: p.limits.quiet(device, display, now),
                recent_device_windows: p.limits.recent_windows(now),
            })
        };
        tracing::info!(
            "pairing: {name} {} asks to pair: {verdict:?}",
            origin.words()
        );
        match verdict {
            Ask::Shown { opened: true } => {
                self.open_pairing(Some((
                    DeviceAsk {
                        fingerprint: *device,
                        source: display.to_owned(),
                    },
                    name,
                )));
            }
            Ask::Shown { opened: false } => self.offer(),
            Ask::OpenOnHost(_) | Ask::Locked => {}
        }
        PairResult {
            ok: false,
            reason: Some(pairing::ask_reason(&verdict).into()),
            ..PairResult::default()
        }
    }

    /// Handles kind 21 from a session (an unpaired device at an open home door asks to pair).
    pub fn pairing_wanted(
        self: &Arc<Self>,
        device: &Fingerprint,
        name: &str,
        source: IpAddr,
        origin: Origin,
        from_this_host: bool,
    ) {
        let request = PairRequest {
            v: 1,
            method: pair_method::ASK.into(),
            proof: String::new(),
            name: name.into(),
            model: None,
            cable: None,
        };
        let _ = self.ask(
            &request,
            device,
            &source.to_string(),
            origin,
            from_this_host,
        );
    }
}

/// An address as a pair link carries it (`ParsedAddress.text`): IPv6 in brackets only with a port,
/// so here bare.
fn address_text(ip: IpAddr) -> String {
    ip.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (tempfile::TempDir, Arc<Host>) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        (temp, Host::load(store).unwrap())
    }

    #[tokio::test]
    async fn trust_rules() {
        let (_t, host) = host();
        let device = Identity::generate();
        let fp = *device.fingerprint();
        assert!(
            !host.trusts(Door::Home, sill_protocol::ALPN_SESSION, &fp),
            "pairing required by default"
        );
        assert!(host.trusts(Door::Home, sill_protocol::ALPN_PAIRING, &fp));
        assert!(
            !host.trusts(Door::Remote, sill_protocol::ALPN_PAIRING, &fp),
            "no window"
        );
        assert!(!host.trusts(Door::Home, b"http/1.1", &fp));
        host.update_config(|c| c.require_pairing = false).unwrap();
        assert!(host.trusts(Door::Home, sill_protocol::ALPN_SESSION, &fp));
        assert!(!host.trusts(Door::Remote, sill_protocol::ALPN_SESSION, &fp));
    }

    #[tokio::test]
    async fn pairing_by_qr_and_typed_code() {
        let (_t, host) = host();
        let host_fp = *host.identity().fingerprint();
        let mut events = host.subscribe();
        let code = host.open_pairing(None);
        let HostEvent::PairingOffer { url, .. } = events.recv().await.unwrap() else {
            panic!()
        };
        let secret_text = url.split("&s=").nth(1).unwrap().split('&').next().unwrap();
        let secret = base64url::decode(secret_text).unwrap();
        let device = Identity::generate();
        let request = |method: &str, proof: &[u8]| PairRequest {
            v: 1,
            method: method.into(),
            proof: base64url::encode(proof),
            name: "Test\niPhone".into(),
            model: Some("iPhone17,1".into()),
            cable: None,
        };
        let ip: IpAddr = "192.168.1.9".parse().unwrap();
        let qr_proof = proof::device_proof(&secret, device.fingerprint(), &host_fp);
        let result = host.answer_pair_request(
            Door::Home,
            &request("qr", &qr_proof),
            device.fingerprint(),
            ip,
            Origin::Lan,
            false,
        );
        assert!(result.ok);
        let host_proof = base64url::decode(result.proof.as_deref().unwrap()).unwrap();
        assert!(proof::is_valid_host_proof(
            &host_proof,
            &secret,
            &host_fp,
            device.fingerprint()
        ));
        assert_eq!(
            host.paired_device(device.fingerprint()).unwrap().name,
            "Test iPhone"
        );
        assert!(host.trusts(
            Door::Home,
            sill_protocol::ALPN_SESSION,
            device.fingerprint()
        ));

        // A second device types the code of a fresh window.
        let code2 = host.open_pairing(None);
        assert_ne!(code, code2);
        let other = Identity::generate();
        let key = proof::code_key(&code2, &host_fp).unwrap();
        let typed = proof::device_proof(&key, other.fingerprint(), &host_fp);
        let mut result = host.answer_pair_request(
            Door::Home,
            &request("code", &typed),
            other.fingerprint(),
            ip,
            Origin::Lan,
            false,
        );
        for _ in 0..50 {
            if result.reason.as_deref() != Some("busy") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            result = host.answer_pair_request(
                Door::Home,
                &request("code", &typed),
                other.fingerprint(),
                ip,
                Origin::Lan,
                false,
            );
        }
        assert!(result.ok, "{result:?}");
        assert_eq!(host.devices().len(), 2);
        assert_eq!(
            host.remove_devices(&base64url::encode(other.fingerprint()))
                .unwrap()
                .len(),
            1
        );
        assert!(!host.is_paired(other.fingerprint()));
    }

    #[tokio::test]
    async fn ask_opens_a_window_once_and_cancel_withdraws_it() {
        let (_t, host) = host();
        let device = Identity::generate();
        let ip: IpAddr = "192.168.1.9".parse().unwrap();
        let ask = PairRequest {
            v: 1,
            method: "ask".into(),
            proof: String::new(),
            name: "iPad".into(),
            model: None,
            cable: None,
        };
        let r = host.answer_pair_request(
            Door::Home,
            &ask,
            device.fingerprint(),
            ip,
            Origin::Lan,
            false,
        );
        assert_eq!(r.reason.as_deref(), Some("shown"));
        let r = host.answer_pair_request(
            Door::Remote,
            &ask,
            device.fingerprint(),
            ip,
            Origin::Vpn,
            false,
        );
        assert_eq!(
            r.reason.as_deref(),
            Some("closed"),
            "never at the remote door"
        );
        assert!(
            !host.trusts(
                Door::Remote,
                sill_protocol::ALPN_PAIRING,
                device.fingerprint()
            ),
            "a device's window is home only"
        );
        let cancel = PairRequest {
            method: "cancel".into(),
            ..ask.clone()
        };
        let r = host.answer_pair_request(
            Door::Home,
            &cancel,
            device.fingerprint(),
            ip,
            Origin::Lan,
            false,
        );
        assert_eq!(r.reason.as_deref(), Some("closed"));
        let from_here = host.answer_pair_request(
            Door::Home,
            &ask,
            device.fingerprint(),
            "127.0.0.1".parse().unwrap(),
            Origin::Loopback,
            true,
        );
        assert_eq!(from_here.reason.as_deref(), Some("openOnMac"));
        let future = PairRequest { v: 2, ..ask };
        assert_eq!(
            host.answer_pair_request(
                Door::Home,
                &future,
                device.fingerprint(),
                ip,
                Origin::Lan,
                false
            )
            .reason
            .as_deref(),
            Some("closed")
        );
    }

    #[test]
    fn mac_info_is_signed_by_the_host() {
        let (_t, host) = host();
        let (info, fp) = host.signed_mac_info(vec![]).verified().unwrap();
        assert_eq!(&fp, host.identity().fingerprint());
        assert_eq!(info.remote_port, 7455);
        assert!(!info.remote_access);
    }
}
