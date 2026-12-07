//! Capture and encode: a Mutter screen-cast stream through GStreamer into HEVC access units
//! (the Mac's ScreenCaptureKit + VideoToolbox pipeline).
//!
//! ```text
//! pipewiresrc (Mutter's node) → [size caps] → [videocrop: a window's frame] → queue (1, leaky)
//!     → [videoscale: a window to its monitor's scale, or Standard sharpness] → HEVC encoder
//!     → h265parse
//!     → appsink (Annex B, one access unit per buffer) → AccessUnit → the coordinator
//! ```
//!
//! - **Encoder**: `nvh265enc` (NVIDIA) when present, else `vah265enc` (Intel/AMD), else `x265enc`
//!   in software. Tuned for latency as on the Mac: no B-frames, no lookahead, constant bitrate,
//!   no periodic keyframes (one comes when a device needs one: [`Pipeline::request_keyframe`]).
//!   "Prioritize speed" picks each encoder's fastest preset; otherwise a slightly better one that
//!   still adds no delay.
//! - **Frames only on change**: Mutter sends a frame when the screen changes; the encoder sees
//!   nothing in between. A still screen costs nothing.
//! - **Never queue**: a one-buffer leaky queue in front of the encoder drops a frame rather than
//!   delay the next, and the appsink keeps at most two.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context as _, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use sill_protocol::video::AccessUnit;
use tokio::sync::mpsc;

/// Which HEVC encoder a pipeline uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    /// NVIDIA NVENC.
    Nvenc,
    /// VA-API (Intel, AMD).
    Vaapi,
    /// x265 in software.
    X265,
}

impl Encoder {
    /// Every encoder, best first, with its GStreamer element and its name for
    /// `SILL_LINUX_ENCODER`.
    const ALL: [(Encoder, &'static str, &'static str); 3] = [
        (Encoder::Nvenc, "nvh265enc", "nvenc"),
        (Encoder::Vaapi, "vah265enc", "vaapi"),
        (Encoder::X265, "x265enc", "x265"),
    ];

    /// The best encoder this machine has, or the one `SILL_LINUX_ENCODER` names (`nvenc`,
    /// `vaapi`, `x265`).
    pub fn best() -> Result<Encoder> {
        init()?;
        if let Ok(wanted) = std::env::var("SILL_LINUX_ENCODER") {
            let (encoder, element, _) = Encoder::ALL
                .into_iter()
                .find(|(_, _, name)| *name == wanted)
                .ok_or_else(|| anyhow!("SILL_LINUX_ENCODER is nvenc, vaapi or x265, not \"{wanted}\""))?;
            gst::ElementFactory::find(element).ok_or_else(|| anyhow!("{element} is not installed"))?;
            return Ok(encoder);
        }
        for (encoder, element, _) in Encoder::ALL {
            if gst::ElementFactory::find(element).is_some() {
                return Ok(encoder);
            }
        }
        Err(anyhow!("no HEVC encoder: install gstreamer1.0-plugins-bad (nvh265enc, vah265enc) or gstreamer1.0-plugins-ugly (x265enc)"))
    }

    /// Whether it encodes in software.
    pub fn is_software(self) -> bool {
        self == Encoder::X265
    }

    fn element(self, bitrate_kbps: u32, fps: u32, speed: bool) -> Result<gst::Element> {
        let e = match self {
            Encoder::Nvenc => gst::ElementFactory::make("nvh265enc")
                .property_from_str("preset", if speed { "p1" } else { "p3" })
                .property_from_str("tune", "ultra-low-latency")
                .property_from_str("rc-mode", "cbr")
                .property("zerolatency", true)
                .property("bframes", 0u32)
                .property("rc-lookahead", 0u32)
                .property("gop-size", -1i32)
                .property("aud", false)
                .property("bitrate", bitrate_kbps)
                // About one frame of buffer: low delay at a constant bitrate.
                .property("vbv-buffer-size", (bitrate_kbps / fps.max(1)).max(1))
                .build()?,
            Encoder::Vaapi => gst::ElementFactory::make("vah265enc")
                .property_from_str("rate-control", "cbr")
                .property("b-frames", 0u32)
                .property("key-int-max", 0u32)
                .property("bitrate", bitrate_kbps)
                .property("target-usage", if speed { 7u32 } else { 4 })
                .build()?,
            Encoder::X265 => gst::ElementFactory::make("x265enc")
                .property_from_str("speed-preset", if speed { "ultrafast" } else { "superfast" })
                .property_from_str("tune", "zerolatency")
                .property("key-int-max", i32::MAX)
                .property("bitrate", bitrate_kbps)
                .build()?,
        };
        Ok(e)
    }
}

