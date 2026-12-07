//! End to end over loopback: a Rust stand-in for the iOS app pairs with a host and runs a
//! session, speaking only the wire (TLS, kinds 19/20, 23, 2, 16, 18, 5, 10/11, 6).

#![allow(clippy::too_many_lines)] // a scenario reads best as one story

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use sill_host::coordinator::{Coordinator, NoDesktop};
use sill_host::door::{self, read_one};
use sill_host::host::{Door, Host, HostEvent};
use sill_host::store::Store;
use sill_host::tls;
use sill_protocol::framing::{caps, Kind, Message, MessageReader};
use sill_protocol::identity::{base64url, Fingerprint, Identity};
use sill_protocol::messages::{
    self, Hello, HostSettingsState, PairRequest, PairResult, StreamSource, WindowList,
};
use sill_protocol::pairing::proof;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

struct TestHost {
    _dir: tempfile::TempDir,
    host: Arc<Host>,
    addr: SocketAddr,
}

async fn start_host() -> TestHost {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::load_with(Store::open(dir.path()).unwrap(), true).unwrap();
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(Coordinator::new(Arc::clone(&host), Box::new(NoDesktop)).run(rx));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(door::serve(Arc::clone(&host), listener, Door::Home, tx));
    TestHost {
        _dir: dir,
        host,
        addr,
    }
}

async fn dial(
    addr: SocketAddr,
    device: &Identity,
    alpn: &[u8],
    pin: Option<Fingerprint>,
) -> std::io::Result<TlsStream<TcpStream>> {
    let config = tls::client_config(device, alpn, pin).unwrap();
    let tcp = TcpStream::connect(addr).await?;
    TlsConnector::from(Arc::new(config))
        .connect(tls::server_name(), tcp)
        .await
}

async fn pair_request(
    addr: SocketAddr,
    device: &Identity,
    request: &PairRequest,
) -> (PairResult, Fingerprint) {
    let mut tls = dial(addr, device, sill_protocol::ALPN_PAIRING, None)
        .await
        .unwrap();
    let host_fp = tls::peer_fingerprint(tls.get_ref().1.peer_certificates()).unwrap();
    tls.write_all(
        &Message::new(Kind::PairRequest, messages::encode(request))
            .to_bytes()
            .unwrap(),
    )
    .await
    .unwrap();
    let reply = read_one(&mut tls, caps::MAX_OTHER_HOST_PAYLOAD)
        .await
        .unwrap();
    assert_eq!(reply.kind, Kind::PairResult);
    (messages::decode(&reply.payload).unwrap(), host_fp)
}

async fn next_message(
    tls: &mut TlsStream<TcpStream>,
    reader: &mut MessageReader,
    skip_ticks: bool,
) -> Message {
    let mut buf = vec![0u8; 16384];
    loop {
        if let Some(m) = reader.next_message().unwrap() {
            if skip_ticks && m.kind == Kind::Tick {
                continue;
            }
            return m;
        }
        let n = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut buf))
            .await
            .expect("host answers in time")
            .unwrap();
        assert!(n > 0, "host closed the session");
        reader.push(&buf[..n]);
    }
}

