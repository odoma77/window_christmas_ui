//! Folder thread: owns the desktop window, the DispatcherQueue and the compositor visual tree.
//!
//! Collapsed, the window is exactly the tile and sits at the bottom of the z-order (a desktop
//! widget). Opening resizes it once to cover the tile and the panel, brings it to the front and
//! lets the compositor zoom the panel out of the tile; closing zooms back and only then shrinks
//! the window again. No per-frame window resizing (the stutter of the WPF widget).

use std::{
    path::Path,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use seelen_core::state::WegGlassMode;
use windows::{
    Foundation::TypedEventHandler,
    UI::Composition::*,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Dwm::{
            DWMWA_USE_HOSTBACKDROPBRUSH, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
            DwmSetWindowAttribute,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW,
            GetFileVersionInfoSizeW, GetFileVersionInfoW, INVALID_FILE_ATTRIBUTES,
            SetFileAttributesW, VerQueryValueW,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Ole::{OleInitialize, OleUninitialize, RegisterDragDrop, RevokeDragDrop},
            SystemServices::MK_LBUTTON,
            WinRT::{
                Composition::ICompositorDesktopInterop, CreateDispatcherQueueController,
                DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
                RO_INIT_SINGLETHREADED, RoInitialize,
            },
        },
        UI::{
            Input::KeyboardAndMouse::{
                ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
            },
            Shell::{SHCNE_ATTRIBUTES, SHCNE_UPDATEDIR, SHCNF_PATHW, SHChangeNotify},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCWSTR, w},
};
use windows_numerics::{Vector2, Vector3};

use super::{
    FolderConfig, FolderItem, FolderModel, PAGE_SIZE,
    actions::{MENU_OPEN, MenuTarget, show_menu},
    compute_model, launch,
    paging::{self, TouchpadSwipe},
    windows_dnd::{DropTarget, drag_out},
};
use crate::{
    error::{Result, ResultLogExt},
    utils::spawn_named_thread,
    widgets::native_glass::{
        windows_clear::ClearGlass,
        windows_icons::{IconCache, TextStyle},
        windows_paint::{GlassSpec, glass_panel, rgba, rounded_sprite},
    },
};

const WM_FOLDER_REFRESH: u32 = WM_APP + 1;
const WM_FOLDER_QUIT: u32 = WM_APP + 2;
/// Close the opened folder (posted on deactivation).
const WM_FOLDER_COLLAPSE: u32 = WM_APP + 3;
/// The close animation finished; `wparam` is the generation it belongs to.
const WM_FOLDER_COLLAPSED: u32 = WM_APP + 4;
/// A droppable drag entered (`wparam` 1) or left (0) the folder.
const WM_FOLDER_DROP_HOVER: u32 = WM_APP + 5;
/// A context menu of the folder closed.
const WM_FOLDER_MENU_CLOSED: u32 = WM_APP + 6;
/// Sent after `TrackMouseEvent(TME_LEAVE)` when the cursor leaves the window (winuser.h).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Mouse travel (px) that turns a press into a drag.
const DRAG_THRESHOLD: f32 = 6.0;
const ZOOM_OPEN_MS: i64 = 280;
/// About one frame: the opened folder's window is on screen before its zoom starts.
const OPEN_START_DELAY_MS: i64 = 16;
const ZOOM_CLOSE_MS: i64 = 230;
const PAGE_SLIDE_MS: i64 = 260;
/// Horizontal travel (DIP) of a swipe on the opened folder that turns the page.
const SWIPE_DIP: f32 = 40.0;
/// One wheel notch; flicks closer than the pause turn a single page.
const WHEEL_NOTCH: i32 = 120;
const WHEEL_PAUSE: Duration = Duration::from_millis(350);
/// Counts a minute of use of the foreground app, for the usage order.
const USAGE_TIMER: usize = 1;
const USAGE_INTERVAL_MS: u32 = 60_000;
/// One look at the layout again shortly after starting, once the other widgets are up.
const SETTLE_TIMER: usize = 3;
const SETTLE_AFTER_MS: u32 = 4_000;
/// A touchpad swipe is over when its wheel messages stop for this long.
const SWIPE_TIMER: usize = 2;
const SWIPE_END_MS: u32 = 140;

const TILE_CLASS: PCWSTR = w!("SeelenNativeAppFolder");
const PANEL_CLASS: PCWSTR = w!("SeelenNativeAppFolderPanel");

static FOLDER_HWND: AtomicIsize = AtomicIsize::new(0);
/// Read by the window procedure: an opened folder is a normal, activatable front window.
static EXPANDED: AtomicBool = AtomicBool::new(false);

pub fn post_refresh() {
    let hwnd = FOLDER_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as _)),
                WM_FOLDER_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub fn post_menu_closed() {
    let hwnd = FOLDER_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as _)),
                WM_FOLDER_MENU_CLOSED,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub fn is_visible(hwnd: isize) -> bool {
    unsafe { IsWindowVisible(HWND(hwnd as _)) }.as_bool()
}

pub struct FolderThread {
    hwnd: isize,
    join: Option<JoinHandle<()>>,
}

impl FolderThread {
    pub fn spawn() -> Self {
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<isize>(1);
        let join = spawn_named_thread("Native App Folder", move || {
            if let Err(err) = run(ready_tx) {
                log::error!("Native app folder thread failed: {err:?}");
            }
            FOLDER_HWND.store(0, Ordering::Release);
        });
        let hwnd = ready_rx.recv().unwrap_or(0);
        Self {
            hwnd,
            join: Some(join),
        }
    }
}

