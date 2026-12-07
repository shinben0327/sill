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

use crate::capture::{self, CaptureEvent, Crop, Encoder, Pipeline};
use crate::input::InputSink;
use crate::mutter;
use crate::quality::{self, Wanted};

/// What to stream.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// The monitor on this connector (`""`: the primary one) at its own size.
    Monitor(String),
    /// A virtual monitor of `width`×`height` pixels made for the device.
    Virtual {
        /// Pixels.
        width: u32,
        /// Pixels.
        height: u32,
    },
    /// The placeholder that stands for a locked screen ([`crate::lock`]): a dark still with the
    /// primary monitor's shape and these words in the middle. Nothing is captured, and input goes
    /// nowhere.
    Placeholder(String),
    /// One window.
    Window {
        /// Mutter's window ID.
        key: u64,
        /// The window's frame within Mutter's picture ([`window_crop`]); `None` sends all of it.
        ///
        /// Mutter streams a window as a picture of its monitor's size with the window's buffer,
        /// shadows included, at the top left, and takes pointer positions in that picture.
        crop: Option<Crop>,
        /// Stream pixels per logical pixel (the window's monitor's scale).
        scale: f64,
    },
}

/// The smallest frame the encoders take (NVENC's HEVC minimum); a smaller window sits in the top
/// left corner of a frame this size.
pub const MIN_FRAME: (u32, u32) = (144, 48);

/// Where a window's frame is in Mutter's picture of it: `offset` is the frame's top left from its
/// buffer's (the shadows' width), `size` the frame, both in logical pixels.
pub fn window_crop(offset: (i32, i32), size: (i32, i32), scale: f64) -> Crop {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=8192
    let px = |logical: i32| (f64::from(logical.max(0)) * scale).round().min(8192.0) as u32;
    let (width, height) = window_pixels(size.0, size.1, scale);
    Crop { left: px(offset.0), top: px(offset.1), width, height }
}

