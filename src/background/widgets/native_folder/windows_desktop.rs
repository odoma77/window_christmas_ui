//! Windows side of `desktop.rs`: the desktop's icon view (Explorer's `IFolderView`, reached
//! through `IShellWindows`), folder attributes and `desktop.ini` writes, and the background
//! thread that keeps the layout while Seelen runs.

use std::{
    path::Path,
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use slu_utils::windows::Com;
use windows::{
    Win32::{
        Foundation::POINT,
        Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
            SetFileAttributesW, WIN32_FIND_DATAW,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize, IPersistFile, IServiceProvider, STGM, STGM_READ,
                STGM_READWRITE,
            },
            Variant::VARIANT,
        },
        UI::Shell::{
            Common::{ITEMIDLIST, STRRET},
            FCS_FORCEWRITE, FCSM_ICONFILE, IEnumIDList, IFolderView, IShellBrowser, IShellFolder,
            IShellLinkW, IShellWindows, SHCNE_ASSOCCHANGED, SHCNE_ATTRIBUTES, SHCNE_UPDATEDIR,
            SHCNE_UPDATEITEM, SHCNF_FLUSH, SHCNF_IDLIST, SHCNF_PATHW, SHChangeNotify,
            SHFOLDERCUSTOMSETTINGS, SHGDN_FORPARSING, SHGetSetFolderCustomSettings,
            SID_STopLevelBrowser, SLGP_RAWPATH, SVGIO_ALLVIEW, SVSI_POSITIONITEM, SWC_DESKTOP,
            SWFO_NEEDDISPATCH, ShellLink, ShellWindows, StrRetToStrW,
        },
    },
    core::{HSTRING, Interface, PCWSTR, PWSTR},
};

use super::desktop::{self, Layout};
use crate::{
    error::{Result, ResultLogExt},
    platform::monitor::Monitor,
    utils::spawn_named_thread,
};

/// The work area must stay the same this long before the layout is put back (the top bar and
/// the dock reserve their bands one after the other at sign-in).
const SETTLE_FOR: Duration = Duration::from_secs(3);
const SETTLE_AT_MOST: Duration = Duration::from_secs(30);
/// How often the icon positions are looked at (and saved when the user changed them).
const POLL: Duration = Duration::from_secs(1);
/// How often new desktop folders are looked for (to get the white icon).
const TICK: Duration = Duration::from_secs(5);
/// A folder that just turned white is refreshed once more after this (see `apply_icons`).
const REFRESH_AGAIN_AFTER: Duration = Duration::from_secs(2);

/// Keeps the desktop layout and folder icons while it lives (one per running app folder).
pub struct DesktopKeeper {
    stop: Sender<()>,
    join: Option<JoinHandle<()>>,
}

impl DesktopKeeper {
    pub fn spawn() -> Self {
        let (stop, stopped) = crossbeam_channel::bounded(1);
        let join = spawn_named_thread("Desktop Keeper", move || run(stopped));
        Self {
            stop,
            join: Some(join),
        }
    }
}

impl Drop for DesktopKeeper {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run(stop: Receiver<()>) {
    // true once asked to stop
    let wait = |time: Duration| {
        matches!(
            stop.recv_timeout(time),
            Ok(()) | Err(RecvTimeoutError::Disconnected)
        )
    };
    let work_area = || Monitor::primary().work_area().ok();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    // wait for the work area to settle
    let started = Instant::now();
    let mut area = work_area();
    let mut stable_since = Instant::now();
    loop {
        if wait(Duration::from_secs(1)) {
            unsafe { CoUninitialize() };
            return;
        }
        let now = work_area();
        if now != area {
            area = now;
            stable_since = Instant::now();
        } else if stable_since.elapsed() >= SETTLE_FOR || started.elapsed() >= SETTLE_AT_MOST {
            break;
        }
    }

    if apply_icons(&wait) {
        unsafe { CoUninitialize() };
        return;
    }
    let mut saved = desktop::load_layout();
    if let Some(saved) = &saved {
        restore_layout(saved).log_error();
    }

