//! Dock thread: owns the Win32 windows, the DispatcherQueue and the compositor visual trees.
//! The process does no per-frame work; DWM draws the glass and composes the icons.
//!
//! Two windows: the dock itself, exactly the capsule rect, which takes the mouse; and a
//! click-through window behind it for the shadow, so the shadow margin never blocks clicks.

use std::{
    sync::atomic::{AtomicIsize, Ordering},
    thread::JoinHandle,
};

use seelen_core::{
    Rect,
    state::{HideMode, TriggerSource, WegGlassMode},
};
use windows::{
    UI::Composition::*,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::{
            Direct2D::Common::D2D_RECT_F,
            Dwm::{
                DWMWA_USE_HOSTBACKDROPBRUSH, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
                DwmSetWindowAttribute,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            WinRT::{
                Composition::ICompositorDesktopInterop, CreateDispatcherQueueController,
                DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
                RO_INIT_SINGLETHREADED, RoInitialize,
            },
        },
        UI::{
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::*,
        },
    },
    core::{Interface, PCWSTR, w},
};
use windows_numerics::{Vector2, Vector3};

use super::{
    AppItem, DockConfig, DockItem, DockModel,
    actions::{self, Button},
    compute_model, request_missing_icons,
};
use crate::{
    error::{Result, ResultLogExt},
    utils::spawn_named_thread,
    widgets::native_glass::{
        windows_clear::ClearGlass,
        windows_icons::{IconCache, ShadowStyle},
        windows_paint::{GlassSpec, glass_panel, rgba, rounded_rect},
    },
};

/// Rebuild the model from the global state (posted by `post_refresh`, coalesced).
const WM_DOCK_REFRESH: u32 = WM_APP + 1;
const WM_DOCK_QUIT: u32 = WM_APP + 2;
/// The mouse entered or left the auto-hide zone.
const WM_DOCK_AUTOHIDE: u32 = WM_APP + 3;
/// The hide animation finished; `wparam` is the visibility generation it belongs to.
const WM_DOCK_HIDE_DONE: u32 = WM_APP + 4;
/// Delay before applying an auto-hide change (`delayToShow` / `delayToHide`).
const AUTOHIDE_TIMER: usize = 2;
/// Show/hide slide duration.
const SLIDE_MS: i64 = 180;
/// Sent after `TrackMouseEvent(TME_LEAVE)` when the cursor leaves the window (winuser.h).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Hover time on an app before its window preview opens, like the webview dock.
const PREVIEW_TIMER: usize = 1;
const PREVIEW_DWELL_MS: u32 = 350;
/// Room around the capsule for its shadow, in DIP.
const SHADOW_MARGIN: f32 = 24.0;

/// Window of the running dock, 0 when stopped. Lets any thread wake the dock without locks.
static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn post_refresh() {
    let hwnd = DOCK_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), WM_DOCK_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn is_window(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as _))) }.as_bool()
}

/// Whether `hwnd` is shown and `point` (physical px) is inside it. Plain Win32 calls: safe from
/// the cursor poll thread without touching the Tauri event loop.
pub fn visible_window_contains(hwnd: isize, point: &seelen_core::Point) -> bool {
    let hwnd = HWND(hwnd as _);
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut rect = windows::Win32::Foundation::RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
    }
}

pub fn post_autohide_check() {
    let hwnd = DOCK_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as _)),
                WM_DOCK_AUTOHIDE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub struct DockThread {
    hwnd: isize,
    join: Option<JoinHandle<()>>,
}

impl DockThread {
    pub fn spawn() -> Self {
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<isize>(1);
        let join = spawn_named_thread("Native Dock", move || {
            if let Err(err) = run(ready_tx) {
                log::error!("Native dock thread failed: {err:?}");
            }
            DOCK_HWND.store(0, Ordering::Release);
        });
        let hwnd = ready_rx.recv().unwrap_or(0);
        Self {
            hwnd,
            join: Some(join),
        }
    }
}

