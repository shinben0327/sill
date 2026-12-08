//! The Sill host without an operating system: everything the Mac host does that is not the Mac,
//! around the pure [`sill_protocol`] crate. Each platform's crate (`sill-linux` for GNOME, later
//! `sill-windows`) gives it a screen, a desktop, input, a clipboard, sound and a menu through the
//! traits here ([`screen::Screen`], [`desktop::Desktop`], [`input::InputSink`],
//! [`clipboard::Board`], [`sound::SoundSource`]), and runs it.
//!
//! | Module | Mac host counterpart | What |
//! |---|---|---|
//! | [`advertise`] | NWListener.Service | the Bonjour TXT record |
//! | [`apps`] | InstalledApps | the installed apps and their icons, as a platform lists them |
//! | [`store`] | KeychainIdentityStore, RemoteAccess's list | identity, recognition key, paired devices on disk |
//! | [`clipboard`] | HostClipboard, ClipboardPolicy | the clipboard shared with devices (kind 32): the policy and the subscribers |
//! | [`config`] | HostConfig | `config.toml` |
//! | [`tls`] | RemoteTLS | pinned mutual TLS 1.3 |
//! | [`pairing`] | PairingWindow, AskLimits | the pairing window's rules (pure) |
//! | [`origin`] | OriginPolicy | where a connection comes from, which door admits it |
//! | [`lock`] | LockPolicy, LockGate | a locked screen shows nothing of itself: readings, what each allows (pure) |
//! | [`host`] | RemoteAccess, TrustBox, DoorPolicy | shared state: identity, trust, settings, pairing |
//! | [`reach`] | AddressList, Reachability, RouterAddress | the addresses a device away from home dials (kind 18) |
//! | [`remote`] | RemoteServer, RemoteAccess | the remote door's life, kind 18 kept current, cut-offs |
//! | [`door`] | Door | listeners, admission, pairing connections |
//! | [`session`] | StreamServer's clients | one device's reader, writer, ticks and frame pacing |
//! | [`coordinator`] | StreamCoordinator | the catalog, the active source, settings |
//! | [`displays`] | DesktopDisplays | the monitors, and the Desktop's stops: each monitor, then the Virtual Desktop (pure) |
//! | [`quality`] | streamRate, streamBitrate, CaptureScale | a stream's rate, bitrate, sharpness and speed from the settings |
//! | [`sound`] | AudioPacketizer, AudioPipeline | kind 43: blocks, the format's cookie, the messages; a platform's source |
//! | [`screen`] | the capture pipeline's owner | start/stop a stream, keyframes, bitrate (each platform's, or a fake) |
//! | [`input`] | InputInjector | kind 8 → pointer, buttons, scrolling and keys (evdev codes; each platform injects them) |
//! | [`pointer`](mod@pointer) | PointerControl, PointerWatch, CursorShapeWatcher | who moves the pointer, where it is in the stream (kinds 26, 14) |
//! | [`gesture`] | GestureChords | trackpad gestures (kind 28): the rate, the log's names |
//! | [`keys`] | KeyStrokes, TypedText | HID usages → evdev codes, shortcuts' modifiers, typed text |
//! | [`desktop`] | WindowCatalog | the window list devices see, the desktop a platform gives (windows, apps, actions) |
//! | [`fit`] | WindowSizer, WindowRestore | a streamed window sized to the device's panel, then put back |
//! | [`thumbnails`] | WindowCatalog's thumbnails | when each window's thumbnail is due, its size, JPEG |
//! | [`ui`] | the pairing window | the pairing QR code as terminal text and SVG |
//! | [`os`] | — | where the standard library differs between systems (the one `cfg` in core) |
//! | [`menu`] | Sill.app's menu | what a platform's menu shows ([`menu::Status`]) and its items' actions |
//! | [`video`] | ScreenCaptureKit's output | what a running capture reports; where a window's frame is in its picture |

pub mod advertise;
pub mod apps;
pub mod clipboard;
pub mod config;
pub mod coordinator;
pub mod desktop;
pub mod displays;
pub mod door;
pub mod fit;
pub mod gesture;
pub mod host;
pub mod input;
pub mod keys;
pub mod lock;
pub mod menu;
pub mod origin;
pub mod os;
pub mod pairing;
pub mod pointer;
pub mod quality;
pub mod reach;
pub mod remote;
pub mod screen;
pub mod session;
pub mod sound;
pub mod store;
pub mod thumbnails;
pub mod tls;
pub mod ui;
pub mod video;
