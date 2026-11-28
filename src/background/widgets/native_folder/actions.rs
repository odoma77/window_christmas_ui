//! Context menus of the app folder (Seelen's context-menu widget), like the WPF widget had:
//! per app (open, open location, move to desktop) and for the folder (show it in Explorer,
//! glass material, turn the folder off).

use std::{
    path::PathBuf,
    sync::{
        LazyLock, Once,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use seelen_core::state::{
    Alignment, Settings, WegGlassMode,
    context_menu::{ContextMenu, ContextMenuItem},
};
use tauri::{Listener, Manager};

use super::{imp, launch, request_refresh, vault_dir};
use crate::{
    app::get_app_handle,
    error::{Result, ResultLogExt},
    state::FULL_STATE,
    utils::lock_free::TracedMutex,
    widgets::webview::{self, WidgetWebviewLabel},
};

/// Event label the context menu widget sends its callbacks to.
const MENU_OWNER: &str = "native-folder";
const MENU_EVENT: &str = "native-folder::menu";
static MENU_ID: LazyLock<uuid::Uuid> = LazyLock::new(uuid::Uuid::new_v4);

/// A menu of the folder is on screen: the opened folder must not close when the menu takes
/// the focus. Read by the folder window procedure.
pub static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// What the open menu is about.
static MENU_TARGET: LazyLock<TracedMutex<Option<MenuTarget>>> =
    LazyLock::new(|| TracedMutex::new(None));

#[derive(Debug, Clone)]
pub enum MenuTarget {
    Item(PathBuf),
    Folder,
}

/// Shows the menu and waits until it closes (up to a few minutes), then tells the folder.
/// Blocks: call it off the folder thread (the menu webview creation needs that thread free).
pub fn show_menu(target: MenuTarget) {
    listen_menu_clicks();
    let entry = |key: &str, icon: &str, label: String| ContextMenuItem::Item {
        key: key.to_string(),
        value: None,
        icon: Some(icon.to_string()),
        label,
        callback_event: MENU_EVENT.to_string(),
        checked: None,
        disabled: None,
        danger: None,
    };
    let items = match &target {
        MenuTarget::Item(_) => vec![
            entry(
                "open",
                "IoOpenOutline",
                t!("native_folder.open").to_string(),
            ),
            entry(
                "open_location",
                "MdOutlineMyLocation",
                t!("native_folder.open_file_location").to_string(),
            ),
            ContextMenuItem::Separator,
            entry(
                "move_to_desktop",
                "MdOutlineDesktopWindows",
                t!("native_folder.move_to_desktop").to_string(),
            ),
        ],
        MenuTarget::Folder => {
            let glass = FULL_STATE.load().settings.app_folder.glass_mode;
            let check = |key: &str, label: String, checked: bool| ContextMenuItem::Item {
                key: key.to_string(),
                value: None,
                icon: None,
                label,
                callback_event: MENU_EVENT.to_string(),
                checked: Some(checked),
                disabled: None,
                danger: None,
            };
            vec![
                entry(
                    "open_vault",
                    "MdFolderOpen",
                    t!("native_folder.open_vault").to_string(),
                ),
                ContextMenuItem::Separator,
                check(
                    "glass_acrylic",
                    t!("native_folder.glass_acrylic").to_string(),
                    glass == WegGlassMode::Acrylic,
                ),
                check(
                    "glass_clear",
                    t!("native_folder.glass_clear").to_string(),
                    glass == WegGlassMode::Clear,
                ),
                ContextMenuItem::Separator,
                entry(
                    "turn_off",
                    "MdOutlineVisibilityOff",
                    t!("native_folder.turn_off").to_string(),
                ),
            ]
        }
    };

    *MENU_TARGET.lock() = Some(target);
    MENU_OPEN.store(true, Ordering::Release);
    let menu = ContextMenu {
        identifier: *MENU_ID,
        meta: None,
        items,
        align_x: Some(Alignment::Start),
        align_y: Some(Alignment::Start),
    };
    // no owner window: Windows would activate it when the menu closes
    if let Err(err) =
        crate::tauri_handlers::Handlers::trigger_native_context_menu(menu, MENU_OWNER, None)
    {
        log::error!("App folder: can't show the menu: {err:?}");
    } else {
        wait_until_closed();
    }
    MENU_OPEN.store(false, Ordering::Release);
    imp::post_menu_closed();
}

/// The menu widget only reports item clicks, not dismissals: watch its window instead.
fn wait_until_closed() {
    let label = WidgetWebviewLabel::new(&"@seelen/context-menu".into(), None, Some(&*MENU_ID));
    let started = Instant::now();
    let mut hwnd = None;
    let mut seen = false;
    while started.elapsed() < Duration::from_secs(600) {
        std::thread::sleep(Duration::from_millis(100));
        if hwnd.is_none() {
            hwnd = get_app_handle()
                .get_webview_window(&label.raw)
                .and_then(|w| webview::native_window(&w).ok())
                .map(|w| w.handle());
        }
        let Some(handle) = hwnd else {
            if started.elapsed() > Duration::from_secs(3) {
                return; // never appeared
            }
            continue;
        };
        let visible = imp::is_visible(handle);
        if visible {
            seen = true;
        } else if seen || started.elapsed() > Duration::from_secs(3) {
            return;
        }
    }
}

fn listen_menu_clicks() {
    static LISTENING: Once = Once::new();
    LISTENING.call_once(|| {
        get_app_handle().listen_any(MENU_EVENT, |event| {
            let key = serde_json::from_str::<serde_json::Value>(event.payload())
                .ok()
                .and_then(|v| v.get("key")?.as_str().map(str::to_owned));
            let Some(target) = MENU_TARGET.lock().take() else {
                return;
            };
            if let Some(key) = key {
                on_menu_click(&key, target).log_error();
            }
        });
    });
}

fn on_menu_click(key: &str, target: MenuTarget) -> Result<()> {
    match (key, target) {
        ("open", MenuTarget::Item(path)) => launch(&path),
        ("open_location", MenuTarget::Item(path)) => {
            crate::tauri_handlers::Handlers::select_file_on_explorer(path)?
        }
        ("move_to_desktop", MenuTarget::Item(path)) => move_to_desktop(path)?,
        ("open_vault", _) => {
            let dir = vault_dir().to_string_lossy().to_string();
            std::thread::spawn(move || {
                crate::platform::shell::execute(&dir, None, None, false).log_error();
            });
        }
        ("glass_acrylic", _) => {
            update_settings(|s| s.app_folder.glass_mode = WegGlassMode::Acrylic)?
        }
        ("glass_clear", _) => update_settings(|s| s.app_folder.glass_mode = WegGlassMode::Clear)?,
        ("turn_off", _) => update_settings(|s| s.app_folder.enabled = false)?,
        _ => {}
    }
    Ok(())
}

/// Puts an app back on the user's desktop (renaming on conflicts).
fn move_to_desktop(path: PathBuf) -> Result<()> {
    let desktop = get_app_handle().path().desktop_dir()?;
    std::thread::spawn(move || {
        super::move_into(&[path], &desktop);
        request_refresh();
    });
    Ok(())
}

/// Same path as the settings window (`state_write_settings`): saves and notifies everything.
fn update_settings(change: impl FnOnce(&mut Settings)) -> Result<()> {
    let mut settings = FULL_STATE.load().settings.clone();
    change(&mut settings);
    settings.sanitize()?;
    FULL_STATE.rcu(move |state| {
        let mut state = state.cloned();
        state.settings = settings.clone();
        state
    });
    FULL_STATE.load().write_settings()
}