/// A window's stream size: its frame (logical pixels) at its monitor's scale, rounded up to even
/// numbers (4:2:0 video halves both) and at least [`MIN_FRAME`].
pub fn window_pixels(width: i32, height: i32, scale: f64) -> (u32, u32) {
    let px = |logical: i32, min: u32| {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let pixels = (f64::from(logical.max(1)) * scale).ceil().min(8192.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 1..=8192
        let pixels = pixels as u32;
        (pixels + pixels % 2).max(min)
    };
    (px(width, MIN_FRAME.0), px(height, MIN_FRAME.1))
}

/// A request to start streaming.
#[derive(Debug, Clone)]
pub struct Request {
    /// The source.
    pub target: Target,
    /// The rate, bitrate, sharpness and speed wanted; the screen holds them to what it can do.
    pub wanted: Wanted,
    /// Leave the pointer out of the picture: devices draw it from kinds 14 and 26
    /// ([`crate::pointer`]). Otherwise it is drawn into the frames.
    pub pointer_apart: bool,
}

/// A stream that runs.
pub trait Running: Send {
    /// Asks for a keyframe soon.
    fn request_keyframe(&self);
    /// Changes the bitrate; `knob` is per 60 fps, as the settings say ([`quality::bitrate_at`]).
    fn set_bitrate(&self, knob: u32);
    /// What it runs at: the request held to what the screen could do.
    fn running(&self) -> Wanted;
    /// Whether the encoder is a software one.
    fn software_encoder(&self) -> bool;
    /// The encoded size in pixels, once known.
    fn size(&self) -> Option<(u32, u32)>;
    /// Where input aimed at this stream goes, if anywhere.
    fn input(&self) -> Option<Arc<dyn InputSink>>;
    /// Stream pixels per logical pixel (the monitor's scale).
    fn scale(&self) -> f64;
    /// The size, in the source's pixels, that input positions span: the encoded size, unless the
    /// picture was scaled down (Standard sharpness), when it is the size before scaling.
    fn input_size(&self) -> Option<(u32, u32)> {
        self.size()
    }
    /// Where the sent picture's top left is in the source's pixels, which input positions are in
    /// (a cropped window's frame is inside a larger picture).
    fn origin(&self) -> (u32, u32) {
        (0, 0)
    }
    /// For a monitor, where it is in the desktop's logical pixels (the pointer's space).
    fn area(&self) -> Option<crate::pointer::Area> {
        None
    }
}

/// A future that starts a stream.
pub type Starting = Pin<Box<dyn Future<Output = Result<Box<dyn Running>>> + Send>>;

/// Something that can stream sources.
pub trait Screen: Send + Sync {
    /// Starts streaming `request`, sending what it makes to `events`.
    fn start(&self, request: Request, events: mpsc::Sender<CaptureEvent>) -> Starting;

    /// The monitors there are now, for the Desktop's stops ([`crate::displays`]); none by default.
    fn displays(&self) -> Pin<Box<dyn Future<Output = Vec<mutter::Display>> + Send>> {
        Box::pin(async { Vec::new() })
    }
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
    origin: (u32, u32),
    ran: Wanted,
    /// The source's size before scaling, when it is scaled.
    unscaled: Option<(u32, u32)>,
    /// A monitor's place on the desktop.
    area: Option<crate::pointer::Area>,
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
        self.scale
    }
    fn origin(&self) -> (u32, u32) {
        self.origin
    }
    fn area(&self) -> Option<crate::pointer::Area> {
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
    fn displays(&self) -> Pin<Box<dyn Future<Output = Vec<mutter::Display>> + Send>> {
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
            let (source, size, crop, scale, pixels) = match request.target {
                Target::Monitor(connector) => {
                    (mutter::Source::Monitor(connector), None, None, monitor.scale, monitor.pixels)
                }
                Target::Virtual { width, height } => (mutter::Source::Virtual, Some((width, height)), None, 1.0, None),
                Target::Window { key, crop, scale } => {
                    (mutter::Source::Window(key), None, crop, scale, crop.map(|c| (c.width, c.height)))
                }
                Target::Placeholder(words) => {
                    // The monitor's shape, from Mutter's display settings (no capture); 1280×800
                    // when it does not say.
                    let size = monitor.area.map(|a| (a.width, a.height));
                    let (width, height) = crate::lock::placeholder_size(size);
                    let pipeline = Pipeline::still(width, height, &words, encoder, events)?;
                    return Ok(Box::new(StillRunning { pipeline, ran: request.wanted }) as Box<dyn Running>);
                }
            };
            let ran = quality::held(request.wanted, monitor.refresh_hz, encoder.is_software());
            let scale_to = pixels.and_then(|p| quality::scaled(p, scale, ran.capture_scale));
            let cursor = if request.pointer_apart { mutter::CursorMode::Hidden } else { mutter::CursorMode::Embedded };
            let session = Arc::new(mutter::Session::start(&source, cursor).await?);
            let settings = capture::Settings {
                bitrate: quality::bitrate_at(ran.bitrate, ran.fps),
                fps: ran.fps,
                size,
                crop,
                scale_to,
                prioritize_speed: ran.prioritize_speed,
            };
            let pipeline = match Pipeline::start(session.node_id, encoder, settings, events) {
                Ok(p) => p,
                Err(e) => {
                    session.stop().await;
                    return Err(e);
                }
            };
            // Where the kept picture starts, as `videocrop` will place it (even edges).
            let origin = crop.map_or((0, 0), |c| (c.left & !1, c.top & !1));
            let unscaled = scale_to.and(pixels);
            let area = if matches!(source, mutter::Source::Monitor(_)) { monitor.area } else { None };
            Ok(Box::new(GnomeRunning { session, pipeline, scale, origin, ran, unscaled, area }) as Box<dyn Running>)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_streams_at_its_size_in_pixels_even_and_not_too_small() {
        assert_eq!(window_pixels(800, 600, 1.0), (800, 600));
        assert_eq!(window_pixels(800, 600, 2.0), (1600, 1200), "a 200 % monitor");
        assert_eq!(window_pixels(364, 85, 1.0), (364, 86), "odd heights round up");
        assert_eq!(window_pixels(501, 301, 1.25), (628, 378), "fractional scales round up, then to even");
        assert_eq!(window_pixels(40, 20, 1.0), MIN_FRAME);
        assert_eq!(window_pixels(100_000, 0, f64::NAN), (8192, 48));
    }

    #[test]
    fn a_window_s_frame_is_found_inside_its_shadows() {
        let crop = window_crop((14, 12), (364, 85), 1.0);
        assert_eq!(crop, Crop { left: 14, top: 12, width: 364, height: 86 });
        let crop = window_crop((14, 12), (800, 600), 2.0);
        assert_eq!(crop, Crop { left: 28, top: 24, width: 1600, height: 1200 }, "in pixels at 200 %");
    }
}
