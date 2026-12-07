//! End to end over loopback: a Rust stand-in for the iOS app pairs with a host and runs a
//! session, speaking only the wire (TLS, kinds 19/20, 23, 2, 16, 18, 5, 10/11, 6).

#![allow(clippy::too_many_lines)] // a scenario reads best as one story

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sill_host::capture::CaptureEvent;
use sill_host::coordinator::{Coordinator, NoDesktop};
use sill_host::door::{self, read_one};
use sill_host::host::{Door, Host, HostEvent};
use sill_host::input::{axis, button, Action, InputSink};
use sill_host::keys::{code, KeyAction};
use sill_host::screen::{NoScreen, Request, Running, Screen, Starting};
use sill_host::store::Store;
use sill_host::tls;
use sill_protocol::framing::{caps, Kind, Message, MessageReader};
use sill_protocol::identity::{base64url, Fingerprint, Identity};
use sill_protocol::messages::{self, Hello, HostSettingsState, PairRequest, PairResult, StreamSource, WindowList};
use sill_protocol::pairing::proof;
use sill_protocol::video::{AccessUnit, ParameterSets};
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
    start_host_with(Arc::new(NoScreen)).await
}

async fn start_host_with(screen: Arc<dyn Screen>) -> TestHost {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::load_with(Store::open(dir.path()).unwrap(), true).unwrap();
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(Coordinator::new(Arc::clone(&host), Box::new(NoDesktop), screen).run(rx));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(door::serve(Arc::clone(&host), listener, Door::Home, tx));
    TestHost { _dir: dir, host, addr }
}

async fn dial(
    addr: SocketAddr,
    device: &Identity,
    alpn: &[u8],
    pin: Option<Fingerprint>,
) -> std::io::Result<TlsStream<TcpStream>> {
    let config = tls::client_config(device, alpn, pin).unwrap();
    let tcp = TcpStream::connect(addr).await?;
    TlsConnector::from(Arc::new(config)).connect(tls::server_name(), tcp).await
}

async fn pair_request(addr: SocketAddr, device: &Identity, request: &PairRequest) -> (PairResult, Fingerprint) {
    let mut tls = dial(addr, device, sill_protocol::ALPN_PAIRING, None).await.unwrap();
    let host_fp = tls::peer_fingerprint(tls.get_ref().1.peer_certificates()).unwrap();
    tls.write_all(&Message::new(Kind::PairRequest, messages::encode(request)).to_bytes().unwrap()).await.unwrap();
    let reply = read_one(&mut tls, caps::MAX_OTHER_HOST_PAYLOAD).await.unwrap();
    assert_eq!(reply.kind, Kind::PairResult);
    (messages::decode(&reply.payload).unwrap(), host_fp)
}

async fn next_message(tls: &mut TlsStream<TcpStream>, reader: &mut MessageReader, skip_ticks: bool) -> Message {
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
    let key = tokio::task::spawn_blocking(move || proof::code_key(&code, &host_fp).unwrap()).await.unwrap();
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
    assert_eq!(result.mac_id.as_deref(), Some(t.host.identity().mac_id().as_str()));
    assert_eq!(base64url::decode(result.recognition_key.as_deref().unwrap()).unwrap(), t.host.recognition_key());

    // A session: hello, then the catalog in the Mac's order.
    let mut tls = dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(host_fp)).await.unwrap();
    let hello = Hello {
        app_version: Some("1.4".into()),
        protocol: Some(1),
        device: Some("Test iPhone".into()),
        ..Hello::default()
    };
    tls.write_all(&Message::new(Kind::Hello, messages::encode(&hello)).to_bytes().unwrap()).await.unwrap();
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
        messages::decode::<sill_protocol::identity::SignedMacInfo>(&info.payload).unwrap().verified().unwrap();
    assert_eq!(signer, host_fp);
    assert_eq!(mac_info.mac_id, t.host.identity().mac_id());
    assert_eq!(next_message(&mut tls, &mut reader, true).await.kind, Kind::AppList);

    // Ping is echoed.
    let clock = 12345.5f64.to_bits().to_be_bytes().to_vec();
    tls.write_all(&Message::new(Kind::Ping, clock.clone()).to_bytes().unwrap()).await.unwrap();
    let pong = next_message(&mut tls, &mut reader, true).await;
    assert_eq!((pong.kind, pong.payload), (Kind::Pong, clock));

    // A source this host cannot stream yet: the list comes again, unchanged.
    tls.write_all(&Message::new(Kind::SelectSource, messages::encode(&StreamSource::Desktop {})).to_bytes().unwrap())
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
    assert!(closed.is_ok(), "the host closes a session that announces too much");
}

