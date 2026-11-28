//! Snow lying on one surface (the top edge of a window, the dock): column heights that grow by
//! small random lumps, stay under a cap that is lower at the ends (snow rounds off at the
//! corners), and can be shaken off as falling chunks. Pure logic, in physical px.

/// Width of one column, in DIP.
pub const COLUMN_DIP: f32 = 2.0;
/// Part of the cap kept at the very ends of a surface.
const END_CAP: f32 = 0.12;
/// Shortest distance from each end over which the cap drops, in DIP.
const MIN_END_DIP: f32 = 10.0;
/// Steepest slope between two columns, in column heights per column width.
const MAX_SLOPE: f32 = 0.9;
/// Width of a falling chunk, in columns.
const CHUNK_COLUMNS: usize = 3;
/// Snow thinner than this (px) is not shaken off as a chunk.
const MIN_CHUNK_HEIGHT: f32 = 0.6;

/// Small fast random numbers (xorshift); deterministic for tests.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// In `[0, 1)`.
    pub fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// In `[low, high)`.
    pub fn range(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.unit()
    }
}

/// A piece of snow leaving a surface: center x (px from the surface's left), height and
/// width (px), and how much snow stays under it (px; it starts on top of that).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chunk {
    pub x: f32,
    pub height: f32,
    pub width: f32,
    pub base: f32,
}

#[derive(Debug, Clone)]
pub struct Pile {
    /// Height of each column, px.
    heights: Vec<f32>,
    /// Column width, px.
    step: f32,
    /// Highest snow in the middle, px.
    max: f32,
    /// Distance from each end over which the cap drops, px.
    end: f32,
}

impl Pile {
    /// An empty pile on a surface `width` px wide whose top corners are rounded with
    /// `corner_dip`. `scale` turns DIP into px. Snow thins over the rounded corners.
    pub fn new(width: f32, scale: f32, max_dip: f32, corner_dip: f32) -> Self {
        let step = (COLUMN_DIP * scale).max(1.0);
        let mut pile = Self {
            heights: Vec::new(),
            step,
            max: max_dip * scale,
            end: corner_dip.max(MIN_END_DIP) * scale,
        };
        pile.heights = vec![0.0; pile.columns_for(width)];
        pile
    }

    fn columns_for(&self, width: f32) -> usize {
        (width.max(0.0) / self.step).ceil() as usize
    }

    pub fn step(&self) -> f32 {
        self.step
    }

    pub fn max(&self) -> f32 {
        self.max
    }

    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    pub fn width(&self) -> f32 {
        self.heights.len() as f32 * self.step
    }

    pub fn is_empty(&self) -> bool {
        self.heights.iter().all(|&h| h < 0.05)
    }

    /// Snow height at `x` px from the left (0 outside the surface).
    pub fn height_at(&self, x: f32) -> f32 {
        if x < 0.0 {
            return 0.0;
        }
        self.heights
            .get((x / self.step) as usize)
            .copied()
            .unwrap_or(0.0)
    }

    /// Highest snow a column can hold: `max` in the middle, lower toward the ends.
    fn cap(&self, column: usize) -> f32 {
        let center = (column as f32 + 0.5) * self.step;
        let from_end = center.min(self.width() - center).max(0.0);
        let t = (from_end / self.end).min(1.0);
        self.max * (END_CAP + (1.0 - END_CAP) * t.sqrt())
    }

    /// Lets it snow for `seconds`: `lumps_per_100` lumps per 100 px of width per second, each
    /// `lump_dip` DIP high at its peak.
    pub fn grow(&mut self, rng: &mut Rng, seconds: f32, lumps_per_100: f32, lump_dip: f32) {
        if self.heights.is_empty() {
            return;
        }
        let expected = self.width() / 100.0 * lumps_per_100 * seconds;
        // whole lumps, plus one more with the leftover probability
        let mut count = expected.floor() as usize;
        if rng.unit() < expected.fract() {
            count += 1;
        }
        let px_per_dip = self.step / COLUMN_DIP;
        for _ in 0..count {
            let x = rng.range(0.0, self.width());
            let radius = rng.range(3.0, 9.0) * px_per_dip;
            let peak = rng.range(0.5, 1.5) * lump_dip * px_per_dip;
            self.add_lump(x, radius, peak);
        }
        self.settle();
    }

