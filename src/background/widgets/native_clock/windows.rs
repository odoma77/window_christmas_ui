//! Clock thread: owns the desktop window, the DispatcherQueue and the compositor visual tree.
//! The card is a desktop widget like the app folder tile: never activated, always at the bottom
//! of the z-order. Its content is drawn again every minute, on the minute.

use std::{
    sync::atomic::{AtomicIsize, Ordering},
    thread::JoinHandle,
};

use windows::{
    Devices::Geolocation::{GeolocationAccessStatus, Geolocator},
    Foundation::TimeSpan,
    UI::Composition::*,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Dwm::{
            DWMWA_USE_HOSTBACKDROPBRUSH, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
            DwmSetWindowAttribute,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            SystemInformation::GetLocalTime,
            SystemServices::MK_LBUTTON,
            WinRT::{
                Composition::ICompositorDesktopInterop, CreateDispatcherQueueController,
                DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
                RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
            },
        },
        UI::{
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
    core::{Interface, PCWSTR, w},
};
use windows_numerics::{Vector2, Vector3};

use super::{
    ClockConfig, Forecast, WeatherStatus, compute_config, date_text, save_position, time_text,
    weather, weekday_short,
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

const WM_CLOCK_REFRESH: u32 = WM_APP + 1;
const WM_CLOCK_QUIT: u32 = WM_APP + 2;
/// Fires on the next minute, then is armed again.
const MINUTE_TIMER: usize = 1;
/// Mouse travel (px) that turns a press into a drag.
const DRAG_THRESHOLD: f32 = 6.0;
/// How long a location fix may take, and how old a known one may be (100 ns ticks).
const LOCATION_TIMEOUT: i64 = 20 * 10_000_000;
const LOCATION_MAX_AGE: i64 = 30 * 60 * 10_000_000;

const CLASS: PCWSTR = w!("SeelenNativeClock");

static CLOCK_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn post_refresh() {
    let hwnd = CLOCK_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as _)),
                WM_CLOCK_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Where Windows says this PC is (latitude, longitude). Fails when location is off or denied
/// to desktop apps.
pub fn location() -> Result<(f64, f64)> {
    let access = Geolocator::RequestAccessAsync()?.join()?;
    if access != GeolocationAccessStatus::Allowed {
        return Err(format!("location access is {access:?}").into());
    }
    let locator = Geolocator::new()?;
    let position = locator
        .GetGeopositionAsyncWithAgeAndTimeout(
            TimeSpan {
                Duration: LOCATION_MAX_AGE,
            },
            TimeSpan {
                Duration: LOCATION_TIMEOUT,
            },
        )?
        .join()?;
    let point = position.Coordinate()?.Point()?.Position()?;
    Ok((point.Latitude, point.Longitude))
}

pub struct ClockThread {
    hwnd: isize,
    join: Option<JoinHandle<()>>,
}

impl ClockThread {
    pub fn spawn() -> Self {
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<isize>(1);
        let join = spawn_named_thread("Native Clock", move || {
            if let Err(err) = run(ready_tx) {
                log::error!("Native clock thread failed: {err:?}");
            }
            CLOCK_HWND.store(0, Ordering::Release);
        });
        let hwnd = ready_rx.recv().unwrap_or(0);
        Self {
            hwnd,
            join: Some(join),
        }
    }
}

impl Drop for ClockThread {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                PostMessageW(
                    Some(HWND(self.hwnd as _)),
                    WM_CLOCK_QUIT,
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
    let hwnd = match create_window() {
        Ok(hwnd) => hwnd,
        Err(err) => {
            let _ = ready.send(0);
            return Err(err);
        }
    };
    CLOCK_HWND.store(hwnd.0 as isize, Ordering::Release);
    let _ = ready.send(hwnd.0 as isize);

    let mut clock = Clock::new(hwnd)?;
    clock.refresh().log_error();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    arm_minute_timer(hwnd);
    log::info!("Native clock started");

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let ours = msg.hwnd == hwnd;
        let (x, y) = (
            (msg.lParam.0 & 0xFFFF) as i16 as f32,
            ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as f32,
        );
        match msg.message {
            WM_CLOCK_QUIT => break,
            WM_CLOCK_REFRESH => {
                let mut extra = MSG::default();
                while unsafe {
                    PeekMessageW(
                        &mut extra,
                        Some(hwnd),
                        WM_CLOCK_REFRESH,
                        WM_CLOCK_REFRESH,
                        PM_REMOVE,
                    )
                }
                .as_bool()
                {}
                clock.refresh().log_error();
            }
            WM_TIMER if ours && msg.wParam.0 == MINUTE_TIMER => {
                arm_minute_timer(hwnd);
                clock.draw().log_error();
            }
            WM_LBUTTONDOWN if ours => clock.on_press(x, y),
            WM_MOUSEMOVE if ours && msg.wParam.0 & MK_LBUTTON.0 as usize != 0 => {
                clock.on_drag(x, y).log_error()
            }
            WM_LBUTTONUP if ours => clock.on_release().log_error(),
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

    CLOCK_HWND.store(0, Ordering::Release);
    drop(clock);
    unsafe {
        let _ = KillTimer(Some(hwnd), MINUTE_TIMER);
        let _ = DestroyWindow(hwnd);
        RoUninitialize();
    }
    log::info!("Native clock stopped");
    Ok(())
}

fn create_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&class);

        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!("Seelen Clock"),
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

/// A desktop widget: never activated, always at the bottom under the app windows.
extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
            // the desktop grid moved (work area, monitor, scale) or the clock was set
            WM_SETTINGCHANGE if wparam.0 == SPI_SETWORKAREA.0 as usize => {
                let _ = PostMessageW(Some(hwnd), WM_CLOCK_REFRESH, WPARAM(0), LPARAM(0));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_TIMECHANGE => {
                let _ = PostMessageW(Some(hwnd), WM_CLOCK_REFRESH, WPARAM(0), LPARAM(0));
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// =============================================================================

struct Clock {
    hwnd: HWND,
    compositor: Compositor,
    _target: Desktop::DesktopWindowTarget,
    root: ContainerVisual,
    /// Where the time and the weather go, above the glass.
    content: Option<ContainerVisual>,
    clear: Option<ClearGlass>,
    icons: IconCache,
    config: Option<ClockConfig>,
    press: Option<Press>,
    dragging: bool,
}

#[derive(Debug, Clone, Copy)]
struct Press {
    x: f32,
    y: f32,
    /// Cursor (screen) and window origin when pressed.
    cursor: POINT,
    window: (i32, i32),
}

impl Clock {
    fn new(hwnd: HWND) -> Result<Self> {
        let compositor = Compositor::new()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let icons = IconCache::new(&compositor)?;
        Ok(Self {
            hwnd,
            compositor,
            _target: target,
            root,
            content: None,
            clear: None,
            icons,
            config: None,
            press: None,
            dragging: false,
        })
    }

    /// Reads the settings and the position again; rebuilds the glass when they changed.
    fn refresh(&mut self) -> Result<()> {
        let config = compute_config()?;
        if self.config != Some(config) {
            self.build_glass(&config)?;
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_BOTTOM),
                    config.x,
                    config.y,
                    config.width,
                    config.height,
                    SWP_NOACTIVATE,
                )?;
            }
            self.config = Some(config);
        }
        self.draw()
    }

    fn build_glass(&mut self, config: &ClockConfig) -> Result<()> {
        self.clear = None;
        let size = Vector2 {
            X: config.width as f32,
            Y: config.height as f32,
        };
        let children = self.root.Children()?;
        children.RemoveAll()?;
        self.root.SetSize(size)?;
        let panel = glass_panel(
            &self.compositor,
            self.hwnd,
            &GlassSpec {
                size,
                offset: Vector3::zero(),
                radius: config.radius,
                glass: config.glass,
                scale: config.scale,
                screen: (config.x as f32, config.y as f32),
                allow_capture: true,
            },
        )?;
        children.InsertAtTop(&panel.body)?;
        children.InsertAtTop(&panel.rim)?;
        self.content = Some(panel.content);
        self.clear = panel.clear;
        Ok(())
    }

    // ------------------------------ input ------------------------------

    fn on_press(&mut self, x: f32, y: f32) {
        let mut cursor = POINT::default();
        let mut rect = RECT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
            let _ = GetWindowRect(self.hwnd, &mut rect);
            SetCapture(self.hwnd);
        }
        self.dragging = false;
        self.press = Some(Press {
            x,
            y,
            cursor,
            window: (rect.left, rect.top),
        });
    }

    /// The card follows the mouse once it moved far enough.
    fn on_drag(&mut self, x: f32, y: f32) -> Result<()> {
        let Some(press) = self.press else {
            return Ok(());
        };
        if !self.dragging && (x - press.x).hypot(y - press.y) < DRAG_THRESHOLD {
            return Ok(());
        }
        self.dragging = true;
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
        Ok(())
    }

    /// A drop saves the place (snapped to the desktop grid); a click does nothing.
    fn on_release(&mut self) -> Result<()> {
        unsafe {
            let _ = ReleaseCapture();
        }
        if self.press.take().is_none() || !std::mem::take(&mut self.dragging) {
            return Ok(());
        }
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rect);
        }
        save_position(rect.left, rect.top)
    }

    // ------------------------------ drawing ------------------------------

    /// Time, date and weather, drawn from scratch (the texts of the last minute are dropped).
    fn draw(&mut self) -> Result<()> {
        let (Some(config), Some(content)) = (self.config, self.content.clone()) else {
            return Ok(());
        };
        content.Children()?.RemoveAll()?;
        self.icons.clear_texts();
        let mut page = Page {
            c: &self.compositor,
            icons: &mut self.icons,
            parent: &content,
            config,
        };

        let now = unsafe { GetLocalTime() };
        let hour = now.wHour as u8;
        page.text(
            &time_text(hour, now.wMinute as u8),
            (22.0, 12.0, 270.0, 62.0),
            48.0,
            Look::LIGHT_LEFT,
        )?;
        page.text(
            &date_text(now.wMonth as u8, now.wDay as u8, now.wDayOfWeek as u8),
            (25.0, 72.0, 270.0, 24.0),
            15.0,
            Look::LEFT.dim(0.8),
        )?;
        if !config.weather {
            return Ok(());
        }

        let today = format!("{:04}-{:02}-{:02}", now.wYear, now.wMonth, now.wDay);
        let (forecast, status) = weather::snapshot();
        let forecast = forecast.as_ref();
        let current = forecast.filter(|f| f.date == today);
        if forecast.is_some() && current.is_none() {
            // yesterday's forecast: the new day's is due now, not at the next half hour
            weather::wake();
        }

        page.divider(110.0)?;
        page.divider(210.0)?;
        match current {
            Some(f) => {
                page.current(f)?;
                page.hours(f, hour)?;
            }
            None => page.text(
                status_text(status, forecast.is_some()),
                (20.0, 118.0, 416.0, 84.0),
                15.0,
                Look::PLAIN.dim(0.8),
            )?,
        }
        let days: Vec<_> = forecast
            .map(|f| f.days.iter().filter(|d| d.date >= today).collect())
            .unwrap_or_default();
        if days.is_empty() {
            if current.is_some() {
                return Ok(());
            }
            return page.text(
                status_text(status, false),
                (20.0, 216.0, 416.0, 80.0),
                15.0,
                Look::PLAIN.dim(0.8),
            );
        }
        page.days(&days)
    }
}

