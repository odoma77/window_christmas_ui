//! Snowballs and snowmen: how they look, how big they get, how two balls become a snowman, how
//! hard a release throws them and how a thrown body flies (bouncing off the screen sides and
//! top, landing on whatever the caller says is ground). Pure logic, in physical px.

use std::f32::consts::PI;

/// Number of snowman looks.
pub const LOOKS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hat {
    Santa,
    Bucket,
    Beanie,
    Topper,
    Earmuffs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Smile,
    Surprised,
    Grin,
    /// Eyes closed in a smile (^^).
    Happy,
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub hat: Hat,
    pub face: Face,
    /// Scarf color (RGB 0..1), none for a bare neck.
    pub scarf: Option<[f32; 3]>,
    /// White stripes across the scarf.
    pub striped: bool,
}

/// The five looks: hat, face and scarf differ.
pub fn look(index: usize) -> Look {
    match index % LOOKS {
        0 => Look {
            hat: Hat::Santa,
            face: Face::Smile,
            scarf: Some([0.13, 0.55, 0.30]),
            striped: false,
        },
        1 => Look {
            hat: Hat::Bucket,
            face: Face::Surprised,
            scarf: None,
            striped: false,
        },
        2 => Look {
            hat: Hat::Beanie,
            face: Face::Content,
            scarf: Some([0.98, 0.78, 0.20]),
            striped: false,
        },
        3 => Look {
            hat: Hat::Topper,
            face: Face::Grin,
            scarf: Some([0.82, 0.15, 0.18]),
            striped: false,
        },
        _ => Look {
            hat: Hat::Earmuffs,
            face: Face::Happy,
            scarf: Some([0.85, 0.20, 0.30]),
            striped: true,
        },
    }
}

/// Radius of a ball made of `area` px² of snow.
pub fn radius_for_area(area: f32) -> f32 {
    (area.max(0.0) / PI).sqrt()
}

/// A ball of radius `radius` after picking up `added` px² more, at most `max`.
pub fn grown(radius: f32, added: f32, max: f32) -> f32 {
    (radius * radius + added.max(0.0) / PI)
        .sqrt()
        .min(max.max(radius))
}

/// A snowman from two balls: (body radius, head radius). The bigger ball is the body; the
/// head is kept between 45 % and 80 % of it so the figure reads as a snowman.
pub fn stacked(a: f32, b: f32) -> (f32, f32) {
    let body = a.max(b);
    let head = a.min(b).clamp(body * 0.45, body * 0.8);
    (body, head)
}

/// From the feet to the top of the head (the head sits a little into the body).
pub fn snowman_height(body: f32, head: f32) -> f32 {
    2.0 * body + 2.0 * head - 0.3 * head
}

/// Velocity (px/s) a release throws with: the mouse's movement over the last 0.1 s of
/// `samples` (seconds, x, y; oldest first), at most `max` fast. Standing still throws nothing.
pub fn throw_velocity(samples: &[(f32, f32, f32)], max: f32) -> (f32, f32) {
    let Some(&(t1, x1, y1)) = samples.last() else {
        return (0.0, 0.0);
    };
    let Some(&(t0, x0, y0)) = samples.iter().find(|s| s.0 >= t1 - 0.1) else {
        return (0.0, 0.0);
    };
    let dt = t1 - t0;
    if dt < 0.01 {
        return (0.0, 0.0);
    }
    let (vx, vy) = ((x1 - x0) / dt, (y1 - y0) / dt);
    let speed = vx.hypot(vy);
    if speed > max {
        (vx * max / speed, vy * max / speed)
    } else {
        (vx, vy)
    }
}

/// An axis-aligned box: left, top, right, bottom (px).
pub type Box2 = [f32; 4];

/// The biggest box inside `rect` that none of `covers` overlaps (windows in front of the one a
/// body stands on), or `None` when they hide it all. A cover over one side cuts exactly; one
/// over a corner leaves the bigger of the two remaining strips.
pub fn visible_part(rect: Box2, covers: &[Box2]) -> Option<Box2> {
    let area = |b: &Box2| (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    let overlaps = |a: &Box2, b: &Box2| a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3];
    let mut parts = vec![rect];
    for cover in covers {
        let mut next = Vec::new();
        for part in parts {
            if !overlaps(&part, cover) {
                next.push(part);
                continue;
            }
            // the four strips of `part` beside the cover, each as big as it can be
            next.extend(
                [
                    [part[0], part[1], cover[0], part[3]],
                    [cover[2], part[1], part[2], part[3]],
                    [part[0], part[1], part[2], cover[1]],
                    [part[0], cover[3], part[2], part[3]],
                ]
                .into_iter()
                .filter(|strip| area(strip) > 0.0),
            );
        }
        parts = next;
    }
    parts.into_iter().max_by(|a, b| area(a).total_cmp(&area(b)))
}

