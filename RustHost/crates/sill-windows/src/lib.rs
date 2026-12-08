//! The Sill host for Windows 10 and 11: the Windows platform under [`sill_core`] and the
//! `sill-windows` program. Plan and phases: docs/windows-host-plan.md.
//!
//! | Module | Mac host counterpart | What |
//! |---|---|---|
//! | [`keys`] | InputInjector's key and button tables | evdev codes → scan codes, buttons, wheel units, coordinates (pure) |
//! | [`lock`] | SessionLock | this session's lock and console state from Remote Desktop Services |
//! | `input` | InputInjector | `SendInput` |
//! | `dpapi` | KeychainIdentityStore | the store's secrets sealed with DPAPI |
//! | `discovery` | NWListener.Service | Bonjour through `DnsServiceRegister` |
//! | `autostart` | LoginItem | Launch at Login: the `Run` key |
//!
//! The modules in code font are Windows' alone; the others build and are tested anywhere.

#![warn(clippy::undocumented_unsafe_blocks)]

pub mod keys;
pub mod lock;

#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod discovery;
#[cfg(windows)]
pub mod dpapi;
#[cfg(windows)]
pub mod input;

/// The state directory: `%APPDATA%\Sill`.
pub fn default_dir() -> anyhow::Result<std::path::PathBuf> {
    use anyhow::Context as _;
    let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    Ok(std::path::PathBuf::from(appdata).join("Sill"))
}