    // From here on the icons are only looked at, never moved: every second the layout is saved
    // when the user changed it. (Earlier versions also put icons back while running, on work
    // area changes and on "Explorer reverts" that were really the user moving several icons at
    // once back onto their old grid places: they fought the user. The only restore is the one
    // above, at start.)
    let mut since_icons = Duration::ZERO;
    loop {
        if wait(POLL) {
            break;
        }
        since_icons += POLL;
        if since_icons >= TICK {
            since_icons = Duration::ZERO;
            if apply_icons(&wait) {
                break;
            }
        }
        match read_layout() {
            Ok(current) if !current.is_empty() && saved.as_ref() != Some(&current) => {
                desktop::save_layout(&current);
                saved = Some(current);
            }
            Ok(_) => {}
            Err(err) => log::trace!("Desktop layout not readable now: {err:?}"),
        }
    }
    unsafe { CoUninitialize() };
}

/// Gives the desktop folders the white icon. A folder that changed gets its date refreshed once
/// more a moment later: when it just turned white (right after a restore, at sign-in) Explorer
/// can still cache its old content preview under the new date, and it stayed yellow (seen on
/// 취업/프리랜서). True when asked to stop meanwhile.
fn apply_icons(wait: &dyn Fn(Duration) -> bool) -> bool {
    let Ok(desktop) = desktop_dir() else {
        return false;
    };
    let changed = desktop::apply_folder_icons(&desktop, &super::vault_dir());
    if changed.is_empty() {
        return false;
    }
    if wait(REFRESH_AGAIN_AFTER) {
        return true;
    }
    for folder in changed {
        set_modified(&folder, SystemTime::now()).log_error();
        notify(&folder);
    }
    // the desktop keeps the pictures it already drew (a folder whose desktop.ini text did not
    // change was left yellow): have it drop them and draw the icons again. A plain desktop
    // refresh (F5) was worse: it redrew from Explorer's stale desktop.ini memory.
    icons_changed();
    false
}

/// Tells the shell its cached icon pictures are out of date, so every view draws its icons
/// again (what icon changers do).
pub fn icons_changed() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST | SHCNF_FLUSH, None, None) };
}

/// Sets (or, with `None`, removes) a folder's icon through the shell's own folder settings API,
/// which also updates what Explorer remembers of the folder's desktop.ini; Explorer keeps that
/// in memory and a plain file write is not enough for it to notice.
pub fn announce_folder_icon(folder: &Path, icon: Option<&str>) -> Result<()> {
    let mut icon_wide: Vec<u16> = icon
        .unwrap_or_default()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut settings = SHFOLDERCUSTOMSETTINGS {
        dwSize: size_of::<SHFOLDERCUSTOMSETTINGS>() as u32,
        dwMask: FCSM_ICONFILE,
        pszIconFile: if icon.is_some() {
            PWSTR(icon_wide.as_mut_ptr())
        } else {
            PWSTR::null()
        },
        iIconIndex: 0,
        ..Default::default()
    };
    unsafe {
        SHGetSetFolderCustomSettings(&mut settings, &HSTRING::from(folder), FCS_FORCEWRITE)?;
    }
    Ok(())
}

fn desktop_dir() -> Result<std::path::PathBuf> {
    use tauri::Manager;
    Ok(crate::app::get_app_handle().path().desktop_dir()?)
}

// ------------------------------ icon positions ------------------------------

/// The desktop's own folder view, as Explorer shows it.
fn desktop_view() -> Result<(IFolderView, IShellFolder)> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
        let location = VARIANT::from(0i32); // CSIDL_DESKTOP
        let root = VARIANT::default();
        let mut hwnd = 0i32;
        let dispatch =
            windows.FindWindowSW(&location, &root, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
        let provider: IServiceProvider = dispatch.cast()?;
        let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser)?;
        let view: IFolderView = browser.QueryActiveShellView()?.cast()?;
        let folder: IShellFolder = view.GetFolder()?;
        Ok((view, folder))
    }
}

/// The items of the desktop view with their parsing names; the PIDLs are freed on drop.
struct Items {
    entries: Vec<(String, *mut ITEMIDLIST)>,
}

impl Drop for Items {
    fn drop(&mut self) {
        for (_, pidl) in &self.entries {
            unsafe { CoTaskMemFree(Some(*pidl as _)) };
        }
    }
}

