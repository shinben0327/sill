//! The installed apps (`InstalledApps` on the Mac, `.desktop` files on GNOME): the Start menu's
//! "All apps" folder, `shell:AppsFolder`, which holds packaged and desktop apps alike, with
//! their icons; and opening one. Which entries are listed and how a window finds its app:
//! [`crate::listing`].

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use std::collections::HashMap;

use anyhow::{Context as _, Result};
use sill_core::apps::ICON_SIZE;
use windows::core::{Interface as _, GUID, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, SIZE};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, IShellItemImageFactory,
    SHGetKnownFolderItem, SHGetKnownFolderPath, ShellExecuteExW, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI,
    SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, SIIGBF_BIGGERSIZEOK,
    SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::listing::{expand_known_folder, AppEntry};
use crate::win::{take, wide};

/// What [`scan`] found.
#[derive(Debug, Default)]
pub struct Scan {
    /// Every entry of the folder.
    pub entries: Vec<AppEntry>,
    /// PNG icons by app ID.
    pub icons: HashMap<String, Vec<u8>>,
}

/// The folder's entries, and the PNG icons of those worth listing when `icons`. Runs on a thread
/// in COM ([`crate::win::Com`]).
pub fn scan(icons: bool) -> Result<Scan> {
    // SAFETY: COM is joined on this thread (the caller's duty, stated above); the folder's ID is a
    // constant; the returned interfaces are reference counted by the windows crate.
    let items: IEnumShellItems = unsafe {
        let folder: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None).context("opening shell:AppsFolder")?;
        folder.BindToHandler(None, &BHID_EnumItems).context("listing shell:AppsFolder")?
    };
    let mut entries = Vec::new();
    let mut pictures = HashMap::new();
    loop {
        let mut next = [None];
        let mut fetched = 0u32;
        // SAFETY: one slot and a counter that outlive the call.
        let more = unsafe { items.Next(&mut next, Some(&raw mut fetched)) };
        let Some(item) = next[0].take().filter(|_| more.is_ok() && fetched == 1) else { break };
        let Some(entry) = entry(&item) else { continue };
        if icons && entry.worth_listing() {
            if let Some(png) = icon(&item) {
                pictures.insert(entry.id.clone(), png);
            }
        }
        entries.push(entry);
    }
    Ok(Scan { entries, icons: pictures })
}

fn entry(item: &IShellItem) -> Option<AppEntry> {
    // SAFETY: `item` is a live shell item; the strings come back allocated and `take` frees them.
    let (id, name) = unsafe {
        (
            take(item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING).ok()?),
            take(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?),
        )
    };
    // A desktop app's shortcut says what it starts; else its ID may be the program's path.
    let target = item
        .cast::<IShellItem2>()
        .ok()
        // SAFETY: as above; the key is a constant.
        .and_then(|item| unsafe { item.GetString(&PKEY_Link_TargetParsingPath) }.ok())
        .map(take)
        .filter(|t| !t.is_empty())
        .or_else(|| expand_known_folder(&id, known_folder))
        .or_else(|| (id.len() > 2 && id.as_bytes()[1] == b':').then(|| id.clone()));
    Some(AppEntry { id, name, target })
}

/// A known folder's path by its `{GUID}`.
fn known_folder(braced: &str) -> Option<String> {
    let guid = GUID::try_from(braced.trim_start_matches('{').trim_end_matches('}')).ok()?;
    // SAFETY: a valid GUID; the path comes back allocated and `take` frees it.
    unsafe { SHGetKnownFolderPath(&raw const guid, KF_FLAG_DEFAULT, None) }.ok().map(take)
}

/// An entry's icon as a PNG of [`ICON_SIZE`] pixels.
fn icon(item: &IShellItem) -> Option<Vec<u8>> {
    let factory = item.cast::<IShellItemImageFactory>().ok()?;
    let side = i32::try_from(ICON_SIZE).ok()?;
    // SAFETY: the factory is live; the bitmap it returns is ours and deleted below.
    let bitmap =
        unsafe { factory.GetImage(SIZE { cx: side, cy: side }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK) }.ok()?;
    let pixels = bgra(bitmap);
    // SAFETY: the bitmap came from GetImage, is selected into no DC, and is deleted once.
    let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
    let (width, height, data) = pixels?;
    sill_core::apps::png_from_bgra(width, height, &data)
}

/// A bitmap's pixels: its size and its rows top first as 32-bit BGRA.
pub fn bgra(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).ok()?,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the screen's DC is released below; the first GetDIBits only fills the header (no
    // bits pointer), the second writes `height` rows of `width` 4-byte pixels into a buffer of
    // exactly that size, which a top-down 32-bit header asks for.
    unsafe {
        let screen = GetDC(None);
        let read = (|| {
            if GetDIBits(screen, bitmap, 0, 0, None, &raw mut info, DIB_RGB_COLORS) == 0 {
                return None;
            }
            let width = info.bmiHeader.biWidth;
            let height = info.bmiHeader.biHeight.abs();
            let (w, h) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB.0;
            let mut data = vec![0u8; usize::try_from(u64::from(w) * u64::from(h) * 4).ok()?];
            let rows = GetDIBits(screen, bitmap, 0, h, Some(data.as_mut_ptr().cast()), &raw mut info, DIB_RGB_COLORS);
            (rows == height).then_some((w, h, data))
        })();
        ReleaseDC(None, screen);
        read
    }
}

/// Opens an app by its ID: a program's path directly, anything else through
/// `shell:AppsFolder\<ID>`, as the Start menu does. `false`: Windows found no such app.
pub fn open(id: &str) -> Result<bool> {
    let file = if id.len() > 2 && id.as_bytes()[1] == b':' { id.to_owned() } else { format!("shell:AppsFolder\\{id}") };
    let file = wide(&file);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>())?,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the string it points to outlive the call; NOASYNC makes it finish before
    // returning, so nothing is read afterwards.
    match unsafe { ShellExecuteExW(&raw mut info) } {
        Ok(()) => Ok(true),
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(false),
        Err(e) => Err(e).context("ShellExecuteExW"),
    }
}
