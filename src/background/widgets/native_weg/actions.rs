//! What the native dock does on clicks: launch, toggle, preview, context menu, pin/unpin.
//! Mirrors the webview dock (`weg/components/items/UserApplicationItem.svelte`, `weg/appMenu.ts`).

use std::sync::{LazyLock, Once};

use seelen_core::{
    Point, Rect,
    state::{
        Alignment, TriggerSource, WegItem, WegItemData, WegMiddleClickAction, WidgetTriggerPayload,
        context_menu::{ContextMenu, ContextMenuItem},
    },
    system_state::WindowIdentity,
};
use tauri::Listener;

use super::{AppItem, AppSource, request_refresh, track_popup};
use crate::{
    app::get_app_handle,
    error::{Result, ResultLogExt},
    platform::{
        shell,
        window::{Window, WindowState},
    },
    state::{FULL_STATE, WEG_ITEMS_MANAGER},
    utils::lock_free::TracedMutex,
    widgets::webview::WidgetWebviewLabel,
};

/// Event label the context menu widget sends its callbacks to.
const MENU_OWNER: &str = "native-weg";
const MENU_EVENT: &str = "native-weg::app-menu";

/// The item whose context menu is open.
static MENU_ITEM: LazyLock<TracedMutex<Option<AppItem>>> = LazyLock::new(|| TracedMutex::new(None));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

/// `anchor` is the item rect on screen, in physical pixels.
pub fn on_click(item: &AppItem, button: Button, anchor: Rect) {
    let result = match button {
        Button::Left => match item.windows.len() {
            0 => launch(&item.source, false),
            1 => toggle(&item.windows[0]),
            _ => show_preview(item, anchor, TriggerSource::Click),
        },
        Button::Middle => {
            let action = FULL_STATE.load().settings.by_widget.weg.middle_click_action;
            match (action, item.windows.first()) {
                (WegMiddleClickAction::CloseApp, Some(window)) => {
                    Window::try_from(window).and_then(|w| w.close())
                }
                _ => launch(&item.source, false),
            }
        }
        Button::Right => show_menu(item),
    };
    result.log_error();
}

/// Starts the app, from its relaunch info, its umid or its path (like `launchItem`).
fn launch(source: &AppSource, elevated: bool) -> Result<()> {
    let (program, args, working_dir) = match &source.relaunch {
        Some(relaunch) => (
            relaunch.command.clone(),
            relaunch.args.as_ref().map(|a| a.to_string()),
            relaunch.working_dir.clone(),
        ),
        None => match &source.umid {
            Some(umid) => (format!("shell:AppsFolder\\{umid}"), None, None),
            None => (source.path.to_string_lossy().to_string(), None, None),
        },
    };
    // launching can take a moment, keep the dock responsive
    std::thread::spawn(move || {
        shell::execute(&program, args.as_deref(), working_dir.as_deref(), elevated).log_error();
    });
    Ok(())
}

/// Minimizes the window if it is the focused one, otherwise brings it to the front.
fn toggle(id: &WindowIdentity) -> Result<()> {
    let window = Window::try_from(id)?;
    if window.is_focused() {
        window.set_state_async(WindowState::Minimized)
    } else {
        window.unminimize()?;
        window.focus()
    }
}

pub fn show_preview(item: &AppItem, anchor: Rect, source: TriggerSource) -> Result<()> {
    let mut payload = WidgetTriggerPayload::new("@seelen/weg-preview".into());
    payload.desired_position = Some(Point {
        x: (anchor.left + anchor.right) / 2,
        y: anchor.top,
    });
    payload.align_x = Some(Alignment::Center);
    payload.align_y = Some(Alignment::End);
    payload.source = Some(source);
    payload.anchor_rect = Some(anchor);
    payload.add_custom_arg("hwnds", serde_json::to_value(&item.windows)?);
    let id = payload.id.clone();
    crate::tauri_handlers::Handlers::trigger_widget(payload)?;
    track_popup(WidgetWebviewLabel::new(&id, None, None));
    Ok(())
}