fn items(view: &IFolderView, folder: &IShellFolder) -> Result<Items> {
    let mut items = Items {
        entries: Vec::new(),
    };
    unsafe {
        let list: IEnumIDList = view.Items(SVGIO_ALLVIEW)?;
        loop {
            let mut pidl = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut fetched = 0u32;
            if list.Next(&mut pidl, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let pidl = pidl[0];
            let mut name = STRRET::default();
            let mut text = PWSTR::null();
            let named = folder
                .GetDisplayNameOf(pidl, SHGDN_FORPARSING, &mut name)
                .and_then(|_| StrRetToStrW(&mut name, Some(pidl), &mut text));
            match named {
                Ok(()) => {
                    let parsed = text.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(text.0 as _));
                    items.entries.push((parsed, pidl));
                }
                Err(_) => CoTaskMemFree(Some(pidl as _)),
            }
        }
    }
    Ok(items)
}

fn read_layout() -> Result<Layout> {
    let (view, folder) = desktop_view()?;
    let items = items(&view, &folder)?;
    let mut layout = Layout::new();
    for (name, pidl) in &items.entries {
        if let Ok(point) = unsafe { view.GetItemPosition(*pidl) } {
            layout.insert(name.clone(), (point.x, point.y));
        }
    }
    Ok(layout)
}

/// Moves the desktop icons that are not where `saved` has them.
fn restore_layout(saved: &Layout) -> Result<()> {
    let (view, folder) = desktop_view()?;
    let items = items(&view, &folder)?;
    let mut current = Layout::new();
    for (name, pidl) in &items.entries {
        if let Ok(point) = unsafe { view.GetItemPosition(*pidl) } {
            current.insert(name.clone(), (point.x, point.y));
        }
    }
    let moves = desktop::moves(saved, &current);
    if moves.is_empty() {
        return Ok(());
    }
    let mut pidls = Vec::new();
    let mut points = Vec::new();
    for (name, (x, y)) in &moves {
        if let Some((_, pidl)) = items.entries.iter().find(|(n, _)| n == name) {
            pidls.push(*pidl as *const ITEMIDLIST);
            points.push(POINT { x: *x, y: *y });
        }
    }
    unsafe {
        view.SelectAndPositionItems(
            pidls.len() as u32,
            pidls.as_ptr(),
            Some(points.as_ptr()),
            SVSI_POSITIONITEM.0 as u32,
        )?;
    }
    log::info!("Desktop: put {} icon(s) back in place", pidls.len());
    Ok(())
}

// ------------------------------ folders ------------------------------

pub fn attributes(path: &Path) -> Option<u32> {
    let value = unsafe { GetFileAttributesW(&HSTRING::from(path)) };
    (value != INVALID_FILE_ATTRIBUTES).then_some(value)
}

pub fn is_hidden_or_system(path: &Path) -> bool {
    attributes(path).is_some_and(|a| a & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0)
}

/// Text of a file in the system ANSI code page (CP949 on a Korean Windows).
pub fn decode_ansi(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
    if len <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; len as usize];
    let written = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut wide)) };
    String::from_utf16_lossy(&wide[..written.max(0) as usize])
}

fn set_attributes(path: &Path, value: u32) -> Result<()> {
    unsafe { SetFileAttributesW(&HSTRING::from(path), FILE_FLAGS_AND_ATTRIBUTES(value))? };
    Ok(())
}

/// Writes the folder's `desktop.ini` (hidden, system) and marks the folder read-only, which
/// is what makes Explorer read it; then tells the shell to redraw the folder.
pub fn write_desktop_ini(folder: &Path, content: &[u8]) -> Result<()> {
    let ini = folder.join("desktop.ini");
    if ini.exists() {
        // a hidden/system file can't be overwritten as is
        set_attributes(&ini, FILE_ATTRIBUTE_NORMAL.0)?;
    }
    std::fs::write(&ini, content)?;
    set_attributes(&ini, FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0)?;
    let folder_attributes = attributes(folder).unwrap_or(0);
    // Explorer shows a folder's content preview from its thumbnail cache, keyed by the folder's
    // date: rewriting an existing desktop.ini leaves that date as it was, so the cached yellow
    // preview would stay. A new date makes Explorer draw the folder again.
    set_modified(folder, SystemTime::now())?;
    settle_attributes(folder, folder_attributes | FILE_ATTRIBUTE_READONLY.0)
}

