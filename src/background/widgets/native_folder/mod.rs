//! Native app folder widget: an iOS-style glass folder on the desktop holding the shortcuts the
//! user moved into it. They live in a real folder on the desktop, named like the app folder
//! (`Desktop\Apps` by default): hidden while the widget shows it, visible again when the widget
//! or Seelen stops, so plain Windows still has them. On first run the store of the WPF
//! `DesktopGlassBox` widget it replaces (`~/.desktop-box/default`) moves there. See
//! `NATIVE_FOLDER_PLAN.md`. Enabled with `appFolder.enabled`.
//!
//! Like the native dock, a dedicated thread owns the window and the visual tree; anything that
//! changes what it shows only wakes it with [`request_refresh`].

mod actions;
mod desktop;
mod order;
mod paging;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_desktop;
#[cfg(windows)]
mod windows_dnd;

#[cfg(windows)]
use self::windows as imp;

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use notify_debouncer_full::{
    DebounceEventResult, Debouncer, NoCache, new_debouncer_opt,
    notify::{Config, ReadDirectoryChangesWatcher, RecursiveMode},
};
use seelen_core::state::WegGlassMode;
use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::{
    error::{Result, ResultLogExt},
    platform::monitor::Monitor,
    resources::RESOURCES,
    state::FULL_STATE,
    utils::lock_free::TracedMutex,
};

static FOLDER: LazyLock<TracedMutex<Option<imp::FolderThread>>> =
    LazyLock::new(|| TracedMutex::new(None));
/// Keeps the desktop icon layout and the white folder icons while the folder runs.
static KEEPER: LazyLock<TracedMutex<Option<windows_desktop::DesktopKeeper>>> =
    LazyLock::new(|| TracedMutex::new(None));
static VAULT: LazyLock<TracedMutex<PathBuf>> = LazyLock::new(|| TracedMutex::new(recorded_vault()));
static WATCHER: LazyLock<TracedMutex<Option<Debouncer<ReadDirectoryChangesWatcher, NoCache>>>> =
    LazyLock::new(|| TracedMutex::new(None));

/// Collapsed tile side, in DIP: two desktop grid cells, like the WPF widget.
const TILE_DIP: f32 = 160.0;
/// Opened folder side, in DIP: the same square, magnified.
const PANEL_DIP: f32 = 440.0;
/// iOS folder corner, relative to the side (same shape collapsed and opened).
const CORNER_RATIO: f32 = 0.22;
/// Apps per row and per page.
pub const COLUMNS: usize = 4;
pub const PAGE_SIZE: usize = COLUMNS * COLUMNS;
/// Layout of a square, relative to its side or to its cells, shared by the tile and the opened
/// folder so that opening is a pure zoom of the tile.
const PAD_RATIO: f32 = 0.085;
const ICON_RATIO: f32 = 0.62;
const ICON_TOP_RATIO: f32 = 0.07;
/// Labels and page dots exist only in the opened folder, in DIP.
const LABEL_FONT_DIP: f32 = 12.5;
const DOT_DIP: f32 = 7.0;
/// Distance kept from the screen edges when the opened folder would overflow.
const SCREEN_MARGIN_DIP: f32 = 12.0;

/// A 4x4 app grid inside a square of `side` px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub side: f32,
    pub pad: f32,
    pub cell: f32,
    pub icon: i32,
    pub icon_top: f32,
}

impl Grid {
    fn new(side: f32) -> Self {
        let pad = (side * PAD_RATIO).round();
        let cell = (side - 2.0 * pad) / COLUMNS as f32;
        Self {
            side,
            pad,
            cell,
            icon: (cell * ICON_RATIO).round() as i32,
            icon_top: (cell * ICON_TOP_RATIO).round(),
        }
    }

    /// Top-left of the cell of the `slot`-th app of a page.
    pub fn cell_origin(&self, slot: usize) -> (f32, f32) {
        let (col, row) = ((slot % COLUMNS) as f32, (slot / COLUMNS) as f32);
        (self.pad + col * self.cell, self.pad + row * self.cell)
    }

    /// Top-left of the icon of the `slot`-th app of a page.
    pub fn icon_origin(&self, slot: usize) -> (f32, f32) {
        let (x, y) = self.cell_origin(slot);
        (
            (x + (self.cell - self.icon as f32) / 2.0).round(),
            (y + self.icon_top).round(),
        )
    }
}