fn show_menu(item: &AppItem) -> Result<()> {
    listen_menu_clicks();
    static MENU_ID: LazyLock<uuid::Uuid> = LazyLock::new(uuid::Uuid::new_v4);

    let entry = |key: &str, icon: &str, label: String, danger: bool| ContextMenuItem::Item {
        key: key.to_string(),
        value: None,
        icon: Some(icon.to_string()),
        label,
        callback_event: MENU_EVENT.to_string(),
        checked: None,
        disabled: None,
        danger: danger.then_some(true),
    };

    let source = &item.source;
    let mut items = Vec::new();
    if !source.prevent_pinning {
        items.push(if source.pinned {
            entry(
                "unpin",
                "RiUnpinLine",
                t!("native_dock.unpin").to_string(),
                false,
            )
        } else {
            entry(
                "pin",
                "RiPushpinLine",
                t!("native_dock.pin").to_string(),
                false,
            )
        });
        items.push(ContextMenuItem::Separator);
    }
    items.push(entry(
        "run",
        "IoOpenOutline",
        source.display_name.clone(),
        false,
    ));
    items.push(entry(
        "open_location",
        "MdOutlineMyLocation",
        t!("native_dock.open_file_location").to_string(),
        false,
    ));
    items.push(entry(
        "run_as",
        "MdOutlineAdminPanelSettings",
        t!("native_dock.run_as").to_string(),
        false,
    ));
    if !item.windows.is_empty() {
        let many = item.windows.len() > 1;
        items.push(ContextMenuItem::Separator);
        let close = if many {
            "native_dock.close_multiple"
        } else {
            "native_dock.close"
        };
        items.push(entry("close", "BiWindowClose", t!(close).to_string(), true));
        if FULL_STATE.load().settings.by_widget.weg.show_end_task {
            let kill = if many {
                "native_dock.kill_multiple"
            } else {
                "native_dock.kill"
            };
            items.push(entry(
                "kill",
                "MdOutlineDangerous",
                t!(kill).to_string(),
                true,
            ));
        }
    }

    *MENU_ITEM.lock() = Some(item.clone());
    let menu = ContextMenu {
        identifier: *MENU_ID,
        meta: None,
        items,
        align_x: Some(Alignment::Center),
        align_y: Some(Alignment::End),
    };
    // no owner window: the dock must never become the active window (it would steal the
    // focus when the menu closes and break the focused-app logic of the clicks)
    crate::tauri_handlers::Handlers::trigger_native_context_menu(menu, MENU_OWNER, None)?;
    track_popup(WidgetWebviewLabel::new(
        &"@seelen/context-menu".into(),
        None,
        Some(&*MENU_ID),
    ));
    Ok(())
}

fn listen_menu_clicks() {
    static LISTENING: Once = Once::new();
    LISTENING.call_once(|| {
        get_app_handle().listen_any(MENU_EVENT, |event| {
            let key = serde_json::from_str::<serde_json::Value>(event.payload())
                .ok()
                .and_then(|v| v.get("key")?.as_str().map(str::to_owned));
            let Some(item) = MENU_ITEM.lock().take() else {
                return;
            };
            if let Some(key) = key {
                on_menu_click(&key, &item).log_error();
            }
        });
    });
}

fn on_menu_click(key: &str, item: &AppItem) -> Result<()> {
    match key {
        "pin" => set_pinned(item, true),
        "unpin" => set_pinned(item, false),
        "run" => launch(&item.source, false),
        "run_as" => launch(&item.source, true),
        "open_location" => {
            crate::tauri_handlers::Handlers::select_file_on_explorer(item.source.path.clone())
        }
        "close" => {
            for id in &item.windows {
                Window::try_from(id)?.close().log_error();
            }
            Ok(())
        }
        "kill" => {
            for id in &item.windows {
                Window::try_from(id)?.process().kill().log_error();
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Pins an app (adding it to the center group if it is not stored yet) or unpins it (kept
/// while it has windows, removed otherwise), like the webview dock.
fn set_pinned(item: &AppItem, pinned: bool) -> Result<()> {
    let source = &item.source;
    let has_windows = !item.windows.is_empty();
    let mut items = WEG_ITEMS_MANAGER.get();
    let mut found = false;
    if let Some(id) = source.stored_id {
        for group in [&mut items.left, &mut items.center, &mut items.right] {
            group.retain_mut(|item| {
                let WegItem::AppOrFile(data) = item else {
                    return true;
                };
                if data.id != id {
                    return true;
                }
                found = true;
                data.pinned = pinned;
                pinned || has_windows
            });
        }
    }
    if !found && pinned {
        items.center.push(WegItem::AppOrFile(WegItemData {
            id: uuid::Uuid::new_v4(),
            display_name: source.display_name.clone(),
            umid: source.umid.clone(),
            path: source.path.clone(),
            pinned: true,
            prevent_pinning: source.prevent_pinning,
            relaunch: source.relaunch.clone(),
        }));
    }
    WEG_ITEMS_MANAGER.write(items)?;
    request_refresh();
    Ok(())
}
