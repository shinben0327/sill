//! The pointer and the gestures through the Sill GNOME Shell extension: where the pointer is, its
//! picture, its moves while watched, and the shell's views a gesture opens. Needs a GNOME session
//! with the extension, so it runs only when asked, inside `scripts/headless-test.sh`.

use std::time::Duration;

use futures_util::StreamExt as _;
use sill_core::input::{Action, InputSink as _};
use sill_linux::mutter::{self, CursorMode, Session, Source};
use sill_linux::shell::Shell;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GNOME session: scripts/headless-test.sh"]
async fn the_pointer_and_gestures_through_the_extension() {
    let shell = Shell::connect().await.expect("the extension runs");
    // A remote-desktop session moves the pointer, as a device's input does.
    let session = Session::start(&Source::Monitor(String::new()), CursorMode::Hidden).await.expect("a session");

    // The primary monitor's place on the desktop, the space the pointer is reported in.
    let monitor = mutter::primary_monitor().await;
    let area = monitor.area.expect("Mutter says where the monitor is");
    assert!((area.x, area.y) == (0.0, 0.0) && area.width > 0.0 && area.height > 0.0, "{area:?}");

    // Moves come while watched.
    let mut moves = shell.pointer_moves().await.unwrap();
    shell.watch_pointer(true).await.unwrap();
    let (x, y) = (area.width / 4.0, area.height / 2.0);
    session.apply(vec![Action::Motion { x: x * monitor.scale, y: y * monitor.scale }]).await.unwrap();
    let mut last = None;
    while let Ok(Some(p)) = tokio::time::timeout(Duration::from_secs(2), moves.next()).await {
        last = Some(p);
        if (p.0 - x).abs() < 1.0 && (p.1 - y).abs() < 1.0 {
            break;
        }
    }
    let last = last.expect("a PointerMoved while watched");
    assert!((last.0 - x).abs() < 1.0 && (last.1 - y).abs() < 1.0, "moved to {last:?}, not {x},{y}");
    let now = shell.pointer().await.unwrap();
    assert!((now.0 - x).abs() < 1.0 && (now.1 - y).abs() < 1.0, "the pointer is at {now:?}");

    // Its picture: a PNG of a sensible pointer size.
    // Over a window, which sets its own pointer; the picture comes with the next frame.
    let windows = shell.windows().await.unwrap();
    if let Some(w) = windows.iter().find(|w| w.on_active_workspace && !w.minimized) {
        let (cx, cy) = (f64::from(w.frame.x + w.frame.width / 2), f64::from(w.frame.y + w.frame.height / 2));
        session.apply(vec![Action::Motion { x: cx * monitor.scale, y: cy * monitor.scale }]).await.unwrap();
    }
    let mut sprite = None;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        sprite = shell.cursor_sprite().await.unwrap();
        if sprite.is_some() {
            break;
        }
    }
    let sprite = sprite.expect("a visible pointer has a picture");
    eprintln!("pointer: {} PNG bytes, hotspot {:?}, size {:?}", sprite.png.len(), sprite.hotspot, sprite.size);
    assert_eq!(&sprite.png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(sprite.size.0 >= 8.0 && sprite.size.0 <= 128.0, "a pointer's size: {:?}", sprite.size);
    assert!(sprite.hotspot.0 <= sprite.size.0 && sprite.hotspot.1 <= sprite.size.1);

    // Unwatched, no more moves.
    shell.watch_pointer(false).await.unwrap();
    while tokio::time::timeout(Duration::from_millis(100), moves.next()).await.is_ok() {}
    session.apply(vec![Action::Motion { x: 10.0, y: 10.0 }]).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(500), moves.next()).await.is_err(), "no moves unwatched");

    // Gestures open and close the shell's views; Show Desktop puts the windows away and back.
    let gesture = |name: &'static str| {
        let shell = shell.clone();
        async move {
            let did = shell.gesture(name).await.unwrap();
            eprintln!("{name} → {did}");
            tokio::time::sleep(Duration::from_millis(400)).await; // the shell's animation
            did
        }
    };
    // GNOME 46 shows the overview when the shell starts (later ones not when headless): begin from
    // the desktop either way.
    let start = gesture("swipeDown").await;
    assert!(start == "closes the overview" || start.starts_with("nothing: "), "{start}");
    assert_eq!(gesture("swipeUp").await, "the overview");
    assert_eq!(gesture("swipeUp").await, "nothing: the overview is open");
    assert_eq!(gesture("swipeDown").await, "closes the overview");
    assert_eq!(gesture("pinch").await, "the apps");
    assert_eq!(gesture("spread").await, "closes the apps");
    let side = gesture("swipeLeft").await;
    assert!(side == "the workspace on the right" || side.starts_with("nothing: no workspace"), "{side}");
    if side == "the workspace on the right" {
        assert_eq!(gesture("swipeRight").await, "the workspace on the left");
    }
    let windows = shell.windows().await.unwrap();
    if windows.iter().any(|w| w.on_active_workspace && !w.minimized) {
        assert_eq!(gesture("spread").await, "the desktop");
        assert!(shell.windows().await.unwrap().iter().all(|w| w.minimized || !w.on_active_workspace));
        assert_eq!(gesture("pinch").await, "the windows back");
        let after = shell.windows().await.unwrap();
        for w in windows.iter().filter(|w| !w.minimized) {
            assert!(after.iter().any(|a| a.id == w.id && !a.minimized), "window {} is back", w.id);
        }
    }
    assert_eq!(gesture("twirl").await, "nothing: not a gesture this host knows");
    session.stop().await;
}
