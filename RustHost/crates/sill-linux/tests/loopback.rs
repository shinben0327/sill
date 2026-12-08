//! End to end over loopback: a Rust stand-in for the iOS app pairs with a host and runs a
//! session, speaking only the wire (TLS, kinds 19/20, 23, 2, 16, 18, 5, 10/11, 6).

#![allow(clippy::too_many_lines)] // a scenario reads best as one story

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sill_core::clipboard::{Board, NoBoard, OpenBoard};
use sill_core::coordinator::Coordinator;
use sill_core::desktop::{Desktop, DesktopWindow, NoDesktop, WindowAction, Work};
use sill_core::door::{self, read_one};
use sill_core::host::{Door, Host, HostEvent};
use sill_core::input::{axis, button, Action, InputSink};
use sill_core::keys::{code, KeyAction};
use sill_core::pointer::{PointerEvent, Sprite};
use sill_core::screen::{NoScreen, Request, Running, Screen, Starting, Target};
use sill_core::store::Store;
use sill_core::tls;
use sill_core::video::CaptureEvent;
use sill_protocol::framing::{caps, Kind, Message, MessageReader};
use sill_protocol::identity::{base64url, Fingerprint, Identity};
use sill_protocol::messages::{
    self, Hello, HostSettingsState, LaunchApp, MacPointer, PairRequest, PairResult, StreamSource, WindowCommand,
    WindowList,
};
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
    events: mpsc::Sender<sill_core::session::Event>,
}

async fn start_host() -> TestHost {
    start_host_with(Arc::new(NoScreen)).await
}

async fn start_host_with(screen: Arc<dyn Screen>) -> TestHost {
    start_host_on(screen, Arc::new(NoDesktop)).await
}

async fn start_host_on(screen: Arc<dyn Screen>, desktop: Arc<dyn Desktop>) -> TestHost {
    start_host_full(screen, desktop, Arc::new(NoBoard)).await
}

async fn start_host_full(screen: Arc<dyn Screen>, desktop: Arc<dyn Desktop>, board: Arc<dyn Board>) -> TestHost {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::load_with(Store::open(dir.path()).unwrap(), true).unwrap();
    // No witnesses run here: the screen reads unlocked unless a test locks it.
    host.gate().set(sill_core::lock::Reading::Unlocked);
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(Coordinator::new(Arc::clone(&host), desktop, screen).with_clipboard(board).run(rx));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(door::serve(Arc::clone(&host), listener, Door::Home, tx.clone()));
    TestHost { _dir: dir, host, addr, events: tx }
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
    targets: std::sync::Mutex<Vec<Target>>,
    /// What each start was asked to run at.
    wanted: std::sync::Mutex<Vec<sill_core::quality::Wanted>>,
    running: Arc<AtomicUsize>,
    input: Arc<RecordingSink>,
    /// Whether each start left the pointer out of the picture.
    pointer_apart: std::sync::Mutex<Vec<bool>>,
    /// The last start's events, to end its stream as Mutter would.
    events: std::sync::Mutex<Option<mpsc::Sender<CaptureEvent>>>,
    /// The monitors it says there are; a Virtual Desktop's start adds its virtual monitor
    /// (`Meta-0`), which stays listed, as Mutter's does for a moment after it stops.
    displays: std::sync::Mutex<Vec<sill_core::displays::Display>>,
}

struct FakeRunning {
    want_keyframe: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
    running: Arc<AtomicUsize>,
    /// None for the placeholder, which takes no input.
    input: Option<Arc<RecordingSink>>,
    wanted: sill_core::quality::Wanted,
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
    fn running(&self) -> sill_core::quality::Wanted {
        self.wanted
    }
    fn software_encoder(&self) -> bool {
        false
    }
    fn size(&self) -> Option<(u32, u32)> {
        Some((1180, 820))
    }
    fn input(&self) -> Option<Arc<dyn InputSink>> {
        self.input.as_ref().map(|i| Arc::clone(i) as Arc<dyn InputSink>)
    }
    fn scale(&self) -> f64 {
        2.0
    }
    fn area(&self) -> Option<sill_core::pointer::Area> {
        // The 1180×820 picture of a 200 % monitor at the desktop's top left.
        Some(sill_core::pointer::Area { x: 0.0, y: 0.0, width: 590.0, height: 410.0 })
    }
}

