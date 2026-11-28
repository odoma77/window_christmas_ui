//! Weather of the Windows location, from Open-Meteo (free, no key), refreshed every 30 minutes on
//! a background thread. Only the location rounded to 2 decimals (about 1 km) is sent. The last
//! forecast is kept in `~/.desktop-box/weather.json` and shown while offline.

use std::{
    sync::LazyLock,
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crossbeam_channel::{RecvTimeoutError, Sender};
use serde::{Deserialize, Serialize};

use super::{imp, request_refresh};
use crate::{
    error::{Result, ResultLogExt},
    utils::{lock_free::TracedMutex, spawn_named_thread},
    widgets::native_folder::store_dir,
};

const REFRESH_EVERY: Duration = Duration::from_secs(30 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// An early update (the shown forecast is from another day) is not tried more often than this.
const WAKE_PAUSE: Duration = Duration::from_secs(5 * 60);
const CACHE_FILE: &str = "weather.json";

static STATE: LazyLock<TracedMutex<State>> = LazyLock::new(|| {
    TracedMutex::new(State {
        forecast: load_cache(),
        status: WeatherStatus::Loading,
        worker: None,
        last_try: None,
    })
});

struct State {
    forecast: Option<Forecast>,
    status: WeatherStatus,
    worker: Option<Worker>,
    last_try: Option<Instant>,
}

/// Why the forecast is (or is not) up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherStatus {
    Loading,
    Ready,
    /// Windows location is off or denied to desktop apps.
    LocationOff,
    /// The forecast could not be fetched (offline, service down).
    Offline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Forecast {
    /// The forecast's today, "YYYY-MM-DD" (local time of the location).
    pub date: String,
    pub current_temp: f32,
    pub current_code: u8,
    pub is_day: bool,
    /// Today's 3-hour slots: 0, 3, ..., 21 h.
    pub hours: Vec<Hour>,
    /// Today and the next six days.
    pub days: Vec<Day>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hour {
    pub hour: u8,
    pub temp: f32,
    pub code: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Day {
    /// "YYYY-MM-DD".
    pub date: String,
    /// From Sunday = 0.
    pub weekday: u8,
    pub max: f32,
    pub min: f32,
    pub code: u8,
}

/// The forecast to show and its status.
pub fn snapshot() -> (Option<Forecast>, WeatherStatus) {
    let state = STATE.lock();
    (state.forecast.clone(), state.status)
}

enum Signal {
    Stop,
    Update,
}

struct Worker {
    signal: Sender<Signal>,
    join: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.signal.send(Signal::Stop);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Starts the background updates (no-op when running).
pub fn start() {
    let mut state = STATE.lock();
    if state.worker.is_some() {
        return;
    }
    let (signal, signals) = crossbeam_channel::bounded(1);
    let join = spawn_named_thread("Clock Weather", move || {
        loop {
            STATE.lock().last_try = Some(Instant::now());
            let next = match update() {
                Ok(()) => REFRESH_EVERY,
                Err(err) => {
                    log::warn!("Clock widget: weather not updated: {err:?}");
                    RETRY_AFTER
                }
            };
            request_refresh();
            match signals.recv_timeout(next) {
                Ok(Signal::Update) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    state.worker = Some(Worker {
        signal,
        join: Some(join),
    });
}

/// Updates now instead of at the next half hour (e.g. a new day began), unless an update was
/// tried a moment ago.
pub fn wake() {
    let state = STATE.lock();
    let recent = state.last_try.is_some_and(|t| t.elapsed() < WAKE_PAUSE);
    if let (Some(worker), false) = (&state.worker, recent) {
        let _ = worker.signal.try_send(Signal::Update);
    }
}

/// Stops the background updates.
pub fn stop() {
    let worker = STATE.lock().worker.take();
    drop(worker); // joined outside the lock
}

fn set_status(status: WeatherStatus) {
    STATE.lock().status = status;
}

/// One update: location, then forecast.
fn update() -> Result<()> {
    let (lat, lon) = match imp::location() {
        Ok(position) => position,
        Err(err) => {
            set_status(WeatherStatus::LocationOff);
            return Err(err);
        }
    };
    let json = match fetch(lat, lon) {
        Ok(json) => json,
        Err(err) => {
            set_status(WeatherStatus::Offline);
            return Err(err);
        }
    };
    let forecast = parse(&json)?;
    if let Ok(text) = serde_json::to_string(&forecast) {
        std::fs::write(store_dir().join(CACHE_FILE), text).log_error();
    }
    let mut state = STATE.lock();
    state.forecast = Some(forecast);
    state.status = WeatherStatus::Ready;
    Ok(())
}

fn load_cache() -> Option<Forecast> {
    let text = std::fs::read_to_string(store_dir().join(CACHE_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn forecast_url(lat: f64, lon: f64) -> String {
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.2}&longitude={lon:.2}\
         &current=temperature_2m,weather_code,is_day\
         &hourly=temperature_2m,weather_code\
         &daily=weather_code,temperature_2m_max,temperature_2m_min\
         &timezone=auto&forecast_days=7"
    )
}

fn fetch(lat: f64, lon: f64) -> Result<String> {
    let url = forecast_url(lat, lon);
    tauri::async_runtime::block_on(async move {
        let response = reqwest::get(&url)
            .await
            .map_err(|e| format!("request failed: {e}"))?;
        let response = response
            .error_for_status()
            .map_err(|e| format!("bad answer: {e}"))?;
        response
            .text()
            .await
            .map_err(|e| format!("unreadable answer: {e}").into())
    })
}

#[derive(Deserialize)]
struct Response {
    current: Current,
    hourly: Hourly,
    daily: Daily,
}

#[derive(Deserialize)]
struct Current {
    temperature_2m: f32,
    weather_code: u8,
    is_day: u8,
}

#[derive(Deserialize)]
struct Hourly {
    time: Vec<String>,
    temperature_2m: Vec<f32>,
    weather_code: Vec<u8>,
}

#[derive(Deserialize)]
struct Daily {
    time: Vec<String>,
    weather_code: Vec<u8>,
    temperature_2m_max: Vec<f32>,
    temperature_2m_min: Vec<f32>,
}

/// Reads an Open-Meteo answer: today's 3-hour slots and the 7 days.
pub fn parse(json: &str) -> Result<Forecast> {
    let response: Response = serde_json::from_str(json)?;
    let today = response.daily.time.first().ok_or("no days")?.clone();
    let hours = response
        .hourly
        .time
        .iter()
        .enumerate()
        .filter_map(|(i, time)| {
            // "2026-11-27T15:00"
            let (date, clock) = time.split_once('T')?;
            let hour: u8 = clock.get(..2)?.parse().ok()?;
            if date != today || !hour.is_multiple_of(3) {
                return None;
            }
            Some(Hour {
                hour,
                temp: *response.hourly.temperature_2m.get(i)?,
                code: *response.hourly.weather_code.get(i)?,
            })
        })
        .collect();
    let days = response
        .daily
        .time
        .iter()
        .enumerate()
        .take(7)
        .filter_map(|(i, date)| {
            Some(Day {
                date: date.clone(),
                weekday: weekday_of(date)?,
                max: *response.daily.temperature_2m_max.get(i)?,
                min: *response.daily.temperature_2m_min.get(i)?,
                code: *response.daily.weather_code.get(i)?,
            })
        })
        .collect();
    Ok(Forecast {
        date: today,
        current_temp: response.current.temperature_2m,
        current_code: response.current.weather_code,
        is_day: response.current.is_day == 1,
        hours,
        days,
    })
}

/// Weekday of "YYYY-MM-DD", from Sunday = 0.
fn weekday_of(date: &str) -> Option<u8> {
    let mut parts = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    // days since 1970-01-01 (a Thursday), Howard Hinnant's days_from_civil
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days + 4).rem_euclid(7) as u8)
}

/// Emoji of a WMO weather code; clear skies get a moon at night.
pub fn emoji(code: u8, day: bool) -> &'static str {
    match code {
        0 if day => "☀️",
        0 => "🌙",
        1 | 2 if day => "⛅",
        1 | 2 => "☁️",
        3 => "☁️",
        45 | 48 => "🌫️",
        51..=57 | 80..=82 => "🌦️",
        61..=67 => "🌧️",
        71..=77 | 85 | 86 => "🌨️",
        95..=99 => "⛈️",
        _ => "🌡️",
    }
}

/// Short Korean description of a WMO weather code.
pub fn description(code: u8) -> &'static str {
    match code {
        0 => "맑음",
        1 => "대체로 맑음",
        2 => "구름 조금",
        3 => "흐림",
        45 | 48 => "안개",
        51..=57 => "이슬비",
        61..=67 => "비",
        71..=77 => "눈",
        80..=82 => "소나기",
        85 | 86 => "눈 소나기",
        95..=99 => "뇌우",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{
        "current": { "time": "2026-11-27T10:15", "temperature_2m": 6.4, "weather_code": 1, "is_day": 1 },
        "hourly": {
            "time": ["2026-11-27T00:00","2026-11-27T01:00","2026-11-27T02:00","2026-11-27T03:00",
                     "2026-11-27T21:00","2026-11-27T22:00","2026-11-28T00:00"],
            "temperature_2m": [2.0, 1.8, 1.5, 1.1, 4.2, 3.9, 3.0],
            "weather_code": [0, 0, 1, 3, 61, 61, 71]
        },
        "daily": {
            "time": ["2026-11-27","2026-11-28","2026-11-29"],
            "weather_code": [61, 71, 0],
            "temperature_2m_max": [8.1, 5.0, 9.3],
            "temperature_2m_min": [1.1, -2.5, 0.4]
        }
    }"#;

    #[test]
    fn reads_today_in_three_hour_steps_and_the_days() {
        let forecast = parse(ANSWER).unwrap();
        assert_eq!(forecast.date, "2026-11-27");
        assert_eq!(forecast.current_code, 1);
        assert!(forecast.is_day);
        let hours: Vec<u8> = forecast.hours.iter().map(|h| h.hour).collect();
        assert_eq!(hours, [0, 3, 21]); // tomorrow's 00:00 and the in-between hours are left out
        assert_eq!(forecast.hours[2].code, 61);
        assert_eq!(forecast.days.len(), 3);
        assert_eq!(forecast.days[0].weekday, 5); // 2026-11-27 is a Friday
        assert_eq!(forecast.days[1].min, -2.5);
    }

    #[test]
    fn weekdays_from_dates() {
        assert_eq!(weekday_of("1970-01-01"), Some(4)); // Thursday
        assert_eq!(weekday_of("2000-02-29"), Some(2)); // Tuesday
        assert_eq!(weekday_of("2026-11-29"), Some(0)); // Sunday
        assert_eq!(weekday_of("bad"), None);
    }

    #[test]
    fn location_is_sent_rounded() {
        let url = forecast_url(37.566_535, 126.977_969);
        assert!(url.contains("latitude=37.57&longitude=126.98"));
    }

    #[test]
    fn codes_to_icons_and_words() {
        assert_eq!(emoji(0, true), "☀️");
        assert_eq!(emoji(0, false), "🌙");
        assert_eq!(emoji(63, true), "🌧️");
        assert_eq!(description(95), "뇌우");
    }
}
