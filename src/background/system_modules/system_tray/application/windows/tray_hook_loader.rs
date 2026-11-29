use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::{GetProcAddress, LoadLibraryW},
        UI::WindowsAndMessaging::{GetPropW, HHOOK, SetWindowsHookExW, WH_CALLWNDPROC},
    },
    core::{PCWSTR, w},
};
use windows_core::Owned;

use crate::{
    error::{Result, ResultLogExt},
    system_modules::system_tray::application::windows::util::Util,
    utils::{constants::SEELEN_COMMON, lock_free::TracedMutex},
    windows_api::WindowsApi,
};

/// Wait after hooking a new taskbar before asking the apps for their icons again, so the new
/// tray is ready to take them.
const REFRESH_AFTER_REHOOK: Duration = Duration::from_secs(3);

// ============================================================================
// DLL Function Types
// ============================================================================

/// Type for the GetMsgProc hook procedure exported by the DLL
type GetMsgProcFn = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

// ============================================================================
// Hook Loader Implementation
// ============================================================================

// SAFETY: HHOOK is a Windows handle that is safe to share between threads
// even though it contains a raw pointer internally
unsafe impl Send for TrayHookLoader {}
unsafe impl Sync for TrayHookLoader {}

pub struct TrayHookLoader {
    // Drop order matches declaration order: hook is uninstalled before DLL is freed
    hook: TracedMutex<Option<InstalledHook>>,
    call_wnd_proc: GetMsgProcFn,
    dll_handle: Owned<HMODULE>,
}

impl TrayHookLoader {
    /// Creates a new loader, loads the DLL and installs the hook
    /// Events will be sent automatically through AppIpc
    pub fn new() -> Result<Self> {
        let dll_path = Self::get_dll_path()?;
        let dll_handle = Self::load_dll(&dll_path)?;
        let call_wnd_proc = Self::get_proc_address::<GetMsgProcFn>(*dll_handle, "CallWndProc")?;
        let loader = Self {
            hook: TracedMutex::new(None),
            call_wnd_proc,
            dll_handle,
        };

        let shell_tray = WindowsApi::find_window(None, None, None, Some("Shell_TrayWnd"))?;
        loader.hook_tray_window(shell_tray)?;
        log::info!("Tray hook DLL loaded and installed successfully");

        Util::refresh_tray_icons().log_error();
        Util::refresh_taskbar_buttons().log_error();
        Ok(loader)
    }

    /// Moves the hook to a new `Shell_TrayWnd`. The hook lives on the thread of the tray window,
    /// so it dies with Explorer: once the shell restarts, nothing would reach us anymore.
    ///
    /// Called when the window is created, before Explorer broadcasts `TaskbarCreated`, so the
    /// icons the apps add again are seen. The icons are asked again a bit later anyway, in case
    /// the broadcast came first. Does nothing if the window is already the hooked one.
    pub fn rehook(&self, shell_tray: HWND) {
        match self.hook_tray_window(shell_tray) {
            Ok(true) => {
                log::info!("Shell restarted: tray hook installed on the new taskbar");
                std::thread::sleep(REFRESH_AFTER_REHOOK);
                Util::refresh_tray_icons().log_error();
            }
            Ok(false) => {}
            Err(err) => log::error!("Failed to hook the new taskbar: {err:?}"),
        }
    }

