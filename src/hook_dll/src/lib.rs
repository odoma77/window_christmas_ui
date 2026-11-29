use std::time::{Duration, Instant};

use slu_ipc::{
    AppIpc, IPC,
    common::{END_OF_TRANSMISSION_BLOCK, IPC_TIMEOUT},
    messages::{AppMessage, IconEventData, Win32TaskbarButtonEvent, Win32TrayEvent},
};
use windows::Win32::{
    Foundation::{
        ERROR_IO_PENDING, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, LPARAM,
        LRESULT, WAIT_OBJECT_0, WPARAM,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, ReadFile, WriteFile,
    },
    System::{
        DataExchange::COPYDATASTRUCT,
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::WaitNamedPipeW,
        Threading::{CreateEventW, ResetEvent, WaitForSingleObject},
    },
    UI::{
        Shell::{
            NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_STATE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NIM_SETVERSION, NIS_HIDDEN, NIS_SHAREDICON, NOTIFY_ICON_DATA_FLAGS,
            NOTIFY_ICON_INFOTIP_FLAGS, NOTIFY_ICON_MESSAGE, NOTIFY_ICON_STATE, NOTIFYICONDATAW_0,
            SHLockShared, SHUnlockShared,
        },
        WindowsAndMessaging::{
            CWPSTRUCT, CallNextHookEx, GetClassNameW, GetWindowThreadProcessId, WM_COPYDATA,
            WM_USER,
        },
    },
};
use windows_core::{GUID, Owned, PCWSTR};

// ============================================================================
// Constants
// ============================================================================

/// Receives `Shell_NotifyIcon` calls (tray icons) via `WM_COPYDATA`.
const TRAY_CLASS: &str = "Shell_TrayWnd";
/// Window stored in the `TaskbandHWND` prop of `Shell_TrayWnd`, receives `ITaskbarList3` calls.
const TASKBAND_CLASS: &str = "MSTaskSwWClass";

// Undocumented taskband messages sent by `ITaskbarList3`, reference:
// https://github.com/cairoshell/ManagedShell/blob/master/src/ManagedShell.WindowsTasks/TasksService.cs
/// wParam: target window, lParam: HICON (null = overlay removed)
const TBM_SET_OVERLAY_ICON: u32 = WM_USER + 79;
/// wParam: target window, lParam: shared memory handle (`SHAllocShared`) with the description string
const TBM_SET_OVERLAY_DESCRIPTION: u32 = WM_USER + 85;

// ============================================================================
// Native Windows Structures
// ============================================================================

/// Tray message sent to `Shell_TrayWnd`
#[repr(C)]
struct ShellTrayMessage {
    magic_number: i32,
    message_type: u32,
    icon_data: NotifyIconData,
}

/// Contains the data for a system tray icon.
/// https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw
/// in the windows crate NOTIFYICONDATAW use raw pointers that are 64-bit on 64-bit systems but this
/// need always be 32-bit, so we use a self-defined struct.
#[repr(C)]
#[derive(Clone, Copy)]
struct NotifyIconData {
    callback_size: u32,
    window_handle: u32,
    uid: u32,
    flags: NOTIFY_ICON_DATA_FLAGS,
    callback_message: u32,
    icon_handle: u32,
    tooltip: [u16; 128],
    state: NOTIFY_ICON_STATE,
    state_mask: NOTIFY_ICON_STATE,
    size_info: [u16; 256],
    anonymous: NOTIFYICONDATAW_0,
    info_title: [u16; 64],
    info_flags: NOTIFY_ICON_INFOTIP_FLAGS,
    guid_item: GUID,
    balloon_icon_handle: u32,
}

impl From<NotifyIconData> for IconEventData {
    fn from(icon_data: NotifyIconData) -> Self {
        let icon_handle = if icon_data.flags.contains(NIF_ICON) && icon_data.icon_handle != 0 {
            Some(icon_data.icon_handle as isize)
        } else {
            None
        };

        let guid = if icon_data.flags.contains(NIF_GUID) && icon_data.guid_item != GUID::default() {
            Some(uuid::Uuid::from_u128(icon_data.guid_item.to_u128()))
        } else {
            None
        };

        let tooltip = if icon_data.flags.contains(NIF_TIP) {
            let tooltip_len = icon_data.tooltip.iter().position(|&c| c == 0).unwrap_or(0);
            let tooltip_str = String::from_utf16_lossy(&icon_data.tooltip[..tooltip_len])
                .replace('\r', "")
                .to_string();
            (!tooltip_str.is_empty()).then_some(tooltip_str)
        } else {
            None
        };

        let (window_handle, uid) = if icon_data.window_handle != 0 {
            (Some(icon_data.window_handle as isize), Some(icon_data.uid))
        } else {
            (None, None)
        };

        let callback_message = if icon_data.flags.contains(NIF_MESSAGE) {
            Some(icon_data.callback_message)
        } else {
            None
        };

        let version = if unsafe { icon_data.anonymous.uVersion } > 0
            && unsafe { icon_data.anonymous.uVersion } <= 4
        {
            Some(unsafe { icon_data.anonymous.uVersion })
        } else {
            None
        };

        // Only the state bits included in the mask are applied.
        let state_bit = |bit: NOTIFY_ICON_STATE| {
            (icon_data.flags.contains(NIF_STATE) && icon_data.state_mask.contains(bit))
                .then(|| icon_data.state.contains(bit))
        };
        let is_visible = state_bit(NIS_HIDDEN).map(|hidden| !hidden);
        let shared_icon = state_bit(NIS_SHAREDICON);

        IconEventData {
            uid,
            window_handle,
            guid,
            tooltip,
            icon_handle,
            callback_message,
            version,
            is_visible,
            shared_icon,
        }
    }
}

