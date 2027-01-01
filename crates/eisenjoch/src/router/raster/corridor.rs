//! The tile corridor a net routes in: per-tile congestion and the
//! Gupta-Sproull rasterized line between driver and sink.

use rustc_hash::FxHashSet;

const HISTORY_RETAIN: f32 = 0.5;

pub(super) struct CongestionMap {
    /// What one unit of history costs a search.
    pub(super) weight: f32,
    usage: Vec<f32>,
    history: Vec<f32>,
    width: i32,
    height: i32,
}

impl CongestionMap {
    pub(super) fn new(width: i32, height: i32, weight: f32) -> Self {
        let n = (width * height) as usize;
        Self {
            weight,
            usage: vec![0.0; n],
            history: vec![0.0; n],
            width,
            height,
        }
    }

    pub(super) fn reset_usage(&mut self) {
        self.usage.fill(0.0);
    }

    pub(super) fn add_usage(&mut self, tile: i32) {
        self.usage[tile as usize] += 1.0;
    }

    pub(super) fn update_history(&mut self) {
        for (history, usage) in self.history.iter_mut().zip(&self.usage) {
            *history = *history * HISTORY_RETAIN + (usage - 1.0).max(0.0);
        }
    }

    pub(super) fn penalty(&self, tile: i32) -> f32 {
        self.weight * self.history[tile as usize]
    }

    pub(super) fn max_usage(&self) -> f32 {
        self.usage.iter().copied().fold(0.0f32, f32::max)
    }

    pub(super) fn num_congested_tiles(&self) -> usize {
        self.usage.iter().filter(|&&u| u > 1.0).count()
    }

    fn tile_at(&self, (x, y): (i32, i32)) -> Option<i32> {
        let is_on_chip = (0..self.width).contains(&x) && (0..self.height).contains(&y);
        is_on_chip.then(|| y * self.width + x)
    }
}

/// Gupta-Sproull anti-aliased line from driver to sink, biased away from
/// congested tiles. Returns the ordered path and the corridor tile set, which
/// includes both minor-axis neighbours of every step to widen the beam.
pub(super) fn raster_corridor(
    from: (i32, i32),
    to: (i32, i32),
    congestion: &CongestionMap,
    filter_radius: f32,
) -> (Vec<(i32, i32)>, FxHashSet<i32>) {
    let mut path = vec![from];
    let mut corridor: FxHashSet<i32> = FxHashSet::default();
    if from == to {
        corridor.extend(congestion.tile_at(from));
        return (path, corridor);
    }

    let steep = (to.1 - from.1).abs() > (to.0 - from.0).abs();
    let transposed = |(x, y): (i32, i32)| if steep { (y, x) } else { (x, y) };
    let (mut major, mut minor) = transposed(from);
    let (end_major, end_minor) = transposed(to);
    let (step_major, step_minor) = (
        if end_major > major { 1 } else { -1 },
        if end_minor > minor { 1 } else { -1 },
    );
    let (run, rise) = ((end_major - major).abs(), (end_minor - minor).abs());

    let mut d = 2 * rise - run;
    let inv_denom = 1.0 / (2.0 * ((run * run + rise * rise) as f32).sqrt());
    let step_distance = 2.0 * run as f32 * inv_denom;
    let score = |major: i32, minor: i32, distance: f32| -> f32 {
        let Some(tile) = congestion.tile_at(transposed((major, minor))) else {
            return f32::NEG_INFINITY;
        };
        let coverage = (1.0 - distance / filter_radius).max(0.0);
        coverage - congestion.penalty(tile)
    };
    let mut widen = |major: i32, minors: [i32; 3]| {
        for minor in minors {
            if let Some(tile) = congestion.tile_at(transposed((major, minor))) {
                corridor.insert(tile);
            }
        }
    };

    widen(major, [minor, minor + 1, minor - 1]);
    for _ in 0..run {
        major += step_major;
        if d >= 0 {
            minor += step_minor;
            d -= 2 * run;
        }
        let distance = ((d + run) as f32 * inv_denom).abs();
        d += 2 * rise;

        let on_line = score(major, minor, distance);
        let ahead = score(major, minor + step_minor, step_distance - distance);
        let behind = score(major, minor - step_minor, step_distance + distance);
        let chosen = if on_line >= ahead && on_line >= behind {
            minor
        } else if ahead > behind {
            minor + step_minor
        } else {
            minor - step_minor
        };
        path.push(transposed((major, chosen)));
        widen(major, [minor, minor + step_minor, minor - step_minor]);
        minor = chosen;
    }
    path.push(to);
    path.dedup();
    corridor.extend(congestion.tile_at(to));
    (path, corridor)
}
