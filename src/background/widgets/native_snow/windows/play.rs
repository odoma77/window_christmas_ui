//! Playing with the snow: a mitten over thick snow scoops a ball, dragging it along snow rolls
//! it bigger, letting go throws it, two balls make a snowman. Snowmen can be picked up and
//! thrown too.
//!
//! The overlay never takes the mouse. A tiny "grab" window, nearly transparent but hit-testable,
//! is put exactly over the snow, ball or snowman under the cursor (the cursor poll tells us when
//! the cursor enters or leaves one of the published zones), so no other click is ever taken.
//! Flights are worked out at once and played on the compositor, like the falling snow.

use std::{
    sync::atomic::{AtomicIsize, Ordering},
    time::Instant,
};

use windows::{
    Foundation::Size,
    Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat},
    UI::Composition::*,
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::{
                    D2D_RECT_F, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
                    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
                },
                D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
                D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
                D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1Factory1, ID2D1PathGeometry1,
                ID2D1RenderTarget, ID2D1SolidColorBrush,
            },
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection,
                DIB_RGB_COLORS, DeleteObject,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW, WinRT::Composition::ICompositionDrawingSurfaceInterop,
        },
        UI::{
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, w},
};
use windows_numerics::{Vector2, Vector3};

use super::{
    super::{
        mitten_hotspot, mitten_pixels,
        pile::corner_drop,
        set_grab_zones,
        snowman::{
            self, BodyFlight, Bounds, Box2, Face, Hat, LOOKS, Rest, Throw, fly_body, grown,
            radius_for_area, stacked, throw_velocity, visible_part,
        },
    },
    Graphics, Screen, Snow, color, seconds,
};
use crate::error::{Result, ResultLogExt};

/// The mouse pressed, moved or let go over the grab window, or the capture was lost.
pub const WM_SNOW_HOVER: u32 = WM_APP + 6;
pub const WM_SNOW_RELEASE: u32 = WM_APP + 7;

/// Snow thinner than this (DIP) can't be scooped (and takes no clicks).
const THICK_DIP: f32 = 4.0;
/// A scoop: half its width and its depth, DIP.
const SCOOP_DIP: (f32, f32) = (7.0, 5.0);
/// Smallest and biggest ball, radius in DIP.
const BALL_DIP: (f32, f32) = (3.0, 40.0);
/// Snow a rolling ball picks up per px it rolls, as a depth under it (px per px).
const ROLL_DEPTH: f32 = 0.3;
/// Fastest throw, DIP/s.
const MAX_THROW_DIP: f32 = 4000.0;
/// How thrown bodies fly.
const BODY_GRAVITY_DIP: f32 = 2200.0;
const BODY_DRAG: f32 = 0.35;
const BODY_BOUNCE: f32 = 0.55;
/// A snowman from the menu: body radius (DIP) and head size relative to it.
const MENU_SNOWMAN_DIP: (f32, f32) = (16.0, 22.0);
const MENU_HEAD: (f32, f32) = (0.6, 0.72);
/// Decorations pop in one after another (s).
const DECOR_START_S: f32 = 0.25;
const DECOR_STEP_S: f32 = 0.45;

const GRAB_CLASS: windows::core::PCWSTR = w!("SeelenSnowGrab");

/// The mitten cursor, shared with the grab window's procedure.
static MITTEN: AtomicIsize = AtomicIsize::new(0);

/// Everything to do with balls and snowmen, owned by [`Snow`].
pub struct Play {
    grab: HWND,
    layer: ContainerVisual,
    bodies: Vec<Body>,
    next_id: u64,
    held: Option<Held>,
    mitten: Option<HCURSOR>,
}

impl Play {
    pub fn new(c: &Compositor, layer: ContainerVisual) -> Result<Self> {
        let grab = create_grab_window()?;
        let _ = c;
        Ok(Self {
            grab,
            layer,
            bodies: Vec::new(),
            next_id: 1,
            held: None,
            mitten: None,
        })
    }

    pub fn grab_hwnd(&self) -> HWND {
        self.grab
    }

    /// Whether a body is in the air (the frame timer has work).
    pub fn flying(&self) -> bool {
        self.bodies
            .iter()
            .any(|b| matches!(b.state, State::Flying { .. }))
    }
}

impl Drop for Play {
    fn drop(&mut self) {
        set_grab_zones(Vec::new());
        unsafe {
            let _ = DestroyWindow(self.grab);
            if let Some(mitten) = self.mitten.take() {
                let _ = DestroyCursor(mitten);
            }
        }
        MITTEN.store(0, Ordering::Release);
    }
}

/// A ball or a snowman. (`x`, `y`) is the center of its bottom ball, screen px.
struct Body {
    id: u64,
    kind: Kind,
    x: f32,
    y: f32,
    /// Radius of the bottom ball.
    r: f32,
    state: State,
    /// Placed at (`x`, `y`); everything else is drawn around it.
    root: ContainerVisual,
    /// The ball's own sprite (rolling turns it); `None` for snowmen.
    ball: Option<SpriteVisual>,
    /// Radius the ball sprite was drawn at.
    drawn_r: f32,
    spin: f32,
    /// The part not hidden by windows in front (screen px), `None` when all of it is; the
    /// root is clipped to it.
    part: Option<Box2>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Ball,
    Snowman { head: f32, look: usize },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Resting(Support),
    Held,
    Flying { ends: Instant, rest: Rest<Landing> },
}

/// What a resting body stands on.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Support {
    /// A pile: where along it, and how far above its top edge the body's center is.
    Pile {
        key: isize,
        along: f32,
        above: f32,
    },
    Floor,
}

/// What a flight ends on (besides the floor).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Landing {
    Pile(isize),
    Body(u64),
}

struct Held {
    id: u64,
    /// Cursor minus the body's center when picked up.
    grab: (f32, f32),
    /// (seconds since pick-up, x, y) of the cursor, for the throw.
    samples: Vec<(f32, f32, f32)>,
    since: Instant,
}

impl Body {
    /// Bounding box on screen (px): what the mouse can take.
    fn zone(&self) -> seelen_core::Rect {
        let (left, top, right, bottom) = match self.kind {
            Kind::Ball => (
                self.x - self.r,
                self.y - self.r,
                self.x + self.r,
                self.y + self.r,
            ),
            Kind::Snowman { head, .. } => {
                let feet = self.y + self.r;
                let height = snowman::snowman_height(self.r, head) + head * 0.9;
                (
                    self.x - self.r * 1.4,
                    feet - height,
                    self.x + self.r * 1.4,
                    feet,
                )
            }
        };
        seelen_core::Rect {
            left: left as i32,
            top: top as i32,
            right: right as i32,
            bottom: bottom as i32,
        }
    }

    fn place(&self, s: &Screen) -> Result<()> {
        self.root.SetOffset(Vector3 {
            X: self.x - s.rect.left as f32,
            Y: self.y - s.rect.top as f32,
            Z: 0.0,
        })?;
        Ok(())
    }

    fn bounds(&self) -> Box2 {
        let z = self.zone();
        [z.left as f32, z.top as f32, z.right as f32, z.bottom as f32]
    }

