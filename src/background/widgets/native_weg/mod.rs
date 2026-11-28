//! Native glass dock: the dock drawn by the backend with the system compositor instead of the
//! `@seelen/weg` webview (see `NATIVE_DOCK_PLAN.md`). Enabled with
//! `byWidget["@seelen/weg"].renderer = "Native"`.
//!
//! The dock thread owns the window and the visual tree. Anything that can change what the dock
//! shows (settings, windows, focus, icons) only wakes it with [`request_refresh`]; the thread then
//! rebuilds the [`DockModel`] from the global state and redraws if it changed. Bursts of events
//! collapse into one rebuild.

mod actions;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use self::windows as imp;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        LazyLock, Once,
        atomic::{AtomicBool, Ordering},
    },
};

use seelen_core::{
    Point, Rect,
    state::{
        HideMode, SeelenWegSide, WegAttentionReveal, WegGlassMode, WegItem, WegItemData,
        WegRenderer, WegTemporalItemsVisibility,
    },
    system_state::{Relaunch, UserAppWindow, WindowAttention, WindowHandle, WindowIdentity},
};
use tauri::Manager;

use crate::{
    app::get_app_handle,
    error::{Result, ResultLogExt},
    platform::{
        hook::{HookManager, WindowEvent},
        monitor::Monitor,
        window::Window,
    },
    resources::RESOURCES,
    state::{FULL_STATE, WEG_ITEMS_MANAGER},
    system_modules::apps::UserAppsManager,
    utils::lock_free::TracedMutex,
    widgets::{
        webview::{self, WidgetWebviewLabel},
        weg::cli::get_windows_for_item,
    },
};

static DOCK: LazyLock<TracedMutex<Option<imp::DockThread>>> =
    LazyLock::new(|| TracedMutex::new(None));

/// Geometry and material of the dock, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockConfig {
    /// Capsule rectangle on the virtual desktop.
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Monitor DPI scale (1.0 = 96 dpi).
    pub scale: f32,
    pub glass: WegGlassMode,
    /// Item slot size (the `size` setting), inner padding and gap between slots.
    pub item: i32,
    pub padding: i32,
    pub gap: i32,
    /// Drawn icon size, smaller than the slot so icons breathe.
    pub icon: i32,
    /// Horizontal room before the first and after the last slot, larger than `padding` so the
    /// end icons sit clear of the rounded caps.
    pub side: i32,
}

/// Drawn icon size relative to the item slot (user asked twice for smaller icons: 0.8, then
/// 80 % of that).
const ICON_RATIO: f32 = 0.64;
/// Extra room at both ends, relative to the item slot.
const SIDE_RATIO: f32 = 0.35;

#[derive(Debug, Clone, PartialEq)]
pub enum DockItem {
    App(Box<AppItem>),
    Separator,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppItem {
    /// Stable identity (pinned item id, or umid/path of an unpinned app).
    pub key: String,
    /// Icon file in the system icon pack, `None` while it is not extracted yet.
    pub icon: Option<PathBuf>,
    pub windows: Vec<WindowIdentity>,
    pub focused: bool,
    pub attention: bool,
    pub source: AppSource,
}

/// What is needed to launch, pin or unpin the app.
#[derive(Debug, Clone, PartialEq)]
pub struct AppSource {
    /// Id in the stored dock items, `None` for apps that are only open.
    pub stored_id: Option<uuid::Uuid>,
    pub display_name: String,
    pub umid: Option<String>,
    pub path: PathBuf,
    pub relaunch: Option<Relaunch>,
    pub pinned: bool,
    pub prevent_pinning: bool,
}

/// An app whose icon is missing: (umid, path) to request an extraction for.
pub type MissingIcon = (Option<String>, Option<PathBuf>);

/// What decides whether the dock auto-hides (ported from `weg/state/hidden.svelte.ts`).
#[derive(Debug, Clone, PartialEq)]
pub struct AutoHideInputs {
    pub hide_mode: HideMode,
    pub delay_to_show: u32,
    pub delay_to_hide: u32,
    /// An app window of the dock monitor intersects the dock area while an app is focused.
    pub overlapped: bool,
    /// The focused window is fullscreen: the dock gets out of the way.
    pub fullscreen: bool,
    /// A window asks for attention and the settings want the dock shown for it.
    pub attention: bool,
    /// Monitor of the dock, for the screen-edge trigger.
    pub monitor: Rect,
    /// The dock band (its width, from the margin above it to the screen edge): overlap test
    /// and reserved screen area.
    pub area: Rect,
}

/// Everything the dock draws.
#[derive(Debug, Clone, PartialEq)]
pub struct DockModel {
    pub config: DockConfig,
    pub autohide: AutoHideInputs,
    pub items: Vec<DockItem>,
    /// Apps whose icon is missing: (umid, path) to request an extraction for.
    pub missing_icons: Vec<MissingIcon>,
}

/// Where the mouse keeps the dock shown: the bottom screen edge, plus the dock itself while it
/// is visible. Written by the dock thread, read by the cursor poll (`platform/cursor`).
static MOUSE_ZONE: LazyLock<TracedMutex<Option<MouseZone>>> =
    LazyLock::new(|| TracedMutex::new(None));
/// Whether the mouse is in [`MOUSE_ZONE`], as last seen by the cursor poll.
pub static MOUSE_IN_ZONE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct MouseZone {
    pub monitor: Rect,
    pub dock: Option<Rect>,
}

impl MouseZone {
    /// Same edge threshold as the webview dock (`weg/state/system.svelte.ts`).
    const EDGE: i32 = 2;