impl Drop for DockThread {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                PostMessageW(
                    Some(HWND(self.hwnd as _)),
                    WM_DOCK_QUIT,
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
        let _ = RoInitialize(RO_INIT_SINGLETHREADED);
    }
    // The compositor needs a dispatcher queue on the thread that owns it.
    let _queue = unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })?
    };

    let shadow_hwnd = create_window(w!("SeelenNativeDockShadow"), true)?;
    let hwnd = create_window(w!("SeelenNativeDock"), false)?;
    DOCK_HWND.store(hwnd.0 as isize, Ordering::Release);
    let _ = ready.send(hwnd.0 as isize);

    // the windows start hidden; the first auto-hide pass slides the dock in if it should show
    let mut dock = Dock::new(hwnd, shadow_hwnd)?;
    dock.refresh().log_error();
    log::info!("Native dock started");

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        // client x of mouse messages (signed low word); items are laid out horizontally
        let x = (msg.lParam.0 & 0xFFFF) as i16 as f32;
        let ours = msg.hwnd == hwnd;
        match msg.message {
            WM_DOCK_QUIT => break,
            WM_DOCK_REFRESH => {
                // collapse a burst of refresh requests into one rebuild
                let mut extra = MSG::default();
                while unsafe {
                    PeekMessageW(
                        &mut extra,
                        Some(hwnd),
                        WM_DOCK_REFRESH,
                        WM_DOCK_REFRESH,
                        PM_REMOVE,
                    )
                }
                .as_bool()
                {}
                dock.refresh().log_error();
            }
            WM_DOCK_AUTOHIDE => dock.update_autohide(),
            WM_DOCK_HIDE_DONE => dock.on_hide_done(msg.wParam.0 as u64),
            WM_MOUSEMOVE if ours => dock.on_mouse_move(x),
            WM_MOUSELEAVE if ours => dock.on_mouse_leave(),
            WM_LBUTTONUP if ours => dock.on_click(x, Button::Left),
            WM_MBUTTONUP if ours => dock.on_click(x, Button::Middle),
            WM_RBUTTONUP if ours => dock.on_click(x, Button::Right),
            WM_TIMER if ours && msg.wParam.0 == PREVIEW_TIMER => dock.on_preview_timer(),
            WM_TIMER if ours && msg.wParam.0 == AUTOHIDE_TIMER => dock.on_autohide_timer(),
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

    DOCK_HWND.store(0, Ordering::Release);
    drop(dock);
    unsafe {
        let _ = DestroyWindow(hwnd);
        let _ = DestroyWindow(shadow_hwnd);
    }
    log::info!("Native dock stopped");
    Ok(())
}

/// `click_through` windows never take the mouse (the shadow).
fn create_window(class_name: PCWSTR, click_through: bool) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class_name,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        // fails harmlessly when the class already exists (dock restarted)
        RegisterClassW(&class);

        let mut ex_style =
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        if click_through {
            ex_style |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
        }
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("Seelen Native Dock"),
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

        // Required for CreateHostBackdropBrush to sample what is behind a Win32 window.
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

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const MA_NOACTIVATE: isize = 3;
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// =============================================================================

/// Horizontal span of an app slot in the dock (client px) and its model index.
struct Hit {
    left: f32,
    right: f32,
    index: usize,
    highlight: SpriteVisual,
}

struct Dock {
    hwnd: HWND,
    shadow_hwnd: HWND,
    compositor: Compositor,
    _target: Desktop::DesktopWindowTarget,
    _shadow_target: Desktop::DesktopWindowTarget,
    root: ContainerVisual,
    shadow_root: ContainerVisual,
    /// Holds the item visuals; recreated with the glass, refilled when the items change.
    items_layer: Option<ContainerVisual>,
    icons: IconCache,
    model: Option<DockModel>,
    clear: Option<ClearGlass>,
    hits: Vec<Hit>,
    hovered: Option<usize>,
    tracking_mouse: bool,
    /// Current visibility (windows shown, content in place).
    hidden: bool,
    /// Visibility waiting for its delay (`delayToShow` / `delayToHide`).
    pending_hidden: Option<bool>,
    /// Bumped on every show/hide, so a late "hide finished" of an older hide is ignored.
    generation: u64,
    /// Screen rect reserved for the dock (hide mode `Never`).
    app_bar: Option<windows::Win32::Foundation::RECT>,
}

