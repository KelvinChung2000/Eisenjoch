//! Per-cell-type tile positions and BEL capacities, shared by every placer that
//! snaps cells to compatible tiles or measures per-type overflow.

use crate::common::IdString;
use crate::context::Context;
use rustc_hash::{FxHashMap, FxHashSet};

#[inline]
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
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    *map.entry((x0, y0)).or_insert(0.0) += weight * w00;
    *map.entry((x1, y0)).or_insert(0.0) += weight * w10;
    *map.entry((x0, y1)).or_insert(0.0) += weight * w01;
    *map.entry((x1, y1)).or_insert(0.0) += weight * w11;
}

pub struct PinDemand<'a> {
    pub buckets: &'a [IdString],
    pub weights: &'a [f64],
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
    /// Summed over all active buckets.
    pub total_tile_pin_capacity: FxHashMap<(i32, i32), u32>,
}

impl TypeAwarePlacement {
    /// `x0`/`y0` is the virtual grid origin: `vx = loc.x - x0`.
    pub fn build(ctx: &Context, x0: i32, y0: i32) -> Self {
        let mut cell_types_present: FxHashSet<IdString> = FxHashSet::default();
        for (_cell_id, cell) in ctx.design.iter_alive_cells() {
            if cell.bel_strength.is_locked() {
                continue;
            }
            let bucket = ctx.resolve_bucket(cell.cell_type);
            cell_types_present.insert(bucket);
        }

        let mut valid_xs: FxHashMap<IdString, Vec<f64>> = FxHashMap::default();
        let mut valid_ys: FxHashMap<IdString, FxHashMap<i32, Vec<f64>>> = FxHashMap::default();
        let mut tile_capacity: FxHashMap<IdString, FxHashMap<(i32, i32), u32>> =
            FxHashMap::default();
        let mut tile_pin_capacity: FxHashMap<IdString, FxHashMap<(i32, i32), u32>> =
            FxHashMap::default();
        let mut total_tile_pin_capacity: FxHashMap<(i32, i32), u32> = FxHashMap::default();

        for &ct in &cell_types_present {
            let mut xs_set: FxHashSet<i32> = FxHashSet::default();
            let mut ys_per_x: FxHashMap<i32, FxHashSet<i32>> = FxHashMap::default();
            let cap_map = tile_capacity.entry(ct).or_default();
            let pin_cap_map = tile_pin_capacity.entry(ct).or_default();

            for bel in ctx.bels_for_bucket(ct) {
                let loc = bel.loc();
                let vx = loc.x - x0;
                let vy = loc.y - y0;
                xs_set.insert(vx);
                ys_per_x.entry(vx).or_default().insert(vy);
                *cap_map.entry((vx, vy)).or_insert(0) += 1;
                let bel_pin_count = ctx.chipdb().bel_info(bel.id()).pins.get().len() as u32;
                *pin_cap_map.entry((vx, vy)).or_insert(0) += bel_pin_count;
                *total_tile_pin_capacity.entry((vx, vy)).or_insert(0) += bel_pin_count;
            }

            let mut xs: Vec<f64> = xs_set.into_iter().map(|x| x as f64).collect();
            xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            valid_xs.insert(ct, xs);

            let mut ys_map: FxHashMap<i32, Vec<f64>> = FxHashMap::default();
            for (x, ys_set) in ys_per_x {
                let mut ys: Vec<f64> = ys_set.into_iter().map(|y| y as f64).collect();
                ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
                ys_map.insert(x, ys);
            }
            valid_ys.insert(ct, ys_map);
        }

        let n_types = cell_types_present.len();
        for ct in &cell_types_present {
            let n_pos = valid_xs.get(ct).map(|v| v.len()).unwrap_or(0);
            let n_bels: u32 = tile_capacity.get(ct).map(|m| m.values().sum()).unwrap_or(0);
            eprintln!(
                "  type {}: {} valid columns, {} total BELs",
                ctx.name_of(*ct),
                n_pos,
                n_bels,
            );
        }
        eprintln!("TypeAwarePlacement: {} cell types", n_types);

        Self {
            valid_xs,
            valid_ys,
            tile_capacity,
            tile_pin_capacity,
            total_tile_pin_capacity,
        }
    }

    pub fn snap_x(&self, bucket: IdString, x: f64) -> f64 {
        let xs = match self.valid_xs.get(&bucket) {
            Some(xs) if !xs.is_empty() => xs,
            _ => return x,
        };
        let idx = xs.partition_point(|&c| c < x);
        if idx == 0 {
            xs[0]
        } else if idx >= xs.len() {
            *xs.last().unwrap()
        } else {
            let left = xs[idx - 1];
            let right = xs[idx];
            if (x - left) <= (right - x) {
                left
            } else {
                right
            }
        }
    }

    pub fn snap_y(&self, bucket: IdString, snapped_x: i32, y: f64) -> f64 {
        let ys = match self.valid_ys.get(&bucket) {
            Some(ys_map) => match ys_map.get(&snapped_x) {
                Some(ys) if !ys.is_empty() => ys,
                _ => return y,
            },
            _ => return y,
        };
        let idx = ys.partition_point(|&c| c < y);
        if idx == 0 {
            ys[0]
        } else if idx >= ys.len() {
            *ys.last().unwrap()
        } else {
            let left = ys[idx - 1];
            let right = ys[idx];
            if (y - left) <= (right - y) {
                left
            } else {
                right
            }
        }
    }