#[tokio::test]
async fn unpaired_session_is_refused_in_the_handshake() {
    let t = start_host().await;
    let device = Identity::generate();
    let result = async {
        let mut tls =
            dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await?;
        tls.write_all(&Message::new(Kind::Hello, messages::encode(&Hello::default())).to_bytes().unwrap()).await?;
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
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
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

/// A screen that makes a synthetic access unit every 5 ms: a keyframe (with parameter sets) when
/// one was asked for, a delta otherwise.
#[derive(Default)]
struct FakeScreen {
    starts: AtomicUsize,
    running: Arc<AtomicUsize>,
    input: Arc<RecordingSink>,
}

struct FakeRunning {
    want_keyframe: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
    running: Arc<AtomicUsize>,
    input: Arc<RecordingSink>,
}

/// Keeps every input action it is given.
#[derive(Default)]
struct RecordingSink {
    actions: std::sync::Mutex<Vec<Action>>,
}

impl InputSink for RecordingSink {
    fn apply(
        &self,
        actions: Vec<Action>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + '_>> {
        self.actions.lock().unwrap().extend(actions);
        Box::pin(async { Ok(()) })
    }
}

impl RecordingSink {
    /// Waits until `n` actions have come, and takes them.
    async fn take(&self, n: usize) -> Vec<Action> {
        for _ in 0..200 {
            if self.actions.lock().unwrap().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::mem::take(&mut *self.actions.lock().unwrap())
    }
}

impl Running for FakeRunning {
    fn request_keyframe(&self) {
        self.want_keyframe.store(true, Ordering::SeqCst);
    }
    fn set_bitrate(&self, _bitrate: u32) {}
    fn software_encoder(&self) -> bool {
        false
    }
    fn size(&self) -> Option<(u32, u32)> {
        Some((1180, 820))
    }
    fn input(&self) -> Option<Arc<dyn InputSink>> {
        Some(Arc::clone(&self.input) as Arc<dyn InputSink>)
    }
    fn scale(&self) -> f64 {
        2.0
    }
}

impl Drop for FakeRunning {
    fn drop(&mut self) {
        self.task.abort();
        self.running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Screen for FakeScreen {
    fn start(&self, _request: Request, events: mpsc::Sender<CaptureEvent>) -> Starting {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.running.fetch_add(1, Ordering::SeqCst);
        let running = Arc::clone(&self.running);
        let input = Arc::clone(&self.input);
        Box::pin(async move {
            let want_keyframe = Arc::new(AtomicBool::new(false));
            let wants = Arc::clone(&want_keyframe);
            let task = tokio::spawn(async move {
                let ps = ParameterSets { nal_length_size: 4, sets: vec![vec![0x40, 1], vec![0x42, 1], vec![0x44, 1]] };
                loop {
                    let key = wants.swap(false, Ordering::SeqCst);
                    let unit = AccessUnit {
                        parameter_sets: key.then(|| ps.clone()),
                        frame: vec![0, 0, 0, 2, if key { 0x26 } else { 0x02 }, 1],
                        is_keyframe: key,
                    };
                    if events.send(CaptureEvent::Frame(unit)).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            Ok(Box::new(FakeRunning { want_keyframe, task, running, input }) as Box<dyn Running>)
        })
    }
}

/// Reads until a message of `kind` arrives, skipping ticks and anything else.
async fn until(tls: &mut TlsStream<TcpStream>, reader: &mut MessageReader, kind: Kind) -> Message {
    loop {
        let m = next_message(tls, reader, true).await;
        if m.kind == kind {
            return m;
        }
    }
}

#[tokio::test]
async fn picking_the_desktop_streams_parameter_sets_then_a_keyframe_then_deltas() {
    let screen = Arc::new(FakeScreen::default());
    let t = start_host_with(Arc::clone(&screen) as Arc<dyn Screen>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    until(&mut tls, &mut reader, Kind::AppList).await;
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();

    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    let list: WindowList = messages::decode(&until(&mut tls, &mut reader, Kind::WindowList).await.payload).unwrap();
    assert_eq!(list.active, StreamSource::Desktop {});

    // The picture starts with kind 0 and a keyframe, then deltas; the settings then say what runs.
    let mut video = Vec::new();
    let mut running = None;
    while video.len() < 3 || running.is_none() {
        let m = next_message(&mut tls, &mut reader, true).await;
        match m.kind {
            Kind::ParameterSets | Kind::Frame => video.push(m),
            Kind::HostSettings => running = messages::decode::<HostSettingsState>(&m.payload).unwrap().stream,
            _ => {}
        }
    }
    assert_eq!(video[0].kind, Kind::ParameterSets);
    assert_eq!(ParameterSets::decode(&video[0].payload).unwrap().sets.len(), 3);
    assert_eq!((video[1].kind, video[1].is_keyframe), (Kind::Frame, true));
    assert_eq!((video[2].kind, video[2].is_keyframe), (Kind::Frame, false));
    let running = running.unwrap();
    assert_eq!((running.width, running.height, running.on_virtual_display), (1180, 820, false));

    // A keyframe request restarts the picture: parameter sets, then a keyframe.
    tls.write_all(&send(Kind::KeyframeRequest, Vec::new())).await.unwrap();
    loop {
        let m = next_message(&mut tls, &mut reader, true).await;
        if m.kind == Kind::ParameterSets {
            break;
        }
        assert!(m.kind == Kind::Frame && !m.is_keyframe, "only old deltas before the restart");
    }
    let key = next_message(&mut tls, &mut reader, true).await;
    assert_eq!((key.kind, key.is_keyframe), (Kind::Frame, true));

    // Picking nothing stops the stream.
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::None {}))).await.unwrap();
    let (mut list, mut settings) = (None, None);
    while list.is_none() || settings.is_none() {
        let m = next_message(&mut tls, &mut reader, true).await;
        match m.kind {
            Kind::WindowList => list = messages::decode::<WindowList>(&m.payload),
            Kind::HostSettings => settings = messages::decode::<HostSettingsState>(&m.payload),
            _ => {}
        }
    }
    assert_eq!(list.unwrap().active, StreamSource::None {});
    assert_eq!(settings.unwrap().stream, None, "nothing runs");
    assert_eq!(screen.starts.load(Ordering::SeqCst), 1);
    assert_eq!(screen.running.load(Ordering::SeqCst), 0, "the stream was stopped");

    // The session ending stops a running stream too.
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    until(&mut tls, &mut reader, Kind::ParameterSets).await;
    drop(tls);
    for _ in 0..100 {
        if screen.running.load(Ordering::SeqCst) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(screen.running.load(Ordering::SeqCst), 0, "no device, no stream");
}

/// The real thing: Mutter, PipeWire and the encoder, through a session. Needs a GNOME session, so
/// it runs only when asked: `cargo test -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GNOME session"]
async fn the_gnome_desktop_streams_to_a_device() {
    let _ = tracing_subscriber::fmt().with_env_filter("sill_host=debug").with_test_writer().try_init();
    tokio::time::timeout(Duration::from_secs(20), gnome_desktop_streams()).await.expect("streams within 20 s");
}

async fn gnome_desktop_streams() {
    let screen = sill_host::screen::GnomeScreen::new().unwrap();
    let t = start_host_with(Arc::new(screen)).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    until(&mut tls, &mut reader, Kind::AppList).await;
    let select = Message::new(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}));
    tls.write_all(&select.to_bytes().unwrap()).await.unwrap();
    // Kind 0 then a keyframe; the settings saying what runs come around them.
    let (mut video, mut running) = (Vec::new(), None);
    while video.len() < 2 || running.is_none() {
        let m = next_message(&mut tls, &mut reader, true).await;
        match m.kind {
            Kind::ParameterSets | Kind::Frame => video.push(m),
            Kind::HostSettings => running = messages::decode::<HostSettingsState>(&m.payload).unwrap().stream,
            _ => {}
        }
    }
    let sets = ParameterSets::decode(&video[0].payload).unwrap();
    assert_eq!((video[0].kind, sets.nal_length_size, sets.sets.len()), (Kind::ParameterSets, 4, 3), "VPS, SPS, PPS");
    assert_eq!((video[1].kind, video[1].is_keyframe), (Kind::Frame, true));
    let running = running.unwrap();
    assert!(running.width >= 320 && running.height >= 200, "{running:?}");
}

#[tokio::test]
async fn input_lands_on_the_stream_and_a_leaving_device_lets_go() {
    let screen = Arc::new(FakeScreen::default());
    let t = start_host_with(Arc::clone(&screen) as Arc<dyn Screen>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    let list: WindowList = messages::decode(&until(&mut tls, &mut reader, Kind::WindowList).await.payload).unwrap();
    assert_eq!(list.key_repeat, Some(1), "held keys repeat on this host");
    until(&mut tls, &mut reader, Kind::AppList).await;
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    // Input goes once the stream's size is known, which the settings then report.
    loop {
        let m = until(&mut tls, &mut reader, Kind::HostSettings).await;
        if messages::decode::<HostSettingsState>(&m.payload).unwrap().stream.is_some() {
            break;
        }
    }
    let warm_up = [
        Action::Key(KeyAction::Key { code: code::LEFT_SHIFT, down: true }),
        Action::Key(KeyAction::Key { code: code::LEFT_SHIFT, down: false }),
        Action::Nudge { dx: 1.0, dy: 0.0 },
        Action::Nudge { dx: -1.0, dy: 0.0 },
    ];
    assert_eq!(screen.input.take(4).await, warm_up, "the virtual devices are made first");

    let input = |event: serde_json::Value| send(Kind::Input, serde_json::to_vec(&event).unwrap());
    tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftDown", "x": 0.5, "y": 0.5}}))).await.unwrap();
    tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftUp", "x": 0.5, "y": 0.5}}))).await.unwrap();
    tls.write_all(&input(serde_json::json!({"scrollGesture": {"_0": "began", "x": 0.5, "y": 0.5}}))).await.unwrap();
    tls.write_all(&input(serde_json::json!({"scroll": {"x": 0.5, "y": 0.5, "dx": 0, "dy": 0.1}}))).await.unwrap();
    tls.write_all(&input(serde_json::json!({"scrollGesture": {"_0": "ended", "x": 0.5, "y": 0.5}}))).await.unwrap();
    // ⌘S held down (its up never comes: the device leaves).
    let cmd = sill_protocol::messages::modifiers::COMMAND;
    tls.write_all(&input(serde_json::json!({"key": {"hidUsage": 0x16, "down": true, "modifiers": cmd}})))
        .await
        .unwrap();
    assert_eq!(
        screen.input.take(7).await,
        [
            Action::Motion { x: 590.0, y: 410.0 },
            Action::Button { code: button::LEFT, down: true },
            Action::Button { code: button::LEFT, down: false },
            Action::Axis { dx: -0.0, dy: -41.0, flags: axis::SOURCE_FINGER },
            Action::Axis { dx: 0.0, dy: 0.0, flags: axis::SOURCE_FINGER | axis::FINISH },
            Action::Key(KeyAction::Key { code: code::LEFT_CTRL, down: true }),
            Action::Key(KeyAction::Key { code: 31, down: true }),
        ]
    );
    drop(tls);
    assert_eq!(
        screen.input.take(2).await,
        [
            Action::Key(KeyAction::Key { code: 31, down: false }),
            Action::Key(KeyAction::Key { code: code::LEFT_CTRL, down: false }),
        ]
    );
}

/// Input through Mutter into a real window: run by `scripts/headless-test.sh`, which starts a
/// private headless GNOME Shell with a GTK window that logs what reaches it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/headless-test.sh"]
async fn the_gnome_desktop_takes_input() {
    let Some(probe) = std::env::var_os("SILL_TEST_PROBE_LOG") else {
        eprintln!("skipped: run through scripts/headless-test.sh");
        return;
    };
    let _ = tracing_subscriber::fmt().with_env_filter("sill_host=debug").with_test_writer().try_init();
    let screen = sill_host::screen::GnomeScreen::new().unwrap();
    let t = start_host_with(Arc::new(screen)).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    until(&mut tls, &mut reader, Kind::AppList).await;
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    loop {
        let m = until(&mut tls, &mut reader, Kind::HostSettings).await;
        if messages::decode::<HostSettingsState>(&m.payload).unwrap().stream.is_some() {
            break;
        }
    }
    let input = |event: serde_json::Value| send(Kind::Input, serde_json::to_vec(&event).unwrap());
    for event in [
        serde_json::json!({"pointer": {"_0": "leftDown", "x": 0.5, "y": 0.5}}),
        serde_json::json!({"pointer": {"_0": "leftUp", "x": 0.5, "y": 0.5}}),
        serde_json::json!({"text": {"_0": "Hi é😀\n"}}),
        serde_json::json!({"key": {"hidUsage": 0x04, "down": true, "modifiers": 0}}),
        serde_json::json!({"key": {"hidUsage": 0x04, "down": false, "modifiers": 0}}),
        serde_json::json!({"scrollGesture": {"_0": "began", "x": 0.5, "y": 0.5}}),
        serde_json::json!({"scroll": {"x": 0.5, "y": 0.5, "dx": 0, "dy": -0.05}}),
        serde_json::json!({"scroll": {"x": 0.5, "y": 0.5, "dx": 0, "dy": -0.05}}),
        serde_json::json!({"scrollGesture": {"_0": "ended", "x": 0.5, "y": 0.5}}),
    ] {
        tls.write_all(&input(event)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let mut log = String::new();
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        log = std::fs::read_to_string(&probe).unwrap();
        if log.contains("SCROLLEND") {
            break;
        }
    }
    assert!(log.lines().any(|l| l.starts_with("PRESS 1 1 640 400")), "a left click at the centre:\n{log}");
    assert!(log.contains("TEXT 'Hi é😀\\na'"), "typed text, then the A key:\n{log}");
    let scrolled: f64 = log
        .lines()
        .filter_map(|l| l.strip_prefix("SCROLL "))
        .map(|l| l.split(' ').nth(1).unwrap().parse::<f64>().unwrap())
        .sum();
    assert!((scrolled - 80.0).abs() < 1.0, "content up by a tenth of 800 px is the view down by 80:\n{log}");
}
