//! The desktop's windows and apps (`WindowCatalog` and `WindowSizer` on the Mac, the Sill GNOME
//! Shell extension on GNOME): core's [`Desktop`] over the Windows API.
//!
//! The list is the top-level windows in Z order (`EnumWindows`), looked at every half second and
//! sent when it changes; which are listed and how: [`crate::listing`]. Actions go through
//! `ShowWindow`, `SetWindowPos` and `WM_CLOSE`. Windows has no full screen of its own (each app
//! draws its own), so full screen is maximized here. Thumbnails are `PrintWindow`'s picture.
//! Trackpad gestures press Windows' own shortcuts ([`crate::keys::gesture_chord`]).

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context as _, Result};
use sill_core::apps::Apps;
use sill_core::desktop::{Desktop, DesktopWindow, WindowAction, Work};
use sill_protocol::messages::AppInfo;
use tokio::sync::mpsc;
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, MonitorFromWindow,
    ReleaseDC, SelectObject, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToBSTR};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, GW_OWNER,
    PW_RENDERFULLCONTENT, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WINDOWPLACEMENT,
    WM_CLOSE,
};

use crate::keys::PixelRect;
use crate::listing::{placement, AppIndex, VirtualDesktop, WindowFacts, DWM_CLOAKED_SHELL};
use crate::win::{self, rect, Com};

/// Makes this process per-monitor DPI aware, so every position Windows gives and takes is in
/// physical pixels (the capture's, `SendInput`'s); call it first, before any window exists.
pub fn be_dpi_aware() {
    // SAFETY: no pointers; failing (already set, as by a manifest) leaves the setting as it is.
    if let Err(e) = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        tracing::debug!("DPI awareness not set: {e}");
    }
}

/// How often the window list is looked at.
const LOOK: Duration = Duration::from_millis(500);

/// This session's windows and apps.
#[derive(Debug, Default, Clone)]
pub struct WindowsDesktop {
    apps: Arc<RwLock<AppIndex>>,
}

impl WindowsDesktop {
    /// The desktop, its apps not looked at yet (the first [`Desktop::watch`] does).
    pub fn new() -> WindowsDesktop {
        WindowsDesktop::default()
    }
}

impl Desktop for WindowsDesktop {
    fn watch(&self, updates: mpsc::Sender<Vec<DesktopWindow>>) -> Work<()> {
        let apps = Arc::clone(&self.apps);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _com = Com::join();
                match crate::apps::scan(false) {
                    Ok(scan) => *apps.write().unwrap_or_else(PoisonError::into_inner) = AppIndex::new(&scan.entries),
                    Err(e) => tracing::warn!("apps not listed: {e:#}"),
                }
                let mut sent: Option<Vec<DesktopWindow>> = None;
                while !updates.is_closed() {
                    let index = apps.read().unwrap_or_else(PoisonError::into_inner).clone();
                    let list = windows(&index);
                    if sent.as_ref() != Some(&list) {
                        if updates.blocking_send(list.clone()).is_err() {
                            break;
                        }
                        sent = Some(list);
                    }
                    std::thread::sleep(LOOK);
                }
            })
            .await
            .context("the window list's thread")
        })
    }

    fn act(&self, key: u64, action: WindowAction) -> Work<bool> {
        Box::pin(async move { tokio::task::spawn_blocking(move || act(win::window(key), action)).await? })
    }

    fn launch(&self, app_id: &str) -> Work<bool> {
        let id = app_id.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _com = Com::join();
                crate::apps::open(&id)
            })
            .await?
        })
    }

    fn apps(&self) -> Work<Apps> {
        let index = Arc::clone(&self.apps);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _com = Com::join();
                let crate::apps::Scan { entries, icons } = crate::apps::scan(true)?;
                *index.write().unwrap_or_else(PoisonError::into_inner) = AppIndex::new(&entries);
                let mut list: Vec<AppInfo> = entries
                    .iter()
                    .filter(|e| e.worth_listing())
                    .map(|e| AppInfo { name: e.name.clone(), bundle_id: e.id.clone() })
                    .collect();
                list.sort_by_cached_key(|a| (a.name.to_lowercase(), a.bundle_id.clone()));
                list.dedup_by(|a, b| a.bundle_id == b.bundle_id);
                Ok(Apps { list, icons })
            })
            .await?
        })
    }

    fn takes_gestures(&self) -> bool {
        true
    }

    fn gesture(&self, gesture: &str) -> Work<String> {
        let chord = crate::keys::gesture_chord(gesture);
        Box::pin(async move {
            let Some((keys, opens)) = chord else { return Ok("nothing: not a gesture Windows has".to_owned()) };
            tokio::task::spawn_blocking(move || crate::input::chord(keys)).await??;
            Ok(opens.to_owned())
        })
    }

    fn thumbnail(&self, key: u64, width: u32, height: u32) -> Work<Option<Vec<u8>>> {
        Box::pin(
            async move { Ok(tokio::task::spawn_blocking(move || thumbnail(win::window(key), (width, height))).await?) },
        )
    }
}

