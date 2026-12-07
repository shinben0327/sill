//! The remote door's life and kind 18's freshness (`RemoteServer` and `RemoteAccess` on the Mac;
//! docs/remote-access-plan.md §4.7–4.10).
//!
//! One task, [`run`], follows the settings and the network:
//!
//! - **The door** listens on the remote port while Remote Access is on, or while a pairing window
//!   the person at the host opened is up (so a device can pair through Tailscale before Remote
//!   Access is on). A port in use is tried again every [`RETRY`], never another port: saved
//!   addresses depend on this one. A new port replaces the listener; sessions carry on, since an
//!   accepted connection does not need its listener.
//! - **The addresses** ([`crate::reach`]) are watched while the door runs: netlink wakes the task
//!   when an address comes or goes, it looks up the MagicDNS name again when Tailscale's addresses
//!   changed, and asks the router for its public address while the internet switch is on.
//! - **Kind 18** goes to every device again whenever anything in it but the time changed.
//! - **Cut-offs**: Remote Access turned off ends every remote session with goodbye `remoteOff`;
//!   the internet switch turned off ends those from the internet with `internetOff`. Home
//!   sessions are never touched.
//!
//! What a connection at the door may do is decided elsewhere: [`crate::door`] (origin, TLS,
//! `remoteOff` and `busy`) and [`crate::host::Host::trusts`].

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use sill_protocol::messages::goodbye_reason;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::config::Config;
use crate::door;
use crate::host::{Door, Host};
use crate::reach::{self, Router, Snapshot};
use crate::session::Event;

/// A door that could not listen tries again after this long.
pub const RETRY: Duration = Duration::from_secs(30);
/// Address changes come in bursts (an interface brings up several); one look after this long.
pub const SETTLE: Duration = Duration::from_millis(500);
/// The MagicDNS name and the router are asked again after this long, changes or not.
pub const LOOK_AGAIN: Duration = Duration::from_secs(300);

/// Where the door listens: `::` (every address, IPv4 too) on a real host, `127.0.0.1` in tests.
#[derive(Debug, Clone, Copy)]
pub struct Bind(pub IpAddr);

impl Default for Bind {
    fn default() -> Self {
        Bind(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED))
    }
}

/// A change to the remote settings, from `sill-linux remote` (through the running host, or to
/// `config.toml` when none runs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Remote Access on or off, on a new port when one is given.
    Access(bool, Option<u16>),
    /// The internet switch.
    Internet(bool),
    /// The address name; empty clears it.
    AddressName(String),
}

impl Change {
    /// Applies the change to `config`.
    ///
    /// # Errors
    ///
    /// Why the change is refused: port 0 (devices save the port, so it must not move by itself),
    /// or an address name that does not parse.
    pub fn apply(&self, config: &mut Config) -> Result<(), String> {
        match self {
            Change::Access(_, Some(0)) => return Err("the remote port must be from 1 to 65535".into()),
            Change::Access(on, port) => {
                config.remote_access = *on;
                if let Some(port) = port {
                    config.remote_port = *port;
                }
            }
            Change::Internet(on) => config.internet = *on,
            Change::AddressName(name) if name.trim().is_empty() => config.address_name = String::new(),
            Change::AddressName(name) => {
                let parsed = sill_protocol::address::parse(name).map_err(|e| format!("\"{name}\": {e}"))?;
                config.address_name = parsed.text();
            }
        }
        Ok(())
    }
}

/// The listening door.
struct Listening {
    /// The configured port it was opened for.
    port: u16,
    serve: JoinHandle<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        // The listener goes; the sessions it admitted are tasks of their own and carry on.
        self.serve.abort();
    }
}

/// The task's state between wake-ups.
struct RemoteTask {
    host: Arc<Host>,
    events: mpsc::Sender<Event>,
    bind: Bind,
    door: Option<Listening>,
    retry_at: Option<Instant>,
    reported_failure: bool,
    config: Config,
    /// The address watcher's wake-ups while the door runs.
    watcher: Option<mpsc::Receiver<()>>,
    /// Tailscale's addresses when the MagicDNS name was last looked up, and when.
    named: Option<(Vec<IpAddr>, Instant)>,
    /// The gateway the router was last asked through, and when.
    asked: Option<(std::net::Ipv4Addr, Instant)>,
    /// Kind 18 as last sent to every device, without the time.
    last_info: sill_protocol::identity::MacInfo,
}

/// Runs the remote door and keeps kind 18 current, for as long as the host runs.
pub async fn run(host: Arc<Host>, events: mpsc::Sender<Event>, bind: Bind) {
    let mut host_events = host.subscribe();
    let mut task = RemoteTask {
        config: host.config(),
        last_info: host.mac_info(),
        host,
        events,
        bind,
        door: None,
        retry_at: None,
        reported_failure: false,
        watcher: None,
        named: None,
        asked: None,
    };
    loop {
        if !task.step().await {
            return;
        }
        let retry_at = task.retry_at.filter(|_| task.door.is_none());
        tokio::select! {
            () = task.host.remote_changed() => {}
            event = host_events.recv() => match event {
                // A window closing may end the door's reason to run (other news costs one look).
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            },
            Some(()) = next_change(task.watcher.as_mut()) => {
                tokio::time::sleep(SETTLE).await;
                if let Some(w) = task.watcher.as_mut() {
                    while w.try_recv().is_ok() {}
                }
            }
            () = sleep_until(retry_at) => {}
            () = tokio::time::sleep(LOOK_AGAIN), if task.door.is_some() => {
                task.named = None;
                task.asked = None;
            }
        }
    }
}

async fn next_change(watcher: Option<&mut mpsc::Receiver<()>>) -> Option<()> {
    match watcher {
        Some(w) => w.recv().await,
        None => std::future::pending().await,
    }
}

