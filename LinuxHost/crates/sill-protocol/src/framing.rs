//! Framing: the 14-byte header every message carries, the message kinds, and the caps on what a
//! header may announce.
//!
//! Mirrors `Sources/StreamProtocol/StreamMessage.swift` (`StreamMessageKind`, `StreamHeader`,
//! `StreamMessage`, `ParameterSets`). The layout is part of the compatibility floor
//! (docs/COMPATIBILITY.md): it never changes.
//!
//! ```text
//! offset  size  field
//!      0     1  kind (u8; an unknown kind is skipped, never fatal)
//!      1     8  timestamp: f64 bit pattern, big-endian, host wall clock in seconds since 1970
//!      9     1  keyframe flag (1 = keyframe, anything else = not)
//!     10     4  payload length, u32 big-endian
//!     14     …  payload
//! ```

use std::time::{SystemTime, UNIX_EPOCH};

/// Length of the header in bytes.
pub const HEADER_LENGTH: usize = 14;

/// Caps on the payload length a header may announce. A reader that waits for whatever a header
/// says can be held, or fed bytes that parse as a gigabyte payload, so each side refuses more
/// than it could legitimately receive and closes (`StreamMessage.max…Payload`).
pub mod caps {
    /// Any device → host message, on both doors. The largest real one is a few hundred bytes.
    pub const MAX_CLIENT_PAYLOAD: usize = 1 << 20;
    /// The one message of a pairing connection (kind 19).
    pub const MAX_PAIRING_PAYLOAD: usize = 4096;
    /// A video frame, as a device accepts it.
    pub const MAX_FRAME_PAYLOAD: usize = 32 << 20;
    /// Any other host → device message (window lists, icons, thumbnails, the app list).
    pub const MAX_OTHER_HOST_PAYLOAD: usize = 4 << 20;
}

/// A message kind (`StreamMessageKind`). Numbers are never reused; a kind this build does not know
/// is kept as [`Kind::Unknown`] with its number so a reader can skip it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// 0, host → device: [`crate::video::ParameterSets`].
    ParameterSets,
    /// 1, host → device: one HEVC access unit, length-prefixed NAL units (hvcC style).
    Frame,
    /// 2, host → device: JSON `WindowList`.
    WindowList,
    /// 3, host → device: window ID (u32 BE) + JPEG.
    Thumbnail,
    /// 4, host → device: bundle ID (u16 BE length + UTF-8) + PNG.
    AppIcon,
    /// 5, host → device: JSON `[AppInfo]`.
    AppList,
    /// 6, device → host: JSON `StreamSource`.
    SelectSource,
    /// 7, device → host: JSON `LaunchApp`.
    LaunchApp,
    /// 8, device → host: JSON `InputEvent`.
    Input,
    /// 9, device → host: JSON `Viewport`.
    Viewport,
    /// 10, device → host: 8 bytes, the device clock (f64 BE), echoed as 11.
    Ping,
    /// 11, host → device: the ping payload, unchanged.
    Pong,
    /// 12, device → host: JSON `ClientStats`, about once a second.
    ClientStats,
    /// 13, host → device, empty: keeps the device's Wi-Fi out of power save during a session.
    Tick,
    /// 14, host → device: the host's cursor image.
    CursorShape,
    /// 15, device → host: JSON `WindowCommand`.
    WindowCommand,
    /// 16, host → device: JSON `HostSettingsState`.
    HostSettings,
    /// 17, device → host: JSON `HostSettingsChange`.
    ChangeSettings,
    /// 18, host → device: JSON `SignedMacInfo`.
    MacInfo,
    /// 19, device → host: JSON `PairRequest`, the one message of a `sill-pair/1` connection.
    PairRequest,
    /// 20, host → device: JSON `PairResult`; the host then closes.
    PairResult,
    /// 21, device → host, empty: "show your pairing code" (home door only).
    PairingWanted,
    /// 22, host → device: JSON `Goodbye`, sent before the host closes a session on purpose.
    Goodbye,
    /// 23, device → host: JSON `Hello`, the first message of every session.
    Hello,
    /// 24, host → device: JSON `MacMenu`.
    MacMenu,
    /// 25, device → host: JSON `PressMenuItem`.
    PressMenuItem,
    /// 26, host → device: JSON `MacPointer`.
    MacPointer,
    /// 27, device → host: JSON `FetchMenu`.
    FetchMenu,
    /// 28, device → host: JSON `TrackpadGesture`.
    Gesture,
    /// 32, both ways: JSON `Clipboard`.
    Clipboard,
    /// 43, host → device: `AudioMessage`.
    Audio,
    /// 44, device → host, empty: the device's picture was interrupted; send a keyframe.
    KeyframeRequest,
    /// 47, device → host, empty: step the Desktop to the next display.
    NextDisplay,
    /// Any other number: skipped by readers.
    Unknown(u8),
}