/// The DPI of the monitor that holds most of a window: what its logical pixels are measured by.
/// Not `GetDpiForWindow`, which answers 96 for a program that is not DPI aware (an old WinForms
/// app), whose window Windows still scales to the monitor's DPI; positions here are physical.
fn monitor_dpi(h: HWND) -> u32 {
    let (mut dpi, mut unused) = (96u32, 96u32);
    // SAFETY: a window handle (a stale one gives the nearest monitor) and locals that outlive the
    // call.
    unsafe {
        let _ = GetDpiForMonitor(
            MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST),
            MDT_EFFECTIVE_DPI,
            &raw mut dpi,
            &raw mut unused,
        );
    }
    dpi
}

/// The listed windows now, front to back, their apps looked up (for `sill-windows windows` and
/// `check-video`; the host's list comes through [`Desktop::watch`]).
pub fn list() -> Vec<DesktopWindow> {
    let _com = Com::join();
    let index = crate::apps::scan(false).map(|scan| AppIndex::new(&scan.entries)).unwrap_or_default();
    windows(&index)
}

/// A window's frame as seen (physical pixels) and its monitor's DPI; `None` once it is gone.
pub fn frame_of(key: u64) -> Option<(PixelRect, u32)> {
    let h = win::window(key);
    // SAFETY: a window handle (checked first) and locals of the right size.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        let size = u32::try_from(std::mem::size_of::<RECT>()).ok()?;
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size).is_err() {
            GetWindowRect(h, &raw mut r).ok()?;
        }
        Some((rect(r), monitor_dpi(h)))
    }
}

/// The listed windows, front to back.
fn windows(apps: &AppIndex) -> Vec<DesktopWindow> {
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into the Vec whose address is passed, which outlives the
    // synchronous EnumWindows call.
    let _ = unsafe { EnumWindows(Some(push), LPARAM(std::ptr::from_mut(&mut handles) as isize)) };
    // SAFETY: no preconditions.
    let ours = unsafe { GetCurrentProcessId() };
    // SAFETY: COM is joined on this thread (the callers'); the manager is released when dropped.
    let desktops: Option<IVirtualDesktopManager> =
        unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok();
    handles
        .into_iter()
        .filter_map(|h| {
            let mut facts = facts(h, ours);
            if facts.cloaked == DWM_CLOAKED_SHELL {
                facts.desktop = desktops.as_ref().map_or(VirtualDesktop::Other, |m| virtual_desktop(m, h));
            }
            facts.listed().then(|| {
                facts.app_user_model_id = app_user_model_id(h).or_else(|| process_app_user_model_id(h));
                facts.desktop_window(apps)
            })
        })
        .collect()
}

unsafe extern "system" fn push(window: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `list` is the address of the Vec `windows` passed, alive for the enumeration.
    let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
    list.push(window);
    BOOL(1)
}