    /// Per-bucket pin demand over compatible capacity, per tile. Returns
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

        // Bilinear scatter keeps the occupancy field continuous in pin position.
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
            let cap_map = match self.tile_pin_capacity.get(bucket) {
                Some(m) => m,
                None => continue,
            };
            for (&(tx, ty), &count) in tile_counts {
                let cap = cap_map.get(&(tx, ty)).copied().unwrap_or(0);
                if cap == 0 {
                    // Legalization snaps these cells to valid tiles; not overflow.
                    continue;
                }
                let ratio = count / cap as f64;
                max_overflow = max_overflow.max(ratio);
                if count > cap as f64 {
                    n_over += 1;
                    overflow_excess += ratio - 1.0;
                }
            }
        }

        (max_overflow, n_over, overflow_excess)
    }

    /// Pin demand over available pin capacity, per tile.
    pub fn compute_pin_utilization_map(
        &self,
        cell_weights: &[f64],
        cell_x: &[f64],
        cell_y: &[f64],
        grid_w: usize,
        grid_h: usize,
    ) -> FxHashMap<(i32, i32), f64> {
        let mut demand_per_tile: FxHashMap<(i32, i32), f64> = FxHashMap::default();
        for i in 0..cell_weights.len() {
            scatter_bilinear_tile(
                &mut demand_per_tile,
                cell_x[i],
                cell_y[i],
                cell_weights[i],
                grid_w,
                grid_h,
            );
        }

        let mut util = FxHashMap::default();
        for (tile, demand) in demand_per_tile {
            let cap = self
                .total_tile_pin_capacity
                .get(&tile)
                .copied()
                .unwrap_or(0) as f64;
            let ratio = if cap > 0.0 { demand / cap } else { demand };
            util.insert(tile, ratio);
        }
        util
    }

    /// Per coarse tile, the maximum (not average) per-bucket pin-demand /
    /// pin-capacity ratio of its physical tiles, so hotspots survive coarsening.
    pub fn compute_overflow_map_coarse(
        &self,
        demand: PinDemand<'_>,
        cell_x: &[f64],
        cell_y: &[f64],
        coarsen: usize,
        grid_w: usize,
        grid_h: usize,
    ) -> FxHashMap<(i32, i32), f64> {
        let PinDemand {
            buckets: cell_buckets,
            weights: cell_weights,
        } = demand;
        let coarsen = coarsen.max(1);
        let coarse_w = grid_w.div_ceil(coarsen) as i32;
        let coarse_h = grid_h.div_ceil(coarsen) as i32;

        let mut demand_per_bucket_tile: FxHashMap<IdString, FxHashMap<(i32, i32), f64>> =
            FxHashMap::default();
        for (i, &bucket) in cell_buckets.iter().enumerate() {
            scatter_bilinear_tile(
                demand_per_bucket_tile.entry(bucket).or_default(),
                cell_x[i],
                cell_y[i],
                cell_weights[i],
                grid_w,
                grid_h,
            );
        }

        let mut util = FxHashMap::default();
        let mut coarse_accum: FxHashMap<(i32, i32), (f64, f64)> = FxHashMap::default();
        for (bucket, tile_demands) in demand_per_bucket_tile {
            let Some(cap_map) = self.tile_pin_capacity.get(&bucket) else {
                continue;
            };
            for ((tx, ty), demand) in tile_demands {
                let cap = cap_map.get(&(tx, ty)).copied().unwrap_or(0) as f64;
                let ratio = if cap > 0.0 { demand / cap } else { demand };
                let cx = (tx / coarsen as i32).clamp(0, coarse_w - 1);
                let cy = (ty / coarsen as i32).clamp(0, coarse_h - 1);
                let entry = coarse_accum.entry((cx, cy)).or_insert((0.0, 0.0));
                entry.0 += ratio * ratio;
                entry.1 += 1.0;
            }
        }

        for (coord, (sum_sq, count)) in coarse_accum {
            util.insert(coord, (sum_sq / count.max(1.0)).sqrt());
        }

        util
    }

    /// Coarse aggregation dilutes occupancy by roughly the linear coarsening
    /// factor; re-inflate by `coarsen` to match the finer levels' scale.
    pub fn normalize_overflow_map_coarse(
        field: &FxHashMap<(i32, i32), f64>,
        coarsen: usize,
    ) -> FxHashMap<(i32, i32), f64> {
        let scale = coarsen.max(1) as f64;
        field.iter().map(|(&k, &v)| (k, v * scale)).collect()
    }

    /// Charges all occupancy, not only the excess over 1.0, so the term is
    /// visible before bins are overfull.
    pub fn overflow_energy_from_map(field: &FxHashMap<(i32, i32), f64>) -> f64 {
        field.values().map(|&u| u * u).sum()
    }
}
