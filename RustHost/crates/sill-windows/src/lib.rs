//! The Sill host for Windows 10 and 11: the Windows platform under [`sill_core`] and the
//! `sill-windows` program. Plan and phases: docs/windows-host-plan.md.
//!
//! | Module | Mac host counterpart | What |
//! |---|---|---|
//! | [`keys`] | InputInjector's key and button tables | evdev codes → scan codes, buttons, wheel units, coordinates (pure) |
//! | [`listing`] | WindowCatalog's filters | which windows are listed, their apps' IDs, placing a frame (pure) |
//! | [`look`] | StatusGlyph | the tray's glyph per state, its colour, the tooltip (pure) |
//! | [`monitors`] | SillDisplays | the monitors as core's displays; which a stop names (pure) |
//! | [`lock`] | SessionLock | this session's lock and console state from Remote Desktop Services |
//! | `input` | InputInjector | `SendInput` |
//! | `dpapi` | KeychainIdentityStore | the store's secrets sealed with DPAPI |
//! | `discovery` | NWListener.Service | Bonjour through `DnsServiceRegister` |
//! | `app` | Sill.app | `Sill.exe`: one host at a time, its messages and log file |
//! | `autostart` | LoginItem | Launch at Login: the `Run` key |
//! | `desktop` | WindowCatalog, WindowSizer | the windows: listed, acted on, thumbnails |
//! | `apps` | InstalledApps | the Start menu's apps and icons; opening one |
//! | `clipboard` | ClipboardSync | the clipboard's text, both ways |
//! | `screen` | ScreenCaptureKit's capture | a monitor or a window through Direct3D 11 and `sill-media` |
//! | `tray` | StatusItemController, PairDeviceWindowController | the notification-area icon, its menu, the pairing window |
//!
//! The modules in code font are Windows' alone; the others build and are tested anywhere.

#![warn(clippy::undocumented_unsafe_blocks)]

pub mod keys;
pub mod listing;
pub mod lock;
pub mod look;
pub mod monitors;

#[cfg(windows)]
pub mod app;
#[cfg(windows)]
pub mod apps;
#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod desktop;
#[cfg(windows)]
pub mod discovery;
#[cfg(windows)]
pub mod dpapi;
#[cfg(windows)]
pub mod input;
#[cfg(all(windows, feature = "capture"))]
pub mod screen;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
mod win;

/// The state directory: `%APPDATA%\Sill`.
pub fn default_dir() -> anyhow::Result<std::path::PathBuf> {
    use anyhow::Context as _;
    let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    Ok(std::path::PathBuf::from(appdata).join("Sill"))
}
