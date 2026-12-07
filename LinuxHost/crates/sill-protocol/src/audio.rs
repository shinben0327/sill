//! Kind 43, the host's sound on the device (Audio.swift, docs/audio-plan.md §3).
//!
//! A payload's first byte says what follows: type 1, how to decode what follows (JSON
//! [`AudioFormat`]); type 2, codec packets of one epoch (binary [`AudioPackets`]). A reader skips
//! a type it does not know.
//!
//! A host sends kind 43 only to a device whose hello lists a codec the host makes
//! ([`choose_codec`]), and only while Send Audio is on.

use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// AAC-ELD: 48 kHz stereo, 480 or 512 frames a packet, 128 kbps. The only codec devices play.
pub const AAC_ELD: &str = "aac-eld";

/// The codec a host sends a device: the first of the device's list (best first) that the host
/// makes. `None` for no list (a device that plays no sound) or nothing in common.
pub fn choose_codec<'a>(offered: Option<&'a [String]>, makes: &[&str]) -> Option<&'a str> {
    offered?.iter().map(String::as_str).find(|c| makes.contains(c))
}

/// Type 1: how to decode the packets of an epoch. Every field optional.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioFormat {
    /// [`AAC_ELD`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    /// 48000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i64>,
    /// 2.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<i64>,
    /// 480 or 512: the frames each packet decodes to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames_per_packet: Option<i64>,
    /// The decoded frames a new segment starts with that are the codec's own (dropped).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priming_frames: Option<i64>,
    /// The encoder's target in bits per second (display only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i64>,
    /// The epoch of the packets this format belongs to (0 to 65535, wrapping).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<i64>,
    /// The codec's magic cookie (AAC-ELD: its AudioSpecificConfig); base64 in the JSON.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "base64_data")]
    pub cookie: Option<Vec<u8>>,
    /// What the sound is of, display only: `"app"`, `"desktop"` or `"test"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The app whose sound this is, with `source` `"app"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

impl AudioFormat {
    /// `source` for the Desktop's sound.
    pub const SOURCE_DESKTOP: &'static str = "desktop";
    /// `source` for one app's.
    pub const SOURCE_APP: &'static str = "app";
}

/// `Data` as `JSONEncoder` writes it: base64, standard alphabet, padded.
mod base64_data {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(clippy::ref_option)] // serde's `with` hands a reference to the field
    pub fn serialize<S: Serializer>(value: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(bytes) => s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let text = Option::<String>::deserialize(d)?;
        text.map(|t| base64::engine::general_purpose::STANDARD.decode(t).map_err(serde::de::Error::custom)).transpose()
    }
}

/// Type 2: one or more packets of one epoch, back to back. The message header's time stamp is
/// the first packet's first sample on the host's wall clock; the rest follow
/// `frames_per_packet / sample_rate` apart.
///
/// ```text
/// type 2 · epoch u16 · seq u32 · flags u8 · count u8 · count × (length u16 · bytes)
/// ```
///
/// Flags bit 0: the first packet starts a segment (the device resets its decoder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPackets {
    /// The encoder's epoch (written modulo 65,536).
    pub epoch: u32,
    /// The first packet's number in its epoch, from 0.
    pub seq: u32,
    /// The first packet starts a segment.
    pub segment_start: bool,
    /// 1 to 255 packets.
    pub packets: Vec<Vec<u8>>,
}

impl AudioPackets {
    /// The most packets one message carries.
    pub const MAX_COUNT: usize = 255;
    /// The longest packet the layout carries.
    pub const MAX_PACKET_BYTES: usize = 65_535;
    /// The type, epoch, seq, flags and count.
    pub const HEADER_BYTES: usize = 9;

    /// The payload, its type byte first. At most [`Self::MAX_COUNT`] packets and
    /// [`Self::MAX_PACKET_BYTES`] of each are written.
    pub fn serialized(&self) -> Vec<u8> {
        let kept = &self.packets[..self.packets.len().min(Self::MAX_COUNT)];
        let mut d = Vec::with_capacity(Self::HEADER_BYTES + kept.iter().map(|p| 2 + p.len()).sum::<usize>());
        d.push(AudioMessage::TYPE_PACKETS);
        #[allow(clippy::cast_possible_truncation)] // modulo 65,536, as the wire says
        d.extend_from_slice(&(self.epoch as u16).to_be_bytes());
        d.extend_from_slice(&self.seq.to_be_bytes());
        d.push(u8::from(self.segment_start));
        #[allow(clippy::cast_possible_truncation)] // at most 255
        d.push(kept.len() as u8);
        for p in kept {
            let n = p.len().min(Self::MAX_PACKET_BYTES);
            #[allow(clippy::cast_possible_truncation)] // at most 65,535
            d.extend_from_slice(&(n as u16).to_be_bytes());
            d.extend_from_slice(&p[..n]);
        }
        d
    }
}

/// A kind 43 payload, either type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioMessage {
    /// Type 1.
    Format(AudioFormat),
    /// Type 2.
    Packets(AudioPackets),
}

