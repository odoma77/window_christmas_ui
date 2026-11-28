//! The snowplow: an orange truck drives along the dock from left to right; its blade pushes the
//! snow into a berm ahead of it, the dock behind it is clear, and at the far end the snow (and
//! any ball or snowman in the way) goes over the edge. The truck moves on the compositor; the
//! snow is pushed on the frame timer.

use std::time::Instant;

use windows::{
    UI::Composition::*,
    Win32::Graphics::Direct2D::{Common::D2D_RECT_F, D2D1_ROUNDED_RECT},
    core::HSTRING,
};
use windows_numerics::Vector3;

use super::{
    DOCK_KEY, Snow, draw_pile,
    play::{Segment, brush, ellipse, paint, shape, v},
    seconds,
};
use crate::{
    error::{Result, ResultLogExt},
    widgets::native_weg,
};

/// The truck, DIP: length (cab to blade) and height (roof to wheels).
const TRUCK_DIP: (f32, f32) = (70.0, 40.0);
/// Driving speed, DIP/s.
const SPEED_DIP: f32 = 170.0;
/// Fading in at the start and out past the end, s.
const FADE_S: f32 = 0.35;
/// How a ball or snowman is flung off the dock: forward share of the truck's speed, and up.
const FLING: (f32, f32) = (1.8, -650.0);
/// How long a called plow waits for a hidden dock to come up, s.
const WAIT_FOR_DOCK_S: f32 = 3.0;

pub struct Plow {
    truck: ContainerVisual,
    started: Instant,
    /// Screen x of the blade at the start, and its speed (px/s).
    from: f32,
    speed: f32,
    /// How long the drive lasts, fade-out included (s).
    lasts: f32,
}

impl Snow {
    /// Whether the plow can be called: the native dock runs (it may be hidden: it is held up
    /// for the plow) and no plow is on its way.
    pub(super) fn can_plow(&self) -> bool {
        self.plow.is_none() && self.plow_called.is_none() && native_weg::is_active()
    }

    /// Calls the plow: the dock is held up, and once it is shown the truck drives over it.
    pub(super) fn call_plow(&mut self) -> Result<()> {
        if !self.can_plow() {
            return Ok(());
        }
        native_weg::hold_open(true);
        self.plow_called = Some(Instant::now());
        self.plow_when_ready()
    }

    /// Starts the called plow once the dock (and its snow) is shown; gives up if the dock
    /// doesn't come up in a few seconds.
    pub(super) fn plow_when_ready(&mut self) -> Result<()> {
        let Some(called) = self.plow_called else {
            return Ok(());
        };
        if self.piles.get(&DOCK_KEY).is_some_and(|v| v.shown) {
            self.plow_called = None;
            return self.start_plow();
        }
        if called.elapsed().as_secs_f32() > WAIT_FOR_DOCK_S {
            self.plow_called = None;
            native_weg::hold_open(false);
        }
        Ok(())
    }

