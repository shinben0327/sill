//! The doors: TCP listeners that admit devices (`Door` and `DoorPolicy` on the Mac).
//!
//! For each connection, in order:
//!
//! 1. **Origin**, before any byte is sent: the home door takes this machine and the local
//!    network; the remote door adds VPNs (and the internet only when allowed).
//! 2. **TLS**: read the ClientHello, take the one application protocol the device offers
//!    (`sill/1` or `sill-pair/1`), and finish the handshake with a verifier that trusts the
//!    device's key for that protocol ([`Host::trusts`]). All within [`HANDSHAKE_DEADLINE`].
//! 3. **Pairing** (`sill-pair/1`): exactly one kind 19 within [`PAIRING_DEADLINE`], at most
//!    4 KiB; one kind 20 back; close.
//! 4. **Session** (`sill/1`): handed to [`crate::session::run`]. At the remote door, a paired
//!    device is told `remoteOff` while Remote Access is off (the door then runs only for a
//!    pairing window) and `busy` past [`MAX_REMOTE_SESSIONS`].

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use sill_protocol::framing::{caps, Kind, Message, MessageReader};
use sill_protocol::messages::{self, goodbye_reason, Goodbye, PairRequest};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tokio_rustls::LazyConfigAcceptor;

use crate::host::{Door, Host, MAX_REMOTE_SESSIONS};
use crate::origin::{self, Interfaces};
use crate::session::{self, Event, SessionInfo};
use crate::tls;

/// From accept to an established TLS session.
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
/// From an established pairing connection to its kind 19.
pub const PAIRING_DEADLINE: Duration = Duration::from_secs(10);
/// Connections that may be in their handshake at once, per door.
pub const MAX_PENDING: usize = 32;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// Accepts connections on `listener` forever.
pub async fn serve(host: Arc<Host>, listener: TcpListener, door: Door, events: mpsc::Sender<Event>) {
    let pending = Arc::new(Semaphore::new(MAX_PENDING));
    loop {
        let (tcp, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("{door:?} door: accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&pending).try_acquire_owned() else {
            tracing::debug!("{door:?} door: too many connections in their handshake; dropped {peer}");
            continue;
        };
        let host = Arc::clone(&host);
        let events = events.clone();
        tokio::spawn(async move {
            match admit(&host, tcp, peer, door).await {
                Ok(Admitted::Session(stream, info)) => {
                    drop(permit);
                    // The remote door's rules once the device is known: Remote Access on (the door
                    // also runs for a pairing window), and room for one more session.
                    let _counted = if door == Door::Remote {
                        if !host.config().remote_access {
                            tracing::info!("remote door: {peer} is paired, but Remote Access is off");
                            goodbye(*stream, goodbye_reason::REMOTE_OFF).await;
                            return;
                        }
                        let Some(counted) = host.remote_session() else {
                            tracing::info!(
                                "remote door: {peer} turned away, {MAX_REMOTE_SESSIONS} remote sessions run"
                            );
                            goodbye(*stream, goodbye_reason::BUSY).await;
                            return;
                        };
                        Some(counted)
                    } else {
                        None
                    };
                    session::run(stream, info, events, host.gate()).await;
                }
                Ok(Admitted::Done) => {}
                Err(e) => tracing::debug!("{door:?} door: {peer}: {e:#}"),
            }
        });
    }
}

enum Admitted {
    Session(Box<tokio_rustls::server::TlsStream<TcpStream>>, SessionInfo),
    Done,
}

fn tune(tcp: &TcpStream) {
    let _ = tcp.set_nodelay(true);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(5))
        .with_interval(Duration::from_secs(2))
        .with_retries(3);
    let sock = socket2::SockRef::from(tcp);
    let _ = sock.set_tcp_keepalive(&keepalive);
    // The Mac's connectionDropTime: unacknowledged data for 15 s ends the connection.
    let _ = sock.set_tcp_user_timeout(Some(Duration::from_secs(15)));
}