    fn contains(&self, p: &Point) -> bool {
        let m = &self.monitor;
        let at_edge = p.x >= m.left
            && p.x <= m.right
            && p.y >= m.bottom - 1 - Self::EDGE
            && p.y <= m.bottom - 1 + Self::EDGE;
        let on_dock = self
            .dock
            .as_ref()
            .is_some_and(|d| p.x >= d.left && p.x < d.right && p.y >= d.top && p.y < d.bottom);
        at_edge || on_dock
    }
}

pub fn set_mouse_zone(zone: Option<MouseZone>) {
    *MOUSE_ZONE.lock() = zone;
}

/// Keeps the dock shown whatever its hide mode, while something drawn on it needs it (the
/// snowplow driving over it).
pub static HELD_OPEN: AtomicBool = AtomicBool::new(false);

pub fn hold_open(on: bool) {
    if HELD_OPEN.swap(on, Ordering::AcqRel) != on {
        imp::post_autohide_check();
    }
}

/// The dock capsule while the dock is shown (physical px), for widgets drawn on top of it
/// (the snow). Written by the dock thread.
static SHOWN_DOCK: LazyLock<TracedMutex<Option<Rect>>> = LazyLock::new(|| TracedMutex::new(None));

pub fn set_shown_dock(rect: Option<Rect>) {
    *SHOWN_DOCK.lock() = rect;
}

/// The dock capsule while the native dock is shown, `None` when hidden or not running.
pub fn shown_dock_rect() -> Option<Rect> {
    if !is_active() {
        return None;
    }
    SHOWN_DOCK.lock().clone()
}

/// Popup windows the dock opened (window preview, context menu), by webview label. While one is
/// visible under the mouse it counts as part of the dock, so moving onto it keeps the dock up.
static DOCK_POPUPS: LazyLock<TracedMutex<HashMap<String, WindowHandle>>> =
    LazyLock::new(|| TracedMutex::new(HashMap::new()));

/// Remembers the window of a popup widget the dock just triggered. The widget may still be
/// creating its webview, so this waits for it (up to ~2 s); call it off the dock thread.
pub fn track_popup(label: WidgetWebviewLabel) {
    let known = DOCK_POPUPS.lock().get(&label.raw).copied();
    if known.is_some_and(imp::is_window) {
        return;
    }
    for _ in 0..40 {
        if let Some(webview) = get_app_handle().get_webview_window(&label.raw)
            && let Ok(window) = webview::native_window(&webview)
        {
            DOCK_POPUPS.lock().insert(label.raw, window.handle());
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn popup_under(pos: &Point) -> bool {
    let popups: Vec<WindowHandle> = DOCK_POPUPS.lock().values().copied().collect();
    popups
        .into_iter()
        .any(|hwnd| imp::visible_window_contains(hwnd, pos))
}

/// Called by the cursor poll on every move. Wakes the dock only when the mouse enters or leaves
/// its zone.
pub fn on_cursor_moved(pos: &Point) {
    let Some(zone) = MOUSE_ZONE.lock().clone() else {
        return;
    };
    let inside = zone.contains(pos) || popup_under(pos);
    if MOUSE_IN_ZONE.swap(inside, Ordering::AcqRel) != inside {
        imp::post_autohide_check();
    }
}

/// Whether the native dock replaces the webview dock with the current settings.
pub fn is_active() -> bool {
    let weg = &FULL_STATE.load().settings.by_widget.weg;
    weg.enabled && weg.renderer == WegRenderer::Native
}

/// Starts or stops the native dock to match the current settings, and makes a running dock
/// re-read everything.
pub fn sync() {
    let mut dock = DOCK.lock();
    if !is_active() {
        *dock = None;
        return;
    }
    match dock.as_ref() {
        Some(_) => request_refresh(),
        None => {
            subscribe_to_changes();
            *dock = Some(imp::DockThread::spawn());
        }
    }
}

/// Wakes the dock thread so it rebuilds its model. Non-blocking and lock-free: safe from any
/// thread, including event handlers that hold other locks.
pub fn request_refresh() {
    imp::post_refresh();
}

fn subscribe_to_changes() {
    static SUBSCRIBED: Once = Once::new();
    SUBSCRIBED.call_once(|| {
        UserAppsManager::subscribe(|_| request_refresh());
        // focus moving to the desktop or to non-app windows does not reach UserAppsManager
        HookManager::subscribe(|(event, _)| {
            if event == WindowEvent::Foregrounded {
                request_refresh();
            }
        });
    });
}

/// Reads the global state. Called on the dock thread.
pub fn compute_model() -> Result<DockModel> {
    let weg = FULL_STATE.load().settings.by_widget.weg.clone();
    if weg.position != SeelenWegSide::Bottom {
        log::warn!("Native dock: only the bottom position is supported yet, using bottom");
    }

    let monitor = Monitor::primary();
    let rect = monitor.rect()?;
    let scale = monitor.scale_factor()? as f32;
    let px = |dip: u32| (dip as f32 * scale).round() as i32;

    let windows: Vec<UserAppWindow> = UserAppsManager::instance().interactable_windows.to_vec();
    let windows = match weg.temporal_items_visibility {
        WegTemporalItemsVisibility::All => windows,
        WegTemporalItemsVisibility::OnMonitor => {
            let id = monitor.stable_id()?;
            windows.into_iter().filter(|w| w.monitor == id).collect()
        }
    };
    let foreground = Window::get_foregrounded().handle();

    let (items, missing_icons) = build_items(&windows, |w| w.id.handle == foreground);

    let (item, padding, gap) = (px(weg.size), px(weg.padding), px(weg.space_between_items));
    let slots: i32 = items
        .iter()
        .map(|i| match i {
            DockItem::App(_) => item,
            DockItem::Separator => gap,
        })
        .sum();
    let count = items.len() as i32;
    let content = if count == 0 {
        item
    } else {
        slots + (count - 1) * gap
    };
    let side = padding + (item as f32 * SIDE_RATIO).round() as i32;
    let width = content + 2 * side;
    let height = item + 2 * padding;
    let x = rect.left + (rect.right - rect.left - width) / 2;
    let y = rect.bottom - px(weg.margin) - height;

    // the dock area: its width, from the margin above it down to the screen edge
    let area = Rect {
        left: x,
        top: y - px(weg.margin),
        right: x + width,
        bottom: rect.bottom,
    };
    let foreground_app = windows.iter().find(|w| w.id.handle == foreground);
    let overlapped = foreground_app.is_some()
        && windows.iter().any(|w| {
            !w.is_iconic
                && w.rect.as_ref().is_some_and(|r| {
                    !(area.right <= r.left
                        || area.left >= r.right
                        || area.bottom <= r.top
                        || area.top >= r.bottom)
                })
        });
    let attention = match weg.reveal_on_attention {
        WegAttentionReveal::Never => false,
        WegAttentionReveal::WhileFlashing => windows
            .iter()
            .any(|w| w.attention == WindowAttention::Flashing),
        WegAttentionReveal::UntilActivated => windows
            .iter()
            .any(|w| w.attention == WindowAttention::Highlighted),
    };

    Ok(DockModel {
        autohide: AutoHideInputs {
            hide_mode: weg.hide_mode,
            delay_to_show: weg.delay_to_show,
            delay_to_hide: weg.delay_to_hide,
            overlapped,
            fullscreen: foreground_app.is_some_and(|w| w.is_fullscreen),
            attention,
            monitor: rect,
            area,
        },
        config: DockConfig {
            x,
            y,
            width,
            height,
            scale,
            glass: weg.glass_mode,
            item,
            padding,
            gap,
            icon: (item as f32 * ICON_RATIO).round() as i32,
            side,
        },
        items,
        missing_icons,
    })
}

/// Pinned items in their groups (left | center + unpinned apps | right), separators between
/// non-empty groups. Unpinned stored items without windows are dropped and windows not covered
/// by any item become unpinned items grouped by umid or process path, like the webview dock
/// (`weg/state/items.svelte.ts`). Plugin and media items are not supported yet.
fn build_items(
    windows: &[UserAppWindow],
    is_focused: impl Fn(&UserAppWindow) -> bool,
) -> (Vec<DockItem>, Vec<MissingIcon>) {
    let stored = WEG_ITEMS_MANAGER.get();
    let mut missing = Vec::new();
    let mut covered: HashSet<isize> = HashSet::new();

    let mut app_item = |data: &WegItemData, missing: &mut Vec<_>| -> Option<AppItem> {
        let item_windows = get_windows_for_item(data, windows);
        if !data.pinned && item_windows.is_empty() {
            return None;
        }
        for w in &item_windows {
            covered.insert(w.id.handle);
        }
        let icon_path = data
            .relaunch
            .as_ref()
            .and_then(|r| r.icon.as_ref().map(PathBuf::from))
            .unwrap_or_else(|| data.path.clone());
        let source = AppSource {
            stored_id: Some(data.id),
            display_name: data.display_name.clone(),
            umid: data.umid.clone(),
            path: data.path.clone(),
            relaunch: data.relaunch.clone(),
            pinned: data.pinned,
            prevent_pinning: data.prevent_pinning,
        };
        Some(app(
            data.id.to_string(),
            source,
            Some(icon_path),
            &item_windows,
            &is_focused,
            missing,
        ))
    };

    let mut group = |items: &[WegItem], missing: &mut Vec<_>| -> Vec<AppItem> {
        items
            .iter()
            .filter_map(|item| match item {
                WegItem::AppOrFile(data) => app_item(data, missing),
                _ => None,
            })
            .collect()
    };

    let left = group(&stored.left, &mut missing);
    let mut center = group(&stored.center, &mut missing);
    let right = group(&stored.right, &mut missing);

    // windows no item covers become unpinned items, in window order
    let mut seen = HashSet::new();
    for w in windows {
        if covered.contains(&w.id.handle) {
            continue;
        }
        let Some(key) = w.umid.clone().or_else(|| {
            w.process
                .path
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase())
        }) else {
            continue;
        };
        if !seen.insert(key.clone()) {
            continue;
        }
        let group: Vec<&UserAppWindow> = windows
            .iter()
            .filter(|other| {
                other.umid.as_ref() == Some(&key)
                    || (other.umid.is_none()
                        && other
                            .process
                            .path
                            .as_ref()
                            .is_some_and(|p| p.to_string_lossy().to_lowercase() == key))
            })
            .collect();
        let icon_path = w
            .relaunch
            .as_ref()
            .and_then(|r| r.icon.as_ref().map(PathBuf::from))
            .or_else(|| w.process.path.clone());
        let source = AppSource {
            stored_id: None,
            display_name: w.app_name.clone(),
            umid: w.umid.clone(),
            path: w.process.path.clone().unwrap_or_default(),
            relaunch: w.relaunch.clone(),
            pinned: false,
            prevent_pinning: w.prevent_pinning,
        };
        center.push(app(
            key,
            source,
            icon_path,
            &group,
            &is_focused,
            &mut missing,
        ));
    }

    let mut items = Vec::new();
    for part in [left, center, right] {
        if part.is_empty() {
            continue;
        }
        if !items.is_empty() {
            items.push(DockItem::Separator);
        }
        items.extend(part.into_iter().map(|app| DockItem::App(Box::new(app))));
    }
    (items, missing)
}

fn app(
    key: String,
    source: AppSource,
    icon_path: Option<PathBuf>,
    windows: &[&UserAppWindow],
    is_focused: &impl Fn(&UserAppWindow) -> bool,
    missing: &mut Vec<MissingIcon>,
) -> AppItem {
    let umid = source.umid.as_deref();
    let icon = RESOURCES
        .app_icon_file(umid, icon_path.as_deref())
        .filter(|file| is_drawable_icon(file));
    if icon.is_none() {
        missing.push((umid.map(str::to_owned), icon_path));
    }
    AppItem {
        key,
        icon,
        windows: windows.iter().map(|w| w.id).collect(),
        focused: windows.iter().any(|w| is_focused(w)),
        attention: windows.iter().any(|w| w.attention != WindowAttention::None),
        source,
    }
}

/// The dock decodes raster icons only (the extractor writes WebP); SVG placeholders are skipped.
fn is_drawable_icon(file: &std::path::Path) -> bool {
    file.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "webp" | "png" | "jpg" | "jpeg" | "ico" | "bmp"
        )
    })
}

/// Asks the icon extractor for icons the dock is missing; each app is asked once per run.
pub fn request_missing_icons(missing: &[MissingIcon]) {
    static REQUESTED: LazyLock<TracedMutex<HashSet<String>>> =
        LazyLock::new(|| TracedMutex::new(HashSet::new()));
    for (umid, path) in missing {
        let key = format!("{umid:?}|{path:?}");
        if !REQUESTED.lock().insert(key) {
            continue;
        }
        crate::tauri_handlers::Handlers::get_icon(path.clone(), umid.clone()).log_error();
    }
}
