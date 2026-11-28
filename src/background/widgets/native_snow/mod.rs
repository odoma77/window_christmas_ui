//! Native snow: flakes fall over the primary screen and pile up on the top edge of app windows
//! and on the dock; when a window goes away its snow falls onto what is below. A tray icon
//! opens the menu (pause, amount, piles on windows, clear, quit). Enabled with `snow.enabled`;
//! see `NATIVE_SNOW_PLAN.md`.

pub mod flakes;
pub mod pile;
pub mod snowman;
pub mod texture;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use self::windows as imp;

use std::sync::{
    LazyLock,
    atomic::{AtomicI64, Ordering},
};

use seelen_core::state::{SnowAmount, SnowSettings};

use crate::{error::ResultLogExt, state::FULL_STATE, utils::lock_free::TracedMutex};

static SNOW: LazyLock<TracedMutex<Option<imp::SnowThread>>> =
    LazyLock::new(|| TracedMutex::new(None));

/// Highest snow on a window and on the dock, in DIP.
pub const WINDOW_PILE_DIP: f32 = 12.0;
pub const DOCK_PILE_DIP: f32 = 14.0;
/// Peak of one lump of fresh snow, in DIP.
pub const LUMP_DIP: f32 = 0.8;

/// Size (diameter, DIP) of one grain of snow for `u` in `[0, 1)`: mostly small, a few big.
/// Falling flakes, the grains a pile is made of and the powder a moving window sheds all use
/// it, so snow looks like the same stuff wherever it is.
pub fn grain_dip(u: f32) -> f32 {
    1.6 + 3.4 * u * u
}

/// How a snow amount looks: flakes on screen and how fast the piles grow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Snowfall {
    pub flakes: usize,
    /// Lumps per 100 px of surface per second.
    pub lumps_per_100: f32,
}

impl Snowfall {
    pub fn of(amount: SnowAmount) -> Self {
        match amount {
            SnowAmount::Light => Self {
                flakes: 90,
                lumps_per_100: 1.2,
            },
            SnowAmount::Normal => Self {
                flakes: 220,
                lumps_per_100: 3.0,
            },
            SnowAmount::Heavy => Self {
                flakes: 480,
                lumps_per_100: 7.0,
            },
        }
    }
}

/// Where the mouse can take hold of snow (thick snow, balls, snowmen), in screen px. Written by
/// the snow thread, read by the cursor poll.
static GRAB_ZONES: LazyLock<TracedMutex<Vec<seelen_core::Rect>>> =
    LazyLock::new(|| TracedMutex::new(Vec::new()));
/// Zone the cursor was last seen in (-1 = none).
static CURSOR_ZONE: AtomicI64 = AtomicI64::new(-1);

pub fn set_grab_zones(zones: Vec<seelen_core::Rect>) {
    *GRAB_ZONES.lock() = zones;
}

/// Called by the cursor poll (`platform/cursor`). Wakes the snow thread only when the cursor
/// enters or leaves a grab zone.
pub fn on_cursor_moved(pos: &seelen_core::Point) {
    let zone = GRAB_ZONES
        .lock()
        .iter()
        .position(|r| pos.x >= r.left && pos.x < r.right && pos.y >= r.top && pos.y < r.bottom)
        .map_or(-1, |i| i as i64);
    if CURSOR_ZONE.swap(zone, Ordering::AcqRel) != zone {
        imp::post_hover();
    }
}

/// Starts or stops the snow to match the settings.
pub fn sync() {
    let mut snow = SNOW.lock();
    if !FULL_STATE.load().settings.snow.enabled {
        *snow = None;
        return;
    }
    match snow.as_ref() {
        Some(_) => imp::post_refresh(),
        None => *snow = Some(imp::SnowThread::spawn()),
    }
}

/// Changes the snow settings and saves them, on a thread of its own: saving reconciles the
/// widgets, which calls [`sync`], which may stop (join) the snow thread.
pub fn update_settings(change: impl FnOnce(&mut SnowSettings) + Send + 'static) {
    std::thread::spawn(move || {
        let mut snow = FULL_STATE.load().settings.snow.clone();
        change(&mut snow);
        FULL_STATE.rcu(move |state| {
            let mut state = state.cloned();
            state.settings.snow = snow.clone();
            state
        });
        FULL_STATE.load().write_settings().log_error();
        crate::backups::application::on_settings_saved();
    });
}

/// A white six-armed snowflake with a soft dark outline, `size` x `size` px, as premultiplied
/// BGRA rows from the top (for the tray icon).
pub fn snowflake_pixels(size: usize) -> Vec<u8> {
    let c = (size as f32 - 1.0) / 2.0;
    let arm = size as f32 * 0.46;
    let width = (size as f32 / 16.0).max(1.0);
    let mut segments = Vec::new();
    for k in 0..6 {
        let angle = std::f32::consts::FRAC_PI_3 * k as f32 - std::f32::consts::FRAC_PI_2;
        let (dx, dy) = (angle.cos(), angle.sin());
        segments.push((c, c, c + dx * arm, c + dy * arm));
        // two small branches at 60 % of the arm
        let (bx, by) = (c + dx * arm * 0.6, c + dy * arm * 0.6);
        for side in [-1.0f32, 1.0] {
            let a = angle + side * std::f32::consts::FRAC_PI_4;
            segments.push((bx, by, bx + a.cos() * arm * 0.32, by + a.sin() * arm * 0.32));
        }
    }
    let mut pixels = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32, y as f32);
            let d = segments
                .iter()
                .map(|&(x0, y0, x1, y1)| segment_distance(px, py, x0, y0, x1, y1))
                .fold(f32::MAX, f32::min);
            let white = (width / 2.0 + 0.5 - d).clamp(0.0, 1.0);
            let outline = (width / 2.0 + 1.5 - d).clamp(0.0, 1.0) * 0.45;
            // white over the outline (premultiplied: color = alpha for white, 0 for black)
            let alpha = white + outline * (1.0 - white);
            let value = (white * 255.0).round() as u8;
            let i = (y * size + x) * 4;
            pixels[i..i + 4].copy_from_slice(&[value, value, value, (alpha * 255.0).round() as u8]);
        }
    }
    pixels
}