/// Where a thrown body may go: the screen sides and top bounce it back, the floor stops it.
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub floor: f32,
}

/// Where a body came to rest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rest<T> {
    /// On something the ground test reported.
    On(T),
    /// On the screen floor.
    Floor,
}

/// A body's flight: its center every step (seconds, x, y) and where it ends.
#[derive(Debug, Clone, PartialEq)]
pub struct BodyFlight<T> {
    pub points: Vec<(f32, f32, f32)>,
    pub rest: Rest<T>,
}

/// How bodies move through the air.
#[derive(Debug, Clone, Copy)]
pub struct Throw {
    /// px/s².
    pub gravity: f32,
    /// Share of the speed lost to the air per second.
    pub drag: f32,
    /// Speed kept after hitting a side or the top.
    pub bounce: f32,
}

/// Flies a body of `radius` from its center `start` at `velocity` until it lands. `ground(x,
/// bottom_before, bottom_after)` returns the ground height and what it is when the body's
/// bottom crosses it at `x` this step; the floor of `bounds` catches everything else. The
/// flight is cut at 6 s (it then rests where it is, on the floor).
pub fn fly_body<T>(
    start: (f32, f32),
    velocity: (f32, f32),
    radius: f32,
    throw: Throw,
    bounds: Bounds,
    mut ground: impl FnMut(f32, f32, f32) -> Option<(f32, T)>,
) -> BodyFlight<T> {
    const STEP: f32 = 1.0 / 120.0;
    const LONGEST: f32 = 6.0;
    let (mut x, mut y) = start;
    let (mut vx, mut vy) = velocity;
    let mut t = 0.0;
    let mut points = vec![(0.0, x, y)];
    let mut step = 0usize;
    while t < LONGEST {
        let bottom_before = y + radius;
        vx -= throw.drag * vx * STEP;
        vy += (throw.gravity - throw.drag * vy) * STEP;
        x += vx * STEP;
        y += vy * STEP;
        t += STEP;
        step += 1;

        if x - radius < bounds.left {
            x = bounds.left + radius;
            vx = vx.abs() * throw.bounce;
        } else if x + radius > bounds.right {
            x = bounds.right - radius;
            vx = -vx.abs() * throw.bounce;
        }
        if y - radius < bounds.top {
            y = bounds.top + radius;
            vy = vy.abs() * throw.bounce;
        }

        if vy > 0.0
            && let Some((ground_y, what)) = ground(x, bottom_before, y + radius)
        {
            points.push((t, x, ground_y - radius));
            return BodyFlight {
                points,
                rest: Rest::On(what),
            };
        }
        if y + radius >= bounds.floor {
            points.push((t, x, bounds.floor - radius));
            return BodyFlight {
                points,
                rest: Rest::Floor,
            };
        }
        // a key frame every other step (60 per second) is smooth enough
        if step.is_multiple_of(2) {
            points.push((t, x, y));
        }
    }
    points.push((t, x, bounds.floor - radius));
    BodyFlight {
        points,
        rest: Rest::Floor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THROW: Throw = Throw {
        gravity: 2000.0,
        drag: 0.4,
        bounce: 0.55,
    };
    const SCREEN: Bounds = Bounds {
        left: 0.0,
        top: 0.0,
        right: 1000.0,
        floor: 800.0,
    };

    fn nothing(_: f32, _: f32, _: f32) -> Option<(f32, ())> {
        None
    }

    #[test]
    fn five_different_looks() {
        let hats: Vec<Hat> = (0..LOOKS).map(|i| look(i).hat).collect();
        for (i, a) in hats.iter().enumerate() {
            assert!(!hats[i + 1..].contains(a), "{a:?} twice");
        }
        assert_eq!(look(LOOKS), look(0));
    }

    #[test]
    fn balls_grow_with_snow_up_to_a_limit() {
        let r = radius_for_area(PI * 25.0);
        assert!((r - 5.0).abs() < 1e-4);
        assert!(grown(5.0, PI * 11.0, 100.0) > 5.9);
        assert_eq!(grown(5.0, 1e9, 30.0), 30.0);
        assert_eq!(grown(40.0, 10.0, 30.0), 40.0, "never shrinks to the limit");
    }

    #[test]
    fn the_bigger_ball_is_the_body() {
        assert_eq!(stacked(10.0, 20.0), (20.0, 10.0));
        assert_eq!(stacked(20.0, 19.0), (20.0, 16.0)); // head at most 80 %
        assert_eq!(stacked(20.0, 2.0), (20.0, 9.0)); // and at least 45 %
        assert!(snowman_height(20.0, 10.0) > 55.0);
    }

    #[test]
    fn throw_speed_comes_from_the_last_moment() {
        let samples = [
            (0.0, 0.0, 0.0),
            (0.5, 0.0, 0.0),
            (0.55, 10.0, 0.0),
            (0.6, 20.0, -5.0),
        ];
        let (vx, vy) = throw_velocity(&samples, 10_000.0);
        // from (0.5, 0, 0) to (0.6, 20, -5)
        assert!(
            (vx - 200.0).abs() < 1.0 && (vy + 50.0).abs() < 1.0,
            "{vx} {vy}"
        );
        let (vx, _) = throw_velocity(&samples, 100.0);
        assert!(vx <= 100.0);
        assert_eq!(throw_velocity(&[(1.0, 5.0, 5.0)], 100.0), (0.0, 0.0));
        assert_eq!(throw_velocity(&[], 100.0), (0.0, 0.0));
    }

    #[test]
    fn uncovered_bodies_show_whole() {
        let rect = [0.0, 0.0, 100.0, 200.0];
        assert_eq!(visible_part(rect, &[]), Some(rect));
        assert_eq!(
            visible_part(rect, &[[300.0, 0.0, 400.0, 400.0]]),
            Some(rect)
        );
    }

    #[test]
    fn a_window_over_one_side_cuts_it_exactly() {
        // a front window whose left edge runs down through the body
        let rect = [0.0, 0.0, 100.0, 200.0];
        let front = [60.0, -50.0, 500.0, 500.0];
        assert_eq!(visible_part(rect, &[front]), Some([0.0, 0.0, 60.0, 200.0]));
        // one over the bottom half
        let below = [-50.0, 120.0, 500.0, 500.0];
        assert_eq!(visible_part(rect, &[below]), Some([0.0, 0.0, 100.0, 120.0]));
    }

    #[test]
    fn a_window_over_a_corner_leaves_the_bigger_strip() {
        let rect = [0.0, 0.0, 100.0, 200.0];
        let corner = [70.0, 100.0, 500.0, 500.0];
        // left strip 70 x 200 beats top strip 100 x 100
        assert_eq!(visible_part(rect, &[corner]), Some([0.0, 0.0, 70.0, 200.0]));
    }

    #[test]
    fn hidden_behind_windows_shows_nothing() {
        let rect = [0.0, 0.0, 100.0, 200.0];
        assert_eq!(visible_part(rect, &[[-10.0, -10.0, 110.0, 210.0]]), None);
        // two windows side by side
        let halves = [[-10.0, -10.0, 50.0, 210.0], [50.0, -10.0, 110.0, 210.0]];
        assert_eq!(visible_part(rect, &halves), None);
    }

    #[test]
    fn a_dropped_body_lands_on_the_floor() {
        let flight = fly_body((500.0, 100.0), (0.0, 0.0), 20.0, THROW, SCREEN, nothing);
        assert_eq!(flight.rest, Rest::Floor);
        let last = flight.points.last().unwrap();
        assert_eq!(last.2, 780.0);
        assert!((last.1 - 500.0).abs() < 1e-3);
        // time only moves forward
        for pair in flight.points.windows(2) {
            assert!(pair[1].0 > pair[0].0);
        }
    }

    #[test]
    fn a_body_thrown_at_a_wall_bounces_back() {
        let flight = fly_body(
            (900.0, 400.0),
            (3000.0, -200.0),
            20.0,
            THROW,
            SCREEN,
            nothing,
        );
        assert!(flight.points.iter().all(|p| p.1 <= 980.0 + 1e-3));
        let last = flight.points.last().unwrap();
        assert!(last.1 < 980.0, "came back off the wall: {}", last.1);
        let up = fly_body((500.0, 100.0), (0.0, -5000.0), 20.0, THROW, SCREEN, nothing);
        assert!(up.points.iter().all(|p| p.2 >= 20.0 - 1e-3));
    }

    #[test]
    fn a_body_lands_on_the_ground_it_meets() {
        let shelf = |x: f32, before: f32, after: f32| {
            (x > 400.0 && x < 600.0 && before <= 300.0 && after >= 300.0).then_some((300.0, 7))
        };
        let flight = fly_body((500.0, 100.0), (0.0, 0.0), 10.0, THROW, SCREEN, shelf);
        assert_eq!(flight.rest, Rest::On(7));
        assert_eq!(flight.points.last().unwrap().2, 290.0);
    }
}
