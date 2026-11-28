//! Snow thread: owns the overlay window, the tray icon, the window hooks and the visual tree.
//!
//! - Falling flakes are compositor animations (no work here per frame).
//! - Piles are redrawn a few times a second while they grow, and moved with their window as
//!   soon as a window event arrives.
//! - Falling chunks (snow shaken off a window that went away) run on a frame timer that only
//!   exists while chunks are in the air.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicIsize, AtomicU32, Ordering},
    thread::JoinHandle,
    time::Instant,
};

use seelen_core::state::SnowSettings;
use windows::{
    Foundation::{Size, TimeSpan},
    Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat},
    UI::Composition::*,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{
                    D2D_RECT_F, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
                    D2D1_GRADIENT_STOP,
                },
                D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
                D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRIMITIVE_BLEND_COPY,
                D2D1_PRIMITIVE_BLEND_SOURCE_OVER, D2D1_QUADRATIC_BEZIER_SEGMENT,
                D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, ID2D1DeviceContext, ID2D1GeometrySink,
                ID2D1RenderTarget,
            },
            Dwm::{
                DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_WINDOW_CORNER_PREFERENCE,
                DWMWCP_DONOTROUND, DwmGetWindowAttribute, DwmSetWindowAttribute,
            },
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection,
                DIB_RGB_COLORS, DeleteObject,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::GetCurrentProcessId,
            WinRT::{
                Composition::{ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop},
                CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
                DispatcherQueueOptions, RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
            },
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCWSTR, w},
};
use windows_numerics::{Vector2, Vector3};

use super::{
    DOCK_PILE_DIP, LUMP_DIP, Snowfall, WINDOW_PILE_DIP, flakes, grain_dip,
    pile::{Chunk, Pile, Rng, corner_drop, shed_fraction},
    snowflake_pixels,
    texture::{Drip, Texture},
    update_settings,
};
use crate::{
    error::{Result, ResultLogExt},
    platform::monitor::Monitor,
    state::FULL_STATE,
    utils::spawn_named_thread,
    widgets::{native_glass::windows_icons::Graphics, native_weg},
};

mod play;
mod plow;

const WM_SNOW_REFRESH: u32 = WM_APP + 1;
const WM_SNOW_QUIT: u32 = WM_APP + 2;
/// Something happened to a window (moved, shown, hidden, closed, minimized, focused).
const WM_SNOW_WINDOWS: u32 = WM_APP + 3;
/// Tray icon callback (`lparam` = the mouse message).
const WM_SNOW_TRAY: u32 = WM_APP + 4;
/// The shell's tray restarted: add the icon again.
const WM_SNOW_TRAY_AGAIN: u32 = WM_APP + 5;

/// Piles grow, the dock is checked and the windows are looked at again (safety net).
const TICK_TIMER: usize = 1;
const TICK_MS: u32 = 150;
/// Falling chunks move; only armed while there are some.
const FRAME_TIMER: usize = 2;
const FRAME_MS: u32 = 15;
/// Full window pass every this many ticks even without events (about 1 s).
const SYNC_EVERY_TICKS: u32 = 7;

/// Menu commands.
const CMD_PAUSE: usize = 1;
const CMD_LIGHT: usize = 2;
const CMD_NORMAL: usize = 3;
const CMD_HEAVY: usize = 4;
const CMD_ON_WINDOWS: usize = 5;
const CMD_CLEAR: usize = 6;
const CMD_QUIT: usize = 7;
const CMD_SNOWMAN: usize = 8;
const CMD_CLEAR_SNOWMEN: usize = 9;
const CMD_PLOW: usize = 10;
const CMD_HELP: usize = 11;

/// Key of the dock pile (window piles use their HWND).
const DOCK_KEY: isize = -1;
/// Windows narrower or lower than this (DIP) get no snow.
const MIN_WINDOW_DIP: (f32, f32) = (160.0, 60.0);
/// Falling clumps (a closed window's snow): heavy, barely slowed by the air.
const CLUMP_GRAVITY_DIP: f32 = 1800.0;
const CLUMP_DRAG: f32 = 0.3;
/// Powder (snow blown off a moving window): falls the moment its support moves away, a little
/// slowed and stirred by the air.
const POWDER_GRAVITY_DIP: f32 = 1800.0;
const POWDER_DRAG: f32 = 1.5;
const POWDER_FLUTTER_DIP: f32 = 50.0;
/// Snow one grain of powder carries, as the side of a square in DIP.
const POWDER_GRAIN_DIP: f32 = 1.6;
/// Share of the window's speed the powder keeps when it leaves: it was riding the window, so
/// nearly all of it; the air then slows it down.
const CARRIED_WHILE_MOVING: (f32, f32) = (0.8, 1.0);
const CARRIED_WHEN_STOPPED: (f32, f32) = (0.8, 1.0);
/// Step of the flight worked out at launch, and its longest length (s).
const FLIGHT_STEP_S: f32 = 1.0 / 60.0;
const FLIGHT_MAX_S: f32 = 3.0;
/// At most this many grains per window event, and pieces in the air at once.
const POWDER_PER_EVENT: usize = 160;
const MAX_PARTICLES: usize = 2500;
/// How the window's speed is smoothed between events (share of the new reading).
const SPEED_SMOOTHING: f32 = 0.4;
/// A window that has not moved for this long (s) is at rest: the next move starts from 0.
const AT_REST_S: f32 = 0.15;
/// After this long (s) without a move, a still-fast window counts as stopped dead.
const STOPPED_S: f32 = 0.08;
/// Snow slides along a window by this much (DIP) per DIP/s of speed change, at most 2 DIP.
const SLIDE_PER_SPEED_CHANGE: f32 = 0.004;
/// Own windows that get snow like app windows (desktop cards).
const OWN_SNOWY_CLASSES: [&str; 2] = ["SeelenNativeClock", "SeelenNativeAppFolder"];
/// Height above a window and width beside it (DIP) where balls and snowmen standing on it can
/// be, to know which windows in front may hide them.
const BODY_ROOM_DIP: (f32, f32) = (260.0, 80.0);
/// Rounded top corners: Windows 11 app windows, the clock card (DIP), and the app folder tile
/// (part of its side), so the snow follows the outline instead of hanging over the corners.
const WINDOW_CORNER_DIP: f32 = 8.0;
const CLOCK_CORNER_DIP: f32 = 35.0;
const FOLDER_CORNER_RATIO: f32 = 0.22;
const OVERLAY_CLASS: PCWSTR = w!("SeelenSnowOverlay");
const TRAY_CLASS: PCWSTR = w!("SeelenSnowTray");
const FLAKES_CLASS: PCWSTR = w!("SeelenSnowfall");
/// The opened app folder (`native_folder`), shown over its tile.
const FOLDER_PANEL_CLASS: PCWSTR = w!("SeelenNativeAppFolderPanel");

/// Overlay of the running snow, 0 when stopped. Lets any thread wake it without locks.
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn post_refresh() {
    post(WM_SNOW_REFRESH);
}

/// The cursor entered or left a grab zone.
pub fn post_hover() {
    post(play::WM_SNOW_HOVER);
}

fn post(message: u32) {
    let hwnd = OVERLAY_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), message, WPARAM(0), LPARAM(0));
        }
    }
}

pub struct SnowThread {
    hwnd: isize,
    join: Option<JoinHandle<()>>,
}

impl SnowThread {
    pub fn spawn() -> Self {
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<isize>(1);
        let join = spawn_named_thread("Native Snow", move || {
            if let Err(err) = run(ready_tx) {
                log::error!("Native snow thread failed: {err:?}");
            }
            OVERLAY_HWND.store(0, Ordering::Release);
        });
        let hwnd = ready_rx.recv().unwrap_or(0);
        Self {
            hwnd,
            join: Some(join),
        }
    }
}

impl Drop for SnowThread {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                PostMessageW(
                    Some(HWND(self.hwnd as _)),
                    WM_SNOW_QUIT,
                    WPARAM(0),
                    LPARAM(0),
                )
                .log_error();
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run(ready: crossbeam_channel::Sender<isize>) -> Result<()> {
    let _ = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) };
    let _queue = unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })?
    };
    let windows = create_overlay().and_then(|overlay| Ok((overlay, create_tray_window()?)));
    let (hwnd, tray_hwnd) = match windows {
        Ok(pair) => pair,
        Err(err) => {
            let _ = ready.send(0);
            return Err(err);
        }
    };
    OVERLAY_HWND.store(hwnd.0 as isize, Ordering::Release);
    let _ = ready.send(hwnd.0 as isize);

    let mut snow = Snow::new(hwnd, tray_hwnd)?;
    snow.refresh().log_error();
    snow.add_tray();
    let hooks = hook_window_events();
    unsafe {
        SetTimer(Some(hwnd), TICK_TIMER, TICK_MS, None);
    }
    log::info!("Native snow started");

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        match msg.message {
            WM_SNOW_QUIT => break,
            WM_SNOW_REFRESH => {
                drain(hwnd, WM_SNOW_REFRESH);
                snow.refresh().log_error();
            }
            WM_SNOW_WINDOWS => {
                drain(hwnd, WM_SNOW_WINDOWS);
                snow.sync_surfaces().log_error();
            }
            WM_SNOW_TRAY => {
                let event = (msg.lParam.0 & 0xFFFF) as u32;
                if matches!(event, WM_LBUTTONUP | WM_RBUTTONUP | WM_CONTEXTMENU) {
                    snow.show_menu();
                }
            }
            WM_SNOW_TRAY_AGAIN => snow.add_tray(),
            play::WM_SNOW_HOVER => {
                drain(hwnd, play::WM_SNOW_HOVER);
                snow.on_hover();
            }
            play::WM_SNOW_RELEASE => snow.on_release().log_error(),
            WM_LBUTTONDOWN if msg.hwnd == snow.play.grab_hwnd() => snow.on_press().log_error(),
            WM_MOUSEMOVE if msg.hwnd == snow.play.grab_hwnd() => snow.on_drag().log_error(),
            WM_LBUTTONUP if msg.hwnd == snow.play.grab_hwnd() => snow.on_release().log_error(),
            WM_TIMER if msg.hwnd == hwnd && msg.wParam.0 == TICK_TIMER => snow.tick().log_error(),
            WM_TIMER if msg.hwnd == hwnd && msg.wParam.0 == FRAME_TIMER => snow.frame().log_error(),
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
        // Windows hands out WM_TIMER only when the queue is empty, and a dragged window
        // floods it with events: without this the falling snow would freeze mid-air until
        // the drag ends.
        snow.frame_if_due().log_error();
    }

    OVERLAY_HWND.store(0, Ordering::Release);
    for hook in hooks {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
    drop(snow);
    unsafe {
        let _ = KillTimer(Some(hwnd), TICK_TIMER);
        let _ = KillTimer(Some(hwnd), FRAME_TIMER);
        let _ = DestroyWindow(hwnd);
        let _ = DestroyWindow(tray_hwnd);
        RoUninitialize();
    }
    log::info!("Native snow stopped");
    Ok(())
}

