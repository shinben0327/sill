//! The Sill host for Linux with GNOME on Wayland: the GNOME platform under [`sill_core`] and the
//! `sill-linux` program. Mutter's private D-Bus APIs give the screen, input and the clipboard
//! without a portal prompt; the Sill GNOME Shell extension gives the windows, the pointer and the
//! top-bar menu.
//!
//! | Module | Mac host counterpart | What |
//! |---|---|---|
//! | [`console`] | SessionLock | the lock's witnesses (logind, GNOME's screen shield), the reading's changes |
//! | [`discovery`] | NWListener.Service | Bonjour via Avahi |
//! | [`control`] | Sill.app's menu | the D-Bus interface `sill-linux pair` and the status menu call |
//! | [`service`] | Sill.app, LoginItem | the systemd user unit (Launch at Login) and the app grid's entry |
//! | [`mutter`] | ScreenCaptureKit, CGEvent | Mutter's ScreenCast and RemoteDesktop over D-Bus |
//! | [`shell`] | WindowSizer, AppWindows (Accessibility) | windows through the Sill GNOME Shell extension |
//! | [`apps`] | InstalledApps, the catalog's icons | installed apps and 64 px icons from desktop entries |
//! | [`gnome_desktop`] | WindowCatalog, Accessibility | the windows and apps through the extension, or apps alone without it |
//! | [`gnome_screen`] | ScreenCaptureKit | the screen through Mutter and [`sill_media`] |
//! | [`gnome_clipboard`] | HostClipboard | the clipboard through Mutter's remote-desktop session |
//! | [`notify`] | the pairing window | desktop notifications when a device asks to pair or pairs |

pub mod apps;
pub mod console;
pub mod control;
pub mod discovery;
pub mod gnome_clipboard;
pub mod gnome_desktop;
pub mod gnome_screen;
pub mod mutter;
pub mod notify;
pub mod service;
pub mod shell;