impl Kind {
    /// The kind for a byte on the wire.
    pub fn from_u8(byte: u8) -> Kind {
        match byte {
            0 => Kind::ParameterSets,
            1 => Kind::Frame,
            2 => Kind::WindowList,
            3 => Kind::Thumbnail,
            4 => Kind::AppIcon,
            5 => Kind::AppList,
            6 => Kind::SelectSource,
            7 => Kind::LaunchApp,
            8 => Kind::Input,
            9 => Kind::Viewport,
            10 => Kind::Ping,
            11 => Kind::Pong,
            12 => Kind::ClientStats,
            13 => Kind::Tick,
            14 => Kind::CursorShape,
            15 => Kind::WindowCommand,
            16 => Kind::HostSettings,
            17 => Kind::ChangeSettings,
            18 => Kind::MacInfo,
            19 => Kind::PairRequest,
            20 => Kind::PairResult,
            21 => Kind::PairingWanted,
            22 => Kind::Goodbye,
            23 => Kind::Hello,
            24 => Kind::MacMenu,
            25 => Kind::PressMenuItem,
            26 => Kind::MacPointer,
            27 => Kind::FetchMenu,
            28 => Kind::Gesture,
            32 => Kind::Clipboard,
            43 => Kind::Audio,
            44 => Kind::KeyframeRequest,
            47 => Kind::NextDisplay,
            other => Kind::Unknown(other),
        }
    }

    /// The byte this kind is written as.
    pub fn as_u8(self) -> u8 {
        match self {
            Kind::ParameterSets => 0,
            Kind::Frame => 1,
            Kind::WindowList => 2,
            Kind::Thumbnail => 3,
            Kind::AppIcon => 4,
            Kind::AppList => 5,
            Kind::SelectSource => 6,
            Kind::LaunchApp => 7,
            Kind::Input => 8,
            Kind::Viewport => 9,
            Kind::Ping => 10,
            Kind::Pong => 11,
            Kind::ClientStats => 12,
            Kind::Tick => 13,
            Kind::CursorShape => 14,
            Kind::WindowCommand => 15,
            Kind::HostSettings => 16,
            Kind::ChangeSettings => 17,
            Kind::MacInfo => 18,
            Kind::PairRequest => 19,
            Kind::PairResult => 20,
            Kind::PairingWanted => 21,
            Kind::Goodbye => 22,
            Kind::Hello => 23,
            Kind::MacMenu => 24,
            Kind::PressMenuItem => 25,
            Kind::MacPointer => 26,
            Kind::FetchMenu => 27,
            Kind::Gesture => 28,
            Kind::Clipboard => 32,
            Kind::Audio => 43,
            Kind::KeyframeRequest => 44,
            Kind::NextDisplay => 47,
            Kind::Unknown(byte) => byte,
        }
    }
}

/// A parsed header (`StreamHeader`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Header {
    /// What the payload is.
    pub kind: Kind,
    /// Sender's wall clock, seconds since 1970 (approximate across devices).
    pub timestamp: f64,
    /// Whether a frame is a keyframe (only meaningful for kind 1).
    pub is_keyframe: bool,
    /// Bytes of payload that follow the header.
    pub payload_length: usize,
}

impl Header {
    /// Parses the first [`HEADER_LENGTH`] bytes. `None` when fewer are given.
    pub fn parse(bytes: &[u8]) -> Option<Header> {
        let bytes: &[u8; HEADER_LENGTH] = bytes.get(..HEADER_LENGTH)?.try_into().ok()?;
        let ts_bits = u64::from_be_bytes(bytes[1..9].try_into().ok()?);
        let len = u32::from_be_bytes(bytes[10..14].try_into().ok()?);
        Some(Header {
            kind: Kind::from_u8(bytes[0]),
            timestamp: f64::from_bits(ts_bits),
            is_keyframe: bytes[9] == 1,
            payload_length: len as usize,
        })
    }
}

/// One whole message (`StreamMessage`).
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// What the payload is.
    pub kind: Kind,
    /// Sender's wall clock, seconds since 1970.
    pub timestamp: f64,
    /// Whether a frame is a keyframe.
    pub is_keyframe: bool,
    /// The payload bytes.
    pub payload: Vec<u8>,
}

/// Errors from encoding a message.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FramingError {
    /// The payload does not fit the u32 length field.
    #[error("payload of {0} bytes does not fit a u32 length")]
    TooLong(usize),
}

impl Message {
    /// A message stamped with the current wall clock and no keyframe flag.
    pub fn new(kind: Kind, payload: Vec<u8>) -> Message {
        Message {
            kind,
            timestamp: now_seconds(),
            is_keyframe: false,
            payload,
        }
    }

    /// The bytes on the wire: header then payload (`StreamMessage.serialized()`).
    pub fn to_bytes(&self) -> Result<Vec<u8>, FramingError> {
        let len = u32::try_from(self.payload.len())
            .map_err(|_| FramingError::TooLong(self.payload.len()))?;
        let mut out = Vec::with_capacity(HEADER_LENGTH + self.payload.len());
        out.push(self.kind.as_u8());
        out.extend_from_slice(&self.timestamp.to_bits().to_be_bytes());
        out.push(u8::from(self.is_keyframe));
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }
}