/// Sets the folder's final attributes so that Explorer re-reads its `desktop.ini`. Explorer
/// re-evaluates a folder icon on an attribute change: a folder that was read-only already
/// (it had a `desktop.ini` of its own) gets the flag dropped and set again, with a
/// notification each time.
fn settle_attributes(folder: &Path, final_attributes: u32) -> Result<()> {
    set_attributes(folder, final_attributes & !FILE_ATTRIBUTE_READONLY.0)?;
    notify(folder);
    set_attributes(folder, final_attributes)?;
    notify(folder);
    Ok(())
}

/// Sets a folder's last write time (needs a directory handle with write-attributes access).
fn set_modified(folder: &Path, time: SystemTime) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    let handle = std::fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(folder)?;
    handle.set_modified(time)?;
    Ok(())
}

/// A shortcut on the desktop that leads to a folder (shown with that folder's icon). Decided by
/// the target attributes the shortcut stored when it was made, without touching the target: it
/// may be on a network or in WSL (`\\wsl.localhost\...`), unreachable or slow to wake up.
pub fn is_folder_shortcut(path: &Path) -> bool {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
    {
        return false;
    }
    let stored = Com::run_with_context(|| -> Result<u32> {
        let (link, _) = open_shortcut(path, STGM_READ)?;
        let mut target = [0u16; 1024];
        let mut data = WIN32_FIND_DATAW::default();
        unsafe { link.GetPath(&mut target, &mut data, SLGP_RAWPATH.0 as u32)? };
        Ok(data.dwFileAttributes)
    });
    stored.is_ok_and(|attributes| attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0)
}

fn open_shortcut(lnk: &Path, mode: STGM) -> Result<(IShellLinkW, IPersistFile)> {
    let link: IShellLinkW = Com::create_instance(&ShellLink)?;
    let file: IPersistFile = link.cast()?;
    unsafe { file.Load(&HSTRING::from(lnk), mode)? };
    Ok((link, file))
}

/// The icon a shortcut sets for itself (path, index); an empty path means the target's icon.
pub fn shortcut_icon(lnk: &Path) -> Result<(String, i32)> {
    Com::run_with_context(|| {
        let (link, _) = open_shortcut(lnk, STGM_READ)?;
        let mut path = [0u16; 1024];
        let mut index = 0i32;
        unsafe { link.GetIconLocation(&mut path, &mut index)? };
        let len = path.iter().position(|c| *c == 0).unwrap_or(path.len());
        Ok((String::from_utf16_lossy(&path[..len]), index))
    })
}

/// Changes the icon a shortcut shows (an empty path puts back the target's own icon).
pub fn set_shortcut_icon(lnk: &Path, icon: &str, index: i32) -> Result<()> {
    Com::run_with_context(|| {
        let (link, file) = open_shortcut(lnk, STGM_READWRITE)?;
        unsafe {
            link.SetIconLocation(&HSTRING::from(icon), index)?;
            file.Save(PCWSTR::null(), true)?;
        }
        notify(lnk);
        Ok(())
    })
}

/// Puts back a folder's own `desktop.ini` (or removes ours), its attributes and its date.
pub fn restore_folder(
    folder: &Path,
    attributes: u32,
    ini: Option<&[u8]>,
    modified_ms: Option<i64>,
) -> Result<()> {
    // first through the shell, so Explorer forgets our icon (it remembers desktop.ini contents);
    // the original file is written right after
    announce_folder_icon(folder, None).log_error();
    let path = folder.join("desktop.ini");
    if path.exists() {
        set_attributes(&path, FILE_ATTRIBUTE_NORMAL.0)?;
    }
    match ini {
        Some(bytes) => {
            std::fs::write(&path, bytes)?;
            set_attributes(&path, FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0)?;
        }
        None => {
            if path.exists() {
                std::fs::remove_file(&path)?;
            }
        }
    }
    // its own date back (also a date change, so Explorer draws its own preview again)
    let date = modified_ms
        .and_then(|ms| u64::try_from(ms).ok())
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
        .unwrap_or_else(SystemTime::now);
    set_modified(folder, date)?;
    settle_attributes(folder, attributes)
}

fn notify(folder: &Path) {
    let path = HSTRING::from(folder);
    unsafe {
        SHChangeNotify(
            SHCNE_ATTRIBUTES,
            SHCNF_PATHW,
            Some(path.as_ptr() as _),
            None,
        );
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(path.as_ptr() as _),
            None,
        );
        if let Some(parent) = folder.parent() {
            let parent = HSTRING::from(parent);
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                Some(parent.as_ptr() as _),
                None,
            );
        }
    }
}