    /// Installs the hook on the thread of `shell_tray`, replacing the previous one. Returns
    /// false when that window was already hooked.
    fn hook_tray_window(&self, shell_tray: HWND) -> Result<bool> {
        let (_pid, thread_id) = WindowsApi::window_thread_process_id(shell_tray);
        let window = shell_tray.0 as isize;
        let mut hook = self.hook.lock();
        if hook
            .as_ref()
            .is_some_and(|h| h.window == window && h.thread_id == thread_id)
        {
            return Ok(false);
        }

        Self::log_taskband_info(shell_tray, thread_id);
        let handle = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROC,
                Some(self.call_wnd_proc),
                Some((*self.dll_handle).into()),
                thread_id, // 0 = global hook for all threads
            )
            .map_err(|e| format!("Failed to install hook: {:?}", e))?
        };
        // the old hook is removed here (its thread is usually gone already)
        *hook = Some(InstalledHook {
            _handle: unsafe { Owned::new(handle) },
            window,
            thread_id,
        });
        Ok(true)
    }

    /// Diagnostic: the hook is only installed on the `Shell_TrayWnd` thread, so `ITaskbarList3`
    /// messages sent to the taskband are only captured if both windows share the same thread.
    fn log_taskband_info(shell_tray: HWND, tray_thread_id: u32) {
        let taskband = HWND(unsafe { GetPropW(shell_tray, w!("TaskbandHWND")) }.0);
        if taskband.is_invalid() {
            log::warn!("TaskbandHWND prop not found on Shell_TrayWnd");
            return;
        }
        let (_pid, taskband_thread_id) = WindowsApi::window_thread_process_id(taskband);
        log::info!(
            "TaskbandHWND: {:?}, class: {:?}, same thread as Shell_TrayWnd: {}",
            taskband,
            WindowsApi::get_class(taskband),
            taskband_thread_id == tray_thread_id
        );
    }

    /// Gets the DLL path, copying it to SEELEN_COMMON temp directory to avoid
    /// permission issues with MSIX installations (WindowsApps folder is restricted)
    fn get_dll_path() -> Result<PathBuf> {
        let exe_path = std::env::current_exe()?;
        let exe_dir = exe_path
            .parent()
            .ok_or("Failed to get executable directory")?;

        // The DLL should be in the same directory as the executable
        let source_dll_path = exe_dir.join("sluhk.dll");
        if !source_dll_path.exists() {
            return Err(format!("DLL not found at: {}", source_dll_path.display()).into());
        }

        // Copy to temp directory to ensure accessibility for hooks
        // (MSIX installations in WindowsApps have restricted permissions)
        let temp_dir = SEELEN_COMMON.app_temp_dir();
        std::fs::create_dir_all(temp_dir)?;
        let target_dll_path = temp_dir.join("sluhk.dll");

        // Use read & write instead of copy to avoid encryption issues on MSIX/APPX
        // when copying across different volumes (e.g., S: to C:)
        let content = std::fs::read(&source_dll_path)?;
        std::fs::write(&target_dll_path, content)?;
        log::info!(
            "Tray hook DLL copied from {} to {}",
            source_dll_path.display(),
            target_dll_path.display()
        );

        Ok(target_dll_path)
    }

    /// Loads the DLL into memory
    fn load_dll(path: &Path) -> Result<Owned<HMODULE>> {
        let path_wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let handle = LoadLibraryW(PCWSTR(path_wide.as_ptr()))?;
            Ok(Owned::new(handle))
        }
    }

    /// Gets the address of an exported function
    fn get_proc_address<F>(dll_handle: HMODULE, name: &str) -> Result<F> {
        let name_cstr = std::ffi::CString::new(name)
            .map_err(|e| format!("Invalid function name '{}': {}", name, e))?;

        unsafe {
            let proc_addr =
                GetProcAddress(dll_handle, windows::core::PCSTR(name_cstr.as_ptr() as _));

            match proc_addr {
                Some(addr) => Ok(std::mem::transmute_copy(&addr)),
                None => Err(format!("Failed to get proc address for: {}", name).into()),
            }
        }
    }
}

impl Drop for TrayHookLoader {
    fn drop(&mut self) {
        // Owned<HHOOK> calls UnhookWindowsHookEx, Owned<HMODULE> calls FreeLibrary automatically.
        // Fields drop in declaration order: hook first, then dll_handle.
        log::info!("Tray hook unloaded");
    }
}

/// The hook installed on the thread of a `Shell_TrayWnd`.
struct InstalledHook {
    _handle: Owned<HHOOK>,
    /// Address of the hooked `Shell_TrayWnd`.
    window: isize,
    thread_id: u32,
}
