//! The notification-area icon and its menu (`StatusItemController` on the Mac, the GNOME top-bar
//! menu), and the pairing window (`PairDeviceWindowController`).
//!
//! The menu's lines and what each does are core's ([`sill_core::menu::items`],
//! [`sill_core::menu::perform`]), the same as the GNOME menu's; this draws them with a popup
//! menu. The icon is Sill's glyph in the taskbar's colour, idle, connected or streaming
//! ([`crate::look`]); its tooltip says what the host is doing; what the host says about pairing
//! comes as a notification. All of it lives on one thread with its own windows and message loop;
//! the host's changes reach it as a posted message.

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context as _, Result};
use sill_core::host::{Host, HostEvent};
use sill_core::menu::{self, Action, Done, Facts, Item, PairingText};
use sill_core::session::Event;
use tokio::sync::{broadcast, mpsc, oneshot};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, CreateDIBSection, CreateFontW, DeleteObject, DrawTextW, EndPaint, FillRect, GetSysColor,
    GetSysColorBrush, InvalidateRect, SelectObject, SetBkMode, SetTextColor, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_GRAYTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    DEFAULT_CHARSET, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CENTER, DT_SINGLELINE, DT_WORDBREAK, FW_BOLD, FW_NORMAL, HDC,
    HGDIOBJ, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, GetSystemMetrics, KillTimer, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SendMessageW, SetForegroundWindow, SetTimer, ShowWindow,
    TrackPopupMenu, TranslateMessage, BS_PUSHBUTTON, CW_USEDEFAULT, HICON, HMENU, ICONINFO, ICON_BIG, ICON_SMALL,
    MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SM_CXICON, SM_CXSMICON, SW_SHOW,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_NULL, WM_PAINT, WM_SETFONT, WM_SETICON, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW,
    WS_CAPTION, WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};

use crate::win::{self, wide};

/// The icon says something happened (its callback message).
const WM_TRAY: u32 = WM_APP + 10;
/// Something the menu shows changed.
const WM_REFRESH: u32 = WM_APP + 11;
/// The icon was picked with the keyboard (`NIN_SELECT | NINF_KEY`).
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
/// The pairing window's Cancel button.
const CANCEL: usize = 1;
/// The pairing window's one-second timer.
const TICK: usize = 1;
/// The pairing window's client area, in logical pixels.
const PAIRING_SIZE: (i32, i32) = (360, 486);
/// The QR code's side, in logical pixels.
const QR_SIDE: i32 = 220;

/// The tray, while it shows. Dropping it takes the icon away.
pub struct Tray {
    window: u64,
    thread: Option<JoinHandle<()>>,
}