impl Drop for FakeRunning {
    fn drop(&mut self) {
        self.task.abort();
        self.running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Screen for FakeScreen {
    fn displays(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<sill_core::displays::Display>> + Send>> {
        let displays = self.displays.lock().unwrap().clone();
        Box::pin(async move { displays })
    }

    fn start(&self, request: Request, events: mpsc::Sender<CaptureEvent>) -> Starting {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.targets.lock().unwrap().push(request.target.clone());
        let mut displays = self.displays.lock().unwrap();
        if matches!(request.target, Target::Virtual { .. }) && !displays.is_empty() {
            if let Some(first) = displays.first().cloned() {
                let name = "Virtual monitor".to_owned();
                displays.push(sill_core::displays::Display {
                    connector: "Meta-0".into(),
                    name,
                    primary: false,
                    ..first
                });
            }
        }
        drop(displays);
        self.wanted.lock().unwrap().push(request.wanted);
        self.pointer_apart.lock().unwrap().push(request.pointer_apart);
        let wanted = request.wanted;
        self.running.fetch_add(1, Ordering::SeqCst);
        let running = Arc::clone(&self.running);
        let input = (!matches!(request.target, Target::Placeholder(_))).then(|| Arc::clone(&self.input));
        *self.events.lock().unwrap() = Some(events.clone());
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
            Ok(Box::new(FakeRunning { want_keyframe, task, running, input, wanted }) as Box<dyn Running>)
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

#[tokio::test]
async fn settings_and_a_faster_device_restart_the_stream_a_new_bitrate_does_not() {
    let screen = Arc::new(FakeScreen::default());
    let t = start_host_with(Arc::clone(&screen) as Arc<dyn Screen>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    until(&mut tls, &mut reader, Kind::AppList).await;
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    let change = |json: serde_json::Value| send(Kind::ChangeSettings, serde_json::to_vec(&json).unwrap());
    let state = |m: Message| messages::decode::<HostSettingsState>(&m.payload).unwrap();

    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    until(&mut tls, &mut reader, Kind::ParameterSets).await;
    let first = screen.wanted.lock().unwrap()[0];
    assert_eq!((first.fps, first.bitrate, first.prioritize_speed), (60, 15_000_000, false), "the defaults");

    // A new bitrate is changed while the stream runs: it says so, and does not start again.
    tls.write_all(&change(serde_json::json!({"token": 1, "bitrate": 40_000_000}))).await.unwrap();
    let answer = state(until(&mut tls, &mut reader, Kind::HostSettings).await);
    assert_eq!((answer.answering, answer.settings.bitrate), (Some(1), 40_000_000));
    assert!(answer.audio_note.is_some(), "a host without sound says so");
    assert_eq!(screen.starts.load(Ordering::SeqCst), 1);

    // Standard sharpness starts it again, at the new settings.
    tls.write_all(&change(serde_json::json!({"token": 2, "captureScale": 1.0}))).await.unwrap();
    until(&mut tls, &mut reader, Kind::HostSettings).await;
    until(&mut tls, &mut reader, Kind::ParameterSets).await;
    let second = *screen.wanted.lock().unwrap().last().unwrap();
    assert_eq!(screen.starts.load(Ordering::SeqCst), 2);
    assert_eq!((second.capture_scale, second.bitrate), (1.0, 40_000_000));

    // 120 fps allowed, but the device says nothing: 60 still, nothing starts.
    tls.write_all(&change(serde_json::json!({"maxFPS": 120}))).await.unwrap();
    until(&mut tls, &mut reader, Kind::HostSettings).await;
    assert_eq!(screen.starts.load(Ordering::SeqCst), 2);
    // A ProMotion device asks for 120: it starts again at 120.
    let viewport = serde_json::json!({"width": 1024, "height": 768, "fps": 120});
    tls.write_all(&send(Kind::Viewport, serde_json::to_vec(&viewport).unwrap())).await.unwrap();
    until(&mut tls, &mut reader, Kind::ParameterSets).await;
    assert_eq!(screen.starts.load(Ordering::SeqCst), 3);
    assert_eq!(screen.wanted.lock().unwrap().last().unwrap().fps, 120);
    // The settings file kept what the device chose.
    let saved = t.host.config().stream;
    assert_eq!((saved.bitrate, saved.capture_scale, saved.max_fps), (40_000_000, 1.0, 120));
}

/// The real thing: Mutter, PipeWire and the encoder, through a session. Needs a GNOME session, so
/// it runs only when asked: `cargo test -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GNOME session"]
async fn the_gnome_desktop_streams_to_a_device() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sill_core=debug,sill_linux=debug,sill_media=debug")
        .with_test_writer()
        .try_init();
    tokio::time::timeout(Duration::from_secs(20), gnome_desktop_streams()).await.expect("streams within 20 s");
}

async fn gnome_desktop_streams() {
    let screen = sill_linux::gnome_screen::GnomeScreen::new().unwrap();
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
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sill_core=debug,sill_linux=debug,sill_media=debug")
        .with_test_writer()
        .try_init();
    let screen = sill_linux::gnome_screen::GnomeScreen::new().unwrap();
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

    // A held key repeats, as the desktop's own keyboard does (Wayland clients repeat it: the
    // desktop's delay, 500 ms, then its rate), while the device keeps pinging...
    let presses = |log: &str, keyval: &str| log.lines().filter(|l| l.starts_with("KEY ") && l.contains(keyval)).count();
    let ping = send(Kind::Ping, 0f64.to_be_bytes().to_vec());
    tls.write_all(&input(serde_json::json!({"key": {"hidUsage": 0x05, "down": true, "modifiers": 0}}))).await.unwrap();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        tls.write_all(&ping).await.unwrap();
    }
    tls.write_all(&input(serde_json::json!({"key": {"hidUsage": 0x05, "down": false, "modifiers": 0}}))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let held = presses(&std::fs::read_to_string(&probe).unwrap(), " 0x62 ");
    assert!(held >= 5, "B held for a second repeats: {held} presses");
    // ...and stops when it goes quiet with the key down, rather than typing on through a stall.
    tls.write_all(&input(serde_json::json!({"key": {"hidUsage": 0x06, "down": true, "modifiers": 0}}))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2_000)).await;
    let quiet = presses(&std::fs::read_to_string(&probe).unwrap(), " 0x63 ");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let later = presses(&std::fs::read_to_string(&probe).unwrap(), " 0x63 ");
    assert!(quiet >= 1 && quiet == later, "C held by a silent device stops: {quiet}, then {later}");
}

/// A desktop whose windows the test sets, and which keeps what it was asked to do.
#[derive(Default)]
struct FakeDesktop {
    updates: std::sync::Mutex<Option<mpsc::Sender<Vec<DesktopWindow>>>>,
    initial: Vec<DesktopWindow>,
    acted: std::sync::Mutex<Vec<(u64, WindowAction)>>,
    launched: std::sync::Mutex<Vec<String>>,
    apps: sill_core::apps::Apps,
}

impl FakeDesktop {
    /// The desktop's windows change to `windows`.
    async fn show(&self, windows: Vec<DesktopWindow>) {
        let updates = self.updates.lock().unwrap().clone().expect("the coordinator watches");
        updates.send(windows).await.unwrap();
    }

    /// Waits for the `n`th action and returns them all.
    async fn acted(&self, n: usize) -> Vec<(u64, WindowAction)> {
        for _ in 0..200 {
            if self.acted.lock().unwrap().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.acted.lock().unwrap().clone()
    }
}

impl Desktop for FakeDesktop {
    fn watch(&self, updates: mpsc::Sender<Vec<DesktopWindow>>) -> Work<()> {
        let initial = self.initial.clone();
        *self.updates.lock().unwrap() = Some(updates.clone());
        Box::pin(async move {
            updates.send(initial).await?;
            Ok(())
        })
    }
    fn act(&self, key: u64, action: WindowAction) -> Work<bool> {
        self.acted.lock().unwrap().push((key, action));
        Box::pin(async { Ok(true) })
    }
    fn launch(&self, app_id: &str) -> Work<bool> {
        self.launched.lock().unwrap().push(app_id.to_owned());
        Box::pin(async { Ok(true) })
    }
    fn apps(&self) -> Work<sill_core::apps::Apps> {
        let apps = self.apps.clone();
        Box::pin(async move { Ok(apps) })
    }
    fn thumbnail(&self, key: u64, width: u32, height: u32) -> Work<Option<Vec<u8>>> {
        // The key and size, as the "JPEG", so a test can see what was asked.
        Box::pin(async move { Ok(Some(format!("{key} {width}x{height}").into_bytes())) })
    }
}

fn window(key: u64, title: &str, app_id: &str) -> DesktopWindow {
    DesktopWindow {
        key,
        title: title.into(),
        app_id: app_id.into(),
        app_name: app_id.rsplit('.').next().unwrap().into(),
        width: 800,
        height: 600,
        x: 0,
        y: 0,
        maximized: false,
        frame_offset: (0, 0),
        fullscreen: false,
        scale: 1.0,
        on_screen: true,
    }
}

/// Reads window lists until one passes `check`.
async fn list_where(
    tls: &mut TlsStream<TcpStream>,
    reader: &mut MessageReader,
    check: impl Fn(&WindowList) -> bool,
) -> WindowList {
    loop {
        let list: WindowList = messages::decode(&until(tls, reader, Kind::WindowList).await.payload).unwrap();
        if check(&list) {
            return list;
        }
    }
}

#[tokio::test]
async fn windows_are_listed_picked_commanded_and_followed() {
    let screen = Arc::new(FakeScreen::default());
    let notes = window(9_000_000_000, "Notes — Text Editor", "org.gnome.TextEditor");
    let terminal = window(42, "~ — Terminal", "org.gnome.Ptyxis");
    let desktop = Arc::new(FakeDesktop { initial: vec![notes.clone(), terminal.clone()], ..FakeDesktop::default() });
    let t = start_host_on(Arc::clone(&screen) as Arc<dyn Screen>, Arc::clone(&desktop) as Arc<dyn Desktop>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();

    // The windows, front to back, with small IDs (Mutter's are 64-bit).
    let list = list_where(&mut tls, &mut reader, |l| l.windows.len() == 2).await;
    let shown: Vec<(u32, &str, &str, i64)> =
        list.windows.iter().map(|w| (w.id, w.title.as_str(), w.bundle_id.as_str(), w.width)).collect();
    assert_eq!(
        shown,
        [(1, "Notes — Text Editor", "org.gnome.TextEditor", 800), (2, "~ — Terminal", "org.gnome.Ptyxis", 800)]
    );
    // Each window's thumbnail, fitted in 208×132.
    let mut thumbs = std::collections::BTreeMap::new();
    while thumbs.len() < 2 {
        let m = until(&mut tls, &mut reader, Kind::Thumbnail).await;
        let (id, jpeg) = sill_protocol::blobs::decode_thumbnail(&m.payload).unwrap();
        thumbs.insert(id, String::from_utf8(jpeg.to_vec()).unwrap());
    }
    assert_eq!(thumbs[&1], "9000000000 176x132");
    assert_eq!(thumbs[&2], "42 176x132");

    // Picking a window streams it by Mutter's ID and brings it forward.
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Window { id: 1 }))).await.unwrap();
    list_where(&mut tls, &mut reader, |l| l.active == StreamSource::Window { id: 1 }).await;
    until(&mut tls, &mut reader, Kind::ParameterSets).await;
    let frame = sill_core::video::Frame { offset: (0, 0), size: (800, 600) };
    let window_target = |key| Target::Window { key, frame: Some(frame), scale: 1.0 };
    assert_eq!(screen.targets.lock().unwrap().last(), Some(&window_target(notes.key)), "at the window's size");
    assert_eq!(desktop.acted(1).await, [(notes.key, WindowAction::Activate)]);

    // The bar's full-screen button: the window is not full screen, so it enters it.
    let command = WindowCommand { id: 1, action: messages::WindowAction::FullScreen };
    tls.write_all(&send(Kind::WindowCommand, messages::encode(&command))).await.unwrap();
    assert_eq!(desktop.acted(2).await[1], (notes.key, WindowAction::Fullscreen(true)));
    // A window that is not listed is left alone.
    let stray = WindowCommand { id: 99, action: messages::WindowAction::Close };
    tls.write_all(&send(Kind::WindowCommand, messages::encode(&stray))).await.unwrap();

    // The streamed window closes: the stream stops and the list says so.
    desktop.show(vec![terminal.clone()]).await;
    let list = list_where(&mut tls, &mut reader, |l| l.windows.len() == 1).await;
    assert_eq!((list.windows[0].id, list.active), (2, StreamSource::None {}));
    for _ in 0..100 {
        if screen.running.load(Ordering::SeqCst) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(screen.running.load(Ordering::SeqCst), 0, "the stream stopped");
    assert_eq!(desktop.acted(3).await.len(), 2, "the stray command did nothing");

    // Launching an app: its first new window streams to the device that asked.
    let launch = LaunchApp { bundle_id: "org.gnome.Calculator".into() };
    tls.write_all(&send(Kind::LaunchApp, messages::encode(&launch))).await.unwrap();
    for _ in 0..100 {
        if !desktop.launched.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*desktop.launched.lock().unwrap(), ["org.gnome.Calculator"]);
    let calculator = window(77, "Calculator", "org.gnome.Calculator");
    desktop.show(vec![calculator.clone(), terminal]).await;
    let list = list_where(&mut tls, &mut reader, |l| l.active != StreamSource::None {}).await;
    assert_eq!(list.active, StreamSource::Window { id: 3 }, "a new window gets a new ID");
    assert_eq!(list.windows[0].title, "Calculator");
    until(&mut tls, &mut reader, Kind::ParameterSets).await;
    assert_eq!(screen.targets.lock().unwrap().last(), Some(&window_target(calculator.key)));
}

/// The real window path: the GNOME Shell extension lists the probe window, Mutter streams it
/// alone, a click lands in it at the stream's place, and its full-screen button works. Run
/// through `scripts/headless-test.sh`, which installs this checkout's extension.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs scripts/headless-test.sh"]
async fn the_gnome_windows_are_listed_streamed_and_commanded() {
    let Some(probe) = std::env::var_os("SILL_TEST_PROBE_LOG") else {
        eprintln!("skipped: run through scripts/headless-test.sh");
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sill_core=debug,sill_linux=debug,sill_media=debug")
        .with_test_writer()
        .try_init();
    tokio::time::timeout(Duration::from_secs(30), gnome_windows(probe.into())).await.expect("done within 30 s");
}

async fn gnome_windows(probe: std::path::PathBuf) {
    let desktop = sill_linux::gnome_desktop::GnomeDesktop::connect().await.expect("the extension runs");
    let screen = sill_linux::gnome_screen::GnomeScreen::new().unwrap();
    let t = start_host_on(Arc::new(screen), Arc::new(desktop)).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    let is_probe = |w: &&sill_protocol::messages::WindowInfo| w.title == "Sill input probe";

    let list = list_where(&mut tls, &mut reader, |l| l.windows.iter().any(|w| is_probe(&w))).await;
    let window = list.windows.iter().find(is_probe).unwrap().clone();
    assert_eq!(window.bundle_id, "io.github.shinben0327.SillLinux.InputProbe");
    assert_eq!((window.width, window.height), (1280, 800), "full screen on the 1280×800 monitor");
    let thumb = until(&mut tls, &mut reader, Kind::Thumbnail).await;
    let (id, jpeg) = sill_protocol::blobs::decode_thumbnail(&thumb.payload).unwrap();
    assert_eq!((id, &jpeg[..2]), (window.id, &[0xFF, 0xD8][..]), "a JPEG of the window");

    // Streamed alone: its own size, at scale 1.
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Window { id: window.id }))).await.unwrap();
    // What runs, and where the pointer is: left out of the picture, the device is told (the
    // window fills the monitor, so the pointer is over it).
    let (mut running, mut pointer) = (None, None);
    while running.is_none() || pointer.is_none() {
        let m = next_message(&mut tls, &mut reader, true).await;
        match m.kind {
            Kind::HostSettings => {
                running = running.or(messages::decode::<HostSettingsState>(&m.payload).unwrap().stream);
            }
            Kind::MacPointer => pointer = messages::decode::<MacPointer>(&m.payload),
            _ => {}
        }
    }
    let running = running.unwrap();
    assert_eq!((running.width, running.height), (1280, 800));
    let pointer = pointer.unwrap();
    assert_eq!((pointer.inside, pointer.seen), (Some(true), Some(0)), "{pointer:?}");

    // A click a quarter of the way in lands there in the window.
    let input = |event: serde_json::Value| send(Kind::Input, serde_json::to_vec(&event).unwrap());
    tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftDown", "x": 0.25, "y": 0.25}}))).await.unwrap();
    tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftUp", "x": 0.25, "y": 0.25}}))).await.unwrap();
    let mut log = String::new();
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        log = std::fs::read_to_string(&probe).unwrap();
        if log.contains("PRESS 1 1 320 200") {
            break;
        }
    }
    assert!(log.contains("PRESS 1 1 320 200"), "a click at the window's quarter point:\n{log}");

    // Its full-screen button: out of full screen (smaller), then back in.
    let full_screen = WindowCommand { id: window.id, action: messages::WindowAction::FullScreen };
    tls.write_all(&send(Kind::WindowCommand, messages::encode(&full_screen))).await.unwrap();
    let list =
        list_where(&mut tls, &mut reader, |l| l.windows.iter().find(is_probe).is_some_and(|w| w.width < 1280)).await;
    assert_eq!(list.active, StreamSource::Window { id: window.id }, "still streamed, same ID");
    // The stream follows the window's new size, and the devices' Settings say so.
    let smaller = loop {
        let m = until(&mut tls, &mut reader, Kind::HostSettings).await;
        if let Some(stream) = messages::decode::<HostSettingsState>(&m.payload).unwrap().stream {
            if stream.width < 1280 {
                break stream;
            }
        }
    };
    let now = list.windows.iter().find(is_probe).unwrap();
    let even = |v: i64| v + v % 2;
    assert_eq!((smaller.width, smaller.height), (even(now.width), even(now.height)), "the frame alone, no shadows");
    // A click lands in the frame at the same place, past the shadows Mutter's picture has.
    tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftDown", "x": 0.5, "y": 0.75}}))).await.unwrap();
    tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftUp", "x": 0.5, "y": 0.75}}))).await.unwrap();
    #[allow(clippy::cast_precision_loss)]
    let (x, y) = (smaller.width as f64 * 0.5, smaller.height as f64 * 0.75);
    let landed = |log: &str| {
        log.lines().filter_map(|l| l.strip_prefix("PRESS 1 1 ")).any(|l| {
            let p: Vec<f64> = l.split(' ').map(|v| v.parse().unwrap()).collect();
            (p[0] - x).abs() <= 1.0 && (p[1] - y).abs() <= 1.0
        })
    };
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        log = std::fs::read_to_string(&probe).unwrap();
        if landed(&log) {
            break;
        }
    }
    assert!(landed(&log), "a click at ({x}, {y}) in the frame:\n{log}");
    // Sized to the device's panel (text scale 1), then put back when nothing streams.
    let before = (now.width, now.height);
    let viewport = serde_json::json!({"width": 500, "height": 300, "scale": 1.0});
    tls.write_all(&send(Kind::Viewport, serde_json::to_vec(&viewport).unwrap())).await.unwrap();
    list_where(&mut tls, &mut reader, |l| {
        l.windows.iter().find(is_probe).is_some_and(|w| (w.width, w.height) == (500, 300))
    })
    .await;
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::None {}))).await.unwrap();
    list_where(&mut tls, &mut reader, |l| {
        l.windows.iter().find(is_probe).is_some_and(|w| (w.width, w.height) == before)
    })
    .await;

    tls.write_all(&send(Kind::WindowCommand, messages::encode(&full_screen))).await.unwrap();
    list_where(&mut tls, &mut reader, |l| l.windows.iter().find(is_probe).is_some_and(|w| w.width == 1280)).await;
}

