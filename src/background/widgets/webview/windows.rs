use std::sync::{
    LazyLock,
    atomic::{AtomicU32, Ordering},
};

use seelen_core::{
    Rect,
    system_state::{AppBarEdge, ZOrder},
};
use slu_utils::windows::AppBarData;
use tauri::Manager;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
            GW_HWNDNEXT, GetMessageW, GetTopWindow, GetWindow, MSG, MSGFLT_ALLOW, RegisterClassW,
            RegisterWindowMessageW, SWP_ASYNCWINDOWPOS, WINDOW_EX_STYLE, WNDCLASSW,
            WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
    core::w,
};

use crate::{
    app::get_app_handle,
    error::{Result, ResultLogExt},
    platform::{
        hook::{HookManager, WindowEvent},
        window::Window,
    },
    utils::{lock_free::TracedMutex, spawn_named_thread},
    windows_api::WindowsApi,
};

const WINUI_WINDOW_CLASS: &str = "WinUIDesktopWin32WindowClass";

/// Windows registered as app bars (`ABM_NEW`) and the area each reserves: to avoid registering
/// them twice, and to register them again when the shell restarts.
static REGISTERED_BARS: LazyLock<TracedMutex<Vec<RegisteredBar>>> =
    LazyLock::new(|| TracedMutex::new(Vec::new()));
/// The `TaskbarCreated` message, broadcast by the shell when it (re)starts.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Workaround for microsoft/microsoft-ui-xaml#9990 (Seelen UI #2020).
///
/// Since Windows App SDK 1.6, creating a WinUI 3 window (`WinUIDesktopWin32WindowClass`, e.g.
/// WhatsApp) corrupts the z-order of every always-on-top window of any process: they keep
/// `WS_EX_TOPMOST` but end up below normal windows until they are activated again. Per the
/// WinUI team, it comes from WinUI attaching its `DesktopWindowXamlSource` to the host window
/// during `WM_NCCREATE` instead of `WM_CREATE`. The fix is on its way upstream, but each affected
/// app has to ship the updated runtime.
///
/// The z-order only breaks on the creation of a WinUI 3 window, so on each one this re-asserts
/// topmost on all our visible topmost widgets, keeping their relative order. No detection is done:
/// at creation time the WinUI window is still hidden, so a "normal window above a topmost one"
/// check would miss it.
pub fn start_topmost_guard() {
    HookManager::subscribe(|(event, origin)| {
        if event == WindowEvent::Created && origin.class() == WINUI_WINDOW_CLASS {
            restore_broken_topmost();
        }
    });
}

fn restore_broken_topmost() {
    let mut pending: Vec<HWND> = get_app_handle()
        .webview_windows()
        .values()
        .filter_map(|webview| hwnd(webview).ok())
        .filter(|hwnd| {
            let window = Window::from(*hwnd);
            window.is_visible() && window.is_always_on_top()
        })
        .collect();

    if pending.is_empty() {
        return;
    }

    // Single walk of the z-order from top to bottom, until all our topmost widgets are found.
    let mut ordered = Vec::with_capacity(pending.len());
    let mut current = unsafe { GetTopWindow(None) }.ok();
    while let Some(hwnd) = current {
        if hwnd.is_invalid() {
            break;
        }

        if let Some(idx) = pending.iter().position(|w| *w == hwnd) {
            pending.swap_remove(idx);
            ordered.push(hwnd);
            if pending.is_empty() {
                break;
            }
        }

        current = unsafe { GetWindow(hwnd, GW_HWNDNEXT) }.ok();
    }

    log::debug!("WinUI 3 window created, restoring the topmost widgets");
    // bottom to top, so the originally highest one ends on top again
    for hwnd in ordered.into_iter().rev() {
        Window::from(hwnd).set_z_order(ZOrder::TopMost).log_error();
    }
}

pub fn native_window(webview: &tauri::WebviewWindow) -> Result<Window> {
    Ok(Window::from(hwnd(webview)?))
}

pub fn set_owner<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
    builder: tauri::WebviewWindowBuilder<'a, R, M>,
    owner: &Window,
) -> tauri::WebviewWindowBuilder<'a, R, M> {
    // SAFETY: HWND in windows 0.61 (tauri) and 0.62 (ours) share the same memory layout
    #[allow(clippy::missing_transmute_annotations)]
    builder.owner_raw(unsafe { std::mem::transmute(owner.handle()) })
}

pub fn disable_system_transitions(webview: &tauri::WebviewWindow) -> Result<()> {
    WindowsApi::set_system_transitions_disabled(hwnd(webview)?, true)
}