impl Drop for Dock {
    fn drop(&mut self) {
        super::set_mouse_zone(None);
        super::set_shown_dock(None);
        self.set_app_bar(false);
    }
}

impl Dock {
    fn new(hwnd: HWND, shadow_hwnd: HWND) -> Result<Self> {
        let compositor = Compositor::new()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let shadow_target = unsafe { interop.CreateDesktopWindowTarget(shadow_hwnd, true)? };
        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let shadow_root = compositor.CreateContainerVisual()?;
        shadow_target.SetRoot(&shadow_root)?;
        let icons = IconCache::new(&compositor)?;
        Ok(Self {
            hwnd,
            shadow_hwnd,
            compositor,
            _target: target,
            _shadow_target: shadow_target,
            root,
            shadow_root,
            items_layer: None,
            icons,
            model: None,
            clear: None,
            hits: Vec::new(),
            hovered: None,
            tracking_mouse: false,
            hidden: true,
            pending_hidden: None,
            generation: 0,
            app_bar: None,
        })
    }

    fn refresh(&mut self) -> Result<()> {
        let model = compute_model()?;
        request_missing_icons(&model.missing_icons);
        if self.model.as_ref() == Some(&model) {
            return Ok(());
        }

        let previous = self.model.take();
        let config_changed = previous.as_ref().map(|m| m.config) != Some(model.config);
        let items_changed = previous.as_ref().map(|m| &m.items) != Some(&model.items);
        if config_changed {
            self.build_glass(&model.config)?;
        }
        if config_changed || items_changed {
            self.build_items(&model.config, &model.items)?;
        }
        self.model = Some(model);
        self.update_mouse_zone();
        self.update_autohide();
        Ok(())
    }

    // ------------------------------ auto-hide ------------------------------