/// Drops the queued copies of `message` (a burst becomes one pass).
fn drain(hwnd: HWND, message: u32) {
    let mut extra = MSG::default();
    while unsafe { PeekMessageW(&mut extra, Some(hwnd), message, message, PM_REMOVE) }.as_bool() {}
}

/// The full-screen layer the snow is drawn on: topmost, click-through, never activated.
fn create_overlay() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: instance.into(),
            lpszClassName: OVERLAY_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT,
            OVERLAY_CLASS,
            w!("Seelen Snow"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let corner = DWMWCP_DONOTROUND;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            size_of_val(&corner) as u32,
        )?;
        Ok(hwnd)
    }
}

/// The layer the falling flakes are drawn on: full screen, click-through, never activated, and
/// at the bottom of the z-order (on the desktop, like the clock card), so every window shows in
/// front of the falling snow.
fn create_flakes_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(flakes_proc),
            hInstance: instance.into(),
            lpszClassName: FLAKES_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT,
            FLAKES_CLASS,
            w!("Seelen Snowfall"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let corner = DWMWCP_DONOTROUND;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            size_of_val(&corner) as u32,
        )?;
        Ok(hwnd)
    }
}

/// Keeps the falling snow at the bottom, under all the windows.
extern "system" fn flakes_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const MA_NOACTIVATE: isize = 3;
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
            WM_WINDOWPOSCHANGING => {
                if let Some(pos) = (lparam.0 as *mut WINDOWPOS).as_mut() {
                    pos.hwndInsertAfter = HWND_BOTTOM;
                    pos.flags &= !SWP_NOZORDER;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// A hidden window for the tray icon callbacks and as the menu owner.
fn create_tray_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(tray_proc),
            hInstance: instance.into(),
            lpszClassName: TRAY_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Release,
        );
        Ok(CreateWindowExW(
            WS_EX_TOOLWINDOW,
            TRAY_CLASS,
            w!("Seelen Snow Tray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?)
    }
}

extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const MA_NOACTIVATE: isize = 3;
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                let _ = PostMessageW(Some(hwnd), WM_SNOW_REFRESH, WPARAM(0), LPARAM(0));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Tray callbacks may be sent instead of posted: hand them to the message loop.
extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_SNOW_TRAY {
            post_with(WM_SNOW_TRAY, lparam);
            return LRESULT(0);
        }
        let taskbar_created = TASKBAR_CREATED.load(Ordering::Acquire);
        if taskbar_created != 0 && msg == taskbar_created {
            post(WM_SNOW_TRAY_AGAIN);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn post_with(message: u32, lparam: LPARAM) {
    let hwnd = OVERLAY_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), message, WPARAM(0), lparam);
        }
    }
}

/// Window events that can move, cover or remove a pile, all handled on this thread.
fn hook_window_events() -> Vec<HWINEVENTHOOK> {
    let ranges = [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ];
    ranges
        .into_iter()
        .map(|(min, max)| unsafe {
            SetWinEventHook(
                min,
                max,
                None,
                Some(on_win_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        })
        .filter(|hook| !hook.is_invalid())
        .collect()
}

extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    if !crate::platform::session::is_interactive() {
        return;
    }
    // top-level windows only (child controls move all the time)
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return;
    }
    post(WM_SNOW_WINDOWS);
}

// =============================================================================

struct Snow {
    hwnd: HWND,
    tray_hwnd: HWND,
    compositor: Compositor,
    _target: Desktop::DesktopWindowTarget,
    /// The falling flakes' own window, under all the other windows.
    flakes_hwnd: HWND,
    _flakes_target: Desktop::DesktopWindowTarget,
    piles_layer: ContainerVisual,
    chunks_layer: ContainerVisual,
    flakes_layer: ContainerVisual,
    graphics: Graphics,
    flake_brush: CompositionSurfaceBrush,
    /// Straight-line easing between the points of a flight.
    linear: LinearEasingFunction,
    chunk_brush: CompositionSurfaceBrush,
    settings: SnowSettings,
    /// Snow stopped from the menu: no flakes, piles stay but do not grow.
    paused: bool,
    /// The foreground window covers the screen: the overlay is hidden.
    fullscreen: bool,
    screen: Screen,
    piles: HashMap<isize, PileView>,
    chunks: Vec<FallingChunk>,
    rng: Rng,
    last_tick: Instant,
    last_frame: Instant,
    ticks: u32,
    tray_icon: Option<HICON>,
    own_pid: u32,
    last_dock: Option<seelen_core::Rect>,
    /// Frames of all the windows on screen, front first: they hide bodies on the floor.
    fronts: Vec<RECT>,
    /// Balls and snowmen, and the window that takes the mouse over them.
    play: play::Play,
    /// The snowplow while it drives over the dock.
    plow: Option<plow::Plow>,
    /// When the plow was called, while it waits for the (held up) dock to show.
    plow_called: Option<Instant>,
}

/// The primary monitor, where the snow falls (physical px).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Screen {
    rect: RECT,
    scale: f32,
}

impl Screen {
    fn px(&self, dip: f32) -> f32 {
        dip * self.scale
    }

    fn width(&self) -> f32 {
        (self.rect.right - self.rect.left) as f32
    }

    fn height(&self) -> f32 {
        (self.rect.bottom - self.rect.top) as f32
    }
}

impl Drop for Snow {
    fn drop(&mut self) {
        if self.plow.is_some() || self.plow_called.is_some() {
            native_weg::hold_open(false);
        }
        self.remove_tray();
        if let Some(icon) = self.tray_icon.take() {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        unsafe {
            let _ = DestroyWindow(self.flakes_hwnd);
        }
    }
}

impl Snow {
    fn new(hwnd: HWND, tray_hwnd: HWND) -> Result<Self> {
        let compositor = Compositor::new()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let [piles_layer, bodies_layer, chunks_layer, flakes_layer] = [(); 4].map(|_| {
            compositor
                .CreateContainerVisual()
                .expect("compositor visual")
        });
        for layer in [&piles_layer, &bodies_layer, &chunks_layer] {
            root.Children()?.InsertAtTop(layer)?;
        }
        // the falling flakes go behind the windows, in a window of their own on the desktop
        let flakes_hwnd = create_flakes_window()?;
        let flakes_target = unsafe { interop.CreateDesktopWindowTarget(flakes_hwnd, true)? };
        flakes_target.SetRoot(&flakes_layer)?;
        let play = play::Play::new(&compositor, bodies_layer)?;
        let graphics = Graphics::new(&compositor)?;
        let flake_brush = dot_brush(&compositor, &graphics, DotLook::Flake)?;
        let chunk_brush = dot_brush(&compositor, &graphics, DotLook::Chunk)?;
        let linear = compositor.CreateLinearEasingFunction()?;
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5eed);
        Ok(Self {
            hwnd,
            tray_hwnd,
            compositor,
            _target: target,
            flakes_hwnd,
            _flakes_target: flakes_target,
            piles_layer,
            chunks_layer,
            flakes_layer,
            graphics,
            flake_brush,
            linear,
            chunk_brush,
            settings: FULL_STATE.load().settings.snow.clone(),
            paused: false,
            fullscreen: false,
            screen: Screen {
                rect: RECT::default(),
                scale: 1.0,
            },
            piles: HashMap::new(),
            chunks: Vec::new(),
            rng: Rng::new(seed),
            last_tick: Instant::now(),
            last_frame: Instant::now(),
            ticks: 0,
            tray_icon: None,
            own_pid: unsafe { GetCurrentProcessId() },
            last_dock: None,
            fronts: Vec::new(),
            play,
            plow: None,
            plow_called: None,
        })
    }

