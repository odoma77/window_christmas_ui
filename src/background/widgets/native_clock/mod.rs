//! Native clock and weather widget: a glass card on the desktop, with the same glass as the dock
//! and the app folder and twice the app folder's height. The time and date are on top; below are
//! today's forecast in 3-hour steps and the week's forecast (Open-Meteo, for the Windows
//! location). Enabled with `clockWidget.enabled`; the position is kept in
//! `~/.desktop-box/clock.json` and snaps to the desktop icon grid like the app folder.

mod weather;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use self::windows as imp;

use std::sync::LazyLock;

use seelen_core::state::WegGlassMode;
use serde::{Deserialize, Serialize};

use crate::{
    error::Result,
    platform::monitor::Monitor,
    state::FULL_STATE,
    utils::lock_free::TracedMutex,
    widgets::native_folder::{self, store_dir},
};

pub use weather::{Forecast, WeatherStatus};

static CLOCK: LazyLock<TracedMutex<Option<imp::ClockThread>>> =
    LazyLock::new(|| TracedMutex::new(None));

/// Card size in DIP: twice the app folder tile's height; the width fits 8 forecast cells.
pub const WIDTH_DIP: f32 = 456.0;
pub const HEIGHT_DIP: f32 = 320.0;
/// Same corner as the app folder tile (160 DIP x 0.22).
const CORNER_DIP: f32 = 35.0;
/// Where a first-time card goes (DIP from the monitor's top-left), right of the app folder.
const DEFAULT_POSITION: (f64, f64) = (258.0, 40.0);
const POSITION_FILE: &str = "clock.json";
const WEEKDAYS_FROM_SUNDAY: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];

/// Geometry and material of the card, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockConfig {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub radius: f32,
    pub scale: f32,
    pub glass: WegGlassMode,
    pub weather: bool,
}

impl ClockConfig {
    /// DIP to physical px, rounded.
    pub fn px(&self, dip: f32) -> f32 {
        (dip * self.scale).round()
    }
}

/// Card position in DIP, saved apart from the settings (it changes on every drag).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct SavedPosition {
    left: f64,
    top: f64,
}

/// Starts or stops the widget (and the weather updates) to match the settings.
pub fn sync() {
    let mut clock = CLOCK.lock();
    let settings = FULL_STATE.load().settings.clock_widget.clone();
    if !settings.enabled {
        *clock = None;
        weather::stop();
        return;
    }
    if settings.weather {
        weather::start();
    } else {
        weather::stop();
    }
    match clock.as_ref() {
        Some(_) => request_refresh(),
        None => *clock = Some(imp::ClockThread::spawn()),
    }
}

/// Wakes the widget thread so it reads everything again. Non-blocking, safe from any thread.
pub fn request_refresh() {
    imp::post_refresh();
}

fn saved_position() -> SavedPosition {
    std::fs::read_to_string(store_dir().join(POSITION_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(SavedPosition {
            left: DEFAULT_POSITION.0,
            top: DEFAULT_POSITION.1,
        })
}

/// Reads the settings and the saved position. Called on the widget thread.
pub fn compute_config() -> Result<ClockConfig> {
    let settings = FULL_STATE.load().settings.clock_widget.clone();
    let monitor = Monitor::primary();
    let rect = monitor.rect()?;
    let scale = monitor.scale_factor()? as f32;
    let screen = (
        (rect.right - rect.left) as f64 / scale as f64,
        (rect.bottom - rect.top) as f64 / scale as f64,
    );
    let saved = saved_position();
    let (left, top) = native_folder::snap_rect_to_grid(
        saved.left,
        saved.top,
        (WIDTH_DIP as f64, HEIGHT_DIP as f64),
        screen,
        native_folder::grid_top(&monitor),
    );
    Ok(ClockConfig {
        x: rect.left + (left * scale as f64).round() as i32,
        y: rect.top + (top * scale as f64).round() as i32,
        width: (WIDTH_DIP * scale).round() as i32,
        height: (HEIGHT_DIP * scale).round() as i32,
        radius: CORNER_DIP * scale,
        scale,
        glass: settings.glass_mode,
        weather: settings.weather,
    })
}

/// Saves where the user dropped the card (physical px on the virtual desktop), snapped to the
/// desktop grid, and redraws there.
pub fn save_position(x: i32, y: i32) -> Result<()> {
    let monitor = Monitor::primary();
    let rect = monitor.rect()?;
    let scale = monitor.scale_factor()?;
    let screen = (
        (rect.right - rect.left) as f64 / scale,
        (rect.bottom - rect.top) as f64 / scale,
    );
    let (left, top) = native_folder::snap_rect_to_grid(
        (x - rect.left) as f64 / scale,
        (y - rect.top) as f64 / scale,
        (WIDTH_DIP as f64, HEIGHT_DIP as f64),
        screen,
        native_folder::grid_top(&monitor),
    );
    std::fs::create_dir_all(store_dir())?;
    std::fs::write(
        store_dir().join(POSITION_FILE),
        serde_json::to_string(&SavedPosition { left, top })?,
    )?;
    request_refresh();
    Ok(())
}

/// "오후 10:47" (12-hour clock, like the top bar).
pub fn time_text(hour: u8, minute: u8) -> String {
    let half = if hour < 12 { "오전" } else { "오후" };
    let hour12 = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{half} {hour12}:{minute:02}")
}

/// "11월 27일 목요일" (`weekday` from Sunday = 0).
pub fn date_text(month: u8, day: u8, weekday: u8) -> String {
    let name = WEEKDAYS_FROM_SUNDAY[weekday as usize % 7];
    format!("{month}월 {day}일 {name}요일")
}

/// Short weekday name ("목"), from Sunday = 0.
pub fn weekday_short(weekday: u8) -> &'static str {
    WEEKDAYS_FROM_SUNDAY[weekday as usize % 7]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twelve_hour_clock_in_korean() {
        assert_eq!(time_text(0, 5), "오전 12:05");
        assert_eq!(time_text(9, 30), "오전 9:30");
        assert_eq!(time_text(12, 0), "오후 12:00");
        assert_eq!(time_text(22, 47), "오후 10:47");
    }

    #[test]
    fn date_with_weekday() {
        assert_eq!(date_text(11, 27, 4), "11월 27일 목요일");
        assert_eq!(date_text(1, 1, 0), "1월 1일 일요일");
        assert_eq!(weekday_short(6), "토");
    }
}
