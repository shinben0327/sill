//! GNOME's screen for [`sill_core::screen`] (ScreenCaptureKit on the Mac): a monitor, a window or
//! the Virtual Desktop through Mutter's ScreenCast ([`crate::mutter`]), encoded by
//! [`sill_media::video`]; input through the same remote-desktop session.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use sill_core::displays::Display;
use sill_core::input::InputSink;
use sill_core::quality::{self, Wanted};
use sill_core::screen::{window_pixels, Request, Running, Screen, Starting, Target};
use sill_core::video::{CaptureEvent, Frame};
use sill_media::video::{self as capture, Encoder, Pipeline};
use tokio::sync::mpsc;

use crate::mutter;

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
    /// For a window, its frame: Mutter takes a window's pointer positions in logical pixels from
    /// its buffer's top left, whatever the scale of its picture (2026-12-07: at 133 % a click
    /// aimed at the middle landed at twice its distance from the corner).
    frame: Option<Frame>,
    ran: Wanted,
    /// The source's size before scaling, when it is scaled.
    unscaled: Option<(u32, u32)>,
    /// A monitor's place on the desktop.
    area: Option<sill_core::pointer::Area>,
}

impl Running for GnomeRunning {
    fn request_keyframe(&self) {
        self.pipeline.request_keyframe();
    }
    fn set_bitrate(&self, knob: u32) {
        self.pipeline.set_bitrate(quality::bitrate_at(knob, self.ran.fps));
    }
    fn running(&self) -> Wanted {
        self.ran
    }
    fn input_size(&self) -> Option<(u32, u32)> {
        if let Some(frame) = self.frame {
            let side = |v: i32| u32::try_from(v).unwrap_or(0).max(1);
            return Some((side(frame.size.0), side(frame.size.1)));
        }
        self.unscaled.or_else(|| self.pipeline.size())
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
        if self.frame.is_some() {
            1.0 // positions in logical pixels
        } else {
            self.scale
        }
    }
    fn origin(&self) -> (u32, u32) {
        let at = |v: i32| u32::try_from(v).unwrap_or(0);
        self.frame.map_or((0, 0), |f| (at(f.offset.0), at(f.offset.1)))
    }
    fn area(&self) -> Option<sill_core::pointer::Area> {
        self.area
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

/// The placeholder, running.
struct StillRunning {
    pipeline: Pipeline,
    ran: Wanted,
}

impl Running for StillRunning {
    fn request_keyframe(&self) {
        self.pipeline.request_keyframe();
    }
    fn set_bitrate(&self, _knob: u32) {} // a black still needs no more
    fn running(&self) -> Wanted {
        self.ran
    }
    fn software_encoder(&self) -> bool {
        self.pipeline.encoder().is_software()
    }
    fn size(&self) -> Option<(u32, u32)> {
        self.pipeline.size()
    }
    fn input(&self) -> Option<Arc<dyn InputSink>> {
        None
    }
    fn scale(&self) -> f64 {
        1.0
    }
}

impl Screen for GnomeScreen {
    fn displays(&self) -> Pin<Box<dyn Future<Output = Vec<Display>> + Send>> {
        Box::pin(mutter::displays())
    }

    fn start(&self, request: Request, events: mpsc::Sender<CaptureEvent>) -> Starting {
        let encoder = self.encoder;
        Box::pin(async move {
            // A monitor's stream is in its pixels; a virtual monitor is at scale 1. `pixels` is the
            // picture before scaling, where it is known.
            let connector = match &request.target {
                Target::Monitor(connector) => connector.clone(),
                _ => String::new(),
            };
            let monitor = mutter::monitor(&connector).await;
            let (source, size, frame, scale, pixels) = match request.target {
                Target::Monitor(connector) => {
                    (mutter::Source::Monitor(connector), None, None, monitor.scale, monitor.pixels)
                }
                Target::Virtual { width, height } => (mutter::Source::Virtual, Some((width, height)), None, 1.0, None),
                Target::Window { key, frame, scale } => {
                    let pixels = frame.map(|f| window_pixels(f.size.0, f.size.1, scale));
                    (mutter::Source::Window(key), None, frame, scale, pixels)
                }
                Target::Placeholder(words) => {
                    // The monitor's shape, from Mutter's display settings (no capture); 1280×800
                    // when it does not say.
                    let size = monitor.area.map(|a| (a.width, a.height));
                    let (width, height) = sill_core::lock::placeholder_size(size);
                    let pipeline = Pipeline::still(width, height, &words, encoder, events)?;
                    return Ok(Box::new(StillRunning { pipeline, ran: request.wanted }) as Box<dyn Running>);
                }
            };
            let ran = quality::held(request.wanted, monitor.refresh_hz, encoder.is_software());
            let mut scale_to = pixels.and_then(|p| quality::scaled(p, scale, ran.capture_scale));
            let cursor = if request.pointer_apart { mutter::CursorMode::Hidden } else { mutter::CursorMode::Embedded };
            let session = Arc::new(mutter::Session::start(&source, cursor).await?);
            // A window is cut from Mutter's picture at the scale Mutter drew it, then sent at its
            // monitor's (or Standard): the size here, whatever the picture's scale turns out to be.
            let window =
                frame.map(|frame| capture::WindowCut { frame, picture_width: session.size.map(|s| s.0), scale });
            if window.is_some() {
                scale_to = scale_to.or(pixels);
            }
            let settings = capture::Settings {
                bitrate: quality::bitrate_at(ran.bitrate, ran.fps),
                fps: ran.fps,
                size,
                window,
                scale_to,
                prioritize_speed: ran.prioritize_speed,
            };
            let pipeline = match Pipeline::start(capture::Source::PipeWire(session.node_id), encoder, settings, events)
            {
                Ok(p) => p,
                Err(e) => {
                    session.stop().await;
                    return Err(e);
                }
            };
            let unscaled = scale_to.and(pixels);
            let area = if matches!(source, mutter::Source::Monitor(_)) { monitor.area } else { None };
            Ok(Box::new(GnomeRunning { session, pipeline, scale, frame, ran, unscaled, area }) as Box<dyn Running>)
        })
    }
}