impl Tray {
    /// Puts the icon in the notification area and keeps it up to date with `host`; settings
    /// the menu changes are told to the coordinator on `events`.
    pub async fn start(host: Arc<Host>, events: mpsc::Sender<Event>) -> Result<Tray> {
        let notices = Arc::new(Mutex::new(VecDeque::new()));
        let (ready_tx, ready) = oneshot::channel();
        let (thread_host, thread_notices) = (Arc::clone(&host), Arc::clone(&notices));
        let thread = std::thread::Builder::new()
            .name("sill-tray".into())
            .spawn(move || {
                let state = State {
                    host: thread_host,
                    events,
                    notices: thread_notices,
                    icons: Vec::new(),
                    taskbar_created: 0,
                    pairing: None,
                };
                run(state, ready_tx);
            })
            .context("starting the tray's thread")?;
        let window = ready.await.map_err(|_| anyhow!("the tray's thread stopped"))??;
        tokio::spawn(follow(host, window, notices));
        Ok(Tray { window, thread: Some(thread) })
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: posting to the tray's window; WM_CLOSE takes the icon away and ends its thread.
        let _ = unsafe { PostMessageW(Some(win::window(self.window)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Tells the tray's thread each time something it shows changes, with what the host says.
async fn follow(host: Arc<Host>, window: u64, notices: Arc<Mutex<VecDeque<(String, String)>>>) {
    let mut changes = host.changes();
    let mut said = host.subscribe();
    loop {
        tokio::select! {
            r = changes.changed() => if r.is_err() { break },
            e = said.recv() => match e {
                // The pairing window shows the offer itself.
                Ok(HostEvent::PairingOffer { .. }) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Ok(event) => {
                    if let Some(notice) = sill_core::ui::announce(&event).and_then(|a| a.notice) {
                        notices.lock().unwrap_or_else(PoisonError::into_inner).push_back(notice);
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
        // SAFETY: posting to the tray's window; once it is gone the call fails and this ends.
        if unsafe { PostMessageW(Some(win::window(window)), WM_REFRESH, WPARAM(0), LPARAM(0)) }.is_err() {
            break;
        }
    }
}

/// The tray thread's state, for its window procedures.
struct State {
    host: Arc<Host>,
    events: mpsc::Sender<Event>,
    notices: Arc<Mutex<VecDeque<(String, String)>>>,
    /// The glyphs, in [`crate::look::GLYPHS`]' order.
    icons: Vec<HICON>,
    /// Explorer's message that the taskbar was made again (icons must be added again).
    taskbar_created: u32,
    pairing: Option<Pairing>,
}

/// The open pairing window.
#[derive(Clone)]
struct Pairing {
    window: u64,
    text: PairingText,
    until: Instant,
    /// The QR code: its side in pixels and its BGRA.
    qr: Option<(i32, Vec<u8>)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs `f` on the state, unless it is busy (a window procedure called again while another runs:
/// that call does nothing rather than panic). Windows' calls that send messages back (creating,
/// destroying, showing a window, a popup menu) are never made inside `f`.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

fn facts() -> Facts {
    Facts { sound_available: cfg!(feature = "sound"), launch_at_login: crate::autostart::enabled() }
}

fn module() -> Option<HINSTANCE> {
    // SAFETY: this program's own module, which lives as long as it does.
    unsafe { GetModuleHandleW(PCWSTR::null()) }.ok().map(Into::into)
}

fn run(state: State, ready: oneshot::Sender<Result<u64>>) {
    let fail = |ready: oneshot::Sender<Result<u64>>, e: anyhow::Error| {
        let _ = ready.send(Err(e));
    };
    let Some(module) = module() else { return fail(ready, anyhow!("no module handle")) };
    // SAFETY: the classes' names are constants; the windows belong to this thread, whose loop
    // below runs until the tray's WM_DESTROY posts the quit.
    unsafe {
        for (class, procedure) in [
            (w!("SillTray"), tray_procedure as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            (w!("SillPairing"), pairing_procedure),
        ] {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: module,
                lpszClassName: class,
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                ..Default::default()
            };
            RegisterClassW(&raw const wc);
        }
        STATE.with(|s| *s.borrow_mut() = Some(state));
        let window = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("SillTray"),
            w!("Sill"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module),
            None,
        ) {
            Ok(window) => window,
            Err(e) => return fail(ready, anyhow!("the tray's window: {e}")),
        };
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        with(|s| {
            s.taskbar_created = taskbar_created;
            s.icons = glyph_icons();
        });
        if let Err(e) = add_icon(window) {
            let _ = DestroyWindow(window);
            return fail(ready, e);
        }
        refresh(window);
        if ready.send(Ok(win::key(window))).is_err() {
            let _ = DestroyWindow(window);
        }
        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
        if let Some(state) = STATE.with(|s| s.borrow_mut().take()) {
            for icon in state.icons {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

unsafe extern "system" fn tray_procedure(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the event in the low word, the anchor's x and y in wParam.
            let event = u32::try_from(lparam.0 & 0xFFFF).unwrap_or(0);
            if event == WM_CONTEXTMENU || event == NIN_SELECT || event == NIN_KEYSELECT {
                let x = i32::from(i16::from_ne_bytes(u16::try_from(wparam.0 & 0xFFFF).unwrap_or(0).to_ne_bytes()));
                let y =
                    i32::from(i16::from_ne_bytes(u16::try_from((wparam.0 >> 16) & 0xFFFF).unwrap_or(0).to_ne_bytes()));
                show_menu(window, x, y);
            }
            LRESULT(0)
        }
        WM_REFRESH => {
            refresh(window);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // The taskbar's colour may have changed.
            let icons = glyph_icons();
            if let Some(old) = with(|s| std::mem::replace(&mut s.icons, icons)) {
                refresh(window);
                for icon in old {
                    // SAFETY: icons this thread made, no longer shown.
                    let _ = unsafe { DestroyIcon(icon) };
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let pairing = with(|s| s.pairing.take()).flatten();
            // SAFETY: this thread's own windows; the icon is this window's.
            unsafe {
                if let Some(p) = pairing {
                    let _ = DestroyWindow(win::window(p.window));
                }
                let data = icon_data(window);
                let _ = Shell_NotifyIconW(NIM_DELETE, &raw const data);
                let _ = DestroyWindow(window);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ if msg != 0 && with(|s| s.taskbar_created == msg).unwrap_or(false) => {
            let _ = add_icon(window);
            refresh(window);
            LRESULT(0)
        }
        // SAFETY: the arguments Windows passed in, passed on.
        _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
}

/// The icon's data with nothing to change yet.
fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
        hWnd: window,
        uID: 1,
        ..Default::default()
    }
}

fn add_icon(window: HWND) -> Result<()> {
    let mut data = icon_data(window);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = with(|s| s.icons.first().copied()).flatten().unwrap_or_default();
    fill(&mut data.szTip, "Sill");
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    // SAFETY: `data` is a filled NOTIFYICONDATAW of the size it says, alive for the calls.
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &raw const data).as_bool() {
            return Err(anyhow!("the notification area refused the icon"));
        }
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &raw const data);
    }
    Ok(())
}

/// Copies `text` into a fixed UTF-16 field, cut to fit with its NUL.
fn fill(field: &mut [u16], text: &str) {
    let units: Vec<u16> = text.encode_utf16().take(field.len().saturating_sub(1)).collect();
    field[..units.len()].copy_from_slice(&units);
    field[units.len()] = 0;
}

/// Brings the icon, tooltip and pairing window up to date, and shows what the host said.
fn refresh(window: HWND) {
    let Some(host) = with(|s| Arc::clone(&s.host)) else { return };
    let status = menu::status(&host, facts());
    let mut data = icon_data(window);
    data.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.hIcon = with(|s| s.icons.get(crate::look::glyph(&status)).copied()).flatten().unwrap_or_default();
    fill(&mut data.szTip, &crate::look::tooltip(&status));
    // SAFETY: as in `add_icon`.
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) };

    let notices: Vec<(String, String)> =
        with(|s| s.notices.lock().unwrap_or_else(PoisonError::into_inner).drain(..).collect()).unwrap_or_default();
    for (title, body) in notices {
        notify(window, &title, &body);
    }
    show_pairing(menu::pairing_text(&status));
}

/// A notification from the icon.
fn notify(window: HWND, title: &str, body: &str) {
    let mut data = icon_data(window);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_INFO;
    fill(&mut data.szInfoTitle, title);
    fill(&mut data.szInfo, body);
    // SAFETY: as in `add_icon`.
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) };
}

/// The glyphs as icons of the notification area's size, in the taskbar's colour.
fn glyph_icons() -> Vec<HICON> {
    // SAFETY: reads a value; this process is DPI aware, so it is the system DPI's size.
    let side = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 256);
    let light = light_taskbar();
    crate::look::GLYPHS
        .iter()
        .filter_map(|svg| {
            let pixels = u32::try_from(side).ok()?;
            let rgba = sill_core::ui::render_svg(svg, pixels, pixels)?;
            icon(&crate::look::icon_pixels(&rgba, light), side)
        })
        .collect()
}

/// Whether the taskbar is light (Settings, Personalization, Colors: "Windows mode").
fn light_taskbar() -> bool {
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: a DWORD value into a DWORD of the size given; both outlive the call.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    read.is_ok() && value == 1
}

/// An icon from `side`×`side` BGRA pixels with alpha.
fn icon(bgra: &[u8], side: i32) -> Option<HICON> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).ok()?,
            biWidth: side,
            biHeight: -side,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mask_row = usize::try_from((side + 15) / 16 * 2).ok()?;
    let mask_bits = vec![0u8; mask_row * usize::try_from(side).ok()?];
    // SAFETY: the DIB section is `side`×`side` 32-bit pixels, exactly `bgra`'s length, written
    // once; the monochrome mask's rows are word-aligned as CreateBitmap reads them; both bitmaps
    // are deleted after CreateIconIndirect copied them.
    unsafe {
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &raw const info, DIB_RGB_COLORS, &raw mut bits, None, 0).ok()?;
        if bits.is_null() || bgra.len() != usize::try_from(side * side * 4).ok()? {
            let _ = DeleteObject(HGDIOBJ(color.0));
            return None;
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), bgra.len());
        let mask = CreateBitmap(side, side, 1, 1, Some(mask_bits.as_ptr().cast()));
        let info = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&raw const info).ok();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

// MARK: The menu

fn show_menu(window: HWND, x: i32, y: i32) {
    let Some(host) = with(|s| Arc::clone(&s.host)) else { return };
    let items = menu::items(&menu::status(&host, facts()));
    let mut actions = Vec::new();
    let Ok(popup) = build(&items, &mut actions) else { return };
    // SAFETY: the menu is this thread's and destroyed (with its submenus) after; the foreground
    // and WM_NULL around TrackPopupMenu are what Windows documents for a notification icon's menu
    // (so it closes when clicked away).
    let picked = unsafe {
        let _ = SetForegroundWindow(window);
        let picked = TrackPopupMenu(popup, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, x, y, None, window, None);
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(popup);
        picked.0
    };
    if let Some(action) = usize::try_from(picked).ok().and_then(|n| n.checked_sub(1)).and_then(|i| actions.get(i)) {
        pick(window, action);
    }
}

/// The popup menu of `items`; each choice's ID is its place in `actions` plus one.
fn build(items: &[Item], actions: &mut Vec<Action>) -> Result<HMENU> {
    // SAFETY: menus this thread made; the label strings outlive each AppendMenuW, which copies them.
    unsafe {
        let popup = CreatePopupMenu()?;
        for item in items {
            match item {
                Item::Text(text) => AppendMenuW(popup, MF_STRING | MF_GRAYED, 0, PCWSTR(label(text).as_ptr()))?,
                Item::Separator => AppendMenuW(popup, MF_SEPARATOR, 0, PCWSTR::null())?,
                Item::Choice(text, on, action) => {
                    actions.push(action.clone());
                    let check = if *on { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(popup, MF_STRING | check, actions.len(), PCWSTR(label(text).as_ptr()))?;
                }
                Item::Submenu(text, inner) => {
                    let sub = build(inner, actions)?;
                    AppendMenuW(popup, MF_STRING | MF_POPUP, sub.0.expose_provenance(), PCWSTR(label(text).as_ptr()))?;
                }
            }
        }
        Ok(popup)
    }
}

/// A menu label: `&` would underline the next letter, so it is doubled.
fn label(text: &str) -> Vec<u16> {
    wide(&text.replace('&', "&&"))
}

fn pick(window: HWND, action: &Action) {
    let Some((host, events)) = with(|s| (Arc::clone(&s.host), s.events.clone())) else { return };
    let login = |on: bool| crate::autostart::set_enabled(on).map_err(|e| format!("{e:#}"));
    match menu::perform(&host, action, &login) {
        Ok(Done::SettingsChanged) => {
            let _ = events.try_send(Event::SettingsChanged);
        }
        Ok(Done::Nothing) => {}
        Err(why) => notify(window, "Sill", &why),
    }
    refresh(window);
}

// MARK: The pairing window

fn show_pairing(text: Option<PairingText>) {
    let Some(text) = text else {
        if let Some(p) = with(|s| s.pairing.take()).flatten() {
            // SAFETY: this thread's own window.
            let _ = unsafe { DestroyWindow(win::window(p.window)) };
        }
        return;
    };
    let until = Instant::now() + Duration::from_secs(text.seconds_left);
    let open = with(|s| s.pairing.as_ref().map(|p| (p.window, p.text.qr_svg == text.qr_svg))).flatten();
    let (window, same_qr) = match open {
        Some(open) => open,
        None => match make_pairing_window() {
            Some(window) => (window, false),
            None => return,
        },
    };
    let dpi = f64::from(unsafe_dpi(window).max(96)) / 96.0;
    let qr = if same_qr {
        with(|s| s.pairing.as_ref().and_then(|p| p.qr.clone())).flatten()
    } else {
        text.qr_svg.as_deref().and_then(|svg| {
            let side = scaled(QR_SIDE, dpi);
            let rgba = sill_core::ui::render_svg(svg, u32::try_from(side).ok()?, u32::try_from(side).ok()?)?;
            Some((side, crate::look::bgra(&rgba)))
        })
    };
    with(|s| s.pairing = Some(Pairing { window, text, until, qr }));
    // SAFETY: this thread's own window; the paint comes later from the queue.
    let _ = unsafe { InvalidateRect(Some(win::window(window)), None, true) };
}

fn unsafe_dpi(window: u64) -> u32 {
    // SAFETY: a window handle; a stale one gives 0.
    unsafe { GetDpiForWindow(win::window(window)) }
}

fn scaled(v: i32, scale: f64) -> i32 {
    #[allow(clippy::cast_possible_truncation)] // window sizes
    let v = (f64::from(v) * scale).round() as i32;
    v
}

/// Sill's app icon at `side` pixels.
fn app_icon(side: i32) -> Option<HICON> {
    let pixels = u32::try_from(side).ok()?;
    let rgba = sill_core::ui::render_svg(crate::look::APP_ICON, pixels, pixels)?;
    icon(&crate::look::app_icon_pixels(&rgba, pixels), side)
}

thread_local! {
    /// The app icon, large and small, for the window's DPI they were made at (made once per DPI).
    static APP_ICONS: std::cell::RefCell<Option<(u32, HICON, HICON)>> = const { std::cell::RefCell::new(None) };
}

/// Gives a window Sill's icon in its title bar, its taskbar button and Alt+Tab, at its DPI.
fn set_app_icon(window: HWND, dpi: u32) {
    let icons = APP_ICONS.with(|cell| {
        let mut held = cell.borrow_mut();
        if let Some((made, big, small)) = *held {
            if made == dpi {
                return Some((big, small));
            }
            // SAFETY: icons this thread made; windows given them before have their own copies
            // replaced below, or are gone.
            unsafe {
                let _ = DestroyIcon(big);
                let _ = DestroyIcon(small);
            }
        }
        // SAFETY: reads values.
        let (big, small) =
            unsafe { (GetSystemMetricsForDpi(SM_CXICON, dpi), GetSystemMetricsForDpi(SM_CXSMICON, dpi)) };
        let made = (app_icon(big.clamp(16, 256))?, app_icon(small.clamp(16, 256))?);
        *held = Some((dpi, made.0, made.1));
        Some(made)
    });
    if let Some((big, small)) = icons {
        // SAFETY: the window is this thread's; the icons outlive it (kept in APP_ICONS).
        unsafe {
            let _ = SendMessageW(window, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
            let _ = SendMessageW(window, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
        }
    }
}

fn make_pairing_window() -> Option<u64> {
    let module = module()?;
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    // SAFETY: the class was registered by `run`; the window is this thread's; its size is set for
    // its monitor's DPI once it exists; the button is its child.
    unsafe {
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("SillPairing"),
            w!("Pair iPhone or iPad"),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            PAIRING_SIZE.0,
            PAIRING_SIZE.1,
            None,
            None,
            Some(module),
            None,
        )
        .ok()?;
        let dpi = GetDpiForWindow(window).max(96);
        set_app_icon(window, dpi);
        let scale = f64::from(dpi) / 96.0;
        let mut frame =
            RECT { left: 0, top: 0, right: scaled(PAIRING_SIZE.0, scale), bottom: scaled(PAIRING_SIZE.1, scale) };
        let _ = AdjustWindowRectExForDpi(&raw mut frame, style, false, WINDOW_EX_STYLE(0), dpi);
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
            window,
            None,
            0,
            0,
            frame.right - frame.left,
            frame.bottom - frame.top,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
        );
        let (bw, bh) = (scaled(100, scale), scaled(30, scale));
        if let Ok(button) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("Cancel"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(u32::try_from(BS_PUSHBUTTON).unwrap_or(0)),
            (scaled(PAIRING_SIZE.0, scale) - bw) / 2,
            scaled(PAIRING_SIZE.1 - 50, scale),
            bw,
            bh,
            Some(window),
            Some(HMENU(std::ptr::with_exposed_provenance_mut(CANCEL))),
            Some(module),
            None,
        ) {
            let font = font(14, FW_NORMAL.0, w!("Segoe UI"), scale);
            SendMessageW(button, WM_SETFONT, Some(WPARAM(font.0.expose_provenance())), Some(LPARAM(1)));
        }
        SetTimer(Some(window), TICK, 1000, None);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        Some(win::key(window))
    }
}

fn font(size: i32, weight: u32, face: PCWSTR, scale: f64) -> windows::Win32::Graphics::Gdi::HFONT {
    // SAFETY: plain values and a constant face name.
    unsafe {
        CreateFontW(
            -scaled(size, scale),
            0,
            0,
            0,
            i32::try_from(weight).unwrap_or(400),
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            face,
        )
    }
}

unsafe extern "system" fn pairing_procedure(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint_pairing(window);
            LRESULT(0)
        }
        WM_TIMER => {
            // SAFETY: this thread's own window.
            let _ = unsafe { InvalidateRect(Some(window), None, false) };
            LRESULT(0)
        }
        WM_COMMAND if wparam.0 & 0xFFFF == CANCEL => {
            cancel_pairing();
            LRESULT(0)
        }
        WM_CLOSE => {
            // Closing the window cancels pairing, as Sill.app's Cancel; the refresh that follows
            // destroys it.
            cancel_pairing();
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: this thread's own window and its timer.
            let _ = unsafe { KillTimer(Some(window), TICK) };
            LRESULT(0)
        }
        // SAFETY: the arguments Windows passed in, passed on.
        _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
}

fn cancel_pairing() {
    if let Some(host) = with(|s| Arc::clone(&s.host)) {
        host.cancel_pairing();
    }
}

fn paint_pairing(window: HWND) {
    let Some(Some(p)) = with(|s| s.pairing.clone()) else {
        // SAFETY: an empty paint still validates the window.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(window, &raw mut ps);
            let _ = EndPaint(window, &raw const ps);
        }
        return;
    };
    let left = p.until.saturating_duration_since(Instant::now()).as_secs();
    // SAFETY: painting this thread's own window between BeginPaint and EndPaint; every font made
    // is deselected and deleted; the QR code's pixels are `side`×`side` BGRA as its header says.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(window, &raw mut ps);
        let scale = f64::from(GetDpiForWindow(window).max(96)) / 96.0;
        let mut client = RECT::default();
        let _ = GetClientRect(window, &raw mut client);
        FillRect(dc, &raw const client, GetSysColorBrush(COLOR_WINDOW));
        SetBkMode(dc, TRANSPARENT);
        let margin = scaled(20, scale);
        let line = |top: i32, height: i32| RECT {
            left: margin,
            top: scaled(top, scale),
            right: client.right - margin,
            bottom: scaled(top + height, scale),
        };
        let ink = COLORREF(GetSysColor(COLOR_WINDOWTEXT));
        let grey = COLORREF(GetSysColor(COLOR_GRAYTEXT));
        text(
            dc,
            &p.text.title,
            line(18, 30),
            font(20, FW_BOLD.0, w!("Segoe UI"), scale),
            ink,
            DT_CENTER | DT_SINGLELINE,
        );
        text(
            dc,
            &p.text.words,
            line(54, 64),
            font(14, FW_NORMAL.0, w!("Segoe UI"), scale),
            ink,
            DT_CENTER | DT_WORDBREAK,
        );
        if let Some((side, pixels)) = &p.qr {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                    biWidth: *side,
                    biHeight: -*side,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            StretchDIBits(
                dc,
                (client.right - side) / 2,
                scaled(124, scale),
                *side,
                *side,
                0,
                0,
                *side,
                *side,
                Some(pixels.as_ptr().cast()),
                &raw const info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
        let below = 124 + QR_SIDE + 14;
        text(
            dc,
            &p.text.code,
            line(below, 40),
            font(28, FW_BOLD.0, w!("Consolas"), scale),
            ink,
            DT_CENTER | DT_SINGLELINE,
        );
        text(
            dc,
            &menu::time_left(left),
            line(below + 44, 22),
            font(13, FW_NORMAL.0, w!("Segoe UI"), scale),
            grey,
            DT_CENTER | DT_SINGLELINE,
        );
        let _ = EndPaint(window, &raw const ps);
    }
}

/// Draws `words` in `area` with `font`, then deletes the font.
unsafe fn text(
    dc: HDC,
    words: &str,
    mut area: RECT,
    font: windows::Win32::Graphics::Gdi::HFONT,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) {
    let mut units: Vec<u16> = words.encode_utf16().collect();
    // SAFETY: the caller is painting `dc`; the font is selected only for this text, then deleted.
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        DrawTextW(dc, &mut units, &raw mut area, format);
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}
