//! The Sill Linux host: everything with I/O, around the pure [`sill_protocol`] crate.
//!
//! | Module | Mac host counterpart | What |
//! |---|---|---|
//! | [`store`] | KeychainIdentityStore, RemoteAccess's list | identity, recognition key, paired devices on disk |
//! | [`config`] | HostConfig | `config.toml` |
//! | [`tls`] | RemoteTLS | pinned mutual TLS 1.3 |
//! | [`pairing`] | PairingWindow, AskLimits | the pairing window's rules (pure) |
//! | [`origin`] | OriginPolicy | where a connection comes from, which door admits it |
//! | [`host`] | RemoteAccess, TrustBox, DoorPolicy | shared state: identity, trust, settings, pairing |
//! | [`door`] | Door | listeners, admission, pairing connections |
//! | [`session`] | StreamServer's clients | one device's reader, writer, ticks and frame pacing |
//! | [`coordinator`] | StreamCoordinator | the catalog, the active source, settings |
//! | [`discovery`] | NWListener.Service | Bonjour via Avahi |
//! | [`control`] | Sill.app's menu | the D-Bus interface `sill-linux pair` and others call |
//! | [`mutter`] | ScreenCaptureKit, CGEvent | Mutter's ScreenCast and RemoteDesktop over D-Bus |
//! | [`capture`] | VideoToolbox, the encoder | PipeWire → GStreamer HEVC encoder → access units |
//! | [`screen`] | the capture pipeline's owner | start/stop a stream, keyframes, bitrate (GNOME or fake) |
//! | [`input`] | InputInjector | kind 8 → pointer, buttons, scrolling and keys through Mutter |
//! | [`keys`] | KeyStrokes, TypedText | HID usages → evdev codes, shortcuts' modifiers, typed text |
//! | [`ui`] | the pairing window | the code and QR code in the terminal, desktop notifications |

pub mod capture;
pub mod config;
pub mod control;
pub mod coordinator;
pub mod discovery;
pub mod door;
pub mod host;
pub mod input;
pub mod keys;
pub mod mutter;
pub mod origin;
pub mod pairing;
pub mod screen;
pub mod session;
pub mod store;
pub mod tls;
pub mod ui;
