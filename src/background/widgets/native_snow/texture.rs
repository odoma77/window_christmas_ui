//! The look of a snow pile beyond its outline, all made of grains the size of the falling
//! flakes ([`grain_dip`]): grains along the top (a bumpy crest), grains hanging over the edge
//! it rests on (a ragged bottom), grains inside it and a few glints. Placed once per pile from
//! a seed, along its width only: the drawing puts them at the snow's current height, so they
//! stay where they are while the snow grows (no flicker). Pure logic, in physical px.

use super::{grain_dip, pile::Rng};

/// A grain on the crest; the drawing shrinks it where the snow is thin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clump {
    pub x: f32,
    pub radius: f32,
}

/// A grain hanging over the edge under the snow; `sag` (0..1) is how far it hangs where the
/// snow is thick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drip {
    pub x: f32,
    pub radius: f32,
    pub sag: f32,
}

/// A grain inside the snow, `depth` from the top (0) to the bottom (1) of the snow there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grain {
    pub x: f32,
    pub depth: f32,
    pub radius: f32,
    /// Bright crystal (white) or a speck of shade (blue-grey).
    pub bright: bool,
}

/// A small four-pointed glint near the top of the snow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sparkle {
    pub x: f32,
    pub depth: f32,
    pub size: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Texture {
    pub clumps: Vec<Clump>,
    pub drips: Vec<Drip>,
    pub grains: Vec<Grain>,
    pub sparkles: Vec<Sparkle>,
}

impl Texture {
    /// Texture of a pile `width` px wide; `scale` turns DIP into px.
    pub fn new(width: f32, scale: f32, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let dip = |v: f32| v * scale;
        let mut texture = Self::default();
        if width <= 0.0 {
            return texture;
        }

        // a row of overlapping grains along the crest
        let mut radius = dip(grain_dip(rng.unit())) / 2.0;
        let mut x = rng.range(0.0, radius);
        while x < width {
            texture.clumps.push(Clump { x, radius });
            let next = dip(grain_dip(rng.unit())) / 2.0;
            x += (radius + next) * rng.range(0.55, 0.85);
            radius = next;
        }

        // and along the bottom edge, hanging by different amounts
        let mut radius = dip(grain_dip(rng.unit())) / 2.0;
        let mut x = rng.range(0.0, radius);
        while x < width {
            texture.drips.push(Drip {
                x,
                radius,
                sag: rng.unit(),
            });
            let next = dip(grain_dip(rng.unit())) / 2.0;
            x += (radius + next) * rng.range(0.6, 0.95);
            radius = next;
        }

        let grains = (width / dip(1.0) * 0.9) as usize;
        for _ in 0..grains {
            texture.grains.push(Grain {
                x: rng.range(0.0, width),
                depth: rng.range(0.2, 0.95),
                radius: dip(grain_dip(rng.unit())) / 2.0,
                // mostly bright crystals; a few faint specks of shade
                bright: rng.unit() < 0.7,
            });
        }

        let sparkles = (width / dip(55.0)).round() as usize;
        for _ in 0..sparkles {
            texture.sparkles.push(Sparkle {
                x: rng.range(0.0, width),
                depth: rng.range(0.08, 0.35),
                size: dip(rng.range(1.6, 2.6)),
            });
        }
        texture
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_grain_range(radius: f32, scale: f32) -> bool {
        let d = radius * 2.0 / scale;
        (grain_dip(0.0) - 1e-3..=grain_dip(1.0) + 1e-3).contains(&d)
    }

    #[test]
    fn same_seed_same_texture() {
        assert_eq!(Texture::new(400.0, 1.5, 9), Texture::new(400.0, 1.5, 9));
        assert_ne!(Texture::new(400.0, 1.5, 9), Texture::new(400.0, 1.5, 10));
    }

    #[test]
    fn everything_lies_on_the_pile() {
        let t = Texture::new(300.0, 1.5, 4);
        assert!(t.clumps.iter().all(|c| (0.0..300.0).contains(&c.x)));
        assert!(
            t.drips
                .iter()
                .all(|d| (0.0..300.0).contains(&d.x) && (0.0..1.0).contains(&d.sag))
        );
        assert!(
            t.grains
                .iter()
                .all(|g| (0.0..300.0).contains(&g.x) && (0.0..=1.0).contains(&g.depth))
        );
        assert!(
            t.sparkles
                .iter()
                .all(|s| (0.0..300.0).contains(&s.x) && s.depth < 0.5)
        );
    }

    #[test]
    fn grains_are_the_size_of_falling_flakes() {
        let scale = 1.5;
        let t = Texture::new(600.0, scale, 7);
        assert!(t.clumps.iter().all(|c| in_grain_range(c.radius, scale)));
        assert!(t.drips.iter().all(|d| in_grain_range(d.radius, scale)));
        assert!(t.grains.iter().all(|g| in_grain_range(g.radius, scale)));
    }

    #[test]
    fn crest_and_bottom_have_no_gaps() {
        let t = Texture::new(500.0, 1.0, 2);
        for pair in t.clumps.windows(2) {
            assert!(pair[1].x - pair[0].x < pair[0].radius + pair[1].radius);
        }
        for pair in t.drips.windows(2) {
            assert!(pair[1].x - pair[0].x < pair[0].radius + pair[1].radius);
        }
        assert!(t.clumps.last().unwrap().x > 495.0);
        assert!(t.drips.last().unwrap().x > 495.0);
    }

    #[test]
    fn wider_piles_get_more_detail_and_empty_ones_none() {
        let small = Texture::new(100.0, 1.0, 1);
        let big = Texture::new(1000.0, 1.0, 1);
        assert!(big.grains.len() > small.grains.len() * 5);
        assert!(big.sparkles.len() > small.sparkles.len());
        assert_eq!(Texture::new(0.0, 1.0, 1), Texture::default());
    }
}