/// A red knitted mitten with a white cuff and a dark outline, `size` x `size` px, as
/// premultiplied BGRA rows from the top (the cursor over snow). Its hot spot is
/// [`mitten_hotspot`].
pub fn mitten_pixels(size: usize) -> Vec<u8> {
    let s = size as f32;
    // shapes in unit coordinates: palm, thumb (ellipses) and the cuff (rounded box)
    let inside = |x: f32, y: f32| -> Option<[f32; 3]> {
        let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32| {
            ((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2) <= 1.0
        };
        if (0.30..=0.80).contains(&x) && (0.76..=0.95).contains(&y) {
            return Some([0.97, 0.97, 0.97]);
        }
        if ellipse(0.56, 0.44, 0.25, 0.36) || ellipse(0.27, 0.50, 0.11, 0.17) {
            // a darker knit stripe across the palm
            let stripe = (0.58..=0.64).contains(&y);
            return Some(if stripe {
                [0.62, 0.08, 0.12]
            } else {
                [0.86, 0.16, 0.20]
            });
        }
        None
    };
    let mut pixels = vec![0u8; size * size * 4];
    for py in 0..size {
        for px in 0..size {
            let (x, y) = ((px as f32 + 0.5) / s, (py as f32 + 0.5) / s);
            let rgb = match inside(x, y) {
                Some(rgb) => Some(rgb),
                // one pixel of dark outline around the shapes
                None => {
                    let d = 1.0 / s;
                    let near = [(-d, 0.0), (d, 0.0), (0.0, -d), (0.0, d)]
                        .iter()
                        .any(|(dx, dy)| inside(x + dx, y + dy).is_some());
                    near.then_some([0.22, 0.05, 0.07])
                }
            };
            if let Some([r, g, b]) = rgb {
                let i = (py * size + px) * 4;
                pixels[i..i + 4].copy_from_slice(&[
                    (b * 255.0) as u8,
                    (g * 255.0) as u8,
                    (r * 255.0) as u8,
                    255,
                ]);
            }
        }
    }
    pixels
}

/// The point of the mitten that clicks: the top of the palm.
pub fn mitten_hotspot(size: usize) -> (u32, u32) {
    ((size as f32 * 0.56) as u32, (size as f32 * 0.10) as u32)
}

fn segment_distance(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let (vx, vy) = (x1 - x0, y1 - y0);
    let length = vx * vx + vy * vy;
    let t = if length > 0.0 {
        (((px - x0) * vx + (py - y0) * vy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - (x0 + t * vx)).hypot(py - (y0 + t * vy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_snow_means_more_flakes_and_faster_piles() {
        let [light, normal, heavy] =
            [SnowAmount::Light, SnowAmount::Normal, SnowAmount::Heavy].map(Snowfall::of);
        assert!(light.flakes < normal.flakes && normal.flakes < heavy.flakes);
        assert!(light.lumps_per_100 < normal.lumps_per_100);
        assert!(normal.lumps_per_100 < heavy.lumps_per_100);
    }

    #[test]
    fn mitten_is_opaque_in_the_middle_and_clear_in_the_corners() {
        let size = 32;
        let pixels = mitten_pixels(size);
        assert_eq!(pixels.len(), size * size * 4);
        let at = |x: usize, y: usize| pixels[(y * size + x) * 4..(y * size + x) * 4 + 4].to_vec();
        assert_eq!(at(0, 0), vec![0, 0, 0, 0]);
        assert_eq!(at(size - 1, 0), vec![0, 0, 0, 0]);
        let palm = at(18, 12);
        assert_eq!(palm[3], 255);
        assert!(palm[2] > 150 && palm[1] < 100, "red palm {palm:?}");
        let (hx, hy) = mitten_hotspot(size);
        assert!(hx < size as u32 && hy < size as u32);
    }

    #[test]
    fn grains_are_mostly_small() {
        assert_eq!(grain_dip(0.0), 1.6);
        assert!(grain_dip(0.999) < 5.0 + 1e-3);
        // half of all grains are under 2.5 DIP
        assert!(grain_dip(0.5) < 2.5);
    }

    #[test]
    fn snowflake_is_white_in_the_middle_and_clear_in_the_corners() {
        let size = 32;
        let pixels = snowflake_pixels(size);
        assert_eq!(pixels.len(), size * size * 4);
        let at = |x: usize, y: usize| &pixels[(y * size + x) * 4..(y * size + x) * 4 + 4];
        let middle = at(size / 2, size / 2);
        assert!(middle[3] > 200 && middle[0] > 200, "{middle:?}");
        assert_eq!(at(0, 0), &[0, 0, 0, 0]);
        // premultiplied: no channel above alpha
        for px in pixels.chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }
    }
}
