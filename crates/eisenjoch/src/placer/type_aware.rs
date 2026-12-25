//! Per-cell-type tile positions and BEL capacities, shared by every placer that
//! snaps cells to compatible tiles or measures per-type overflow.

use crate::common::IdString;
use crate::context::Context;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeSet;

fn scatter_bilinear_tile(
    map: &mut FxHashMap<(i32, i32), f64>,
    x: f64,
    y: f64,
    weight: f64,
    grid_w: usize,
    grid_h: usize,
) {
    if weight <= 0.0 || grid_w == 0 || grid_h == 0 {
        return;
    }

    let x = x.clamp(0.0, grid_w.saturating_sub(1) as f64);
    let y = y.clamp(0.0, grid_h.saturating_sub(1) as f64);

    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let x1 = (x0 + 1).min(grid_w as i32 - 1);
    let y1 = (y0 + 1).min(grid_h as i32 - 1);
    let fx = x - f64::from(x0);
    let fy = y - f64::from(y0);

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    *map.entry((x0, y0)).or_insert(0.0) += weight * w00;
    *map.entry((x1, y0)).or_insert(0.0) += weight * w10;
    *map.entry((x0, y1)).or_insert(0.0) += weight * w01;
    *map.entry((x1, y1)).or_insert(0.0) += weight * w11;
}

/// The lower one wins a tie.
fn nearest(ascending: &[f64], value: f64) -> Option<f64> {
    let above = ascending.partition_point(|&candidate| candidate < value);
    let right = ascending.get(above).copied();
    let left = above.checked_sub(1).map(|below| ascending[below]);
    match (left, right) {
        (Some(left), Some(right)) if (value - left) > (right - value) => Some(right),
        (left, right) => left.or(right),
    }
}

pub struct TypeAwarePlacement {
    /// Per bucket, sorted valid x-coordinates.
    pub valid_xs: FxHashMap<IdString, Vec<f64>>,
    /// Per bucket and x-column, sorted valid y-coordinates.
    pub valid_ys: FxHashMap<IdString, FxHashMap<i32, Vec<f64>>>,
    /// Per bucket, compatible BELs per virtual tile.
    pub tile_capacity: FxHashMap<IdString, FxHashMap<(i32, i32), u32>>,
    /// Per bucket, compatible BEL pins per virtual tile.
    pub tile_pin_capacity: FxHashMap<IdString, FxHashMap<(i32, i32), u32>>,
}

impl TypeAwarePlacement {
    /// `x0`/`y0` is the virtual grid origin: `vx = loc.x - x0`.
    pub fn build(ctx: &Context, x0: i32, y0: i32) -> Self {
        let buckets: FxHashSet<IdString> = ctx
            .design
            .iter_alive_cells()
            .filter(|(_, cell)| !cell.bel_strength.is_locked())
            .map(|(_, cell)| ctx.resolve_bucket(cell.cell_type))
            .collect();

        let mut placement = Self {
            valid_xs: FxHashMap::default(),
            valid_ys: FxHashMap::default(),
            tile_capacity: FxHashMap::default(),
            tile_pin_capacity: FxHashMap::default(),
        };
        for &bucket in &buckets {
            let mut xs: BTreeSet<i32> = BTreeSet::new();
            let mut ys_of_x: FxHashMap<i32, BTreeSet<i32>> = FxHashMap::default();
            let capacity = placement.tile_capacity.entry(bucket).or_default();
            let pin_capacity = placement.tile_pin_capacity.entry(bucket).or_default();
            for bel in ctx.bels_for_bucket(bucket) {
                let loc = bel.loc();
                let (vx, vy) = (loc.x - x0, loc.y - y0);
                xs.insert(vx);
                ys_of_x.entry(vx).or_default().insert(vy);
                *capacity.entry((vx, vy)).or_insert(0) += 1;
                *pin_capacity.entry((vx, vy)).or_insert(0) +=
                    ctx.chipdb().bel_info(bel.id()).pins.get().len() as u32;
            }
            log::info!(
                "  type {}: {} valid columns, {} total BELs",
                ctx.name_of(bucket),
                xs.len(),
                capacity.values().sum::<u32>(),
            );

            let ascending = |set: BTreeSet<i32>| set.into_iter().map(f64::from).collect();
            placement.valid_xs.insert(bucket, ascending(xs));
            let ys = ys_of_x.into_iter().map(|(x, ys)| (x, ascending(ys)));
            placement.valid_ys.insert(bucket, ys.collect());
        }
        log::info!("TypeAwarePlacement: {} cell types", buckets.len());
        placement
    }

    /// The nearest column with a BEL of `bucket`, or `x` when there is none.
    pub(super) fn snap_x(&self, bucket: IdString, x: f64) -> f64 {
        self.valid_xs
            .get(&bucket)
            .and_then(|xs| nearest(xs, x))
            .unwrap_or(x)
    }

    /// The nearest row with a BEL of `bucket` in column `snapped_x`, or `y` when there
    /// is none.
    pub(super) fn snap_y(&self, bucket: IdString, snapped_x: i32, y: f64) -> f64 {
        self.valid_ys
            .get(&bucket)
            .and_then(|ys_of_x| ys_of_x.get(&snapped_x))
            .and_then(|ys| nearest(ys, y))
            .unwrap_or(y)
    }

    /// Per-bucket pin demand over compatible capacity, per tile, scattered bilinearly so
    /// that it stays continuous in pin position. A tile without capacity does not count,
    /// because legalization snaps its cells to valid tiles. Returns
    /// `(max_overflow_ratio, n_tiles_over_capacity, overflow_excess)`.
    pub fn compute_overflow(
        &self,
        cell_buckets: &[IdString],
        cell_weights: &[f64],
        cell_x: &[f64],
        cell_y: &[f64],
        grid_w: usize,
        grid_h: usize,
    ) -> (f64, usize, f64) {
        let mut max_overflow = 0.0f64;
        let mut n_over = 0usize;
        let mut overflow_excess = 0.0f64;

        let mut type_tile_count: FxHashMap<IdString, FxHashMap<(i32, i32), f64>> =
            FxHashMap::default();
        for (i, &bucket) in cell_buckets.iter().enumerate() {
            let weight = cell_weights.get(i).copied().unwrap_or(0.0);
            scatter_bilinear_tile(
                type_tile_count.entry(bucket).or_default(),
                cell_x[i],
                cell_y[i],
                weight,
                grid_w,
                grid_h,
            );
        }

        for (bucket, tile_counts) in &type_tile_count {
            let Some(cap_map) = self.tile_pin_capacity.get(bucket) else {
                continue;
            };
            for (tile, &count) in tile_counts {
                let cap = f64::from(cap_map.get(tile).copied().unwrap_or(0));
                if cap == 0.0 {
                    continue;
                }
                let ratio = count / cap;
                max_overflow = max_overflow.max(ratio);
                if count > cap {
                    n_over += 1;
                    overflow_excess += ratio - 1.0;
                }
            }
        }

        (max_overflow, n_over, overflow_excess)
    }
}
