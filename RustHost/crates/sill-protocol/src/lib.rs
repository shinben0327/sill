//! Sill's wire protocol in pure Rust: framing, payloads, identities and pairing.
//!
//! This crate mirrors `Sources/StreamProtocol/` of the Sill repository, the Swift module both
//! the Mac host and the iOS app use. It does no I/O, so every rule of the wire is testable
//! here, and its tests carry the same known-answer vectors as `Tests/checks/protocol`.
//!
//! | Module | Swift source | What |
//! |---|---|---|
//! | [`address`] | AddressParser.swift | the strict parser for addresses people type and links carry |
//! | [`framing`] | StreamMessage.swift | the 14-byte header, message kinds, payload caps, a reader |
//! | [`video`] | StreamMessage.swift | kind 0 parameter sets, Annex B → length-prefixed frames |
//! | [`audio`] | Audio.swift | kind 43, the host's sound: its format and packets |
//! | [`blobs`] | Switcher.swift (`ImageBlob`) | kind 3 thumbnails and kind 4 icons |
//! | [`messages`] | Switcher, Input, Viewport, HostSettings, Remote, Compatibility… | the JSON payloads |
//! | [`identity`] | RemoteIdentity.swift, Remote.swift | keys, SPKI pins, Mac ID, certificate, kind 18 |
//! | [`pairing`] | Pairing.swift | the code, proofs, recognition tag, pair link |
//! | [`version`] | Compatibility.swift | version parsing and ordering |
//! | [`text`] | SafeText.swift | cleaning peer-supplied labels |
//!
//! The compatibility floor (docs/COMPATIBILITY.md) binds this crate as it binds the Swift one:
//! additive changes only, and nothing new sent to a peer that did not say it takes it.

pub mod address;
pub mod audio;
pub mod blobs;
pub mod framing;
pub mod identity;
pub mod messages;
pub mod pairing;
pub mod text;
pub mod version;
pub mod video;

/// The ALPN of a session connection.
pub const ALPN_SESSION: &[u8] = b"sill/1";
/// The ALPN of a pairing connection.
pub const ALPN_PAIRING: &[u8] = b"sill-pair/1";
/// The server name every device sends (and the host ignores).
pub const TLS_SERVER_NAME: &str = "sill";
/// The Bonjour service type.
pub const SERVICE_TYPE: &str = "_sill._tcp";
/// The default remote port.
pub const DEFAULT_REMOTE_PORT: u16 = 7455;