    /// The truck fades in at the left end of the dock and drives to the right end.
    fn start_plow(&mut self) -> Result<()> {
        let Some(view) = self.piles.get(&DOCK_KEY) else {
            native_weg::hold_open(false);
            return Ok(());
        };
        let s = self.screen;
        let (length, height) = (s.px(TRUCK_DIP.0), s.px(TRUCK_DIP.1));
        let speed = s.px(SPEED_DIP);
        let dock_left = view.left as f32;
        let dock_right = dock_left + view.pile.width();
        let top = view.top as f32 + s.px(1.0) - height;
        // the truck's left side: starts with the blade at the dock's end, ends past the other
        let start = dock_left - length;
        let end = dock_right - length * 0.9;
        let drive = ((end - start) / speed).max(0.5);
        let lasts = drive + FADE_S;

        let c = &self.compositor;
        let truck = c.CreateContainerVisual()?;
        let body = c.CreateContainerVisual()?;
        truck.Children()?.InsertAtTop(&body)?;
        let (art, beacon) = draw_truck(self, length, height)?;
        body.Children()?.InsertAtTop(&art)?;
        body.Children()?.InsertAtTop(&beacon)?;
        self.chunks_layer.Children()?.InsertAtTop(&truck)?;

        // drive across, keep rolling while fading out
        let at = |x: f32| Vector3 {
            X: x - s.rect.left as f32,
            Y: top - s.rect.top as f32,
            Z: 0.0,
        };
        truck.SetOffset(at(start))?;
        let path = c.CreateVector3KeyFrameAnimation()?;
        path.InsertKeyFrameWithEasingFunction(0.0, at(start), &self.linear)?;
        path.InsertKeyFrameWithEasingFunction(drive / lasts, at(end), &self.linear)?;
        path.InsertKeyFrameWithEasingFunction(1.0, at(end + speed * FADE_S), &self.linear)?;
        path.SetDuration(seconds(lasts))?;
        truck.StartAnimation(&HSTRING::from("Offset"), &path)?;
        let fade = c.CreateScalarKeyFrameAnimation()?;
        fade.InsertKeyFrame(0.0, 0.0)?;
        fade.InsertKeyFrame((FADE_S / lasts).min(0.4), 1.0)?;
        fade.InsertKeyFrame(drive / lasts, 1.0)?;
        fade.InsertKeyFrame(1.0, 0.0)?;
        fade.SetDuration(seconds(lasts))?;
        truck.StartAnimation(&HSTRING::from("Opacity"), &fade)?;
        // a little bumpy ride
        let bump = c.CreateScalarKeyFrameAnimation()?;
        bump.InsertKeyFrame(0.0, 0.0)?;
        bump.InsertKeyFrame(0.5, -s.px(1.0))?;
        bump.InsertKeyFrame(1.0, 0.0)?;
        bump.SetDuration(seconds(0.24))?;
        bump.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
        body.StartAnimation(&HSTRING::from("Offset.Y"), &bump)?;

        self.plow = Some(Plow {
            truck,
            started: Instant::now(),
            from: start + length,
            speed,
            lasts,
        });
        self.start_frames();
        Ok(())
    }

    /// Pushes the snow up to where the blade is now; at the end, takes the truck away.
    pub(super) fn plow_frame(&mut self) -> Result<()> {
        let Some(plow) = self.plow.as_ref() else {
            return Ok(());
        };
        let t = plow.started.elapsed().as_secs_f32();
        let blade = plow.from + plow.speed * t;
        let (speed, done) = (plow.speed, t >= plow.lasts);
        let s = self.screen;
        let mut spilled = None;
        if let Some(view) = self.piles.get_mut(&DOCK_KEY) {
            let along = blade - view.left as f32;
            if along > 0.0 {
                // past the end: push everything off
                let along = along.min(view.pile.width() + view.pile.step());
                if let Some(chunk) = view.pile.plow(along) {
                    spilled = Some((chunk, view.edge()));
                }
                view.dirty = true;
                if view.shown {
                    draw_pile(&self.graphics, &self.compositor, view, &s).log_error();
                }
            }
        }
        if let Some((chunk, edge)) = spilled {
            self.launch_chunks(&[chunk], edge, DOCK_KEY);
        }
        self.knock_off_dock(blade, (speed * FLING.0, s.px(FLING.1)))?;
        if done && let Some(plow) = self.plow.take() {
            self.chunks_layer.Children()?.Remove(&plow.truck)?;
            self.publish_zones();
            // the dock may hide again
            native_weg::hold_open(false);
        }
        Ok(())
    }
}