    /// Adds snow shaped like a rounded hump centered at `x` px.
    pub fn add_lump(&mut self, x: f32, radius: f32, peak: f32) {
        if radius <= 0.0 || self.heights.is_empty() {
            return;
        }
        let first = ((x - radius) / self.step).floor().max(0.0) as usize;
        let last = (((x + radius) / self.step).ceil() as usize).min(self.heights.len());
        for column in first..last {
            let center = (column as f32 + 0.5) * self.step;
            let d = (center - x) / radius;
            if d.abs() < 1.0 {
                self.heights[column] += peak * (1.0 - d * d);
            }
        }
    }

    /// Lands `area` px² of snow (a fallen chunk) around `x` px.
    pub fn deposit(&mut self, x: f32, area: f32) {
        let radius = (area.sqrt() * 1.2).max(self.step * 2.0);
        // area of the hump = 4/3 * radius * peak
        let peak = area * 0.75 / radius;
        self.add_lump(x, radius, peak);
        self.settle();
    }

    /// Keeps every column under its cap and slopes gentle enough for snow.
    fn settle(&mut self) {
        let slope = MAX_SLOPE * self.step;
        let len = self.heights.len();
        for _ in 0..2 {
            for i in 0..len.saturating_sub(1) {
                let (a, b) = (self.heights[i], self.heights[i + 1]);
                if (a - b).abs() > slope {
                    let excess = ((a - b).abs() - slope) / 2.0;
                    let (hi, lo) = if a > b { (i, i + 1) } else { (i + 1, i) };
                    self.heights[hi] -= excess;
                    self.heights[lo] += excess;
                }
            }
        }
        for i in 0..len {
            let cap = self.cap(i);
            if self.heights[i] > cap {
                self.heights[i] = cap;
            }
        }
    }

    /// The surface is now `width` px wide (same left edge). Snow beyond the new right end
    /// falls off; a wider surface starts bare where it grew.
    pub fn resize(&mut self, width: f32) -> Vec<Chunk> {
        let columns = self.columns_for(width);
        let mut fallen = Vec::new();
        if columns < self.heights.len() {
            fallen = chunks_of(
                &self.heights[columns..],
                self.step,
                columns as f32 * self.step,
            );
            self.heights.truncate(columns);
        } else {
            self.heights.resize(columns, 0.0);
        }
        self.settle();
        fallen
    }

    /// All the snow leaves the surface (the window went away): returns it as chunks.
    pub fn shake_off(&mut self) -> Vec<Chunk> {
        let fallen = chunks_of(&self.heights, self.step, 0.0);
        self.clear();
        fallen
    }

    pub fn clear(&mut self) {
        self.heights.iter_mut().for_each(|h| *h = 0.0);
    }

    fn total(&self) -> f32 {
        self.heights.iter().sum()
    }

    /// Takes snow out around `x` px (a hand scooping, a ball rolling over it): up to `depth`
    /// px from each column within `half_width` px, deepest in the middle. Returns the area
    /// taken (px²); never more than is there.
    pub fn scoop(&mut self, x: f32, half_width: f32, depth: f32) -> f32 {
        if half_width <= 0.0 || depth <= 0.0 || self.heights.is_empty() {
            return 0.0;
        }
        let first = ((x - half_width) / self.step).floor().max(0.0) as usize;
        let last = (((x + half_width) / self.step).ceil() as usize).min(self.heights.len());
        let mut taken = 0.0;
        for column in first..last {
            let center = (column as f32 + 0.5) * self.step;
            let d = (center - x) / half_width;
            if d.abs() >= 1.0 {
                continue;
            }
            let take = self.heights[column].min(depth * (1.0 - d * d));
            self.heights[column] -= take;
            taken += take * self.step;
        }
        taken
    }