impl AudioMessage {
    /// Type 1's byte.
    pub const TYPE_FORMAT: u8 = 1;
    /// Type 2's byte.
    pub const TYPE_PACKETS: u8 = 2;
    /// The largest format payload a device takes.
    pub const MAX_FORMAT_PAYLOAD: usize = 4096;
    /// The largest packets payload a device takes: a host batches within it.
    pub const MAX_PACKETS_PAYLOAD: usize = 16_384;

    /// The payload, its type byte first.
    pub fn serialized(&self) -> Vec<u8> {
        match self {
            AudioMessage::Format(f) => {
                let mut d = vec![Self::TYPE_FORMAT];
                d.extend_from_slice(&crate::messages::encode(f));
                d
            }
            AudioMessage::Packets(p) => p.serialized(),
        }
    }

    /// `None` for an empty payload, an unknown type, a format too big or not JSON, and packets too
    /// big, cut short, counting none, running past the end or with bytes left over.
    pub fn parse(payload: &[u8]) -> Option<AudioMessage> {
        match *payload.first()? {
            Self::TYPE_FORMAT => {
                if payload.len() > Self::MAX_FORMAT_PAYLOAD {
                    return None;
                }
                crate::messages::decode(&payload[1..]).map(AudioMessage::Format)
            }
            Self::TYPE_PACKETS => {
                if payload.len() > Self::MAX_PACKETS_PAYLOAD || payload.len() < AudioPackets::HEADER_BYTES {
                    return None;
                }
                let epoch = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
                let seq = u32::from_be_bytes([payload[3], payload[4], payload[5], payload[6]]);
                let segment_start = payload[7] & 1 == 1;
                let count = usize::from(payload[8]);
                if count == 0 {
                    return None;
                }
                let mut packets = Vec::with_capacity(count);
                let mut at = AudioPackets::HEADER_BYTES;
                for _ in 0..count {
                    let length = usize::from(u16::from_be_bytes([*payload.get(at)?, *payload.get(at + 1)?]));
                    at += 2;
                    packets.push(payload.get(at..at + length)?.to_vec());
                    at += length;
                }
                (at == payload.len()).then_some(AudioMessage::Packets(AudioPackets {
                    epoch,
                    seq,
                    segment_start,
                    packets,
                }))
            }
            _ => None,
        }
    }
}

/// The cookie as base64, for logs and tests.
pub fn cookie_base64(cookie: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(cookie)
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)] // test bytes, wrapping on purpose
mod tests {
    use super::*;

    fn packets(epoch: u32, seq: u32, start: bool, packets: Vec<Vec<u8>>) -> Vec<u8> {
        AudioPackets { epoch, seq, segment_start: start, packets }.serialized()
    }

    fn eld() -> Vec<u8> {
        (0..162u32).map(|i| (i.wrapping_mul(7).wrapping_add(1)) as u8).collect()
    }

    #[test]
    fn the_plan_s_example() {
        let example = packets(3, 0, true, vec![eld()]);
        assert_eq!(hex::encode(&example[..11]), "02000300000000010100a2");
        assert_eq!(example.len(), 173);
        assert_eq!(&example[11..], eld().as_slice());
        let message = crate::framing::Message {
            timestamp: 1.0,
            ..crate::framing::Message::new(crate::framing::Kind::Audio, example.clone())
        };
        assert_eq!(message.to_bytes().unwrap().len(), 187, "with the header");
        assert_eq!(
            AudioMessage::parse(&example),
            Some(AudioMessage::Packets(AudioPackets { epoch: 3, seq: 0, segment_start: true, packets: vec![eld()] }))
        );
    }

    #[test]
    fn packets_round_trip_wrap_and_are_big_endian() {
        let many: Vec<Vec<u8>> = (0..255usize).map(|i| vec![i as u8; i % 40]).collect();
        let bytes = packets(65_535, 4_000_000_000, false, many.clone());
        assert_eq!(
            AudioMessage::parse(&bytes),
            Some(AudioMessage::Packets(AudioPackets {
                epoch: 65_535,
                seq: 4_000_000_000,
                segment_start: false,
                packets: many
            }))
        );
        let wrapped = AudioMessage::parse(&packets(70_000, 1, false, vec![eld()]));
        assert!(matches!(wrapped, Some(AudioMessage::Packets(p)) if p.epoch == 4464));
        assert_eq!(hex::encode(&packets(0x0102, 0x0304_0506, false, vec![vec![9]])[..9]), "020102030405060001");

        let mut flagged = packets(3, 0, true, vec![eld()]);
        flagged[7] = 0x03;
        assert!(matches!(AudioMessage::parse(&flagged), Some(AudioMessage::Packets(p)) if p.segment_start));
        flagged[7] = 0xFE;
        assert!(matches!(AudioMessage::parse(&flagged), Some(AudioMessage::Packets(p)) if !p.segment_start));

        let lots = packets(1, 1, false, vec![vec![1]; 300]);
        assert!(matches!(AudioMessage::parse(&lots), Some(AudioMessage::Packets(p)) if p.packets.len() == 255));
    }

