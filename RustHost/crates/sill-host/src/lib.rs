//! The Sill Linux host: everything with I/O, around the pure [`sill_protocol`] crate.
//!
//! | Module | Mac host counterpart | What |
//! |---|---|---|
//! | [`apps`] | InstalledApps, the catalog's icons | installed apps and 64 px icons from desktop entries |
//! | [`store`] | KeychainIdentityStore, RemoteAccess's list | identity, recognition key, paired devices on disk |
//! | [`clipboard`] | HostClipboard, ClipboardPolicy | the clipboard shared with devices (kind 32) |
//! | [`config`] | HostConfig | `config.toml` |
//! | [`tls`] | RemoteTLS | pinned mutual TLS 1.3 |
//! | [`pairing`] | PairingWindow, AskLimits | the pairing window's rules (pure) |
//! | [`origin`] | OriginPolicy | where a connection comes from, which door admits it |
//! | [`lock`] | LockPolicy, LockGate | a locked screen shows nothing of itself: readings, what each allows (pure) |
//! | [`console`] | SessionLock | the lock's witnesses (logind, GNOME's screen shield), the reading's changes |
//! | [`host`] | RemoteAccess, TrustBox, DoorPolicy | shared state: identity, trust, settings, pairing |
//! | [`reach`] | AddressList, Reachability, RouterAddress | the addresses a device away from home dials (kind 18) |
//! | [`remote`] | RemoteServer, RemoteAccess | the remote door's life, kind 18 kept current, cut-offs |
//! | [`door`] | Door | listeners, admission, pairing connections |
//! | [`session`] | StreamServer's clients | one device's reader, writer, ticks and frame pacing |
//! | [`coordinator`] | StreamCoordinator | the catalog, the active source, settings |
//! | [`discovery`] | NWListener.Service | Bonjour via Avahi |
//! | [`displays`] | DesktopDisplays | the Desktop's stops: each monitor, then the Virtual Desktop (pure) |
//! | [`control`] | Sill.app's menu | the D-Bus interface `sill-linux pair` and the status menu call |
//! | [`service`] | Sill.app, LoginItem | the systemd user unit (Launch at Login) and the app grid's entry |
//! | [`mutter`] | ScreenCaptureKit, CGEvent | Mutter's ScreenCast and RemoteDesktop over D-Bus |
//! | [`capture`] | VideoToolbox, the encoder | PipeWire → GStreamer HEVC encoder → access units |
//! | [`quality`] | streamRate, streamBitrate, CaptureScale | a stream's rate, bitrate, sharpness and speed from the settings |
//! | [`sound`] | AudioPipeline, AudioPacketizer, AudioEncoder | the desktop's sound → AAC-ELD → kind 43 (feature `sound`) |
//! | [`screen`] | the capture pipeline's owner | start/stop a stream, keyframes, bitrate (GNOME or fake) |
//! | [`input`] | InputInjector | kind 8 → pointer, buttons, scrolling and keys through Mutter |
//! | [`pointer`](mod@pointer) | PointerControl, PointerWatch, CursorShapeWatcher | who moves the pointer, where it is in the stream (kinds 26, 14) |
//! | [`gesture`] | GestureChords | trackpad gestures (kind 28): the rate, the log's names |
//! | [`keys`] | KeyStrokes, TypedText | HID usages → evdev codes, shortcuts' modifiers, typed text |
//! | [`desktop`] | WindowCatalog | the window list devices see, actions on windows, launching |
//! | [`fit`] | WindowSizer, WindowRestore | a streamed window sized to the device's panel, then put back |
//! | [`shell`] | WindowSizer, AppWindows (Accessibility) | windows through the Sill GNOME Shell extension |
//! | [`thumbnails`] | WindowCatalog's thumbnails | when each window's thumbnail is due, its size, JPEG |
//! | [`ui`] | the pairing window | the code and QR code in the terminal (and as SVG for the status menu), desktop notifications |

pub mod apps;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod console;
pub mod control;
pub mod coordinator;
pub mod desktop;
pub mod discovery;
pub mod displays;
pub mod door;
pub mod fit;
pub mod gesture;
pub mod host;
pub mod input;
pub mod keys;
pub mod lock;
pub mod mutter;
pub mod origin;
pub mod pairing;
pub mod pointer;
pub mod quality;
pub mod reach;
pub mod remote;
pub mod screen;
pub mod service;
pub mod session;
pub mod shell;
pub mod sound;
pub mod store;
pub mod thumbnails;
pub mod tls;
pub mod ui;