/// Seconds since 1970 as an `f64`, the header's clock.
pub fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Why a reader stopped.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReadError {
    /// A header announced more than the reader's cap: the peer is broken or hostile; close.
    #[error("header announces {announced} bytes, more than the cap of {cap}")]
    OverCap {
        /// What the header said.
        announced: usize,
        /// The reader's cap.
        cap: usize,
    },
}

/// An incremental reader: feed it bytes as they arrive, take whole messages out.
///
/// Unknown kinds come out as [`Kind::Unknown`] so the caller can skip them; a header past the cap
/// is an error and the connection should close (the Mac's `MessageReader`).
#[derive(Debug)]
pub struct MessageReader {
    buffer: Vec<u8>,
    cap: usize,
}

impl MessageReader {
    /// A reader that refuses payloads over `cap` bytes (see [`caps`]).
    pub fn new(cap: usize) -> MessageReader {
        MessageReader {
            buffer: Vec::new(),
            cap,
        }
    }

    /// Appends received bytes.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The next whole message, `Ok(None)` while more bytes are needed.
    pub fn next_message(&mut self) -> Result<Option<Message>, ReadError> {
        let Some(header) = Header::parse(&self.buffer) else {
            return Ok(None);
        };
        if header.payload_length > self.cap {
            return Err(ReadError::OverCap {
                announced: header.payload_length,
                cap: self.cap,
            });
        }
        let total = HEADER_LENGTH + header.payload_length;
        if self.buffer.len() < total {
            return Ok(None);
        }
        let payload = self.buffer[HEADER_LENGTH..total].to_vec();
        self.buffer.drain(..total);
        Ok(Some(Message {
            kind: header.kind,
            timestamp: header.timestamp,
            is_keyframe: header.is_keyframe,
            payload,
        }))
    }

    /// Bytes held that are not a whole message yet.
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_known_kind_round_trips_and_unknown_keeps_its_number() {
        for byte in 0..=u8::MAX {
            assert_eq!(Kind::from_u8(byte).as_u8(), byte);
        }
        for byte in [29, 30, 31, 33, 42, 45, 46, 48, 255] {
            assert_eq!(Kind::from_u8(byte), Kind::Unknown(byte));
        }
        assert_eq!(Kind::from_u8(32), Kind::Clipboard);
        assert_eq!(Kind::from_u8(44), Kind::KeyframeRequest);
    }

    #[test]
    fn header_layout_is_the_swift_one() {
        let message = Message {
            kind: Kind::Frame,
            timestamp: 1.5,
            is_keyframe: true,
            payload: vec![9, 8, 7],
        };
        let bytes = message.to_bytes().unwrap();
        assert_eq!(bytes.len(), HEADER_LENGTH + 3);
        assert_eq!(bytes[0], 1);
        assert_eq!(&bytes[1..9], &1.5f64.to_bits().to_be_bytes());
        assert_eq!(bytes[9], 1);
        assert_eq!(&bytes[10..14], &[0, 0, 0, 3]);
        assert_eq!(&bytes[14..], &[9, 8, 7]);
        let header = Header::parse(&bytes).unwrap();
        assert_eq!(header.kind, Kind::Frame);
        assert!((header.timestamp - 1.5).abs() < f64::EPSILON);
        assert!(header.is_keyframe);
        assert_eq!(header.payload_length, 3);
    }

    #[test]
    fn keyframe_flag_is_exactly_one() {
        let mut bytes = Message::new(Kind::Frame, vec![]).to_bytes().unwrap();
        bytes[9] = 2;
        assert!(!Header::parse(&bytes).unwrap().is_keyframe);
    }

    #[test]
    fn reader_waits_splits_and_refuses_over_cap() {
        let a = Message::new(Kind::Ping, vec![1; 8]).to_bytes().unwrap();
        let b = Message::new(Kind::Unknown(33), vec![2; 5])
            .to_bytes()
            .unwrap();
        let mut all = a.clone();
        all.extend_from_slice(&b);
        let mut reader = MessageReader::new(caps::MAX_CLIENT_PAYLOAD);
        for byte in &all[..all.len() - 1] {
            reader.push(std::slice::from_ref(byte));
        }
        let first = reader.next_message().unwrap().unwrap();
        assert_eq!(first.kind, Kind::Ping);
        assert_eq!(reader.next_message().unwrap(), None);
        reader.push(&all[all.len() - 1..]);
        let second = reader.next_message().unwrap().unwrap();
        assert_eq!(second.kind, Kind::Unknown(33));
        assert_eq!(second.payload, vec![2; 5]);
        assert_eq!(reader.buffered(), 0);

        let mut hostile = MessageReader::new(caps::MAX_PAIRING_PAYLOAD);
        let mut header = Message::new(Kind::PairRequest, vec![]).to_bytes().unwrap();
        header[10..14].copy_from_slice(&(5000u32).to_be_bytes());
        hostile.push(&header);
        assert_eq!(
            hostile.next_message(),
            Err(ReadError::OverCap {
                announced: 5000,
                cap: 4096
            })
        );
    }
}
