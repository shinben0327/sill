//! Capture and encode: a Mutter screen-cast stream through GStreamer into HEVC access units
//! (the Mac's ScreenCaptureKit + VideoToolbox pipeline).
//!
//! ```text
//! pipewiresrc (Mutter's node) → [size caps] → queue (1, leaky) → HEVC encoder → h265parse
//!     → appsink (Annex B, one access unit per buffer) → AccessUnit → the coordinator
//! ```
//!
//! - **Encoder**: `nvh265enc` (NVIDIA) when present, else `vah265enc` (Intel/AMD), else `x265enc`
//!   in software. Tuned for latency as on the Mac: no B-frames, no lookahead, constant bitrate,
//!   no periodic keyframes (one comes when a device needs one: [`Pipeline::request_keyframe`]).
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

    fn element(self, bitrate_kbps: u32, fps: u32) -> Result<gst::Element> {
        let e = match self {
            Encoder::Nvenc => gst::ElementFactory::make("nvh265enc")
                .property_from_str("preset", "p1")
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
                .property("target-usage", 7u32)
                .build()?,
            Encoder::X265 => gst::ElementFactory::make("x265enc")
                .property_from_str("speed-preset", "ultrafast")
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

/// What to make.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Bits per second.
    pub bitrate: u32,
    /// Frame rate cap.
    pub fps: u32,
    /// For a virtual monitor: the size to ask for, in pixels (`None`: the source's own size).
    pub size: Option<(u32, u32)>,
}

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
    let mut caps = gst::Caps::builder("video/x-raw")
        .field("max-framerate", gst::Fraction::new(i32::try_from(settings.fps).unwrap_or(60), 1));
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
    let mut chain = vec![src, filter, queue];
    if encoder != Encoder::Nvenc {
        // NVENC takes BGRx as it comes; the others want NV12 or I420.
        chain.push(gst::ElementFactory::make("videoconvert").build()?);
    }
    Ok(chain)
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
        let bin = gst::Pipeline::new();
        let mut chain = source_chain(node_id, encoder, settings)?;
        let encoder_element = encoder.element(settings.bitrate / 1000, settings.fps)?;
        chain.push(encoder_element.clone());
        chain.push(gst::ElementFactory::make("h265parse").property("config-interval", -1i32).build()?);
        let sink = access_unit_sink(events.clone());
        chain.push(sink.clone().upcast());
        bin.add_many(&chain)?;
        gst::Element::link_many(&chain)?;
        let stopped = watch_bus(&bin, events)?;
        bin.set_state(gst::State::Playing).context("starting the pipeline")?;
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