/// Geometry and material of the folder, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FolderConfig {
    /// Tile rectangle on the virtual desktop.
    pub x: i32,
    pub y: i32,
    pub tile: i32,
    pub radius: f32,
    pub scale: f32,
    pub glass: WegGlassMode,
    pub grid: Grid,
    /// The opened folder.
    pub panel: PanelLayout,
}

/// Geometry of the opened folder, in physical pixels. The panel rect is on the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelLayout {
    pub x: i32,
    pub y: i32,
    pub side: i32,
    pub radius: f32,
    pub grid: Grid,
    pub label_height: f32,
    pub label_font: f32,
    /// Page dots, centered in the bottom padding.
    pub dot: f32,
    pub dots_y: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FolderItem {
    pub path: PathBuf,
    pub name: String,
    /// Icon file in the system icon pack, `None` while it is not extracted yet.
    pub icon: Option<PathBuf>,
    /// What the shortcut runs, to count the minutes the app is in the foreground.
    pub target: Option<PathBuf>,
    pub brand: String,
}

impl FolderItem {
    /// Key of the item in the usage store.
    pub fn usage_key(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FolderModel {
    pub config: FolderConfig,
    pub items: Vec<FolderItem>,
}

/// Tile position in DIP, saved apart from the settings (it changes on every drag).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct SavedPosition {
    left: f64,
    top: f64,
}

pub fn is_active() -> bool {
    FULL_STATE.load().settings.app_folder.enabled
}

/// Starts or stops the folder to match the settings, and makes a running folder re-read
/// everything.
pub fn sync() {
    let mut folder = FOLDER.lock();
    if !is_active() {
        *folder = None; // the thread shows the vault again as it stops
        *WATCHER.lock() = None;
        if KEEPER.lock().take().is_some() {
            desktop::restore_folder_icons();
        }
        return;
    }
    let mut keeper = KEEPER.lock();
    if keeper.is_none() {
        *keeper = Some(windows_desktop::DesktopKeeper::spawn());
    }
    drop(keeper);
    let moved = place_vault();
    match folder.as_ref() {
        Some(_) => {
            if moved {
                // renamed in the settings: same folder under its new name, still hidden
                watch_vault();
                imp::set_hidden(&vault_dir(), true);
            }
            request_refresh()
        }
        None => {
            watch_vault();
            *folder = Some(imp::FolderThread::spawn());
        }
    }
}

/// Seelen is quitting (or Windows is shutting down): leave the desktop as plain Windows shows
/// it, with the vault visible and the folders' own icons.
pub fn on_app_exit() {
    if is_active() {
        imp::set_hidden(&vault_dir(), false);
        desktop::restore_folder_icons();
    }
}

/// Wakes the folder thread so it rebuilds its model. Non-blocking, safe from any thread.
pub fn request_refresh() {
    imp::post_refresh();
}

pub fn store_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".desktop-box")
}

/// The folder holding the apps (on the desktop once [`place_vault`] ran).
pub fn vault_dir() -> PathBuf {
    VAULT.lock().clone()
}

/// The vault recorded by the last run, or on first run the WPF widget's store.
fn recorded_vault() -> PathBuf {
    std::fs::read_to_string(store_dir().join("vault.txt"))
        .ok()
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| store_dir().join("default"))
}

/// Puts the vault on the desktop under the app folder's name. True when it moved.
fn place_vault() -> bool {
    let desktop = match crate::app::get_app_handle().path().desktop_dir() {
        Ok(desktop) => desktop,
        Err(err) => {
            log::error!("App folder: no desktop folder: {err}");
            return false;
        }
    };
    let name = folder_name(&FULL_STATE.load().settings.app_folder.title);
    let current = vault_dir();
    let Some(vault) = relocate(&current, &desktop, &name) else {
        return false;
    };
    std::fs::create_dir_all(store_dir()).log_error();
    std::fs::write(
        store_dir().join("vault.txt"),
        vault.to_string_lossy().as_bytes(),
    )
    .log_error();
    log::info!("App folder: apps kept in {vault:?}");
    *VAULT.lock() = vault;
    true
}

