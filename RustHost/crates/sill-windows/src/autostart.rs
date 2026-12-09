//! Launch at Login (Sill.app's login item): the host in this user's `Run` key,
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `Sill`.

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use anyhow::{Context as _, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE: PCWSTR = w!("Sill");

/// Whether the host starts at login.
pub fn enabled() -> bool {
    // SAFETY: a size query with no buffer.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, VALUE, RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

/// Starts the host at login, or no longer: `Sill.exe` (the app, with no terminal) when it is
/// beside this program, else this program, with `run`.
pub fn set_enabled(on: bool) -> Result<()> {
    if on {
        let this = std::env::current_exe().context("finding this program")?;
        let app = this.with_file_name("Sill.exe");
        let exe = if app.is_file() { app } else { this };
        let command = format!("\"{}\" run", exe.display());
        let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = u32::try_from(wide.len() * 2)?;
        // SAFETY: `wide` is a NUL-terminated UTF-16 string of `bytes` bytes, alive for the call.
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, VALUE, REG_SZ.0, Some(wide.as_ptr().cast()), bytes) }
            .ok()
            .context("writing the Run key")?;
    } else {
        // SAFETY: plain strings; deleting a value that is not there is fine.
        let e = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, VALUE) };
        if e.is_err() && e != ERROR_FILE_NOT_FOUND {
            e.ok().context("removing the Run key value")?;
        }
    }
    Ok(())
}