/// Sets the headless shell's one monitor to `scale` (GNOME's 133 % is 1.3333333730697632).
/// Sets the monitor's scale to the one Mutter offers for its mode nearest `wanted`, within 0.01,
/// and returns it; `None`, changing nothing, when it offers none that near (each Mutter lists its
/// own: 46 leaves 4/3 out for 1280×800, 50 has it).
fn apply_monitor_scale(wanted: f64) -> Option<f64> {
    let call = |method: &str, args: &[&str]| {
        let out = std::process::Command::new("gdbus")
            .args(["call", "--session", "-d", "org.gnome.Mutter.DisplayConfig", "-o"])
            .args(["/org/gnome/Mutter/DisplayConfig", "-m"])
            .arg(format!("org.gnome.Mutter.DisplayConfig.{method}"))
            .args(args)
            .output()
            .expect("gdbus runs");
        assert!(out.status.success(), "{method}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    let state = call("GetCurrentState", &[]);
    let serial = state.trim_start_matches("(uint32 ").split(',').next().unwrap().to_owned();
    let quoted: Vec<&str> = state.split('\'').collect();
    let (connector, mode) = (quoted[1], *quoted.iter().find(|q| q.contains('@')).unwrap());
    // The mode's tuple: ('1280x800@60.000', 1280, 800, 60.0, 1.0, [1.0, 1.25, …], {…}).
    let after = &state[state.find(&format!("'{mode}'")).unwrap()..];
    let list = &after[after.find('[').unwrap() + 1..after.find(']').unwrap()];
    let scale = list
        .split(',')
        .filter_map(|v| v.trim().parse::<f64>().ok())
        .min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()))
        .filter(|s| (s - wanted).abs() < 0.01)?;
    let config = format!("[(0, 0, {scale}, 0, true, [('{connector}', '{mode}', @a{{sv}} {{}})])]");
    call("ApplyMonitorsConfig", &[&serial, "1", &config, "@a{sv} {}"]);
    Some(scale)
}