/// Moves the vault `current` to `desktop\name`, keeping everything in it. Never takes over a
/// folder the user already has there: a vault already on the desktop then keeps its name, and
/// one coming from elsewhere (first run) gets a free name like `Apps (1)`. The new vault, or
/// `None` when it stays where it is.
fn relocate(current: &Path, desktop: &Path, name: &str) -> Option<PathBuf> {
    let wanted = desktop.join(name);
    if wanted == current {
        std::fs::create_dir_all(current).log_error();
        return None;
    }
    let on_desktop = current.parent() == Some(desktop);
    let target = if !wanted.exists() {
        wanted
    } else if !on_desktop {
        unique_target(desktop, std::ffi::OsStr::new(name))
    } else {
        log::warn!("App folder: {wanted:?} exists already, keeping {current:?}");
        std::fs::create_dir_all(current).log_error();
        return None;
    };
    if current.is_dir() {
        if let Err(err) = std::fs::rename(current, &target) {
            log::error!("App folder: can't move {current:?} to {target:?}: {err}");
            return None;
        }
    } else {
        std::fs::create_dir_all(&target).log_error();
    }
    Some(target)
}

/// A folder name from the app folder's name: without the characters Windows forbids.
fn folder_name(title: &str) -> String {
    let name: String = title
        .chars()
        .filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c))
        .collect();
    let name = name.trim().trim_end_matches('.').trim_end();
    if name.is_empty() {
        "Apps".to_owned()
    } else {
        name.to_owned()
    }
}

fn watch_vault() {
    let dir = vault_dir();
    std::fs::create_dir_all(&dir).log_error();
    *WATCHER.lock() = None;
    let debouncer = new_debouncer_opt::<_, ReadDirectoryChangesWatcher, NoCache>(
        Duration::from_millis(200),
        None,
        |result: DebounceEventResult| {
            if result.is_ok() {
                request_refresh();
            }
        },
        NoCache::new(),
        Config::default(),
    );
    match debouncer {
        Ok(mut debouncer) => {
            if let Err(err) = debouncer.watch(&dir, RecursiveMode::NonRecursive) {
                log::error!("App folder: can't watch {dir:?}: {err}");
            }
            *WATCHER.lock() = Some(debouncer);
        }
        Err(err) => log::error!("App folder: can't create the watcher: {err}"),
    }
}

/// Saved tile position; on first run, the one of the WPF widget it replaces.
fn saved_position() -> SavedPosition {
    let read = |file: &str| std::fs::read_to_string(store_dir().join(file)).ok();
    if let Some(saved) = read("native.json").and_then(|s| serde_json::from_str(&s).ok()) {
        return saved;
    }
    if let Some(old) =
        read("config.json").and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        && let (Some(left), Some(top)) = (old["Left"].as_f64(), old["Top"].as_f64())
    {
        return SavedPosition { left, top };
    }
    SavedPosition {
        left: 426.0,
        top: 40.0,
    }
}