/// Starts GStreamer once.
pub fn init() -> Result<()> {
    gst::init().context("GStreamer did not start")
}

/// What the pipeline reports.
#[derive(Debug)]
pub enum CaptureEvent {
    /// One encoded picture.
    Frame(AccessUnit),
    /// The pipeline stopped (an error, or the stream ended).
    Ended(String),
}

/// The part of the source to keep, in source pixels: a window's frame, without the shadows
/// around it, inside the larger picture Mutter sends for a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    /// From the left edge.
    pub left: u32,
    /// From the top edge.
    pub top: u32,
    /// Width kept.
    pub width: u32,
    /// Height kept.
    pub height: u32,
}

impl Crop {
    /// `videocrop`'s four edges for a source of `width`×`height`: the region moved and cut to fit
    /// inside it, and even (4:2:0 video halves both directions).
    pub fn edges(self, width: u32, height: u32) -> [u32; 4] {
        let fit = |offset: u32, kept: u32, total: u32| {
            let kept = kept.min(total) & !1;
            let offset = offset.min(total - kept) & !1;
            (offset, total - kept - offset)
        };
        let (left, right) = fit(self.left, self.width, width);
        let (top, bottom) = fit(self.top, self.height, height);
        [left, right, top, bottom]
    }
}

/// A window's frame in Mutter's picture of it, in logical pixels: `offset` is its top left from
/// the window's buffer's (the shadows' width), `size` the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// The frame's top left from the buffer's.
    pub offset: (i32, i32),
    /// The frame's size.
    pub size: (i32, i32),
}

/// Where a window's frame is in the source's pixels, and the source's pixels per logical pixel
/// ([`place`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    /// The part kept, as `videocrop` keeps it (even, inside the source).
    pub crop: Crop,
    /// The source's pixels per logical pixel.
    pub scale: f64,
}

/// The window to cut out of Mutter's picture.
#[derive(Debug, Clone, Copy)]
pub struct WindowCut {
    /// Its frame.
    pub frame: Frame,
    /// The picture's width in logical pixels (the stream's `size` parameter), from which its
    /// scale follows; `None`: [`WindowCut::scale`] is taken.
    pub picture_width: Option<i32>,
    /// The scale to take when the picture's width is not known (the monitor's).
    pub scale: f64,
}

/// Where `frame` is in a window's picture of `source` pixels, `picture_width` logical pixels
/// wide (`None`: at `scale`).
///
/// Mutter draws a window into its picture at a whole scale, the monitor's rounded up (2 on a
/// monitor at 133 %), in a picture of the monitor's logical size at that scale, so the frame's
/// place in it is not its place at the monitor's own scale (2026-12-07: the device saw the top
/// left two thirds of each window, "zoomed in").
pub fn place(frame: Frame, source: (u32, u32), picture_width: Option<i32>, scale: f64) -> Placed {
    let scale = picture_width.filter(|w| *w > 0 && source.0 > 0).map_or(scale, |w| f64::from(source.0) / f64::from(w));
    let wanted = crate::screen::window_crop(frame.offset, frame.size, scale);
    let [left, right, top, bottom] = wanted.edges(source.0, source.1);
    let crop =
        Crop { left, top, width: source.0.saturating_sub(left + right), height: source.1.saturating_sub(top + bottom) };
    Placed { crop, scale }
}

/// What to make.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Bits per second.
    pub bitrate: u32,
    /// Frame rate cap.
    pub fps: u32,
    /// For a virtual monitor: the size to ask for, in pixels (`None`: the source's own size).
    pub size: Option<(u32, u32)>,
    /// The window to cut out of the source (`None`: all of it).
    pub window: Option<WindowCut>,
    /// The size to scale it to (`None`: its own): a window to its monitor's scale, and Standard
    /// sharpness on a HiDPI source.
    pub scale_to: Option<(u32, u32)>,
    /// Prefer encoding speed over quality.
    pub prioritize_speed: bool,
}

/// The placeholder's frames a second.
const STILL_FPS: i32 = 2;
/// The time between the placeholder's frames.
pub const STILL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
/// The placeholder's bitrate: a black frame needs next to nothing.
const STILL_BITRATE: u32 = 500_000;
/// The placeholder's background, ARGB: a dark grey, as GNOME's lock screen without a picture.
const STILL_BACKGROUND: u32 = 0xFF1D_1D20;