impl Drop for FolderThread {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                PostMessageW(
                    Some(HWND(self.hwnd as _)),
                    WM_FOLDER_QUIT,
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
    unsafe {
        // OLE (drag and drop) needs its own STA initialization; WinRT then joins that STA
        OleInitialize(None)?;
        let _ = RoInitialize(RO_INIT_SINGLETHREADED);
    }
    let _queue = unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })?
    };

    let hwnd = create_window(TILE_CLASS, Some(tile_wndproc), WS_EX_NOACTIVATE)?;
    let panel_hwnd = create_window(PANEL_CLASS, Some(panel_wndproc), Default::default())?;
    FOLDER_HWND.store(hwnd.0 as isize, Ordering::Release);
    let _ = ready.send(hwnd.0 as isize);

    // the vault stays out of sight on the desktop while the folder shows it
    let vault = super::vault_dir();
    set_hidden(&vault, true);

    let mut folder = Folder::new(hwnd, panel_hwnd)?;
    folder.refresh().log_error();
    let drop_target = DropTarget::create(hwnd, WM_FOLDER_DROP_HOVER);
    unsafe {
        RegisterDragDrop(hwnd, &drop_target).log_error();
        RegisterDragDrop(panel_hwnd, &drop_target).log_error();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), USAGE_TIMER, USAGE_INTERVAL_MS, None);
        // in case the work area change of the starting top bar went unnoticed
        SetTimer(Some(hwnd), SETTLE_TIMER, SETTLE_AFTER_MS, None);
    }
    log::info!("Native app folder started");

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let ours = msg.hwnd == hwnd || msg.hwnd == panel_hwnd;
        let (x, y) = (
            (msg.lParam.0 & 0xFFFF) as i16 as f32,
            ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as f32,
        );
        match msg.message {
            WM_FOLDER_QUIT => break,
            WM_FOLDER_REFRESH => {
                let mut extra = MSG::default();
                while unsafe {
                    PeekMessageW(
                        &mut extra,
                        Some(hwnd),
                        WM_FOLDER_REFRESH,
                        WM_FOLDER_REFRESH,
                        PM_REMOVE,
                    )
                }
                .as_bool()
                {}
                folder.refresh().log_error();
            }
            WM_FOLDER_COLLAPSE => folder.collapse().log_error(),
            WM_FOLDER_COLLAPSED => folder.on_collapsed(msg.wParam.0 as u64).log_error(),
            WM_FOLDER_DROP_HOVER => folder.set_drop_hover(msg.wParam.0 != 0),
            WM_FOLDER_MENU_CLOSED => folder.on_menu_closed().log_error(),
            WM_RBUTTONUP if ours => folder.on_right_click(x, y),
            WM_LBUTTONDOWN if ours => folder.on_press(x, y),
            WM_MOUSEMOVE if ours => {
                let button = msg.wParam.0 & MK_LBUTTON.0 as usize != 0;
                folder.on_mouse_move(x, y, button).log_error()
            }
            WM_MOUSELEAVE if ours => folder.on_mouse_leave(),
            WM_LBUTTONUP if ours => folder.on_release(x, y).log_error(),
            WM_KEYDOWN if msg.wParam.0 == VK_ESCAPE.0 as usize => folder.collapse().log_error(),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if ours => {
                let delta = ((msg.wParam.0 >> 16) & 0xFFFF) as i16 as i32;
                // wheel down and swipe right go forward
                let forward = if msg.message == WM_MOUSEWHEEL {
                    -delta
                } else {
                    delta
                };
                folder
                    .on_wheel(forward, msg.message == WM_MOUSEHWHEEL)
                    .log_error()
            }
            WM_TIMER if ours && msg.wParam.0 == USAGE_TIMER => folder.on_usage_tick().log_error(),
            WM_TIMER if ours && msg.wParam.0 == SWIPE_TIMER => folder.on_swipe_end().log_error(),
            WM_TIMER if ours && msg.wParam.0 == SETTLE_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), SETTLE_TIMER);
                }
                folder.refresh().log_error()
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

    FOLDER_HWND.store(0, Ordering::Release);
    EXPANDED.store(false, Ordering::Release);
    drop(folder);
    // back to a plain desktop folder once the widget is gone
    set_hidden(&super::vault_dir(), false);
    unsafe {
        let _ = KillTimer(Some(hwnd), USAGE_TIMER);
        RevokeDragDrop(hwnd).log_error();
        RevokeDragDrop(panel_hwnd).log_error();
        let _ = DestroyWindow(panel_hwnd);
        let _ = DestroyWindow(hwnd);
        OleUninitialize();
    }
    log::info!("Native app folder stopped");
    Ok(())
}

/// The tile and the opened folder are two windows, so that the tile never moves or resizes
/// when the folder opens or closes (a window resize and a visual change can't be shown in the
/// same frame: that made the tile jump for a frame).
fn create_window(class_name: PCWSTR, proc: WNDPROC, extra_style: WINDOW_EX_STYLE) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: instance.into(),
            lpszClassName: class_name,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&class);

        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | extra_style,
            class_name,
            w!("Seelen App Folder"),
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
        let enabled: i32 = 1;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            &enabled as *const i32 as _,
            size_of::<i32>() as u32,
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

