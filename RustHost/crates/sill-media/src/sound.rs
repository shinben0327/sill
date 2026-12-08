//! The computer's sound, captured and encoded through GStreamer (the Mac's AudioPipeline and
//! AudioEncoder): a platform's [`AudioSource`] (what the speakers play), 48 kHz stereo 16-bit
//! chunks, [`sill_core::sound::Packetizer`] blocks, AAC-ELD by the Fraunhofer FDK AAC library,
//! kind 43 messages to the coordinator.
//!
//! The encoder is built in only with the cargo feature `sound` (its license is not Apache-2.0);
//! without it [`GstSound`] says this build sends no sound.

#[cfg(feature = "sound")]
use anyhow::anyhow;
use anyhow::Result;
#[cfg(feature = "sound")]
use sill_core::sound::{format_message, packet_message, Packetizer, BITRATE, FRAMES_PER_PACKET, SAMPLE_RATE};
use sill_core::sound::{Cookie, SoundOut, SoundSource};
use tokio::sync::mpsc;

/// Whether this build can send sound (the cargo feature `sound`).
pub const AVAILABLE: bool = cfg!(feature = "sound");

/// AAC-ELD, 48 kHz stereo, 512 frames a packet, by the FDK AAC library.
#[cfg(feature = "sound")]
pub struct AacEld {
    inner: fdk_aac::enc::Encoder,
    out: Vec<u8>,
    /// Its AudioSpecificConfig (the format's cookie wraps it: [`sill_core::sound::magic_cookie`]).
    pub asc: Vec<u8>,
    /// The frames its output lags its input (256 at 512 frames a packet).
    pub priming: u32,
}

#[cfg(feature = "sound")]
impl std::fmt::Debug for AacEld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AacEld").field("priming", &self.priming).finish_non_exhaustive()
    }
}

#[cfg(feature = "sound")]
impl AacEld {
    /// A fresh encoder.
    pub fn new() -> Result<AacEld> {
        use fdk_aac::enc::{AudioObjectType, BitRate, ChannelMode, Encoder, EncoderParams, Transport};
        let inner = Encoder::new(EncoderParams {
            bit_rate: BitRate::Cbr(BITRATE),
            sample_rate: SAMPLE_RATE,
            transport: Transport::Raw,
            channels: ChannelMode::Stereo,
            audio_object_type: AudioObjectType::Mpeg4EnhancedLowDelay,
        })
        .map_err(|e| anyhow!("AAC-ELD: {e}"))?;
        let info = inner.info().map_err(|e| anyhow!("AAC-ELD: {e}"))?;
        if info.frameLength as usize != FRAMES_PER_PACKET {
            return Err(anyhow!("AAC-ELD made {}-frame packets, not {FRAMES_PER_PACKET}", info.frameLength));
        }
        let asc = info.confBuf[..(info.confSize as usize).min(info.confBuf.len())].to_vec();
        Ok(AacEld { inner, out: vec![0; 8192], asc, priming: info.nDelay })
    }

    /// One block's packet; `None` when the encoder holds it back or fails.
    pub fn encode(&mut self, block: &[i16]) -> Option<Vec<u8>> {
        let made = self.inner.encode(block, &mut self.out).ok()?;
        (made.output_size > 0).then(|| self.out[..made.output_size].to_vec())
    }
}

/// Where the sound comes from: a GStreamer source of what the speakers play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSource {
    /// PipeWire's (or PulseAudio's) monitor of the default output: `pulsesrc`.
    DefaultOutputMonitor,
    /// Windows' default output, looped back through WASAPI: `wasapi2src`.
    WindowsLoopback,
}

/// The sound of an [`AudioSource`], encoded: the platform's [`SoundSource`].
#[derive(Debug, Clone, Copy)]
pub struct GstSound {
    /// Where it comes from.
    pub source: AudioSource,
}

impl SoundSource for GstSound {
    fn unavailable(&self) -> Option<String> {
        (!AVAILABLE).then(|| "This build of the host sends no sound (built without the `sound` feature).".into())
    }
    fn start(&self, epoch: u32, cookie: Cookie, out: mpsc::Sender<SoundOut>) -> Result<Box<dyn Send>> {
        Ok(Box::new(Sound::start(self.source, epoch, cookie, out)?))
    }
}

/// The sound running: capture, blocks, encoder; stops when dropped.
pub struct Sound {
    #[cfg(feature = "sound")]
    pipeline: gstreamer::Pipeline,
    #[cfg(feature = "sound")]
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for Sound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sound").finish_non_exhaustive()
    }
}

impl Sound {
    /// Starts epoch `epoch`: its format, then its packets, to `out`.
    #[cfg(not(feature = "sound"))]
    pub fn start(_source: AudioSource, _epoch: u32, _cookie: Cookie, _out: mpsc::Sender<SoundOut>) -> Result<Sound> {
        Err(anyhow::anyhow!("this build has no sound (built without the cargo feature `sound`)"))
    }