/// Reads the settings, the saved position, the vault folder and the usage. Called on the folder
/// thread.
pub fn compute_model() -> Result<FolderModel> {
    let settings = FULL_STATE.load().settings.app_folder.clone();
    let monitor = Monitor::primary();
    let rect = monitor.rect()?;
    let scale = monitor.scale_factor()? as f32;
    let position = saved_position();

    let items: Vec<FolderItem> = std::fs::read_dir(vault_dir())
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| !is_hidden_entry(p))
                .map(|path| {
                    let name = display_name(&path);
                    let (target, company) = target_and_company(&path);
                    FolderItem {
                        icon: icon_for(&path),
                        brand: order::brand_key(company.as_deref(), &name),
                        target,
                        name,
                        path,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    // most used first, same brand together
    let scores = order::scores();
    let rankable: Vec<order::Rankable> = items
        .iter()
        .map(|item| order::Rankable {
            name: &item.name,
            brand: &item.brand,
            score: scores.get(&item.usage_key()).copied().unwrap_or(0.0),
        })
        .collect();
    let items: Vec<FolderItem> = order::ranked(&rankable)
        .into_iter()
        .map(|i| items[i].clone())
        .collect();

    let px = |dip: f32| (dip * scale).round();
    let tile = px(TILE_DIP);
    // on the desktop grid as it is now (it moves when the top bar reserves more or less space)
    let screen = (
        (rect.right - rect.left) as f64 / scale as f64,
        (rect.bottom - rect.top) as f64 / scale as f64,
    );
    let (left, top) = snap_to_grid(position.left, position.top, screen, grid_top(&monitor));
    let x = rect.left + (left * scale as f64).round() as i32;
    let y = rect.top + (top * scale as f64).round() as i32;

    // opened folder: the tile magnified from its corner, kept inside the screen
    let work = monitor.work_area().unwrap_or(rect.clone());
    let margin = px(SCREEN_MARGIN_DIP) as i32;
    let side = px(PANEL_DIP)
        .min((work.bottom - work.top - 2 * margin) as f32)
        .min((work.right - work.left - 2 * margin) as f32);
    let grid = Grid::new(side);
    let panel = PanelLayout {
        x: x.min(work.right - margin - side as i32)
            .max(work.left + margin),
        y: y.min(work.bottom - margin - side as i32)
            .max(work.top + margin),
        side: side as i32,
        radius: (side * CORNER_RATIO).round(),
        grid,
        label_height: (grid.cell * 0.2).round(),
        label_font: px(LABEL_FONT_DIP),
        dot: px(DOT_DIP),
        dots_y: side - grid.pad / 2.0,
    };

    Ok(FolderModel {
        config: FolderConfig {
            x,
            y,
            tile: tile as i32,
            radius: (tile * CORNER_RATIO).round(),
            scale,
            glass: settings.glass_mode,
            grid: Grid::new(tile),
            panel,
        },
        items,
    })
}

/// What a shortcut runs and who makes it, cached per shortcut (version info reads are slow).
fn target_and_company(path: &Path) -> (Option<PathBuf>, Option<String>) {
    type Cache = std::collections::HashMap<PathBuf, (Option<PathBuf>, Option<String>)>;
    static CACHE: LazyLock<TracedMutex<Cache>> = LazyLock::new(|| TracedMutex::new(Cache::new()));
    if let Some(hit) = CACHE.lock().get(path) {
        return hit.clone();
    }
    let is_shortcut = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    let target = if is_shortcut {
        crate::windows_api::WindowsApi::resolve_lnk_target(path)
            .ok()
            .map(|(target, _, _)| target)
            .filter(|t| !t.as_os_str().is_empty())
    } else {
        Some(path.to_path_buf())
    };
    let company = target.as_deref().and_then(imp::company_name);
    let result = (target, company);
    CACHE.lock().insert(path.to_path_buf(), result.clone());
    result
}

/// Counts a minute of use for the folder app that is in the foreground, if any (then true).
pub fn record_foreground_minute(items: &[FolderItem]) -> bool {
    let Ok(exe) = crate::platform::window::Window::get_foregrounded().exe_path() else {
        return false;
    };
    let exe = exe.to_string_lossy().to_lowercase();
    let used = items.iter().find(|item| {
        item.target
            .as_ref()
            .is_some_and(|t| t.to_string_lossy().to_lowercase() == exe)
    });
    match used {
        Some(item) => {
            order::record(&item.usage_key(), order::MINUTE_POINTS);
            true
        }
        None => false,
    }
}

/// Desktop icon grid the tile snaps to, in DIP (same as the WPF widget).
const GRID_W: f64 = 84.0;
const GRID_H: f64 = 102.0;
const GRID_LEFT: f64 = 6.0;
/// The first icon row starts this far below the top of the work area (below the top bar).
const GRID_BELOW_WORK_AREA: f64 = 8.0;

/// Top of the desktop icon grid in DIP from the top of the primary monitor: it follows the work
/// area, so it moves with the space the top bar reserves.
pub(crate) fn grid_top(monitor: &Monitor) -> f64 {
    let top = || -> Result<f64> {
        let rect = monitor.rect()?;
        let work = monitor.work_area()?;
        Ok((work.top - rect.top) as f64 / monitor.scale_factor()?)
    };
    top().unwrap_or(32.0) + GRID_BELOW_WORK_AREA
}

/// Snaps a tile position (DIP, relative to the monitor) to the desktop grid starting at
/// `grid_top` and keeps the tile on screen (`screen` is the monitor size in DIP).
fn snap_to_grid(left: f64, top: f64, screen: (f64, f64), grid_top: f64) -> (f64, f64) {
    let tile = TILE_DIP as f64;
    snap_rect_to_grid(left, top, (tile, tile), screen, grid_top)
}

/// [`snap_to_grid`] for a widget of any `size` (DIP): the other desktop widgets use the same
/// grid as the app folder.
pub(crate) fn snap_rect_to_grid(
    left: f64,
    top: f64,
    size: (f64, f64),
    screen: (f64, f64),
    grid_top: f64,
) -> (f64, f64) {
    let col = ((left - GRID_LEFT) / GRID_W).round().max(0.0);
    let row = ((top - grid_top) / GRID_H).round().max(0.0);
    let left = GRID_LEFT + col * GRID_W;
    let top = grid_top + row * GRID_H;
    let min_top = grid_top - 4.0;
    (
        left.clamp(4.0, (screen.0 - size.0 - 4.0).max(4.0)),
        top.clamp(min_top, (screen.1 - size.1 - 64.0).max(min_top)),
    )
}

/// Saves where the user dropped the tile (physical px on the virtual desktop), snapped to the
/// desktop grid, and redraws there.
pub fn save_tile_position(x: i32, y: i32) -> Result<()> {
    let monitor = Monitor::primary();
    let rect = monitor.rect()?;
    let scale = monitor.scale_factor()?;
    let screen = (
        (rect.right - rect.left) as f64 / scale,
        (rect.bottom - rect.top) as f64 / scale,
    );
    let (left, top) = snap_to_grid(
        (x - rect.left) as f64 / scale,
        (y - rect.top) as f64 / scale,
        screen,
        grid_top(&monitor),
    );
    let json = serde_json::to_string(&SavedPosition { left, top })?;
    std::fs::write(store_dir().join("native.json"), json)?;
    request_refresh();
    Ok(())
}

/// Moves dropped files into the vault, renaming on conflicts. Files the user can't move (e.g.
/// shortcuts of the public desktop) go through the shell file operation, which asks for
/// elevation itself (no command line is built from file names).
pub fn move_into(files: &[PathBuf], vault: &Path) {
    for source in files {
        let Some(name) = source.file_name() else {
            continue;
        };
        let target = unique_target(vault, name);
        match std::fs::rename(source, &target) {
            Ok(()) => {}
            #[cfg(windows)]
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if let Err(err) = windows_dnd::shell_move(source, vault, &name) {
                    log::error!("App folder: can't move {source:?} into the folder: {err:?}");
                }
            }
            Err(err) => log::error!("App folder: can't move {source:?} into the folder: {err}"),
        }
    }
    request_refresh();
}

/// `name`, or `name (1).ext`, `name (2).ext`... if taken.
fn unique_target(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|candidate| !candidate.exists())
        .unwrap_or(first)
}