    #[test]
    fn the_format_is_json_after_its_byte() {
        let format = AudioFormat {
            codec: Some(AAC_ELD.into()),
            sample_rate: Some(48_000),
            channels: Some(2),
            frames_per_packet: Some(480),
            priming_frames: Some(240),
            bitrate: Some(128_000),
            epoch: Some(3),
            cookie: Some(vec![0xF8, 0xF0, 0x21, 0x2C]),
            source: Some(AudioFormat::SOURCE_DESKTOP.into()),
            app: None,
        };
        let bytes = AudioMessage::Format(format.clone()).serialized();
        assert_eq!(bytes[0], 1);
        let json = std::str::from_utf8(&bytes[1..]).unwrap();
        assert!(json.contains(r#""cookie":"+PAhLA==""#), "{json}");
        assert!(json.contains(r#""framesPerPacket":480"#));
        assert_eq!(AudioMessage::parse(&bytes), Some(AudioMessage::Format(format)));
        assert_eq!(AudioMessage::parse(b"\x01{}"), Some(AudioMessage::Format(AudioFormat::default())));
    }

    #[test]
    fn what_a_reader_refuses() {
        let example = packets(3, 0, true, vec![eld()]);
        let with_type = |t: u8| [&[t][..], &example[1..]].concat();
        let long_format = |n: usize| [b"\x01{\"app\":\"".as_slice(), &vec![b'a'; n], b"\"}"].concat();
        let refused: Vec<(&str, Vec<u8>)> = vec![
            ("empty", vec![]),
            ("type 3", with_type(3)),
            ("type 0", with_type(0)),
            ("type 1 alone", vec![1]),
            ("type 1 not JSON", b"\x01aac".to_vec()),
            ("type 1 over 4 KB", long_format(4100)),
            ("type 2 alone", vec![2]),
            ("type 2 header cut", example[..8].to_vec()),
            ("count 0", vec![2, 0, 3, 0, 0, 0, 0, 1, 0]),
            ("count 0 with bytes", vec![2, 0, 3, 0, 0, 0, 0, 1, 0, 0, 1, 7]),
            ("length past the end", example[..example.len() - 1].to_vec()),
            ("bytes left over", [&example[..], &[0]].concat()),
            ("second packet missing", packets(3, 0, false, vec![eld(), eld()])[..=9 + 2 + 162].to_vec()),
        ];
        for (name, bytes) in refused {
            assert_eq!(AudioMessage::parse(&bytes), None, "{name}");
        }
        assert!(AudioMessage::parse(&long_format(4085)).is_some(), "4,096 bytes are taken");
        let mut count_too_high = packets(3, 0, false, vec![eld()]);
        count_too_high[8] = 2;
        assert_eq!(AudioMessage::parse(&count_too_high), None);
        let big = vec![1u8; 16_384 - 9 - 2];
        assert!(AudioMessage::parse(&packets(1, 1, false, vec![big.clone()])).is_some(), "16,384 bytes are taken");
        assert_eq!(AudioMessage::parse(&packets(1, 1, false, vec![[big, vec![1]].concat()])), None);
    }

    #[test]
    fn damaged_payloads_never_panic_and_type_2_writes_back_the_same() {
        // A small deterministic generator: the same 2,000 cases every run.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for i in 0..2000 {
            let mut d: Vec<u8> = if i < 1000 {
                let len = (next() % 41) as usize;
                let mut d: Vec<u8> = (0..len).map(|_| next() as u8).collect();
                if !d.is_empty() && i % 3 < 2 {
                    d[0] = if i % 3 == 0 { 2 } else { 1 };
                }
                d
            } else {
                let n = 1 + (next() % 4) as usize;
                let ps = (0..n).map(|_| (0..next() % 21).map(|_| next() as u8).collect()).collect();
                packets((next() % 65_536) as u32, next() as u32, next() % 2 == 0, ps)
            };
            if i >= 1000 {
                match next() % 4 {
                    0 => d.truncate((next() as usize) % (d.len() + 1)),
                    1 => {
                        let at = (next() as usize) % d.len();
                        d[at] ^= 1 + (next() % 255) as u8;
                    }
                    2 => d.push(next() as u8),
                    _ => {}
                }
            }
            if let Some(AudioMessage::Packets(p)) = AudioMessage::parse(&d) {
                let mut again = p.serialized();
                again[7] = d[7];
                assert_eq!(again, d);
            }
        }
    }

    #[test]
    fn the_codec_is_the_device_s_first_the_host_makes() {
        let list = vec!["opus".to_owned(), AAC_ELD.to_owned()];
        assert_eq!(choose_codec(Some(&list), &[AAC_ELD]), Some(AAC_ELD));
        assert_eq!(choose_codec(None, &[AAC_ELD]), None, "a device that plays no sound");
        assert_eq!(choose_codec(Some(&["opus".to_owned()]), &[AAC_ELD]), None);
        assert_eq!(cookie_base64(&[0xF8, 0xF0, 0x21, 0x2C]), "+PAhLA==");
    }
}