    /// Starts epoch `epoch`: its format, then its packets, to `out`.
    #[cfg(feature = "sound")]
    pub fn start(source: AudioSource, epoch: u32, cookie: Cookie, out: mpsc::Sender<SoundOut>) -> Result<Sound> {
        use gstreamer as gst;
        use gstreamer::prelude::*;
        use gstreamer_app as gst_app;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        gst::init()?;
        let encoder = AacEld::new()?;
        let _ = out.try_send(SoundOut::Format {
            epoch,
            message: format_message(epoch, cookie.of(&encoder.asc), encoder.priming),
        });

        // What the speakers play, in 10.7 ms chunks.
        let source = match source {
            AudioSource::DefaultOutputMonitor => gst::ElementFactory::make("pulsesrc")
                .property("device", "@DEFAULT_MONITOR@")
                .property("latency-time", 10_667i64)
                .property("buffer-time", 42_667i64)
                .property("client-name", "Sill")
                .build()?,
            AudioSource::WindowsLoopback => gst::ElementFactory::make("wasapi2src")
                .property("loopback", true)
                .property("low-latency", true)
                .build()?,
        };
        let convert = gst::ElementFactory::make("audioconvert").build()?;
        let resample = gst::ElementFactory::make("audioresample").build()?;
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", i32::try_from(SAMPLE_RATE)?)
            .field("channels", 2i32)
            .field("layout", "interleaved")
            .build();
        let sink = gst_app::AppSink::builder().caps(&caps).sync(false).max_buffers(16).drop(true).build();
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([&source, &convert, &resample, sink.upcast_ref()])?;
        gst::Element::link_many([&source, &convert, &resample, sink.upcast_ref()])?;

        let encoding = Mutex::new(Encoding { packetizer: Packetizer::new(encoder.priming), encoder, seq: 0, epoch });
        let packets = out.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let Some(buffer) = sample.buffer() else { return Ok(gst::FlowSuccess::Ok) };
                    let Ok(map) = buffer.map_readable() else { return Ok(gst::FlowSuccess::Ok) };
                    let samples: Vec<i16> = map.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                    let time = capture_time(sink, buffer.pts());
                    encoding.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take(&samples, time, &packets);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        let stopped = Arc::new(AtomicBool::new(false));
        let bus = pipeline.bus().ok_or_else(|| anyhow!("pipeline without a bus"))?;
        let watching = Arc::clone(&stopped);
        std::thread::Builder::new().name("sill-sound-bus".into()).spawn(move || {
            while !watching.load(Ordering::Relaxed) {
                let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(200)) else { continue };
                let why = match message.view() {
                    gst::MessageView::Error(e) => format!("{} ({})", e.error(), e.debug().unwrap_or_default()),
                    gst::MessageView::Eos(_) => "the sound ended".to_owned(),
                    _ => continue,
                };
                if !watching.load(Ordering::Relaxed) {
                    let _ = out.try_send(SoundOut::Ended(why));
                }
                return;
            }
        })?;
        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            stopped.store(true, Ordering::Relaxed);
            let _ = pipeline.set_state(gst::State::Null);
            return Err(anyhow!("the sound would not start: {e}"));
        }
        Ok(Sound { pipeline, stopped })
    }
}

/// An epoch's blocks and encoder, on GStreamer's streaming thread.
#[cfg(feature = "sound")]
struct Encoding {
    encoder: AacEld,
    packetizer: Packetizer,
    seq: u32,
    epoch: u32,
}

#[cfg(feature = "sound")]
impl Encoding {
    /// A chunk captured at wall-clock `time`: the packets of the blocks it completes, to `out`
    /// (dropped when the coordinator is behind). A new segment starts a fresh encoder.
    fn take(&mut self, samples: &[i16], time: f64, out: &mpsc::Sender<SoundOut>) {
        for block in self.packetizer.push(samples, time) {
            if block.segment_start && self.seq > 0 {
                match AacEld::new() {
                    Ok(fresh) => self.encoder = fresh,
                    Err(_) => continue,
                }
            }
            let Some(packet) = self.encoder.encode(&block.samples) else { continue };
            let message = packet_message(self.epoch, self.seq, block.segment_start, packet, block.time);
            self.seq = self.seq.wrapping_add(1);
            let _ = out.try_send(SoundOut::Packet { epoch: self.epoch, message });
        }
    }
}

/// The wall-clock time of a buffer stamped `pts` (running time) by `sink`'s pipeline; now when
/// it has no stamp.
#[cfg(feature = "sound")]
fn capture_time(sink: &gstreamer_app::AppSink, pts: Option<gstreamer::ClockTime>) -> f64 {
    use gstreamer::prelude::*;
    let wall = sill_protocol::framing::now_seconds();
    let (Some(pts), Some(clock), Some(base)) = (pts, sink.clock(), sink.base_time()) else { return wall };
    let now = clock.time();
    #[allow(clippy::cast_precision_loss)] // nanoseconds of a few seconds
    let ago = (now.nseconds() as f64 - (base.nseconds() + pts.nseconds()) as f64) / 1e9;
    wall - ago.clamp(0.0, 1.0)
}

#[cfg(feature = "sound")]
impl Drop for Sound {
    fn drop(&mut self) {
        use gstreamer::prelude::*;
        self.stopped.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = self.pipeline.set_state(gstreamer::State::Null);
    }
}

#[cfg(all(test, feature = "sound"))]
mod tests {
    use super::*;

    fn chunk(frames: usize, value: i16) -> Vec<i16> {
        vec![value; frames * sill_core::sound::CHANNELS]
    }

    #[test]
    fn aac_eld_makes_a_packet_a_block_and_a_cookie() {
        let mut encoder = AacEld::new().unwrap();
        assert_eq!(encoder.asc, [0xF8, 0xE6, 0x40, 0x00], "AOT 39, 48 kHz, stereo, 512 frames");
        assert_eq!(encoder.priming, 256);
        let packet = encoder.encode(&chunk(512, 0)).unwrap();
        assert!(packet.len() < 1000);
    }
}