/// Opens a folder item like a double click on the desktop would, off the calling thread, and
/// counts the launch for the usage order.
pub fn launch(path: &Path) {
    if let Some(name) = path.file_name() {
        order::record(&name.to_string_lossy(), order::LAUNCH_POINTS);
    }
    let path = path.to_string_lossy().to_string();
    std::thread::spawn(move || {
        crate::platform::shell::execute(&path, None, None, false).log_error();
    });
}

fn is_hidden_entry(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name == "desktop.ini" || name == "thumbs.db"
}

/// File name without the shortcut extension, like the desktop shows it.
fn display_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let lower = name.to_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        path.file_stem()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or(name)
    } else {
        name
    }
}

/// Icon from the system icon pack; asks the extractor once when it is missing.
fn icon_for(path: &Path) -> Option<PathBuf> {
    let icon = RESOURCES
        .app_icon_file(None, Some(path))
        .filter(|file| is_raster(file));
    if icon.is_none() {
        static REQUESTED: LazyLock<TracedMutex<std::collections::HashSet<PathBuf>>> =
            LazyLock::new(|| TracedMutex::new(std::collections::HashSet::new()));
        if REQUESTED.lock().insert(path.to_path_buf()) {
            crate::tauri_handlers::Handlers::get_icon(Some(path.to_path_buf()), None).log_error();
        }
    }
    icon
}

