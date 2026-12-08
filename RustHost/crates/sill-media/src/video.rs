//! Capture and encode: a screen or a window through GStreamer into HEVC access units (the Mac's
//! ScreenCaptureKit + VideoToolbox pipeline). The source is a [`Source`]: a Mutter screen-cast
//! stream on GNOME, a monitor or a window through Direct3D 11 on Windows.
//!
//! ```text
//! GNOME:   pipewiresrc (Mutter's node) → [size caps] → [videocrop: a window's frame]
//!     → queue (1, leaky) → [videoscale: a window to its monitor's scale, or Standard sharpness]
//! Windows: d3d11screencapturesrc (a monitor, or a window through Windows.Graphics.Capture)
//!     → queue (1, leaky) → [d3d11compositor: a window's last frame again while it is still]
//!     → d3d11convert (NV12, [scaled], on the GPU) → [d3d11download]
//! both:    → HEVC encoder → h265parse
//!     → appsink (Annex B, one access unit per buffer) → AccessUnit → the coordinator
//! ```
//!
//! - **Encoder**: on GNOME `nvh265enc` (NVIDIA) when present, else `vah265enc` (Intel/AMD); on
//!   Windows `nvd3d11h265enc`, `qsvh265enc` (Intel), `amfh265enc` (AMD) or Media Foundation's
//!   `mfh265enc`, which take the captured texture as it is; else `x265enc` in software. Tuned for latency as on the Mac: no B-frames, no lookahead, constant bitrate,
//!   no periodic keyframes (one comes when a device needs one: [`Pipeline::request_keyframe`]).
//!   "Prioritize speed" picks each encoder's fastest preset; otherwise a slightly better one that
//!   still adds no delay.
//! - **Frames only on change** on GNOME: Mutter sends a frame when the screen changes; the encoder
//!   sees nothing in between but PipeWire's keepalive, a frame a second. On Windows DXGI repeats a
//!   monitor's frame at the rate asked, and a window's is repeated by a compositor; a still
//!   picture's frames are tiny.
//! - **Never queue**: a one-buffer leaky queue in front of the encoder drops a frame rather than
//!   delay the next, and the appsink keeps at most two.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context as _, Result};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use sill_core::video::{place, CaptureEvent, Frame};
use sill_protocol::video::AccessUnit;
use tokio::sync::mpsc;

/// What a pipeline captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A PipeWire node (Mutter's screen-cast stream of a monitor or a window).
    PipeWire(u32),
    /// A monitor on Windows, by its `HMONITOR`.
    D3d11Monitor(u64),
    /// A window on Windows, by its `HWND` (through Windows.Graphics.Capture).
    D3d11Window(u64),
}

/// Which HEVC encoder a pipeline uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    /// NVIDIA NVENC (GNOME: CUDA memory).
    Nvenc,
    /// VA-API (Intel, AMD).
    Vaapi,
    /// NVIDIA NVENC on Direct3D 11 textures.
    NvencD3d11,
    /// Intel Quick Sync on Direct3D 11 textures.
    Qsv,
    /// AMD AMF on Direct3D 11 textures.
    Amf,
    /// Windows' Media Foundation encoder (the GPU's, through Windows).
    MediaFoundation,
    /// x265 in software.
    X265,
}

/// The encoders for one kind of source, best first: each with its GStreamer element and its name
/// for the environment variable that picks one.
type Choices = [(Encoder, &'static str, &'static str)];

impl Encoder {
    /// For a PipeWire source (GNOME), picked with `SILL_LINUX_ENCODER`.
    const PIPEWIRE: [(Encoder, &'static str, &'static str); 3] = [
        (Encoder::Nvenc, "nvh265enc", "nvenc"),
        (Encoder::Vaapi, "vah265enc", "vaapi"),
        (Encoder::X265, "x265enc", "x265"),
    ];
    /// For a Direct3D 11 source (Windows), picked with `SILL_WINDOWS_ENCODER`.
    const D3D11: [(Encoder, &'static str, &'static str); 5] = [
        (Encoder::NvencD3d11, "nvd3d11h265enc", "nvenc"),
        (Encoder::Qsv, "qsvh265enc", "qsv"),
        (Encoder::Amf, "amfh265enc", "amf"),
        (Encoder::MediaFoundation, "mfh265enc", "mf"),
        (Encoder::X265, "x265enc", "x265"),
    ];