fn get_window_class(hwnd: HWND) -> String {
    let mut text: [u16; 512] = [0; 512];
    let len = unsafe { GetClassNameW(hwnd, &mut text) };
    let length = usize::try_from(len).unwrap_or(0);
    String::from_utf16_lossy(&text[..length])
}

// ============================================================================
// Hook Implementation
// ============================================================================

/// https://learn.microsoft.com/en-us/windows/win32/winmsg/about-hooks
/// https://learn.microsoft.com/en-us/windows/win32/winmsg/callwndproc
///
/// # Safety
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CallWndProc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let next = || CallNextHookEx(None, code, wparam, lparam);
        if code < 0 {
            return next();
        }

        let Some(msg) = (lparam.0 as *const CWPSTRUCT).as_ref() else {
            return next();
        };

        // filter by message first to avoid querying the class name on every message
        if !matches!(
            msg.message,
            WM_COPYDATA | TBM_SET_OVERLAY_ICON | TBM_SET_OVERLAY_DESCRIPTION
        ) {
            return next();
        }

        // Send debug message for all messages received
        /* let debug_msg = format!(
            "CallWndProc - code: {}, hwnd: {:?}, message: 0x{:X}, wparam: {:?}, lparam: {:?}",
            code, msg.hwnd, msg.message, msg.wParam, msg.lParam
        );
        let _ = AppIpc::send_sync(&AppMessage::Debug(debug_msg)); */

        match get_window_class(msg.hwnd).as_str() {
            TRAY_CLASS => {
                if let Some(event) = process_tray_message(msg) {
                    send_via_ipc(AppMessage::TrayChanged(event));
                }
            }
            TASKBAND_CLASS => {
                if let Some(event) = process_taskband_message(msg) {
                    send_via_ipc(AppMessage::TaskbarButtonChanged(event));
                }
            }
            _ => {}
        }

        next()
    }
}

/// Processes a tray message and returns an event if relevant
unsafe fn process_tray_message(msg: &CWPSTRUCT) -> Option<Win32TrayEvent> {
    unsafe {
        if msg.message != WM_COPYDATA {
            return None;
        }

        let copy_data = (msg.lParam.0 as *const COPYDATASTRUCT).as_ref()?;

        // Type 1 is the tray icon message
        if copy_data.dwData != 1 || copy_data.lpData.is_null() {
            return None;
        }

        // Any process can send WM_COPYDATA to the tray window, never read past the received
        // buffer as this runs inside explorer.exe.
        if (copy_data.cbData as usize) < size_of::<ShellTrayMessage>() {
            return None;
        }

        let tray_message = &*copy_data.lpData.cast::<ShellTrayMessage>();
        let icon_data: IconEventData = tray_message.icon_data.into();

        match NOTIFY_ICON_MESSAGE(tray_message.message_type) {
            NIM_ADD => Some(Win32TrayEvent::IconAdd { data: icon_data }),
            NIM_MODIFY | NIM_SETVERSION => Some(Win32TrayEvent::IconUpdate { data: icon_data }),
            NIM_DELETE => Some(Win32TrayEvent::IconRemove { data: icon_data }),
            _ => None,
        }
    }
}

/// Processes an `ITaskbarList3` message sent to the taskband and returns an event if relevant.
///
/// The description must be read here: the sender is blocked in `SendMessage` while the hook runs,
/// but it is free to release the shared memory as soon as the call returns.
unsafe fn process_taskband_message(msg: &CWPSTRUCT) -> Option<Win32TaskbarButtonEvent> {
    unsafe {
        let hwnd = msg.wParam.0 as isize;
        match msg.message {
            TBM_SET_OVERLAY_ICON => Some(Win32TaskbarButtonEvent::OverlayIconChanged {
                hwnd,
                icon_handle: (msg.lParam.0 != 0).then_some(msg.lParam.0),
            }),
            TBM_SET_OVERLAY_DESCRIPTION => {
                Some(Win32TaskbarButtonEvent::OverlayDescriptionChanged {
                    hwnd,
                    description: read_shared_string(HWND(hwnd as _), msg.lParam),
                })
            }
            _ => None,
        }
    }
}