    /// A plow blade at `blade` px from the left, driving right, pushes the snow: everything
    /// behind it is gathered into a wedge just ahead of it (higher than snow could pile by
    /// itself). What gets pushed past the right end falls off there, returned as one chunk.
    pub fn plow(&mut self, blade: f32) -> Option<Chunk> {
        let len = self.heights.len();
        if len == 0 {
            return None;
        }
        let cut = ((blade / self.step).floor().max(0.0) as usize).min(len);
        let carried: f32 = self.heights[..cut].iter().sum::<f32>() * self.step;
        self.heights[..cut].iter_mut().for_each(|h| *h = 0.0);
        if carried <= 0.0 {
            return None;
        }
        // a wedge with a gentle back slope: as wide as it needs, highest at the blade
        let width = (2.0 * carried / MAX_SLOPE).sqrt().max(self.step * 2.0);
        let peak = 2.0 * carried / width;
        let mut spilled = 0.0;
        let columns = (width / self.step).ceil() as usize;
        for k in 0..columns {
            let x0 = k as f32 * self.step;
            let x1 = (x0 + self.step).min(width);
            if x1 <= x0 {
                break;
            }
            // area of the wedge over this column, average height times width
            let area = peak * ((width - x0) + (width - x1)) / (2.0 * width) * (x1 - x0);
            match self.heights.get_mut(cut + k) {
                Some(h) => *h += area / self.step,
                None => spilled += area,
            }
        }
        (spilled > 0.0).then(|| {
            let width = CHUNK_COLUMNS as f32 * self.step;
            Chunk {
                x: self.width() - width / 2.0,
                height: spilled / width,
                width,
                base: 0.0,
            }
        })
    }

    /// The surface moved: takes `fraction` of the snow off as fine powder, more at the
    /// `trailing` end (-1 left, 1 right, 0 evenly). Returns what left, as small chunks.
    pub fn blow_off(&mut self, fraction: f32, trailing: f32) -> Vec<Chunk> {
        if fraction <= 0.0 || self.heights.is_empty() {
            return Vec::new();
        }
        let len = self.heights.len() as f32;
        let bias = trailing.clamp(-1.0, 1.0);
        let mut removed = vec![0.0; self.heights.len()];
        for (i, height) in self.heights.iter_mut().enumerate() {
            let t = (i as f32 + 0.5) / len;
            let toward = if bias >= 0.0 { t } else { 1.0 - t };
            // averages to 1 along the surface, so `fraction` is the share of all the snow
            let weight = (1.0 - bias.abs()) + bias.abs() * (0.3 + 2.1 * toward * toward);
            let take = *height * (fraction * weight).min(1.0);
            *height -= take;
            removed[i] = take;
        }
        powder_of(&removed, &self.heights, self.step)
    }

    /// The surface sped up or slowed down: the snow slides `shift` px the other way along it
    /// (positive = to the right). What slides past an end, or piles too high on the lower
    /// rounded end, falls off there as one chunk.
    pub fn slide(&mut self, shift: f32) -> Vec<Chunk> {
        let len = self.heights.len();
        if shift.abs() < 0.01 || len == 0 {
            return Vec::new();
        }
        let before = self.total();
        let s = shift / self.step;
        let old = self.heights.clone();
        let sample = |at: f32| -> f32 {
            let i = at.floor();
            let f = at - i;
            let get = |k: f32| {
                if k < 0.0 || k >= len as f32 {
                    0.0
                } else {
                    old[k as usize]
                }
            };
            get(i) * (1.0 - f) + get(i + 1.0) * f
        };
        for (i, height) in self.heights.iter_mut().enumerate() {
            *height = sample(i as f32 - s);
        }
        self.settle();
        let lost = (before - self.total()).max(0.0) * self.step;
        if lost < 0.05 {
            return Vec::new();
        }
        let width = CHUNK_COLUMNS as f32 * self.step;
        let x = if shift > 0.0 {
            self.width() - width / 2.0
        } else {
            width / 2.0
        };
        vec![Chunk {
            x,
            height: lost / width,
            width,
            base: 0.0,
        }]
    }
}

/// Share of a moving surface's snow that comes off while it moves for `seconds` at `speed`
/// DIP/s with `accel` DIP/s² (smoothed): a slow drag loses a few percent per second, a fast
/// shake most of it within a second. Never more than 90 % at once.
pub fn shed_fraction(speed: f32, accel: f32, seconds: f32) -> f32 {
    /// Below these the snow stays put (nudges, jitter of the speed estimate).
    const STILL_SPEED: f32 = 40.0;
    const STILL_ACCEL: f32 = 3000.0;
    /// Shed per second for each DIP/s of speed and each DIP/s² of acceleration.
    const PER_SPEED: f32 = 0.0002;
    const PER_ACCEL: f32 = 0.00006;
    let rate =
        PER_SPEED * (speed - STILL_SPEED).max(0.0) + PER_ACCEL * (accel - STILL_ACCEL).max(0.0);
    (1.0 - (-rate * seconds.max(0.0)).exp()).min(0.9)
}