/// The monitor at a scale until dropped, then at 1 again, for the tests after.
struct MonitorScale;

impl MonitorScale {
    fn set(wanted: f64) -> Option<MonitorScale> {
        apply_monitor_scale(wanted).map(|_| MonitorScale)
    }
}

impl Drop for MonitorScale {
    fn drop(&mut self) {
        apply_monitor_scale(1.0);
    }
}

#[tokio::test]
#[ignore = "needs GNOME: run through scripts/headless-test.sh"]
async fn a_window_streams_whole_at_a_fractional_scale() {
    let Some(probe) = std::env::var_os("SILL_TEST_PROBE_LOG") else {
        eprintln!("skipped: run through scripts/headless-test.sh");
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sill_core=debug,sill_linux=debug,sill_media=debug")
        .with_test_writer()
        .try_init();
    let Some(scale) = MonitorScale::set(4.0 / 3.0) else {
        eprintln!("skipped: this Mutter offers no 133 % for the headless monitor");
        return;
    };
    let done = tokio::time::timeout(Duration::from_secs(30), fractional_window(probe.into())).await;
    drop(scale);
    done.expect("done within 30 s");
}

/// At 133 % Mutter draws a window into its picture at 2: the window is still sent whole, at
/// 133 %, and a click lands where it was aimed (2026-12-07: devices saw the top left two thirds).
async fn fractional_window(probe: std::path::PathBuf) {
    let desktop = sill_linux::gnome_desktop::GnomeDesktop::connect().await.expect("the extension runs");
    let screen = sill_linux::gnome_screen::GnomeScreen::new().unwrap();
    let t = start_host_on(Arc::new(screen), Arc::new(desktop)).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    let is_probe = |w: &&sill_protocol::messages::WindowInfo| w.title == "Sill input probe";
    let list = list_where(&mut tls, &mut reader, |l| {
        l.windows.iter().find(is_probe).is_some_and(|w| (w.width, w.height) == (960, 600))
    })
    .await;
    let window = list.windows.iter().find(is_probe).unwrap().clone();

    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Window { id: window.id }))).await.unwrap();
    let running = loop {
        let m = until(&mut tls, &mut reader, Kind::HostSettings).await;
        if let Some(stream) = messages::decode::<HostSettingsState>(&m.payload).unwrap().stream {
            break stream;
        }
    };
    assert_eq!((running.width, running.height), (1280, 800), "960×600 at 133 %, all of it");

    let input = |event: serde_json::Value| send(Kind::Input, serde_json::to_vec(&event).unwrap());
    for (fx, fy, want) in [(0.25, 0.25, "PRESS 1 1 240 150"), (0.75, 0.75, "PRESS 1 1 720 450")] {
        tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftDown", "x": fx, "y": fy}}))).await.unwrap();
        tls.write_all(&input(serde_json::json!({"pointer": {"_0": "leftUp", "x": fx, "y": fy}}))).await.unwrap();
        let mut log = String::new();
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            log = std::fs::read_to_string(&probe).unwrap();
            if log.contains(want) {
                break;
            }
        }
        assert!(log.contains(want), "a click at ({fx}, {fy}): {want}\n{log}");
    }
}

#[tokio::test]
async fn the_installed_apps_and_their_icons_reach_a_device() {
    let mut apps = sill_core::apps::Apps::default();
    apps.list.push(sill_protocol::messages::AppInfo {
        name: "Text Editor".into(),
        bundle_id: "org.gnome.TextEditor".into(),
    });
    apps.icons.insert("org.gnome.TextEditor".into(), vec![0x89, b'P', b'N', b'G']);
    let desktop = Arc::new(FakeDesktop { apps, ..FakeDesktop::default() });
    let t = start_host_on(Arc::new(NoScreen), desktop).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    // The list comes with the catalog, or right after it once the first look is done; an app's
    // icon always comes before a list that names it.
    let mut icon = None;
    loop {
        let m = next_message(&mut tls, &mut reader, true).await;
        match m.kind {
            Kind::AppIcon => {
                icon = sill_protocol::blobs::decode_icon(&m.payload).map(|(id, png)| (id.to_owned(), png.to_vec()));
            }
            Kind::AppList => {
                let list: Vec<sill_protocol::messages::AppInfo> = messages::decode(&m.payload).unwrap();
                if list.is_empty() {
                    continue;
                }
                assert_eq!(list[0].bundle_id, "org.gnome.TextEditor");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(icon, Some(("org.gnome.TextEditor".to_owned(), vec![0x89, b'P', b'N', b'G'])));
}

#[tokio::test]
async fn a_streamed_window_is_sized_to_the_device_and_put_back() {
    let screen = Arc::new(FakeScreen::default());
    let one = DesktopWindow { x: 100, y: 50, ..window(1, "One", "org.example.One") };
    let two = window(2, "Two", "org.example.Two");
    let desktop = Arc::new(FakeDesktop { initial: vec![one.clone(), two.clone()], ..FakeDesktop::default() });
    let t = start_host_on(Arc::clone(&screen) as Arc<dyn Screen>, Arc::clone(&desktop) as Arc<dyn Desktop>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    list_where(&mut tls, &mut reader, |l| l.windows.len() == 2).await;

    // A 390×700 pt panel at text scale 1, then window One: sized to it, top left kept.
    let viewport = serde_json::json!({"width": 390, "height": 700, "scale": 1.0});
    tls.write_all(&send(Kind::Viewport, serde_json::to_vec(&viewport).unwrap())).await.unwrap();
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Window { id: 1 }))).await.unwrap();
    let place = |x, y, width, height| WindowAction::Place(sill_core::fit::Rect { x, y, width, height });
    let acted = desktop.acted(2).await;
    assert!(acted.contains(&(1, place(100, 50, 390, 700))), "{acted:?}");
    assert!(acted.contains(&(1, WindowAction::Activate)), "{acted:?}");

    // It took the size. Window Two next: One goes back to its own frame, Two is sized.
    desktop.show(vec![DesktopWindow { width: 390, height: 700, ..one.clone() }, two.clone()]).await;
    list_where(&mut tls, &mut reader, |l| l.windows.first().is_some_and(|w| w.width == 390)).await;
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Window { id: 2 }))).await.unwrap();
    let acted = desktop.acted(5).await;
    assert!(acted[2..].contains(&(1, place(100, 50, 800, 600))), "One goes back: {acted:?}");
    assert!(acted[2..].contains(&(2, place(0, 0, 390, 700))), "Two is sized: {acted:?}");

    // The host quits: Two goes back before the coordinator returns.
    desktop.show(vec![DesktopWindow { width: 390, height: 700, ..two.clone() }, one]).await;
    list_where(&mut tls, &mut reader, |l| l.windows.first().is_some_and(|w| w.id == 2 && w.width == 390)).await;
    t.events.send(sill_core::session::Event::Shutdown).await.unwrap();
    assert_eq!(desktop.acted(6).await.last(), Some(&(2, place(0, 0, 800, 600))));
}