/// Reads a string allocated via `SHAllocShared` by the process owning `owner`.
unsafe fn read_shared_string(owner: HWND, lparam: LPARAM) -> Option<String> {
    unsafe {
        if lparam.0 == 0 {
            return None;
        }

        let mut process_id = 0;
        GetWindowThreadProcessId(owner, Some(&mut process_id));
        if process_id == 0 {
            return None;
        }

        // SHLockShared duplicates the handle without closing the source, so explorer can still read it
        let ptr = SHLockShared(HANDLE(lparam.0 as _), process_id);
        if ptr.is_null() {
            return None;
        }
        let text = PCWSTR(ptr as _).to_string().ok();
        let _ = SHUnlockShared(ptr);
        text.filter(|t| !t.is_empty())
    }
}

// ============================================================================
// IPC Implementation
// ============================================================================

/// Sends a message through the IPC channel to the main process.
///
/// This runs inside explorer.exe, which keeps the DLL only while the hook is installed: when
/// Seelen quits (or restarts), the DLL is unloaded but threads it started keep running there,
/// and the next time one of them wakes up explorer crashes executing the unloaded code (seen
/// twice in explorer crash dumps: threads of `interprocess`'s linger pool, created when a send
/// timed out while Seelen was restarting). So the exchange is done here with plain Win32 calls
/// on the calling thread only: no helper threads, overlapped I/O with a deadline instead.
fn send_via_ipc(message: AppMessage) {
    // If it fails, we simply ignore it (we don't want to crash the hook)
    let Ok(mut request) = message.to_bytes() else {
        return;
    };
    request.push(END_OF_TRANSMISSION_BLOCK);
    let _ = unsafe { pipe_exchange(&AppIpc::path(), &request, IPC_TIMEOUT) };
}

/// Writes `request` to the named pipe at `path` and reads the reply up to the end-of-transmission
/// byte, giving up once `timeout` has passed.
unsafe fn pipe_exchange(path: &str, request: &[u8], timeout: Duration) -> windows_core::Result<()> {
    unsafe {
        let deadline = Instant::now() + timeout;
        let name: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let pipe = loop {
            match CreateFileW(
                PCWSTR(name.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            ) {
                Ok(handle) => break Owned::new(handle),
                Err(err) if err.code() == ERROR_PIPE_BUSY.to_hresult() => {
                    let left = millis_left(deadline)?;
                    let _ = WaitNamedPipeW(PCWSTR(name.as_ptr()), left);
                }
                Err(err) => return Err(err),
            }
        };
        let event = Owned::new(CreateEventW(None, true, false, PCWSTR::null())?);

        let mut sent = 0;
        while sent < request.len() {
            let chunk = &request[sent..];
            sent += overlapped_io(*pipe, *event, deadline, |ov| {
                WriteFile(*pipe, Some(chunk), None, Some(ov))
            })?;
        }

        let mut reply = [0u8; 256];
        loop {
            let read = overlapped_io(*pipe, *event, deadline, |ov| {
                ReadFile(*pipe, Some(&mut reply), None, Some(ov))
            })?;
            if read == 0 || reply[..read].contains(&END_OF_TRANSMISSION_BLOCK) {
                return Ok(());
            }
        }
    }
}

/// Starts one overlapped read or write and waits for it until `deadline`; on timeout the
/// operation is cancelled and awaited, so the `OVERLAPPED` on this stack is never used afterwards.
unsafe fn overlapped_io(
    pipe: HANDLE,
    event: HANDLE,
    deadline: Instant,
    start: impl FnOnce(*mut OVERLAPPED) -> windows_core::Result<()>,
) -> windows_core::Result<usize> {
    unsafe {
        ResetEvent(event)?;
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        if let Err(err) = start(&mut ov) {
            if err.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(err);
            }
            let left = millis_left(deadline).unwrap_or(0);
            if WaitForSingleObject(event, left) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(pipe, Some(&ov));
                let mut ignored = 0;
                let _ = GetOverlappedResult(pipe, &ov, &mut ignored, true);
                return Err(windows_core::Error::from_hresult(
                    windows::Win32::Foundation::ERROR_TIMEOUT.to_hresult(),
                ));
            }
        }
        let mut transferred = 0;
        GetOverlappedResult(pipe, &ov, &mut transferred, false)?;
        Ok(transferred as usize)
    }
}

/// Milliseconds until `deadline`, or a timeout error once it has passed.
fn millis_left(deadline: Instant) -> windows_core::Result<u32> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(windows_core::Error::from_hresult(
            windows::Win32::Foundation::ERROR_TIMEOUT.to_hresult(),
        ));
    }
    Ok(left.as_millis().max(1) as u32)
}

// ============================================================================
// DLL Entry Point
// ============================================================================

/// DLL entry point
/// This is called when the DLL is loaded/unloaded in any process
///
/// # Safety
#[unsafe(no_mangle)]
#[allow(non_snake_case)]
pub extern "system" fn DllMain(
    _hinst_dll: windows::Win32::Foundation::HINSTANCE,
    _fdw_reason: u32,
    _lpv_reserved: *const std::ffi::c_void,
) -> bool {
    // No special initialization needed
    // The hook will be installed by the main process
    true
}