    /// The best encoder this machine has for a PipeWire source, or the one `SILL_LINUX_ENCODER`
    /// names (`nvenc`, `vaapi`, `x265`).
    pub fn best() -> Result<Encoder> {
        Encoder::pick(&Encoder::PIPEWIRE, "SILL_LINUX_ENCODER")
            .context("no HEVC encoder: install gstreamer1.0-plugins-bad (nvh265enc, vah265enc) or gstreamer1.0-plugins-ugly (x265enc)")
    }

    /// The best encoder this machine has for a Direct3D 11 source, or the one
    /// `SILL_WINDOWS_ENCODER` names (`nvenc`, `qsv`, `amf`, `mf`, `x265`).
    pub fn best_d3d11() -> Result<Encoder> {
        Encoder::pick(&Encoder::D3D11, "SILL_WINDOWS_ENCODER")
            .context("no HEVC encoder: install GStreamer's complete runtime (its nvcodec, qsv, amfcodec and mediafoundation plugins, or x265)")
    }

    fn pick(choices: &Choices, variable: &str) -> Result<Encoder> {
        init()?;
        if let Ok(wanted) = std::env::var(variable) {
            let (encoder, element) = Encoder::named(choices, &wanted).ok_or_else(|| {
                let names: Vec<&str> = choices.iter().map(|c| c.2).collect();
                anyhow!("{variable} is one of {}, not \"{wanted}\"", names.join(", "))
            })?;
            gst::ElementFactory::find(element).ok_or_else(|| anyhow!("{element} is not installed"))?;
            return Ok(encoder);
        }
        choices
            .iter()
            .find(|(_, element, _)| gst::ElementFactory::find(element).is_some())
            .map(|(encoder, ..)| *encoder)
            .ok_or_else(|| {
                anyhow!("none of {} is installed", choices.iter().map(|c| c.1).collect::<Vec<_>>().join(", "))
            })
    }

    /// The encoder and element `name` picks among `choices`.
    fn named(choices: &Choices, name: &str) -> Option<(Encoder, &'static str)> {
        choices.iter().find(|(_, _, n)| *n == name).map(|(e, element, _)| (*e, *element))
    }

    /// Whether it encodes in software.
    pub fn is_software(self) -> bool {
        self == Encoder::X265
    }

