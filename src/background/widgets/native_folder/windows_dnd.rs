//! OLE drag and drop of the app folder: files dropped on it move into the vault, and items
//! dragged out of the opened folder are handed to the shell (which moves them where dropped).

use std::{
    cell::Cell,
    path::{Path, PathBuf},
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINTL, WPARAM},
        System::{
            Com::{
                CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
            },
            Ole::{
                CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
                DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl,
                ReleaseStgMedium,
            },
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::{
            Shell::{
                BHID_DataObject, DragQueryFileW, FOF_ALLOWUNDO, FOF_NOCONFIRMMKDIR, FileOperation,
                HDROP, IFileOperation, IShellItem, SHCreateItemFromParsingName,
            },
            WindowsAndMessaging::PostMessageW,
        },
    },
    core::{BOOL, HRESULT, HSTRING, Ref, implement},
};

/// `DRAGDROP_S_*` codes (oleidl.h).
const DRAGDROP_S_DROP: HRESULT = HRESULT(0x0004_0100);
const DRAGDROP_S_CANCEL: HRESULT = HRESULT(0x0004_0101);
const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = HRESULT(0x0004_0102);

/// Receives files dragged onto the folder window. Lives on the folder thread (OLE STA).
#[implement(IDropTarget)]
pub struct DropTarget {
    hwnd: isize,
    /// `wparam` 1 when a droppable drag enters, 0 when it leaves or drops.
    hover_message: u32,
    accepted: Cell<bool>,
}

impl DropTarget {
    pub fn create(hwnd: HWND, hover_message: u32) -> IDropTarget {
        Self {
            hwnd: hwnd.0 as isize,
            hover_message,
            accepted: Cell::new(false),
        }
        .into()
    }

    fn hover(&self, on: bool) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as _)),
                self.hover_message,
                WPARAM(on as usize),
                LPARAM(0),
            );
        }
    }

    /// Files from outside the vault (dragging a folder item back onto itself does nothing).
    fn droppable(&self, data: &IDataObject) -> Vec<PathBuf> {
        let vault = super::vault_dir(); // current: renaming the folder renames the vault
        dropped_paths(data)
            .into_iter()
            .filter(|p| !p.starts_with(&vault))
            .collect()
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let accepted = data.ok().is_ok_and(|data| !self.droppable(data).is_empty());
        self.accepted.set(accepted);
        set_effect(effect, accepted);
        self.hover(accepted);
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        set_effect(effect, self.accepted.get());
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.accepted.set(false);
        self.hover(false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let files = data
            .ok()
            .map(|data| self.droppable(data))
            .unwrap_or_default();
        set_effect(effect, !files.is_empty());
        self.accepted.set(false);
        self.hover(false);
        if !files.is_empty() {
            let vault = super::vault_dir();
            // file moves (and a possible elevation prompt) must not block the drag loop
            std::thread::spawn(move || super::move_into(&files, &vault));
        }
        Ok(())
    }
}

fn set_effect(effect: *mut DROPEFFECT, accepted: bool) {
    if let Some(effect) = unsafe { effect.as_mut() } {
        *effect = if accepted {
            DROPEFFECT_MOVE
        } else {
            DROPEFFECT_NONE
        };
    }
}

/// Paths of a shell drag (`CF_HDROP`).
fn dropped_paths(data: &IDataObject) -> Vec<PathBuf> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut paths = Vec::new();
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else {
            return paths;
        };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buffer = vec![0u16; len + 1];
            let written = DragQueryFileW(hdrop, i, Some(&mut buffer)) as usize;
            paths.push(PathBuf::from(String::from_utf16_lossy(&buffer[..written])));
        }
        ReleaseStgMedium(&mut medium);
    }
    paths
}

/// Lets the user drag a folder item out (to the desktop, a folder...). Blocks in the OLE drag
/// loop until the drop; the shell target performs the move. Returns the effect performed.
pub fn drag_out(path: &Path) -> windows::core::Result<DROPEFFECT> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let data: IDataObject = item.BindToHandler(None, &BHID_DataObject)?;
        let source: IDropSource = DropSource.into();
        let mut effect = DROPEFFECT_NONE;
        let _ = DoDragDrop(
            &data,
            &source,
            DROPEFFECT_MOVE | DROPEFFECT_COPY,
            &mut effect,
        );
        Ok(effect)
    }
}

/// Moves `source` into `dir` as `name` through the shell file operation engine, which asks
/// for elevation itself when the file needs it (e.g. shortcuts of the public desktop). Paths go
/// as shell items, never through a command line.
pub fn shell_move(source: &Path, dir: &Path, name: &str) -> windows::core::Result<()> {
    unsafe {
        // own STA for this worker thread; already initialized is fine
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            operation.SetOperationFlags(FOF_NOCONFIRMMKDIR | FOF_ALLOWUNDO)?;
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(source.as_os_str()), None)?;
            let folder: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None)?;
            operation.MoveItem(&item, &folder, &HSTRING::from(name), None)?;
            operation.PerformOperations()
        })();
        CoUninitialize();
        result
    }
}

#[implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (keys & MK_LBUTTON).0 == 0 {
            DRAGDROP_S_DROP
        } else {
            HRESULT(0)
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}