    /// Port of `weg/state/hidden.svelte.ts`: decides the wanted visibility and applies it, at
    /// once or after the configured delay.
    fn update_autohide(&mut self) {
        let Some(inputs) = self.model.as_ref().map(|m| m.autohide.clone()) else {
            return;
        };
        let mouse = super::MOUSE_IN_ZONE.load(Ordering::Acquire);
        let mut immediate = false;
        let mut hidden = match inputs.hide_mode {
            HideMode::Never => {
                immediate = true;
                false
            }
            HideMode::Always => !mouse,
            HideMode::OnOverlap => inputs.overlapped && !mouse,
        };
        if hidden && inputs.attention {
            hidden = false;
        }
        // something drawn on the dock needs it up for a while (the snowplow)
        if hidden && super::HELD_OPEN.load(Ordering::Acquire) {
            hidden = false;
            immediate = true;
        }
        if inputs.fullscreen {
            hidden = true;
            immediate = true;
        }
        self.set_app_bar(inputs.hide_mode == HideMode::Never && !inputs.fullscreen);

        // nothing to change, or already waiting for exactly this
        if (hidden == self.hidden && self.pending_hidden.is_none())
            || self.pending_hidden == Some(hidden)
        {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), AUTOHIDE_TIMER);
        }
        if hidden == self.hidden {
            self.pending_hidden = None; // the wanted state came back before the delay ended
            return;
        }
        let delay = if hidden {
            inputs.delay_to_hide
        } else {
            inputs.delay_to_show
        };
        if immediate || delay == 0 {
            self.pending_hidden = None;
            self.set_hidden(hidden);
        } else {
            self.pending_hidden = Some(hidden);
            unsafe {
                SetTimer(Some(self.hwnd), AUTOHIDE_TIMER, delay, None);
            }
        }
    }

    fn on_autohide_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), AUTOHIDE_TIMER);
        }
        if let Some(hidden) = self.pending_hidden.take() {
            self.set_hidden(hidden);
        }
    }

    /// Slides the dock out (then hides the windows) or shows the windows and slides it in.
    fn set_hidden(&mut self, hidden: bool) {
        if hidden == self.hidden {
            return;
        }
        self.hidden = hidden;
        self.generation += 1;
        if hidden {
            self.set_hovered(None);
        } else {
            unsafe {
                let _ = ShowWindow(self.shadow_hwnd, SW_SHOWNOACTIVATE);
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            // clear glass stops capturing while hidden: restart it
            if let Some(model) = self.model.clone()
                && model.config.glass == WegGlassMode::Clear
                && self.clear.is_none()
            {
                self.build_glass(&model.config).log_error();
                self.build_items(&model.config, &model.items).log_error();
            }
        }
        self.update_mouse_zone();
        self.slide(hidden).log_error();
    }

    fn on_hide_done(&mut self, generation: u64) {
        if !self.hidden || generation != self.generation {
            return; // shown again meanwhile
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = ShowWindow(self.shadow_hwnd, SW_HIDE);
        }
        // a hidden dock must not keep the screen capture running
        self.clear = None;
    }

    /// Animates the content of both windows down (out of their bounds) or back in place.
    fn slide(&self, out: bool) -> Result<()> {
        let Some(model) = self.model.as_ref() else {
            return Ok(());
        };
        let margin = (SHADOW_MARGIN * model.config.scale).round();
        let distance = model.config.height as f32 + 2.0 * margin;
        let c = &self.compositor;
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        let duration = windows::Foundation::TimeSpan {
            Duration: SLIDE_MS * 10_000,
        };
        for visual in [&self.root, &self.shadow_root] {
            if !out && visual.Offset()?.Y == 0.0 {
                // first show: start from below
                visual.SetOffset(Vector3 {
                    X: 0.0,
                    Y: distance,
                    Z: 0.0,
                })?;
            }
            let offset = c.CreateVector3KeyFrameAnimation()?;
            offset.InsertKeyFrame(
                1.0,
                Vector3 {
                    X: 0.0,
                    Y: if out { distance } else { 0.0 },
                    Z: 0.0,
                },
            )?;
            offset.SetDuration(duration)?;
            visual.StartAnimation(&windows::core::HSTRING::from("Offset"), &offset)?;
        }
        batch.End()?;
        if out {
            let (hwnd, generation) = (self.hwnd.0 as isize, self.generation);
            batch.Completed(&windows::Foundation::TypedEventHandler::new(
                move |_, _: windows_core::Ref<CompositionBatchCompletedEventArgs>| {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd as _)),
                            WM_DOCK_HIDE_DONE,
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

    /// The mouse keeps the dock shown at the screen edge, and over the dock while it is shown.
    fn update_mouse_zone(&self) {
        let Some(model) = self.model.as_ref() else {
            return;
        };
        let c = &model.config;
        let dock = (!self.hidden).then_some(Rect {
            left: c.x,
            top: c.y,
            right: c.x + c.width,
            bottom: model.autohide.monitor.bottom,
        });
        super::set_mouse_zone(Some(super::MouseZone {
            monitor: model.autohide.monitor.clone(),
            dock,
        }));
        super::set_shown_dock((!self.hidden).then_some(Rect {
            left: c.x,
            top: c.y,
            right: c.x + c.width,
            bottom: c.y + c.height,
        }));
    }

    /// Reserves the dock band across the bottom of the screen so maximized windows stop above
    /// it (hide mode `Never`, like the webview dock). Only talks to the shell when the reserved
    /// rect changes: every change makes Windows recompute the work area.
    fn set_app_bar(&mut self, reserve: bool) {
        let wanted = match (reserve, self.model.as_ref()) {
            (true, Some(model)) => {
                let (m, area) = (&model.autohide.monitor, &model.autohide.area);
                Some(windows::Win32::Foundation::RECT {
                    left: m.left,
                    top: area.top,
                    right: m.right,
                    bottom: m.bottom,
                })
            }
            _ => None,
        };
        if wanted == self.app_bar {
            return;
        }
        let app_bar = slu_utils::windows::AppBarData::from_handle(self.hwnd);
        match wanted {
            Some(rect) => {
                let app_bar = app_bar
                    .with_edge(slu_utils::windows::AppBarEdge::Bottom)
                    .with_rect(rect);
                if self.app_bar.is_none() && !app_bar.register() {
                    log::warn!("Native dock: could not reserve the screen area");
                    return;
                }
                app_bar.set_pos();
            }
            None => app_bar.remove(),
        }
        self.app_bar = wanted;
    }

    // ------------------------------- input -------------------------------

    fn hit(&self, x: f32) -> Option<usize> {
        self.hits.iter().position(|h| x >= h.left && x < h.right)
    }

    fn app(&self, hit: usize) -> Option<&AppItem> {
        let index = self.hits.get(hit)?.index;
        match self.model.as_ref()?.items.get(index)? {
            DockItem::App(app) => Some(app),
            DockItem::Separator => None,
        }
    }

    /// Screen rect (physical px) of an app slot, for popups anchored to it.
    fn anchor(&self, hit: usize) -> Option<Rect> {
        let config = self.model.as_ref()?.config;
        let h = self.hits.get(hit)?;
        Some(Rect {
            left: config.x + h.left as i32,
            top: config.y,
            right: config.x + h.right as i32,
            bottom: config.y + config.height,
        })
    }

    fn on_mouse_move(&mut self, x: f32) {
        if !self.tracking_mouse {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            self.tracking_mouse = unsafe { TrackMouseEvent(&mut track) }.is_ok();
        }
        self.set_hovered(self.hit(x));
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
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PREVIEW_TIMER);
            if hovered
                .and_then(|h| self.app(h))
                .is_some_and(|app| !app.windows.is_empty())
            {
                SetTimer(Some(self.hwnd), PREVIEW_TIMER, PREVIEW_DWELL_MS, None);
            }
        }
    }

    fn on_preview_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PREVIEW_TIMER);
        }
        let Some(hovered) = self.hovered else {
            return;
        };
        if let (Some(app), Some(anchor)) = (self.app(hovered), self.anchor(hovered))
            && !app.windows.is_empty()
        {
            let app = app.clone();
            off_thread(move || {
                actions::show_preview(&app, anchor, TriggerSource::Hover).log_error()
            });
        }
    }

    fn on_click(&mut self, x: f32, button: Button) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), PREVIEW_TIMER);
        }
        let Some(hit) = self.hit(x) else {
            return;
        };
        if let (Some(app), Some(anchor)) = (self.app(hit), self.anchor(hit)) {
            let app = app.clone();
            off_thread(move || actions::on_click(&app, button, anchor));
        }
    }

    // ------------------------------- drawing -------------------------------

    /// Window geometry, shadow, glass layers and the (empty) items layer.
    fn build_glass(&mut self, config: &DockConfig) -> Result<()> {
        self.clear = None;

        let margin = (SHADOW_MARGIN * config.scale).round();
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                config.x,
                config.y,
                config.width,
                config.height,
                SWP_NOACTIVATE,
            )?;
            // just behind the dock
            SetWindowPos(
                self.shadow_hwnd,
                Some(self.hwnd),
                config.x - margin as i32,
                config.y - margin as i32,
                config.width + 2 * margin as i32,
                config.height + 2 * margin as i32,
                SWP_NOACTIVATE,
            )?;
        }

        let c = &self.compositor;
        let size = Vector2 {
            X: config.width as f32,
            Y: config.height as f32,
        };
        let radius = size.Y / 2.0;

        // Shadow window: drawn once per size, with the capsule cut out.
        let shadow_size = Vector2 {
            X: size.X + 2.0 * margin,
            Y: size.Y + 2.0 * margin,
        };
        let shadow_children = self.shadow_root.Children()?;
        shadow_children.RemoveAll()?;
        self.shadow_root.SetSize(shadow_size)?;
        match self.icons.draw_shadow(
            c,
            (shadow_size.X, shadow_size.Y),
            D2D_RECT_F {
                left: margin,
                top: margin,
                right: margin + size.X,
                bottom: margin + size.Y,
            },
            radius,
            ShadowStyle {
                blur: 8.0 * config.scale,
                drop: 4.0 * config.scale,
                opacity: 0.30,
            },
        ) {
            Ok(brush) => {
                let shadow = c.CreateSpriteVisual()?;
                shadow.SetSize(shadow_size)?;
                shadow.SetBrush(&brush)?;
                shadow_children.InsertAtTop(&shadow)?;
            }
            Err(err) => log::warn!("Native dock: shadow not drawn: {err:?}"),
        }

        // Dock window: the capsule fills it.
        let children = self.root.Children()?;
        children.RemoveAll()?;
        self.root.SetSize(size)?;

        let panel = glass_panel(
            c,
            self.hwnd,
            &GlassSpec {
                size,
                offset: Vector3 {
                    X: 0.0,
                    Y: 0.0,
                    Z: 0.0,
                },
                radius,
                glass: config.glass,
                scale: config.scale,
                screen: (config.x as f32, config.y as f32),
                // no capture while hidden: it starts when the dock shows
                allow_capture: !self.hidden,
            },
        )?;
        children.InsertAtTop(&panel.body)?;
        children.InsertAtTop(&panel.rim)?;
        self.items_layer = Some(panel.content);
        self.clear = panel.clear;
        Ok(())
    }

    /// Hover highlights, icons, separators and running/focus indicators, left to right.
    fn build_items(&mut self, config: &DockConfig, items: &[DockItem]) -> Result<()> {
        self.hits.clear();
        self.hovered = None;
        let Some(layer) = self.items_layer.clone() else {
            return Ok(());
        };
        let children = layer.Children()?;
        children.RemoveAll()?;

        let (item, padding, gap) = (config.item as f32, config.padding as f32, config.gap as f32);
        let mut x = config.side as f32;
        for (index, entry) in items.iter().enumerate() {
            match entry {
                DockItem::App(app) => {
                    let highlight = self.add_app(&children, config, app, x)?;
                    // the slot plus half the gaps around it, so there is no dead space
                    self.hits.push(Hit {
                        left: x - gap / 2.0,
                        right: x + item + gap / 2.0,
                        index,
                        highlight,
                    });
                    x += item + gap;
                }
                DockItem::Separator => {
                    let line = self.compositor.CreateSpriteVisual()?;
                    let width = config.scale.max(1.0).round();
                    line.SetSize(Vector2 {
                        X: width,
                        Y: item * 0.6,
                    })?;
                    line.SetOffset(Vector3 {
                        X: (x + gap / 2.0 - width / 2.0).round(),
                        Y: padding + item * 0.2,
                        Z: 0.0,
                    })?;
                    line.SetBrush(
                        &self
                            .compositor
                            .CreateColorBrushWithColor(rgba(255, 255, 255, 70))?,
                    )?;
                    children.InsertAtTop(&line)?;
                    x += gap + gap;
                }
            }
        }
        Ok(())
    }

    /// Returns the hover highlight of the app (hidden).
    fn add_app(
        &mut self,
        children: &VisualCollection,
        config: &DockConfig,
        app: &AppItem,
        x: f32,
    ) -> Result<SpriteVisual> {
        let c = self.compositor.clone();
        let (item, padding, icon_size) = (
            config.item as f32,
            config.padding as f32,
            config.icon as f32,
        );

        // hover highlight behind the icon
        let highlight = c.CreateSpriteVisual()?;
        let pad = (3.0 * config.scale).round();
        let hl = Vector2 {
            X: item + 2.0 * pad,
            Y: item + 2.0 * pad,
        };
        highlight.SetSize(hl)?;
        highlight.SetOffset(Vector3 {
            X: x - pad,
            Y: padding - pad,
            Z: 0.0,
        })?;
        highlight.SetBrush(&c.CreateColorBrushWithColor(rgba(255, 255, 255, 40))?)?;
        highlight.SetClip(&c.CreateGeometricClipWithGeometry(&rounded_rect(
            &c,
            hl,
            hl.X * 0.26,
            0.0,
        )?)?)?;
        highlight.SetOpacity(0.0)?;
        children.InsertAtTop(&highlight)?;

        let icon = c.CreateSpriteVisual()?;
        let brush =
            app.icon
                .as_ref()
                .and_then(|file| match self.icons.brush(&c, file, config.icon) {
                    Ok(brush) => Some(brush),
                    Err(err) => {
                        log::warn!("Native dock: icon not drawn: {err:?}");
                        None
                    }
                });
        let inset = ((item - icon_size) / 2.0).round();
        match brush {
            Some(brush) => {
                icon.SetSize(Vector2 {
                    X: icon_size,
                    Y: icon_size,
                })?;
                icon.SetOffset(Vector3 {
                    X: x + inset,
                    Y: padding + inset,
                    Z: 0.0,
                })?;
                icon.SetBrush(&brush)?;
            }
            None => {
                // placeholder until the icon is extracted
                let side = (icon_size * 0.9).round();
                let inset = ((item - side) / 2.0).round();
                icon.SetSize(Vector2 { X: side, Y: side })?;
                icon.SetOffset(Vector3 {
                    X: x + inset,
                    Y: padding + inset,
                    Z: 0.0,
                })?;
                icon.SetBrush(&c.CreateColorBrushWithColor(rgba(255, 255, 255, 46))?)?;
                icon.SetClip(&c.CreateGeometricClipWithGeometry(&rounded_rect(
                    &c,
                    Vector2 { X: side, Y: side },
                    side * 0.22,
                    0.0,
                )?)?)?;
            }
        }
        children.InsertAtTop(&icon)?;

        // Running indicator under the icon: a dot, a wider pill for the focused app.
        if !app.windows.is_empty() {
            let dot = (3.0 * config.scale).round().max(2.0);
            let width = if app.focused { dot * 3.0 } else { dot };
            let color = if app.attention {
                rgba(255, 168, 64, 255)
            } else if app.focused {
                rgba(255, 255, 255, 240)
            } else {
                rgba(255, 255, 255, 150)
            };
            let indicator = c.CreateSpriteVisual()?;
            indicator.SetSize(Vector2 { X: width, Y: dot })?;
            indicator.SetOffset(Vector3 {
                X: (x + (item - width) / 2.0).round(),
                Y: (padding + item + (padding - dot) / 2.0).round(),
                Z: 0.0,
            })?;
            indicator.SetBrush(&c.CreateColorBrushWithColor(color)?)?;
            indicator.SetClip(&c.CreateGeometricClipWithGeometry(&rounded_rect(
                &c,
                Vector2 { X: width, Y: dot },
                dot / 2.0,
                0.0,
            )?)?)?;
            children.InsertAtTop(&indicator)?;
        }
        Ok(highlight)
    }
}

/// Runs a dock action away from the dock thread. Actions can create widget webviews (preview,
/// context menu) owned by the dock window: window creation then waits on the owner's thread, so
/// the dock thread must keep pumping messages meanwhile, or both block (seen as a deadlock on the
/// widget deployments lock).
fn off_thread(action: impl FnOnce() + Send + 'static) {
    std::thread::spawn(action);
}