    /// Reads the settings and the screen again; rebuilds what changed.
    fn refresh(&mut self) -> Result<()> {
        let settings = FULL_STATE.load().settings.snow.clone();
        let monitor = Monitor::primary();
        let rect = monitor.rect()?;
        let screen = Screen {
            rect: RECT {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            },
            scale: monitor.scale_factor()? as f32,
        };
        let screen_changed = screen != self.screen;
        let amount_changed = settings.amount != self.settings.amount;
        self.settings = settings;
        if screen_changed {
            self.screen = screen;
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    screen.rect.left,
                    screen.rect.top,
                    screen.rect.right - screen.rect.left,
                    screen.rect.bottom - screen.rect.top,
                    SWP_NOACTIVATE,
                )?;
                SetWindowPos(
                    self.flakes_hwnd,
                    Some(HWND_BOTTOM),
                    screen.rect.left,
                    screen.rect.top,
                    screen.rect.right - screen.rect.left,
                    screen.rect.bottom - screen.rect.top,
                    SWP_NOACTIVATE,
                )?;
            }
            // piles are measured in px of the old screen: start over
            self.piles.clear();
            self.piles_layer.Children()?.RemoveAll()?;
            self.clear_chunks()?;
            self.clear_bodies()?;
        }
        if screen_changed || amount_changed || self.flakes_layer.Children()?.Count()? == 0 {
            self.build_flakes()?;
        }
        self.sync_surfaces()?;
        self.update_visibility();
        Ok(())
    }

    /// Shows the overlay unless a fullscreen window is in front.
    fn update_visibility(&mut self) {
        let fullscreen = foreground_is_fullscreen(&self.screen.rect);
        self.fullscreen = fullscreen;
        let visible = unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        unsafe {
            if fullscreen && visible {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                let _ = ShowWindow(self.flakes_hwnd, SW_HIDE);
                // nothing to take hold of while hidden
                let _ = ShowWindow(self.play.grab_hwnd(), SW_HIDE);
                super::set_grab_zones(Vec::new());
            } else if !fullscreen && !visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ = ShowWindow(self.flakes_hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    // ------------------------------ flakes ------------------------------

    /// The flakes in a few depth layers (see `flakes.rs`): each layer is one picture, stacked
    /// twice and scrolled down by its own height forever, swaying sideways as a whole.
    fn build_flakes(&mut self) -> Result<()> {
        let children = self.flakes_layer.Children()?;
        children.RemoveAll()?;
        if self.paused {
            return Ok(());
        }
        let c = &self.compositor;
        let s = self.screen;
        let count = Snowfall::of(self.settings.amount).flakes;
        let layers = flakes::plan(count, s.width(), s.height(), s.scale, &mut self.rng);
        // wider than the screen by the largest sway on both sides, so no edge ever shows
        let margin = s.px(flakes::MAX_SWAY_DIP).ceil() + 1.0;
        let (width, tile) = ((s.width() + 2.0 * margin).ceil(), s.height().ceil());
        let linear = c.CreateLinearEasingFunction()?;
        let sway_ease = c.CreateCubicBezierEasingFunction(
            Vector2 { X: 0.45, Y: 0.0 },
            Vector2 { X: 0.55, Y: 1.0 },
        )?;
        for layer in layers.iter().filter(|l| !l.flakes.is_empty()) {
            let picture = play::paint(&self.graphics, c, (width, tile), |dc, o| {
                draw_flakes(dc, o, margin, (width, tile), &layer.flakes)
            })?;
            let sheet = c.CreateContainerVisual()?;
            for top in [0.0, -tile] {
                let sprite = c.CreateSpriteVisual()?;
                sprite.SetBrush(&picture)?;
                sprite.SetSize(Vector2 { X: width, Y: tile })?;
                sprite.SetOffset(Vector3 {
                    X: -margin,
                    Y: top,
                    Z: 0.0,
                })?;
                sheet.Children()?.InsertAtTop(&sprite)?;
            }

            let fall = c.CreateScalarKeyFrameAnimation()?;
            fall.InsertKeyFrameWithEasingFunction(0.0, 0.0, &linear)?;
            fall.InsertKeyFrameWithEasingFunction(1.0, tile, &linear)?;
            fall.SetDuration(seconds(tile / layer.speed))?;
            fall.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            sheet.StartAnimation(&HSTRING::from("Offset.Y"), &fall)?;

            let sway = c.CreateScalarKeyFrameAnimation()?;
            sway.InsertKeyFrame(0.0, 0.0)?;
            sway.InsertKeyFrameWithEasingFunction(0.5, layer.sway, &sway_ease)?;
            sway.InsertKeyFrameWithEasingFunction(1.0, 0.0, &sway_ease)?;
            sway.SetDuration(seconds(layer.sway_s))?;
            sway.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            sheet.StartAnimation(&HSTRING::from("Offset.X"), &sway)?;

            children.InsertAtTop(&sheet)?;
        }
        Ok(())
    }

    // ------------------------------ piles ------------------------------

    /// Finds the surfaces snow lies on now (window top edges, the dock), moves their piles,
    /// and shakes the snow off the ones that went away.
    fn sync_surfaces(&mut self) -> Result<()> {
        if self.fullscreen {
            return Ok(());
        }
        let (mut surfaces, fronts) = self.scan_windows();
        if !self.settings.on_windows {
            surfaces.clear();
        }
        // everything a body on the screen floor stands behind
        self.fronts = fronts;
        let dock = native_weg::shown_dock_rect();
        self.last_dock = dock.clone();
        if let Some(dock) = dock {
            // a capsule: its caps are half circles
            surfaces.push(Surface {
                key: DOCK_KEY,
                left: dock.left,
                right: dock.right,
                top: dock.top,
                bottom: dock.bottom,
                radius: (dock.bottom - dock.top) as f32 / 2.0,
                max_dip: DOCK_PILE_DIP,
                covers: Vec::new(),
                fronts: Vec::new(),
            });
        }

        let found: std::collections::HashSet<isize> = surfaces.iter().map(|s| s.key).collect();
        let gone: Vec<isize> = self
            .piles
            .keys()
            .copied()
            .filter(|key| !found.contains(key))
            .collect();
        for key in gone {
            let keep = key == DOCK_KEY || (self.settings.on_windows && is_cloaked_window(key));
            if keep {
                // hidden for now (dock slid away, window on another desktop): keep the snow
                if let Some(view) = self.piles.get_mut(&key) {
                    view.sprite.SetIsVisible(false)?;
                    view.shown = false;
                }
                continue;
            }
            if let Some(mut view) = self.piles.remove(&key) {
                self.piles_layer.Children()?.Remove(&view.sprite)?;
                if self.settings.on_windows {
                    let edge = view.edge();
                    let chunks = view.pile.shake_off();
                    self.launch_chunks(&chunks, edge, key);
                }
            }
        }

        for surface in surfaces {
            self.place_pile(surface)?;
        }
        self.follow_supports()?;
        self.publish_zones();
        Ok(())
    }

    /// Window top edges that get snow, with what covers each (windows higher in the z-order),
    /// and the frames of all windows that hide what is behind them.
    fn scan_windows(&self) -> (Vec<Surface>, Vec<RECT>) {
        let s = self.screen;
        let max_px = s.px(WINDOW_PILE_DIP);
        // room above a window for the balls and snowmen standing on it
        let (body_room, body_side) = (s.px(BODY_ROOM_DIP.0) as i32, s.px(BODY_ROOM_DIP.1) as i32);
        let mut above: Vec<RECT> = Vec::new();
        // the desktop window, once seen: it lies under everything, except while "show desktop"
        // (Win+D) raises it over the app windows, and then it hides the cards under it (the app
        // folder tile, the clock) and their snow. Not in `above`: bodies on the screen floor
        // stand on the desktop, in front of it.
        let mut desktop: Option<RECT> = None;
        let mut surfaces = Vec::new();
        // the opened app folder covers its tile: the tile's snow falls off and none piles up
        // on it until the folder closes (user's choice)
        let folder_open = unsafe { FindWindowW(FOLDER_PANEL_CLASS, PCWSTR::null()) }
            .is_ok_and(|panel| unsafe { IsWindowVisible(panel) }.as_bool());
        let handles = slu_utils::windows::WindowEnumerator::new()
            .map(|hwnd| hwnd)
            .unwrap_or_default();
        for hwnd in handles {
            // our own layers: they show nothing over the snow (the grab window is invisible but
            // takes the mouse; counting it as a cover cut the snow away under the mitten)
            if hwnd == self.hwnd || hwnd == self.tray_hwnd || hwnd == self.play.grab_hwnd() {
                continue;
            }
            if desktop.is_none() && is_desktop_window(hwnd) {
                desktop = Some(s.rect);
                continue;
            }
            let Some(info) = classify(hwnd, self.own_pid, &s) else {
                continue;
            };
            let covered_tile = folder_open && class_name(hwnd) == "SeelenNativeAppFolder";
            if info.snowy && !covered_tile {
                let f = info.frame;
                let band = RECT {
                    left: f.left,
                    top: f.top - max_px.ceil() as i32 - 2,
                    right: f.right,
                    bottom: f.top + info.radius.ceil() as i32 + 1,
                };
                surfaces.push(Surface {
                    key: hwnd.0 as isize,
                    left: f.left,
                    right: f.right,
                    top: f.top,
                    bottom: f.bottom,
                    radius: info.radius,
                    max_dip: WINDOW_PILE_DIP,
                    covers: above
                        .iter()
                        .chain(desktop.iter())
                        .filter(|r| intersects(r, &band))
                        .copied()
                        .collect(),
                    fronts: {
                        let room = RECT {
                            left: f.left - body_side,
                            top: f.top - body_room,
                            right: f.right + body_side,
                            bottom: f.top + info.radius.ceil() as i32 + 1,
                        };
                        above
                            .iter()
                            .chain(desktop.iter())
                            .filter(|r| intersects(r, &room))
                            .copied()
                            .collect()
                    },
                });
            }
            above.push(info.frame);
        }
        (surfaces, above)
    }

    /// Creates or moves the pile of `surface`; snow past a new, narrower right end falls.
    fn place_pile(&mut self, surface: Surface) -> Result<()> {
        let s = self.screen;
        let width = (surface.right - surface.left) as f32;
        if !self.piles.contains_key(&surface.key) {
            let sprite = self.compositor.CreateSpriteVisual()?;
            self.piles_layer.Children()?.InsertAtTop(&sprite)?;
            self.piles.insert(
                surface.key,
                PileView {
                    pile: Pile::new(width, s.scale, surface.max_dip, surface.radius / s.scale),
                    sprite,
                    surface: None,
                    left: surface.left,
                    top: surface.top,
                    right: surface.right,
                    bottom: surface.bottom,
                    radius: surface.radius,
                    covers: Vec::new(),
                    fronts: Vec::new(),
                    shown: true,
                    dirty: true,
                    seed: self.rng.next_u64(),
                    texture: Texture::default(),
                    texture_width: -1.0,
                    motion: Motion::default(),
                },
            );
        }
        let Some(view) = self.piles.get_mut(&surface.key) else {
            return Ok(());
        };
        let mut fallen = Vec::new();
        if (view.pile.width() - width).abs() >= view.pile.step() {
            fallen = view.pile.resize(width);
            view.dirty = true;
        }
        // the texture follows the width only: growing snow keeps its lumps and grains
        if view.texture_width != view.pile.width() {
            view.texture_width = view.pile.width();
            view.texture = Texture::new(view.texture_width, s.scale, view.seed);
            view.dirty = true;
        }
        if view.covers != surface.covers {
            view.covers = surface.covers;
            view.dirty = true;
        }
        view.fronts = surface.fronts;
        if (view.radius - surface.radius).abs() >= 0.5 {
            view.radius = surface.radius;
            view.dirty = true;
        }
        if !view.shown {
            view.shown = true;
            view.sprite.SetIsVisible(true)?;
        }
        let moved = (view.left, view.top) != (surface.left, surface.top);
        // moved as a whole (dragged), not resized from an edge
        let translated = moved
            && surface.left - view.left == surface.right - view.right
            && surface.top - view.top == surface.bottom - view.bottom;
        let step = (
            (surface.left - view.left) as f32 / s.scale,
            (surface.top - view.top) as f32 / s.scale,
        );
        view.left = surface.left;
        view.top = surface.top;
        view.right = surface.right;
        view.bottom = surface.bottom;
        let mut blown = Vec::new();
        if translated {
            blown = view.on_moved(step, &s);
        } else if moved {
            view.motion = Motion::default();
        }
        if moved {
            view.sprite.SetOffset(view.offset(&s))?;
        }
        let edge = view.edge();
        let velocity = view.motion.velocity_px(&s);
        if view.dirty {
            draw_pile(&self.graphics, &self.compositor, view, &s)?;
        }
        self.launch_chunks(&fallen, edge, surface.key);
        self.launch_powder(&blown, edge, velocity, CARRIED_WHILE_MOVING, surface.key);
        Ok(())
    }

    /// Lets the piles grow and checks what the events may have missed.
    fn tick(&mut self) -> Result<()> {
        let now = Instant::now();
        let seconds = now.duration_since(self.last_tick).as_secs_f32().min(1.0);
        self.last_tick = now;
        self.ticks += 1;

        let was_fullscreen = self.fullscreen;
        self.update_visibility();
        if self.fullscreen {
            return Ok(());
        }
        let dock_changed = native_weg::shown_dock_rect() != self.last_dock;
        if was_fullscreen || dock_changed || self.ticks.is_multiple_of(SYNC_EVERY_TICKS) {
            self.sync_surfaces()?;
        }
        // a called plow drives once the dock is up
        self.plow_when_ready()?;
        // a window dragged fast and let go stops dead: its snow keeps going
        let s = self.screen;
        let mut thrown = Vec::new();
        for (key, view) in self.piles.iter_mut().filter(|(_, v)| v.shown) {
            let velocity = view.motion.velocity_px(&s);
            let blown = view.on_stopped(&s);
            if !blown.is_empty() {
                thrown.push((*key, view.edge(), velocity, blown));
            }
        }
        for (key, edge, velocity, blown) in thrown {
            self.launch_powder(&blown, edge, velocity, CARRIED_WHEN_STOPPED, key);
        }
        if self.paused {
            return Ok(());
        }
        let lumps = Snowfall::of(self.settings.amount).lumps_per_100;
        for view in self.piles.values_mut().filter(|v| v.shown) {
            let before: f32 = view.pile.heights().iter().sum();
            view.pile.grow(&mut self.rng, seconds, lumps, LUMP_DIP);
            let after: f32 = view.pile.heights().iter().sum();
            // a full pile stops changing: no redraw then
            if view.dirty || (after - before).abs() > 0.05 {
                draw_pile(&self.graphics, &self.compositor, view, &s)?;
            }
        }
        // the snow got thicker: more of it can be scooped
        self.publish_zones();
        Ok(())
    }

    // ------------------------------ chunks ------------------------------

    /// Snow leaving the surface `edge` in clumps (its window went away); each clump starts
    /// where it lay on the outline.
    fn launch_chunks(&mut self, chunks: &[Chunk], edge: Edge, source: isize) {
        let s = self.screen;
        for chunk in chunks {
            if self.chunks.len() >= MAX_PARTICLES {
                break;
            }
            let size = chunk.width.max(chunk.height).clamp(s.px(3.0), s.px(12.0));
            let at = (
                edge.left + chunk.x,
                edge.top + corner_drop(chunk.x, edge.width, edge.radius) - chunk.height / 2.0,
            );
            let velocity = (
                s.px(self.rng.range(-25.0, 25.0)),
                s.px(self.rng.range(-70.0, 5.0)),
            );
            let kind = Fall {
                gravity: s.px(CLUMP_GRAVITY_DIP),
                drag: CLUMP_DRAG,
                flutter: 0.0,
            };
            let brush = self.chunk_brush.clone();
            self.add_particle(
                at,
                velocity,
                size,
                chunk.width * chunk.height,
                kind,
                &brush,
                1.0,
                source,
            );
        }
        self.start_frames();
    }

    /// Snow blown off a moving surface as grains of powder: each starts where it lay, keeps
    /// `carried` (a range) of the window's speed and falls at once, never kicked upward.
    fn launch_powder(
        &mut self,
        chunks: &[Chunk],
        edge: Edge,
        velocity: (f32, f32),
        carried: (f32, f32),
        source: isize,
    ) {
        let s = self.screen;
        let total: f32 = chunks.iter().map(|c| c.width * c.height).sum();
        let grain = s.px(POWDER_GRAIN_DIP).powi(2);
        let budget = MAX_PARTICLES.saturating_sub(self.chunks.len());
        let count = ((total / grain).ceil() as usize)
            .min(POWDER_PER_EVENT)
            .min(budget);
        if count == 0 {
            return;
        }
        let per_grain = total / count as f32;
        let kind = Fall {
            gravity: s.px(POWDER_GRAVITY_DIP),
            drag: POWDER_DRAG,
            flutter: s.px(POWDER_FLUTTER_DIP),
        };
        let brush = self.flake_brush.clone();
        // spread the grains over the chunks by how much snow each carried
        let mut owed = 0.0;
        for chunk in chunks {
            owed += chunk.width * chunk.height / per_grain;
            while owed >= 1.0 {
                owed -= 1.0;
                let x = chunk.x + self.rng.range(-0.5, 0.5) * chunk.width;
                let ground = edge.top + corner_drop(x, edge.width, edge.radius);
                let at = (
                    edge.left + x,
                    ground - chunk.base - self.rng.range(0.0, chunk.height.max(1.0)),
                );
                let keep = self.rng.range(carried.0, carried.1);
                let v = (
                    velocity.0 * keep + s.px(self.rng.range(-15.0, 15.0)),
                    (velocity.1 * keep).max(0.0) + s.px(self.rng.range(0.0, 20.0)),
                );
                let size = s.px(grain_dip(self.rng.unit()));
                let opacity = self.rng.range(0.75, 1.0);
                self.add_particle(at, v, size, per_grain, kind, &brush, opacity, source);
            }
        }
        self.start_frames();
    }

    #[allow(clippy::too_many_arguments)]
    fn add_particle(
        &mut self,
        at: (f32, f32),
        velocity: (f32, f32),
        size: f32,
        area: f32,
        kind: Fall,
        brush: &CompositionSurfaceBrush,
        opacity: f32,
        source: isize,
    ) {
        if self.chunks.len() >= MAX_PARTICLES {
            return;
        }
        let flight = self.fly(at, velocity, size, kind, source);
        if let Err(err) = self.animate(flight, size, area, brush, opacity) {
            log::error!("Native snow: falling snow failed: {err:?}");
        }
    }

    /// Works out the whole fall at once (gravity, air, flutter) until it lands on a pile
    /// (never the one it left) or leaves the screen.
    fn fly(
        &mut self,
        at: (f32, f32),
        velocity: (f32, f32),
        size: f32,
        kind: Fall,
        source: isize,
    ) -> Flight {
        let s = self.screen;
        let (mut x, mut y) = at;
        let (mut vx, mut vy) = velocity;
        let half = size / 2.0;
        let dt = FLIGHT_STEP_S;
        let mut t = 0.0;
        let mut points = vec![(0.0, x, y)];
        while t < FLIGHT_MAX_S {
            let bottom_before = y + half;
            vx += (self.rng.range(-1.0, 1.0) * kind.flutter - kind.drag * vx) * dt;
            vy += (kind.gravity - kind.drag * vy) * dt;
            x += vx * dt;
            y += vy * dt;
            t += dt;
            if vy > 0.0
                && let Some((key, view)) = self
                    .piles
                    .iter()
                    .filter(|(key, _)| **key != source)
                    .find(|(_, v)| v.catches(x, bottom_before, y + half))
            {
                // comes to rest sunk a little into the snow it hit
                let along = x - view.left as f32;
                let ground = view.top as f32 + corner_drop(along, view.pile.width(), view.radius)
                    - view.pile.height_at(along);
                points.push((t, x, ground - half * 0.4));
                return Flight {
                    points,
                    landing: Some((*key, x)),
                };
            }
            let gone = y - size > s.rect.bottom as f32
                || x + size < s.rect.left as f32
                || x - size > s.rect.right as f32;
            if gone {
                break;
            }
            points.push((t, x, y));
        }
        Flight {
            points,
            landing: None,
        }
    }

    /// One sprite following `flight` on the compositor: it moves smoothly however busy this
    /// thread is, and stops where it lands.
    fn animate(
        &mut self,
        flight: Flight,
        size: f32,
        area: f32,
        brush: &CompositionSurfaceBrush,
        opacity: f32,
    ) -> Result<()> {
        let s = self.screen;
        let c = &self.compositor;
        let sprite = c.CreateSpriteVisual()?;
        sprite.SetSize(Vector2 { X: size, Y: size })?;
        sprite.SetBrush(brush)?;
        sprite.SetOpacity(opacity)?;
        let place = |x: f32, y: f32| Vector3 {
            X: x - size / 2.0 - s.rect.left as f32,
            Y: y - size / 2.0 - s.rect.top as f32,
            Z: 0.0,
        };
        let (_, x0, y0) = flight.points[0];
        sprite.SetOffset(place(x0, y0))?;
        let duration = flight.points.last().map_or(0.0, |p| p.0).max(FLIGHT_STEP_S);
        let path = c.CreateVector3KeyFrameAnimation()?;
        for &(t, x, y) in &flight.points {
            path.InsertKeyFrameWithEasingFunction(t / duration, place(x, y), &self.linear)?;
        }
        path.SetDuration(seconds(duration))?;
        sprite.StartAnimation(&HSTRING::from("Offset"), &path)?;
        self.chunks_layer.Children()?.InsertAtTop(&sprite)?;
        self.chunks.push(FallingChunk {
            sprite,
            area,
            ends: Instant::now() + std::time::Duration::from_secs_f32(duration),
            landing: flight.landing,
        });
        Ok(())
    }

    /// Whether anything moves that needs frames (snow or a body in the air, the plow).
    fn airborne(&self) -> bool {
        !self.chunks.is_empty() || self.play.flying() || self.plow.is_some()
    }

    fn start_frames(&mut self) {
        if self.airborne() {
            self.last_frame = Instant::now();
            unsafe {
                SetTimer(Some(self.hwnd), FRAME_TIMER, FRAME_MS, None);
            }
        }
    }

    /// Runs a frame when something is in the air and the last frame is at least one frame old.
    fn frame_if_due(&mut self) -> Result<()> {
        if !self.airborne()
            || self.last_frame.elapsed() < std::time::Duration::from_millis(FRAME_MS as u64)
        {
            return Ok(());
        }
        self.frame()
    }

    /// Lands the falling snow whose flight is over: it joins the pile it hit (if that pile is
    /// still under it) or is gone. The compositor did the moving.
    fn frame(&mut self) -> Result<()> {
        let now = Instant::now();
        self.last_frame = now;
        let s = self.screen;

        let mut chunks = std::mem::take(&mut self.chunks);
        chunks.retain(|chunk| {
            if chunk.ends > now {
                return true;
            }
            if let Some((key, x)) = chunk.landing
                && let Some(view) = self.piles.get_mut(&key)
                && view.shown
                && x >= view.left as f32
                && x < view.left as f32 + view.pile.width()
            {
                view.pile.deposit(x - view.left as f32, chunk.area * 0.85);
                view.dirty = true;
            }
            let _ = self
                .chunks_layer
                .Children()
                .and_then(|c| c.Remove(&chunk.sprite));
            false
        });
        self.chunks = chunks;

        for view in self.piles.values_mut().filter(|v| v.dirty && v.shown) {
            draw_pile(&self.graphics, &self.compositor, view, &s)?;
        }
        self.plow_frame()?;
        self.land_bodies()?;
        if !self.airborne() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), FRAME_TIMER);
            }
        }
        Ok(())
    }

    fn clear_chunks(&mut self) -> Result<()> {
        self.chunks.clear();
        // the truck lives in the same layer
        if self.plow.take().is_some() {
            native_weg::hold_open(false);
        }
        self.chunks_layer.Children()?.RemoveAll()?;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), FRAME_TIMER);
        }
        Ok(())
    }

    /// Clears every pile (menu "쌓인 눈 치우기").
    fn clear_piles(&mut self) -> Result<()> {
        let s = self.screen;
        for view in self.piles.values_mut() {
            view.pile.clear();
            draw_pile(&self.graphics, &self.compositor, view, &s)?;
        }
        self.clear_chunks()
    }

    // ------------------------------ tray ------------------------------

    fn add_tray(&mut self) {
        if self.tray_icon.is_none() {
            self.tray_icon = snowflake_icon(32).ok();
        }
        let mut data = self.tray_data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_SNOW_TRAY;
        if let Some(icon) = self.tray_icon {
            data.hIcon = icon;
        }
        let tip: Vec<u16> = "눈 내리는 화면".encode_utf16().collect();
        data.szTip[..tip.len()].copy_from_slice(&tip);
        unsafe {
            // a restarted tray forgot us; a duplicate add just fails
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                log::warn!("Native snow: could not add the tray icon");
            }
        }
    }

    fn remove_tray(&self) {
        let data = self.tray_data();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
    }

    fn tray_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.tray_hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    fn show_menu(&mut self) {
        let command = match self.track_menu() {
            Ok(command) => command,
            Err(err) => {
                log::error!("Native snow menu failed: {err:?}");
                return;
            }
        };
        match command {
            CMD_PAUSE => {
                self.paused = !self.paused;
                self.build_flakes().log_error();
            }
            CMD_LIGHT | CMD_NORMAL | CMD_HEAVY => {
                let amount = match command {
                    CMD_LIGHT => seelen_core::state::SnowAmount::Light,
                    CMD_HEAVY => seelen_core::state::SnowAmount::Heavy,
                    _ => seelen_core::state::SnowAmount::Normal,
                };
                update_settings(move |snow| snow.amount = amount);
            }
            CMD_ON_WINDOWS => {
                let on = !self.settings.on_windows;
                update_settings(move |snow| snow.on_windows = on);
            }
            CMD_CLEAR => self.clear_piles().log_error(),
            CMD_SNOWMAN => self.drop_snowman().log_error(),
            CMD_CLEAR_SNOWMEN => self.clear_bodies().log_error(),
            CMD_PLOW => self.call_plow().log_error(),
            CMD_HELP => show_help(),
            CMD_QUIT => update_settings(|snow| snow.enabled = false),
            _ => {}
        }
    }

    /// Shows the menu at the mouse and returns the chosen command (0 = none).
    fn track_menu(&self) -> Result<usize> {
        use seelen_core::state::SnowAmount;
        unsafe {
            let menu = CreatePopupMenu()?;
            let amounts = CreatePopupMenu()?;
            let item = |menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, label: &str| {
                let label = HSTRING::from(label);
                AppendMenuW(menu, flags, id, PCWSTR(label.as_ptr()))
            };
            let checked = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
            let amount = self.settings.amount;
            item(
                amounts,
                MF_STRING | checked(amount == SnowAmount::Light),
                CMD_LIGHT,
                "조금",
            )?;
            item(
                amounts,
                MF_STRING | checked(amount == SnowAmount::Normal),
                CMD_NORMAL,
                "보통",
            )?;
            item(
                amounts,
                MF_STRING | checked(amount == SnowAmount::Heavy),
                CMD_HEAVY,
                "펑펑",
            )?;
            let pause = if self.paused {
                "눈 다시 내리기"
            } else {
                "눈 멈추기"
            };
            item(menu, MF_STRING, CMD_PAUSE, pause)?;
            item(menu, MF_STRING | MF_POPUP, amounts.0 as usize, "눈 양")?;
            item(
                menu,
                MF_STRING | checked(self.settings.on_windows),
                CMD_ON_WINDOWS,
                "창 위에도 쌓기",
            )?;
            item(menu, MF_SEPARATOR, 0, "")?;
            item(menu, MF_SEPARATOR, 0, "")?;
            item(menu, MF_STRING, CMD_SNOWMAN, "눈사람 만들기")?;
            let plow = if self.can_plow() {
                MF_ENABLED
            } else {
                MF_GRAYED
            };
            item(menu, MF_STRING | plow, CMD_PLOW, "제설차 부르기")?;
            item(menu, MF_SEPARATOR, 0, "")?;
            item(menu, MF_STRING, CMD_CLEAR, "쌓인 눈 치우기")?;
            item(menu, MF_STRING, CMD_CLEAR_SNOWMEN, "눈사람 모두 치우기")?;
            item(menu, MF_SEPARATOR, 0, "")?;
            item(menu, MF_STRING, CMD_HELP, "사용법")?;
            item(menu, MF_STRING, CMD_QUIT, "끝내기")?;

            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            // the menu closes on an outside click only when its owner is in front
            let _ = SetForegroundWindow(self.tray_hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                cursor.x,
                cursor.y,
                None,
                self.tray_hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.tray_hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu); // also destroys the submenu
            Ok(command.0 as usize)
        }
    }
}

