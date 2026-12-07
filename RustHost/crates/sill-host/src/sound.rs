//! The computer's sound on the device (kind 43; AudioPipeline, AudioPacketizer and AudioEncoder on
//! the Mac, docs/audio-plan.md): what the speakers play, from PipeWire's monitor of the default
//! output (GStreamer's `pulsesrc`), cut into 512-frame blocks, encoded as AAC-ELD (48 kHz stereo,
//! 128 kbps) and sent one packet a message to every device that plays sound, while Send Audio is
//! on and something streams.
//!
//! - **Blocks** ([`Packetizer`], pure): chunks in, whole packets' frames out. A chunk that does not
//!   start within a quarter of a chunk of where the last one ended (a lost buffer, a stall) ends the
//!   segment: what was short of a block is dropped, never padded, and the next block starts a new
//!   segment (the device resets its decoder and drops the codec's priming).
//! - **Stamps**: each packet's message carries the wall-clock time of its first decoded sample,
//!   the capture time of segment frame `index × 512 − priming`, from GStreamer's capture stamps.
//! - **The encoder** (`AacEld`): the Fraunhofer FDK AAC library, built in only with the cargo
//!   feature `sound` (its license is not Apache-2.0); without it [`Sound::start`] says why, and the
//!   devices' Settings say this build sends no sound.
//! - **Epochs**: each start is a new epoch (its format message first, the packets counting from 0).

use std::collections::VecDeque;

use anyhow::{anyhow, Result};
use sill_protocol::framing::{Kind, Message};
use tokio::sync::mpsc;

/// Samples a second.
pub const SAMPLE_RATE: u32 = 48_000;
/// Interleaved channels.
pub const CHANNELS: usize = 2;
/// Frames a packet decodes to (10.7 ms).
pub const FRAMES_PER_PACKET: usize = 512;
/// The encoder's target.
pub const BITRATE: u32 = 128_000;

/// Whether this build can send sound (the cargo feature `sound`).
pub const AVAILABLE: bool = cfg!(feature = "sound");

/// One packet's frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// `FRAMES_PER_PACKET × CHANNELS` samples, interleaved.
    pub samples: Vec<i16>,
    /// The first block of a segment: a fresh encoder, and the packet carries the segment flag.
    pub segment_start: bool,
    /// Wall-clock seconds of the packet's first decoded sample.
    pub time: f64,
}

/// Chunks in, blocks out, for one epoch.
#[derive(Debug)]
pub struct Packetizer {
    priming: i64,
    buffered: Vec<i16>,
    /// Each chunk's first frame (its number in the segment) and its time, oldest first.
    anchors: VecDeque<(i64, f64)>,
    appended: i64,
    blocks: i64,
    expected: Option<f64>,
    /// Segments begun after a gap.
    pub gaps: u64,
}

impl Packetizer {
    /// A packetizer for an encoder whose output lags its input by `priming` frames.
    pub fn new(priming: u32) -> Packetizer {
        Packetizer {
            priming: i64::from(priming),
            buffered: Vec::new(),
            anchors: VecDeque::new(),
            appended: 0,
            blocks: 0,
            expected: None,
            gaps: 0,
        }
    }

    /// The blocks `samples` (interleaved stereo, its first frame captured at wall-clock `time`)
    /// completes.
    pub fn push(&mut self, samples: &[i16], time: f64) -> Vec<Block> {
        let frames = samples.len() / CHANNELS;
        if frames == 0 {
            return Vec::new();
        }
        #[allow(clippy::cast_precision_loss)] // a chunk's frames
        let span = frames as f64 / f64::from(SAMPLE_RATE);
        if self.expected.is_some_and(|e| (time - e).abs() > span / 4.0) {
            self.gaps += 1;
            self.buffered.clear();
            self.anchors.clear();
            self.appended = 0;
            self.blocks = 0;
        }
        self.anchors.push_back((self.appended, time));
        self.buffered.extend_from_slice(&samples[..frames * CHANNELS]);
        self.appended += i64::try_from(frames).unwrap_or(i64::MAX);
        self.expected = Some(time + span);
        let mut out = Vec::new();
        let per_block = FRAMES_PER_PACKET * CHANNELS;
        while self.buffered.len() >= per_block {
            let samples: Vec<i16> = self.buffered.drain(..per_block).collect();
            #[allow(clippy::cast_possible_wrap)] // 512
            let first = self.blocks * FRAMES_PER_PACKET as i64 - self.priming;
            out.push(Block { samples, segment_start: self.blocks == 0, time: self.time_of(first) });
            self.blocks += 1;
        }
        // Keep the anchors the next stamps can still need: the last at or before the next one.
        #[allow(clippy::cast_possible_wrap)] // 512
        let next = self.blocks * FRAMES_PER_PACKET as i64 - self.priming;
        while self.anchors.len() > 1 && self.anchors[1].0 <= next {
            self.anchors.pop_front();
        }
        out
    }