/// The tile: a desktop widget, never activated, always at the bottom under the app windows.
extern "system" fn tile_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
            // The work area changed (the top bar reserved its space, often after the folder
            // started; a monitor or scale changed): the desktop grid moved, the tile follows.
            WM_SETTINGCHANGE if wparam.0 == SPI_SETWORKAREA.0 as usize => {
                let _ = PostMessageW(Some(hwnd), WM_FOLDER_REFRESH, WPARAM(0), LPARAM(0));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                let _ = PostMessageW(Some(hwnd), WM_FOLDER_REFRESH, WPARAM(0), LPARAM(0));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // Windows is shutting down: leave the vault visible, as without the widget
            WM_ENDSESSION if wparam.0 != 0 => {
                super::on_app_exit();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// The opened folder: a front window that closes when the focus goes elsewhere (click
/// outside, app launched), but not to its own context menu.
extern "system" fn panel_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ACTIVATE
                if EXPANDED.load(Ordering::Acquire)
                    && (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE
                    && !MENU_OPEN.load(Ordering::Acquire) =>
            {
                let _ = PostMessageW(Some(hwnd), WM_FOLDER_COLLAPSE, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// =============================================================================

/// An app cell of the opened folder, in window client px (same place on every page).
struct Hit {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    page: usize,
    index: usize,
    highlight: SpriteVisual,
}

/// A page dot of the opened folder, in window client px.
struct Dot {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    visual: SpriteVisual,
}

/// The opened folder's window: over the tile and the panel.
#[derive(Debug, Clone, Copy)]
struct OpenGeometry {
    /// Window rect on screen: the union of tile and panel.
    window: (i32, i32, i32, i32),
    /// Panel origin in that window.
    panel_offset: Vector3,
}

struct Folder {
    /// The tile window: fixed while the folder opens and closes.
    hwnd: HWND,
    /// The opened folder's window, hidden while closed.
    panel_hwnd: HWND,
    compositor: Compositor,
    _target: Desktop::DesktopWindowTarget,
    _panel_target: Desktop::DesktopWindowTarget,
    panel_root: ContainerVisual,
    /// The collapsed tile: glass and mini icons.
    tile: ContainerVisual,
    tile_content: Option<ContainerVisual>,
    tile_clear: Option<ClearGlass>,
    /// The opened folder, built on open and dropped on close.
    panel: Option<ContainerVisual>,
    panel_clear: Option<ClearGlass>,
    hits: Vec<Hit>,
    hovered: Option<usize>,
    tracking_mouse: bool,
    icons: IconCache,
    model: Option<FolderModel>,
    open: Option<OpenGeometry>,
    /// Bumped on every open/close, so a late "closed" of an older close is ignored.
    generation: u64,
    /// Left button held on the folder: where, and on which app (opened folder).
    press: Option<Press>,
    /// The collapsed tile follows the mouse.
    dragging_tile: bool,
    /// Brightens the tile while files are dragged over it.
    tile_glow: Option<SpriteVisual>,
    /// Pages of the opened folder: shown page, count, the strip holding them side by side.
    page: usize,
    pages: usize,
    strip: Option<ContainerVisual>,
    dots: Vec<Dot>,
    /// Names and page dots: not on the collapsed tile, so they fade in as the folder opens.
    fading: Vec<ContainerVisual>,
    /// Wheel travel not yet turned into a page, and when the last page turn by wheel was.
    wheel: i32,
    wheel_turned: Option<Instant>,
    touchpad: TouchpadSwipe,
}

#[derive(Debug, Clone, Copy)]
struct Press {
    x: f32,
    y: f32,
    /// Cursor (screen) and window origin when pressed, to move the tile.
    cursor: POINT,
    window: (i32, i32),
    /// Hit index of the pressed app.
    app: Option<usize>,
}

impl Folder {
    fn new(hwnd: HWND, panel_hwnd: HWND) -> Result<Self> {
        let compositor = Compositor::new()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let tile = compositor.CreateContainerVisual()?;
        target.SetRoot(&tile)?;
        // one compositor for both windows: their animations run in the same frames
        let panel_target = unsafe { interop.CreateDesktopWindowTarget(panel_hwnd, true)? };
        let panel_root = compositor.CreateContainerVisual()?;
        panel_target.SetRoot(&panel_root)?;
        let icons = IconCache::new(&compositor)?;
        Ok(Self {
            hwnd,
            panel_hwnd,
            compositor,
            _target: target,
            _panel_target: panel_target,
            panel_root,
            tile,
            tile_content: None,
            tile_clear: None,
            panel: None,
            panel_clear: None,
            hits: Vec::new(),
            hovered: None,
            tracking_mouse: false,
            icons,
            model: None,
            open: None,
            generation: 0,
            press: None,
            dragging_tile: false,
            tile_glow: None,
            page: 0,
            pages: 1,
            strip: None,
            dots: Vec::new(),
            fading: Vec::new(),
            wheel: 0,
            wheel_turned: None,
            touchpad: TouchpadSwipe::default(),
        })
    }

    /// Every minute: count the use of the foreground app; closed, show the new order.
    fn on_usage_tick(&mut self) -> Result<()> {
        let Some(model) = &self.model else {
            return Ok(());
        };
        if super::record_foreground_minute(&model.items) && self.open.is_none() {
            self.refresh()?;
        }
        Ok(())
    }

    fn refresh(&mut self) -> Result<()> {
        let mut model = compute_model()?;
        if self.open.is_some()
            && let Some(previous) = &self.model
        {
            // keep the order the user is looking at; the usage order applies once closed
            let position = |item: &FolderItem| {
                previous
                    .items
                    .iter()
                    .position(|p| p.path == item.path)
                    .unwrap_or(usize::MAX)
            };
            model.items.sort_by_key(position);
        }
        if self.model.as_ref() == Some(&model) {
            return Ok(());
        }
        let previous = self.model.take();
        let config_changed = previous.as_ref().map(|m| m.config) != Some(model.config);
        if config_changed {
            self.build_tile(&model.config)?;
        }
        self.build_mini_icons(&model.config, &model.items)?;
        self.model = Some(model);
        if config_changed {
            self.place_tile()?;
        }
        if self.open.is_some() {
            // the folder changed while open: lay it out again, without animation
            self.build_panel()?;
            self.place_open(false)?;
        } else {
            self.prepare_panel()?;
        }
        Ok(())
    }

    /// While closed, the opened folder is built ahead of time (resting small and transparent
    /// in its hidden window), so opening only has to animate. Clear glass captures the screen
    /// as long as it exists, so in that mode it is built when opening instead.
    fn prepare_panel(&mut self) -> Result<()> {
        let clear = self
            .model
            .as_ref()
            .is_some_and(|m| m.config.glass == WegGlassMode::Clear);
        if clear {
            self.drop_panel()
        } else {
            self.build_panel()
        }
    }

    fn drop_panel(&mut self) -> Result<()> {
        if let Some(panel) = self.panel.take() {
            self.panel_root.Children()?.Remove(&panel)?;
        }
        self.panel_clear = None;
        self.hits.clear();
        self.dots.clear();
        self.fading.clear();
        self.strip = None;
        Ok(())
    }

    /// The opened folder's start: the tile's size and place, transparent, on the first page.
    fn rest_panel(&mut self) -> Result<()> {
        let (Some(panel), Some(model)) = (&self.panel, &self.model) else {
            return Ok(());
        };
        let start = model.config.tile as f32 / model.config.panel.side as f32;
        panel.SetScale(Vector3 {
            X: start,
            Y: start,
            Z: 1.0,
        })?;
        panel.SetOpacity(0.0)?;
        for layer in &self.fading {
            layer.SetOpacity(0.0)?;
        }
        if let Some(strip) = &self.strip {
            strip.StopAnimation(&HSTRING::from("Offset"))?;
            strip.SetOffset(Vector3 {
                X: 0.0,
                Y: 0.0,
                Z: 0.0,
            })?;
        }
        self.page = 0;
        for (n, dot) in self.dots.iter().enumerate() {
            dot.visual.SetOpacity(if n == 0 { 0.95 } else { 0.35 })?;
        }
        Ok(())
    }

    // ------------------------------ geometry ------------------------------

    fn place_tile(&mut self) -> Result<()> {
        let Some(config) = self.model.as_ref().map(|m| m.config) else {
            return Ok(());
        };
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_BOTTOM),
                config.x,
                config.y,
                config.tile,
                config.tile,
                SWP_NOACTIVATE,
            )?;
        }
        Ok(())
    }

    fn open_geometry(config: &FolderConfig) -> OpenGeometry {
        let p = config.panel;
        let left = config.x.min(p.x);
        let top = config.y.min(p.y);
        let right = (config.x + config.tile).max(p.x + p.side);
        let bottom = (config.y + config.tile).max(p.y + p.side);
        OpenGeometry {
            window: (left, top, right - left, bottom - top),
            panel_offset: Vector3 {
                X: (p.x - left) as f32,
                Y: (p.y - top) as f32,
                Z: 0.0,
            },
        }
    }

    /// Shows the opened folder's window over tile + panel, in front of the other windows.
    /// The tile window stays where it is.
    fn place_open(&mut self, activate: bool) -> Result<()> {
        let Some(config) = self.model.as_ref().map(|m| m.config) else {
            return Ok(());
        };
        let geometry = Self::open_geometry(&config);
        let (x, y, w, h) = geometry.window;
        if let Some(panel) = &self.panel {
            panel.SetOffset(geometry.panel_offset)?;
        }
        unsafe {
            SetWindowPos(
                self.panel_hwnd,
                Some(HWND_TOP),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            if activate {
                let _ = SetForegroundWindow(self.panel_hwnd);
            }
        }
        self.open = Some(geometry);
        Ok(())
    }

    /// The window that gets the mouse: the opened folder's while open, else the tile's.
    fn input_hwnd(&self) -> HWND {
        if self.open.is_some() {
            self.panel_hwnd
        } else {
            self.hwnd
        }
    }

    // ------------------------------ open / close ------------------------------

    fn expand(&mut self) -> Result<()> {
        if self.open.is_some() || self.model.is_none() {
            return Ok(());
        }
        let started = Instant::now();
        self.generation += 1;
        EXPANDED.store(true, Ordering::Release);
        self.tracking_mouse = false;
        if self.panel.is_none() {
            self.build_panel()?;
        }
        // like the tile, on the first page; fully transparent until the zoom starts, so
        // showing the window shows nothing yet
        self.rest_panel()?;
        self.zoom(true)?;
        self.place_open(true)?;
        log::trace!("App folder: opening took {:?}", started.elapsed());
        Ok(())
    }

    fn collapse(&mut self) -> Result<()> {
        if self.open.is_none() || !EXPANDED.load(Ordering::Acquire) {
            return Ok(());
        }
        self.generation += 1;
        self.set_hovered(None);
        // stop reacting as an open folder right away; the window shrinks after the zoom
        EXPANDED.store(false, Ordering::Release);
        self.zoom(false)
    }

    fn on_collapsed(&mut self, generation: u64) -> Result<()> {
        if generation != self.generation || EXPANDED.load(Ordering::Acquire) {
            return Ok(()); // opened again meanwhile
        }
        // the panel has shrunk onto the tile and faded: hide its window, the tile never moved
        unsafe {
            let _ = ShowWindow(self.panel_hwnd, SW_HIDE);
        }
        self.open = None;
        self.tracking_mouse = false;
        self.rest_panel()?;
        if self
            .model
            .as_ref()
            .is_some_and(|m| m.config.glass == WegGlassMode::Clear)
        {
            self.drop_panel()?;
        }
        // the usage order was held while the folder was open (a new order rebuilds the panel)
        self.refresh()
    }

    /// The panel grows out of the tile (or shrinks back into it) while the tile fades. Both
    /// have the same square layout, so at the small end the panel lies exactly on the tile.
    fn zoom(&self, open: bool) -> Result<()> {
        let (Some(panel), Some(model)) = (&self.panel, &self.model) else {
            return Ok(());
        };
        let config = model.config;
        let c = &self.compositor;
        let start = config.tile as f32 / config.panel.side as f32;
        // the fixed point C of the zoom maps the panel origin onto the tile origin T
        // (both in panel coordinates): C (1 - s) = T
        let tile_at = (
            (config.x - config.panel.x) as f32,
            (config.y - config.panel.y) as f32,
        );
        let keep = (1.0 - start).max(0.01);
        panel.SetCenterPoint(Vector3 {
            X: tile_at.0 / keep,
            Y: tile_at.1 / keep,
            Z: 0.0,
        })?;
        if open {
            panel.SetScale(Vector3 {
                X: start,
                Y: start,
                Z: 1.0,
            })?;
            panel.SetOpacity(0.0)?;
            for layer in &self.fading {
                layer.SetOpacity(0.0)?;
            }
        }

        // Opening starts at a moderate speed and settles (the old curve did a quarter of the
        // growth in the first frame: a jump); closing eases in and out.
        let easing = if open {
            c.CreateCubicBezierEasingFunction(
                windows_numerics::Vector2 { X: 0.3, Y: 0.55 },
                windows_numerics::Vector2 { X: 0.2, Y: 1.0 },
            )?
        } else {
            c.CreateCubicBezierEasingFunction(
                windows_numerics::Vector2 { X: 0.4, Y: 0.0 },
                windows_numerics::Vector2 { X: 0.2, Y: 1.0 },
            )?
        };
        let linear = c.CreateLinearEasingFunction()?;
        let duration = windows::Foundation::TimeSpan {
            Duration: if open { ZOOM_OPEN_MS } else { ZOOM_CLOSE_MS } * 10_000,
        };
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;

        let scale = c.CreateVector3KeyFrameAnimation()?;
        let target = if open { 1.0 } else { start };
        scale.InsertKeyFrameWithEasingFunction(
            1.0,
            Vector3 {
                X: target,
                Y: target,
                Z: 1.0,
            },
            &easing,
        )?;
        scale.SetDuration(duration)?;

        let fade = |to: f32| -> Result<ScalarKeyFrameAnimation> {
            let anim = c.CreateScalarKeyFrameAnimation()?;
            anim.InsertKeyFrameWithEasingFunction(1.0, to, &easing)?;
            anim.SetDuration(duration)?;
            Ok(anim)
        };
        // The tile and the panel swap only near the small end, where they lie on each other.
        // The tile (the window below) changes while the panel covers it, so the two never
        // show through each other half-faded.
        let swap = |from: f32, to: f32, start: f32, end: f32| -> Result<ScalarKeyFrameAnimation> {
            let anim = c.CreateScalarKeyFrameAnimation()?;
            anim.InsertKeyFrameWithEasingFunction(start, from, &linear)?;
            anim.InsertKeyFrameWithEasingFunction(end, to, &linear)?;
            if end < 1.0 {
                anim.InsertKeyFrameWithEasingFunction(1.0, to, &linear)?;
            }
            anim.SetDuration(duration)?;
            Ok(anim)
        };
        let (panel_fade, tile_fade) = if open {
            (swap(0.0, 1.0, 0.0, 0.2)?, swap(1.0, 0.0, 0.2, 0.35)?)
        } else {
            (swap(1.0, 0.0, 0.8, 1.0)?, swap(0.0, 1.0, 0.6, 0.8)?)
        };
        // Opening: the panel window has only just been shown, so start one frame later, holding
        // the start values until then, or the first visible frame would already be under way.
        let start_delay = windows::Foundation::TimeSpan {
            Duration: if open {
                OPEN_START_DELAY_MS * 10_000
            } else {
                0
            },
        };
        if open {
            scale.SetDelayTime(start_delay)?;
            for anim in [&panel_fade, &tile_fade] {
                anim.SetDelayTime(start_delay)?;
                anim.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
        }
        panel.StartAnimation(&HSTRING::from("Scale"), &scale)?;
        panel.StartAnimation(&HSTRING::from("Opacity"), &panel_fade)?;
        self.tile
            .StartAnimation(&HSTRING::from("Opacity"), &tile_fade)?;
        // names and dots come in during the second half of the opening, and leave first
        let names = fade(if open { 1.0 } else { 0.0 })?;
        let half = windows::Foundation::TimeSpan {
            Duration: duration.Duration / 2,
        };
        names.SetDuration(half)?;
        if open {
            names.SetDelayTime(windows::Foundation::TimeSpan {
                Duration: half.Duration + start_delay.Duration,
            })?;
        }
        for layer in &self.fading {
            layer.StartAnimation(&HSTRING::from("Opacity"), &names)?;
        }

        batch.End()?;
        if !open {
            let (hwnd, generation) = (self.hwnd.0 as isize, self.generation);
            batch.Completed(&TypedEventHandler::new(
                move |_, _: windows_core::Ref<CompositionBatchCompletedEventArgs>| {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd as _)),
                            WM_FOLDER_COLLAPSED,
                            WPARAM(generation as usize),
                            LPARAM(0),
                        );
                    }
                    Ok(())
                },
            ))?;
        }
        Ok(())
    }

    // ------------------------------ input ------------------------------

    fn on_press(&mut self, x: f32, y: f32) {
        let mut cursor = POINT::default();
        let mut rect = RECT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
            let _ = GetWindowRect(self.hwnd, &mut rect);
            SetCapture(self.input_hwnd());
        }
        self.dragging_tile = false;
        self.press = Some(Press {
            x,
            y,
            cursor,
            window: (rect.left, rect.top),
            app: self.open.and(self.hit(x, y)),
        });
    }

    /// A press without travel is a click: open the tile, launch an app, or close when outside.
    fn on_release(&mut self, x: f32, y: f32) -> Result<()> {
        unsafe {
            let _ = ReleaseCapture();
        }
        let Some(press) = self.press.take() else {
            return Ok(());
        };
        if self.dragging_tile {
            self.dragging_tile = false;
            let mut rect = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut rect);
            }
            return super::save_tile_position(rect.left, rect.top);
        }
        if self.open.is_none() {
            return self.expand();
        }
        if let Some(hit) = press.app.filter(|_| self.hit(x, y) == press.app) {
            let index = self.hits[hit].index;
            if let Some(item) = self.model.as_ref().and_then(|m| m.items.get(index)) {
                launch(&item.path);
            }
            return self.collapse();
        }
        if press.app.is_none() && self.in_panel(press.x, press.y) {
            // empty space of the panel: a swipe or a dot turns the page
            let (dx, dy) = (x - press.x, y - press.y);
            let swipe = SWIPE_DIP * self.scale();
            let page = if dx.abs() >= swipe && dx.abs() > dy.abs() {
                if dx < 0.0 {
                    self.page + 1
                } else {
                    self.page.saturating_sub(1)
                }
            } else {
                self.dot_at(x, y).unwrap_or(self.page)
            };
            return self.slide_to(page);
        }
        if !self.in_panel(x, y) {
            return self.collapse();
        }
        Ok(())
    }

    fn scale(&self) -> f32 {
        self.model.as_ref().map_or(1.0, |m| m.config.scale)
    }

    fn dot_at(&self, x: f32, y: f32) -> Option<usize> {
        self.dots
            .iter()
            .position(|d| x >= d.left && x < d.right && y >= d.top && y < d.bottom)
    }

    /// Shows page `page` (clamped), sliding the strip there.
    fn slide_to(&mut self, page: usize) -> Result<()> {
        let page = page.min(self.pages.saturating_sub(1));
        if page != self.page {
            self.set_hovered(None);
        }
        self.page = page;
        for (n, dot) in self.dots.iter().enumerate() {
            dot.visual
                .SetOpacity(if n == page { 0.95 } else { 0.35 })
                .log_error();
        }
        let (Some(strip), Some(model)) = (&self.strip, &self.model) else {
            return Ok(());
        };
        let c = &self.compositor;
        let easing = c.CreateCubicBezierEasingFunction(
            windows_numerics::Vector2 { X: 0.2, Y: 0.9 },
            windows_numerics::Vector2 { X: 0.25, Y: 1.0 },
        )?;
        let slide = c.CreateVector3KeyFrameAnimation()?;
        slide.InsertKeyFrameWithEasingFunction(
            1.0,
            Vector3 {
                X: -(page as f32) * model.config.panel.side as f32,
                Y: 0.0,
                Z: 0.0,
            },
            &easing,
        )?;
        slide.SetDuration(windows::Foundation::TimeSpan {
            Duration: PAGE_SLIDE_MS * 10_000,
        })?;
        strip.StartAnimation(&HSTRING::from("Offset"), &slide)?;
        Ok(())
    }

    /// While swiping, the pages follow the mouse (resisting past the first and last page).
    fn follow_swipe(&self, dx: f32) -> Result<()> {
        let (Some(strip), Some(model)) = (&self.strip, &self.model) else {
            return Ok(());
        };
        let outward = (self.page == 0 && dx > 0.0) || (self.page + 1 >= self.pages && dx < 0.0);
        let dx = if outward { dx * 0.3 } else { dx };
        strip.StopAnimation(&HSTRING::from("Offset"))?;
        strip.SetOffset(Vector3 {
            X: -(self.page as f32) * model.config.panel.side as f32 + dx,
            Y: 0.0,
            Z: 0.0,
        })?;
        Ok(())
    }

    /// Wheel travel. A two-finger touchpad swipe sideways drags the pages along with the
    /// fingers; a mouse wheel (and a vertical touchpad scroll) turns one page per notch/flick.
    fn on_wheel(&mut self, forward: i32, horizontal: bool) -> Result<()> {
        if self.open.is_none() || self.pages < 2 {
            return Ok(());
        }
        if horizontal && (self.touchpad.is_active() || paging::is_touchpad(forward)) {
            if !self.touchpad.is_active() {
                self.set_hovered(None);
            }
            self.touchpad.add(forward);
            let side = self
                .model
                .as_ref()
                .map_or(0.0, |m| m.config.panel.side as f32);
            self.follow_swipe(-self.touchpad.travel() * side)?;
            // (re)armed by every message: fires once the fingers stop
            unsafe { SetTimer(Some(self.hwnd), SWIPE_TIMER, SWIPE_END_MS, None) };
            return Ok(());
        }
        if self
            .wheel_turned
            .is_some_and(|at| at.elapsed() < WHEEL_PAUSE)
        {
            self.wheel_turned = Some(Instant::now()); // still the same flick
            self.wheel = 0;
            return Ok(());
        }
        self.wheel += forward;
        if self.wheel.abs() < WHEEL_NOTCH {
            return Ok(());
        }
        let page = if self.wheel > 0 {
            self.page + 1
        } else {
            self.page.saturating_sub(1)
        };
        self.wheel = 0;
        self.wheel_turned = Some(Instant::now());
        self.slide_to(page)
    }

    /// The touchpad swipe stopped: settle on the next page or back.
    fn on_swipe_end(&mut self) -> Result<()> {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SWIPE_TIMER);
        }
        if !self.touchpad.is_active() {
            return Ok(());
        }
        let page = self.touchpad.finish(self.page, self.pages);
        self.slide_to(page)
    }

    /// Dragging: the collapsed tile moves with the mouse; an app of the opened folder is handed
    /// to the shell so it can be dropped on the desktop (moved out of the folder).
    fn on_drag(&mut self, x: f32, y: f32) -> Result<()> {
        let Some(press) = self.press else {
            return Ok(());
        };
        let moved = (x - press.x).hypot(y - press.y) >= DRAG_THRESHOLD;
        if self.open.is_none() {
            if !(moved || self.dragging_tile) {
                return Ok(());
            }
            self.dragging_tile = true;
            let mut cursor = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut cursor);
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_BOTTOM),
                    press.window.0 + cursor.x - press.cursor.x,
                    press.window.1 + cursor.y - press.cursor.y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                )?;
            }
            return Ok(());
        }

        if press.app.is_none() && self.pages > 1 && self.in_panel(press.x, press.y) {
            return self.follow_swipe(x - press.x);
        }
        let Some(hit) = press.app.filter(|_| moved) else {
            return Ok(());
        };
        self.press = None;
        unsafe {
            let _ = ReleaseCapture();
        }
        let path = self
            .model
            .as_ref()
            .and_then(|m| m.items.get(self.hits[hit].index))
            .map(|item| item.path.clone());
        if let Some(path) = path {
            // blocks in the OLE drag loop until the drop
            let effect = drag_out(&path)?;
            log::trace!("App folder: {path:?} dragged out ({effect:?})");
        }
        self.collapse()?;
        super::request_refresh();
        Ok(())
    }

    /// Menu of the app under the mouse in the opened folder, else of the folder itself.
    fn on_right_click(&mut self, x: f32, y: f32) {
        let item = self
            .open
            .and(self.hit(x, y))
            .and_then(|hit| self.model.as_ref()?.items.get(self.hits[hit].index))
            .map(|item| item.path.clone());
        let target = match item {
            Some(path) => MenuTarget::Item(path),
            None => MenuTarget::Folder,
        };
        // the menu webview is created on another thread that waits on this one: don't block
        std::thread::spawn(move || show_menu(target));
    }

    /// After a menu: close the opened folder if the focus went elsewhere meanwhile.
    fn on_menu_closed(&mut self) -> Result<()> {
        let foreground = unsafe { GetForegroundWindow() };
        if self.open.is_some() && foreground != self.panel_hwnd {
            return self.collapse();
        }
        Ok(())
    }

    fn set_drop_hover(&mut self, on: bool) {
        if let Some(glow) = &self.tile_glow {
            glow.SetOpacity(if on { 1.0 } else { 0.0 }).log_error();
        }
    }

    /// The app cell under (`x`, `y`) on the shown page.
    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.hits.iter().position(|h| {
            h.page == self.page && x >= h.left && x < h.right && y >= h.top && y < h.bottom
        })
    }

    fn in_panel(&self, x: f32, y: f32) -> bool {
        let (Some(open), Some(model)) = (&self.open, &self.model) else {
            return false;
        };
        let side = model.config.panel.side as f32;
        let (px, py) = (open.panel_offset.X, open.panel_offset.Y);
        x >= px && x < px + side && y >= py && y < py + side
    }

    fn on_mouse_move(&mut self, x: f32, y: f32, button: bool) -> Result<()> {
        if button && self.press.is_some() {
            return self.on_drag(x, y);
        }
        if !self.tracking_mouse {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.input_hwnd(),
                dwHoverTime: 0,
            };
            self.tracking_mouse = unsafe { TrackMouseEvent(&mut track) }.is_ok();
        }
        let hovered = if self.open.is_some() {
            self.hit(x, y)
        } else {
            None
        };
        self.set_hovered(hovered);
        Ok(())
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        self.set_hovered(None);
    }

    fn set_hovered(&mut self, hovered: Option<usize>) {
        if hovered == self.hovered {
            return;
        }
        for (i, h) in self.hits.iter().enumerate() {
            let opacity = if Some(i) == hovered { 1.0 } else { 0.0 };
            h.highlight.SetOpacity(opacity).log_error();
        }
        self.hovered = hovered;
    }

    // ------------------------------ drawing ------------------------------

    /// Glass of the collapsed tile.
    fn build_tile(&mut self, config: &FolderConfig) -> Result<()> {
        self.tile_clear = None;
        let side = config.tile as f32;
        let size = Vector2 { X: side, Y: side };
        let children = self.tile.Children()?;
        children.RemoveAll()?;
        self.tile.SetSize(size)?;

        let panel = glass_panel(
            &self.compositor,
            self.hwnd,
            &GlassSpec {
                size,
                offset: Vector3 {
                    X: 0.0,
                    Y: 0.0,
                    Z: 0.0,
                },
                radius: config.radius,
                glass: config.glass,
                scale: config.scale,
                screen: (config.x as f32, config.y as f32),
                allow_capture: true,
            },
        )?;
        children.InsertAtTop(&panel.body)?;
        children.InsertAtTop(&panel.rim)?;
        self.tile_content = Some(panel.content);
        self.tile_clear = panel.clear;

        let glow = rounded_sprite(
            &self.compositor,
            size,
            Vector3 {
                X: 0.0,
                Y: 0.0,
                Z: 0.0,
            },
            config.radius,
            rgba(255, 255, 255, 56),
        )?;
        glow.SetOpacity(0.0)?;
        children.InsertAtTop(&glow)?;
        self.tile_glow = Some(glow);
        Ok(())
    }

    /// The first page as mini icons: the opened folder's first page, scaled down.
    fn build_mini_icons(&mut self, config: &FolderConfig, items: &[FolderItem]) -> Result<()> {
        let Some(content) = self.tile_content.clone() else {
            return Ok(());
        };
        let children = content.Children()?;
        children.RemoveAll()?;
        let c = self.compositor.clone();
        let grid = config.grid;
        for (slot, item) in items.iter().take(PAGE_SIZE).enumerate() {
            let (x, y) = grid.icon_origin(slot);
            let offset = Vector3 { X: x, Y: y, Z: 0.0 };
            children.InsertAtTop(&self.icon_visual(&c, item, grid.icon, offset)?)?;
        }
        Ok(())
    }

    /// The opened folder: a square glass panel with the same 4x4 layout as the tile, plus the
    /// app names; more than 16 apps continue on further pages, side by side on a strip.
    fn build_panel(&mut self) -> Result<()> {
        if let Some(old) = self.panel.take() {
            self.panel_root.Children()?.Remove(&old)?;
        }
        self.panel_clear = None;
        self.hits.clear();
        self.dots.clear();
        self.fading.clear();
        self.strip = None;
        self.touchpad = TouchpadSwipe::default();
        self.hovered = None;
        let Some(model) = self.model.clone() else {
            return Ok(());
        };
        let config = model.config;
        let p = config.panel;
        let c = self.compositor.clone();
        let side = p.side as f32;
        let size = Vector2 { X: side, Y: side };
        let geometry = Self::open_geometry(&config);

        let panel = c.CreateContainerVisual()?;
        panel.SetSize(size)?;
        panel.SetOffset(geometry.panel_offset)?;
        let glass = glass_panel(
            &c,
            self.panel_hwnd,
            &GlassSpec {
                size,
                offset: Vector3 {
                    X: 0.0,
                    Y: 0.0,
                    Z: 0.0,
                },
                radius: p.radius,
                glass: config.glass,
                scale: config.scale,
                screen: (p.x as f32, p.y as f32),
                allow_capture: true,
            },
        )?;
        panel.Children()?.InsertAtTop(&glass.body)?;
        panel.Children()?.InsertAtTop(&glass.rim)?;
        self.panel_clear = glass.clear;
        let content = glass.content.Children()?;

        // pages side by side on a strip; only the shown one is inside the (clipped) glass
        let pages = model.items.len().div_ceil(PAGE_SIZE).max(1);
        self.pages = pages;
        self.page = self.page.min(pages - 1);
        let strip = c.CreateContainerVisual()?;
        strip.SetSize(Vector2 {
            X: side * pages as f32,
            Y: side,
        })?;
        strip.SetOffset(Vector3 {
            X: -(self.page as f32) * side,
            Y: 0.0,
            Z: 0.0,
        })?;
        content.InsertAtTop(&strip)?;
        let cells = strip.Children()?;
        let labels = c.CreateContainerVisual()?;
        labels.SetSize(strip.Size()?)?;
        cells.InsertAtTop(&labels)?;

        let grid = p.grid;
        let icon = grid.icon as f32;
        let inset = 3.0 * config.scale;
        let label_width = (grid.cell * 0.96).floor() as i32;
        for (index, item) in model.items.iter().enumerate() {
            let (page, slot) = (index / PAGE_SIZE, index % PAGE_SIZE);
            let page_x = page as f32 * side;
            let (cell_x, cell_y) = grid.cell_origin(slot);

            let highlight = rounded_sprite(
                &c,
                Vector2 {
                    X: grid.cell - 2.0 * inset,
                    Y: grid.cell - 2.0 * inset,
                },
                Vector3 {
                    X: page_x + cell_x + inset,
                    Y: cell_y + inset,
                    Z: 0.0,
                },
                grid.cell * 0.2,
                rgba(255, 255, 255, 38),
            )?;
            highlight.SetOpacity(0.0)?;
            cells.InsertAtBottom(&highlight)?;

            let (icon_x, icon_y) = grid.icon_origin(slot);
            let icon_offset = Vector3 {
                X: page_x + icon_x,
                Y: icon_y,
                Z: 0.0,
            };
            cells.InsertAtTop(&self.icon_visual(&c, item, grid.icon, icon_offset)?)?;

            let label = c.CreateSpriteVisual()?;
            label.SetSize(Vector2 {
                X: label_width as f32,
                Y: p.label_height,
            })?;
            label.SetOffset(Vector3 {
                X: (page_x + cell_x + (grid.cell - label_width as f32) / 2.0).round(),
                Y: (icon_y + icon + 3.0 * config.scale).round(),
                Z: 0.0,
            })?;
            label.SetBrush(&self.icons.text(
                &c,
                &item.name,
                TextStyle {
                    width: label_width,
                    height: p.label_height as i32,
                    size: p.label_font,
                    bold: false,
                    scale: config.scale,
                    ..Default::default()
                },
            )?)?;
            labels.Children()?.InsertAtTop(&label)?;

            // hit boxes in window coordinates, the same on every page
            self.hits.push(Hit {
                left: geometry.panel_offset.X + cell_x,
                top: geometry.panel_offset.Y + cell_y,
                right: geometry.panel_offset.X + cell_x + grid.cell,
                bottom: geometry.panel_offset.Y + cell_y + grid.cell,
                page,
                index,
                highlight,
            });
        }
        self.fading.push(labels);

        // page dots, centered in the bottom padding
        if pages > 1 {
            let layer = c.CreateContainerVisual()?;
            layer.SetSize(size)?;
            content.InsertAtTop(&layer)?;
            let pitch = p.dot * 2.4;
            let first = (side - pitch * (pages - 1) as f32) / 2.0;
            for n in 0..pages {
                let center = (first + n as f32 * pitch, p.dots_y);
                let visual = rounded_sprite(
                    &c,
                    Vector2 { X: p.dot, Y: p.dot },
                    Vector3 {
                        X: (center.0 - p.dot / 2.0).round(),
                        Y: (center.1 - p.dot / 2.0).round(),
                        Z: 0.0,
                    },
                    p.dot / 2.0,
                    rgba(255, 255, 255, 255),
                )?;
                visual.SetOpacity(if n == self.page { 0.95 } else { 0.35 })?;
                layer.Children()?.InsertAtTop(&visual)?;
                self.dots.push(Dot {
                    left: geometry.panel_offset.X + center.0 - pitch / 2.0,
                    top: geometry.panel_offset.Y + center.1 - pitch / 2.0,
                    right: geometry.panel_offset.X + center.0 + pitch / 2.0,
                    bottom: geometry.panel_offset.Y + center.1 + pitch / 2.0,
                    visual,
                });
            }
            self.fading.push(layer);
        }
        self.strip = Some(strip);

        self.panel_root.Children()?.InsertAtTop(&panel)?;
        self.panel = Some(panel);
        if self.open.is_none() {
            self.rest_panel()?; // built ahead of time: wait small and transparent
        }
        Ok(())
    }

    fn icon_visual(
        &mut self,
        c: &Compositor,
        item: &FolderItem,
        size_px: i32,
        offset: Vector3,
    ) -> Result<Visual> {
        let size = Vector2 {
            X: size_px as f32,
            Y: size_px as f32,
        };
        let brush = item
            .icon
            .as_ref()
            .and_then(|file| match self.icons.brush(c, file, size_px) {
                Ok(brush) => Some(brush),
                Err(err) => {
                    log::warn!("App folder: icon not drawn: {err:?}");
                    None
                }
            });
        let visual = match brush {
            Some(brush) => {
                let sprite = c.CreateSpriteVisual()?;
                sprite.SetSize(size)?;
                sprite.SetOffset(offset)?;
                sprite.SetBrush(&brush)?;
                sprite
            }
            // placeholder until the icon is extracted
            None => rounded_sprite(c, size, offset, size.X * 0.22, rgba(255, 255, 255, 46))?,
        };
        Ok(visual.cast()?)
    }
}