/// A running capture-and-encode pipeline.
#[derive(Debug)]
pub struct Pipeline {
    bin: gst::Pipeline,
    encoder_element: gst::Element,
    encoder: Encoder,
    sink: gst_app::AppSink,
    stopped: Arc<AtomicBool>,
}

/// The elements from PipeWire to the encoder.
fn source_chain(node_id: u32, encoder: Encoder, settings: Settings) -> Result<Vec<gst::Element>> {
    let src = gst::ElementFactory::make("pipewiresrc")
        .property("path", node_id.to_string())
        .property("do-timestamp", true)
        .property("always-copy", false)
        // Mutter sends nothing while the screen is still; keepalive repeats the last frame
        // (every second, in ms) so the encoder can answer a keyframe request.
        .property("keepalive-time", 1000i32)
        .build()?;
    // The rate wanted, or a lower one the source offers: Mutter streams a window at 60 at most
    // (its `max-framerate` is fixed at 60/1), a monitor up to its refresh rate. A list, so the
    // first that fits is taken; a range would settle on its lowest.
    let mut caps = gst::Caps::builder("video/x-raw").field("max-framerate", gst::List::new(rates(settings.fps)));
    if let Some((w, h)) = settings.size {
        caps = caps.field("width", i32::try_from(w)?).field("height", i32::try_from(h)?);
    }
    let filter = gst::ElementFactory::make("capsfilter").property("caps", caps.build()).build()?;
    let queue = gst::ElementFactory::make("queue")
        .property("max-size-buffers", 1u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .property_from_str("leaky", "downstream")
        .build()?;
    let mut chain = vec![src, filter];
    if let Some(window) = settings.window {
        chain.push(crop_element(window)?);
    }
    chain.push(queue);
    if let Some((w, h)) = settings.scale_to {
        // After the leaky queue: a frame that would be dropped is not scaled first.
        // Stretched, never letterboxed: the even sides may be a pixel off the source's shape, and
        // a border would shift where input lands.
        let scale = gst::ElementFactory::make("videoscale").property("n-threads", 2u32).property("add-borders", false);
        chain.push(scale.build()?);
        let size =
            gst::Caps::builder("video/x-raw").field("width", i32::try_from(w)?).field("height", i32::try_from(h)?);
        chain.push(gst::ElementFactory::make("capsfilter").property("caps", size.build()).build()?);
    }
    if encoder != Encoder::Nvenc {
        // NVENC takes BGRx as it comes; the others want NV12 or I420.
        chain.push(gst::ElementFactory::make("videoconvert").build()?);
    }
    Ok(chain)
}

/// The capture rates to ask PipeWire for, best first: `fps`, then 60 and 30 below it.
fn rates(fps: u32) -> Vec<gst::Fraction> {
    let fps = i32::try_from(fps).unwrap_or(60).max(1);
    let mut out = vec![fps];
    out.extend([60, 30].into_iter().filter(|r| *r < fps));
    out.into_iter().map(|r| gst::Fraction::new(r, 1)).collect()
}

/// A `videocrop` that keeps a window's frame. Its edges depend on the source's size, which
/// PipeWire settles only while negotiating, so they are set from the caps as they arrive (and
/// again if they change).
fn crop_element(window: WindowCut) -> Result<gst::Element> {
    let element = gst::ElementFactory::make("videocrop").build()?;
    let pad = element.static_pad("sink").ok_or_else(|| anyhow!("videocrop without a sink pad"))?;
    let weak = element.downgrade();
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if let Some(gst::PadProbeData::Event(event)) = &info.data {
            if let gst::EventView::Caps(caps) = event.view() {
                let size = caps
                    .caps()
                    .structure(0)
                    .and_then(|s| Some((s.get::<i32>("width").ok()?, s.get::<i32>("height").ok()?)));
                if let (Some(element), Some((w, h))) = (weak.upgrade(), size) {
                    let source = (u32::try_from(w).unwrap_or(0), u32::try_from(h).unwrap_or(0));
                    let placed = place(window.frame, source, window.picture_width, window.scale);
                    let c = placed.crop;
                    let (right, bottom) = (source.0 - c.left - c.width, source.1 - c.top - c.height);
                    tracing::debug!("source {w}×{h} at scale {}, keeping {c:?}", placed.scale);
                    for (name, value) in [("left", c.left), ("right", right), ("top", c.top), ("bottom", bottom)] {
                        element.set_property(name, i32::try_from(value).unwrap_or(0));
                    }
                }
            }
        }
        gst::PadProbeReturn::Ok
    });
    Ok(element)
}

