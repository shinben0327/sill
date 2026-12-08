//! The computer's sound on the device (kind 43; AudioPipeline, AudioPacketizer and AudioEncoder on
//! the Mac, docs/audio-plan.md): what the speakers play, cut into 512-frame blocks, encoded as
//! AAC-ELD (48 kHz stereo, 128 kbps) and sent one packet a message to every device that plays
//! sound, while Send Audio is on and something streams. A platform's [`SoundSource`] captures and
//! encodes (`sill-media`'s, from PipeWire on Linux); the rules and the messages are here.
//!
//! - **Blocks** ([`Packetizer`], pure): chunks in, whole packets' frames out. A chunk that does not
//!   start within a quarter of a chunk of where the last one ended (a lost buffer, a stall) ends the
//!   segment: what was short of a block is dropped, never padded, and the next block starts a new
//!   segment (the device resets its decoder and drops the codec's priming).
//! - **Stamps**: each packet's message carries the wall-clock time of its first decoded sample,
//!   the capture time of segment frame `index × 512 − priming`, from GStreamer's capture stamps.
//! - **The encoder**: the Fraunhofer FDK AAC library in `sill-media`, built in only with its cargo
//!   feature `sound` (its license is not Apache-2.0); without it [`SoundSource::unavailable`] says
//!   why, and the devices' Settings say this build sends no sound.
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
pub fn format_message(epoch: u32, cookie: Vec<u8>, priming: u32) -> Message {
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
pub fn packet_message(epoch: u32, seq: u32, segment_start: bool, packet: Vec<u8>, time: f64) -> Message {
    let packets = sill_protocol::audio::AudioPackets { epoch, seq, segment_start, packets: vec![packet] };
    let mut message = Message::new(Kind::Audio, packets.serialized());
    message.timestamp = time;
    message
}

/// A platform's sound, captured and encoded (`AudioPipeline` on the Mac).
pub trait SoundSource: Send + Sync {
    /// Why this host sends no sound, if it cannot (a build without the encoder); `None` when it can.
    fn unavailable(&self) -> Option<String>;
    /// Starts epoch `epoch`: its format (carrying `cookie`'s form of the codec's configuration),
    /// then its packets, to `out`. It stops when the returned value is dropped.
    fn start(&self, epoch: u32, cookie: Cookie, out: mpsc::Sender<SoundOut>) -> Result<Box<dyn Send>>;
}

/// No sound: a host that sends none, and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoSound;

impl SoundSource for NoSound {
    fn unavailable(&self) -> Option<String> {
        Some("This host sends no sound.".into())
    }
    fn start(&self, _epoch: u32, _cookie: Cookie, _out: mpsc::Sender<SoundOut>) -> Result<Box<dyn Send>> {
        Err(anyhow!("this host sends no sound"))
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