    /// The time of segment frame `frame`, from the anchor of the chunk it falls in, or from the
    /// first one before it.
    fn time_of(&self, frame: i64) -> f64 {
        let anchor = self.anchors.iter().rev().find(|a| a.0 <= frame).or(self.anchors.front());
        #[allow(clippy::cast_precision_loss)] // frames
        anchor.map_or(0.0, |&(at, t)| t + (frame - at) as f64 / f64::from(SAMPLE_RATE))
    }
}

/// What the sound sends the coordinator.
#[derive(Debug)]
pub enum SoundOut {
    /// An epoch's format message (kind 43, type 1), before its first packet.
    Format {
        /// The epoch.
        epoch: u32,
        /// The whole message.
        message: Message,
    },
    /// One packet's message (kind 43, type 2).
    Packet {
        /// The epoch.
        epoch: u32,
        /// The whole message.
        message: Message,
    },
    /// The capture ended by itself, and why.
    Ended(String),
}

/// AAC-ELD, 48 kHz stereo, 512 frames a packet, by the FDK AAC library.
#[cfg(feature = "sound")]
pub struct AacEld {
    inner: fdk_aac::enc::Encoder,
    out: Vec<u8>,
    /// Its AudioSpecificConfig (the format's cookie wraps it: [`magic_cookie`]).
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

/// How the format carries the codec's configuration ([`magic_cookie`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Cookie {
    /// An ES descriptor around it, as AudioToolbox makes it (tried first).
    #[default]
    Descriptor,
    /// The bare AudioSpecificConfig, as the wire's comment words it (tried when a device plays
    /// none of the sound with the other).
    Bare,
}

impl Cookie {
    /// The cookie for `asc`.
    pub fn of(self, asc: &[u8]) -> Vec<u8> {
        match self {
            Cookie::Descriptor => magic_cookie(asc),
            Cookie::Bare => asc.to_vec(),
        }
    }
}

/// The format's cookie, as AudioToolbox makes and takes it: an MPEG-4 ES descriptor (an `esds`
/// box's body) around the AudioSpecificConfig, not the bare config. The device's decoder takes
/// its cookie as `kAudioConverterDecompressionMagicCookie`, which wants this form for AAC: the
/// bare config left the iPhone silent (2026-12-07: the host sent, the device "played none"), and
/// FFmpeg's AudioToolbox decoder wraps the config the same way (`ffat_get_magic_cookie`), its
/// encoder unwrapping the cookie Apple's encoder gives. Each descriptor's length in four bytes.
pub fn magic_cookie(asc: &[u8]) -> Vec<u8> {
    fn descriptor(out: &mut Vec<u8>, tag: u8, len: usize) {
        out.push(tag);
        #[allow(clippy::cast_possible_truncation)] // 7 bits at a time
        out.extend([21, 14, 7].map(|shift| ((len >> shift) as u8 & 0x7F) | 0x80));
        #[allow(clippy::cast_possible_truncation)]
        out.push(len as u8 & 0x7F);
    }
    let mut out = Vec::with_capacity(35 + asc.len());
    descriptor(&mut out, 0x03, 3 + 5 + 13 + 5 + asc.len()); // ES_Descriptor
    out.extend([0, 0, 0]); // ES_ID 0, no flags
    descriptor(&mut out, 0x04, 13 + 5 + asc.len()); // DecoderConfigDescriptor
    out.push(0x40); // objectTypeIndication: MPEG-4 audio
    out.push(0x15); // streamType 5 (audio) << 2 | upStream 0 | reserved 1
    out.extend([0; 3 + 4 + 4]); // bufferSizeDB, maxBitrate, avgBitrate
    descriptor(&mut out, 0x05, asc.len()); // DecoderSpecificInfo: the AudioSpecificConfig
    out.extend_from_slice(asc);
    out
}

/// The epoch's format message.
#[cfg_attr(not(feature = "sound"), allow(dead_code))] // tested without the feature too
fn format_message(epoch: u32, cookie: Vec<u8>, priming: u32) -> Message {
    let format = sill_protocol::audio::AudioFormat {
        codec: Some(sill_protocol::audio::AAC_ELD.into()),
        sample_rate: Some(SAMPLE_RATE.into()),
        channels: Some(2),
        frames_per_packet: Some(512),
        priming_frames: Some(priming.into()),
        bitrate: Some(BITRATE.into()),
        epoch: Some((epoch & 0xFFFF).into()),
        cookie: Some(cookie),
        source: Some(sill_protocol::audio::AudioFormat::SOURCE_DESKTOP.into()),
        app: None,
    };
    Message::new(Kind::Audio, sill_protocol::audio::AudioMessage::Format(format).serialized())
}