/// Maker of an executable from its version resource ("Adobe Inc."), if it has one.
pub fn company_name(exe: &Path) -> Option<String> {
    let file = HSTRING::from(exe);
    let size = unsafe { GetFileVersionInfoSizeW(&file, None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(&file, None, size, data.as_mut_ptr() as _) }.ok()?;

    // (pointer, length) of a value of the resource; length in bytes or characters
    let query = |path: &str| -> Option<(*const u16, usize)> {
        let mut value = std::ptr::null_mut();
        let mut len = 0u32;
        let found = unsafe {
            VerQueryValueW(
                data.as_ptr() as _,
                &HSTRING::from(path),
                &mut value,
                &mut len,
            )
        };
        (found.as_bool() && !value.is_null() && len > 0)
            .then_some((value as *const u16, len as usize))
    };

    let mut languages = Vec::new();
    if let Some((pairs, bytes)) = query(r"\VarFileInfo\Translation") {
        let pairs = unsafe { std::slice::from_raw_parts(pairs, bytes / 2) };
        for pair in pairs.chunks_exact(2) {
            languages.push(format!("{:04x}{:04x}", pair[0], pair[1]));
        }
    }
    languages.extend(["040904b0".to_owned(), "040904e4".to_owned()]);
    languages.into_iter().find_map(|language| {
        let (text, chars) = query(&format!(r"\StringFileInfo\{language}\CompanyName"))?;
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, chars) });
        let text = text.trim_end_matches('\0').trim();
        (!text.is_empty()).then(|| text.to_owned())
    })
}

/// Hides (or shows again) a folder on the desktop and tells the shell, so the desktop and open
/// Explorer windows update at once.
pub fn set_hidden(dir: &Path, hidden: bool) {
    let path = HSTRING::from(dir);
    unsafe {
        let current = GetFileAttributesW(&path);
        if current == INVALID_FILE_ATTRIBUTES {
            return;
        }
        let current = FILE_FLAGS_AND_ATTRIBUTES(current);
        let wanted = if hidden {
            current | FILE_ATTRIBUTE_HIDDEN
        } else {
            current & !FILE_ATTRIBUTE_HIDDEN
        };
        if wanted == current {
            return;
        }
        if let Err(err) = SetFileAttributesW(&path, wanted) {
            log::error!("App folder: can't change the visibility of {dir:?}: {err:?}");
            return;
        }
        SHChangeNotify(
            SHCNE_ATTRIBUTES,
            SHCNF_PATHW,
            Some(path.as_ptr() as _),
            None,
        );
        if let Some(parent) = dir.parent() {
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