/// A clipboard that keeps what it is set to and copies what the test sends.
#[derive(Default)]
struct FakeBoard {
    set: Arc<std::sync::Mutex<Vec<String>>>,
    copies: Arc<std::sync::Mutex<Option<mpsc::Sender<String>>>>,
}

struct FakeOpenBoard(Arc<std::sync::Mutex<Vec<String>>>);

impl OpenBoard for FakeOpenBoard {
    fn set(&self, text: String) {
        self.0.lock().unwrap().push(text);
    }
}

impl Board for FakeBoard {
    fn available(&self) -> bool {
        true
    }
    fn open(&self, copies: mpsc::Sender<String>) -> Work<Box<dyn OpenBoard>> {
        *self.copies.lock().unwrap() = Some(copies);
        let open = FakeOpenBoard(Arc::clone(&self.set));
        Box::pin(async move { Ok(Box::new(open) as Box<dyn OpenBoard>) })
    }
}

#[tokio::test]
async fn the_clipboard_is_shared_between_the_desktop_and_devices() {
    let board = Arc::new(FakeBoard::default());
    let t = start_host_full(Arc::new(NoScreen), Arc::new(NoDesktop), Arc::clone(&board) as Arc<dyn Board>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let send = |kind, payload: &[u8]| Message::new(kind, payload.to_vec()).to_bytes().unwrap();
    let mut devices = Vec::new();
    for _ in 0..2 {
        let device = Identity::generate();
        let mut tls =
            dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
        let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
        let list: WindowList = messages::decode(&until(&mut tls, &mut reader, Kind::WindowList).await.payload).unwrap();
        assert_eq!(list.clipboard, Some(1), "the host says it shares the clipboard");
        until(&mut tls, &mut reader, Kind::AppList).await;
        tls.write_all(&send(Kind::Clipboard, b"{}")).await.unwrap();
        devices.push((tls, reader));
    }

    // Copied on the desktop: both devices get it.
    let desktop = loop {
        if let Some(tx) = board.copies.lock().unwrap().clone() {
            break tx;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    // The second subscription may still be on its way: wait for the hub to have both.
    tokio::time::sleep(Duration::from_millis(100)).await;
    desktop.send("copied".into()).await.unwrap();
    for (tls, reader) in &mut devices {
        let m = until(tls, reader, Kind::Clipboard).await;
        assert_eq!(m.payload, br#"{"text":"copied"}"#);
    }

    // The first device's text: the desktop's clipboard, and the second device's.
    let (tls, _) = &mut devices[0];
    tls.write_all(&send(Kind::Clipboard, br#"{"text":"from a phone"}"#)).await.unwrap();
    let (tls, reader) = &mut devices[1];
    assert_eq!(until(tls, reader, Kind::Clipboard).await.payload, br#"{"text":"from a phone"}"#);
    assert_eq!(*board.set.lock().unwrap(), ["from a phone"]);
}

/// A desktop that reports its pointer and takes gestures: the test moves the pointer and changes
/// its picture through the channel the coordinator gives it.
#[derive(Default)]
struct PointerDesktop {
    events: std::sync::Mutex<Option<mpsc::Sender<PointerEvent>>>,
    gestures: std::sync::Mutex<Vec<String>>,
}

impl PointerDesktop {
    /// The coordinator's channel, once it watches.
    async fn watched(&self) -> mpsc::Sender<PointerEvent> {
        for _ in 0..200 {
            if let Some(tx) = self.events.lock().unwrap().clone() {
                return tx;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the coordinator never watched the pointer");
    }
}

impl Desktop for PointerDesktop {
    fn watch(&self, _updates: mpsc::Sender<Vec<DesktopWindow>>) -> Work<()> {
        Box::pin(async { Ok(()) })
    }
    fn act(&self, _key: u64, _action: WindowAction) -> Work<bool> {
        Box::pin(async { Ok(true) })
    }
    fn launch(&self, _app_id: &str) -> Work<bool> {
        Box::pin(async { Ok(false) })
    }
    fn apps(&self) -> Work<sill_core::apps::Apps> {
        Box::pin(async { Ok(sill_core::apps::Apps::default()) })
    }
    fn thumbnail(&self, _key: u64, _width: u32, _height: u32) -> Work<Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }
    fn reports_pointer(&self) -> bool {
        true
    }
    fn pointer(&self, events: mpsc::Sender<PointerEvent>) -> Work<()> {
        *self.events.lock().unwrap() = Some(events.clone());
        Box::pin(async move {
            events.closed().await;
            Ok(())
        })
    }
    fn takes_gestures(&self) -> bool {
        true
    }
    fn gesture(&self, gesture: &str) -> Work<String> {
        self.gestures.lock().unwrap().push(gesture.to_owned());
        Box::pin(async { Ok("the overview".to_owned()) })
    }
}

#[tokio::test]
async fn devices_draw_the_pointer_where_the_desktop_has_it_and_gestures_reach_it() {
    let screen = Arc::new(FakeScreen::default());
    let desktop = Arc::new(PointerDesktop::default());
    let t = start_host_on(Arc::clone(&screen) as Arc<dyn Screen>, Arc::clone(&desktop) as Arc<dyn Desktop>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let fingerprint = Some(*t.host.identity().fingerprint());
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    let (a, b) = (Identity::generate(), Identity::generate());
    let mut tls_a = dial(t.addr, &a, sill_protocol::ALPN_SESSION, fingerprint).await.unwrap();
    let mut tls_b = dial(t.addr, &b, sill_protocol::ALPN_SESSION, fingerprint).await.unwrap();
    let (mut reader_a, mut reader_b) =
        (MessageReader::new(caps::MAX_FRAME_PAYLOAD), MessageReader::new(caps::MAX_FRAME_PAYLOAD));
    let list: WindowList = messages::decode(&until(&mut tls_a, &mut reader_a, Kind::WindowList).await.payload).unwrap();
    assert_eq!(list.gestures, Some(1), "a desktop that takes gestures says so");
    until(&mut tls_a, &mut reader_a, Kind::AppList).await;
    until(&mut tls_b, &mut reader_b, Kind::AppList).await;

    // A streams the Desktop: the pointer is left out of the picture, and the desktop watched.
    tls_a.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    let pointer = desktop.watched().await;
    assert_eq!(*screen.pointer_apart.lock().unwrap(), [true]);
    let sprite = Sprite { png: vec![0x89, b'P', b'N', b'G'], hotspot: (4.0, 4.0), size: (24.0, 24.0) };
    pointer.send(PointerEvent::Shape(sprite)).await.unwrap();
    pointer.send(PointerEvent::Moved(295.0, 205.0)).await.unwrap();

    // Both devices get its picture and its place: the middle of the picture.
    let middle = MacPointer { x: Some(0.5), y: Some(0.5), inside: Some(true), seen: Some(0) };
    for (tls, reader) in [(&mut tls_a, &mut reader_a), (&mut tls_b, &mut reader_b)] {
        let shape = until(tls, reader, Kind::CursorShape).await;
        let shape = sill_protocol::blobs::decode_cursor_shape(&shape.payload).unwrap();
        assert_eq!((shape.hotspot, shape.size, shape.png), ((4.0, 4.0), (24.0, 24.0), &b"\x89PNG"[..]));
        let at: MacPointer = messages::decode(&until(tls, reader, Kind::MacPointer).await.payload).unwrap();
        assert_eq!(at, middle);
    }

    // A moves it: B sees where it went, A is sent nothing (it draws its own).
    // Input goes once the stream's size is known; the virtual devices' warm-up comes first.
    assert_eq!(screen.input.take(4).await.len(), 4);
    let input = |event: serde_json::Value| send(Kind::Input, serde_json::to_vec(&event).unwrap());
    tls_a.write_all(&input(serde_json::json!({"pointer": {"_0": "move", "x": 0.25, "y": 0.25}}))).await.unwrap();
    screen.input.take(1).await; // read by the host
    pointer.send(PointerEvent::Moved(147.5, 102.5)).await.unwrap();
    let at: MacPointer = messages::decode(&until(&mut tls_b, &mut reader_b, Kind::MacPointer).await.payload).unwrap();
    assert_eq!(at, MacPointer { x: Some(0.25), y: Some(0.25), ..middle });

    // After the settle the desktop's own mouse moves it: A is told again, with its one input.
    tokio::time::sleep(Duration::from_millis(400)).await;
    pointer.send(PointerEvent::Moved(442.5, 307.5)).await.unwrap();
    let at: MacPointer = messages::decode(&until(&mut tls_a, &mut reader_a, Kind::MacPointer).await.payload).unwrap();
    assert_eq!(at, MacPointer { x: Some(0.75), y: Some(0.75), inside: Some(true), seen: Some(1) });

    // A gesture reaches the desktop.
    let swipe = messages::TrackpadGesture { gesture: "swipeUp".into(), fingers: Some(3) };
    tls_a.write_all(&send(Kind::Gesture, messages::encode(&swipe))).await.unwrap();
    for _ in 0..200 {
        if !desktop.gestures.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*desktop.gestures.lock().unwrap(), ["swipeUp"]);
}

/// Waits until the remote door listens (`Some(port)`) or has closed (`None`).
async fn remote_door(host: &Host, open: bool) -> Option<u16> {
    for _ in 0..200 {
        let listening = host.reach().listening;
        if listening.is_some() == open {
            return listening;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the remote door did not {}", if open { "open" } else { "close" });
}

async fn session(addr: SocketAddr, device: &Identity, host: &Host) -> (TlsStream<TcpStream>, MessageReader) {
    let mut tls = dial(addr, device, sill_protocol::ALPN_SESSION, Some(*host.identity().fingerprint())).await.unwrap();
    tls.write_all(&Message::new(Kind::Hello, messages::encode(&Hello::default())).to_bytes().unwrap()).await.unwrap();
    (tls, MessageReader::new(caps::MAX_FRAME_PAYLOAD))
}

async fn mac_info(tls: &mut TlsStream<TcpStream>, reader: &mut MessageReader) -> sill_protocol::identity::MacInfo {
    let m = until(tls, reader, Kind::MacInfo).await;
    messages::decode::<sill_protocol::identity::SignedMacInfo>(&m.payload).unwrap().verified().unwrap().0
}

async fn goodbye(tls: &mut TlsStream<TcpStream>, reader: &mut MessageReader) -> String {
    messages::decode::<messages::Goodbye>(&until(tls, reader, Kind::Goodbye).await.payload).unwrap().reason
}

#[tokio::test]
async fn the_remote_door_pairs_follows_remote_access_and_says_why_it_closes() {
    let t = start_host().await;
    t.host.update_config(|c| c.remote_port = 0).unwrap(); // any free port, on 127.0.0.1
    tokio::spawn(sill_core::remote::run(
        Arc::clone(&t.host),
        t.events.clone(),
        sill_core::remote::Bind("127.0.0.1".parse().unwrap()),
    ));
    let mut events = t.host.subscribe();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(t.host.reach().listening, None, "Remote Access is off and no window is open");

    // A window opened here runs the door, Remote Access off or not: a device pairs through it.
    t.host.open_pairing(None);
    let port = remote_door(&t.host, true).await.unwrap();
    let remote: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let code = loop {
        if let HostEvent::PairingOffer { code, .. } = events.recv().await.unwrap() {
            break code;
        }
    };
    let device = Identity::generate();
    let host_fp = *t.host.identity().fingerprint();
    let key = tokio::task::spawn_blocking(move || proof::code_key(&code, &host_fp).unwrap()).await.unwrap();
    let typed = PairRequest {
        v: 1,
        method: "code".into(),
        proof: base64url::encode(&proof::device_proof(&key, device.fingerprint(), &host_fp)),
        name: "Away iPhone".into(),
        model: None,
        cable: None,
    };
    let mut result = pair_request(remote, &device, &typed).await.0;
    while result.reason.as_deref() == Some("busy") {
        tokio::time::sleep(Duration::from_millis(200)).await;
        result = pair_request(remote, &device, &typed).await.0;
    }
    assert!(result.ok, "paired at the remote door: {result:?}");
    // The window is used, so the door has no reason to run.
    remote_door(&t.host, false).await;

    // At home, a session that stays: it hears of Remote Access through kind 18 and is never cut off.
    let (mut home, mut home_reader) = session(t.addr, &device, &t.host).await;
    let first = mac_info(&mut home, &mut home_reader).await;
    assert!(!first.remote_access && first.addresses.is_empty());

    // Remote Access on: the door opens, and every device gets kind 18 again.
    t.host.update_config(|c| c.remote_access = true).unwrap();
    let port = remote_door(&t.host, true).await.unwrap();
    let remote: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let again = mac_info(&mut home, &mut home_reader).await;
    assert!(again.remote_access && !again.internet);
    assert_eq!(again.remote_port, port, "the port devices dial");
    assert!(again.issued_at > first.issued_at);

    // A session at the remote door gets its catalog with the same news.
    let (mut away, mut away_reader) = session(remote, &device, &t.host).await;
    assert_eq!(next_message(&mut away, &mut away_reader, true).await.kind, Kind::WindowList);
    assert!(mac_info(&mut away, &mut away_reader).await.remote_access);

    // Remote Access off: the remote session is told why; the home one carries on.
    t.host.update_config(|c| c.remote_access = false).unwrap();
    assert_eq!(goodbye(&mut away, &mut away_reader).await, "remoteOff");
    assert!(!mac_info(&mut home, &mut home_reader).await.remote_access);
    remote_door(&t.host, false).await;

    // While a window opened here runs the door, a paired device that dials it is told
    // `remoteOff`, not refused in the handshake.
    t.host.open_pairing(None);
    let port = remote_door(&t.host, true).await.unwrap();
    let (mut early, mut early_reader) = session(format!("127.0.0.1:{port}").parse().unwrap(), &device, &t.host).await;
    assert_eq!(goodbye(&mut early, &mut early_reader).await, "remoteOff");
    // Turning Remote Access on and off again closes the window, and with it the door.
    t.host.update_config(|c| c.remote_access = true).unwrap();
    t.host.update_config(|c| c.remote_access = false).unwrap();
    assert!(!t.host.pairing_open(), "Remote Access off closes a window opened here");
    remote_door(&t.host, false).await;

    // The home session never heard a goodbye.
    let ping = Message::new(Kind::Ping, 1.0f64.to_bits().to_be_bytes().to_vec()).to_bytes().unwrap();
    home.write_all(&ping).await.unwrap();
    assert_eq!(until(&mut home, &mut home_reader, Kind::Pong).await.kind, Kind::Pong);
}

/// Pairs `device` by a typed code through a window opened here, at the home door.
async fn pair_by_code(t: &TestHost, device: &Identity) {
    let mut events = t.host.subscribe();
    t.host.open_pairing(None);
    let code = loop {
        if let HostEvent::PairingOffer { code, .. } = events.recv().await.unwrap() {
            break code;
        }
    };
    let host_fp = *t.host.identity().fingerprint();
    let key = tokio::task::spawn_blocking(move || proof::code_key(&code, &host_fp).unwrap()).await.unwrap();
    let typed = PairRequest {
        v: 1,
        method: "code".into(),
        proof: base64url::encode(&proof::device_proof(&key, device.fingerprint(), &host_fp)),
        name: "Owner's iPhone".into(),
        model: None,
        cable: None,
    };
    // `busy`: the window paces its tries; try again after a moment.
    let mut result = pair_request(t.addr, device, &typed).await.0;
    while result.reason.as_deref() == Some("busy") {
        tokio::time::sleep(Duration::from_millis(200)).await;
        result = pair_request(t.addr, device, &typed).await.0;
    }
    assert!(result.ok, "{result:?}");
}

/// Everything that comes within `time`.
async fn drain(tls: &mut TlsStream<TcpStream>, reader: &mut MessageReader, time: Duration) -> Vec<Message> {
    let until = tokio::time::Instant::now() + time;
    let mut out = Vec::new();
    while let Ok(m) = tokio::time::timeout_at(until, next_message(tls, reader, true)).await {
        out.push(m);
    }
    out
}

/// Sets the lock's reading, as the witnesses would, and tells the coordinator.
async fn lock(t: &TestHost, r: sill_core::lock::Reading) {
    t.host.gate().set(r);
    t.events.send(sill_core::session::Event::LockChanged).await.unwrap();
}

#[tokio::test]
async fn a_locked_screen_shows_nothing_of_itself_and_nobody_types_at_it() {
    use sill_core::lock::Reading;
    let screen = Arc::new(FakeScreen::default());
    let notes = window(77, "Notes — Text Editor", "org.gnome.TextEditor");
    let apps = sill_core::apps::Apps {
        list: vec![messages::AppInfo { name: "Text Editor".into(), bundle_id: "org.gnome.TextEditor".into() }],
        icons: [("org.gnome.TextEditor".to_owned(), b"\x89PNG icon".to_vec())].into(),
    };
    let desktop = Arc::new(FakeDesktop { initial: vec![notes], apps, ..FakeDesktop::default() });
    let t = start_host_on(Arc::clone(&screen) as Arc<dyn Screen>, Arc::clone(&desktop) as Arc<dyn Desktop>).await;
    t.host.update_config(|c| c.require_pairing = false).unwrap();
    let owner = Identity::generate();
    pair_by_code(&t, &owner).await;
    let send = |kind, payload| Message::new(kind, payload).to_bytes().unwrap();
    let input = |event: serde_json::Value| send(Kind::Input, serde_json::to_vec(&event).unwrap());
    let click = |down: bool| {
        input(serde_json::json!({"pointer": {"_0": if down {"leftDown"} else {"leftUp"}, "x": 0.5, "y": 0.5}}))
    };

    // The owner (paired) and a guest (not paired) watch the window.
    let (mut owner_link, mut owner_in) = session(t.addr, &owner, &t.host).await;
    let guest = Identity::generate();
    let (mut guest_link, mut guest_in) = session(t.addr, &guest, &t.host).await;
    list_where(&mut owner_link, &mut owner_in, |l| l.windows.len() == 1).await;
    list_where(&mut guest_link, &mut guest_in, |l| l.windows.len() == 1).await;
    owner_link.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Window { id: 1 }))).await.unwrap();
    list_where(&mut owner_link, &mut owner_in, |l| l.active == StreamSource::Window { id: 1 }).await;
    assert!(matches!(screen.targets.lock().unwrap().last(), Some(Target::Window { key: 77, .. })));

    // The screen locks as GNOME locks it: Mutter ends the stream (its lock screen stops every
    // capture), then the witnesses say locked. The list loses its windows and says so, and the
    // placeholder streams, saying it.
    let ender = screen.events.lock().unwrap().clone().unwrap();
    ender.send(CaptureEvent::Ended("the session was closed".into())).await.unwrap();
    list_where(&mut owner_link, &mut owner_in, |l| l.active == StreamSource::None {}).await;
    lock(&t, Reading::ScreenLocked).await;
    for (tls, reader) in [(&mut owner_link, &mut owner_in), (&mut guest_link, &mut guest_in)] {
        let list = list_where(tls, reader, |l| l.locked == Some(true) && l.active == StreamSource::Desktop {}).await;
        assert!(list.windows.is_empty() && list.off_console.is_none() && list.clipboard.is_none());
    }
    let words = |target: Option<&Target>| match target {
        Some(Target::Placeholder(words)) => words.clone(),
        other => panic!("not the placeholder: {other:?}"),
    };
    let locked_words = words(screen.targets.lock().unwrap().last());
    assert!(locked_words.contains("is locked"), "{locked_words}");
    loop {
        let m = until(&mut owner_link, &mut owner_in, Kind::Frame).await;
        if m.is_keyframe {
            break; // the placeholder's picture
        }
    }

    // Nobody types at it, the owner neither: GNOME's lock screen takes no remote input.
    for link in [&mut guest_link, &mut owner_link] {
        link.write_all(&click(true)).await.unwrap();
        link.write_all(&click(false)).await.unwrap();
    }
    let taken = screen.input.take(1).await;
    assert!(taken.is_empty(), "nothing typed at the lock screen: {taken:?}");

    // A window and a launch: refused. The window list comes back to say what streams.
    let starts = screen.starts.load(Ordering::SeqCst);
    owner_link.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Window { id: 1 }))).await.unwrap();
    let list = list_where(&mut owner_link, &mut owner_in, |_| true).await;
    assert!(list.locked == Some(true) && list.active == StreamSource::Desktop {});
    let launch = LaunchApp { bundle_id: "org.gnome.TextEditor".into() };
    owner_link.write_all(&send(Kind::LaunchApp, messages::encode(&launch))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(screen.starts.load(Ordering::SeqCst), starts, "no window streams");
    assert!(desktop.launched.lock().unwrap().is_empty(), "no app opens");

    // Another user takes the screen: the placeholder starts again with its words, and nobody types.
    lock(&t, Reading::OffConsole).await;
    let list = list_where(&mut owner_link, &mut owner_in, |l| l.off_console == Some(true)).await;
    assert!(list.windows.is_empty() && list.locked == Some(true));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let away_words = words(screen.targets.lock().unwrap().last());
    assert!(away_words.contains("Another user"), "{away_words}");
    owner_link.write_all(&click(true)).await.unwrap();
    owner_link.write_all(&click(false)).await.unwrap();

    // A device that joins meanwhile gets the locked list and nothing of the desktop; neither does
    // anyone else (its join takes every thumbnail again, but not while locked).
    let late = Identity::generate();
    let (mut late_link, mut late_in) = session(t.addr, &late, &t.host).await;
    let seen = drain(&mut late_link, &mut late_in, Duration::from_millis(400)).await;
    let first: WindowList =
        messages::decode(&seen.iter().find(|m| m.kind == Kind::WindowList).unwrap().payload).unwrap();
    assert_eq!((first.locked, first.off_console, first.windows.len()), (Some(true), Some(true), 0));
    let seen_a = drain(&mut owner_link, &mut owner_in, Duration::from_millis(100)).await;
    for m in seen.iter().chain(&seen_a) {
        assert!(
            !matches!(m.kind, Kind::Thumbnail | Kind::AppIcon | Kind::AppList | Kind::CursorShape | Kind::MacPointer),
            "{:?} while locked",
            m.kind
        );
    }
    let typed = screen.input.take(1).await;
    assert!(typed.is_empty(), "nothing typed off console: {typed:?}");

    // Unlocked: the window streams again (as a restart: not brought forward), its thumbnail and
    // the apps come back, and the late device gets the icons and the apps it never had.
    lock(&t, Reading::Unlocked).await;
    let list = list_where(&mut owner_link, &mut owner_in, |l| l.active == StreamSource::Window { id: 1 }).await;
    assert_eq!((list.locked, list.windows.len()), (None, 1));
    assert!(matches!(screen.targets.lock().unwrap().last(), Some(Target::Window { key: 77, .. })));
    until(&mut owner_link, &mut owner_in, Kind::Thumbnail).await;
    until(&mut late_link, &mut late_in, Kind::AppIcon).await;
    until(&mut late_link, &mut late_in, Kind::AppList).await;
    let raised = desktop.acted(1).await.iter().filter(|(_, action)| *action == WindowAction::Activate).count();
    assert_eq!(raised, 1, "brought forward at the pick only");

    // And everyone types again, once the window's picture (and its virtual devices) are there.
    loop {
        let m = until(&mut guest_link, &mut guest_in, Kind::Frame).await;
        if m.is_keyframe {
            break;
        }
    }
    assert_eq!(screen.input.take(4).await.len(), 4, "the warm-up");
    guest_link.write_all(&click(true)).await.unwrap();
    let typed = screen.input.take(2).await;
    assert!(matches!(typed[..], [Action::Motion { .. }, Action::Button { down: true, .. }]), "{typed:?}");
}

#[tokio::test]
async fn the_desktop_steps_through_each_monitor_then_the_virtual_desktop() {
    use sill_core::displays::{Display, Monitor};
    let display = |connector: &str, x: f64, primary: bool| Display {
        connector: connector.into(),
        name: format!("{connector} screen"),
        primary,
        monitor: Monitor {
            scale: 1.0,
            refresh_hz: None,
            pixels: None,
            area: Some(sill_core::pointer::Area { x, y: 0.0, width: 1920.0, height: 1080.0 }),
        },
    };
    let screen = Arc::new(FakeScreen {
        displays: std::sync::Mutex::new(vec![display("DP-2", 1920.0, false), display("eDP-1", 0.0, true)]),
        ..FakeScreen::default()
    });
    let t = start_host_on(Arc::clone(&screen) as Arc<dyn Screen>, Arc::new(FakeDesktop::default())).await;
    t.host
        .update_config(|c| {
            c.virtual_desktop = true;
            c.require_pairing = false;
        })
        .unwrap();
    let device = Identity::generate();
    let (mut tls, mut reader) = session(t.addr, &device, &t.host).await;
    let send = |kind, payload: Vec<u8>| Message::new(kind, payload).to_bytes().unwrap();

    // Three stops, the primary monitor first; the Desktop streams it.
    let list = list_where(&mut tls, &mut reader, |l| l.desktop_displays == Some(3)).await;
    assert_eq!(list.desktop_display, Some(1));
    assert_eq!(list.desktop_virtual, Some(3));
    assert_eq!(list.desktop_display_names.unwrap(), ["eDP-1 screen", "DP-2 screen", "Virtual Desktop"]);
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    list_where(&mut tls, &mut reader, |l| l.active == StreamSource::Desktop {}).await;
    assert_eq!(screen.targets.lock().unwrap().last(), Some(&Target::Monitor("eDP-1".into())));

    // Each tap: the next stop, then the Virtual Desktop at the device's size, then back.
    tls.write_all(&send(Kind::NextDisplay, Vec::new())).await.unwrap();
    list_where(&mut tls, &mut reader, |l| l.desktop_display == Some(2)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(screen.targets.lock().unwrap().last(), Some(&Target::Monitor("DP-2".into())));
    tls.write_all(&send(Kind::NextDisplay, Vec::new())).await.unwrap();
    list_where(&mut tls, &mut reader, |l| l.desktop_display == Some(3)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(matches!(screen.targets.lock().unwrap().last(), Some(Target::Virtual { .. })));
    tls.write_all(&send(Kind::NextDisplay, Vec::new())).await.unwrap();
    list_where(&mut tls, &mut reader, |l| l.desktop_display == Some(1)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(screen.targets.lock().unwrap().last(), Some(&Target::Monitor("eDP-1".into())));
    // Its virtual monitor, still listed after it stopped, is never a stop (2026-12-07).
    tls.write_all(&send(Kind::SelectSource, messages::encode(&StreamSource::Desktop {}))).await.unwrap();
    let list = list_where(&mut tls, &mut reader, |l| l.active == StreamSource::Desktop {}).await;
    assert_eq!(list.desktop_displays, Some(3), "{:?}", list.desktop_display_names);

    // Locked: no stops, and a tap does nothing.
    lock(&t, sill_core::lock::Reading::ScreenLocked).await;
    let list = list_where(&mut tls, &mut reader, |l| l.locked == Some(true)).await;
    assert_eq!(list.desktop_displays, None);
}

/// The desktop's sound reaches a device that plays it: the epoch's format, then stamped packets.
/// Needs the cargo feature `sound` and a PipeWire or PulseAudio server to read (it only reads the
/// default output's monitor): `cargo test --features sound --test loopback -- --ignored sound`.
#[cfg(feature = "sound")]
#[tokio::test]
#[ignore = "reads the session's sound server"]
async fn the_desktop_sound_reaches_a_device_that_plays_it() {
    let t = start_host_on(Arc::new(FakeScreen::default()), Arc::new(FakeDesktop::default())).await;
    t.host
        .update_config(|c| {
            c.require_pairing = false;
            c.stream.send_audio = true;
        })
        .unwrap();
    let device = Identity::generate();
    let mut tls =
        dial(t.addr, &device, sill_protocol::ALPN_SESSION, Some(*t.host.identity().fingerprint())).await.unwrap();
    let hello = Hello { audio: Some(vec!["aac-eld".into()]), ..Hello::default() };
    tls.write_all(&Message::new(Kind::Hello, messages::encode(&hello)).to_bytes().unwrap()).await.unwrap();
    let mut reader = MessageReader::new(caps::MAX_FRAME_PAYLOAD);
    tls.write_all(&Message::new(Kind::SelectSource, messages::encode(&StreamSource::Desktop {})).to_bytes().unwrap())
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), until(&mut tls, &mut reader, Kind::Audio)).await.unwrap();
    let Some(sill_protocol::audio::AudioMessage::Format(format)) =
        sill_protocol::audio::AudioMessage::parse(&first.payload)
    else {
        panic!("the format first")
    };
    assert_eq!(format.codec.as_deref(), Some("aac-eld"));
    let mut seqs = Vec::new();
    while seqs.len() < 20 {
        let m = tokio::time::timeout(Duration::from_secs(5), until(&mut tls, &mut reader, Kind::Audio)).await.unwrap();
        let Some(sill_protocol::audio::AudioMessage::Packets(p)) =
            sill_protocol::audio::AudioMessage::parse(&m.payload)
        else {
            panic!("packets")
        };
        assert!((m.timestamp - sill_protocol::framing::now_seconds()).abs() < 1.0, "stamped near now");
        seqs.push(p.seq);
    }
    assert_eq!(seqs, (0..20).collect::<Vec<_>>(), "one packet a message, in order");
}