/// One packet's message, stamped with its first decoded sample's time.
#[cfg_attr(not(feature = "sound"), allow(dead_code))]
fn packet_message(epoch: u32, seq: u32, segment_start: bool, packet: Vec<u8>, time: f64) -> Message {
    let packets = sill_protocol::audio::AudioPackets { epoch, seq, segment_start, packets: vec![packet] };
    let mut message = Message::new(Kind::Audio, packets.serialized());
    message.timestamp = time;
    message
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
    pub fn start(_epoch: u32, _cookie: Cookie, _out: mpsc::Sender<SoundOut>) -> Result<Sound> {
        Err(anyhow!("this build has no sound (built without the cargo feature `sound`)"))
    }

    /// Starts epoch `epoch`: its format, then its packets, to `out`.
    #[cfg(feature = "sound")]
    pub fn start(epoch: u32, cookie: Cookie, out: mpsc::Sender<SoundOut>) -> Result<Sound> {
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

        // What the speakers play: the monitor of the default output, in 10.7 ms chunks.
        let source = gst::ElementFactory::make("pulsesrc")
            .property("device", "@DEFAULT_MONITOR@")
            .property("latency-time", 10_667i64)
            .property("buffer-time", 42_667i64)
            .property("client-name", "Sill")
            .build()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(frames: usize, value: i16) -> Vec<i16> {
        vec![value; frames * CHANNELS]
    }

    const CHUNK: f64 = 512.0 / 48_000.0;

    #[test]
    fn whole_blocks_out_stamped_by_their_first_decoded_sample() {
        let mut p = Packetizer::new(256);
        let blocks = p.push(&chunk(480, 1), 100.0);
        assert!(blocks.is_empty(), "short of a block");
        let blocks = p.push(&chunk(480, 2), 100.0 + 480.0 / 48_000.0);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].segment_start);
        assert!((blocks[0].time - (100.0 - 256.0 / 48_000.0)).abs() < 1e-9, "priming before the first frame");
        let blocks = p.push(&chunk(480, 3), 100.0 + 960.0 / 48_000.0);
        assert_eq!(blocks.len(), 1);
        assert!(!blocks[0].segment_start);
        assert!((blocks[0].time - (100.0 + 256.0 / 48_000.0)).abs() < 1e-9, "frame 512 − 256");
        assert_eq!(blocks[0].samples.len(), 1024);
    }

    #[test]
    fn a_gap_starts_a_segment_and_drops_what_was_short() {
        let mut p = Packetizer::new(0);
        assert_eq!(p.push(&chunk(700, 1), 10.0).len(), 1);
        // Jitter within a quarter of a chunk: the same segment.
        assert_eq!(p.push(&chunk(512, 1), 10.0 + 700.0 / 48_000.0 + 0.001).len(), 1);
        assert_eq!(p.gaps, 0);
        // A whole chunk late: a new segment from this chunk; the 188 frames held are dropped.
        let blocks = p.push(&chunk(512, 9), 10.0 + 1212.0 / 48_000.0 + CHUNK);
        assert_eq!(p.gaps, 1);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].segment_start);
        assert!(blocks[0].samples.iter().all(|&s| s == 9));
    }

    #[cfg(feature = "sound")]
    #[test]
    fn aac_eld_makes_a_packet_a_block_and_a_cookie() {
        let mut encoder = AacEld::new().unwrap();
        assert_eq!(encoder.asc, [0xF8, 0xE6, 0x40, 0x00], "AOT 39, 48 kHz, stereo, 512 frames");
        assert_eq!(encoder.priming, 256);
        let packet = encoder.encode(&chunk(512, 0)).unwrap();
        assert!(packet.len() < 1000);
    }

    #[test]
    fn the_cookie_is_an_es_descriptor_around_the_config() {
        let cookie = magic_cookie(&[0xF8, 0xE6, 0x40, 0x00]);
        assert_eq!(
            cookie,
            [
                0x03, 0x80, 0x80, 0x80, 30, 0, 0, 0, // ES_Descriptor
                0x04, 0x80, 0x80, 0x80, 22, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // DecoderConfig
                0x05, 0x80, 0x80, 0x80, 4, 0xF8, 0xE6, 0x40, 0x00, // the AudioSpecificConfig
            ]
        );
    }

    #[test]
    fn the_messages_are_kind_43_and_parse() {
        let format = format_message(70_000, vec![1, 2], 256);
        assert_eq!(format.kind, Kind::Audio);
        let Some(sill_protocol::audio::AudioMessage::Format(f)) =
            sill_protocol::audio::AudioMessage::parse(&format.payload)
        else {
            panic!("a format")
        };
        assert_eq!((f.epoch, f.priming_frames, f.frames_per_packet), (Some(70_000 & 0xFFFF), Some(256), Some(512)));
        let packet = packet_message(3, 7, true, vec![9; 170], 12.5);
        assert!((packet.timestamp - 12.5).abs() < f64::EPSILON);
        let Some(sill_protocol::audio::AudioMessage::Packets(p)) =
            sill_protocol::audio::AudioMessage::parse(&packet.payload)
        else {
            panic!("packets")
        };
        assert_eq!((p.epoch, p.seq, p.segment_start, p.packets.len()), (3, 7, true, 1));
    }
}