    /// The part the mouse can take: what windows in front leave of it.
    fn grab_zone(&self) -> Option<seelen_core::Rect> {
        self.part.map(|p| seelen_core::Rect {
            left: p[0] as i32,
            top: p[1] as i32,
            right: p[2] as i32,
            bottom: p[3] as i32,
        })
    }

    /// Shows only what `covers` (windows in front) leave visible; all of it without covers.
    fn clip_to(&mut self, c: &Compositor, covers: &[RECT]) -> Result<()> {
        let bounds = self.bounds();
        let boxes: Vec<Box2> = covers
            .iter()
            .map(|r| [r.left as f32, r.top as f32, r.right as f32, r.bottom as f32])
            .collect();
        let part = visible_part(bounds, &boxes);
        if part == self.part && self.part.is_some() {
            return Ok(());
        }
        self.part = part;
        self.root.SetIsVisible(part.is_some())?;
        let Some(p) = part else {
            return Ok(());
        };
        // cut only the sides a window in front cut; the others stay open so waving arms and
        // dancing are not clipped (the clip is in the root's space: origin at the center)
        const OPEN: f32 = 1.0e4;
        let edges = [
            if p[0] > bounds[0] { p[0] } else { p[0] - OPEN },
            if p[1] > bounds[1] { p[1] } else { p[1] - OPEN },
            if p[2] < bounds[2] { p[2] } else { p[2] + OPEN },
            if p[3] < bounds[3] { p[3] } else { p[3] + OPEN },
        ];
        let shape = c.CreateRectangleGeometry()?;
        shape.SetOffset(v(edges[0] - self.x, edges[1] - self.y))?;
        shape.SetSize(v(edges[2] - edges[0], edges[3] - edges[1]))?;
        self.root
            .SetClip(&c.CreateGeometricClipWithGeometry(&shape)?)?;
        Ok(())
    }

    /// No clip (held or in the air: in front of everything).
    fn unclip(&mut self, c: &Compositor) -> Result<()> {
        self.part = None;
        self.root.SetIsVisible(true)?;
        let shape = c.CreateRectangleGeometry()?;
        shape.SetOffset(v(-1.0e5, -1.0e5))?;
        shape.SetSize(v(2.0e5, 2.0e5))?;
        self.root
            .SetClip(&c.CreateGeometricClipWithGeometry(&shape)?)?;
        Ok(())
    }
}

impl Snow {
    // ------------------------------ zones and hover ------------------------------

    /// Publishes where the mouse can take hold of snow (see [`Self::zones`]).
    pub(super) fn publish_zones(&self) {
        set_grab_zones(self.zones());
    }

    /// Where the mouse can take hold of snow: resting balls and snowmen (topmost first), then
    /// stretches of thick snow not covered by a window.
    fn zones(&self) -> Vec<seelen_core::Rect> {
        let s = self.screen;
        let thick = s.px(THICK_DIP);
        let mut zones: Vec<seelen_core::Rect> = self
            .play
            .bodies
            .iter()
            .rev()
            .filter(|b| matches!(b.state, State::Resting(_)))
            .filter_map(Body::grab_zone)
            .collect();
        for view in self.piles.values().filter(|v| v.shown) {
            let step = view.pile.step();
            let heights = view.pile.heights();
            let mut i = 0;
            while i < heights.len() {
                if heights[i] < thick
                    || view.covered((view.left as f32 + (i as f32 + 0.5) * step) as i32)
                {
                    i += 1;
                    continue;
                }
                let start = i;
                let mut low = f32::MAX;
                while i < heights.len()
                    && heights[i] >= thick
                    && !view.covered((view.left as f32 + (i as f32 + 0.5) * step) as i32)
                {
                    low = low.min(heights[i]);
                    i += 1;
                }
                zones.push(seelen_core::Rect {
                    left: view.left + (start as f32 * step) as i32,
                    top: view.top - low as i32,
                    right: view.left + (i as f32 * step) as i32,
                    bottom: view.top + 1,
                });
            }
        }
        zones
    }

    /// The cursor entered or left a zone: puts the grab window over what is under it now.
    pub(super) fn on_hover(&mut self) {
        if self.play.held.is_some() {
            return;
        }
        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        // the whole zone, so the mitten stays while the cursor moves along the snow
        let zone = self.zones().into_iter().find(|r| {
            cursor.x >= r.left && cursor.x < r.right && cursor.y >= r.top && cursor.y < r.bottom
        });
        match zone {
            Some(zone) => self.show_grab(&zone),
            None => self.hide_grab(),
        }
    }