async fn sleep_until(when: Option<Instant>) {
    match when {
        Some(when) => tokio::time::sleep_until(when).await,
        None => std::future::pending().await,
    }
}

impl RemoteTask {
    /// Brings everything in line with the settings and the network; `false` once the coordinator
    /// is gone.
    async fn step(&mut self) -> bool {
        let config = self.host.config();
        let before = std::mem::replace(&mut self.config, config.clone());
        if before.remote_access && !config.remote_access {
            tracing::info!("Remote access off.");
            if !self.cut_off(goodbye_reason::REMOTE_OFF, false).await {
                return false;
            }
        } else if before.internet_access() && !config.internet_access() {
            tracing::info!("Internet access off.");
            if !self.cut_off(goodbye_reason::INTERNET_OFF, true).await {
                return false;
            }
        }

        let wanted = self.host.remote_wanted();
        if self.door.as_ref().is_some_and(|d| !wanted || d.port != config.remote_port) {
            self.door = None;
            self.host.update_reach(|r| r.listening = None);
            if !wanted {
                tracing::debug!("remote door closed");
            }
        }
        if wanted && self.door.is_none() && self.retry_at.is_none_or(|t| Instant::now() >= t) {
            self.listen(config.remote_port).await;
        }
        if !wanted {
            self.retry_at = None;
            self.reported_failure = false;
        }

        if wanted {
            self.look().await;
        } else if self.watcher.take().is_some() {
            self.named = None;
            self.asked = None;
            self.host.update_reach(|r| {
                r.magic_dns.clear();
                r.router = None;
            });
        }

        let info = self.host.mac_info();
        if info != self.last_info {
            self.last_info = info;
            return self.events.send(Event::MacInfoChanged).await.is_ok();
        }
        true
    }

    async fn cut_off(&self, reason: &'static str, internet_only: bool) -> bool {
        self.events.send(Event::CutOff { reason, internet_only }).await.is_ok()
    }

    /// Opens the door on `port` (any free one for 0).
    async fn listen(&mut self, port: u16) {
        match TcpListener::bind((self.bind.0, port)).await {
            Ok(listener) => {
                let bound = listener.local_addr().map_or(port, |a| a.port());
                let paired = self.host.devices().len();
                tracing::info!("Remote access: listening on port {bound} (TLS, paired devices only; {paired} paired).");
                self.host.update_reach(|r| r.listening = Some(bound));
                let serve =
                    tokio::spawn(door::serve(Arc::clone(&self.host), listener, Door::Remote, self.events.clone()));
                self.door = Some(Listening { port, serve });
                self.retry_at = None;
                self.reported_failure = false;
            }
            Err(e) => {
                if !self.reported_failure {
                    if e.kind() == std::io::ErrorKind::AddrInUse {
                        tracing::warn!("Remote access: port {port} is in use by another app; trying again every 30 s.");
                    } else {
                        tracing::warn!("Remote access couldn't start ({e}); trying again every 30 s.");
                    }
                }
                self.reported_failure = true;
                self.retry_at = Some(Instant::now() + RETRY);
            }
        }
    }

    /// Watches the addresses, and looks up the MagicDNS name and the router's address when due.
    async fn look(&mut self) {
        if self.watcher.is_none() {
            let (tx, rx) = mpsc::channel(1);
            reach::watch(tx);
            self.watcher = Some(rx);
        }
        let snapshot = Snapshot::read();
        let mut tailscale: Vec<IpAddr> =
            snapshot.addresses.iter().filter(|a| a.interface.starts_with("tailscale")).map(|a| a.ip).collect();
        tailscale.sort_unstable();
        if self.named.as_ref().is_none_or(|(seen, _)| seen != &tailscale) {
            let names = reach::magic_dns(&snapshot).await;
            self.host.update_reach(|r| r.magic_dns = names);
            self.named = Some((tailscale, Instant::now()));
        }
        if self.config.internet_access() {
            match snapshot.gateway {
                Some(gateway) if self.asked.is_none_or(|(g, _)| g != gateway) => {
                    let router = reach::router_address(gateway).await;
                    tracing::debug!("router through {gateway}: {router:?}");
                    self.host.update_reach(|r| r.router = Some(router));
                    self.asked = Some((gateway, Instant::now()));
                }
                Some(_) => {}
                None => self.host.update_reach(|r| r.router = Some(Router::NoAnswer)),
            }
        } else {
            self.asked = None;
            self.host.update_reach(|r| r.router = None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_keep_the_port_fixed_and_the_address_name_strict() {
        let mut config = Config::default();
        Change::Access(true, None).apply(&mut config).unwrap();
        assert!(config.remote_access);
        assert_eq!(config.remote_port, 7455);
        Change::Access(true, Some(17455)).apply(&mut config).unwrap();
        assert_eq!(config.remote_port, 17455);
        assert!(Change::Access(true, Some(0)).apply(&mut config).is_err(), "never any port");
        Change::AddressName(" Home.example.net:17455 ".into()).apply(&mut config).unwrap();
        assert_eq!(config.address_name, "Home.example.net:17455");
        Change::AddressName("[FD7A::1]".into()).apply(&mut config).unwrap();
        assert_eq!(config.address_name, "[fd7a::1]", "as a link writes it");
        let refused = Change::AddressName("1.2.3".into()).apply(&mut config).unwrap_err();
        assert!(refused.contains("IPv4"), "{refused}");
        assert_eq!(config.address_name, "[fd7a::1]", "a refused name changes nothing");
        Change::AddressName(String::new()).apply(&mut config).unwrap();
        assert!(config.address_name.is_empty());
        Change::Internet(true).apply(&mut config).unwrap();
        assert!(config.internet_access());
    }
}
