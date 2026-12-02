//! The tile corridor a net routes in: per-tile congestion and the
//! Gupta-Sproull rasterized line between driver and sink.

use rustc_hash::FxHashSet;

// ---------------------------------------------------------------------------
// CongestionMap
// ---------------------------------------------------------------------------

pub(super) struct CongestionMap {
    usage: Vec<f32>,
    history: Vec<f32>,
    width: i32,
    height: i32,
}

impl CongestionMap {
    pub(super) fn new(width: i32, height: i32) -> Self {
        let n = (width * height) as usize;
        Self {
            usage: vec![0.0; n],
            history: vec![0.0; n],
            width,
            height,
        }
    }

    pub(super) fn reset_usage(&mut self) {
        self.usage.fill(0.0);
    }

    pub(super) fn add_usage(&mut self, tile: i32, amount: f32) {
        self.usage[tile as usize] += amount;
    }

    pub(super) fn update_history(&mut self) {
        for i in 0..self.usage.len() {
            let excess = self.usage[i] - 1.0;
            if excess > 0.0 {
                // Blend: keep 50% of old history + add new excess.
                self.history[i] = self.history[i] * 0.5 + excess;
            } else {
                // Decay history on non-congested tiles.
                self.history[i] *= 0.5;
            }
        }
    }

    pub(super) fn congestion_at(&self, tile: i32) -> f32 {
        // History only - usage is reset each pass.
        self.history[tile as usize]
    }

    pub(super) fn max_usage(&self) -> f32 {
        self.usage.iter().cloned().fold(0.0f32, f32::max)
    }

    pub(super) fn num_congested_tiles(&self) -> usize {
        self.usage.iter().filter(|&&u| u > 1.0).count()
    }
}

// ---------------------------------------------------------------------------
// Gupta-Sproull rasterizer
// ---------------------------------------------------------------------------

/// Build a set of tiles that form the routing corridor via Gupta-Sproull
/// anti-aliased line drawing. Returns a HashSet for O(1) corridor membership
/// testing, plus the ordered path for direction guidance.
pub(super) fn raster_corridor(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    cong: &CongestionMap,
    cong_weight: f32,
    filter_radius: f32,
) -> (Vec<(i32, i32)>, FxHashSet<i32>) {
    let chip_width = cong.width;
    let chip_height = cong.height;
    let mut path = Vec::new();
    let mut corridor = FxHashSet::default();

    if x0 == x1 && y0 == y1 {
        path.push((x0, y0));
        corridor.insert(y0 * chip_width + x0);
        return (path, corridor);
    }

    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let steep = dy > dx;

    let (mut px, mut py, end_x, _end_y, adx, ady) = if steep {
        (y0, x0, y1, x1, dy, dx)
    } else {
        (x0, y0, x1, y1, dx, dy)
    };

    let step_x: i32 = if end_x > px { 1 } else { -1 };
    let step_y: i32 = if _end_y > py { 1 } else { -1 };

    let mut d = 2 * ady - adx;
    let mut two_v_dx: i32;
    let inv_denom = 1.0 / (2.0 * ((adx * adx + ady * ady) as f32).sqrt());
    let two_dx_inv_denom = 2.0 * adx as f32 * inv_denom;

    let to_tile = |major: i32, minor: i32| -> (i32, i32) {
        if steep {
            (minor, major)
        } else {
            (major, minor)
        }
    };

    let tile_idx = |x: i32, y: i32| -> i32 { y * chip_width + x };

    let eval = |major: i32, minor: i32, dist: f32| -> f32 {
        let (cx, cy) = to_tile(major, minor);
        if cx < 0 || cx >= chip_width || cy < 0 || cy >= chip_height {
            return f32::NEG_INFINITY;
        }
        let coverage = (1.0 - dist / filter_radius).max(0.0);
        coverage - cong_weight * cong.congestion_at(tile_idx(cx, cy))
    };

    // Add all three candidate pixels to corridor (wider corridor for beam search).
    let mut add_pixel = |major: i32, minor: i32| {
        let (cx, cy) = to_tile(major, minor);
        if cx >= 0 && cx < chip_width && cy >= 0 && cy < chip_height {
            corridor.insert(tile_idx(cx, cy));
        }
    };

    // First pixel.
    let (fx, fy) = to_tile(px, py);
    path.push((fx, fy));
    add_pixel(px, py);
    add_pixel(px, py + 1);
    add_pixel(px, py - 1);

    for _ in 0..adx {
        px += step_x;
        if d >= 0 {
            py += step_y;
            d -= 2 * adx;
            two_v_dx = d + adx;
        } else {
            two_v_dx = d + adx;
        }
        d += 2 * ady;

        let dist_main = (two_v_dx as f32 * inv_denom).abs();
        let dist_plus = two_dx_inv_denom - dist_main;
        let dist_minus = two_dx_inv_denom + dist_main;

        let p_main = eval(px, py, dist_main);
        let p_plus = eval(px, py + step_y, dist_plus);
        let p_minus = eval(px, py - step_y, dist_minus);

        let chosen_minor = if p_main >= p_plus && p_main >= p_minus {
            py
        } else if p_plus > p_minus {
            py + step_y
        } else {
            py - step_y
        };

        let (cx, cy) = to_tile(px, chosen_minor);
        if let Some(&last) = path.last() {
            if last != (cx, cy) {
                path.push((cx, cy));
            }
        } else {
            path.push((cx, cy));
        }

        // Add all three candidates to the corridor for beam width.
        add_pixel(px, py);
        add_pixel(px, py + step_y);
        add_pixel(px, py - step_y);

        py = chosen_minor;
    }

    // Ensure endpoint.
    let (ex, ey) = to_tile(end_x, _end_y);
    if path.last() != Some(&(ex, ey)) {
        path.push((ex, ey));
    }
    corridor.insert(tile_idx(ex, ey));

    (path, corridor)
}