/// Where snow can lie: the top edge of a window or of the dock (screen px).
#[derive(Debug, Clone)]
struct Surface {
    key: isize,
    left: i32,
    right: i32,
    top: i32,
    /// Bottom of the window (px): tells a drag (everything moves) from a resize.
    bottom: i32,
    /// Radius of the rounded top corners (px).
    radius: f32,
    max_dip: f32,
    /// Windows above this one that hide parts of its snow.
    covers: Vec<RECT>,
    /// Windows above this one that may hide the balls and snowmen standing on it.
    fronts: Vec<RECT>,
}

/// The outline snow lies on: straight top edge with rounded corners (screen px).
#[derive(Debug, Clone, Copy)]
struct Edge {
    left: f32,
    top: f32,
    width: f32,
    radius: f32,
}

struct PileView {
    pile: Pile,
    sprite: SpriteVisual,
    surface: Option<CompositionDrawingSurface>,
    /// The surface's window on screen (px); the snow lies along its top edge.
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    /// Radius of the rounded top corners (px): the snow follows them down.
    radius: f32,
    covers: Vec<RECT>,
    /// Windows in front that may hide the balls and snowmen standing on this surface.
    fronts: Vec<RECT>,
    shown: bool,
    dirty: bool,
    /// Lumps, grains and glints, placed once per width from `seed`.
    seed: u64,
    texture: Texture,
    texture_width: f32,
    motion: Motion,
}