#[tokio::test]
async fn ask_then_typed_code_pairs_and_a_session_gets_its_catalog() {
    let t = start_host().await;
    let mut events = t.host.subscribe();
    let device = Identity::generate();
    let ask = PairRequest {
        v: 1,
        method: "ask".into(),
        proof: String::new(),
        name: "Test iPhone".into(),
        model: Some("iPhone17,1".into()),
        cable: None,
    };

    // "Pair me": the host shows a code.
    let (result, host_fp) = pair_request(t.addr, &device, &ask).await;
    assert_eq!(result.reason.as_deref(), Some("shown"));
    assert_eq!(&host_fp, t.host.identity().fingerprint());
    let code = loop {
        if let HostEvent::PairingOffer { code, asked_by, .. } = events.recv().await.unwrap() {
            assert_eq!(asked_by.as_deref(), Some("Test iPhone"));
            break code;
        }
    };

    // The person types it on the device.
    let key = tokio::task::spawn_blocking(move || proof::code_key(&code, &host_fp).unwrap())
        .await
        .unwrap();
    let typed = PairRequest {
        method: "code".into(),
        proof: base64url::encode(&proof::device_proof(&key, device.fingerprint(), &host_fp)),
        ..ask.clone()
    };
    let mut result = pair_request(t.addr, &device, &typed).await.0;
    while result.reason.as_deref() == Some("busy") {
        tokio::time::sleep(Duration::from_millis(200)).await;
        result = pair_request(t.addr, &device, &typed).await.0;
    }
    assert!(result.ok, "{result:?}");
    let host_proof = base64url::decode(result.proof.as_deref().unwrap()).unwrap();
    assert!(
        proof::is_valid_host_proof(&host_proof, &key, &host_fp, device.fingerprint()),
        "the device can check the host"
    );
    assert_eq!(
        result.mac_id.as_deref(),
        Some(t.host.identity().mac_id().as_str())
    );
    assert_eq!(
        base64url::decode(result.recognition_key.as_deref().unwrap()).unwrap(),
        t.host.recognition_key()
    );

    // A session: hello, then the catalog in the Mac's order.
    let mut tls = dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(host_fp))
        .await
        .unwrap();
    let hello = Hello {
        app_version: Some("1.4".into()),
        protocol: Some(1),
        device: Some("Test iPhone".into()),
        ..Hello::default()
    };
    tls.write_all(
        &Message::new(Kind::Hello, messages::encode(&hello))
            .to_bytes()
            .unwrap(),
    )
    .await
    .unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    let list = next_message(&mut tls, &mut reader, true).await;
    assert_eq!(list.kind, Kind::WindowList);
    let list: WindowList = messages::decode(&list.payload).unwrap();
    assert_eq!(list.active, StreamSource::None {});
    assert_eq!(list.protocol, Some(1));
    assert_eq!(list.launch_id.as_deref().map(str::len), Some(36));
    let settings = next_message(&mut tls, &mut reader, true).await;
    assert_eq!(settings.kind, Kind::HostSettings);
    let settings: HostSettingsState = messages::decode(&settings.payload).unwrap();
    assert_eq!(settings.session_paired, Some(true));
    let info = next_message(&mut tls, &mut reader, true).await;
    assert_eq!(info.kind, Kind::MacInfo);
    let (mac_info, signer) =
        messages::decode::<sill_protocol::identity::SignedMacInfo>(&info.payload)
            .unwrap()
            .verified()
            .unwrap();
    assert_eq!(signer, host_fp);
    assert_eq!(mac_info.mac_id, t.host.identity().mac_id());
    assert_eq!(
        next_message(&mut tls, &mut reader, true).await.kind,
        Kind::AppList
    );

    // Ping is echoed.
    let clock = 12345.5f64.to_bits().to_be_bytes().to_vec();
    tls.write_all(&Message::new(Kind::Ping, clock.clone()).to_bytes().unwrap())
        .await
        .unwrap();
    let pong = next_message(&mut tls, &mut reader, true).await;
    assert_eq!((pong.kind, pong.payload), (Kind::Pong, clock));

    // A source this host cannot stream yet: the list comes again, unchanged.
    tls.write_all(
        &Message::new(
            Kind::SelectSource,
            messages::encode(&StreamSource::Desktop {}),
        )
        .to_bytes()
        .unwrap(),
    )
    .await
    .unwrap();
    let again = next_message(&mut tls, &mut reader, true).await;
    assert_eq!(again.kind, Kind::WindowList);

    // A header past the cap closes the session.
    let mut hostile = Message::new(Kind::Viewport, vec![]).to_bytes().unwrap();
    hostile[10..14].copy_from_slice(&(2u32 << 20).to_be_bytes());
    tls.write_all(&hostile).await.unwrap();
    let mut buf = [0u8; 1024];
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match tls.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "the host closes a session that announces too much"
    );
}

#[tokio::test]
async fn unpaired_session_is_refused_in_the_handshake() {
    let t = start_host().await;
    let device = Identity::generate();
    let result = async {
        let mut tls = dial(
            t.addr,
            &device,
            sill_protocol::ALPN_SESSION,
            Some(*t.host.identity().fingerprint()),
        )
        .await?;
        tls.write_all(
            &Message::new(Kind::Hello, messages::encode(&Hello::default()))
                .to_bytes()
                .unwrap(),
        )
        .await?;
        let mut buf = [0u8; 64];
        let n = tls.read(&mut buf).await?;
        if n == 0 {
            return Err(std::io::Error::other("closed"));
        }
        Ok(())
    }
    .await;
    assert!(result.is_err(), "an unpaired key gets no session");

    // With pairing not required, the same key gets one.
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let mut tls = dial(
        t.addr,
        &device,
        sill_protocol::ALPN_SESSION,
        Some(*t.host.identity().fingerprint()),
    )
    .await
    .unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    let first = next_message(&mut tls, &mut reader, true).await;
    assert_eq!(first.kind, Kind::WindowList);
    let settings: HostSettingsState =
        messages::decode(&next_message(&mut tls, &mut reader, true).await.payload).unwrap();
    assert_eq!(settings.session_paired, Some(false));
}

#[tokio::test]
async fn a_wrong_host_key_is_refused_by_the_device() {
    let t = start_host().await;
    let device = Identity::generate();
    let r = dial(t.addr, &device, sill_protocol::ALPN_PAIRING, Some([9; 32])).await;
    assert!(r.is_err());
}