/// An appsink that hands each access unit to `events` without ever waiting.
fn access_unit_sink(events: mpsc::Sender<CaptureEvent>) -> gst_app::AppSink {
    let sink = gst_app::AppSink::builder()
        .caps(
            &gst::Caps::builder("video/x-h265").field("stream-format", "byte-stream").field("alignment", "au").build(),
        )
        .sync(false)
        .max_buffers(2)
        .drop(true)
        .build();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some(buffer) = sample.buffer() else { return Ok(gst::FlowSuccess::Ok) };
                let Ok(map) = buffer.map_readable() else { return Ok(gst::FlowSuccess::Ok) };
                if let Some(unit) = AccessUnit::from_annex_b(map.as_slice()) {
                    // A full channel drops the frame; the sessions' pacing asks for a keyframe
                    // when that matters.
                    let _ = events.try_send(CaptureEvent::Frame(unit));
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    sink
}

/// Reports the pipeline's end (an error or end of stream) on `events`, from a thread of its own
/// that stops once the returned flag is set.
fn watch_bus(pipeline: &gst::Pipeline, events: mpsc::Sender<CaptureEvent>) -> Result<Arc<AtomicBool>> {
    let bus = pipeline.bus().ok_or_else(|| anyhow!("pipeline without a bus"))?;
    let stopped = Arc::new(AtomicBool::new(false));
    let watching = Arc::clone(&stopped);
    std::thread::Builder::new().name("sill-capture-bus".into()).spawn(move || {
        while !watching.load(Ordering::Relaxed) {
            let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(200)) else { continue };
            let why = match message.view() {
                gst::MessageView::Error(e) => format!("{} ({})", e.error(), e.debug().unwrap_or_default()),
                gst::MessageView::Eos(_) => "the stream ended".to_owned(),
                _ => continue,
            };
            let _ = events.blocking_send(CaptureEvent::Ended(why));
            return;
        }
    })?;
    Ok(stopped)
}

impl Pipeline {
    /// Builds and starts a pipeline reading PipeWire node `node_id`, sending what it makes to
    /// `events`.
    pub fn start(
        node_id: u32,
        encoder: Encoder,
        settings: Settings,
        events: mpsc::Sender<CaptureEvent>,
    ) -> Result<Pipeline> {
        init()?;
        let chain = source_chain(node_id, encoder, settings)?;
        Pipeline::encode(chain, encoder, settings.bitrate, settings.fps, settings.prioritize_speed, events)
    }

    /// The placeholder that stands for a locked screen ([`crate::lock`]): a dark still of
    /// `width`×`height` pixels with `words` in the middle (plain, without the `textoverlay`
    /// element), a frame every [`STILL_INTERVAL`] (so a keyframe asked for comes within one),
    /// encoded as any stream is. No capture runs.
    pub fn still(
        width: u32,
        height: u32,
        words: &str,
        encoder: Encoder,
        events: mpsc::Sender<CaptureEvent>,
    ) -> Result<Pipeline> {
        init()?;
        let src = gst::ElementFactory::make("videotestsrc")
            .property_from_str("pattern", "solid-color")
            .property("foreground-color", STILL_BACKGROUND)
            .property("is-live", true)
            .build()?;
        let caps = gst::Caps::builder("video/x-raw")
            .field("width", i32::try_from(width)?)
            .field("height", i32::try_from(height)?)
            .field("framerate", gst::Fraction::new(STILL_FPS, 1))
            .build();
        let filter = gst::ElementFactory::make("capsfilter").property("caps", caps).build()?;
        let mut chain = vec![src, filter];
        if !words.is_empty() {
            // Pango's points: a line about a thirteenth of the height, readable on a phone.
            let points = (height / 66).clamp(8, 40);
            match gst::ElementFactory::make("textoverlay")
                .property("text", words)
                .property("font-desc", format!("Sans {points}"))
                .property_from_str("valignment", "center")
                .property_from_str("halignment", "center")
                .property_from_str("line-alignment", "center")
                .property("shaded-background", false)
                .build()
            {
                Ok(text) => chain.push(text),
                Err(e) => tracing::debug!("the placeholder has no words (no textoverlay: {e})"),
            }
        }
        chain.push(gst::ElementFactory::make("videoconvert").build()?);
        #[allow(clippy::cast_sign_loss)] // a positive constant
        Pipeline::encode(chain, encoder, STILL_BITRATE, STILL_FPS as u32, true, events)
    }

