//! The falling flakes, grouped into a few depth layers. Each layer is one picture of its flakes
//! that scrolls down the screen forever (two copies stacked, so the loop has no seam) and sways
//! sideways as a whole. The compositor moves a handful of layers instead of hundreds of flakes:
//! with one visual and two animations per flake, the window manager (DWM) needed most of a CPU
//! core per frame while a screen recorder was capturing, and recordings dropped frames.

use super::{grain_dip, pile::Rng};

/// Depth layers: bigger flakes fall faster, so each layer holds flakes of similar speed.
pub const LAYERS: usize = 4;
/// Widest sideways sway of a layer, DIP; the pictures are this much wider on each side.
pub const MAX_SWAY_DIP: f32 = 24.0;

/// Fall speed of a flake of `size_dip`, before the random part (DIP/s).
const BASE_SPEED_DIP: f32 = 35.0;
const SPEED_PER_DIP: f32 = 16.0;
/// Random extra fall speed, DIP/s.
const SPEED_SPREAD_DIP: f32 = 20.0;

/// One flake in a layer picture, px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Flake {
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub opacity: f32,
}

/// A layer: its flakes and how it moves (px, px/s, s).
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub flakes: Vec<Flake>,
    pub speed: f32,
    pub sway: f32,
    pub sway_s: f32,
}

/// Scatters `count` flakes over a `width` x `height` px picture and sorts them into
/// [`LAYERS`] layers by fall speed. Sizes, opacities and speeds are the same as when every flake
/// fell on its own.
pub fn plan(count: usize, width: f32, height: f32, scale: f32, rng: &mut Rng) -> Vec<Layer> {
    let slowest = BASE_SPEED_DIP + SPEED_PER_DIP * grain_dip(0.0);
    let fastest = BASE_SPEED_DIP + SPEED_PER_DIP * grain_dip(1.0) + SPEED_SPREAD_DIP;
    let mut layers: Vec<(Vec<Flake>, f32)> = vec![(Vec::new(), 0.0); LAYERS];
    for _ in 0..count {
        let size_dip = grain_dip(rng.unit());
        let speed_dip =
            BASE_SPEED_DIP + SPEED_PER_DIP * size_dip + rng.range(0.0, SPEED_SPREAD_DIP);
        let index = (((speed_dip - slowest) / (fastest - slowest)) * LAYERS as f32)
            .floor()
            .clamp(0.0, (LAYERS - 1) as f32) as usize;
        let flake = Flake {
            x: rng.range(0.0, width),
            y: rng.range(0.0, height),
            size: size_dip * scale,
            opacity: (0.5 + 0.12 * size_dip).min(0.95),
        };
        layers[index].0.push(flake);
        layers[index].1 += speed_dip;
    }
    layers
        .into_iter()
        .enumerate()
        .map(|(i, (flakes, speed_sum))| {
            let speed_dip = if flakes.is_empty() {
                slowest + (fastest - slowest) * (i as f32 + 0.5) / LAYERS as f32
            } else {
                speed_sum / flakes.len() as f32
            };
            Layer {
                flakes,
                speed: speed_dip * scale,
                sway: rng.range(6.0, MAX_SWAY_DIP) * scale,
                sway_s: rng.range(2.5, 6.0),
            }
        })
        .collect()
}

/// Where a flake at `y` (radius `radius`) is drawn in a picture `tile` px tall that repeats
/// vertically: once, plus once more on the other side when it crosses the top or bottom edge.
pub fn copies(y: f32, radius: f32, tile: f32) -> Vec<f32> {
    let mut at = vec![y];
    if y - radius < 0.0 {
        at.push(y + tile);
    }
    if y + radius > tile {
        at.push(y - tile);
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flake_lands_in_a_layer() {
        let mut rng = Rng::new(7);
        let layers = plan(480, 2560.0, 1600.0, 1.5, &mut rng);
        assert_eq!(layers.len(), LAYERS);
        assert_eq!(layers.iter().map(|l| l.flakes.len()).sum::<usize>(), 480);
        for layer in &layers {
            for f in &layer.flakes {
                assert!((0.0..2560.0).contains(&f.x) && (0.0..1600.0).contains(&f.y));
                assert!(
                    f.size >= grain_dip(0.0) * 1.5 - 1e-3 && f.size <= grain_dip(1.0) * 1.5 + 1e-3
                );
                assert!(f.opacity > 0.5 && f.opacity <= 0.95);
            }
            assert!(layer.sway >= 6.0 * 1.5 && layer.sway <= MAX_SWAY_DIP * 1.5);
        }
    }

    #[test]
    fn deeper_layers_fall_faster() {
        let mut rng = Rng::new(11);
        let layers = plan(480, 2560.0, 1600.0, 1.0, &mut rng);
        for pair in layers.windows(2) {
            assert!(
                pair[0].speed < pair[1].speed,
                "{} !< {}",
                pair[0].speed,
                pair[1].speed
            );
        }
    }

    #[test]
    fn no_flakes_still_gives_moving_layers() {
        let mut rng = Rng::new(3);
        let layers = plan(0, 100.0, 100.0, 1.0, &mut rng);
        assert!(layers.iter().all(|l| l.flakes.is_empty() && l.speed > 0.0));
    }

    #[test]
    fn flakes_on_an_edge_wrap_around() {
        assert_eq!(copies(50.0, 3.0, 100.0), vec![50.0]);
        assert_eq!(copies(1.0, 3.0, 100.0), vec![1.0, 101.0]);
        assert_eq!(copies(99.0, 3.0, 100.0), vec![99.0, -1.0]);
    }
}