/// How the window under a pile is moving (smoothed, DIP/s).
#[derive(Debug, Clone, Copy, Default)]
struct Motion {
    at: Option<Instant>,
    vx: f32,
    vy: f32,
}

impl Motion {
    fn speed(&self) -> f32 {
        self.vx.hypot(self.vy)
    }

    fn velocity_px(&self, s: &Screen) -> (f32, f32) {
        (s.px(self.vx), s.px(self.vy))
    }
}

/// How a falling piece moves: clumps drop, powder drifts.
#[derive(Debug, Clone, Copy)]
struct Fall {
    /// px/s².
    gravity: f32,
    /// Share of the speed the air takes per second.
    drag: f32,
    /// Random sideways push, px/s².
    flutter: f32,
}

impl PileView {
    /// The window moved by `step` DIP since the last event: the snow feels the speed and its
    /// change (inertia), slides against the change and blows off as powder, more at the
    /// trailing end. Returns the powder (and what slid off an end).
    fn on_moved(&mut self, step: (f32, f32), s: &Screen) -> Vec<Chunk> {
        let now = Instant::now();
        let mut previous = self.motion;
        let mut dt = previous
            .at
            .map(|at| now.duration_since(at).as_secs_f32())
            .unwrap_or(f32::MAX);
        if dt > AT_REST_S {
            // starting from rest: one frame's worth of time for this first step
            previous = Motion::default();
            dt = 1.0 / 60.0;
        }
        let dt = dt.max(1.0 / 240.0);
        let k = SPEED_SMOOTHING;
        let motion = Motion {
            at: Some(now),
            vx: previous.vx + k * (step.0 / dt - previous.vx),
            vy: previous.vy + k * (step.1 / dt - previous.vy),
        };
        self.motion = motion;
        let accel = (motion.vx - previous.vx).hypot(motion.vy - previous.vy) / dt;
        self.shed(
            shed_fraction(motion.speed(), accel, dt),
            motion.vx,
            motion.vx - previous.vx,
            s,
        )
    }

