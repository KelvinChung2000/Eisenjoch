//! Sparse per-net region-minimum pyramid over a dist_cache row, used
//! by branch-and-bound to prune rectangles. Level `k` cell `(cx, cy)` holds the minimum over
//! `[2^k·cx, 2^k·(cx+1)) × [2^k·cy, 2^k·(cy+1))`; absent cells read as `INFINITY`.

use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap};

struct PyrLevel {
    width: i32,
    height: i32,
    /// `cy * width + cx` -> minimum label inside that cell.
    minima: FxHashMap<u32, f32>,
}

pub(super) struct RegionMinPyramid {
    /// The size of level 0, which is the labelled grid itself.
    grid: (i32, i32),
    /// `levels[k-1]` is pyramid level `k`.
    levels: Vec<PyrLevel>,
}

impl RegionMinPyramid {
    /// Highest level index, at least 1; that level is one cell covering the
    /// whole grid.
    pub(super) fn max_level(&self) -> i32 {
        self.levels.len() as i32
    }

    /// Cells per row and per column of `level`.
    pub(super) fn dims(&self, level: i32) -> (i32, i32) {
        if level == 0 {
            return self.grid;
        }
        let PyrLevel { width, height, .. } = self.levels[(level - 1) as usize];
        (width, height)
    }

    /// Minimum over the rectangle covered by pyramid cell `(level, cx, cy)`.
    /// Precondition: `level >= 1`.
    #[inline]
    pub(super) fn at(&self, level: i32, cx: i32, cy: i32) -> f32 {
        let level = &self.levels[(level - 1) as usize];
        debug_assert!((0..level.width).contains(&cx) && (0..level.height).contains(&cy));
        level
            .minima
            .get(&((cy * level.width + cx) as u32))
            .copied()
            .unwrap_or(f32::INFINITY)
    }

    /// Build from a sparse `node -> label` row; absent nodes are `INFINITY`.
    fn build(row: &FxHashMap<u32, f32>, width: i32, height: i32) -> Self {
        let mut levels = vec![halve(row, width, height)];
        while let Some(finest) = levels.last().filter(|l| l.width > 1 || l.height > 1) {
            let coarser = halve(&finest.minima, finest.width, finest.height);
            levels.push(coarser);
        }
        Self {
            grid: (width, height),
            levels,
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        const CONTROL_BYTE: usize = 1;
        let slots: usize = self.levels.iter().map(|l| l.minima.capacity()).sum();
        self.levels.capacity() * size_of::<PyrLevel>()
            + slots * (size_of::<(u32, f32)>() + CONTROL_BYTE)
    }
}

/// The level above a grid of `width` by `height` cells.
fn halve(finer: &FxHashMap<u32, f32>, width: i32, height: i32) -> PyrLevel {
    let half_width = (width + 1) / 2;
    let mut minima: FxHashMap<u32, _> =
        FxHashMap::with_capacity_and_hasher(finer.len(), FxBuildHasher);
    for (&idx, &label) in finer {
        let (x, y) = (idx as i32 % width, idx as i32 / width);
        let minimum = minima
            .entry(((y / 2) * half_width + x / 2) as u32)
            .or_insert(f32::INFINITY);
        *minimum = label.min(*minimum);
    }
    minima.shrink_to_fit();
    PyrLevel {
        width: half_width,
        height: (height + 1) / 2,
        minima,
    }
}

pub(super) fn build_all(
    rows: &[FxHashMap<u32, f32>],
    width: i32,
    height: i32,
) -> Vec<RegionMinPyramid> {
    rows.par_iter()
        .map(|row| RegionMinPyramid::build(row, width, height))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dense reference: the minimum over each level cell's clamped rectangle.
    fn dense_min(
        row: &FxHashMap<u32, f32>,
        width: i32,
        height: i32,
        level: i32,
        cx: i32,
        cy: i32,
    ) -> f32 {
        let s = 1 << level;
        let mut m = f32::INFINITY;
        for y in (cy * s)..((cy + 1) * s).min(height) {
            for x in (cx * s)..((cx + 1) * s).min(width) {
                if let Some(&v) = row.get(&((y * width + x) as u32)) {
                    m = m.min(v);
                }
            }
        }
        m
    }

    fn disc_row(width: i32, cx: i32, cy: i32, r: i32) -> FxHashMap<u32, f32> {
        let mut row: FxHashMap<u32, _> = FxHashMap::default();
        for y in (cy - r)..=(cy + r) {
            for x in (cx - r)..=(cx + r) {
                let d = (x - cx).abs() + (y - cy).abs();
                if d <= r && x >= 0 && y >= 0 {
                    row.insert((y * width + x) as u32, d as f32 + 0.5);
                }
            }
        }
        row
    }

    #[test]
    fn sparse_levels_match_dense_region_minimum() {
        let (w, h) = (37, 23);
        let mut row = disc_row(w, 5, 7, 4);
        row.extend(disc_row(w, 30, 18, 3));
        let pyr = RegionMinPyramid::build(&row, w, h);
        assert_eq!(pyr.dims(pyr.max_level()), (1, 1));
        for level in 1..=pyr.max_level() {
            let (level_w, level_h) = pyr.dims(level);
            for cy in 0..level_h {
                for cx in 0..level_w {
                    assert_eq!(
                        pyr.at(level, cx, cy),
                        dense_min(&row, w, h, level, cx, cy),
                        "level {level} cell ({cx},{cy})"
                    );
                }
            }
        }
    }

    #[test]
    fn single_tile_grid_still_has_one_level() {
        let row: FxHashMap<u32, f32> = [(0, 3.0)].into_iter().collect();
        let pyr = RegionMinPyramid::build(&row, 1, 1);
        assert_eq!(pyr.max_level(), 1);
        assert_eq!(pyr.at(1, 0, 0), 3.0);
    }

    /// A row holds only nodes near the net's pins, so its pyramid must cost
    /// the same on a 12x12 grid as on a 311x223 one.
    #[test]
    fn storage_does_not_scale_with_grid_size() {
        let small = RegionMinPyramid::build(&disc_row(12, 6, 6, 5), 12, 12);
        let large = RegionMinPyramid::build(&disc_row(311, 6, 6, 5), 311, 223);
        let extra_levels = large.levels.len() - small.levels.len();
        assert!(
            large.heap_bytes() <= small.heap_bytes() + extra_levels * 256,
            "{} B on 311x223 vs {} B on 12x12",
            large.heap_bytes(),
            small.heap_bytes()
        );
        let dense_pyramid = 311 * 223 * size_of::<f32>() / 3;
        assert!(large.heap_bytes() * 20 < dense_pyramid);
    }
}