/// Groups removed snow into small pieces of powder (any amount counts), each on top of the
/// snow that stays (`left`, column by column).
fn powder_of(removed: &[f32], left: &[f32], step: f32) -> Vec<Chunk> {
    removed
        .chunks(CHUNK_COLUMNS)
        .zip(left.chunks(CHUNK_COLUMNS))
        .enumerate()
        .filter_map(|(i, (group, under))| {
            let height = group.iter().sum::<f32>() / group.len() as f32;
            (height > 0.005).then(|| {
                let width = group.len() as f32 * step;
                Chunk {
                    x: i as f32 * CHUNK_COLUMNS as f32 * step + width / 2.0,
                    height,
                    width,
                    base: under.iter().sum::<f32>() / under.len() as f32,
                }
            })
        })
        .collect()
}

/// How far below the straight top edge the outline of a surface is at `x` px from its left,
/// when its top corners are rounded with `radius` px (0 on the flat part).
pub fn corner_drop(x: f32, width: f32, radius: f32) -> f32 {
    let radius = radius.min(width / 2.0).max(0.0);
    let from_end = x.min(width - x).max(0.0);
    if from_end >= radius {
        return 0.0;
    }
    let d = radius - from_end;
    radius - (radius * radius - d * d).max(0.0).sqrt()
}