    /// No move for a while: a window still going fast was stopped dead, and its snow keeps
    /// going forward. Returns the powder thrown off.
    fn on_stopped(&mut self, s: &Screen) -> Vec<Chunk> {
        let Some(at) = self.motion.at else {
            return Vec::new();
        };
        let idle = at.elapsed().as_secs_f32();
        if idle < STOPPED_S {
            return Vec::new();
        }
        let motion = std::mem::take(&mut self.motion);
        if motion.speed() < 150.0 {
            return Vec::new();
        }
        // stopped within about one frame
        let dt = 1.0 / 60.0;
        let accel = motion.speed() / dt;
        // the leading end sheds most now: shed() takes it as the opposite of a motion
        self.shed(shed_fraction(0.0, accel, dt), -motion.vx, -motion.vx, s)
    }

    /// Takes `fraction` of the snow off; `vx` (DIP/s) picks the trailing end and `dvx` (the
    /// speed change) slides the snow the other way.
    fn shed(&mut self, fraction: f32, vx: f32, dvx: f32, s: &Screen) -> Vec<Chunk> {
        let speed = vx.abs().max(1.0);
        // moving left: the right end trails, and the other way round
        let trailing = (-vx / speed).clamp(-1.0, 1.0) * (vx.abs() / 300.0).min(1.0);
        let mut off = self.pile.blow_off(fraction, trailing);
        let slide = (-dvx * SLIDE_PER_SPEED_CHANGE).clamp(-2.0, 2.0);
        off.extend(self.pile.slide(s.px(slide)));
        if !off.is_empty() {
            self.dirty = true;
        }
        off
    }
    fn edge(&self) -> Edge {
        Edge {
            left: self.left as f32,
            top: self.top as f32,
            width: self.pile.width(),
            radius: self.radius,
        }
    }

    /// Height of the drawing above the straight top edge (px): the cap plus a little room.
    fn lift(&self) -> f32 {
        (self.pile.max() + 3.0).ceil()
    }

    /// Surface size (px): the pile's width; above the edge its cap, below it the corners.
    fn size(&self) -> (f32, f32) {
        (
            self.pile.width().ceil().max(1.0),
            self.lift() + self.radius.min(self.pile.width() / 2.0).ceil(),
        )
    }

    /// Top of the sprite on screen (px): the snow overlaps the edge by about 1 DIP.
    fn sprite_top(&self, s: &Screen) -> f32 {
        self.top as f32 + s.px(1.0).round() - self.lift()
    }

    fn offset(&self, s: &Screen) -> Vector3 {
        Vector3 {
            X: (self.left - s.rect.left) as f32,
            Y: self.sprite_top(s) - s.rect.top as f32,
            Z: 0.0,
        }
    }

    /// Whether a window above hides this snow at screen column `x`.
    fn covered(&self, x: i32) -> bool {
        let y = self.top - 1;
        self.covers
            .iter()
            .any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }

    /// Whether a chunk at `x` whose bottom moved from `before` to `after` lands on this snow.
    fn catches(&self, x: f32, before: f32, after: f32) -> bool {
        if !self.shown || x < self.left as f32 || x >= self.left as f32 + self.pile.width() {
            return false;
        }
        let along = x - self.left as f32;
        let ground = self.top as f32 + corner_drop(along, self.pile.width(), self.radius)
            - self.pile.height_at(along);
        if !(before <= ground && after >= ground) {
            return false;
        }
        let point = (x as i32, ground as i32 - 1);
        !self.covers.iter().any(|r| {
            point.0 >= r.left && point.0 < r.right && point.1 >= r.top && point.1 < r.bottom
        })
    }
}

/// A piece of snow in the air; the compositor moves its sprite along the flight.
struct FallingChunk {
    sprite: SpriteVisual,
    /// Snow it carries, px².
    area: f32,
    /// When the flight is over.
    ends: Instant,
    /// Pile it lands on and where (screen x), `None` when it leaves the screen.
    landing: Option<(isize, f32)>,
}

/// A fall worked out in advance: (seconds, center x, center y) every step, screen px.
struct Flight {
    points: Vec<(f32, f32, f32)>,
    landing: Option<(isize, f32)>,
}

/// What a window is to the snow.
struct WindowInfo {
    /// Visible frame (without the invisible resize borders).
    frame: RECT,
    /// Gets a pile on its top edge.
    snowy: bool,
    /// Radius of its rounded top corners (px).
    radius: f32,
}

