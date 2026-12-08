//! The clipboard through GNOME's own: two clipboard sessions of Mutter's, one standing in for an
//! app that copies and pastes, the other for the host. Needs a GNOME session, so it runs only
//! when asked, inside `scripts/headless-test.sh`.

use std::time::Duration;

use sill_core::clipboard::Board;
use sill_linux::gnome_clipboard::GnomeBoard;
use tokio::sync::mpsc;

async fn next(copies: &mut mpsc::Receiver<String>) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(5), copies.recv()).await.ok().flatten()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GNOME session: scripts/headless-test.sh"]
async fn text_goes_both_ways_through_the_gnome_clipboard() {
    let (host_tx, mut host_copies) = mpsc::channel(4);
    let (app_tx, mut app_copies) = mpsc::channel(4);
    let host = GnomeBoard.open(host_tx).await.expect("the host's clipboard session");
    let app = GnomeBoard.open(app_tx).await.expect("the app's clipboard session");

    // A device's text: the host offers it, and an app that pastes reads it from the host.
    host.set("from a device — é".into());
    assert_eq!(next(&mut app_copies).await.as_deref(), Some("from a device — é"));

    // Copied on the desktop: the host reads it, and never hears its own text back.
    app.set("copied on the desktop".into());
    assert_eq!(next(&mut host_copies).await.as_deref(), Some("copied on the desktop"));
    host.set("again".into());
    assert_eq!(next(&mut app_copies).await.as_deref(), Some("again"));
    assert!(
        tokio::time::timeout(Duration::from_millis(500), host_copies.recv()).await.is_err(),
        "the host's own text is not a copy"
    );
}