fn is_raster(file: &Path) -> bool {
    file.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "webp" | "png" | "jpg" | "jpeg" | "ico" | "bmp"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (f64, f64) = (1706.0, 1066.0); // 2560x1600 at 150 %

    #[test]
    fn snaps_to_the_nearest_desktop_cell() {
        assert_eq!(snap_to_grid(426.0, 40.0, SCREEN, 40.0), (426.0, 40.0)); // already on the grid
        assert_eq!(snap_to_grid(470.0, 95.0, SCREEN, 40.0), (510.0, 142.0));
        assert_eq!(snap_to_grid(440.0, 80.0, SCREEN, 40.0), (426.0, 40.0));
        // the top bar reserves more space: the grid, and a tile saved on its first row, move down
        assert_eq!(snap_to_grid(426.0, 40.0, SCREEN, 52.0), (426.0, 52.0));
        assert_eq!(snap_to_grid(426.0, 142.0, SCREEN, 52.0), (426.0, 154.0));
    }

    #[test]
    fn keeps_the_tile_on_screen() {
        let (left, top) = snap_to_grid(-300.0, -300.0, SCREEN, 40.0);
        assert_eq!((left, top), (6.0, 40.0));
        let (left, top) = snap_to_grid(5000.0, 5000.0, SCREEN, 40.0);
        assert!(left + TILE_DIP as f64 <= SCREEN.0 - 4.0);
        assert!(top + TILE_DIP as f64 <= SCREEN.1 - 64.0);
    }

    #[test]
    fn renames_on_conflicts() {
        let dir = std::env::temp_dir().join(format!("slu-folder-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.lnk"), "").unwrap();
        std::fs::write(dir.join("a (1).lnk"), "").unwrap();
        assert_eq!(unique_target(&dir, "b.lnk".as_ref()), dir.join("b.lnk"));
        assert_eq!(unique_target(&dir, "a.lnk".as_ref()), dir.join("a (2).lnk"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folder_name_drops_forbidden_characters() {
        assert_eq!(folder_name("Apps"), "Apps");
        assert_eq!(folder_name("  내 앱  "), "내 앱");
        assert_eq!(folder_name("a/b:c*?"), "abc");
        assert_eq!(folder_name("dots..."), "dots");
        assert_eq!(folder_name(""), "Apps");
        assert_eq!(folder_name("<>|"), "Apps");
    }

    fn sandbox(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("slu-vault-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Desktop")).unwrap();
        dir
    }

    #[test]
    fn first_run_moves_the_old_store_to_the_desktop() {
        let dir = sandbox("first");
        let (old, desktop) = (dir.join("store").join("default"), dir.join("Desktop"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("Vrew.lnk"), "").unwrap();
        assert_eq!(relocate(&old, &desktop, "Apps"), Some(desktop.join("Apps")));
        assert!(desktop.join("Apps").join("Vrew.lnk").exists());
        assert!(!old.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn never_takes_over_a_folder_of_the_user() {
        let dir = sandbox("taken");
        let desktop = dir.join("Desktop");
        std::fs::create_dir_all(desktop.join("program")).unwrap();
        std::fs::write(desktop.join("program").join("mine.txt"), "").unwrap();
        let vault = desktop.join("Apps");
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::write(vault.join("Vrew.lnk"), "").unwrap();
        // renaming to a taken name keeps the vault as it is
        assert_eq!(relocate(&vault, &desktop, "program"), None);
        assert!(vault.join("Vrew.lnk").exists());
        assert_eq!(
            std::fs::read_dir(desktop.join("program")).unwrap().count(),
            1
        );
        // coming from elsewhere, it takes a free name instead
        let old = dir.join("store");
        std::fs::create_dir_all(&old).unwrap();
        assert_eq!(
            relocate(&old, &desktop, "program"),
            Some(desktop.join("program (1)"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn renaming_keeps_the_apps() {
        let dir = sandbox("rename");
        let desktop = dir.join("Desktop");
        let vault = desktop.join("Apps");
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::write(vault.join("Vrew.lnk"), "").unwrap();
        assert_eq!(relocate(&vault, &desktop, "Apps"), None);
        assert_eq!(
            relocate(&vault, &desktop, "도구"),
            Some(desktop.join("도구"))
        );
        assert!(desktop.join("도구").join("Vrew.lnk").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