/// `None` for windows that neither get snow nor hide any (invisible, minimized, cloaked,
/// click-through).
fn classify(hwnd: HWND, own_pid: u32, s: &Screen) -> Option<WindowInfo> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        if is_cloaked(hwnd) {
            return None;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
        if ex.contains(WS_EX_TRANSPARENT) {
            return None;
        }
        let frame = frame_of(hwnd)?;
        if frame.right <= frame.left || frame.bottom <= frame.top {
            return None;
        }
        let class = class_name(hwnd);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let own_snowy = pid == own_pid && OWN_SNOWY_CLASSES.contains(&class.as_str());
        let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
        let r = &s.rect;
        let covers_screen = frame.left <= r.left
            && frame.top <= r.top
            && frame.right >= r.right
            && frame.bottom >= r.bottom;
        // a screen recorder's region frame (oCam) and the like: the screen shows through it
        if covers_screen && is_see_through(hwnd, ex) {
            return None;
        }
        let snowy = (own_snowy
            || (pid != own_pid && !ex.contains(WS_EX_TOOLWINDOW) && !style.contains(WS_CHILD)))
            && !IsZoomed(hwnd).as_bool()
            && !covers_screen
            && (frame.right - frame.left) as f32 >= s.px(MIN_WINDOW_DIP.0)
            && (frame.bottom - frame.top) as f32 >= s.px(MIN_WINDOW_DIP.1)
            && frame.top as f32 > r.top as f32 + s.px(WINDOW_PILE_DIP)
            && frame.top < r.bottom
            && frame.right > r.left
            && frame.left < r.right;
        let side = (frame.right - frame.left).min(frame.bottom - frame.top) as f32;
        let radius = match class.as_str() {
            "SeelenNativeAppFolder" if own_snowy => (side * FOLDER_CORNER_RATIO).round(),
            "SeelenNativeClock" if own_snowy => s.px(CLOCK_CORNER_DIP),
            _ => s.px(WINDOW_CORNER_DIP),
        };
        Some(WindowInfo {
            frame,
            snowy,
            radius,
        })
    }
}

/// The shell's desktop window (wallpaper and icons).
fn is_desktop_window(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) }.as_bool() && class_name(hwnd) == "Progman"
}

fn frame_of(hwnd: HWND) -> Option<RECT> {
    let mut frame = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame as *mut RECT as _,
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() && unsafe { GetWindowRect(hwnd, &mut frame) }.is_err() {
        return None;
    }
    Some(frame)
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as _,
            size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
}

/// A window that still exists but is cloaked (another virtual desktop): its snow waits.
fn is_cloaked_window(key: isize) -> bool {
    let hwnd = HWND(key as _);
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
        && unsafe { !IsIconic(hwnd).as_bool() }
        && is_cloaked(hwnd)
}

fn class_name(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..len.max(0) as usize])
}

/// The window in front covers the whole primary monitor (a game, a video).
fn foreground_is_fullscreen(screen: &RECT) -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return false;
        }
        if matches!(class_name(hwnd).as_str(), "Progman" | "WorkerW") {
            return false;
        }
        // our own full-screen layers (wallpaper, launcher) are not games or videos
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
        rect.left <= screen.left
            && rect.top <= screen.top
            && rect.right >= screen.right
            && rect.bottom >= screen.bottom
            && !is_see_through(hwnd, ex)
    }
}

/// A layered window drawn with per-pixel alpha, a color key or partial opacity: the screen
/// behind it shows through (screen recorder frames, drawing overlays). Games and videos in full
/// screen are not layered.
fn is_see_through(hwnd: HWND, ex: WINDOW_EX_STYLE) -> bool {
    if !ex.contains(WS_EX_LAYERED) {
        return false;
    }
    let mut alpha = 255u8;
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
    // fails for windows drawn with UpdateLayeredWindow (per-pixel alpha)
    let set = unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) };
    set.is_err() || flags.contains(LWA_COLORKEY) || (flags.contains(LWA_ALPHA) && alpha < 255)
}

fn intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// How to play, in Seelen's own dialog. Shown from another thread: the dialog widget may need
/// to start its webview, and the snow thread must keep running meanwhile.
fn show_help() {
    use seelen_core::state::{CssStyles, Dialog, DialogContent};
    const LINES: [&str; 7] = [
        "눈이 화면에 내리고, 창 윗면과 독 위에 쌓여요.",
        "창을 옮기면 쌓인 눈이 흩날리고, 창을 닫거나 최소화하면 우수수 떨어져요.",
        "눈이 두툼하게 쌓인 곳에 마우스를 올리면 장갑이 나와요. 누르면 눈을 한 줌 떠요.",
        "눈덩이를 쥔 채 눈 위로 끌면 굴러가며 커지고, 놓으면 던져져요.",
        "눈덩이를 다른 눈덩이 위에 떨어뜨리면 눈사람이 돼요. 눈사람도 잡아서 던질 수 있어요.",
        "제설차 부르기: 제설차가 독 위의 눈을 밀어내요.",
        "트레이의 눈송이 아이콘에서 눈 양, 눈사람, 제설차, 치우기, 끝내기를 고를 수 있어요.",
    ];
    std::thread::spawn(|| {
        let text = |value: &str| DialogContent::Text {
            value: value.to_owned(),
            styles: None,
        };
        let dialog = Dialog {
            width: 480.0,
            height: 440.0,
            title: vec![DialogContent::Group {
                items: vec![
                    DialogContent::Icon {
                        name: "FaSnowflake".to_owned(),
                        styles: Some(CssStyles::new().add("height", "1.2rem")),
                    },
                    text("눈 내리는 화면 사용법"),
                ],
                styles: Some(CssStyles::new().add("alignItems", "center")),
            }],
            content: LINES.iter().map(|line| text(line)).collect(),
            footer: vec![DialogContent::Button {
                skin: Some("solid".to_owned()),
                inner: vec![text("알겠어요")],
                on_click: "exit".to_owned(),
                styles: None,
            }],
            ..Default::default()
        };
        crate::widgets::trigger_dialog_backend(dialog).log_error();
    });
}

/// Scale by (`sx`, `sy`), then move by (`tx`, `ty`).
fn affine(sx: f32, sy: f32, tx: f32, ty: f32) -> windows_numerics::Matrix3x2 {
    windows_numerics::Matrix3x2 {
        M11: sx,
        M12: 0.0,
        M21: 0.0,
        M22: sy,
        M31: tx,
        M32: ty,
    }
}

fn seconds(value: f32) -> TimeSpan {
    TimeSpan {
        Duration: (value.max(0.0) * 10_000_000.0) as i64,
    }
}

fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

const CLEAR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