    fn show_grab(&mut self, zone: &seelen_core::Rect) {
        if self.play.mitten.is_none() {
            let size = (32.0 * self.screen.scale).round() as i32;
            self.play.mitten = match mitten_cursor(size) {
                Ok(mitten) => Some(mitten),
                Err(err) => {
                    log::error!("Native snow: no mitten cursor: {err:?}");
                    None
                }
            };
            if let Some(mitten) = self.play.mitten {
                MITTEN.store(mitten.0 as isize, Ordering::Release);
            }
        }
        unsafe {
            let _ = SetWindowPos(
                self.play.grab,
                Some(HWND_TOPMOST),
                zone.left,
                zone.top,
                (zone.right - zone.left).max(1),
                (zone.bottom - zone.top).max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn hide_grab(&self) {
        unsafe {
            let _ = ShowWindow(self.play.grab, SW_HIDE);
        }
    }

    // ------------------------------ hands ------------------------------

    /// Press on the grab window: picks up the body under the cursor, or scoops a ball out of
    /// the snow there.
    pub(super) fn on_press(&mut self) -> Result<()> {
        let cursor = cursor_pos();
        let s = self.screen;
        let picked = self
            .play
            .bodies
            .iter()
            .rev()
            .filter(|b| matches!(b.state, State::Resting(_)))
            .find(|b| {
                b.grab_zone().is_some_and(|z| {
                    cursor.0 as i32 >= z.left
                        && (cursor.0 as i32) < z.right
                        && cursor.1 as i32 >= z.top
                        && (cursor.1 as i32) < z.bottom
                })
            })
            .map(|b| (b.id, (cursor.0 - b.x, cursor.1 - b.y)));
        let (id, grab) = match picked {
            Some(found) => found,
            None => {
                let Some(r) = self.scoop_at(cursor) else {
                    return Ok(());
                };
                let id = self.add_ball(cursor.0, cursor.1, r)?;
                (id, (0.0, 0.0))
            }
        };
        if let Some(body) = self.play.bodies.iter_mut().find(|b| b.id == id) {
            body.state = State::Held;
            let _ = body.root.StopAnimation(&HSTRING::from("Offset"));
            body.place(&s)?;
            // held: in front of everything
            body.unclip(&self.compositor)?;
            // in front of the others while held
            self.play.layer.Children()?.Remove(&body.root)?;
            self.play.layer.Children()?.InsertAtTop(&body.root)?;
        }
        self.play.held = Some(Held {
            id,
            grab,
            samples: vec![(0.0, cursor.0, cursor.1)],
            since: Instant::now(),
        });
        unsafe {
            SetCapture(self.play.grab);
        }
        self.publish_zones();
        Ok(())
    }

    /// Takes a scoop of snow under `at`; returns the radius of the ball it makes.
    fn scoop_at(&mut self, at: (f32, f32)) -> Option<f32> {
        let s = self.screen;
        let (half, depth) = (s.px(SCOOP_DIP.0), s.px(SCOOP_DIP.1));
        let view = self.piles.values_mut().filter(|v| v.shown).find(|v| {
            let along = at.0 - v.left as f32;
            along >= 0.0
                && along < v.pile.width()
                && at.1 >= v.top as f32 - v.pile.height_at(along) - 2.0
                && at.1 <= v.top as f32 + 2.0
        })?;
        let taken = view.pile.scoop(at.0 - view.left as f32, half, depth);
        if taken < s.px(2.0).powi(2) {
            return None;
        }
        view.dirty = true;
        super::draw_pile(&self.graphics, &self.compositor, view, &s).log_error();
        Some(radius_for_area(taken).max(s.px(BALL_DIP.0)))
    }

    /// The mouse moved while holding: the body follows; a ball touching snow rolls and grows.
    pub(super) fn on_drag(&mut self) -> Result<()> {
        let Some(held) = self.play.held.as_mut() else {
            return Ok(());
        };
        let cursor = cursor_pos();
        let t = held.since.elapsed().as_secs_f32();
        held.samples.push((t, cursor.0, cursor.1));
        if held.samples.len() > 64 {
            held.samples.drain(..32);
        }
        let (id, grab) = (held.id, held.grab);
        let s = self.screen;
        let Some(index) = self.play.bodies.iter().position(|b| b.id == id) else {
            return Ok(());
        };
        let (old_x, kind) = (self.play.bodies[index].x, self.play.bodies[index].kind);
        let x = cursor.0 - grab.0;
        let mut y = cursor.1 - grab.1;
        let mut r = self.play.bodies[index].r;

        if kind == Kind::Ball {
            let dx = x - old_x;
            // rolling along snow: sits on it and picks it up
            if let Some(view) = self.piles.values_mut().filter(|v| v.shown).find(|v| {
                let along = x - v.left as f32;
                if along < 0.0 || along >= v.pile.width() || v.pile.height_at(along) < 1.0 {
                    return false;
                }
                let top = v.top as f32 + corner_drop(along, v.pile.width(), v.radius)
                    - v.pile.height_at(along);
                let bottom = y + r;
                bottom >= top - r * 0.25 && bottom <= top + r * 0.6
            }) {
                let along = x - view.left as f32;
                let taken = view.pile.scoop(along, r * 0.7, dx.abs() * ROLL_DEPTH);
                if taken > 0.0 {
                    r = grown(r, taken, s.px(BALL_DIP.1));
                    view.dirty = true;
                    super::draw_pile(&self.graphics, &self.compositor, view, &s).log_error();
                }
                let top = view.top as f32 + corner_drop(along, view.pile.width(), view.radius)
                    - view.pile.height_at(along);
                y = top - r * 0.85;
            }
            let body = &mut self.play.bodies[index];
            body.spin += dx / r.max(1.0);
            body.r = r;
            if (body.r - body.drawn_r).abs() >= 0.5 {
                redraw_ball(&self.graphics, &self.compositor, body)?;
            }
            if let Some(ball) = &body.ball {
                ball.SetRotationAngle(body.spin)?;
            }
        }
        let body = &mut self.play.bodies[index];
        body.x = x;
        body.y = y;
        body.place(&s)?;
        Ok(())
    }

    /// Let go: the body is thrown with the mouse's last speed (or just dropped).
    pub(super) fn on_release(&mut self) -> Result<()> {
        let Some(held) = self.play.held.take() else {
            return Ok(());
        };
        unsafe {
            let _ = ReleaseCapture();
        }
        let s = self.screen;
        let velocity = throw_velocity(&held.samples, s.px(MAX_THROW_DIP));
        self.launch(held.id, velocity)?;
        self.on_hover();
        Ok(())
    }

    // ------------------------------ flights ------------------------------

    /// Throws body `id` from where it is at `velocity` (px/s); the compositor plays the flight.
    pub(super) fn launch(&mut self, id: u64, velocity: (f32, f32)) -> Result<()> {
        let s = self.screen;
        let Some(index) = self.play.bodies.iter().position(|b| b.id == id) else {
            return Ok(());
        };
        let (start, r, kind) = {
            let b = &self.play.bodies[index];
            ((b.x, b.y), b.r, b.kind)
        };
        let throw = Throw {
            gravity: s.px(BODY_GRAVITY_DIP),
            drag: BODY_DRAG,
            bounce: BODY_BOUNCE,
        };
        let bounds = Bounds {
            left: s.rect.left as f32,
            top: s.rect.top as f32,
            right: s.rect.right as f32,
            floor: s.rect.bottom as f32,
        };
        let balls: Vec<(u64, f32, f32, f32)> = if kind == Kind::Ball {
            self.play
                .bodies
                .iter()
                .filter(|b| {
                    b.id != id && b.kind == Kind::Ball && matches!(b.state, State::Resting(_))
                })
                .map(|b| (b.id, b.x, b.y, b.r))
                .collect()
        } else {
            Vec::new()
        };
        let piles = &self.piles;
        let flight: BodyFlight<Landing> =
            fly_body(start, velocity, r, throw, bounds, |x, before, after| {
                for &(other, bx, by, br) in &balls {
                    let top = by - br * 0.6;
                    if (x - bx).abs() < br * 0.75 && before <= top && after >= top {
                        return Some((top, Landing::Body(other)));
                    }
                }
                piles.iter().filter(|(_, v)| v.shown).find_map(|(key, v)| {
                    let along = x - v.left as f32;
                    if along < 0.0 || along >= v.pile.width() || v.covered(x as i32) {
                        return None;
                    }
                    let ground = v.top as f32 + corner_drop(along, v.pile.width(), v.radius)
                        - v.pile.height_at(along) * 0.8;
                    (before <= ground && after >= ground).then_some((ground, Landing::Pile(*key)))
                })
            });

        let body = &mut self.play.bodies[index];
        let duration = flight.points.last().map_or(0.0, |p| p.0).max(1.0 / 60.0);
        let path = self.compositor.CreateVector3KeyFrameAnimation()?;
        for &(t, x, y) in &flight.points {
            path.InsertKeyFrameWithEasingFunction(
                t / duration,
                Vector3 {
                    X: x - s.rect.left as f32,
                    Y: y - s.rect.top as f32,
                    Z: 0.0,
                },
                &self.linear,
            )?;
        }
        path.SetDuration(seconds(duration))?;
        // in the air: in front of everything
        body.unclip(&self.compositor)?;
        body.root.StartAnimation(&HSTRING::from("Offset"), &path)?;
        if let Some(&(_, x, y)) = flight.points.last() {
            body.x = x;
            body.y = y;
        }
        body.state = State::Flying {
            ends: Instant::now() + std::time::Duration::from_secs_f32(duration),
            rest: flight.rest,
        };
        self.start_frames();
        Ok(())
    }

    /// Settles the bodies whose flight is over: they stand on what they hit; a ball on a ball
    /// makes a snowman.
    pub(super) fn land_bodies(&mut self) -> Result<()> {
        let now = Instant::now();
        let landed: Vec<(u64, Rest<Landing>)> = self
            .play
            .bodies
            .iter()
            .filter_map(|b| match b.state {
                State::Flying { ends, rest } if ends <= now => Some((b.id, rest)),
                _ => None,
            })
            .collect();
        if landed.is_empty() {
            return Ok(());
        }
        for (id, rest) in landed {
            match rest {
                Rest::On(Landing::Body(other)) => self.stack(id, other)?,
                Rest::On(Landing::Pile(key)) => {
                    let support = self.piles.get(&key).filter(|v| v.shown).map(|v| {
                        let b = self.play.bodies.iter().find(|b| b.id == id);
                        let (x, y) = b.map_or((0.0, 0.0), |b| (b.x, b.y));
                        Support::Pile {
                            key,
                            along: x - v.left as f32,
                            above: v.top as f32 - y,
                        }
                    });
                    match support {
                        Some(support) => self.rest(id, support),
                        // the window went away meanwhile: keep falling
                        None => self.launch(id, (0.0, 0.0))?,
                    }
                }
                Rest::Floor => self.rest(id, Support::Floor),
            }
        }
        self.publish_zones();
        Ok(())
    }

    fn rest(&mut self, id: u64, support: Support) {
        let s = self.screen;
        let covers = self.fronts_of(support);
        if let Some(body) = self.play.bodies.iter_mut().find(|b| b.id == id) {
            body.state = State::Resting(support);
            let _ = body.root.StopAnimation(&HSTRING::from("Offset"));
            body.place(&s).log_error();
            body.part = None;
            body.clip_to(&self.compositor, &covers).log_error();
        }
    }

    /// Windows in front of what a body stands on: they hide it.
    fn fronts_of(&self, support: Support) -> Vec<RECT> {
        match support {
            Support::Pile { key, .. } => self
                .piles
                .get(&key)
                .map(|v| v.fronts.clone())
                .unwrap_or_default(),
            Support::Floor => self.fronts.clone(),
        }
    }

    /// Ball `id` landed on ball `other`: both become one snowman standing where `other` was.
    fn stack(&mut self, id: u64, other: u64) -> Result<()> {
        let lower = self
            .play
            .bodies
            .iter()
            .find(|b| b.id == other && b.kind == Kind::Ball && matches!(b.state, State::Resting(_)))
            .map(|b| (b.x, b.y, b.r, b.state));
        let upper = self.play.bodies.iter().find(|b| b.id == id).map(|b| b.r);
        let (Some((x, y, lower_r, State::Resting(support))), Some(upper_r)) = (lower, upper) else {
            // the ball below is gone: fall on
            return self.launch(id, (0.0, 0.0));
        };
        let (body, head) = stacked(lower_r, upper_r);
        let feet = y + lower_r;
        self.remove_body(id)?;
        self.remove_body(other)?;
        let look = (self.rng.next_u64() % LOOKS as u64) as usize;
        let new_id = self.add_snowman(x, feet - body, body, head, look)?;
        let support = match support {
            Support::Pile { key, along, above } => Support::Pile {
                key,
                along,
                above: above - (lower_r - body),
            },
            Support::Floor => Support::Floor,
        };
        self.rest(new_id, support);
        Ok(())
    }

    /// Moves bodies with the windows they stand on and hides what windows in front cover; a
    /// body whose window went away falls.
    pub(super) fn follow_supports(&mut self) -> Result<()> {
        let s = self.screen;
        let mut falling = Vec::new();
        for body in &mut self.play.bodies {
            let State::Resting(support) = body.state else {
                continue;
            };
            let Support::Pile { key, along, above } = support else {
                body.clip_to(&self.compositor, &self.fronts)?;
                continue;
            };
            match self.piles.get(&key) {
                Some(view) if along >= 0.0 && along < view.pile.width() => {
                    let (x, y) = (view.left as f32 + along, view.top as f32 - above);
                    if (x, y) != (body.x, body.y) {
                        body.x = x;
                        body.y = y;
                        body.place(&s)?;
                    }
                    if view.shown {
                        body.clip_to(&self.compositor, &view.fronts)?;
                    } else {
                        // its window is on another desktop, or the dock slid away
                        body.part = None;
                        body.root.SetIsVisible(false)?;
                    }
                }
                _ => falling.push(body.id),
            }
        }
        for id in falling {
            if let Some(body) = self.play.bodies.iter().find(|b| b.id == id) {
                body.root.SetIsVisible(true)?;
            }
            self.launch(id, (0.0, 0.0))?;
        }
        Ok(())
    }

    // ------------------------------ menu ------------------------------

    /// A ready snowman dropped from the top of the screen somewhere.
    pub(super) fn drop_snowman(&mut self) -> Result<()> {
        let s = self.screen;
        let body = s.px(self.rng.range(MENU_SNOWMAN_DIP.0, MENU_SNOWMAN_DIP.1));
        let head = body * self.rng.range(MENU_HEAD.0, MENU_HEAD.1);
        let margin = body * 2.0;
        let x = self
            .rng
            .range(s.rect.left as f32 + margin, s.rect.right as f32 - margin);
        let y = s.rect.top as f32 + body;
        let look = (self.rng.next_u64() % LOOKS as u64) as usize;
        let id = self.add_snowman(x, y, body, head, look)?;
        let push = s.px(self.rng.range(-150.0, 150.0));
        self.launch(id, (push, 0.0))
    }

    /// The plow blade, at screen x `blade`, knocks the bodies standing on the dock in its way
    /// off with `push` (px/s).
    pub(super) fn knock_off_dock(&mut self, blade: f32, push: (f32, f32)) -> Result<()> {
        let hit: Vec<u64> = self
            .play
            .bodies
            .iter()
            .filter(|b| {
                matches!(b.state, State::Resting(Support::Pile { key, .. }) if key == super::DOCK_KEY)
                    && b.x - b.r * 0.8 <= blade
            })
            .map(|b| b.id)
            .collect();
        for id in hit {
            self.launch(id, push)?;
        }
        Ok(())
    }

    /// Clears every ball and snowman.
    pub(super) fn clear_bodies(&mut self) -> Result<()> {
        if self.play.held.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.play.bodies.clear();
        self.play.layer.Children()?.RemoveAll()?;
        self.hide_grab();
        self.publish_zones();
        Ok(())
    }

    // ------------------------------ bodies ------------------------------

    fn next_id(&mut self) -> u64 {
        self.play.next_id += 1;
        self.play.next_id
    }

    fn add_ball(&mut self, x: f32, y: f32, r: f32) -> Result<u64> {
        let id = self.next_id();
        let root = self.compositor.CreateContainerVisual()?;
        let ball = self.compositor.CreateSpriteVisual()?;
        root.Children()?.InsertAtTop(&ball)?;
        self.play.layer.Children()?.InsertAtTop(&root)?;
        let mut body = Body {
            id,
            kind: Kind::Ball,
            x,
            y,
            r,
            state: State::Held,
            root,
            ball: Some(ball),
            drawn_r: 0.0,
            spin: 0.0,
            part: None,
        };
        redraw_ball(&self.graphics, &self.compositor, &mut body)?;
        body.place(&self.screen)?;
        self.play.bodies.push(body);
        Ok(id)
    }

    fn add_snowman(&mut self, x: f32, y: f32, body_r: f32, head: f32, look: usize) -> Result<u64> {
        let id = self.next_id();
        let root = self.compositor.CreateContainerVisual()?;
        let wave_delay = self.rng.range(0.0, 6.0);
        let dance_delay = self.rng.range(0.0, 9.0);
        build_snowman(
            &self.graphics,
            &self.compositor,
            &root,
            body_r,
            head,
            look,
            (wave_delay, dance_delay),
        )?;
        self.play.layer.Children()?.InsertAtTop(&root)?;
        let body = Body {
            id,
            kind: Kind::Snowman { head, look },
            x,
            y,
            r: body_r,
            state: State::Held,
            root,
            ball: None,
            drawn_r: body_r,
            spin: 0.0,
            part: None,
        };
        body.place(&self.screen)?;
        self.play.bodies.push(body);
        Ok(id)
    }

    fn remove_body(&mut self, id: u64) -> Result<()> {
        if let Some(index) = self.play.bodies.iter().position(|b| b.id == id) {
            let body = self.play.bodies.remove(index);
            self.play.layer.Children()?.Remove(&body.root)?;
        }
        Ok(())
    }
}

// =============================================================================
// windows

fn create_grab_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(grab_proc),
            hInstance: instance.into(),
            lpszClassName: GRAB_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            GRAB_CLASS,
            w!("Seelen Snow Grab"),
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
        // alpha 1 of 255: shows nothing, but unlike 0 it still takes the mouse
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?;
        Ok(hwnd)
    }
}

extern "system" fn grab_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const MA_NOACTIVATE: isize = 3;
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
            WM_SETCURSOR => {
                let mitten = MITTEN.load(Ordering::Acquire);
                if mitten != 0 {
                    SetCursor(Some(HCURSOR(mitten as _)));
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CAPTURECHANGED => {
                // lost the mouse (another window took it): let go of what we hold
                super::post(WM_SNOW_RELEASE);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn cursor_pos() -> (f32, f32) {
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    (cursor.x as f32, cursor.y as f32)
}

fn mitten_cursor(size: i32) -> Result<HCURSOR> {
    let pixels = mitten_pixels(size as usize);
    let (hx, hy) = mitten_hotspot(size as usize);
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color_bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        if bits.is_null() {
            let _ = DeleteObject(color_bitmap.into());
            return Err("no cursor bitmap".into());
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
        let mask = CreateBitmap(size, size, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: false.into(),
            xHotspot: hx,
            yHotspot: hy,
            hbmMask: mask,
            hbmColor: color_bitmap,
        });
        let _ = DeleteObject(color_bitmap.into());
        let _ = DeleteObject(mask.into());
        Ok(HCURSOR(icon?.0))
    }
}

// =============================================================================
// drawing

/// Draws into a new surface of `size` px; `draw` gets the device context and the origin of the
/// drawing area inside the surface's atlas.
pub(super) fn paint(
    graphics: &Graphics,
    c: &Compositor,
    size: (f32, f32),
    draw: impl FnOnce(&ID2D1DeviceContext, Vector2) -> Result<()>,
) -> Result<CompositionSurfaceBrush> {
    let surface = graphics.device.CreateDrawingSurface(
        Size {
            Width: size.0.ceil().max(1.0),
            Height: size.1.ceil().max(1.0),
        },
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        DirectXAlphaMode::Premultiplied,
    )?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
    let mut offset = POINT::default();
    unsafe {
        let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
        dc.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
        let result = draw(
            &dc,
            Vector2 {
                X: offset.x as f32,
                Y: offset.y as f32,
            },
        );
        interop.EndDraw()?;
        result?;
    }
    Ok(c.CreateSurfaceBrushWithSurface(&surface)?)
}

pub(super) fn brush(
    dc: &ID2D1DeviceContext,
    rgb: [f32; 3],
    a: f32,
) -> Result<ID2D1SolidColorBrush> {
    Ok(unsafe { dc.CreateSolidColorBrush(&color(rgb[0], rgb[1], rgb[2], a), None)? })
}

pub(super) fn ellipse(x: f32, y: f32, rx: f32, ry: f32) -> D2D1_ELLIPSE {
    D2D1_ELLIPSE {
        point: Vector2 { X: x, Y: y },
        radiusX: rx,
        radiusY: ry,
    }
}

pub(super) fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// A closed shape through `points`; `curves` holds (control, end) quadratic segments after it.
pub(super) fn shape(
    factory: &ID2D1Factory1,
    start: Vector2,
    segments: &[Segment],
    closed: bool,
) -> Result<ID2D1PathGeometry1> {
    unsafe {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        sink.BeginFigure(
            start,
            if closed {
                D2D1_FIGURE_BEGIN_FILLED
            } else {
                D2D1_FIGURE_BEGIN_HOLLOW
            },
        );
        for segment in segments {
            match *segment {
                Segment::Line(to) => sink.AddLine(to),
                Segment::Curve(control, to) => {
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: control,
                        point2: to,
                    })
                }
            }
        }
        sink.EndFigure(if closed {
            D2D1_FIGURE_END_CLOSED
        } else {
            D2D1_FIGURE_END_OPEN
        });
        sink.Close()?;
        Ok(path)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Segment {
    Line(Vector2),
    Curve(Vector2, Vector2),
}

/// A snowball lit from the top left, with a faint edge so it shows on white windows.
fn draw_ball(dc: &ID2D1DeviceContext, center: Vector2, r: f32) -> Result<()> {
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        let stops = rt.CreateGradientStopCollection(
            &[
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: color(1.0, 1.0, 1.0, 1.0),
                },
                D2D1_GRADIENT_STOP {
                    position: 0.65,
                    color: color(0.96, 0.97, 0.99, 1.0),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: color(0.84, 0.89, 0.96, 1.0),
                },
            ],
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        let fill = rt.CreateRadialGradientBrush(
            &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center,
                gradientOriginOffset: v(-r * 0.35, -r * 0.4),
                radiusX: r,
                radiusY: r,
            },
            None,
            &stops,
        )?;
        dc.FillEllipse(&ellipse(center.X, center.Y, r, r), &fill);
        // a few grains so it reads as snow (and shows when it rolls)
        let speck = brush(dc, [0.70, 0.78, 0.90], 0.35)?;
        for k in 0..((r / 3.0) as usize).clamp(3, 14) {
            let a = k as f32 * 2.39996;
            let d = r * (0.25 + 0.6 * ((k * 37 % 11) as f32 / 11.0));
            let g = (r * 0.06).clamp(0.6, 2.0);
            dc.FillEllipse(
                &ellipse(center.X + a.cos() * d, center.Y + a.sin() * d, g, g),
                &speck,
            );
        }
        let edge = brush(dc, [0.62, 0.70, 0.82], 0.45)?;
        dc.DrawEllipse(
            &ellipse(center.X, center.Y, r - 0.5, r - 0.5),
            &edge,
            (r * 0.04).clamp(0.8, 1.5),
            None,
        );
    }
    Ok(())
}

/// Draws the ball's sprite again at its current radius.
fn redraw_ball(graphics: &Graphics, c: &Compositor, body: &mut Body) -> Result<()> {
    let Some(sprite) = body.ball.clone() else {
        return Ok(());
    };
    let r = body.r;
    let side = (r * 2.0 + 2.0).ceil();
    let brush = paint(graphics, c, (side, side), |dc, o| {
        draw_ball(dc, v(o.X + side / 2.0, o.Y + side / 2.0), r)
    })?;
    sprite.SetBrush(&brush)?;
    sprite.SetSize(v(side, side))?;
    sprite.SetOffset(Vector3 {
        X: -side / 2.0,
        Y: -side / 2.0,
        Z: 0.0,
    })?;
    sprite.SetCenterPoint(Vector3 {
        X: side / 2.0,
        Y: side / 2.0,
        Z: 0.0,
    })?;
    body.drawn_r = r;
    Ok(())
}

/// A sprite of `size` with `brush` whose top-left is at `at` (relative to the body's center).
fn sprite(
    c: &Compositor,
    brush: &CompositionSurfaceBrush,
    size: (f32, f32),
    at: (f32, f32),
) -> Result<SpriteVisual> {
    let sprite = c.CreateSpriteVisual()?;
    sprite.SetBrush(brush)?;
    sprite.SetSize(v(size.0.ceil(), size.1.ceil()))?;
    sprite.SetOffset(Vector3 {
        X: at.0,
        Y: at.1,
        Z: 0.0,
    })?;
    Ok(sprite)
}

/// Builds a snowman under `root` (which sits at the center of its body ball): body, head,
/// then arms, face, nose, hat and scarf popping in one by one; then it breathes, waves and
/// now and then dances, all on the compositor.
fn build_snowman(
    graphics: &Graphics,
    c: &Compositor,
    root: &ContainerVisual,
    r: f32,
    h: f32,
    look_index: usize,
    delays: (f32, f32),
) -> Result<()> {
    let look = snowman::look(look_index);
    let factory = &graphics.factory;
    let figure = c.CreateContainerVisual()?;
    figure.SetCenterPoint(Vector3 {
        X: 0.0,
        Y: r,
        Z: 0.0,
    })?;
    root.Children()?.InsertAtTop(&figure)?;
    let head_y = -(r + 0.7 * h);
    let add = |sprite: &SpriteVisual| -> Result<()> {
        figure.Children()?.InsertAtTop(sprite)?;
        Ok(())
    };

    // arms behind the body
    let (arm_w, arm_h) = (r * 1.15, r * 0.75);
    let stick = [0.40, 0.26, 0.16];
    let arm = |mirror: bool| -> Result<CompositionSurfaceBrush> {
        paint(graphics, c, (arm_w, arm_h), |dc, o| unsafe {
            let x = |px: f32| if mirror { o.X + arm_w - px } else { o.X + px };
            let width = (r * 0.07).max(1.3);
            let wood = brush(dc, stick, 1.0)?;
            let (sx, sy) = (2.0, arm_h - 2.0);
            let (ex, ey) = (arm_w - 2.0, 3.0);
            dc.DrawLine(v(x(sx), o.Y + sy), v(x(ex), o.Y + ey), &wood, width, None);
            let (mx, my) = (sx + (ex - sx) * 0.62, sy + (ey - sy) * 0.62);
            dc.DrawLine(
                v(x(mx), o.Y + my),
                v(x(mx + arm_w * 0.12), o.Y + my - arm_h * 0.35),
                &wood,
                width * 0.75,
                None,
            );
            dc.DrawLine(
                v(x(ex - arm_w * 0.08), o.Y + ey + arm_h * 0.06),
                v(x(ex + 0.0), o.Y + ey + arm_h * 0.2),
                &wood,
                width * 0.6,
                None,
            );
            Ok(())
        })
    };
    let shoulder = (r * 0.72, -r * 0.2);
    let right_arm = sprite(
        c,
        &arm(false)?,
        (arm_w, arm_h),
        (shoulder.0 - 2.0, shoulder.1 - (arm_h - 2.0)),
    )?;
    right_arm.SetCenterPoint(Vector3 {
        X: 2.0,
        Y: arm_h - 2.0,
        Z: 0.0,
    })?;
    let left_arm = sprite(
        c,
        &arm(true)?,
        (arm_w, arm_h),
        (-shoulder.0 - arm_w + 2.0, shoulder.1 - (arm_h - 2.0)),
    )?;
    left_arm.SetCenterPoint(Vector3 {
        X: arm_w - 2.0,
        Y: arm_h - 2.0,
        Z: 0.0,
    })?;
    add(&left_arm)?;
    add(&right_arm)?;

    // body and head
    let ball_brush = |radius: f32| {
        let side = (radius * 2.0 + 2.0).ceil();
        paint(graphics, c, (side, side), |dc, o| {
            draw_ball(dc, v(o.X + side / 2.0, o.Y + side / 2.0), radius)
        })
        .map(|b| (b, side))
    };
    let (body_brush, side) = ball_brush(r)?;
    add(&sprite(
        c,
        &body_brush,
        (side, side),
        (-side / 2.0, -side / 2.0),
    )?)?;
    let (head_brush, side) = ball_brush(h)?;
    add(&sprite(
        c,
        &head_brush,
        (side, side),
        (-side / 2.0, head_y - side / 2.0),
    )?)?;

    // face: eyes and mouth
    let coal = [0.12, 0.12, 0.14];
    let face_side = h * 2.0;
    let face = paint(graphics, c, (face_side, face_side), |dc, o| unsafe {
        let (cx, cy) = (o.X + h, o.Y + h);
        let black = brush(dc, coal, 1.0)?;
        let eye_y = cy - 0.2 * h;
        for side in [-1.0f32, 1.0] {
            let ex = cx + side * 0.33 * h;
            if look.face == Face::Happy {
                let arc = shape(
                    factory,
                    v(ex - 0.13 * h, eye_y + 0.03 * h),
                    &[Segment::Curve(
                        v(ex, eye_y - 0.15 * h),
                        v(ex + 0.13 * h, eye_y + 0.03 * h),
                    )],
                    false,
                )?;
                dc.DrawGeometry(&arc, &black, (0.07 * h).max(1.0), None);
            } else {
                let size = if look.face == Face::Surprised {
                    0.12
                } else {
                    0.1
                } * h;
                dc.FillEllipse(&ellipse(ex, eye_y, size, size), &black);
            }
        }
        let mouth_y = cy + 0.3 * h;
        match look.face {
            Face::Surprised => {
                dc.DrawEllipse(
                    &ellipse(cx, mouth_y + 0.08 * h, 0.09 * h, 0.1 * h),
                    &black,
                    (0.05 * h).max(1.0),
                    None,
                );
            }
            Face::Content => {
                let arc = shape(
                    factory,
                    v(cx - 0.22 * h, mouth_y),
                    &[Segment::Curve(
                        v(cx, mouth_y + 0.2 * h),
                        v(cx + 0.22 * h, mouth_y),
                    )],
                    false,
                )?;
                dc.DrawGeometry(&arc, &black, (0.06 * h).max(1.0), None);
            }
            Face::Smile | Face::Grin | Face::Happy => {
                let (count, spread, bend) = if look.face == Face::Grin {
                    (7, 0.12, 0.16)
                } else {
                    (5, 0.13, 0.1)
                };
                let half = (count / 2) as f32;
                for k in 0..count {
                    let i = k as f32 - half;
                    let y = mouth_y + bend * h * (1.0 - (i / half).powi(2));
                    dc.FillEllipse(&ellipse(cx + i * spread * h, y, 0.05 * h, 0.05 * h), &black);
                }
            }
        }
        Ok(())
    })?;
    let face = sprite(c, &face, (face_side, face_side), (-h, head_y - h))?;
    face.SetCenterPoint(Vector3 { X: h, Y: h, Z: 0.0 })?;
    add(&face)?;

    // carrot nose
    let (nose_w, nose_h) = (0.7 * h, 0.4 * h);
    let nose = paint(graphics, c, (nose_w, nose_h), |dc, o| unsafe {
        let carrot = shape(
            factory,
            v(o.X + 1.0, o.Y + nose_h * 0.2),
            &[
                Segment::Line(v(o.X + nose_w - 1.0, o.Y + nose_h * 0.62)),
                Segment::Line(v(o.X + 1.0, o.Y + nose_h * 0.8)),
            ],
            true,
        )?;
        dc.FillGeometry(&carrot, &brush(dc, [0.96, 0.52, 0.13], 1.0)?, None);
        let line = brush(dc, [0.78, 0.36, 0.08], 0.8)?;
        for k in 1..3 {
            let x = o.X + nose_w * 0.22 * k as f32;
            dc.DrawLine(
                v(x, o.Y + nose_h * 0.3),
                v(x, o.Y + nose_h * 0.65),
                &line,
                0.8,
                None,
            );
        }
        Ok(())
    })?;
    let nose = sprite(c, &nose, (nose_w, nose_h), (-0.05 * h, head_y - 0.05 * h))?;
    nose.SetCenterPoint(Vector3 {
        X: 0.0,
        Y: nose_h / 2.0,
        Z: 0.0,
    })?;
    add(&nose)?;

    // scarf at the neck
    let mut extras = Vec::new();
    if let Some(rgb) = look.scarf {
        let (scarf_w, scarf_h) = (2.2 * h, 1.3 * h);
        let scarf = paint(graphics, c, (scarf_w, scarf_h), |dc, o| unsafe {
            let wool = brush(dc, rgb, 1.0)?;
            let band = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: o.X + 0.15 * h,
                    top: o.Y + 0.1 * h,
                    right: o.X + scarf_w - 0.15 * h,
                    bottom: o.Y + 0.45 * h,
                },
                radiusX: 0.15 * h,
                radiusY: 0.15 * h,
            };
            dc.FillRoundedRectangle(&band, &wool);
            let tail = D2D_RECT_F {
                left: o.X + scarf_w * 0.62,
                top: o.Y + 0.3 * h,
                right: o.X + scarf_w * 0.62 + 0.32 * h,
                bottom: o.Y + scarf_h - 1.0,
            };
            dc.FillRectangle(&tail, &wool);
            if look.striped {
                let white = brush(dc, [0.97, 0.97, 0.97], 1.0)?;
                let mut x = o.X + 0.4 * h;
                while x < o.X + scarf_w - 0.3 * h {
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: x,
                            top: o.Y + 0.1 * h,
                            right: x + 0.12 * h,
                            bottom: o.Y + 0.45 * h,
                        },
                        &white,
                    );
                    x += 0.3 * h;
                }
                let mut y = o.Y + 0.6 * h;
                while y < o.Y + scarf_h - 0.2 * h {
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: tail.left,
                            top: y,
                            right: tail.right,
                            bottom: y + 0.1 * h,
                        },
                        &white,
                    );
                    y += 0.25 * h;
                }
            }
            Ok(())
        })?;
        let scarf = sprite(
            c,
            &scarf,
            (scarf_w, scarf_h),
            (-scarf_w / 2.0, -r - 0.3 * h),
        )?;
        scarf.SetCenterPoint(Vector3 {
            X: scarf_w / 2.0,
            Y: 0.25 * h,
            Z: 0.0,
        })?;
        add(&scarf)?;
        extras.push(scarf);
    }

    // hat (the earmuffs reach down the sides of the head)
    let (hat_w, hat_h) = (2.6 * h, 2.8 * h);
    let (bx, by) = (1.3 * h, 1.8 * h);
    let hat = paint(graphics, c, (hat_w, hat_h), |dc, o| unsafe {
        let (bx, by) = (o.X + bx, o.Y + by);
        match look.hat {
            Hat::Santa => {
                let cone = shape(
                    factory,
                    v(bx - 0.78 * h, by - 0.2 * h),
                    &[
                        Segment::Curve(
                            v(bx - 0.2 * h, by - 1.6 * h),
                            v(bx + 0.75 * h, by - 1.3 * h),
                        ),
                        Segment::Line(v(bx + 0.78 * h, by - 0.2 * h)),
                    ],
                    true,
                )?;
                dc.FillGeometry(&cone, &brush(dc, [0.82, 0.12, 0.15], 1.0)?, None);
                let fur = brush(dc, [0.98, 0.98, 0.98], 1.0)?;
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx - 0.9 * h,
                            top: by - 0.38 * h,
                            right: bx + 0.9 * h,
                            bottom: by,
                        },
                        radiusX: 0.18 * h,
                        radiusY: 0.18 * h,
                    },
                    &fur,
                );
                dc.FillEllipse(
                    &ellipse(bx + 0.75 * h, by - 1.3 * h, 0.18 * h, 0.18 * h),
                    &fur,
                );
            }
            Hat::Bucket => {
                let pail = shape(
                    factory,
                    v(bx - 0.75 * h, by - 0.05 * h),
                    &[
                        Segment::Line(v(bx + 0.75 * h, by - 0.05 * h)),
                        Segment::Line(v(bx + 0.58 * h, by - 1.0 * h)),
                        Segment::Line(v(bx - 0.58 * h, by - 1.0 * h)),
                    ],
                    true,
                )?;
                dc.FillGeometry(&pail, &brush(dc, [0.60, 0.64, 0.69], 1.0)?, None);
                let dark = brush(dc, [0.42, 0.45, 0.50], 1.0)?;
                dc.FillEllipse(&ellipse(bx, by - 1.0 * h, 0.58 * h, 0.12 * h), &dark);
                dc.DrawLine(
                    v(bx - 0.72 * h, by - 0.25 * h),
                    v(bx + 0.72 * h, by - 0.25 * h),
                    &dark,
                    (0.06 * h).max(1.0),
                    None,
                );
                let shine = brush(dc, [0.85, 0.88, 0.92], 0.8)?;
                dc.DrawLine(
                    v(bx - 0.45 * h, by - 0.85 * h),
                    v(bx - 0.55 * h, by - 0.2 * h),
                    &shine,
                    (0.07 * h).max(1.0),
                    None,
                );
            }
            Hat::Beanie => {
                let dome = shape(
                    factory,
                    v(bx - 0.82 * h, by - 0.25 * h),
                    &[
                        Segment::Curve(v(bx - 0.82 * h, by - 1.25 * h), v(bx, by - 1.25 * h)),
                        Segment::Curve(
                            v(bx + 0.82 * h, by - 1.25 * h),
                            v(bx + 0.82 * h, by - 0.25 * h),
                        ),
                    ],
                    true,
                )?;
                dc.FillGeometry(&dome, &brush(dc, [0.20, 0.45, 0.85], 1.0)?, None);
                let band = brush(dc, [0.35, 0.60, 0.95], 1.0)?;
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx - 0.88 * h,
                            top: by - 0.42 * h,
                            right: bx + 0.88 * h,
                            bottom: by,
                        },
                        radiusX: 0.12 * h,
                        radiusY: 0.12 * h,
                    },
                    &band,
                );
                let rib = brush(dc, [0.18, 0.40, 0.78], 0.8)?;
                let mut x = bx - 0.75 * h;
                while x < bx + 0.8 * h {
                    dc.DrawLine(
                        v(x, by - 0.38 * h),
                        v(x, by - 0.04 * h),
                        &rib,
                        (0.04 * h).max(0.8),
                        None,
                    );
                    x += 0.2 * h;
                }
                dc.FillEllipse(
                    &ellipse(bx, by - 1.3 * h, 0.2 * h, 0.2 * h),
                    &brush(dc, [0.98, 0.98, 0.98], 1.0)?,
                );
            }
            Hat::Topper => {
                let black = brush(dc, [0.10, 0.10, 0.12], 1.0)?;
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: bx - 0.52 * h,
                        top: by - 1.15 * h,
                        right: bx + 0.52 * h,
                        bottom: by - 0.1 * h,
                    },
                    &black,
                );
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx - 0.85 * h,
                            top: by - 0.16 * h,
                            right: bx + 0.85 * h,
                            bottom: by,
                        },
                        radiusX: 0.08 * h,
                        radiusY: 0.08 * h,
                    },
                    &black,
                );
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: bx - 0.52 * h,
                        top: by - 0.4 * h,
                        right: bx + 0.52 * h,
                        bottom: by - 0.22 * h,
                    },
                    &brush(dc, [0.80, 0.12, 0.16], 1.0)?,
                );
                let shine = brush(dc, [0.40, 0.40, 0.45], 0.8)?;
                dc.DrawLine(
                    v(bx - 0.38 * h, by - 1.05 * h),
                    v(bx - 0.38 * h, by - 0.5 * h),
                    &shine,
                    (0.05 * h).max(0.8),
                    None,
                );
            }
            Hat::Earmuffs => {
                let band = shape(
                    factory,
                    v(bx - 0.95 * h, by + 0.55 * h),
                    &[Segment::Curve(
                        v(bx, by - 0.95 * h),
                        v(bx + 0.95 * h, by + 0.55 * h),
                    )],
                    false,
                )?;
                dc.DrawGeometry(
                    &band,
                    &brush(dc, [0.35, 0.35, 0.40], 1.0)?,
                    (0.1 * h).max(1.2),
                    None,
                );
                let muff = brush(dc, [0.95, 0.55, 0.70], 1.0)?;
                let fluff = brush(dc, [1.0, 0.78, 0.86], 1.0)?;
                for side in [-1.0f32, 1.0] {
                    let x = bx + side * 0.98 * h;
                    dc.FillEllipse(&ellipse(x, by + 0.65 * h, 0.3 * h, 0.3 * h), &muff);
                    dc.FillEllipse(
                        &ellipse(x - 0.07 * h, by + 0.57 * h, 0.12 * h, 0.12 * h),
                        &fluff,
                    );
                }
            }
        }
        Ok(())
    })?;
    let hat_bottom = head_y - h + 0.35 * h;
    let hat = sprite(c, &hat, (hat_w, hat_h), (-bx, hat_bottom - by))?;
    hat.SetCenterPoint(Vector3 {
        X: bx,
        Y: by,
        Z: 0.0,
    })?;
    add(&hat)?;

    // decorations pop in: arms, face, nose, then hat and scarf
    let ease = c.CreateCubicBezierEasingFunction(v(0.3, 1.4), v(0.6, 1.0))?;
    let mut order: Vec<(usize, &SpriteVisual)> = vec![
        (0, &left_arm),
        (0, &right_arm),
        (1, &face),
        (2, &nose),
        (3, &hat),
    ];
    order.extend(extras.iter().map(|s| (3, s)));
    for (step, sprite) in order {
        sprite.SetOpacity(0.0)?;
        let delay = seconds(DECOR_START_S + DECOR_STEP_S * step as f32);
        let fade = c.CreateScalarKeyFrameAnimation()?;
        fade.InsertKeyFrame(0.0, 0.0)?;
        fade.InsertKeyFrame(1.0, 1.0)?;
        fade.SetDuration(seconds(0.2))?;
        fade.SetDelayTime(delay)?;
        sprite.StartAnimation(&HSTRING::from("Opacity"), &fade)?;
        let pop = c.CreateVector3KeyFrameAnimation()?;
        pop.InsertKeyFrame(
            0.0,
            Vector3 {
                X: 0.3,
                Y: 0.3,
                Z: 1.0,
            },
        )?;
        pop.InsertKeyFrameWithEasingFunction(
            1.0,
            Vector3 {
                X: 1.0,
                Y: 1.0,
                Z: 1.0,
            },
            &ease,
        )?;
        pop.SetDuration(seconds(0.35))?;
        pop.SetDelayTime(delay)?;
        pop.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
        sprite.StartAnimation(&HSTRING::from("Scale"), &pop)?;
    }

    // alive: breathing all the time, a wave every few seconds, now and then a little dance
    let breathe = c.CreateVector3KeyFrameAnimation()?;
    breathe.InsertKeyFrame(
        0.0,
        Vector3 {
            X: 1.0,
            Y: 1.0,
            Z: 1.0,
        },
    )?;
    breathe.InsertKeyFrame(
        0.5,
        Vector3 {
            X: 0.99,
            Y: 1.025,
            Z: 1.0,
        },
    )?;
    breathe.InsertKeyFrame(
        1.0,
        Vector3 {
            X: 1.0,
            Y: 1.0,
            Z: 1.0,
        },
    )?;
    breathe.SetDuration(seconds(3.2))?;
    breathe.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    figure.StartAnimation(&HSTRING::from("Scale"), &breathe)?;

    let wave = c.CreateScalarKeyFrameAnimation()?;
    for (at, angle) in [
        (0.0, 0.0),
        (0.55, 0.0),
        (0.6, -32.0),
        (0.65, -6.0),
        (0.7, -32.0),
        (0.75, -6.0),
        (0.8, -32.0),
        (0.86, 0.0),
        (1.0, 0.0),
    ] {
        wave.InsertKeyFrame(at, angle)?;
    }
    wave.SetDuration(seconds(8.0))?;
    wave.SetDelayTime(seconds(delays.0 + 2.0))?;
    wave.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    right_arm.StartAnimation(&HSTRING::from("RotationAngleInDegrees"), &wave)?;

    let dance = c.CreateScalarKeyFrameAnimation()?;
    for (at, angle) in [
        (0.0, 0.0),
        (0.7, 0.0),
        (0.74, 6.0),
        (0.78, -6.0),
        (0.82, 6.0),
        (0.86, -6.0),
        (0.9, 0.0),
        (1.0, 0.0),
    ] {
        dance.InsertKeyFrame(at, angle)?;
    }
    dance.SetDuration(seconds(11.0))?;
    dance.SetDelayTime(seconds(delays.1 + 2.0))?;
    dance.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    figure.StartAnimation(&HSTRING::from("RotationAngleInDegrees"), &dance)?;
    Ok(())
}
