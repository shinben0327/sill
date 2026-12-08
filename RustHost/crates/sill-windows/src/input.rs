//! Input through `SendInput` (`CGEvent` on the Mac, Mutter's RemoteDesktop on GNOME): core's
//! actions ([`sill_core::input::Action`]) as mouse and keyboard events of this session.
//!
//! Positions arrive in the stream's pixels and are placed on the part of the virtual desktop the
//! stream shows ([`crate::keys::absolute`]); keys go as scan codes, so the layout decides the
//! character as with a real keyboard, and typed text without a key goes as the characters
//! themselves (`KEYEVENTF_UNICODE`, [`TextEntry::Keysyms`]).
//!
//! Windows refuses input into a window of a process with more rights than this one (UIPI) and
//! into the secure desktop (UAC prompts, the lock screen): those events are dropped by Windows.

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use anyhow::{bail, Result};
use sill_core::input::{axis, Action, InputSink};
use sill_core::keys::{char_of_keysym, KeyAction, TextEntry};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::keys::{self, PixelRect, Wheel};

/// The virtual screen: every monitor's union, in physical pixels.
pub fn virtual_screen() -> PixelRect {
    // SAFETY: GetSystemMetrics reads a value and has no preconditions.
    unsafe {
        PixelRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// Input for one stream: where it is on the desktop, and its picture's size.
#[derive(Debug)]
pub struct WindowsInput {
    shown: Mutex<(PixelRect, (u32, u32))>,
    wheel: Mutex<Wheel>,
}

impl WindowsInput {
    /// Input for a stream of `stream` pixels showing `shown` (physical pixels of the desktop).
    pub fn new(shown: PixelRect, stream: (u32, u32)) -> WindowsInput {
        WindowsInput { shown: Mutex::new((shown, stream)), wheel: Mutex::new(Wheel::default()) }
    }

    /// The stream now shows `shown` (a window moved or was resized) in `stream` pixels.
    pub fn place(&self, shown: PixelRect, stream: (u32, u32)) {
        *self.shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = (shown, stream);
    }

    fn inputs(&self, actions: &[Action]) -> Vec<INPUT> {
        let (shown, stream) = *self.shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut wheel = self.wheel.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        for action in actions {
            match *action {
                Action::Motion { x, y } => {
                    let (ax, ay) = keys::absolute(x, y, stream, shown, virtual_screen());
                    out.push(mouse(ax, ay, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK));
                }
                Action::Nudge { dx, dy } => {
                    #[allow(clippy::cast_possible_truncation)] // a nudge is a pixel or two
                    out.push(mouse(dx.round() as i32, dy.round() as i32, 0, MOUSEEVENTF_MOVE));
                }
                Action::Button { code, down } => {
                    if let Some((flags, data)) = keys::button(code, down) {
                        out.push(mouse(0, 0, data, MOUSE_EVENT_FLAGS(flags)));
                    }
                }
                Action::Axis { dx, dy, flags } => {
                    let (wx, wy) = wheel.take(dx, dy);
                    if wy != 0 {
                        out.push(mouse(0, 0, u32::from_ne_bytes(wy.to_ne_bytes()), MOUSEEVENTF_WHEEL));
                    }
                    if wx != 0 {
                        out.push(mouse(0, 0, u32::from_ne_bytes(wx.to_ne_bytes()), MOUSEEVENTF_HWHEEL));
                    }
                    if flags & axis::FINISH != 0 {
                        wheel.reset();
                    }
                }
                Action::Key(KeyAction::Key { code, down }) => {
                    if let Some(scan) = keys::scan_code(code) {
                        let mut flags = KEYEVENTF_SCANCODE;
                        if scan.extended {
                            flags |= KEYEVENTF_EXTENDEDKEY;
                        }
                        if !down {
                            flags |= KEYEVENTF_KEYUP;
                        }
                        out.push(key(scan.code, flags));
                    }
                }
                Action::Key(KeyAction::Keysym { sym, down }) => {
                    let Some(c) = char_of_keysym(sym) else { continue };
                    let mut units = [0u16; 2];
                    for unit in c.encode_utf16(&mut units) {
                        let flags = if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP };
                        out.push(key(*unit, flags));
                    }
                }
            }
        }
        out
    }
}

/// Presses `keys` (evdev codes) in order and lets them go in reverse: a shortcut.
pub fn chord(keys: &[u32]) -> Result<()> {
    let scans: Vec<keys::Scan> = keys.iter().filter_map(|k| keys::scan_code(*k)).collect();
    let flags = |scan: &keys::Scan, up: bool| {
        let mut f = KEYEVENTF_SCANCODE;
        if scan.extended {
            f |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            f |= KEYEVENTF_KEYUP;
        }
        f
    };
    let inputs: Vec<INPUT> = scans
        .iter()
        .map(|s| key(s.code, flags(s, false)))
        .chain(scans.iter().rev().map(|s| key(s.code, flags(s, true))))
        .collect();
    let size = i32::try_from(std::mem::size_of::<INPUT>())?;
    // SAFETY: `inputs` is a live slice of initialised INPUTs and `size` is their size.
    let sent = unsafe { SendInput(&inputs, size) };
    if sent as usize != inputs.len() {
        bail!("Windows took {sent} of {} key events (the secure desktop, or a window with more rights)", inputs.len());
    }
    Ok(())
}

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn key(scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

impl InputSink for WindowsInput {
    fn apply(&self, actions: Vec<Action>) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        let inputs = self.inputs(&actions);
        Box::pin(async move {
            if inputs.is_empty() {
                return Ok(());
            }
            let size = i32::try_from(std::mem::size_of::<INPUT>())?;
            // SAFETY: `inputs` is a live slice of initialised INPUTs and `size` is their size.
            let sent = unsafe { SendInput(&inputs, size) };
            if sent as usize != inputs.len() {
                bail!(
                    "Windows took {sent} of {} input events (a window with more rights, or the secure desktop)",
                    inputs.len()
                );
            }
            Ok(())
        })
    }

    fn text_entry(&self) -> TextEntry {
        TextEntry::Keysyms
    }
}