pub fn set_position(webview: &tauri::WebviewWindow, rect: &Rect) -> Result<()> {
    let hwnd = hwnd(webview)?;
    let rect = to_win32_rect(rect);

    // pre set position for resize in case of multiples dpi
    WindowsApi::move_window(hwnd, &rect)?;
    WindowsApi::set_position(hwnd, None, &rect, SWP_ASYNCWINDOWPOS)?;
    // ensure child windows are redrawn
    unsafe {
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN | RDW_FRAME | RDW_ERASE,
        );
    }
    Ok(())
}

pub fn register_app_bar(
    webview: &tauri::WebviewWindow,
    rect: &Rect,
    edge: AppBarEdge,
) -> Result<()> {
    let bar = RegisteredBar {
        hwnd: hwnd(webview)?.0 as isize,
        rect: to_win32_rect(rect),
        edge: to_native_edge(edge),
    };
    let app_bar = bar.data();

    let mut registered = REGISTERED_BARS.lock();
    match registered.iter_mut().find(|known| known.hwnd == bar.hwnd) {
        Some(known) => *known = bar,
        None => {
            if !app_bar.register() {
                return Err("Failed to register App Bar".into());
            }
            registered.push(bar);
        }
    }
    app_bar.set_pos();
    Ok(())
}

pub fn unregister_app_bar(webview: &tauri::WebviewWindow) -> Result<()> {
    let app_bar = AppBarData::from_handle(hwnd(webview)?);
    let addr = app_bar.hwnd().0 as isize;
    let mut registered = REGISTERED_BARS.lock();
    app_bar.remove();
    registered.retain(|bar| bar.hwnd != addr);
    Ok(())
}

/// Unregisters the webview's app bar, if it is one, before its window goes away. A destroyed app
/// bar that was never removed makes the shell drop the area reserved by the next one (seen when
/// the toolbar webview is recreated: maximized windows went under the new toolbar).
pub fn release_app_bar(webview: &tauri::WebviewWindow) -> Result<()> {
    let addr = hwnd(webview)?.0 as isize;
    let is_registered = REGISTERED_BARS.lock().iter().any(|bar| bar.hwnd == addr);
    if is_registered {
        unregister_app_bar(webview)?;
    }
    Ok(())
}

/// The shell forgets every app bar when it restarts (e.g. after an Explorer crash): the work
/// area then covers the whole screen and maximized windows go under the toolbar. This listens
/// for `TaskbarCreated` on a hidden top-level window (message-only windows don't get broadcasts)
/// and registers the known app bars again.
pub fn start_app_bar_guard() {
    spawn_named_thread("App Bar Guard", || {
        if let Err(err) = run_app_bar_guard() {
            log::error!("App bar guard stopped: {err:?}");
        }
    });
}