/// What Windows says about a window, all but its AppUserModelID (asked only of listed ones).
fn facts(h: HWND, our_process: u32) -> WindowFacts {
    let mut f = WindowFacts { handle: win::key(h), ..WindowFacts::default() };
    // SAFETY: every call takes a window handle (a stale one makes them fail, not misbehave) and
    // out-pointers to locals of the right size that outlive the call.
    unsafe {
        f.visible = IsWindowVisible(h).as_bool();
        if !f.visible {
            return f;
        }
        f.style = u32::from_ne_bytes(GetWindowLongW(h, GWL_STYLE).to_ne_bytes());
        f.ex_style = u32::from_ne_bytes(GetWindowLongW(h, GWL_EXSTYLE).to_ne_bytes());
        f.owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        let mut title = vec![0u16; usize::try_from(GetWindowTextLengthW(h)).unwrap_or(0) + 1];
        let n = GetWindowTextW(h, &mut title);
        f.title = win::until_nul(&title[..usize::try_from(n).unwrap_or(0)]);
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        f.cloaked = cloaked;
        f.minimized = IsIconic(h).as_bool();
        f.maximized = IsZoomed(h).as_bool();
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &raw mut r);
        f.window = rect(r);
        let mut seen = r;
        let size = u32::try_from(std::mem::size_of::<RECT>()).unwrap_or(16);
        f.frame = if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut seen).cast(), size).is_ok() {
            rect(seen)
        } else {
            f.window
        };
        let mut place = WINDOWPLACEMENT {
            length: u32::try_from(std::mem::size_of::<WINDOWPLACEMENT>()).unwrap_or(0),
            ..Default::default()
        };
        f.normal = if GetWindowPlacement(h, &raw mut place).is_ok() { rect(place.rcNormalPosition) } else { f.frame };
        let mut monitor = MONITORINFO {
            cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(0),
            ..Default::default()
        };
        if GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &raw mut monitor).as_bool() {
            f.monitor = rect(monitor.rcMonitor);
        }
        f.dpi = monitor_dpi(h);
        let mut process = 0u32;
        GetWindowThreadProcessId(h, Some(&raw mut process));
        f.ours = process == our_process;
        f.program = program(process);
    }
    f
}

/// A process's program, if this user may ask.
fn program(process: u32) -> Option<String> {
    // SAFETY: the handle is closed below; the buffer and its length outlive the call, which
    // writes at most `len` units and sets `len` to what it wrote.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut path = [0u16; 1024];
        let mut len = u32::try_from(path.len()).unwrap_or(0);
        let read = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &raw mut len);
        let _ = CloseHandle(handle);
        read.ok()?;
        Some(String::from_utf16_lossy(&path[..usize::try_from(len).ok()?]))
    }
}

/// Which virtual desktop a window is on; a null desktop ID is none (a window the shell cloaks for
/// itself, never shown).
fn virtual_desktop(manager: &IVirtualDesktopManager, h: HWND) -> VirtualDesktop {
    // SAFETY: a window handle (a stale one makes the calls fail) and COM joined on this thread.
    unsafe {
        match manager.GetWindowDesktopId(h) {
            Ok(id) if id == windows::core::GUID::zeroed() => VirtualDesktop::None,
            Err(_) => VirtualDesktop::None,
            Ok(_) => match manager.IsWindowOnCurrentVirtualDesktop(h) {
                Ok(on) if !on.as_bool() => VirtualDesktop::Other,
                _ => VirtualDesktop::This,
            },
        }
    }
}

