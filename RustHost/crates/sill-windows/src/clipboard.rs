//! The clipboard (`ClipboardSync`'s pasteboard side on the Mac, Mutter's selection on GNOME):
//! core's [`Board`] over Windows' clipboard.
//!
//! An open board is a thread with a message-only window that listens for clipboard changes
//! (`AddClipboardFormatListener`) and sets text when core asks. Only text (`CF_UNICODETEXT`)
//! goes either way. A change this host made is not sent back, and neither is one a password
//! manager marks as not for clipboard tools (the `ExcludeClipboardContentFromMonitorProcessing`
//! format, which Windows' own clipboard history honours too).

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use std::cell::RefCell;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use anyhow::{anyhow, Context as _};
use sill_core::clipboard::{Board, OpenBoard};
use sill_core::desktop::Work;
use tokio::sync::{mpsc, oneshot};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener,
    SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY,
    WNDCLASSW,
};

use crate::win::{self, wide};

/// Core asked for text to be set: the board's thread takes it from its inbox.
const WM_SET_TEXT: u32 = WM_APP + 1;
/// The board's window class.
const CLASS: &str = "SillClipboard";

/// This session's clipboard.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsBoard;

impl Board for WindowsBoard {
    fn available(&self) -> bool {
        true
    }

    fn open(&self, copies: mpsc::Sender<String>) -> Work<Box<dyn OpenBoard>> {
        Box::pin(async move {
            let (opened_tx, opened) = oneshot::channel();
            let (inbox_tx, inbox) = std_mpsc::channel();
            std::thread::Builder::new()
                .name("sill-clipboard".into())
                .spawn(move || run(copies, inbox, opened_tx))
                .context("starting the clipboard's thread")?;
            let window = opened.await.map_err(|_| anyhow!("the clipboard's thread stopped"))??;
            Ok(Box::new(Open { window, inbox: inbox_tx }) as Box<dyn OpenBoard>)
        })
    }
}

/// An open board: its thread's window, by key (a handle is not `Send`), and its inbox.
struct Open {
    window: u64,
    inbox: std_mpsc::Sender<String>,
}

impl OpenBoard for Open {
    fn set(&self, text: String) {
        if self.inbox.send(text).is_ok() {
            // SAFETY: posting to a window of this process; a closed one makes the call fail.
            let _ = unsafe { PostMessageW(Some(win::window(self.window)), WM_SET_TEXT, WPARAM(0), LPARAM(0)) };
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: as in `set`; WM_CLOSE ends the thread's loop.
        let _ = unsafe { PostMessageW(Some(win::window(self.window)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// The board's thread's state, for its window procedure.
struct State {
    copies: mpsc::Sender<String>,
    inbox: std_mpsc::Receiver<String>,
    /// The clipboard's sequence number after this host's last change.
    ours: u32,
    /// The "not for clipboard tools" format.
    excluded: u32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn run(copies: mpsc::Sender<String>, inbox: std_mpsc::Receiver<String>, opened: oneshot::Sender<anyhow::Result<u64>>) {
    let class = wide(CLASS);
    let excluded_name = wide("ExcludeClipboardContentFromMonitorProcessing");
    // SAFETY: the class and window strings outlive the calls; the window is message-only and
    // belongs to this thread, whose loop below runs until WM_DESTROY posts the quit.
    unsafe {
        let module = match GetModuleHandleW(PCWSTR::null()) {
            Ok(m) => m,
            Err(e) => {
                let _ = opened.send(Err(e.into()));
                return;
            }
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: module.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        // A second board finds the class already there: that is fine.
        RegisterClassW(&raw const wc);
        let window = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(module.into()),
            None,
        ) {
            Ok(w) => w,
            Err(e) => {
                let _ = opened.send(Err(anyhow!("the clipboard's window: {e}")));
                return;
            }
        };
        let excluded = RegisterClipboardFormatW(PCWSTR(excluded_name.as_ptr()));
        STATE.with(|s| *s.borrow_mut() = Some(State { copies, inbox, ours: 0, excluded }));
        if let Err(e) = AddClipboardFormatListener(window) {
            let _ = DestroyWindow(window);
            let _ = opened.send(Err(anyhow!("listening to the clipboard: {e}")));
            return;
        }
        if opened.send(Ok(win::key(window))).is_err() {
            let _ = DestroyWindow(window);
        }
        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&raw const msg);
        }
        STATE.with(|s| s.borrow_mut().take());
    }
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            STATE.with(|s| {
                if let Some(state) = s.borrow_mut().as_mut() {
                    // SAFETY: no preconditions.
                    if unsafe { GetClipboardSequenceNumber() } != state.ours {
                        if let Some(text) = read(window, state.excluded) {
                            let _ = state.copies.try_send(text);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_SET_TEXT => {
            STATE.with(|s| {
                if let Some(state) = s.borrow_mut().as_mut() {
                    // Only the newest text matters.
                    if let Some(text) = state.inbox.try_iter().last() {
                        if write(window, &text) {
                            // SAFETY: no preconditions.
                            state.ours = unsafe { GetClipboardSequenceNumber() };
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: this thread's own window.
            let _ = unsafe { DestroyWindow(window) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: this thread's own window, listening since `run` added it.
            unsafe {
                let _ = RemoveClipboardFormatListener(window);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: the arguments Windows passed in, passed on.
        _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
}

/// Opens the clipboard, trying for a moment if another program has it open.
fn open(window: HWND) -> bool {
    for _ in 0..10 {
        // SAFETY: this thread's window; closed by the caller.
        if unsafe { OpenClipboard(Some(window)) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// The clipboard's text, unless it has none or is marked not for clipboard tools.
fn read(window: HWND, excluded: u32) -> Option<String> {
    if !open(window) {
        return None;
    }
    // SAFETY: the clipboard is open (closed below); the data handle is the clipboard's, locked
    // only while its `GlobalSize` bytes are read.
    unsafe {
        let text = (|| {
            if excluded != 0 && IsClipboardFormatAvailable(excluded).is_ok() {
                return None;
            }
            let format = u32::from(CF_UNICODETEXT.0);
            IsClipboardFormatAvailable(format).ok()?;
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let units = GlobalLock(memory).cast::<u16>().cast_const();
            if units.is_null() {
                return None;
            }
            let text = win::until_nul(std::slice::from_raw_parts(units, GlobalSize(memory) / 2));
            let _ = GlobalUnlock(memory);
            Some(text)
        })();
        let _ = CloseClipboard();
        text
    }
}

/// Makes `text` the clipboard's.
fn write(window: HWND, text: &str) -> bool {
    if !open(window) {
        return false;
    }
    let units = wide(text);
    // SAFETY: the clipboard is open (closed below); the memory is allocated for exactly `units`,
    // filled while locked, and either handed to the clipboard (which then owns it) or freed.
    unsafe {
        let done = (|| {
            EmptyClipboard().ok()?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).ok()?;
            let at = GlobalLock(memory).cast::<u16>();
            if at.is_null() {
                let _ = GlobalFree(Some(memory));
                return None;
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), at, units.len());
            let _ = GlobalUnlock(memory);
            if SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(memory.0))).is_err() {
                let _ = GlobalFree(Some(memory));
                return None;
            }
            Some(())
        })();
        let _ = CloseClipboard();
        done.is_some()
    }
}