async fn admit(host: &Arc<Host>, tcp: TcpStream, peer: SocketAddr, door: Door) -> Result<Admitted> {
    let local = tcp.local_addr()?;
    let interfaces = Interfaces::read();
    let origin = origin::classify(peer.ip(), local.ip(), &interfaces);
    let admits = match door {
        Door::Home => origin::home_admits(origin),
        Door::Remote => origin::remote_admits(origin, host.config().internet_access()),
    };
    if !admits {
        bail!("refused {} before TLS", origin.words());
    }
    tune(&tcp);
    let from_this_host = origin::is_this_host(peer.ip(), &interfaces);

    let handshake = async {
        let start = LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp).await.context("ClientHello")?;
        let offered: Vec<Vec<u8>> =
            start.client_hello().alpn().map(|a| a.map(<[u8]>::to_vec).collect()).unwrap_or_default();
        let alpn = offered
            .into_iter()
            .find(|p| p.as_slice() == sill_protocol::ALPN_SESSION || p.as_slice() == sill_protocol::ALPN_PAIRING)
            .ok_or_else(|| anyhow!("no Sill application protocol offered"))?;
        let trust_host = Arc::clone(host);
        let trust_alpn = alpn.clone();
        let trust: tls::TrustFn = Arc::new(move |fp| trust_host.trusts(door, &trust_alpn, fp));
        let config = tls::server_config(host.identity(), &alpn, trust)?;
        let stream = start.into_stream(Arc::new(config)).await.context("handshake")?;
        Ok::<_, anyhow::Error>((stream, alpn))
    };
    let (mut stream, alpn) =
        tokio::time::timeout(HANDSHAKE_DEADLINE, handshake).await.map_err(|_| anyhow!("handshake timed out"))??;
    let fingerprint =
        tls::peer_fingerprint(stream.get_ref().1.peer_certificates()).ok_or_else(|| anyhow!("no peer key"))?;

    if alpn == sill_protocol::ALPN_PAIRING {
        let request = tokio::time::timeout(PAIRING_DEADLINE, read_one(&mut stream, caps::MAX_PAIRING_PAYLOAD))
            .await
            .map_err(|_| anyhow!("no pairing request in time"))??;
        if request.kind != Kind::PairRequest {
            bail!("a pairing connection sent kind {:?} first", request.kind);
        }
        let Some(pair) = messages::decode::<PairRequest>(&request.payload) else {
            bail!("a pairing request that does not parse")
        };
        let result =
            host.answer_pair_request(door, &pair, &fingerprint, origin::unmapped(peer.ip()), origin, from_this_host);
        let reply = Message::new(Kind::PairResult, messages::encode(&result)).to_bytes()?;
        stream.write_all(&reply).await?;
        stream.flush().await?;
        let _ = stream.shutdown().await;
        return Ok(Admitted::Done);
    }

    // The session protocol: judged again now (a key removed during the handshake is not served).
    if !host.trusts(door, &alpn, &fingerprint) {
        bail!("key no longer trusted");
    }
    let info = SessionInfo {
        id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
        door,
        peer,
        origin,
        from_this_host,
        fingerprint,
        paired: host.is_paired(&fingerprint),
    };
    Ok(Admitted::Session(Box::new(stream), info))
}

/// Says goodbye (kind 22) to a device that gets no session, and closes.
async fn goodbye<S: AsyncWrite + Unpin>(mut stream: S, reason: &str) {
    let goodbye = Goodbye { reason: reason.into(), message: None, minimum_version: None, reconnect: None };
    let Ok(bytes) = Message::new(Kind::Goodbye, messages::encode(&goodbye)).to_bytes() else { return };
    let send = async {
        stream.write_all(&bytes).await?;
        stream.flush().await?;
        stream.shutdown().await
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), send).await;
}

/// Reads exactly one message.
pub async fn read_one<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, cap: usize) -> Result<Message> {
    let mut reader = MessageReader::new(cap);
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(message) = reader.next_message()? {
            return Ok(message);
        }
        let n = stream.read(&mut buffer).await?;
        if n == 0 {
            bail!("closed before a whole message");
        }
        reader.push(&buffer[..n]);
    }
}