/// Draws into the card's content in DIP; converts to physical px.
struct Page<'a> {
    c: &'a Compositor,
    icons: &'a mut IconCache,
    parent: &'a ContainerVisual,
    config: ClockConfig,
}

/// How a text is drawn.
#[derive(Debug, Clone, Copy)]
struct Look {
    light: bool,
    left: bool,
    emoji: bool,
    opacity: f32,
}

impl Look {
    const PLAIN: Self = Self {
        light: false,
        left: false,
        emoji: false,
        opacity: 1.0,
    };
    const LEFT: Self = Self {
        left: true,
        ..Self::PLAIN
    };
    const LIGHT_LEFT: Self = Self {
        light: true,
        ..Self::LEFT
    };
    const EMOJI: Self = Self {
        emoji: true,
        ..Self::PLAIN
    };

    fn dim(self, opacity: f32) -> Self {
        Self {
            opacity: self.opacity * opacity,
            ..self
        }
    }
}

impl Page<'_> {
    /// One line of text in the DIP rect (left, top, width, height), font `size` DIP.
    fn text(
        &mut self,
        text: &str,
        rect: (f32, f32, f32, f32),
        size: f32,
        look: Look,
    ) -> Result<()> {
        let k = self.config;
        let (width, height) = (k.px(rect.2), k.px(rect.3));
        let sprite = self.c.CreateSpriteVisual()?;
        sprite.SetSize(Vector2 {
            X: width,
            Y: height,
        })?;
        sprite.SetOffset(Vector3 {
            X: k.px(rect.0),
            Y: k.px(rect.1),
            Z: 0.0,
        })?;
        sprite.SetBrush(&self.icons.text(
            self.c,
            text,
            TextStyle {
                width: width as i32,
                height: height as i32,
                size: size * k.scale,
                scale: k.scale,
                light: look.light,
                align_left: look.left,
                color_font: look.emoji,
                ..Default::default()
            },
        )?)?;
        sprite.SetOpacity(look.opacity)?;
        self.parent.Children()?.InsertAtTop(&sprite)?;
        Ok(())
    }

    /// A faint full-width line at `top` DIP.
    fn divider(&mut self, top: f32) -> Result<()> {
        let k = self.config;
        let line = self.c.CreateSpriteVisual()?;
        line.SetSize(Vector2 {
            X: k.px(416.0),
            Y: k.scale.round().max(1.0),
        })?;
        line.SetOffset(Vector3 {
            X: k.px(20.0),
            Y: k.px(top),
            Z: 0.0,
        })?;
        line.SetBrush(&self.c.CreateColorBrushWithColor(rgba(255, 255, 255, 46))?)?;
        self.parent.Children()?.InsertAtTop(&line)?;
        Ok(())
    }

    /// The weather now, right of the time.
    fn current(&mut self, f: &Forecast) -> Result<()> {
        self.text(
            weather::emoji(f.current_code, f.is_day),
            (296.0, 16.0, 56.0, 56.0),
            36.0,
            Look::EMOJI,
        )?;
        self.text(
            &degrees(f.current_temp),
            (354.0, 16.0, 84.0, 56.0),
            32.0,
            Look::LIGHT_LEFT,
        )?;
        self.text(
            weather::description(f.current_code),
            (292.0, 72.0, 148.0, 24.0),
            14.0,
            Look::PLAIN.dim(0.8),
        )
    }

    /// Today in 3-hour slots: past slots dimmed, the current one highlighted.
    fn hours(&mut self, f: &Forecast, now_hour: u8) -> Result<()> {
        let cell = 416.0 / 8.0;
        for (i, h) in f.hours.iter().enumerate() {
            let x = 20.0 + i as f32 * cell;
            let is_now = h.hour <= now_hour && now_hour < h.hour + 3;
            let past = h.hour + 3 <= now_hour;
            if is_now {
                self.highlight((x + 2.0, 116.0, cell - 4.0, 88.0))?;
            }
            let dim = if past { 0.45 } else { 1.0 };
            let label = if is_now {
                "지금".to_owned()
            } else {
                format!("{}시", h.hour)
            };
            self.text(
                &label,
                (x, 122.0, cell, 18.0),
                12.0,
                Look::PLAIN.dim(dim * if is_now { 1.0 } else { 0.75 }),
            )?;
            let day = (6..18).contains(&h.hour);
            self.text(
                weather::emoji(h.code, day),
                (x, 142.0, cell, 34.0),
                22.0,
                Look::EMOJI.dim(dim),
            )?;
            self.text(
                &degrees(h.temp),
                (x, 178.0, cell, 20.0),
                14.0,
                Look::PLAIN.dim(dim),
            )?;
        }
        Ok(())
    }

    /// The week: today and the next days, highest / lowest temperature.
    fn days(&mut self, days: &[&weather::Day]) -> Result<()> {
        let cell = 416.0 / 7.0;
        for (i, d) in days.iter().take(7).enumerate() {
            let x = 20.0 + i as f32 * cell;
            let label = if i == 0 {
                "오늘"
            } else {
                weekday_short(d.weekday)
            };
            self.text(label, (x, 220.0, cell, 18.0), 12.0, Look::PLAIN.dim(0.75))?;
            self.text(
                weather::emoji(d.code, true),
                (x, 240.0, cell, 34.0),
                22.0,
                Look::EMOJI,
            )?;
            self.text(
                &format!("{}/{}", degrees(d.max), degrees(d.min)),
                (x, 276.0, cell, 20.0),
                13.0,
                Look::PLAIN,
            )?;
        }
        Ok(())
    }

    fn highlight(&mut self, rect: (f32, f32, f32, f32)) -> Result<()> {
        let k = self.config;
        let sprite = rounded_sprite(
            self.c,
            Vector2 {
                X: k.px(rect.2),
                Y: k.px(rect.3),
            },
            Vector3 {
                X: k.px(rect.0),
                Y: k.px(rect.1),
                Z: 0.0,
            },
            k.px(12.0),
            rgba(255, 255, 255, 34),
        )?;
        self.parent.Children()?.InsertAtTop(&sprite)?;
        Ok(())
    }
}

/// Arms the timer for just after the next minute starts.
fn arm_minute_timer(hwnd: HWND) {
    let now = unsafe { GetLocalTime() };
    let left_ms = (60 - now.wSecond.min(59) as u32) * 1000 - now.wMilliseconds as u32;
    unsafe {
        SetTimer(Some(hwnd), MINUTE_TIMER, left_ms + 30, None);
    }
}

/// "6°" (rounded, never "-0°").
fn degrees(temp: f32) -> String {
    let rounded = temp.round() as i32;
    format!("{rounded}°")
}

/// What to show where the forecast would be.
fn status_text(status: WeatherStatus, had_forecast: bool) -> &'static str {
    match status {
        WeatherStatus::LocationOff => "위치를 켜 주세요 · 설정 › 개인 정보 › 위치",
        WeatherStatus::Offline => "날씨를 가져올 수 없어요",
        WeatherStatus::Loading | WeatherStatus::Ready if had_forecast => "오늘 날씨를 받는 중…",
        WeatherStatus::Loading | WeatherStatus::Ready => "날씨를 받는 중…",
    }
}
