//! GNOME's clipboard for [`sill_core::clipboard`] (`HostClipboard` on the Mac): Mutter's
//! remote-desktop session announces each copy and hands over its text, and takes what a device
//! copied as the next selection.

use anyhow::Result;
use futures_util::StreamExt as _;
use sill_core::clipboard::{text_type, Board, OpenBoard, OFFER_TYPES, READ_TIMEOUT};
use sill_core::desktop::Work;
use sill_protocol::messages::Clipboard;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

use crate::mutter::{ClipboardSession, ClipboardSignal};

/// GNOME's clipboard, through Mutter's remote-desktop interface.
#[derive(Debug, Default, Clone, Copy)]
pub struct GnomeBoard;

impl Board for GnomeBoard {
    fn available(&self) -> bool {
        true
    }

    fn open(&self, copies: mpsc::Sender<String>) -> Work<Box<dyn OpenBoard>> {
        Box::pin(async move {
            let session = ClipboardSession::start().await?;
            let signals = session.signals().await?;
            let (set_tx, set_rx) = mpsc::unbounded_channel();
            tokio::spawn(serve(session, signals, set_rx, copies));
            Ok(Box::new(GnomeOpen { set: set_tx }) as Box<dyn OpenBoard>)
        })
    }
}

struct GnomeOpen {
    set: mpsc::UnboundedSender<String>,
}

impl OpenBoard for GnomeOpen {
    fn set(&self, text: String) {
        let _ = self.set.send(text);
    }
}

/// Runs a clipboard session until its handle is dropped (then stops it) or Mutter ends it.
async fn serve(
    session: ClipboardSession,
    mut signals: impl futures_util::Stream<Item = ClipboardSignal> + Unpin,
    mut set: mpsc::UnboundedReceiver<String>,
    copies: mpsc::Sender<String>,
) {
    let session = std::sync::Arc::new(session);
    // The text this session offers now, for apps that paste it.
    let mut offered: Option<std::sync::Arc<str>> = None;
    loop {
        tokio::select! {
            text = set.recv() => {
                let Some(text) = text else { break };
                match session.offer(&OFFER_TYPES).await {
                    Ok(()) => offered = Some(text.into()),
                    Err(e) => tracing::warn!("could not set the clipboard: {e:#}"),
                }
            }
            signal = signals.next() => match signal {
                None => {
                    tracing::warn!("the clipboard session ended");
                    break;
                }
                Some(ClipboardSignal::Owner(change)) if change.ours => {}
                Some(ClipboardSignal::Owner(change)) => {
                    offered = None;
                    let Some(mime) = text_type(&change.mime_types) else { continue };
                    // In order: a read finishes before the next copy's (Mutter takes one at a time).
                    match tokio::time::timeout(READ_TIMEOUT, read(&session, mime)).await {
                        Ok(Ok(Some(text))) => {
                            if copies.send(text).await.is_err() {
                                break;
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(e)) => tracing::debug!("could not read a copy: {e:#}"),
                        Err(_) => tracing::debug!("a copy's text did not come within {READ_TIMEOUT:?}"),
                    }
                }
                Some(ClipboardSignal::Transfer { mime_type, serial }) => {
                    let text = offered.clone().filter(|_| OFFER_TYPES.iter().any(|t| t.eq_ignore_ascii_case(&mime_type)));
                    let session = std::sync::Arc::clone(&session);
                    // Each paste on its own: a slow app does not hold up the next copy.
                    tokio::spawn(async move { transfer(&session, serial, text.as_deref()).await });
                }
            },
        }
    }
    session.stop().await;
}

/// A copy's text: at most [`Clipboard::MAX_TEXT_BYTES`] and one more byte, so a longer one is
/// known to be too long (and is then sent as nothing). `None` for text that is not UTF-8.
async fn read(session: &ClipboardSession, mime: &str) -> Result<Option<String>> {
    let fd = session.read(mime).await?;
    let mut pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(fd)?;
    let mut bytes = Vec::new();
    let limit = u64::try_from(Clipboard::MAX_TEXT_BYTES + 1).unwrap_or(u64::MAX);
    (&mut pipe).take(limit).read_to_end(&mut bytes).await?;
    Ok(String::from_utf8(bytes).ok())
}

/// Answers an app that pastes this session's text.
async fn transfer(session: &ClipboardSession, serial: u32, text: Option<&str>) {
    let Some(text) = text else {
        let _ = session.written(serial, false).await;
        return;
    };
    let wrote = async {
        let fd = session.write(serial).await?;
        let mut pipe = tokio::net::unix::pipe::Sender::from_owned_fd(fd)?;
        pipe.write_all(text.as_bytes()).await?;
        pipe.flush().await?;
        anyhow::Ok(())
    };
    let ok = match tokio::time::timeout(READ_TIMEOUT, wrote).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            tracing::debug!("could not paste: {e:#}");
            false
        }
        Err(_) => false,
    };
    let _ = session.written(serial, ok).await;
}