/// The truck drawn once (`length` x `height` px, facing right, blade at the right end) and its
/// blinking roof light.
fn draw_truck(snow: &Snow, length: f32, height: f32) -> Result<(SpriteVisual, SpriteVisual)> {
    let (l, h) = (length, height);
    let c = &snow.compositor;
    let factory = &snow.graphics.factory;
    let art = paint(&snow.graphics, c, (l, h), |dc, o| unsafe {
        let at = |x: f32, y: f32| v(o.X + x * l, o.Y + y * h);
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| D2D_RECT_F {
            left: o.X + x0 * l,
            top: o.Y + y0 * h,
            right: o.X + x1 * l,
            bottom: o.Y + y1 * h,
        };
        let rounded = |r: D2D_RECT_F, radius: f32| D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        let orange = brush(dc, [0.95, 0.50, 0.10], 1.0)?;
        let dark = brush(dc, [0.78, 0.36, 0.06], 1.0)?;
        // rear box, cab, glass
        dc.FillRoundedRectangle(&rounded(rect(0.04, 0.30, 0.42, 0.74), 0.06 * h), &dark);
        dc.FillRoundedRectangle(&rounded(rect(0.04, 0.50, 0.76, 0.82), 0.08 * h), &orange);
        dc.FillRoundedRectangle(&rounded(rect(0.40, 0.12, 0.72, 0.56), 0.1 * h), &orange);
        dc.FillRoundedRectangle(
            &rounded(rect(0.47, 0.20, 0.66, 0.44), 0.05 * h),
            &brush(dc, [0.62, 0.84, 0.98], 1.0)?,
        );
        // arm and blade
        let steel = brush(dc, [0.55, 0.58, 0.63], 1.0)?;
        dc.DrawLine(
            at(0.74, 0.66),
            at(0.86, 0.70),
            &steel,
            (0.07 * h).max(1.5),
            None,
        );
        let blade = shape(
            factory,
            at(0.84, 0.36),
            &[
                Segment::Curve(at(0.94, 0.40), at(1.0, 0.36)),
                Segment::Line(at(1.0, 0.98)),
                Segment::Line(at(0.84, 0.98)),
            ],
            true,
        )?;
        dc.FillGeometry(&blade, &steel, None);
        dc.DrawLine(
            at(0.87, 0.42),
            at(0.87, 0.92),
            &brush(dc, [0.80, 0.83, 0.88], 0.9)?,
            (0.04 * h).max(1.0),
            None,
        );
        // wheels
        let tire = brush(dc, [0.12, 0.12, 0.14], 1.0)?;
        let hub = brush(dc, [0.60, 0.62, 0.66], 1.0)?;
        for x in [0.20, 0.60] {
            let (cx, cy) = (o.X + x * l, o.Y + 0.84 * h);
            dc.FillEllipse(&ellipse(cx, cy, 0.15 * h, 0.15 * h), &tire);
            dc.FillEllipse(&ellipse(cx, cy, 0.06 * h, 0.06 * h), &hub);
        }
        Ok(())
    })?;
    let truck = c.CreateSpriteVisual()?;
    truck.SetBrush(&art)?;
    truck.SetSize(v(l.ceil(), h.ceil()))?;

    // the roof light, blinking
    let light = paint(&snow.graphics, c, (0.14 * h, 0.12 * h), |dc, o| unsafe {
        dc.FillEllipse(
            &ellipse(o.X + 0.07 * h, o.Y + 0.06 * h, 0.07 * h, 0.06 * h),
            &brush(dc, [1.0, 0.82, 0.15], 1.0)?,
        );
        Ok(())
    })?;
    let beacon = c.CreateSpriteVisual()?;
    beacon.SetBrush(&light)?;
    beacon.SetSize(v((0.14 * h).ceil(), (0.12 * h).ceil()))?;
    beacon.SetOffset(Vector3 {
        X: 0.53 * l,
        Y: 0.01 * h,
        Z: 0.0,
    })?;
    let blink = c.CreateScalarKeyFrameAnimation()?;
    blink.InsertKeyFrame(0.0, 1.0)?;
    blink.InsertKeyFrame(0.5, 0.25)?;
    blink.InsertKeyFrame(1.0, 1.0)?;
    blink.SetDuration(seconds(0.6))?;
    blink.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    beacon.StartAnimation(&HSTRING::from("Opacity"), &blink)?;
    Ok((truck, beacon))
}
