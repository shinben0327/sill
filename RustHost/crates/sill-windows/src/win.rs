//! Small helpers around Windows' C API shared by the modules: wide strings, COM on a thread,
//! window handles as core's keys.

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use windows::core::PWSTR;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};

use crate::keys::PixelRect;

/// `s` as a NUL-terminated UTF-16 string.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A string Windows allocated with `CoTaskMemAlloc`, as a `String`; frees it.
pub fn take(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: `text` is a NUL-terminated string Windows returned and still owns until freed here;
    // it is read once and freed once.
    unsafe {
        let s = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast_const().cast()));
        s
    }
}

/// UTF-16 up to the first NUL (or all of it) as a `String`.
pub fn until_nul(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// A window's handle as core's key for it.
pub fn key(window: HWND) -> u64 {
    window.0.expose_provenance() as u64
}

/// Core's key for a window as its handle.
pub fn window(key: u64) -> HWND {
    #[allow(clippy::cast_possible_truncation)] // handles are pointer-sized: the key was one
    HWND(std::ptr::with_exposed_provenance_mut(key as usize))
}

/// A `RECT`'s edges as a rectangle.
pub fn rect(r: RECT) -> PixelRect {
    PixelRect { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top }
}

/// COM for this thread while it lives, in a single-threaded apartment (what the shell's objects
/// want).
pub struct Com {
    initialized: bool,
}

impl Com {
    /// Joins COM on this thread.
    pub fn join() -> Com {
        // SAFETY: no reserved pointer; paired with CoUninitialize in Drop when it succeeded (S_OK or
        // S_FALSE both count and both need the pairing).
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Com { initialized: hr.is_ok() }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: pairs the successful CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}