    /// Whether it takes Direct3D 11 textures (no copy back to the CPU).
    fn takes_d3d11(self) -> bool {
        matches!(self, Encoder::NvencD3d11 | Encoder::Qsv | Encoder::Amf | Encoder::MediaFoundation)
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
            Encoder::NvencD3d11 | Encoder::Qsv | Encoder::Amf | Encoder::MediaFoundation => {
                let (_, element) = Encoder::named(&Encoder::D3D11, self.name()).ok_or_else(|| anyhow!("{self:?}"))?;
                let e = gst::ElementFactory::make(element).build()?;
                tune(&e, &self.d3d11_settings(bitrate_kbps, fps, speed));
                e
            }
        };
        Ok(e)
    }

    /// Its name among the Direct3D 11 choices.
    fn name(self) -> &'static str {
        Encoder::D3D11.iter().chain(&Encoder::PIPEWIRE).find(|c| c.0 == self).map_or("", |c| c.2)
    }

    /// A Windows encoder's settings, tuned for latency as the others: no B-frames, no lookahead,
    /// constant bitrate, the fastest preset when speed comes first. Properties differ between
    /// GStreamer releases, so each is set only where the element has it ([`tune`]).
    fn d3d11_settings(self, bitrate_kbps: u32, fps: u32, speed: bool) -> Vec<(&'static str, String)> {
        let bitrate = ("bitrate", bitrate_kbps.to_string());
        let set = |pairs: &[(&'static str, &str)]| pairs.iter().map(|(k, v)| (*k, (*v).to_owned())).collect::<Vec<_>>();
        let mut out = match self {
            Encoder::NvencD3d11 => {
                let mut v = set(&[
                    ("preset", if speed { "p1" } else { "p3" }),
                    ("tune", "ultra-low-latency"),
                    ("rc-mode", "cbr"),
                    ("zerolatency", "true"),
                    ("bframes", "0"),
                    ("rc-lookahead", "0"),
                    ("gop-size", "-1"),
                    ("aud", "false"),
                ]);
                v.push(("vbv-buffer-size", (bitrate_kbps / fps.max(1)).max(1).to_string()));
                v
            }
            Encoder::Qsv => set(&[
                ("rate-control", "cbr"),
                ("b-frames", "0"),
                ("target-usage", if speed { "7" } else { "4" }),
                ("low-latency", "true"),
            ]),
            Encoder::Amf => set(&[
                ("usage", "ultra-low-latency"),
                ("rate-control", "cbr"),
                ("preset", if speed { "speed" } else { "balanced" }),
            ]),
            // Media Foundation makes no B-frames in low-latency mode; its speed knob is
            // `quality-vs-speed` (0-33 is its lowest complexity).
            Encoder::MediaFoundation => set(&[
                ("rc-mode", "cbr"),
                ("low-latency", "true"),
                ("quality-vs-speed", if speed { "0" } else { "33" }),
            ]),
            Encoder::Nvenc | Encoder::Vaapi | Encoder::X265 => Vec::new(),
        };
        out.push(bitrate);
        out
    }
}

/// Sets each property `element` has from its text (an enum's nick, a number, `true`), and says
/// in the log which it has not.
fn tune(element: &gst::Element, settings: &[(&str, String)]) {
    for (name, value) in settings {
        let Some(spec) = element.find_property(name) else {
            tracing::debug!("{} has no property {name}", element.name());
            continue;
        };
        if let Ok(v) = <gst::glib::Value as GstValueExt>::deserialize(value, spec.value_type()) {
            element.set_property_from_value(name, &v);
        } else {
            tracing::debug!("{}: {name} does not take {value}", element.name());
        }
    }
}

/// Starts GStreamer once.
pub fn init() -> Result<()> {
    gst::init().context("GStreamer did not start")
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

/// The elements from the source to the encoder.
fn source_chain(source: Source, encoder: Encoder, settings: Settings) -> Result<Vec<gst::Element>> {
    match source {
        Source::PipeWire(node) => pipewire_chain(node, encoder, settings),
        Source::D3d11Monitor(monitor) => d3d11_chain(("monitor-handle", monitor), encoder, settings),
        Source::D3d11Window(window) => d3d11_chain(("window-handle", window), encoder, settings),
    }
}

/// A queue that holds one buffer and drops the older rather than wait.
fn leaky_queue() -> Result<gst::Element> {
    Ok(gst::ElementFactory::make("queue")
        .property("max-size-buffers", 1u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .property_from_str("leaky", "downstream")
        .build()?)
}

/// The elements from a Direct3D 11 capture to the encoder: the texture stays on the GPU, where
/// it is converted (and scaled) for the encoder, unless the encoder is a software one.
fn d3d11_chain(what: (&str, u64), encoder: Encoder, settings: Settings) -> Result<Vec<gst::Element>> {
    let src = gst::ElementFactory::make("d3d11screencapturesrc").property(what.0, what.1).build()?;
    let window = what.0 == "window-handle";
    tune(
        &src,
        &[
            // Windows.Graphics.Capture for a window (DXGI's duplication has only monitors); DXGI
            // for a monitor, the lowest delay.
            ("capture-api", (if window { "wgc" } else { "dxgi" }).to_owned()),
            ("show-cursor", "true".to_owned()),
            ("show-border", "false".to_owned()),
        ],
    );
    let rate = gst::Fraction::new(i32::try_from(settings.fps).unwrap_or(60).max(1), 1);
    let captured = gst::Caps::builder("video/x-raw").features(["memory:D3D11Memory"]).field("framerate", rate).build();
    let mut converted = gst::Caps::builder("video/x-raw").features(["memory:D3D11Memory"]).field("format", "NV12");
    if let Some((w, h)) = settings.scale_to.or(settings.size) {
        converted = converted.field("width", i32::try_from(w)?).field("height", i32::try_from(h)?);
    }
    let mut chain =
        vec![src, gst::ElementFactory::make("capsfilter").property("caps", captured.clone()).build()?, leaky_queue()?];
    if window {
        // Windows.Graphics.Capture sends a window's frame only when it changes, so a still window
        // would leave a device's keyframe request unanswered (GNOME's `keepalive-time` covers
        // this). A live compositor sends its last frame again at the rate wanted; DXGI already
        // does that for a monitor.
        chain.push(gst::ElementFactory::make("d3d11compositor").build()?);
        chain.push(gst::ElementFactory::make("capsfilter").property("caps", captured).build()?);
    }
    chain.push(gst::ElementFactory::make("d3d11convert").build()?);
    chain.push(gst::ElementFactory::make("capsfilter").property("caps", converted.build()).build()?);
    if !encoder.takes_d3d11() {
        chain.push(gst::ElementFactory::make("d3d11download").build()?);
        chain.push(gst::ElementFactory::make("videoconvert").build()?);
    }
    Ok(chain)
}

/// The elements from PipeWire to the encoder.
fn pipewire_chain(node_id: u32, encoder: Encoder, settings: Settings) -> Result<Vec<gst::Element>> {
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
    let queue = leaky_queue()?;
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
    /// Builds and starts a pipeline capturing `source`, sending what it makes to `events`.
    pub fn start(
        source: Source,
        encoder: Encoder,
        settings: Settings,
        events: mpsc::Sender<CaptureEvent>,
    ) -> Result<Pipeline> {
        init()?;
        let chain = source_chain(source, encoder, settings)?;
        Pipeline::encode(chain, encoder, settings.bitrate, settings.fps, settings.prioritize_speed, events)
    }

    /// The placeholder that stands for a locked screen (`sill_core::lock`): a dark still of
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
        tune(&self.encoder_element, &[("bitrate", (bitrate / 1000).to_string())]);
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
mod tests {
    use super::*;

    #[test]
    fn each_source_has_its_encoders_best_first_and_names_for_picking_one() {
        let order = |choices: &Choices| choices.iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(order(&Encoder::PIPEWIRE), [Encoder::Nvenc, Encoder::Vaapi, Encoder::X265], "GNOME's as before");
        assert_eq!(order(&Encoder::D3D11)[0], Encoder::NvencD3d11);
        assert_eq!(order(&Encoder::D3D11).last(), Some(&Encoder::X265), "software last");
        assert_eq!(Encoder::named(&Encoder::D3D11, "qsv"), Some((Encoder::Qsv, "qsvh265enc")));
        assert_eq!(Encoder::named(&Encoder::PIPEWIRE, "qsv"), None);
        assert!(Encoder::D3D11.iter().all(|c| c.0 == Encoder::X265 || c.0.takes_d3d11()));
        assert!(!Encoder::Nvenc.takes_d3d11());
    }

    #[test]
    fn windows_encoders_ask_for_cbr_and_no_delay() {
        let s = Encoder::NvencD3d11.d3d11_settings(15_000, 60, true);
        let get = |s: &[(&str, String)], k: &str| s.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(get(&s, "bitrate").as_deref(), Some("15000"));
        assert_eq!(get(&s, "preset").as_deref(), Some("p1"));
        assert_eq!(get(&s, "bframes").as_deref(), Some("0"));
        assert_eq!(get(&s, "vbv-buffer-size").as_deref(), Some("250"), "about a frame");
        assert_eq!(get(&s, "zerolatency").as_deref(), Some("true"), "nvd3d11h265enc's name for no reordering");
        for e in [Encoder::Qsv, Encoder::Amf, Encoder::MediaFoundation] {
            let s = e.d3d11_settings(8_000, 60, false);
            assert_eq!(get(&s, "bitrate").as_deref(), Some("8000"), "{e:?}");
            assert!(s.iter().any(|(_, v)| v == "cbr"), "{e:?}");
        }
    }

    #[test]
    fn a_property_is_set_only_where_the_element_has_it() {
        init().unwrap();
        let queue = gst::ElementFactory::make("queue").build().unwrap();
        tune(
            &queue,
            &[("max-size-buffers", "3".into()), ("no-such-thing", "1".into()), ("leaky", "downstream".into())],
        );
        assert_eq!(queue.property::<u32>("max-size-buffers"), 3);
        tune(&queue, &[("max-size-buffers", "not a number".into())]);
        assert_eq!(queue.property::<u32>("max-size-buffers"), 3, "a value that does not parse is left out");
    }

    #[test]
    fn the_rate_wanted_first_then_what_a_window_offers() {
        let rates = |fps| super::rates(fps).iter().map(gst::Fraction::numer).collect::<Vec<_>>();
        assert_eq!(rates(120), [120, 60, 30], "a window streams at 60 at most");
        assert_eq!(rates(60), [60, 30]);
        assert_eq!(rates(24), [24]);
    }
}