    /// Adds the encoder, the parser and the sink after `chain`, and starts it all.
    fn encode(
        mut chain: Vec<gst::Element>,
        encoder: Encoder,
        bitrate: u32,
        fps: u32,
        speed: bool,
        events: mpsc::Sender<CaptureEvent>,
    ) -> Result<Pipeline> {
        let bin = gst::Pipeline::new();
        let encoder_element = encoder.element(bitrate / 1000, fps, speed)?;
        chain.push(encoder_element.clone());
        chain.push(gst::ElementFactory::make("h265parse").property("config-interval", -1i32).build()?);
        let sink = access_unit_sink(events.clone());
        chain.push(sink.clone().upcast());
        bin.add_many(&chain)?;
        gst::Element::link_many(&chain)?;
        if let Err(e) = bin.set_state(gst::State::Playing) {
            // Why, in the element's words: its error is on the bus (no watch reads it yet).
            let why =
                bin.bus().and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error])).and_then(|m| match m.view() {
                    gst::MessageView::Error(err) => Some(format!(
                        "{}: {} ({})",
                        err.src().map(|s| s.name().to_string()).unwrap_or_default(),
                        err.error(),
                        err.debug().unwrap_or_default()
                    )),
                    _ => None,
                });
            // Back to Null before it is dropped, as GStreamer requires.
            let _ = bin.set_state(gst::State::Null);
            return Err(e).context(why.unwrap_or_default()).context("starting the pipeline");
        }
        let stopped = watch_bus(&bin, events)?;
        Ok(Pipeline { bin, encoder_element, encoder, sink, stopped })
    }

    /// Asks the encoder for a keyframe (with its parameter sets) as soon as it can.
    pub fn request_keyframe(&self) {
        let event = gstreamer_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build();
        self.sink.send_event(event);
    }

    /// Changes the bitrate while running. Every encoder here takes `bitrate` in kbit/s and
    /// changes it while playing.
    pub fn set_bitrate(&self, bitrate: u32) {
        self.encoder_element.set_property("bitrate", bitrate / 1000);
    }

    /// The encoded size in pixels, once the pipeline has settled it.
    pub fn size(&self) -> Option<(u32, u32)> {
        let caps = self.sink.static_pad("sink")?.current_caps()?;
        let s = caps.structure(0)?;
        let dim = |name| s.get::<i32>(name).ok().and_then(|v| u32::try_from(v).ok());
        Some((dim("width")?, dim("height")?))
    }

    /// Which encoder runs.
    pub fn encoder(&self) -> Encoder {
        self.encoder
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.bin.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod crop_tests {
    use super::{place, Crop, Frame};

    #[test]
    fn a_window_is_found_at_the_scale_mutter_drew_it() {
        // A maximised window on a 2560×1600 monitor at 133 % (1920×1200 logical): Mutter's
        // picture is 3840×2400, the window in it at 2.
        let frame = Frame { offset: (0, 0), size: (1871, 1168) };
        let placed = place(frame, (3840, 2400), Some(1920), 4.0 / 3.0);
        assert!((placed.scale - 2.0).abs() < 1e-9);
        assert_eq!(placed.crop, Crop { left: 0, top: 0, width: 3742, height: 2336 });
        // With shadows around it, at 1.
        let frame = Frame { offset: (14, 12), size: (364, 85) };
        let placed = place(frame, (1280, 800), Some(1280), 1.0);
        assert_eq!(placed.crop, Crop { left: 14, top: 12, width: 364, height: 86 });
        // The picture's width unknown: the scale given.
        assert!((place(frame, (2560, 1600), None, 2.0).scale - 2.0).abs() < 1e-9);
    }

    #[test]
    fn a_crop_fits_inside_the_source_and_is_even() {
        let frame = Crop { left: 14, top: 12, width: 364, height: 86 };
        assert_eq!(frame.edges(1280, 800), [14, 1280 - 14 - 364, 12, 800 - 12 - 86]);
        let odd = Crop { left: 15, top: 13, width: 365, height: 87 };
        assert_eq!(odd.edges(1280, 800), [14, 1280 - 14 - 364, 12, 800 - 12 - 86], "even, never past the region");
        let off_edge = Crop { left: 1200, top: 0, width: 200, height: 900 };
        assert_eq!(off_edge.edges(1280, 800), [1080, 0, 0, 0], "moved back inside");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_rate_wanted_first_then_what_a_window_offers() {
        let rates = |fps| super::rates(fps).iter().map(super::gst::Fraction::numer).collect::<Vec<_>>();
        assert_eq!(rates(120), [120, 60, 30], "a window streams at 60 at most");
        assert_eq!(rates(60), [60, 30]);
        assert_eq!(rates(24), [24]);
    }
}
