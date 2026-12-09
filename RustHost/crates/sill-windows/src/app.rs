//! What `Sill.exe`, the host as an app (Sill.app's counterpart), needs that the terminal's
//! `sill-windows` does not: one host at a time, a message where a terminal would print, and a
//! log file where a terminal would show the log.

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use anyhow::{Context as _, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};

use crate::win;

/// What a second host says, in a terminal or a message.
pub const ALREADY_RUNNING: &str =
    "Sill is already running. Its icon is in the notification area, by the clock (under ^ when hidden).";

/// This session's one host: held while the host runs, so a second one (Sill from the Start menu
/// while the one started at login runs, or `sill-windows run` beside either) stops at once
/// instead of serving beside it.
pub struct OneHost(HANDLE);

impl OneHost {
    /// Claims the host for this session, or `None` when another host has it.
    pub fn claim() -> Result<Option<OneHost>> {
        // SAFETY: a plain name; the handle is closed in Drop. `Local\` is this session's.
        let handle = unsafe { CreateMutexW(None, false, w!(r"Local\Sill.Host")) }.context("making the host's mutex")?;
        // SAFETY: reads this thread's last error, set by the call above.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: the handle just opened, closed once.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(OneHost(handle)))
    }
}

impl Drop for OneHost {
    fn drop(&mut self) {
        // SAFETY: the handle `claim` opened, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Shows `text` in a message box titled Sill, as an error or for information; returns once it
/// is dismissed.
pub fn say(text: &str, error: bool) {
    let text = win::wide(text);
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    // SAFETY: NUL-terminated strings alive for the call; no owner window.
    unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Sill"), MB_OK | icon) };
}

/// The app's log file, `%LOCALAPPDATA%\Sill\Sill.log`, started afresh each run; the last run's
/// is kept beside it as `Sill.previous.log`.
pub fn log_file() -> Result<std::fs::File> {
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    let dir = std::path::PathBuf::from(local).join("Sill");
    std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    let log = dir.join("Sill.log");
    let _ = std::fs::rename(&log, dir.join("Sill.previous.log"));
    std::fs::File::create(&log).with_context(|| format!("making {}", log.display()))
}