/// The AppUserModelID of a window's process when it is a packaged app (Windows Terminal sets
/// none on its window, but its package gives `Microsoft.WindowsTerminal_…!App`).
fn process_app_user_model_id(h: HWND) -> Option<String> {
    let mut process = 0u32;
    // SAFETY: a window handle and a local out-pointer; the process handle is closed below; the
    // buffer and its length outlive the call, which writes at most `len` units (the NUL included).
    unsafe {
        GetWindowThreadProcessId(h, Some(&raw mut process));
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut id = [0u16; 256];
        let mut len = u32::try_from(id.len()).unwrap_or(0);
        let read = GetApplicationUserModelId(handle, &raw mut len, Some(PWSTR(id.as_mut_ptr())));
        let _ = CloseHandle(handle);
        if read.is_err() {
            return None; // APPMODEL_ERROR_NO_APPLICATION: not packaged
        }
        Some(win::until_nul(&id)).filter(|id| !id.is_empty())
    }
}

/// The AppUserModelID a window sets (packaged apps' do; many desktop apps' don't).
fn app_user_model_id(h: HWND) -> Option<String> {
    // SAFETY: COM is joined on this thread (the watch's); the value is cleared after reading.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let mut value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let id = PropVariantToBSTR(&raw const value).ok().and_then(|b| String::try_from(&b).ok());
        let _ = PropVariantClear(&raw mut value);
        id.filter(|id| !id.is_empty())
    }
}

fn act(h: HWND, action: WindowAction) -> Result<bool> {
    // SAFETY: as in `facts`: window handles and locals; IsWindow first so a gone window is `false`.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return Ok(false);
        }
        match action {
            WindowAction::Activate => activate(h),
            WindowAction::Close => PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0))?,
            WindowAction::Minimize => {
                let _ = ShowWindow(h, SW_MINIMIZE);
            }
            WindowAction::Maximize(on) | WindowAction::Fullscreen(on) => {
                let _ = ShowWindow(h, if on { SW_MAXIMIZE } else { SW_RESTORE });
            }
            WindowAction::Place(frame) => {
                if IsZoomed(h).as_bool() || IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let mut r = RECT::default();
                GetWindowRect(h, &raw mut r)?;
                let window = rect(r);
                let mut seen = r;
                let size = u32::try_from(std::mem::size_of::<RECT>())?;
                let seen =
                    if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut seen).cast(), size).is_ok() {
                        rect(seen)
                    } else {
                        window
                    };
                let scale = f64::from(monitor_dpi(h).max(1)) / 96.0;
                let to: PixelRect = placement(frame, scale, window, seen);
                SetWindowPos(h, None, to.x, to.y, to.width, to.height, SWP_NOZORDER | SWP_NOACTIVATE)?;
            }
        }
    }
    Ok(true)
}

/// Brings a window forward. Windows lets only the foreground's thread move the foreground, so
/// this thread joins its input for the moment (the way taskbar tools do).
unsafe fn activate(h: HWND) {
    // SAFETY: window handles and thread IDs; the input is detached again before returning.
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let me = GetCurrentThreadId();
        let joined = front != 0 && front != me && AttachThreadInput(me, front, true).as_bool();
        let _ = SetForegroundWindow(h);
        let _ = BringWindowToTop(h);
        if joined {
            let _ = AttachThreadInput(me, front, false);
        }
    }
}

/// A window's picture as a JPEG of `to` pixels, its invisible borders cut off.
fn thumbnail(h: HWND, to: (u32, u32)) -> Option<Vec<u8>> {
    // SAFETY: GDI objects made here are deselected and deleted in reverse order; the window's
    // facts are read as in `facts`.
    let (window, seen, picture) = unsafe {
        if !IsWindow(Some(h)).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let f = facts(h, 0);
        let (w, hgt) = (f.window.width, f.window.height);
        if w <= 0 || hgt <= 0 {
            return None;
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, hgt);
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        let drawn = PrintWindow(h, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        SelectObject(dc, old);
        let picture = if drawn { crate::apps::bgra(bitmap) } else { None };
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        let (window, seen) = crate::listing::as_drawn(f.window, f.frame, GetDpiForWindow(h), f.dpi);
        (window, seen, picture?)
    };
    let (width, _, data) = picture;
    let crop = crate::listing::crop(&data, width, window, seen)?;
    sill_core::thumbnails::jpeg_from_bgra(crop.0, crop.1, &crop.2, to)
}