/// Redraws a pile into its surface: a soft white mound with a faint blue outline (visible on
/// white windows), cut where other windows cover it.
fn draw_pile(graphics: &Graphics, c: &Compositor, view: &mut PileView, s: &Screen) -> Result<()> {
    view.dirty = false;
    let (width, height) = view.size();
    let reuse = view.surface.as_ref().is_some_and(|surface| {
        surface
            .Size()
            .is_ok_and(|size| size.Width == width && size.Height == height)
    });
    if !reuse {
        let surface = graphics.device.CreateDrawingSurface(
            Size {
                Width: width,
                Height: height,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        view.sprite.SetSize(Vector2 {
            X: width,
            Y: height,
        })?;
        view.sprite
            .SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
        view.sprite.SetOffset(view.offset(s))?;
        view.surface = Some(surface);
    }
    let Some(surface) = view.surface.as_ref() else {
        return Ok(());
    };
    let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
    let mut offset = POINT::default();
    unsafe {
        let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
        let result = (|| -> Result<()> {
            dc.Clear(Some(&CLEAR));
            if view.pile.is_empty() {
                return Ok(());
            }
            let (ox, oy) = (offset.x as f32, offset.y as f32);
            // the straight top edge, and the outline it bends into at rounded corners
            let base = oy + view.lift();
            let pile_width = view.pile.width();
            let ground = |x: f32| base + corner_drop(x, pile_width, view.radius);
            let step = view.pile.step();
            let heights = view.pile.heights();
            let column_x = |i: usize| (i as f32 + 0.5) * step;
            let point = |i: usize| Vector2 {
                X: ox + column_x(i),
                Y: ground(column_x(i)) - heights[i],
            };

            // the outline of the top, shared by the fill and the stroke
            let trace = |sink: &ID2D1GeometrySink| {
                for i in 0..heights.len().saturating_sub(1) {
                    let (p, q) = (point(i), point(i + 1));
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: p,
                        point2: Vector2 {
                            X: (p.X + q.X) / 2.0,
                            Y: (p.Y + q.Y) / 2.0,
                        },
                    });
                }
                let last = point(heights.len() - 1);
                sink.AddLine(last);
                last
            };

            // snow from the left end over the top and back along the outline it rests on
            let fill = graphics.factory.CreatePathGeometry()?;
            let sink = fill.Open()?;
            sink.BeginFigure(
                Vector2 {
                    X: ox,
                    Y: ground(0.0),
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            sink.AddLine(point(0));
            trace(&sink);
            sink.AddLine(Vector2 {
                X: ox + pile_width,
                Y: ground(pile_width),
            });
            for i in (0..heights.len()).rev() {
                sink.AddLine(Vector2 {
                    X: ox + column_x(i),
                    Y: ground(column_x(i)),
                });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;

            let rt: &ID2D1RenderTarget = &dc;
            let px = |dip: f32| s.px(dip);

            // a soft shadow on the window right under the snow
            let shadow = dc.CreateSolidColorBrush(&color(0.16, 0.22, 0.34, 0.09), None)?;
            rt.SetTransform(&affine(1.0, 1.0, 0.0, px(1.4)));
            dc.FillGeometry(&fill, &shadow, None);
            // the grains hanging over the edge cast it too
            let unit = D2D1_ELLIPSE {
                point: Vector2 { X: 0.0, Y: 0.0 },
                radiusX: 1.0,
                radiusY: 1.0,
            };
            let drip_at = |d: &Drip| {
                let h = view.pile.height_at(d.x);
                let r = d.radius.min(h * 0.5);
                let hang = d.sag * (h * 0.22).min(px(2.5));
                (r, ox + d.x, ground(d.x) - r * 0.35 + hang)
            };
            for d in &view.texture.drips {
                let (r, x, y) = drip_at(d);
                if r >= px(0.5) {
                    rt.SetTransform(&affine(r, r, x, y + px(1.4)));
                    dc.FillEllipse(&unit, &shadow);
                }
            }
            rt.SetTransform(&affine(1.0, 1.0, 0.0, 0.0));

            // the body: white on top, cooler toward the ground
            let stops = rt.CreateGradientStopCollection(
                &[
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: color(1.0, 1.0, 1.0, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: color(0.90, 0.93, 0.97, 1.0),
                    },
                ],
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let shade = rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 {
                        X: 0.0,
                        Y: base - view.pile.max(),
                    },
                    endPoint: Vector2 {
                        X: 0.0,
                        Y: oy + height,
                    },
                },
                None,
                &stops,
            )?;
            dc.FillGeometry(&fill, &shade, None);

            // where the snow's top is at `x`, and how thick it is there
            let top_at = |x: f32| {
                let h = view.pile.height_at(x);
                (ground(x) - h, h)
            };
            let texture = &view.texture;

            // grains: bright crystals and specks of shade inside the snow
            let speck = dc.CreateSolidColorBrush(&color(0.72, 0.80, 0.91, 0.22), None)?;
            let crystal = dc.CreateSolidColorBrush(&color(1.0, 1.0, 1.0, 0.95), None)?;
            for g in &texture.grains {
                let (top, h) = top_at(g.x);
                if h < px(2.0) {
                    continue;
                }
                let r = g.radius.min(h * 0.25);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 {
                            X: ox + g.x,
                            Y: top + g.depth * h,
                        },
                        radiusX: r,
                        radiusY: r,
                    },
                    if g.bright { &crystal } else { &speck },
                );
            }

            // lumps along the crest, lit from the top left: the top turns bumpy
            let lump_stops = rt.CreateGradientStopCollection(
                &[
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: color(1.0, 1.0, 1.0, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 0.6,
                        color: color(0.98, 0.99, 1.0, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 0.88,
                        color: color(0.91, 0.94, 0.98, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: color(0.88, 0.92, 0.97, 0.0),
                    },
                ],
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            // a unit circle, scaled and moved into place for every lump
            let lump = rt.CreateRadialGradientBrush(
                &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: Vector2 { X: 0.0, Y: 0.0 },
                    gradientOriginOffset: Vector2 { X: -0.35, Y: -0.45 },
                    radiusX: 1.0,
                    radiusY: 1.0,
                },
                None,
                &lump_stops,
            )?;
            for c in &texture.clumps {
                let (top, h) = top_at(c.x);
                let r = c.radius.min(h * 0.55);
                if r < px(0.5) {
                    continue;
                }
                rt.SetTransform(&affine(r, r, ox + c.x, top + r * 0.45));
                dc.FillEllipse(&unit, &lump);
            }
            // grains hanging over the edge under the snow, more where it is thick
            for d in &texture.drips {
                let (r, x, y) = drip_at(d);
                if r >= px(0.5) {
                    rt.SetTransform(&affine(r, r, x, y));
                    dc.FillEllipse(&unit, &lump);
                }
            }
            rt.SetTransform(&affine(1.0, 1.0, 0.0, 0.0));

            // a few glints near the top
            let line = px(0.55).max(0.8);
            for g in &texture.sparkles {
                let (top, h) = top_at(g.x);
                if h < px(3.0) {
                    continue;
                }
                let (x, y) = (ox + g.x, top + g.depth * h);
                dc.DrawLine(
                    Vector2 {
                        X: x - g.size,
                        Y: y,
                    },
                    Vector2 {
                        X: x + g.size,
                        Y: y,
                    },
                    &crystal,
                    line,
                    None,
                );
                dc.DrawLine(
                    Vector2 {
                        X: x,
                        Y: y - g.size * 1.3,
                    },
                    Vector2 {
                        X: x,
                        Y: y + g.size * 1.3,
                    },
                    &crystal,
                    line,
                    None,
                );
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: x, Y: y },
                        radiusX: px(0.7),
                        radiusY: px(0.7),
                    },
                    &crystal,
                );
            }

            // cut where windows above cover it
            if !view.covers.is_empty() {
                let clear = dc.CreateSolidColorBrush(&CLEAR, None)?;
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                let sprite_top = view.sprite_top(s);
                for r in &view.covers {
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: ox + (r.left - view.left) as f32,
                            top: oy + r.top as f32 - sprite_top,
                            right: ox + (r.right - view.left) as f32,
                            bottom: oy + r.bottom as f32 - sprite_top,
                        },
                        &clear,
                    );
                }
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            }
            Ok(())
        })();
        interop.EndDraw()?;
        result?;
    }
    Ok(())
}

enum DotLook {
    /// Soft glowing flake.
    Flake,
    /// Firm lump of snow with a little shade.
    Chunk,
}

/// A round dot drawn once and stretched to every flake or chunk size.
fn dot_brush(
    c: &Compositor,
    graphics: &Graphics,
    look: DotLook,
) -> Result<CompositionSurfaceBrush> {
    const SIZE: f32 = 32.0;
    let surface = graphics.device.CreateDrawingSurface(
        Size {
            Width: SIZE,
            Height: SIZE,
        },
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        DirectXAlphaMode::Premultiplied,
    )?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
    let mut offset = POINT::default();
    unsafe {
        let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
        let result = (|| -> Result<()> {
            dc.Clear(Some(&CLEAR));
            let center = Vector2 {
                X: offset.x as f32 + SIZE / 2.0,
                Y: offset.y as f32 + SIZE / 2.0,
            };
            let stops: &[D2D1_GRADIENT_STOP] = match look {
                DotLook::Flake => &[
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: color(1.0, 1.0, 1.0, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 0.5,
                        color: color(1.0, 1.0, 1.0, 0.85),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: color(1.0, 1.0, 1.0, 0.0),
                    },
                ],
                DotLook::Chunk => &[
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: color(1.0, 1.0, 1.0, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 0.7,
                        color: color(0.93, 0.95, 0.98, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 0.9,
                        color: color(0.80, 0.86, 0.94, 1.0),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: color(0.80, 0.86, 0.94, 0.0),
                    },
                ],
            };
            let rt: &ID2D1RenderTarget = &dc;
            let collection =
                rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let brush = rt.CreateRadialGradientBrush(
                &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center,
                    gradientOriginOffset: Vector2 { X: -3.0, Y: -3.0 },
                    radiusX: SIZE / 2.0,
                    radiusY: SIZE / 2.0,
                },
                None,
                &collection,
            )?;
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: center,
                    radiusX: SIZE / 2.0,
                    radiusY: SIZE / 2.0,
                },
                &brush,
            );
            Ok(())
        })();
        interop.EndDraw()?;
        result?;
    }
    Ok(c.CreateSurfaceBrushWithSurface(&surface)?)
}

/// Draws a layer's flakes into its picture (`width` x `tile` px at `o`): the same soft dot as
/// `dot_brush(DotLook::Flake)`, at each flake's size and opacity, shifted right by `margin` (the
/// sway room) and wrapped over the top and bottom edges so the picture repeats without a seam.
fn draw_flakes(
    dc: &ID2D1DeviceContext,
    o: Vector2,
    margin: f32,
    (width, tile): (f32, f32),
    flakes: &[flakes::Flake],
) -> Result<()> {
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: color(1.0, 1.0, 1.0, 1.0),
        },
        D2D1_GRADIENT_STOP {
            position: 0.5,
            color: color(1.0, 1.0, 1.0, 0.85),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: color(1.0, 1.0, 1.0, 0.0),
        },
    ];
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        let collection =
            rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let brush = rt.CreateRadialGradientBrush(
            &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center: o,
                gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
                radiusX: 1.0,
                radiusY: 1.0,
            },
            None,
            &collection,
        )?;
        // the picture sits in an atlas: never draw outside it
        dc.PushAxisAlignedClip(
            &D2D_RECT_F {
                left: o.X,
                top: o.Y,
                right: o.X + width,
                bottom: o.Y + tile,
            },
            D2D1_ANTIALIAS_MODE_ALIASED,
        );
        for flake in flakes {
            let radius = flake.size / 2.0;
            // the dot's highlight sits up and left of its middle (3 px of 32)
            let highlight = -flake.size * 3.0 / 32.0;
            brush.SetOpacity(flake.opacity);
            brush.SetRadiusX(radius);
            brush.SetRadiusY(radius);
            brush.SetGradientOriginOffset(Vector2 {
                X: highlight,
                Y: highlight,
            });
            for y in flakes::copies(flake.y, radius, tile) {
                let center = Vector2 {
                    X: o.X + margin + flake.x,
                    Y: o.Y + y,
                };
                brush.SetCenter(center);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: radius,
                        radiusY: radius,
                    },
                    &brush,
                );
            }
        }
        dc.PopAxisAlignedClip();
    }
    Ok(())
}

/// The tray icon: a white snowflake, `size` px.
fn snowflake_icon(size: i32) -> Result<HICON> {
    let pixels = snowflake_pixels(size as usize);
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        if bits.is_null() {
            let _ = DeleteObject(color.into());
            return Err("no icon bitmap".into());
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
        let mask = CreateBitmap(size, size, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        Ok(icon?)
    }
}