fn run_app_bar_guard() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("SeelenAppBarGuard");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(app_bar_guard_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let message = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR_CREATED.store(message, Ordering::Release);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            class,
            w!("Seelen App Bar Guard"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // let the broadcast through when we run elevated and Explorer doesn't
        ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, None).log_error();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

extern "system" fn app_bar_guard_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_created = TASKBAR_CREATED.load(Ordering::Acquire);
    if taskbar_created != 0 && msg == taskbar_created {
        restore_app_bars();
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Registers the known app bars again and reserves their areas. A bar the shell still knows
/// (e.g. a `TaskbarCreated` sent by another app) just gets its area again.
fn restore_app_bars() {
    // copied out: the shell calls below must not run under the lock
    let bars = REGISTERED_BARS.lock().clone();
    if bars.is_empty() {
        return;
    }
    log::info!(
        "Shell restarted: reserving the area of {} app bar(s) again",
        bars.len()
    );
    for bar in bars {
        let app_bar = bar.data();
        app_bar.register();
        app_bar.set_pos();
    }
}

/// An app bar we registered: its window and the area it reserves.
#[derive(Debug, Clone, Copy)]
struct RegisteredBar {
    hwnd: isize,
    rect: RECT,
    edge: slu_utils::windows::AppBarEdge,
}

impl RegisteredBar {
    fn data(&self) -> AppBarData {
        AppBarData::from_handle(HWND(self.hwnd as *mut core::ffi::c_void))
            .with_rect(self.rect)
            .with_edge(self.edge)
    }
}

/// Makes the webview render 1 CSS px = 1 physical px (`devicePixelRatio` = 1) on every monitor.
///
/// By default WebView2 tracks the monitor DPI itself (`ShouldDetectMonitorScaleChanges`) and
/// updates its `RasterizationScale` asynchronously after the window crosses monitors, so any
/// zoom-based compensation done from the webview races against it (and against `WM_DPICHANGED`
/// not being delivered to hidden windows). Taking ownership of the scale and pinning it to 1.0
/// removes the race entirely: the scale never changes again, whatever monitor the window is on.
pub fn lock_rasterization_scale_to_one(webview: &tauri::WebviewWindow) -> Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller3;
    use windows_core::Interface;

    webview.with_webview(|platform_webview| {
        let controller = platform_webview.controller();
        let result = (|| unsafe {
            // reset any zoom compensation applied before (zoom persists across reloads)
            controller.SetZoomFactor(1.0)?;
            let controller = controller.cast::<ICoreWebView2Controller3>()?;
            controller.SetShouldDetectMonitorScaleChanges(false)?;
            controller.SetRasterizationScale(1.0)
        })();

        if let Err(err) = result {
            log::error!("Failed to lock webview rasterization scale: {err:?}");
        }
    })?;
    Ok(())
}

/// Forces the WebView2 renderer to react as if the OS was under memory pressure,
/// via the same CDP call DevTools issues internally. Unlike `window.gc()`, this
/// actually makes V8/Blink release freed pages back to the OS, because real pressure
/// almost never reaches an individual background widget when the system overall has
/// plenty of RAM free.
pub fn simulate_memory_pressure(webview: &tauri::WebviewWindow) {
    if webview.is_focused().unwrap_or(false) {
        return;
    }

    webview
        .with_webview(|platform_webview| {
            let controller = platform_webview.controller();
            let core_webview = match unsafe { controller.CoreWebView2() } {
                Ok(core_webview) => core_webview,
                Err(err) => {
                    log::warn!("Failed to get ICoreWebView2 for memory pressure simulation: {err}");
                    return;
                }
            };

            // Can't use our own `WindowsString` here: webview2-com pins its own `windows`
            // crate version (0.61) which is semver-incompatible with the one this project
            // depends on directly (0.62.2), so their `PCWSTR` types don't unify. Must go
            // through webview2-com's own string helper, built against its own `windows`.
            let result =
                webview2_com::CallDevToolsProtocolMethodCompletedHandler::wait_for_async_operation(
                    Box::new(move |handler| unsafe {
                        let method = webview2_com::CoTaskMemPWSTR::from(
                            "Memory.simulatePressureNotification",
                        );
                        let params = webview2_com::CoTaskMemPWSTR::from(r#"{"level":"critical"}"#);
                        core_webview
                            .CallDevToolsProtocolMethod(
                                *method.as_ref().as_pcwstr(),
                                *params.as_ref().as_pcwstr(),
                                &handler,
                            )
                            .map_err(webview2_com::Error::WindowsError)
                    }),
                    Box::new(|error_code, _result| error_code),
                );

            if let Err(err) = result {
                log::warn!("Memory.simulatePressureNotification failed: {err:?}");
            }
        })
        .log_error();
}

/// Calls `on_exit` (on the UI thread) when the WebView2 browser process behind the webview ends
/// unexpectedly, e.g. killed by a third-party "game booster". The webview is closed for good then:
/// reloading it fails, only a new webview recovers.
///
/// The handler lives as long as the webview, so its token is not kept: the webview drops it when
/// it is destroyed.
pub fn on_browser_process_exited<F>(webview: &tauri::WebviewWindow, on_exit: F) -> Result<()>
where
    F: Fn() + Send + 'static,
{
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PROCESS_FAILED_KIND,
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        },
        ProcessFailedEventHandler,
    };

    webview.with_webview(move |platform_webview| {
        let controller = platform_webview.controller();
        let result = (|| unsafe {
            let core_webview = controller.CoreWebView2()?;
            let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                    on_exit();
                }
                Ok(())
            }));
            let mut token = 0i64;
            core_webview.add_ProcessFailed(&handler, &mut token)
        })();

        if let Err(err) = result {
            log::error!("Failed to watch the webview browser process: {err:?}");
        }
    })?;
    Ok(())
}

// SAFETY: HWND in windows 0.61 (tauri) and 0.62 (ours) share the same memory layout
fn hwnd(webview: &tauri::WebviewWindow) -> Result<HWND> {
    Ok(HWND(webview.hwnd()?.0))
}

fn to_native_edge(edge: AppBarEdge) -> slu_utils::windows::AppBarEdge {
    use slu_utils::windows::AppBarEdge as Native;
    match edge {
        AppBarEdge::Left => Native::Left,
        AppBarEdge::Top => Native::Top,
        AppBarEdge::Right => Native::Right,
        AppBarEdge::Bottom => Native::Bottom,
    }
}

fn to_win32_rect(rect: &Rect) -> RECT {
    RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}
