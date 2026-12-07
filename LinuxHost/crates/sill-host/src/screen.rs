//! The screen as the coordinator sees it: start a stream of a source, get access units back,
//! ask for keyframes, change the bitrate, stop.
//!
//! [`GnomeScreen`] does it with Mutter ([`crate::mutter`]) and GStreamer ([`crate::capture`]).
//! Tests use a fake that makes synthetic access units, so the coordinator's stream logic is
//! tested without a desktop.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::capture::{self, CaptureEvent, Encoder, Pipeline};
use crate::input::InputSink;
use crate::mutter;

/// What to stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The primary monitor at its own size.
    Monitor,
    /// A virtual monitor of `width`×`height` pixels made for the device.
    Virtual {
        /// Pixels.
        width: u32,
        /// Pixels.
        height: u32,
    },
    /// One window by Mutter's window ID.
    Window(u64),
}

/// A request to start streaming.
#[derive(Debug, Clone)]
pub struct Request {
    /// The source.
    pub target: Target,
    /// Bits per second.
    pub bitrate: u32,
    /// Frame rate cap.
    pub fps: u32,
}

/// A stream that runs.
pub trait Running: Send {
    /// Asks for a keyframe soon.
    fn request_keyframe(&self);
    /// Changes the bitrate.
    fn set_bitrate(&self, bitrate: u32);
    /// Whether the encoder is a software one.
    fn software_encoder(&self) -> bool;
    /// The encoded size in pixels, once known.
    fn size(&self) -> Option<(u32, u32)>;
    /// Where input aimed at this stream goes, if anywhere.
    fn input(&self) -> Option<Arc<dyn InputSink>>;
    /// Stream pixels per logical pixel (the monitor's scale).
    fn scale(&self) -> f64;
}

/// A future that starts a stream.
pub type Starting = Pin<Box<dyn Future<Output = Result<Box<dyn Running>>> + Send>>;

/// Something that can stream sources.
pub trait Screen: Send + Sync {
    /// Starts streaming `request`, sending what it makes to `events`.
    fn start(&self, request: Request, events: mpsc::Sender<CaptureEvent>) -> Starting;
}

/// The GNOME screen.
#[derive(Debug, Clone, Copy)]
pub struct GnomeScreen {
    encoder: Encoder,
}

impl GnomeScreen {
    /// The GNOME screen with the best encoder this machine has.
    pub fn new() -> Result<GnomeScreen> {
        let encoder = Encoder::best()?;
        tracing::info!("video encoder: {encoder:?}");
        Ok(GnomeScreen { encoder })
    }
}

struct GnomeRunning {
    session: Arc<mutter::Session>,
    pipeline: Pipeline,
    scale: f64,
}

impl Running for GnomeRunning {
    fn request_keyframe(&self) {
        self.pipeline.request_keyframe();
    }
    fn set_bitrate(&self, bitrate: u32) {
        self.pipeline.set_bitrate(bitrate);
    }
    fn software_encoder(&self) -> bool {
        self.pipeline.encoder().is_software()
    }
    fn size(&self) -> Option<(u32, u32)> {
        self.pipeline.size()
    }
    fn input(&self) -> Option<Arc<dyn InputSink>> {
        Some(Arc::clone(&self.session) as Arc<dyn InputSink>)
    }
    fn scale(&self) -> f64 {
        self.scale
    }
}

impl Drop for GnomeRunning {
    fn drop(&mut self) {
        // The pipeline stops in its own Drop; the Mutter session (and a virtual monitor) ends here.
        let session = Arc::clone(&self.session);
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn(async move { session.stop().await })),
            // Outside a runtime (the process is ending): Mutter ends the session itself when our
            // D-Bus connection closes.
            Err(_) => drop(session),
        }
    }
}

impl Screen for GnomeScreen {
    fn start(&self, request: Request, events: mpsc::Sender<CaptureEvent>) -> Starting {
        let encoder = self.encoder;
        Box::pin(async move {
            // A monitor's stream is in its pixels; a virtual monitor and a window are at scale 1.
            let scale = if request.target == Target::Monitor { mutter::primary_scale().await } else { 1.0 };
            let (source, size) = match request.target {
                Target::Monitor => (mutter::Source::Monitor(String::new()), None),
                Target::Virtual { width, height } => (mutter::Source::Virtual, Some((width, height))),
                Target::Window(id) => (mutter::Source::Window(id), None),
            };
            let session = Arc::new(mutter::Session::start(&source, mutter::CursorMode::Embedded).await?);
            let settings = capture::Settings { bitrate: request.bitrate, fps: request.fps, size };
            let pipeline = match Pipeline::start(session.node_id, encoder, settings, events) {
                Ok(p) => p,
                Err(e) => {
                    session.stop().await;
                    return Err(e);
                }
            };
            Ok(Box::new(GnomeRunning { session, pipeline, scale }) as Box<dyn Running>)
        })
    }
}

/// No screen: every start fails (a host without a desktop session, and tests that need none).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoScreen;

impl Screen for NoScreen {
    fn start(&self, _request: Request, _events: mpsc::Sender<CaptureEvent>) -> Starting {
        Box::pin(async { Err(anyhow::anyhow!("this host has no screen to stream")) })
    }
}