/// Cuts `heights` (columns starting `left` px from the surface's left) into chunks.
fn chunks_of(heights: &[f32], step: f32, left: f32) -> Vec<Chunk> {
    heights
        .chunks(CHUNK_COLUMNS)
        .enumerate()
        .filter_map(|(i, group)| {
            let height = group.iter().sum::<f32>() / group.len() as f32;
            (height >= MIN_CHUNK_HEIGHT).then(|| {
                let width = group.len() as f32 * step;
                Chunk {
                    x: left + i as f32 * CHUNK_COLUMNS as f32 * step + width / 2.0,
                    height,
                    width,
                    base: 0.0,
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snowed(width: f32, seconds: f32) -> Pile {
        let mut pile = Pile::new(width, 1.0, 14.0, 8.0);
        let mut rng = Rng::new(7);
        for _ in 0..(seconds * 10.0) as usize {
            pile.grow(&mut rng, 0.1, 3.0, 0.8);
        }
        pile
    }

    #[test]
    fn random_numbers_stay_in_range() {
        let mut rng = Rng::new(42);
        for _ in 0..10_000 {
            let v = rng.range(-2.0, 3.0);
            assert!((-2.0..3.0).contains(&v));
        }
    }

    #[test]
    fn columns_cover_the_surface() {
        let pile = Pile::new(101.0, 1.0, 14.0, 8.0);
        assert_eq!(pile.heights().len(), 51);
        let scaled = Pile::new(300.0, 1.5, 14.0, 8.0);
        assert_eq!(scaled.step(), 3.0);
        assert_eq!(scaled.heights().len(), 100);
        assert_eq!(scaled.max(), 21.0);
    }

    #[test]
    fn snow_grows_and_never_passes_the_cap() {
        let pile = snowed(400.0, 600.0);
        let middle = pile.height_at(200.0);
        assert!(middle > 10.0, "middle {middle}");
        assert!(pile.heights().iter().all(|&h| h <= 14.0 + 1e-3));
    }

    #[test]
    fn ends_hold_less_snow() {
        let pile = snowed(400.0, 600.0);
        let first = pile.heights()[0];
        let middle = pile.height_at(200.0);
        assert!(first < middle * 0.6, "first {first}, middle {middle}");
    }

    #[test]
    fn slopes_stay_gentle() {
        let pile = snowed(300.0, 120.0);
        let limit = MAX_SLOPE * pile.step() * 2.5;
        for pair in pile.heights().windows(2) {
            assert!((pair[0] - pair[1]).abs() <= limit, "{pair:?}");
        }
    }

    #[test]
    fn shaking_off_returns_the_snow_and_empties_the_pile() {
        let mut pile = snowed(120.0, 300.0);
        let chunks = pile.shake_off();
        assert!(pile.is_empty());
        assert!(!chunks.is_empty());
        assert!(
            chunks
                .iter()
                .all(|c| c.x > 0.0 && c.x < 120.0 && c.height > 0.0)
        );
        // chunks are ordered left to right and do not overlap
        for pair in chunks.windows(2) {
            assert!(pair[1].x - pair[0].x >= pair[0].width - 1e-3);
        }
    }

    #[test]
    fn corner_drop_follows_the_rounded_corner() {
        // flat part
        assert_eq!(corner_drop(50.0, 200.0, 30.0), 0.0);
        assert_eq!(corner_drop(30.0, 200.0, 30.0), 0.0);
        // the very edge is a full radius down, both sides alike
        assert!((corner_drop(0.0, 200.0, 30.0) - 30.0).abs() < 1e-3);
        assert!((corner_drop(200.0, 200.0, 30.0) - 30.0).abs() < 1e-3);
        assert!((corner_drop(10.0, 200.0, 30.0) - corner_drop(190.0, 200.0, 30.0)).abs() < 1e-3);
        // a circle: the drop grows faster toward the edge
        let (a, b) = (
            corner_drop(20.0, 200.0, 30.0),
            corner_drop(10.0, 200.0, 30.0),
        );
        assert!(a > 0.0 && b > a * 2.0, "{a} {b}");
        // square corners and a radius wider than half the surface
        assert_eq!(corner_drop(0.0, 200.0, 0.0), 0.0);
        assert!(corner_drop(0.0, 40.0, 100.0) <= 20.0 + 1e-3);
    }

    #[test]
    fn snow_thins_over_large_rounded_corners() {
        let mut pile = Pile::new(300.0, 1.0, 14.0, 35.0);
        let mut rng = Rng::new(3);
        for _ in 0..6000 {
            pile.grow(&mut rng, 0.1, 3.0, 0.8);
        }
        let middle = pile.height_at(150.0);
        // still thin half way along the corner arc, at most the cap at the edge
        assert!(
            pile.height_at(17.0) < middle * 0.8,
            "{} vs {middle}",
            pile.height_at(17.0)
        );
        assert!(pile.heights()[0] <= 14.0 * 0.3, "{}", pile.heights()[0]);
    }

    fn area(pile: &Pile) -> f32 {
        pile.heights().iter().sum::<f32>() * pile.step()
    }

    fn chunk_area(chunks: &[Chunk]) -> f32 {
        chunks.iter().map(|c| c.width * c.height).sum()
    }

    #[test]
    fn still_or_nudged_windows_keep_their_snow() {
        assert_eq!(shed_fraction(0.0, 0.0, 0.1), 0.0);
        assert_eq!(shed_fraction(30.0, 2000.0, 0.1), 0.0);
    }

    #[test]
    fn slow_drag_sheds_a_little_and_fast_shake_a_lot() {
        let slow = shed_fraction(300.0, 0.0, 1.0);
        let fast = shed_fraction(2500.0, 30_000.0, 1.0);
        assert!(slow > 0.0 && slow < 0.1, "slow {slow}");
        assert!(fast > 0.6, "fast {fast}");
        assert!(shed_fraction(1e6, 1e9, 10.0) <= 0.9);
        // twice as long, more shed
        assert!(shed_fraction(800.0, 0.0, 0.2) > shed_fraction(800.0, 0.0, 0.1));
    }

    #[test]
    fn blow_off_returns_what_it_takes() {
        let mut pile = snowed(300.0, 300.0);
        let before = area(&pile);
        let powder = pile.blow_off(0.3, 0.0);
        let after = area(&pile);
        assert!(((before - after) - chunk_area(&powder)).abs() < 1.0);
        assert!((before - after) / before > 0.25 && (before - after) / before < 0.35);
        assert!(pile.blow_off(0.0, 1.0).is_empty());
        // powder starts on top of the snow that stays
        for c in &powder {
            assert!((c.base - pile.height_at(c.x)).abs() < 1.5, "{c:?}");
        }
    }

    #[test]
    fn trailing_end_loses_more() {
        let mut pile = snowed(300.0, 300.0);
        let left_before: f32 = pile.heights()[..50].iter().sum();
        let right_before: f32 = pile.heights()[100..].iter().sum();
        // moving left: the right end trails
        pile.blow_off(0.3, 1.0);
        let left_lost = 1.0 - pile.heights()[..50].iter().sum::<f32>() / left_before;
        let right_lost = 1.0 - pile.heights()[100..].iter().sum::<f32>() / right_before;
        assert!(
            right_lost > left_lost * 3.0,
            "right {right_lost} left {left_lost}"
        );
    }

    #[test]
    fn sliding_moves_the_snow_and_spills_at_the_end() {
        let mut pile = Pile::new(200.0, 1.0, 14.0, 8.0);
        pile.add_lump(150.0, 30.0, 10.0);
        let center = |p: &Pile| {
            let total: f32 = p.heights().iter().sum();
            p.heights()
                .iter()
                .enumerate()
                .map(|(i, h)| (i as f32 + 0.5) * p.step() * h)
                .sum::<f32>()
                / total
        };
        let before_center = center(&pile);
        let before = area(&pile);
        let spilled = pile.slide(40.0);
        assert!(center(&pile) > before_center + 10.0);
        assert!(!spilled.is_empty() && spilled[0].x > 150.0);
        // nothing appears or disappears
        assert!((area(&pile) + chunk_area(&spilled) - before).abs() < 2.0);
        assert!(pile.slide(0.0).is_empty());
    }

    #[test]
    fn scooping_takes_snow_around_the_hand_only() {
        let mut pile = snowed(300.0, 300.0);
        let before = area(&pile);
        let far = pile.height_at(250.0);
        let taken = pile.scoop(100.0, 12.0, 6.0);
        assert!(taken > 0.0);
        assert!((before - area(&pile) - taken).abs() < 0.01);
        assert_eq!(pile.height_at(250.0), far);
        // can't take what isn't there
        let mut bare = Pile::new(300.0, 1.0, 14.0, 8.0);
        assert_eq!(bare.scoop(100.0, 12.0, 6.0), 0.0);
        assert_eq!(pile.scoop(100.0, 0.0, 6.0), 0.0);
    }

    #[test]
    fn the_plow_clears_behind_and_pushes_a_berm_ahead() {
        let mut pile = snowed(400.0, 300.0);
        let before = area(&pile);
        let spilled = pile.plow(150.0);
        assert!(spilled.is_none());
        assert!(pile.heights()[..75].iter().all(|&h| h == 0.0));
        // nothing lost, and the berm right ahead is higher than the snow further on
        assert!((area(&pile) - before).abs() < 1.0);
        assert!(pile.height_at(152.0) > pile.height_at(300.0));
    }

    #[test]
    fn driving_on_pushes_everything_off_the_end() {
        let mut pile = snowed(400.0, 300.0);
        let before = area(&pile);
        let mut fallen = 0.0;
        let mut blade = 0.0;
        while blade <= 410.0 {
            if let Some(chunk) = pile.plow(blade) {
                assert!(chunk.x > 390.0, "falls at the right end");
                fallen += chunk.width * chunk.height;
            }
            blade += 4.0;
        }
        assert!(pile.is_empty());
        assert!((fallen - before).abs() < 2.0, "fallen {fallen} of {before}");
        assert!(Pile::new(100.0, 1.0, 14.0, 8.0).plow(50.0).is_none());
    }

    #[test]
    fn bare_pile_sheds_nothing() {
        let mut pile = Pile::new(200.0, 1.0, 14.0, 8.0);
        assert!(pile.shake_off().is_empty());
    }

    #[test]
    fn narrower_surface_drops_the_cut_part() {
        let mut pile = snowed(300.0, 300.0);
        let fallen = pile.resize(200.0);
        assert!((pile.width() - 200.0).abs() < 2.0);
        assert!(!fallen.is_empty());
        assert!(fallen.iter().all(|c| c.x >= 200.0));
        // the new right end rounds off again
        let last = *pile.heights().last().unwrap();
        assert!(last < pile.height_at(100.0));
    }

    #[test]
    fn wider_surface_is_bare_where_it_grew() {
        let mut pile = snowed(100.0, 300.0);
        assert!(pile.resize(200.0).is_empty());
        assert_eq!(pile.height_at(190.0), 0.0);
    }

    #[test]
    fn deposit_adds_about_the_landed_area() {
        let mut pile = Pile::new(400.0, 1.0, 30.0, 8.0);
        pile.deposit(200.0, 40.0);
        let area: f32 = pile.heights().iter().sum::<f32>() * pile.step();
        assert!((area - 40.0).abs() < 8.0, "area {area}");
        assert!(pile.height_at(200.0) > 0.0);
        assert_eq!(pile.height_at(-5.0), 0.0);
        assert_eq!(pile.height_at(1000.0), 0.0);
    }
}
