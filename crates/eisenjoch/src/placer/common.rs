//! Shared helper functions used by multiple placer implementations.

use crate::chipdb::{BelId, WireId};
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::{CellId, NetId, PortType};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Policy for whether GND/VCC/clock nets should contribute to placement cost.
///
/// - Constants (GND, VCC) are skipped by default because they don't route through
///   general fabric: every slice has local switch-matrix tieoffs, so including
///   them creates phantom anchors.
/// - Clocks are included by default because they still occupy topology
///   (dedicated clock tree), though the modeling is imperfect.
///
/// Env flags (shared across placers):
/// - `EISENJOCH_INCLUDE_CONSTANTS=1`  → opt back in to GND/VCC in cost (debug / compat)
/// - `EISENJOCH_EXCLUDE_CLOCKS=1`     → drop clock-like nets from cost
/// - `EISENJOCH_OT_INCLUDE_CONSTANTS` and `EISENJOCH_OT_EXCLUDE_GLOBALS` kept as legacy
///   aliases to avoid breaking old invocations.
#[derive(Clone, Copy, Debug)]
pub struct NetFilter {
    pub skip_constants: bool,
    pub skip_clocks: bool,
}

impl NetFilter {
    pub fn from_env() -> Self {
        let include_const = std::env::var("EISENJOCH_INCLUDE_CONSTANTS").ok().as_deref()
            == Some("1")
            || std::env::var("EISENJOCH_OT_INCLUDE_CONSTANTS")
                .ok()
                .as_deref()
                == Some("1");
        let skip_clocks = std::env::var("EISENJOCH_EXCLUDE_CLOCKS").ok().as_deref() == Some("1")
            || std::env::var("EISENJOCH_OT_EXCLUDE_CLOCKS").ok().as_deref() == Some("1")
            || std::env::var("EISENJOCH_OT_EXCLUDE_GLOBALS")
                .ok()
                .as_deref()
                == Some("1");
        Self {
            skip_constants: !include_const,
            skip_clocks,
        }
    }

    /// Returns true if this net should be excluded from the placement cost
    /// and from HPWL reported for acceptance decisions.
    pub fn should_skip(&self, ctx: &Context, net_id: NetId) -> bool {
        let net_name = ctx.name_of(ctx.design.net(net_id).name);
        if self.skip_constants && (net_name == "$PACKER_GND_NET" || net_name == "$PACKER_VCC_NET") {
            return true;
        }
        if self.skip_clocks {
            let lower = net_name.to_ascii_lowercase();
            if lower.contains("clk") || lower.contains("clock") {
                return true;
            }
        }
        false
    }
}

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

/// Lock cells whose BELs only exist on boundary/IO tiles.
///
/// These cells (IOB, clock buffers, etc.) cannot benefit from the continuous
/// solve because their valid positions are sparse and fixed at the chip edge.
/// Locking them makes them fixed anchors in the Kirchhoff system, naturally
/// pulling connected logic toward the boundary via pressure gradients.
pub(crate) fn lock_boundary_cells(ctx: &mut Context) {
    // Collect all cell types present in the design.
    let mut cell_types: FxHashSet<crate::common::IdString> = FxHashSet::default();
    for (_id, cell) in ctx.design.iter_alive_cells() {
        cell_types.insert(cell.cell_type);
    }

    // For each cell type, check if its BELs are on CLB tiles (>= 4 BELs per tile).
    // Cell types with NO BELs on CLB tiles are boundary/IO types.
    let mut clb_cell_types: FxHashSet<crate::common::IdString> = FxHashSet::default();
    for &ct in &cell_types {
        let on_clb = ctx.bels_for_bucket(ct).any(|b| {
            let loc = b.loc();
            let tile = ctx.chipdb().tile_by_xy(loc.x, loc.y);
            ctx.chipdb().tile_type(tile).bels.len() >= 4
        });
        if on_clb {
            clb_cell_types.insert(ct);
        }
    }

    let mut locked_count = 0usize;
    let cell_ids: Vec<_> = ctx.design.iter_alive_cells().map(|(id, _)| id).collect();

    for cell_id in cell_ids {
        let cell = ctx.design.cell(cell_id);
        if cell.bel_strength.is_locked() {
            continue;
        }
        if clb_cell_types.contains(&cell.cell_type) {
            continue;
        }
        if cell.bel.is_some() {
            ctx.design.cell_mut(cell_id).bel_strength = PlaceStrength::Locked;
            locked_count += 1;
        }
    }

    if locked_count > 0 {
        eprintln!("Locked {} boundary/IO cells as fixed anchors", locked_count);
    }
}

/// Reassign boundary cells (IOB / clock buffers) to BELs near the centroid of
/// their connected non-boundary cells.
///
/// `initial_placement` shuffles boundary cells onto random BELs, which means
/// e.g. an IOB driver whose sinks live in the middle of the chip can land at
/// the bottom-edge IOB column purely by chance. Once `lock_boundary_cells`
/// freezes that assignment, the continuous solve cannot fix it. This pass
/// runs between the two: for each boundary cell, compute the centroid of its
/// connected non-boundary cells (using their current placements) and greedy-
/// reassign to the nearest available BEL of the same bucket. The locking step
/// then anchors a placement that already respects netlist topology.
pub(crate) fn centroid_place_boundary_cells(ctx: &mut Context) {
    centroid_place_boundary_cells_with_lookup(ctx, &|ctx, cid| {
        ctx.design.cell(cid).bel.map(|bel| {
            let loc = ctx.bel(bel).loc();
            (loc.x as f64, loc.y as f64)
        })
    });
}

pub(crate) type CellPositionLookup<'a> = dyn Fn(&Context, CellId) -> Option<(f64, f64)> + 'a;

/// Re-bind boundary cells (IOBs / clock buffers) to the BEL nearest the centroid
/// of their connected non-boundary cells, where each non-boundary cell's
/// position is supplied by `pos_lookup`.
///
/// `pos_lookup` returns `None` for cells whose position is unknown; those
/// cells contribute nothing to the centroid. The default wrapper
/// [`centroid_place_boundary_cells`] uses each cell's current BEL location.
pub(crate) fn centroid_place_boundary_cells_with_lookup(
    ctx: &mut Context,
    pos_lookup: &CellPositionLookup<'_>,
) {
    use std::cmp::Ordering;

    // 1. Classify cell types as CLB-resident (logic) vs boundary.
    let mut cell_types: FxHashSet<crate::common::IdString> = FxHashSet::default();
    for (_id, cell) in ctx.design.iter_alive_cells() {
        cell_types.insert(cell.cell_type);
    }
    let mut clb_cell_types: FxHashSet<crate::common::IdString> = FxHashSet::default();
    for &ct in &cell_types {
        let on_clb = ctx.bels_for_bucket(ct).any(|b| {
            let loc = b.loc();
            let tile = ctx.chipdb().tile_by_xy(loc.x, loc.y);
            ctx.chipdb().tile_type(tile).bels.len() >= 4
        });
        if on_clb {
            clb_cell_types.insert(ct);
        }
    }

    // 2. Compute target centroid for each boundary cell.
    let cell_ids: Vec<_> = ctx.design.iter_alive_cells().map(|(id, _)| id).collect();
    let mut targets: Vec<(CellId, f64, f64)> = Vec::new();
    for &cid in &cell_ids {
        let cell = ctx.design.cell(cid);
        if cell.bel_strength.is_locked() || cell.bel.is_none() {
            continue;
        }
        if clb_cell_types.contains(&cell.cell_type) {
            continue;
        }
        // Walk every port of this cell, find connected non-boundary cells via
        // their nets, accumulate position via the supplied lookup.
        let mut sx = 0.0_f64;
        let mut sy = 0.0_f64;
        let mut count = 0usize;
        let mut accumulate = |ctx: &Context, neighbor: CellId| {
            let nc = ctx.design.cell(neighbor);
            if !clb_cell_types.contains(&nc.cell_type) {
                return;
            }
            if let Some((x, y)) = pos_lookup(ctx, neighbor) {
                sx += x;
                sy += y;
                count += 1;
            }
        };
        for pdata in cell.ports().values() {
            let Some(net_id) = pdata.net() else { continue };
            let net = ctx.design.net(net_id);
            if let Some(drv) = net.driver() {
                if drv.cell != cid {
                    accumulate(ctx, drv.cell);
                }
            }
            for user in net.users().iter() {
                if user.cell == cid {
                    continue;
                }
                accumulate(ctx, user.cell);
            }
        }
        if count == 0 {
            continue;
        }
        targets.push((cid, sx / count as f64, sy / count as f64));
    }

    if targets.is_empty() {
        return;
    }

    // 3. Group targets by bucket (cells that share a BEL pool compete for
    //    BELs in the same pool). Process each bucket independently.
    let mut by_bucket: FxHashMap<crate::common::IdString, Vec<(CellId, f64, f64)>> =
        FxHashMap::default();
    for (cid, tx, ty) in targets {
        let cell_type = ctx.design.cell(cid).cell_type;
        let bucket = ctx.resolve_bucket(cell_type);
        by_bucket.entry(bucket).or_default().push((cid, tx, ty));
    }

    let mut moved = 0usize;
    for (bucket, mut group) in by_bucket {
        // Order: cells whose target is FAR from chip center first. They have
        // the strongest preference and should pick before the herd.
        let chip_cx = (ctx.chipdb().width() / 2) as f64;
        let chip_cy = (ctx.chipdb().height() / 2) as f64;
        group.sort_by(|a, b| {
            let da = (a.1 - chip_cx).abs() + (a.2 - chip_cy).abs();
            let db = (b.1 - chip_cx).abs() + (b.2 - chip_cy).abs();
            db.partial_cmp(&da).unwrap_or(Ordering::Equal)
        });

        // Snapshot current bel of each group member, then unbind so the BEL
        // pool reflects "fresh" availability from this group's perspective
        // (other cells already at non-bucket BELs stay claimed).
        let cur_bels: Vec<(CellId, BelId)> = group
            .iter()
            .filter_map(|&(cid, _, _)| ctx.design.cell(cid).bel.map(|b| (cid, b)))
            .collect();
        for &(_cid, bel) in &cur_bels {
            ctx.unbind_bel(bel);
        }

        // Build the candidate pool from all bucket BELs, filtering for
        // currently-available (no other cell occupying it).
        let pool: Vec<(BelId, i32, i32)> = ctx
            .bels_for_bucket(bucket)
            .filter(|b| b.is_available())
            .map(|b| {
                let loc = b.loc();
                (b.id(), loc.x, loc.y)
            })
            .collect();

        let mut available: Vec<bool> = vec![true; pool.len()];

        for &(cid, tx, ty) in &group {
            // Linear scan is fine: pool is ~1k entries per bucket on xc7.
            let mut best_idx: Option<usize> = None;
            let mut best_dist = i32::MAX;
            let tx_i = tx.round() as i32;
            let ty_i = ty.round() as i32;
            for (i, &(_, bx, by)) in pool.iter().enumerate() {
                if !available[i] {
                    continue;
                }
                let d = (bx - tx_i).abs() + (by - ty_i).abs();
                if d < best_dist {
                    best_dist = d;
                    best_idx = Some(i);
                }
            }
            let Some(idx) = best_idx else { continue };
            let bel = pool[idx].0;
            available[idx] = false;
            if !ctx.bind_bel(bel, cid, PlaceStrength::Placer) {
                // Fall back to the original bel if rebind fails — `bind_bel`
                // returns false on validity violations (e.g. cluster slot
                // mismatch). Restore from the snapshot.
                if let Some(&(_, orig_bel)) = cur_bels.iter().find(|&&(c, _)| c == cid) {
                    ctx.bind_bel(orig_bel, cid, PlaceStrength::Placer);
                }
                continue;
            }
            moved += 1;
        }

        // Any group cell that didn't get re-bound (failed bind) needs its
        // original BEL back, but only if still available. The fall-back path
        // above already handles the common case; this pass catches cells
        // whose original BEL was claimed by a sibling in the meantime.
        for &(cid, orig_bel) in &cur_bels {
            if ctx.design.cell(cid).bel.is_none() {
                ctx.bind_bel(orig_bel, cid, PlaceStrength::Placer);
            }
        }
    }

    if moved > 0 {
        eprintln!("Centroid-relocated {} boundary cells before locking", moved);
    }
}

use super::PlacerError;

/// Collect all live, placeable cell indices grouped by their cell type.
///
/// Returns a map from cell type IdString to the list of CellIdx values.
pub(crate) fn cells_by_type(ctx: &Context) -> FxHashMap<IdString, Vec<CellId>> {
    let mut map: FxHashMap<IdString, Vec<CellId>> = FxHashMap::default();
    for (cell_idx, cell) in ctx.design.iter_alive_cells() {
        map.entry(cell.cell_type).or_default().push(cell_idx);
    }
    map
}

/// Place all unplaced cells at random valid BELs.
///
/// Groups cells by type/bucket, collects available BELs of the matching bucket,
/// shuffles the BELs, and assigns cells sequentially.
/// Region-constrained cells are only placed on BELs within their region.
pub fn initial_placement(ctx: &mut Context) -> Result<(), PlacerError> {
    ctx.populate_bel_buckets();

    // Place region-constrained cells first, then unconstrained.
    let grouped = cells_by_type(ctx);

    for (&cell_type, cell_indices) in &grouped {
        let cell_type_name = ctx.name_of(cell_type).to_owned();

        // Separate unplaced cells into constrained and unconstrained.
        let mut constrained: Vec<(CellId, u32)> = Vec::new();
        let mut unconstrained: Vec<CellId> = Vec::new();
        for &ci in cell_indices {
            let cell = &ctx.design.cell(ci);
            if cell.bel.is_some() {
                continue; // already placed
            }
            if let Some(region_idx) = cell.region {
                constrained.push((ci, region_idx));
            } else {
                unconstrained.push(ci);
            }
        }

        // Place constrained cells first.
        for (ci, region_idx) in &constrained {
            let mut available: Vec<BelId> = ctx
                .bels_for_bucket_in_region(cell_type, *region_idx)
                .filter(|&b| ctx.bel(b).is_available())
                .collect();

            if available.is_empty() {
                let cell_name = ctx.cell(*ci).name_id();
                return Err(PlacerError::NoBelsAvailable(format!(
                    "{} in region (cell {})",
                    cell_type_name,
                    ctx.name_of(cell_name)
                )));
            }

            ctx.rng_mut().shuffle(&mut available);
            let bel = available[0];
            if !ctx.bind_bel(bel, *ci, PlaceStrength::Placer) {
                let cell_name = ctx.cell(*ci).name_id();
                return Err(PlacerError::InitialPlacementFailed(
                    ctx.name_of(cell_name).to_owned(),
                ));
            }
        }

        // Place unconstrained cells.
        if !unconstrained.is_empty() {
            if !ctx.has_bel_type(cell_type) {
                return Err(PlacerError::NoBelsAvailable(cell_type_name));
            }

            let mut available: Vec<BelId> = ctx
                .bels_for_bucket(cell_type)
                .filter(|b| b.is_available())
                .map(|b| b.id())
                .collect();

            ctx.rng_mut().shuffle(&mut available);

            if unconstrained.len() > available.len() {
                return Err(PlacerError::NoBelsAvailable(format!(
                    "{} (need {} BELs but only {} available)",
                    cell_type_name,
                    unconstrained.len(),
                    available.len()
                )));
            }

            for (i, &cell_idx) in unconstrained.iter().enumerate() {
                let bel = available[i];
                if !ctx.bind_bel(bel, cell_idx, PlaceStrength::Placer) {
                    let cell_name = ctx.cell(cell_idx).name_id();
                    return Err(PlacerError::InitialPlacementFailed(
                        ctx.name_of(cell_name).to_owned(),
                    ));
                }
            }
        }
    }

    Ok(())
}

/// Topological initial placement: bind every cell to a BEL whose location
/// reflects its position in the netlist DAG.
///
/// Single pass, single bind per cell:
///
/// 1. Place region-constrained cells via random shuffle within their region
///    (topo coords aren't region-aware, so this is required for correctness).
/// 2. Run [`init_positions_topological`] over every remaining unbound cell
///    (movable cluster roots + boundary cells alike). The Kahn-layered
///    barycenter sweep produces continuous (x, y) coordinates whose layout
///    is fully determined by the netlist structure.
/// 3. For each cell, snap to the nearest available BEL of its bucket and
///    bind. Cells whose target sits far from the chip centre claim BELs
///    first, so they don't get displaced by the herd. IOBs fall onto chip-
///    edge BELs naturally because their bucket only contains IO column BELs.
///
/// No random pre-binding for IOBs, no separate centroid-rebind: the topo
/// coords alone determine the BEL choice for every cell.
pub fn initial_placement_topological(ctx: &mut Context) -> Result<(), PlacerError> {
    ctx.populate_bel_buckets();

    // Stage 1: region-constrained cells (random within region).
    let grouped = cells_by_type(ctx);
    for (&cell_type, cell_indices) in &grouped {
        let cell_type_name = ctx.name_of(cell_type).to_owned();
        for &ci in cell_indices {
            let cell = ctx.design.cell(ci);
            if cell.bel.is_some() {
                continue;
            }
            let Some(region_idx) = cell.region else {
                continue;
            };
            let mut available: Vec<BelId> = ctx
                .bels_for_bucket_in_region(cell_type, region_idx)
                .filter(|&b| ctx.bel(b).is_available())
                .collect();
            if available.is_empty() {
                let cell_name = ctx.cell(ci).name_id();
                return Err(PlacerError::NoBelsAvailable(format!(
                    "{} in region (cell {})",
                    cell_type_name,
                    ctx.name_of(cell_name)
                )));
            }
            ctx.rng_mut().shuffle(&mut available);
            if !ctx.bind_bel(available[0], ci, PlaceStrength::Placer) {
                let cell_name = ctx.cell(ci).name_id();
                return Err(PlacerError::InitialPlacementFailed(
                    ctx.name_of(cell_name).to_owned(),
                ));
            }
        }
    }

    // Stage 2: collect unbound cluster roots / non-cluster cells.
    let mut idx_to_cell: Vec<CellId> = Vec::new();
    for (cell_idx, cell) in ctx.design.iter_alive_cells() {
        if cell.bel.is_some() {
            continue;
        }
        if let Some(root_id) = cell.cluster {
            if root_id != cell_idx {
                continue;
            }
        }
        idx_to_cell.push(cell_idx);
    }
    if idx_to_cell.is_empty() {
        return Ok(());
    }

    let mut cell_x = vec![0.0f64; idx_to_cell.len()];
    let mut cell_y = vec![0.0f64; idx_to_cell.len()];
    init_positions_topological(ctx, &idx_to_cell, &mut cell_x, &mut cell_y);

    // Stage 3: snap each cell to nearest available BEL of its bucket.
    snap_and_bind_cells_to_bels(ctx, &idx_to_cell, &cell_x, &cell_y)
}

/// For each cell in `idx_to_cell`, find the nearest available BEL of its
/// bucket and bind it there. Cells with targets far from the chip centre are
/// processed first so they aren't displaced by ones with central targets.
///
/// Nearest is Manhattan distance between tile coordinates, so every BEL in a
/// tile is equidistant from a given target and the search can proceed tile by
/// tile. Rings of increasing radius are scanned until one holds an available
/// BEL, which is the nearest by construction; ties inside that ring go to the
/// lowest pool index, reproducing what a linear scan with a strict `<` test
/// would have chosen.
fn snap_and_bind_cells_to_bels(
    ctx: &mut Context,
    idx_to_cell: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<(), PlacerError> {
    use std::cmp::Ordering;

    let chip_cx = (ctx.chipdb().width() / 2) as f64;
    let chip_cy = (ctx.chipdb().height() / 2) as f64;
    let grid_w = ctx.chipdb().width();
    let grid_h = ctx.chipdb().height();
    // A ring this wide has left the grid on every side, so failing to find a
    // BEL by then means the bucket is exhausted rather than merely distant.
    let max_radius = grid_w + grid_h;

    let mut by_bucket: FxHashMap<IdString, Vec<usize>> = FxHashMap::default();
    for (i, &cid) in idx_to_cell.iter().enumerate() {
        let cell_type = ctx.design.cell(cid).cell_type;
        let bucket = ctx.resolve_bucket(cell_type);
        by_bucket.entry(bucket).or_default().push(i);
    }

    for (bucket, mut indices) in by_bucket {
        indices.sort_by(|&a, &b| {
            let da = (cell_x[a] - chip_cx).abs() + (cell_y[a] - chip_cy).abs();
            let db = (cell_x[b] - chip_cx).abs() + (cell_y[b] - chip_cy).abs();
            db.partial_cmp(&da).unwrap_or(Ordering::Equal)
        });

        let pool: Vec<(BelId, i32, i32)> = ctx
            .bels_for_bucket(bucket)
            .filter(|b| b.is_available())
            .map(|b| {
                let loc = b.loc();
                (b.id(), loc.x, loc.y)
            })
            .collect();

        if indices.len() > pool.len() {
            let bucket_name = ctx.name_of(bucket).to_owned();
            return Err(PlacerError::NoBelsAvailable(format!(
                "{} (need {} BELs but only {} available)",
                bucket_name,
                indices.len(),
                pool.len(),
            )));
        }

        // Pool indices bucketed by tile, ascending within a tile because the
        // pool is walked in order. BELs outside the grid cannot be reached by
        // a ring scan, so they are rejected here rather than silently dropped.
        let mut tile_bels: Vec<Vec<u32>> = vec![Vec::new(); (grid_w * grid_h) as usize];
        for (i, &(_, bx, by)) in pool.iter().enumerate() {
            if bx < 0 || by < 0 || bx >= grid_w || by >= grid_h {
                let bucket_name = ctx.name_of(bucket).to_owned();
                return Err(PlacerError::NoBelsAvailable(format!(
                    "{bucket_name} BEL at ({bx}, {by}) lies outside the {grid_w}x{grid_h} grid"
                )));
            }
            tile_bels[(by * grid_w + bx) as usize].push(i as u32);
        }
        let mut available: Vec<bool> = vec![true; pool.len()];
        let mut tile_remaining: Vec<u32> = tile_bels.iter().map(|t| t.len() as u32).collect();

        for &ci in &indices {
            let cid = idx_to_cell[ci];
            let target_x = cell_x[ci].round() as i32;
            let target_y = cell_y[ci].round() as i32;

            // Lowest pool index among the available BELs of one tile.
            let best_in_tile = |tx: i32, ty: i32, avail: &[bool], rem: &[u32]| -> Option<u32> {
                if tx < 0 || ty < 0 || tx >= grid_w || ty >= grid_h {
                    return None;
                }
                let t = (ty * grid_w + tx) as usize;
                if rem[t] == 0 {
                    return None;
                }
                tile_bels[t].iter().copied().find(|&b| avail[b as usize])
            };

            let mut found: Option<u32> = None;
            for radius in 0..=max_radius {
                let mut best: Option<u32> = None;
                let consider = |tx: i32, ty: i32, best: &mut Option<u32>| {
                    if let Some(b) = best_in_tile(tx, ty, &available, &tile_remaining) {
                        if best.is_none_or(|cur| b < cur) {
                            *best = Some(b);
                        }
                    }
                };
                for dx in -radius..=radius {
                    let dy = radius - dx.abs();
                    consider(target_x + dx, target_y + dy, &mut best);
                    if dy != 0 {
                        consider(target_x + dx, target_y - dy, &mut best);
                    }
                }
                if best.is_some() {
                    found = best;
                    break;
                }
            }

            let Some(idx) = found else {
                let cell_name = ctx.cell(cid).name_id();
                return Err(PlacerError::InitialPlacementFailed(
                    ctx.name_of(cell_name).to_owned(),
                ));
            };
            let idx = idx as usize;
            available[idx] = false;
            let (_, bx, by) = pool[idx];
            tile_remaining[(by * grid_w + bx) as usize] -= 1;
            if !ctx.bind_bel(pool[idx].0, cid, PlaceStrength::Placer) {
                let cell_name = ctx.cell(cid).name_id();
                return Err(PlacerError::InitialPlacementFailed(
                    ctx.name_of(cell_name).to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Validate that all alive cells with region constraints are placed within their region.
pub(crate) fn validate_region_constraints(ctx: &Context) -> Result<(), PlacerError> {
    for (_cell_idx, cell) in ctx.design.iter_alive_cells() {
        if let (Some(region_idx), Some(bel)) = (cell.region, cell.bel) {
            let region = ctx.design.region(region_idx);
            let loc = ctx.bel(bel).loc();
            if !region.contains(loc.x, loc.y) {
                return Err(PlacerError::PlacementFailed(format!(
                    "Cell {} placed at ({},{}) violates region constraint",
                    ctx.name_of(cell.name),
                    loc.x,
                    loc.y,
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_arch_validity(ctx: &Context) -> Result<(), PlacerError> {
    let mut rejected = 0usize;
    let mut shown = Vec::new();
    for (_, cell) in ctx.design.iter_alive_cells() {
        let Some(bel) = cell.bel else { continue };
        if ctx.is_bel_location_valid(bel) {
            continue;
        }
        rejected += 1;
        if shown.len() < 8 {
            shown.push(format!(
                "{} on {}",
                ctx.name_of(cell.name),
                ctx.chipdb().bel_name(bel)
            ));
        }
    }
    if rejected == 0 {
        return Ok(());
    }
    Err(PlacerError::PlacementFailed(format!(
        "{rejected} cell(s) sit on a bel the arch rejects, first {}: {}",
        shown.len(),
        shown.join(", ")
    )))
}

/// Validate that all alive cells have been placed on a BEL.
pub(crate) fn validate_all_placed(ctx: &Context) -> Result<(), PlacerError> {
    for (cell_idx, cell) in ctx.design.iter_alive_cells() {
        if cell.bel.is_none() {
            return Err(PlacerError::PlacementFailed(format!(
                "Cell {} (index {}) is alive but has no BEL after placement",
                ctx.name_of(cell.name),
                cell_idx.slot()
            )));
        }
    }
    Ok(())
}

/// Collect movable (non-locked, cluster-root-only) cells for analytical placement.
///
/// Returns (cell_to_idx, idx_to_cell) where cell_to_idx maps CellId to solver index.
pub(crate) fn collect_movable_cells(ctx: &Context) -> (FxHashMap<CellId, usize>, Vec<CellId>) {
    let mut cell_to_idx = FxHashMap::default();
    let mut idx_to_cell = Vec::new();

    for (cell_idx, cell) in ctx.design.iter_alive_cells() {
        if cell.bel_strength.is_locked() {
            continue;
        }
        if let Some(root_id) = cell.cluster {
            if root_id != cell_idx {
                continue;
            }
        }
        let idx = idx_to_cell.len();
        cell_to_idx.insert(cell_idx, idx);
        idx_to_cell.push(cell_idx);
    }

    (cell_to_idx, idx_to_cell)
}

/// Initialize continuous positions from current BEL placements.
///
/// Cells without a BEL are placed at the grid center.
pub(crate) fn init_positions_from_bels(
    ctx: &Context,
    idx_to_cell: &[CellId],
    cell_x: &mut [f64],
    cell_y: &mut [f64],
) {
    let w = ctx.chipdb().width();
    let h = ctx.chipdb().height();

    for (i, &cell_id) in idx_to_cell.iter().enumerate() {
        let cell = ctx.design.cell(cell_id);
        if let Some(bel) = cell.bel {
            let loc = ctx.bel(bel).loc();
            cell_x[i] = loc.x as f64;
            cell_y[i] = loc.y as f64;
        } else {
            cell_x[i] = w as f64 / 2.0;
            cell_y[i] = h as f64 / 2.0;
        }
    }
}

/// Initialize continuous positions by dropping all movable cells at the centroid
/// of fixed/IO anchor pins, with small deterministic jitter to break symmetry.
///
/// This creates a compact initial placement suitable for force-directed or
/// pressure-based placers that spread cells outward from a dense cluster.
/// Falls back to the grid center if no fixed cells exist.
pub(crate) fn init_positions_center_drop(
    ctx: &Context,
    idx_to_cell: &[CellId],
    cell_x: &mut [f64],
    cell_y: &mut [f64],
) {
    let w = ctx.chipdb().width();
    let h = ctx.chipdb().height();

    // Compute centroid of all locked/fixed cells.
    let mut cx_sum = 0.0f64;
    let mut cy_sum = 0.0f64;
    let mut n_fixed = 0usize;
    for (_cell_id, cell) in ctx.design.iter_alive_cells() {
        if !cell.bel_strength.is_locked() {
            continue;
        }
        if let Some(bel) = cell.bel {
            let loc = ctx.bel(bel).loc();
            cx_sum += loc.x as f64;
            cy_sum += loc.y as f64;
            n_fixed += 1;
        }
    }

    let (center_x, center_y) = if n_fixed > 0 {
        (cx_sum / n_fixed as f64, cy_sum / n_fixed as f64)
    } else {
        (w as f64 / 2.0, h as f64 / 2.0)
    };

    // Place all movable cells at centroid with small deterministic jitter.
    let n = idx_to_cell.len();
    for i in 0..n {
        let hash_x = ((i as u64).wrapping_mul(2654435761)) as f64 / u64::MAX as f64;
        let hash_y = ((i as u64 + 1).wrapping_mul(2246822519)) as f64 / u64::MAX as f64;
        cell_x[i] = center_x + (hash_x - 0.5) * 2.0;
        cell_y[i] = center_y + (hash_y - 0.5) * 2.0;
    }

    // Clamp to grid bounds.
    let max_x = (w - 1) as f64;
    let max_y = (h - 1) as f64;
    clamp_positions(cell_x, cell_y, max_x, max_y);

    eprintln!(
        "  center-drop init: centroid=({:.1},{:.1}), n_fixed={}, n_movable={}",
        center_x, center_y, n_fixed, n,
    );
}

/// Sugiyama-style topological layout for movable cells.
///
/// Builds a directed graph from net driver→user pairs, weighted by 1/fanout to
/// dampen high-fanout nets. Cluster children resolve to their root for the graph.
/// Pipeline:
///   1. Cycle removal: iterative DFS marks back-edges (kept out of the DAG).
///   2. Longest-path layering via Kahn's algorithm on the DAG.
///   3. Map layer index → physical X linearly across grid width.
///   4. Barycenter sweeps (forward+backward) reorder Y within each layer.
///   5. Blend X with anchor mean from connected fixed cells.
///
/// Output is fully deterministic — no RNG, no seed dependence. Purely
/// topology-driven; chipdb constraints are ignored (downstream legalization
/// snaps cells to legal BELs).
///
/// Nets with fanout > 32 (clock, reset, broadcast) are skipped to avoid
/// dominating the layout.
pub fn init_positions_topological(
    ctx: &Context,
    idx_to_cell: &[CellId],
    cell_x: &mut [f64],
    cell_y: &mut [f64],
) {
    use std::collections::VecDeque;

    let n = idx_to_cell.len();
    if n == 0 {
        return;
    }

    let cell_to_idx: FxHashMap<CellId, usize> = idx_to_cell
        .iter()
        .enumerate()
        .map(|(i, &c)| (c, i))
        .collect();

    let w = ctx.chipdb().width() as f64;
    let h = ctx.chipdb().height() as f64;

    enum Endpoint {
        Movable(usize),
        Fixed(f64, f64),
        None,
    }

    let resolve = |cid: CellId| -> Endpoint {
        let cell = ctx.design.cell(cid);
        let effective = match cell.cluster {
            Some(root) if root != cid => root,
            _ => cid,
        };
        if let Some(&idx) = cell_to_idx.get(&effective) {
            return Endpoint::Movable(idx);
        }
        let eff_cell = ctx.design.cell(effective);
        if let Some(bel) = eff_cell.bel {
            let loc = ctx.bel(bel).loc();
            return Endpoint::Fixed(loc.x as f64, loc.y as f64);
        }
        if let Some(bel) = cell.bel {
            let loc = ctx.bel(bel).loc();
            return Endpoint::Fixed(loc.x as f64, loc.y as f64);
        }
        Endpoint::None
    };

    let mut edges: Vec<(usize, usize, f64)> = Vec::new();
    let mut anchor_sum_x = vec![0.0f64; n];
    let mut anchor_sum_y = vec![0.0f64; n];
    let mut anchor_w = vec![0.0f64; n];

    const FANOUT_CAP: usize = 32;
    for (_net_id, net) in ctx.design.iter_alive_nets() {
        let users = net.users();
        let fanout = users.len();
        if fanout == 0 || fanout > FANOUT_CAP {
            continue;
        }
        let weight = 1.0 / fanout as f64;
        let Some(driver_pin) = net.driver() else {
            continue;
        };
        let driver_ep = resolve(driver_pin.cell);

        for u in users.iter() {
            if !u.is_valid() {
                continue;
            }
            let user_ep = resolve(u.cell);
            match (&driver_ep, &user_ep) {
                (Endpoint::Movable(di), Endpoint::Movable(ui)) if di != ui => {
                    edges.push((*di, *ui, weight));
                }
                (Endpoint::Movable(di), Endpoint::Fixed(fx, fy)) => {
                    anchor_sum_x[*di] += weight * fx;
                    anchor_sum_y[*di] += weight * fy;
                    anchor_w[*di] += weight;
                }
                (Endpoint::Fixed(fx, fy), Endpoint::Movable(ui)) => {
                    anchor_sum_x[*ui] += weight * fx;
                    anchor_sum_y[*ui] += weight * fy;
                    anchor_w[*ui] += weight;
                }
                _ => {}
            }
        }
    }

    let mut adj_out: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut adj_in: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (e_idx, &(di, ui, _)) in edges.iter().enumerate() {
        adj_out[di].push(e_idx);
        adj_in[ui].push(e_idx);
    }

    let mut visited = vec![false; n];
    let mut on_stack = vec![false; n];
    let mut back_edge = vec![false; edges.len()];
    let mut dfs_stack: Vec<(usize, usize)> = Vec::new();
    for start in 0..n {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        on_stack[start] = true;
        dfs_stack.push((start, 0));
        while let Some(&(v, i)) = dfs_stack.last() {
            if i < adj_out[v].len() {
                let e_idx = adj_out[v][i];
                let (_, u, _) = edges[e_idx];
                dfs_stack.last_mut().unwrap().1 += 1;
                if on_stack[u] {
                    back_edge[e_idx] = true;
                } else if !visited[u] {
                    visited[u] = true;
                    on_stack[u] = true;
                    dfs_stack.push((u, 0));
                }
            } else {
                on_stack[v] = false;
                dfs_stack.pop();
            }
        }
    }

    let mut in_deg = vec![0usize; n];
    for (e_idx, &(_, ui, _)) in edges.iter().enumerate() {
        if !back_edge[e_idx] {
            in_deg[ui] += 1;
        }
    }
    let mut queue: VecDeque<usize> = (0..n).filter(|&v| in_deg[v] == 0).collect();
    let mut layer = vec![0usize; n];
    while let Some(v) = queue.pop_front() {
        for &e_idx in &adj_out[v] {
            if back_edge[e_idx] {
                continue;
            }
            let (_, u, _) = edges[e_idx];
            if layer[u] < layer[v] + 1 {
                layer[u] = layer[v] + 1;
            }
            in_deg[u] -= 1;
            if in_deg[u] == 0 {
                queue.push_back(u);
            }
        }
    }
    let max_layer = layer.iter().copied().max().unwrap_or(0);

    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_layer + 1];
    for v in 0..n {
        layers[layer[v]].push(v);
    }

    let mut pos_x = vec![0.0; n];
    let mut pos_y = vec![0.0; n];
    let denom_layers = (max_layer + 1) as f64;
    let max_x = (w - 1.0).max(0.0);
    let max_y = (h - 1.0).max(0.0);
    for (li, cells) in layers.iter().enumerate() {
        let x = (li as f64 + 0.5) * max_x / denom_layers;
        let m = cells.len().max(1) as f64;
        for (rank, &v) in cells.iter().enumerate() {
            pos_x[v] = x;
            pos_y[v] = (rank as f64 + 0.5) * max_y / m;
        }
    }

    const SWEEPS: usize = 6;
    for _ in 0..SWEEPS {
        for layer_cells in &layers[1..] {
            let mut new_y: Vec<(usize, f64)> = layer_cells
                .iter()
                .map(|&v| {
                    let mut s = anchor_sum_y[v];
                    let mut wsum = anchor_w[v];
                    for &e_idx in &adj_in[v] {
                        if back_edge[e_idx] {
                            continue;
                        }
                        let (di, _, ew) = edges[e_idx];
                        s += ew * pos_y[di];
                        wsum += ew;
                    }
                    let y = if wsum > 0.0 { s / wsum } else { pos_y[v] };
                    (v, y)
                })
                .collect();
            new_y.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            let m = new_y.len().max(1) as f64;
            for (rank, &(v, _)) in new_y.iter().enumerate() {
                pos_y[v] = (rank as f64 + 0.5) * max_y / m;
            }
        }
        for li in (0..max_layer).rev() {
            let mut new_y: Vec<(usize, f64)> = layers[li]
                .iter()
                .map(|&v| {
                    let mut s = anchor_sum_y[v];
                    let mut wsum = anchor_w[v];
                    for &e_idx in &adj_out[v] {
                        if back_edge[e_idx] {
                            continue;
                        }
                        let (_, ui, ew) = edges[e_idx];
                        s += ew * pos_y[ui];
                        wsum += ew;
                    }
                    let y = if wsum > 0.0 { s / wsum } else { pos_y[v] };
                    (v, y)
                })
                .collect();
            new_y.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            let m = new_y.len().max(1) as f64;
            for (rank, &(v, _)) in new_y.iter().enumerate() {
                pos_y[v] = (rank as f64 + 0.5) * max_y / m;
            }
        }
    }

    // Blend layer-X with anchor-X mean. Layer-X has weight 1, anchor-X has
    // weight equal to its summed edge weights — cells with strong fixed
    // connections move toward IOs; unanchored cells stay on the layer line.
    for v in 0..n {
        if anchor_w[v] > 0.0 {
            pos_x[v] = (pos_x[v] + anchor_sum_x[v]) / (1.0 + anchor_w[v]);
        }
    }

    // Density-driven compression: shrink the layout around its centroid until
    // occupied tile count hits the target ratio. EISENJOCH_OT_TOPO_DENSITY is the
    // fraction of per-tile capacity to fill (default 0.6 = 60% of 8 BEL slots
    // per SLICE = ~4.8 cells/tile mean). Without this, the natural layered
    // layout spans the full chip and ends up at ~1.2 cells/tile, leaving DCD
    // stuck in a low-density local minimum.
    let target_density = crate::env::var::<f64>("EISENJOCH_OT_TOPO_DENSITY").unwrap_or(0.6);
    if target_density > 0.0 && target_density < 1.0 && n >= 2 {
        const CAP_PER_TILE: f64 = 8.0;
        let target_tiles = (n as f64 / (target_density * CAP_PER_TILE)).max(1.0);
        let cx: f64 = pos_x.iter().sum::<f64>() / n as f64;
        let cy: f64 = pos_y.iter().sum::<f64>() / n as f64;
        let orig_x = pos_x.clone();
        let orig_y = pos_y.clone();
        let mut scale = 1.0_f64;
        let mut final_tiles = 0usize;
        // Bidirectional: shrink if too sparse vs target, expand if too dense.
        // Without expansion the legalizer must spread tightly-packed init
        // layouts up to ~60 tiles per cell, blowing up post-legal HPWL ~200x.
        for _ in 0..120 {
            let mut occupied: FxHashSet<(i32, i32)> = FxHashSet::default();
            for v in 0..n {
                let nx = cx + (orig_x[v] - cx) * scale;
                let ny = cy + (orig_y[v] - cy) * scale;
                occupied.insert((nx.round() as i32, ny.round() as i32));
            }
            final_tiles = occupied.len();
            let ratio = final_tiles as f64 / target_tiles;
            if (0.95..=1.05).contains(&ratio) {
                break;
            }
            if ratio > 1.0 {
                scale *= 0.92;
            } else {
                scale *= 1.08;
            }
        }
        for v in 0..n {
            pos_x[v] = cx + (orig_x[v] - cx) * scale;
            pos_y[v] = cy + (orig_y[v] - cy) * scale;
        }
        eprintln!(
            "  topological compress: density={:.2} target_tiles={:.0} final_tiles={} scale={:.3} center=({:.1},{:.1})",
            target_density, target_tiles, final_tiles, scale, cx, cy
        );
    }

    for v in 0..n {
        cell_x[v] = pos_x[v].clamp(0.0, max_x);
        cell_y[v] = pos_y[v].clamp(0.0, max_y);
    }

    eprintln!(
        "  topological init: n_movable={}, n_edges={}, max_layer={}, back_edges={}, n_anchored={}",
        n,
        edges.len(),
        max_layer,
        back_edge.iter().filter(|&&b| b).count(),
        anchor_w.iter().filter(|&&w| w > 0.0).count(),
    );
}

#[derive(Clone, Copy)]
pub(crate) struct SolverCellPositions<'a> {
    pub cell_to_idx: &'a FxHashMap<CellId, usize>,
    pub cell_x: &'a [f64],
    pub cell_y: &'a [f64],
}

/// Compute WA wirelength gradient for all nets, accumulating into grad_x/grad_y.
///
/// Same pattern as `add_wirelength_gradient` but uses WA instead of LSE.
/// Accepts optional net weights for timing-driven placement.
pub(crate) fn add_wa_wirelength_gradient(
    ctx: &Context,
    positions: &SolverCellPositions<'_>,
    wl_coeff: f64,
    grad_x: &mut [f64],
    grad_y: &mut [f64],
    net_weights: Option<&FxHashMap<crate::netlist::NetId, f64>>,
) {
    use crate::solver::wa;

    let mut pin_xs = Vec::new();
    let mut pin_ys = Vec::new();
    let mut pin_indices = Vec::new();
    let mut net_grad_x = Vec::new();
    let mut net_grad_y = Vec::new();

    for (net_id, net) in ctx.design.iter_alive_nets() {
        pin_xs.clear();
        pin_ys.clear();
        pin_indices.clear();

        if let Some(driver_pin) = net.driver() {
            collect_pin_position_xy(
                ctx,
                positions,
                driver_pin.cell,
                &mut pin_xs,
                &mut pin_ys,
                &mut pin_indices,
            );
        }

        for user in net.users().iter() {
            collect_pin_position_xy(
                ctx,
                positions,
                user.cell,
                &mut pin_xs,
                &mut pin_ys,
                &mut pin_indices,
            );
        }

        if pin_xs.len() < 2 {
            continue;
        }

        let net_weight = net_weights
            .and_then(|w| w.get(&net_id))
            .copied()
            .unwrap_or(1.0);

        net_grad_x.clear();
        net_grad_x.resize(pin_xs.len(), 0.0);
        net_grad_y.clear();
        net_grad_y.resize(pin_ys.len(), 0.0);
        wa::wa_axis_grad(&pin_xs, wl_coeff, &mut net_grad_x);
        wa::wa_axis_grad(&pin_ys, wl_coeff, &mut net_grad_y);

        for (k, &solver_idx) in pin_indices.iter().enumerate() {
            if solver_idx != usize::MAX {
                grad_x[solver_idx] += net_weight * net_grad_x[k];
                grad_y[solver_idx] += net_weight * net_grad_y[k];
            }
        }
    }
}

/// Collect position of a single pin for WA gradient computation (separate x/y arrays).
fn collect_pin_position_xy(
    ctx: &Context,
    positions: &SolverCellPositions<'_>,
    cell_id: CellId,
    xs: &mut Vec<f64>,
    ys: &mut Vec<f64>,
    indices: &mut Vec<usize>,
) {
    let SolverCellPositions {
        cell_to_idx,
        cell_x,
        cell_y,
    } = *positions;
    if let Some(&idx) = cell_to_idx.get(&cell_id) {
        xs.push(cell_x[idx]);
        ys.push(cell_y[idx]);
        indices.push(idx);
    } else {
        let cell = ctx.design.cell(cell_id);
        if let Some(bel) = cell.bel {
            let loc = ctx.bel(bel).loc();
            xs.push(loc.x as f64);
            ys.push(loc.y as f64);
            indices.push(usize::MAX);
        }
    }
}

/// Compute per-cell pin weights for the WA preconditioner.
///
/// For each movable cell (by solver index), accumulates the sum of `1 / net_degree`
/// over every net the cell connects to. This measures how "connected" a cell is:
/// cells on many low-fanout nets get higher weights than cells on a few high-fanout nets.
pub(crate) fn compute_pin_weights(
    ctx: &Context,
    cell_to_idx: &FxHashMap<CellId, usize>,
    n: usize,
) -> Vec<f64> {
    let mut weights = vec![0.0; n];
    for (_, net) in ctx.design.iter_alive_nets() {
        let driver = net.driver();
        let users = net.users();
        let degree = driver.is_some() as usize + users.len();
        if degree < 2 {
            continue;
        }
        let w = 1.0 / degree as f64;
        if let Some(dp) = driver {
            if let Some(&idx) = cell_to_idx.get(&dp.cell) {
                weights[idx] += w;
            }
        }
        for user in users {
            if let Some(&idx) = cell_to_idx.get(&user.cell) {
                weights[idx] += w;
            }
        }
    }
    weights
}

/// Clamp positions to grid bounds.
pub(crate) fn clamp_positions(cell_x: &mut [f64], cell_y: &mut [f64], max_x: f64, max_y: f64) {
    for i in 0..cell_x.len() {
        cell_x[i] = cell_x[i].clamp(0.0, max_x);
        cell_y[i] = cell_y[i].clamp(0.0, max_y);
    }
}

/// Compute the L2 norm of a 2D gradient vector (grad_x, grad_y).
pub(crate) fn gradient_norm(grad_x: &[f64], grad_y: &[f64]) -> f64 {
    grad_x
        .iter()
        .chain(grad_y.iter())
        .map(|g| g * g)
        .sum::<f64>()
        .sqrt()
}

#[allow(dead_code)]
/// Minimum step size for Lipschitz-based step size estimation.
const LIPSCHITZ_STEP_MIN: f64 = 1e-2;
#[allow(dead_code)]
/// Maximum step size for Lipschitz-based step size estimation.
const LIPSCHITZ_STEP_MAX: f64 = 0.2;

/// Shared state for the FISTA/Nesterov optimization loop.
///
/// Encapsulates Lipschitz step size estimation, previous gradient tracking,
/// and best-position snapshot for divergence recovery.
pub(crate) struct NesterovLoopState {
    /// Previous gradient (for Lipschitz step estimation).
    pub prev_grad_x: Vec<f64>,
    /// Previous gradient (for Lipschitz step estimation).
    pub prev_grad_y: Vec<f64>,
    /// Best metric seen during legalization.
    pub best_metric: f64,
    /// Iteration at which best_metric was last updated.
    pub best_iter: usize,
    /// Cell x positions at the best metric.
    pub best_positions_x: Vec<f64>,
    /// Cell y positions at the best metric.
    pub best_positions_y: Vec<f64>,
}

impl NesterovLoopState {
    /// Create a new loop state for `n` movable cells with initial positions.
    pub fn new(initial_x: &[f64], initial_y: &[f64]) -> Self {
        Self {
            prev_grad_x: vec![0.0; initial_x.len()],
            prev_grad_y: vec![0.0; initial_y.len()],
            best_metric: f64::INFINITY,
            best_iter: 0,
            best_positions_x: initial_x.to_vec(),
            best_positions_y: initial_y.to_vec(),
        }
    }

    /// Update Lipschitz-based step sizes from consecutive gradients.
    #[allow(dead_code)]
    pub fn update_step_sizes(
        &mut self,
        nesterov_x: &mut crate::solver::NesterovSolver,
        nesterov_y: &mut crate::solver::NesterovSolver,
        grad_x: &[f64],
        grad_y: &[f64],
    ) {
        let lip_x = nesterov_x.lipschitz_step_size(&self.prev_grad_x, grad_x);
        let lip_y = nesterov_y.lipschitz_step_size(&self.prev_grad_y, grad_y);
        nesterov_x.set_step_size(lip_x.clamp(LIPSCHITZ_STEP_MIN, LIPSCHITZ_STEP_MAX));
        nesterov_y.set_step_size(lip_y.clamp(LIPSCHITZ_STEP_MIN, LIPSCHITZ_STEP_MAX));
    }

    /// Save current gradients for the next iteration's Lipschitz estimate.
    pub fn save_gradients(&mut self, grad_x: &[f64], grad_y: &[f64]) {
        self.prev_grad_x.copy_from_slice(grad_x);
        self.prev_grad_y.copy_from_slice(grad_y);
    }

    /// Record a legalization result. Returns true if this is a new best.
    pub fn record_metric(
        &mut self,
        metric: f64,
        cell_x: &[f64],
        cell_y: &[f64],
        iter: usize,
    ) -> bool {
        if metric < self.best_metric {
            self.best_metric = metric;
            self.best_iter = iter;
            self.best_positions_x.copy_from_slice(cell_x);
            self.best_positions_y.copy_from_slice(cell_y);
            true
        } else {
            false
        }
    }
}

/// Lock all placed cells NOT in the given set, run a closure, then restore strengths.
///
/// Used by incremental placement: cells outside the target set are temporarily
/// locked as `Fixed` so the placer treats them as immovable.
pub(crate) fn with_locked_others<F>(
    ctx: &mut Context,
    target_cells: &FxHashSet<CellId>,
    f: F,
) -> Result<(), PlacerError>
where
    F: FnOnce(&mut Context) -> Result<(), PlacerError>,
{
    let mut restore_list: Vec<(CellId, PlaceStrength)> = Vec::new();
    for (ci, cell) in ctx.design.iter_alive_cells() {
        if !target_cells.contains(&ci) && cell.bel.is_some() && !cell.bel_strength.is_locked() {
            restore_list.push((ci, cell.bel_strength));
        }
    }

    for &(ci, _) in &restore_list {
        let bel = ctx.design.cell(ci).bel;
        ctx.design.cell_edit(ci).set_bel(bel, PlaceStrength::Fixed);
    }

    let result = f(ctx);

    for (ci, original_strength) in restore_list {
        let bel = ctx.design.cell(ci).bel;
        ctx.design.cell_edit(ci).set_bel(bel, original_strength);
    }

    result
}

// ---------------------------------------------------------------------------
// Type-aware tile placement
// ---------------------------------------------------------------------------

pub struct PinDemand<'a> {
    pub buckets: &'a [IdString],
    pub weights: &'a [f64],
}

/// Pre-computed per-cell-type valid tile positions and BEL capacities.
///
/// Shared across placers. Enables type-aware snapping (cells move only to tiles
/// with compatible BELs) and per-type overflow detection for density control.
pub struct TypeAwarePlacement {
    /// For each cell type (resolved bucket): sorted list of valid x-coordinates.
    pub valid_xs: FxHashMap<IdString, Vec<f64>>,
    /// For each cell type: sorted list of valid y-coordinates per x-column.
    pub valid_ys: FxHashMap<IdString, FxHashMap<i32, Vec<f64>>>,
    /// Per-tile capacity for each cell type: (vx, vy) → n_compatible_bels.
    pub tile_capacity: FxHashMap<IdString, FxHashMap<(i32, i32), u32>>,
    /// Per-tile pin capacity for each cell type: (vx, vy) → sum of compatible BEL pins.
    pub tile_pin_capacity: FxHashMap<IdString, FxHashMap<(i32, i32), u32>>,
    /// Total per-tile pin capacity across all active placement buckets.
    pub total_tile_pin_capacity: FxHashMap<(i32, i32), u32>,
}

impl TypeAwarePlacement {
    /// Build from the chip database. `x0`/`y0` is the grid origin offset
    /// (physical tile coords → virtual grid coords: `vx = loc.x - x0`).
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

    /// Snap x to nearest valid column for this cell type.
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

    /// Snap y to nearest valid row for this cell type at the given x column.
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

    /// Compute per-type tile overflow statistics.
    ///
    /// For each cell type, counts cells at each tile and divides by compatible
    /// BEL capacity. Returns:
    /// - `max_overflow_ratio`: worst tile occupancy / capacity ratio
    /// - `n_tiles_over_capacity`: count of overflowing tiles
    /// - `overflow_excess`: sum of overflow ratios above capacity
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

        // Count pin demand per type per tile using bilinear scatter so the
        // occupancy field moves continuously with pin positions.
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
                    // Zero-capacity tile (wrong type): skip. Cells here will
                    // be snapped to valid tiles during legalization. Counting
                    // them as overflow produces misleading metrics.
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

    /// Compute unified pin-demand occupancy ratio per tile:
    /// demand / available pin capacity.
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

    /// Compute the coarse-grid unified overflow hotspot field.
    ///
    /// For each coarse tile, this returns the maximum physical-tile
    /// bucket-specific pin-demand / pin-capacity ratio inside that coarse tile.
    /// This preserves local hotspots instead of averaging them away.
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

    /// Normalize coarse occupancy so coarse levels activate congestion on a
    /// comparable scale to finer levels.
    ///
    /// The continuous scatter + coarse aggregation path dilutes L0 occupancy by
    /// roughly the linear coarsening factor. Re-inflate by `coarsen` so a
    /// meaningfully full coarse region produces a comparable congestion signal.
    pub fn normalize_overflow_map_coarse(
        field: &FxHashMap<(i32, i32), f64>,
        coarsen: usize,
    ) -> FxHashMap<(i32, i32), f64> {
        let scale = coarsen.max(1) as f64;
        field.iter().map(|(&k, &v)| (k, v * scale)).collect()
    }

    /// Direct destructive energy from the coarse overflow field.
    ///
    /// This uses the same unified pin-demand / pin-capacity ratio as the
    /// overflow metric. We charge occupancy directly, rather than only the
    /// amount above 1.0, so the destructive term remains visible before bins
    /// are formally overfull.
    pub fn overflow_energy_from_map(field: &FxHashMap<(i32, i32), f64>) -> f64 {
        field.values().map(|&u| u * u).sum()
    }
}

// ---------------------------------------------------------------------------
// Cell-validity mask: O(1) "is cell `ci` allowed at `(gx, gy)`?" lookup
// ---------------------------------------------------------------------------

/// Bit-packed per-cell validity overlay on top of `TypeAwarePlacement`.
///
/// Every placer needs to check whether a given cell can legally land at a
/// specific grid position before evaluating its cost. This struct answers that
/// in O(1). It is a static pre-computation derived from `TypeAwarePlacement`:
/// `is_valid(ci, gx, gy)` is true iff `(gx, gy)` is a valid position for the
/// bucket of cell `cell_ids[ci]`.
///
/// Validity depends only on a cell's *bucket*, never on the cell, so one mask
/// is stored per distinct bucket and cells index into it. A per-cell bitset
/// costs `n_cells * width * height` bits -- 634 MB on FPGA01 (76660 cells,
/// 311x223), which is a single 8.7 KB mask duplicated 76660 times. Per bucket
/// the same information is `n_buckets * width * height` bits plus 4 bytes per
/// cell: ~320 KB for the same design (measured: 634 MB -> 0.3 MB).
pub struct CellValidityMask {
    width: i32,
    height: i32,
    n_cells: usize,
    /// One bitmask per distinct bucket. Bit `gy*W + gx` is set iff the bucket
    /// may occupy that position.
    bucket_masks: Vec<Vec<u64>>,
    /// `cell_bucket[ci]` indexes `bucket_masks`. `u32::MAX` means the cell has
    /// no valid position at all (not in the type-aware tables).
    cell_bucket: Vec<u32>,
}

impl CellValidityMask {
    /// Build from an already-constructed `TypeAwarePlacement`. For each cell i,
    /// resolve its bucket, then mark every (gx, gy) in
    /// `valid_xs[bucket] × valid_ys[bucket][gx]` as allowed.
    ///
    /// `cell_ids[i]` must correspond to the cell referred to by index `i` in
    /// the placer's cell arrays (e.g. `idx_to_cell`). Fixed cells should still
    /// appear in `cell_ids`; the mask will simply encode their single allowed
    /// position via `TypeAwarePlacement` (or mark nothing if they are not in
    /// the type-aware tables — they are never queried).
    pub fn build(
        ctx: &Context,
        cell_ids: &[CellId],
        type_aware: &TypeAwarePlacement,
        width: i32,
        height: i32,
    ) -> Self {
        let n_cells = cell_ids.len();
        let bits_per_cell = (width as usize) * (height as usize);
        let words_per_mask = bits_per_cell.div_ceil(64);

        let mut bucket_masks: Vec<Vec<u64>> = Vec::new();
        let mut bucket_counts: Vec<usize> = Vec::new();
        let mut bucket_index: FxHashMap<IdString, u32> = FxHashMap::default();
        let mut cell_bucket = vec![u32::MAX; n_cells];

        for (ci, &cell_id) in cell_ids.iter().enumerate() {
            let bucket = ctx.resolve_bucket(ctx.design.cell(cell_id).cell_type);
            if let Some(&bi) = bucket_index.get(&bucket) {
                cell_bucket[ci] = bi;
                continue;
            }

            let xs = match type_aware.valid_xs.get(&bucket) {
                Some(xs) if !xs.is_empty() => xs,
                // no valid positions (e.g. fixed/non-placeable); leave unmapped
                _ => continue,
            };
            let Some(ys_map) = type_aware.valid_ys.get(&bucket) else {
                continue;
            };

            let mut mask = vec![0u64; words_per_mask];
            let mut set_count = 0usize;
            for &xf in xs {
                let gx = xf.round() as i32;
                if gx < 0 || gx >= width {
                    continue;
                }
                let Some(ys) = ys_map.get(&gx) else { continue };
                for &yf in ys {
                    let gy = yf.round() as i32;
                    if gy < 0 || gy >= height {
                        continue;
                    }
                    let bit = (gy as usize) * (width as usize) + (gx as usize);
                    mask[bit >> 6] |= 1u64 << (bit & 63);
                    set_count += 1;
                }
            }

            let bi = bucket_masks.len() as u32;
            bucket_masks.push(mask);
            bucket_counts.push(set_count);
            bucket_index.insert(bucket, bi);
            cell_bucket[ci] = bi;
        }

        let n_unmapped_cells = cell_bucket.iter().filter(|&&b| b == u32::MAX).count();

        let counts = |ci: usize| -> usize {
            let b = cell_bucket[ci];
            if b == u32::MAX {
                0
            } else {
                bucket_counts[b as usize]
            }
        };
        let min_set = (0..n_cells).map(counts).min().unwrap_or(0);
        let max_set = (0..n_cells).map(counts).max().unwrap_or(0);
        let avg_set: f64 = (0..n_cells).map(counts).sum::<usize>() as f64 / n_cells.max(1) as f64;
        eprintln!(
            "CellValidityMask: {} cells, {}x{} grid, {} bucket masks, per-cell valid positions: min={} avg={:.1} max={}, unmapped cells={}",
            n_cells, width, height, bucket_masks.len(), min_set, avg_set, max_set, n_unmapped_cells,
        );

        Self {
            width,
            height,
            n_cells,
            bucket_masks,
            cell_bucket,
        }
    }

    /// O(1) check. Returns false for out-of-bounds or invalid-for-cell positions.
    #[inline(always)]
    /// Mask that permits every cell at every location. Used by cost-model
    /// tests and probes that want to isolate the objective from arch
    /// legality; production callers build from a `TypeAwarePlacement`.
    pub fn all_valid(n_cells: usize, width: i32, height: i32) -> Self {
        let words = ((width as usize) * (height as usize)).div_ceil(64).max(1);
        Self {
            width,
            height,
            n_cells,
            bucket_masks: vec![vec![u64::MAX; words]],
            cell_bucket: vec![0u32; n_cells],
        }
    }

    pub fn is_valid(&self, cell_idx: usize, gx: i32, gy: i32) -> bool {
        if cell_idx >= self.n_cells {
            return false;
        }
        if gx < 0 || gy < 0 || gx >= self.width || gy >= self.height {
            return false;
        }
        let bucket = self.cell_bucket[cell_idx];
        if bucket == u32::MAX {
            return false;
        }
        let bit = (gy as usize) * (self.width as usize) + (gx as usize);
        let word = self.bucket_masks[bucket as usize][bit >> 6];
        ((word >> (bit & 63)) & 1) == 1
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// Heap bytes held by the bitset. Diagnostic only.
    pub fn heap_bytes(&self) -> usize {
        self.bucket_masks
            .iter()
            .map(|m| m.capacity() * 8)
            .sum::<usize>()
            + self.cell_bucket.capacity() * 4
    }

    pub fn n_cells(&self) -> usize {
        self.n_cells
    }
}

// ---------------------------------------------------------------------------
// Runtime mux-slot tracker: enforce shared-output-mux capacity during DCD
// ---------------------------------------------------------------------------

/// Live per-tile tracker of how many cells with external fanout occupy each
/// tile, versus how many output-mux slots the silicon actually provides.
///
/// The xc7 slice physically shares one output multiplexer between a LUT and
/// its paired FF (and similar sharing across halfslices), so a tile that has
/// N raw BELs may only support K < N cells driving distinct external nets.
///
/// Capacity is derived from the chipdb: for each physical tile, count the
/// distinct routing-node roots among every output pin of every BEL in the
/// tile. Tiles without sharing (IOB, BUFG, BRAM) end up with capacity equal
/// to raw BEL count.
///
/// The tracker exposes `try_commit` — a hard runtime gate that the placer
/// calls right before mutating `cell_x[ci] / cell_y[ci]`. If the destination
/// tile is full, the move is rejected and the cell stays at its current
/// position; next sweep will re-propose.
pub struct MuxSlotTracker {
    /// Per (gx, gy): number of distinct output-mux slots.
    capacity: FxHashMap<(i32, i32), u32>,
    /// Per (gx, gy): current count of placed cells with external fanout.
    /// Pre-populated at build time with an `AtomicU32::new(0)` entry for every
    /// capacity-positive tile. The map's key set is frozen after build, so
    /// concurrent readers/mutators only touch the inner atomics — no locking.
    used: FxHashMap<(i32, i32), AtomicU32>,
    /// Per (gx, gy): rejection events accrued since the last drain. Used to
    /// build the Lagrangian-multiplier pressure field that the placer reads
    /// via `dist_cache.tile_pressure`. Same key set as `capacity`/`used`, so
    /// no concurrent insertions — only atomic increments.
    rejected_per_tile: FxHashMap<(i32, i32), AtomicU32>,
    /// Per cell index: does this cell drive at least one live, user-owned net?
    drives_external: Vec<bool>,
    /// Rejection counter for diagnostics.
    rejected: AtomicU64,
    /// Grid origin offset — physical (loc.x, loc.y) maps to (loc.x - x0, loc.y - y0).
    x0: i32,
    y0: i32,
}

impl MuxSlotTracker {
    /// Build the tracker. Walks every tile and counts distinct output-node
    /// roots; classifies each cell in `cell_ids` by whether it drives
    /// external fanout. `used` is zeroed — call `seed_positions` after.
    pub fn build(ctx: &Context, cell_ids: &[CellId], x0: i32, y0: i32) -> Self {
        let t = std::time::Instant::now();

        // Gather the active placement buckets from the movable-cell set.
        // Then use `bels_for_bucket` as the authoritative enumeration of
        // placeable BELs per bucket — that's what the legalizer uses and
        // accounts for cell_type_aliases / bucket resolution.
        let mut active_buckets: FxHashSet<IdString> = FxHashSet::default();
        for &cid in cell_ids {
            active_buckets.insert(ctx.resolve_bucket(ctx.design.cell(cid).cell_type));
        }

        // For each active bucket, walk its BELs; group by physical tile and
        // record the BEL ids. This mirrors what `TypeAwarePlacement` does
        // for capacity, but keeps the BEL list available so we can look up
        // output-pin wires.
        let mut bels_per_tile: FxHashMap<(i32, i32), Vec<BelId>> = FxHashMap::default();
        for &bucket in &active_buckets {
            for bel in ctx.bels_for_bucket(bucket) {
                let loc = bel.loc();
                bels_per_tile
                    .entry((loc.x - x0, loc.y - y0))
                    .or_default()
                    .push(bel.id());
            }
        }

        // Capacity[tile] = count of distinct output-node roots among the
        // output pins of active-bucket BELs in that tile.
        let mut capacity: FxHashMap<(i32, i32), u32> = FxHashMap::default();
        for (&tile_key, bels) in &bels_per_tile {
            let mut roots: FxHashSet<WireId> = FxHashSet::default();
            for &bel_id in bels {
                let bel_info = ctx.chipdb().bel_info(bel_id);
                for pin in bel_info.pins.get() {
                    if pin.dir() != 1 {
                        continue;
                    }
                    let wire = WireId::new(bel_id.tile(), pin.wire());
                    roots.insert(ctx.chipdb().canonical_wire(wire));
                }
            }
            if !roots.is_empty() {
                capacity.insert(tile_key, roots.len() as u32);
            }
        }

        // Per-cell external-fanout flag.
        let drives_external: Vec<bool> = cell_ids
            .iter()
            .map(|&cid| cell_drives_external(ctx, cid))
            .collect();

        let ext_count = drives_external.iter().filter(|&&b| b).count();
        let total_cap: u32 = capacity.values().sum();
        let bucket_names: Vec<String> = active_buckets
            .iter()
            .map(|b| ctx.name_of(*b).to_string())
            .collect();
        eprintln!(
            "MuxSlotTracker: {} cells ({} with external fanout), {} tiles, total_cap={}, active_buckets=[{}], built in {:.1}ms",
            cell_ids.len(),
            ext_count,
            capacity.len(),
            total_cap,
            bucket_names.join(","),
            t.elapsed().as_secs_f64() * 1000.0,
        );

        // Pre-populate `used` with a zeroed atomic counter for every
        // capacity-positive tile. The key set is closed after this point so
        // concurrent callers only touch the inner atomics.
        let mut used: FxHashMap<(i32, i32), AtomicU32> = FxHashMap::default();
        used.reserve(capacity.len());
        for &key in capacity.keys() {
            used.insert(key, AtomicU32::new(0));
        }
        let mut rejected_per_tile: FxHashMap<(i32, i32), AtomicU32> = FxHashMap::default();
        rejected_per_tile.reserve(capacity.len());
        for &key in capacity.keys() {
            rejected_per_tile.insert(key, AtomicU32::new(0));
        }

        Self {
            capacity,
            used,
            rejected_per_tile,
            drives_external,
            rejected: AtomicU64::new(0),
            x0,
            y0,
        }
    }

    /// Seed the live `used` counts from the current grid positions of every
    /// external-fanout cell. `cell_gx/cell_gy` are in virtual grid coords
    /// (same convention as `(x0, y0)` passed to `build`). Cells placed on
    /// tiles without a capacity entry are silently untracked — they can't
    /// be committed to anyway.
    pub fn seed_positions(&mut self, cell_gx: &[i32], cell_gy: &[i32]) {
        for counter in self.used.values() {
            counter.store(0, Ordering::Relaxed);
        }
        for (ci, (&gx, &gy)) in cell_gx.iter().zip(cell_gy.iter()).enumerate() {
            if !self.drives_external.get(ci).copied().unwrap_or(false) {
                continue;
            }
            if let Some(counter) = self.used.get(&(gx, gy)) {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub fn drives_external(&self, cell_idx: usize) -> bool {
        self.drives_external.get(cell_idx).copied().unwrap_or(false)
    }

    /// Read-only check: would committing this move fit under capacity?
    /// Returns true for cells that don't drive external fanout or for
    /// null moves (same tile). Observes the live atomic counter — good
    /// enough to prune obviously-full destinations during a concurrent
    /// sweep, but the authoritative check still happens in `try_commit`
    /// (CAS against the live counter).
    #[inline]
    pub fn would_fit(
        &self,
        cell_idx: usize,
        from_gx: i32,
        from_gy: i32,
        to_gx: i32,
        to_gy: i32,
    ) -> bool {
        if !self.drives_external(cell_idx) {
            return true;
        }
        if from_gx == to_gx && from_gy == to_gy {
            return true;
        }
        let cap = self.capacity.get(&(to_gx, to_gy)).copied().unwrap_or(0);
        let used = self
            .used
            .get(&(to_gx, to_gy))
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0);
        used < cap
    }

    /// Hard runtime gate: try to commit the move `(from) -> (to)` for cell
    /// `cell_idx`. Returns true if committed, false if rejected. Safe to
    /// call concurrently from many threads — the destination counter is
    /// updated via CAS so only `cap` commits succeed per tile.
    ///
    /// No-op commit (same source and destination) always succeeds.
    pub fn try_commit(
        &self,
        cell_idx: usize,
        from_gx: i32,
        from_gy: i32,
        to_gx: i32,
        to_gy: i32,
    ) -> bool {
        if !self.drives_external(cell_idx) {
            return true;
        }
        if from_gx == to_gx && from_gy == to_gy {
            return true;
        }
        let cap = self.capacity.get(&(to_gx, to_gy)).copied().unwrap_or(0);
        let Some(to_entry) = self.used.get(&(to_gx, to_gy)) else {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            if let Some(rc) = self.rejected_per_tile.get(&(to_gx, to_gy)) {
                rc.fetch_add(1, Ordering::Relaxed);
            }
            return false;
        };
        let mut current = to_entry.load(Ordering::Relaxed);
        loop {
            if current >= cap {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                if let Some(rc) = self.rejected_per_tile.get(&(to_gx, to_gy)) {
                    rc.fetch_add(1, Ordering::Relaxed);
                }
                return false;
            }
            match to_entry.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        if let Some(from_entry) = self.used.get(&(from_gx, from_gy)) {
            let mut prev = from_entry.load(Ordering::Relaxed);
            while prev > 0 {
                match from_entry.compare_exchange_weak(
                    prev,
                    prev - 1,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => prev = actual,
                }
            }
        }
        true
    }

    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// Read each tile's pending rejection count (atomically resetting it to 0)
    /// and apply an EMA update to the provided per-node pressure vector:
    ///
    ///   `pressure[node] = decay * pressure[node] + step * rejected_this_iter[tile]`
    ///
    /// `tile_to_node` maps (gx, gy) → node index. Tiles whose node index is
    /// outside `pressure.len()` (shouldn't happen given the network grid) are
    /// silently skipped. Returns the total reject count drained.
    pub fn drain_rejection_pressure(
        &self,
        decay: f64,
        step: f64,
        pressure: &mut [f64],
        mut tile_to_node: impl FnMut(i32, i32) -> usize,
    ) -> u64 {
        if pressure.is_empty() {
            return 0;
        }
        let decay = decay.clamp(0.0, 1.0);
        for p in pressure.iter_mut() {
            *p *= decay;
        }
        let mut total = 0u64;
        for (&(gx, gy), counter) in &self.rejected_per_tile {
            let n = counter.swap(0, Ordering::Relaxed);
            if n == 0 {
                continue;
            }
            total += n as u64;
            let node = tile_to_node(gx, gy);
            if node < pressure.len() {
                pressure[node] += step * n as f64;
            }
        }
        total
    }

    /// True iff every tile has `used <= capacity`. O(populated_tiles).
    pub fn is_legal(&self) -> bool {
        for (k, counter) in &self.used {
            let used = counter.load(Ordering::Relaxed);
            if used > self.capacity.get(k).copied().unwrap_or(0) {
                return false;
            }
        }
        true
    }

    pub fn capacity_at(&self, gx: i32, gy: i32) -> u32 {
        self.capacity.get(&(gx, gy)).copied().unwrap_or(0)
    }

    pub fn used_at(&self, gx: i32, gy: i32) -> u32 {
        self.used
            .get(&(gx, gy))
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Report summary: capacity histogram + overflow tile count given the
    /// current `used` map. Useful post-DCD or at key milestones.
    pub fn report(&self, label: &str) {
        use std::collections::BTreeMap;
        let mut cap_hist: BTreeMap<u32, u32> = BTreeMap::new();
        for &c in self.capacity.values() {
            *cap_hist.entry(c).or_insert(0) += 1;
        }
        let mut populated_total = 0u32;
        let mut overflow_tiles = 0u32;
        let mut peak_excess: i32 = 0;
        let mut at_cap_tiles = 0u32;
        for (&key, counter) in &self.used {
            let u = counter.load(Ordering::Relaxed);
            populated_total += u;
            let cap = self.capacity.get(&key).copied().unwrap_or(0);
            if u > cap {
                overflow_tiles += 1;
                peak_excess = peak_excess.max(u as i32 - cap as i32);
            } else if u == cap && cap > 0 {
                at_cap_tiles += 1;
            }
        }
        let cap_hist_str: Vec<String> = cap_hist
            .iter()
            .filter(|(&k, _)| k > 0)
            .map(|(k, v)| format!("{}:{}", k, v))
            .collect();
        eprintln!(
            "MuxSlotTracker[{}]: populated_cells={}, overflow_tiles={}, at_cap_tiles={}, peak_excess={}, capacity_hist={{{}}}",
            label,
            populated_total,
            overflow_tiles,
            at_cap_tiles,
            peak_excess,
            cap_hist_str.join(","),
        );
    }

    pub fn x0(&self) -> i32 {
        self.x0
    }
    pub fn y0(&self) -> i32 {
        self.y0
    }
}

/// True iff the cell has an Out/InOut port bound to a live net with ≥1 user.
fn cell_drives_external(ctx: &Context, cell_id: CellId) -> bool {
    let cell = ctx.design.cell(cell_id);
    for port in cell.ports().values() {
        let pt = port.port_type();
        if !matches!(pt, PortType::Out | PortType::InOut) {
            continue;
        }
        let Some(net_id) = port.net() else { continue };
        let net = ctx.net(net_id);
        if net.is_alive() && net.num_users() > 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod cell_validity_mask_tests {
    use super::CellValidityMask;

    /// Validity is a property of a cell's bucket, so storage must not grow
    /// with the cell count beyond the one index per cell. The per-cell bitset
    /// this replaced cost `n_cells * W * H` bits -- 634 MB on FPGA01.
    #[test]
    fn storage_does_not_scale_with_cell_count() {
        const W: i32 = 311;
        const H: i32 = 223;
        for &(small, large) in &[(10usize, 10_000usize), (100, 100_000)] {
            let a = CellValidityMask::all_valid(small, W, H).heap_bytes();
            let b = CellValidityMask::all_valid(large, W, H).heap_bytes();

            // Only the u32 index per cell may grow.
            assert_eq!(
                b - a,
                (large - small) * 4,
                "storage grew by more than one u32 per cell ({small} -> {large})"
            );

            // And it must be nowhere near the old per-cell bitset.
            let per_cell_bitset = large * (W as usize) * (H as usize) / 8;
            assert!(
                b < per_cell_bitset / 1000,
                "storage {b} is within 1000x of the per-cell bitset {per_cell_bitset}"
            );
        }
    }

    #[test]
    fn all_valid_accepts_in_bounds_and_rejects_outside() {
        const W: i32 = 8;
        const H: i32 = 5;
        let mask = CellValidityMask::all_valid(4, W, H);

        for ci in 0..4usize {
            for gy in 0..H {
                for gx in 0..W {
                    assert!(mask.is_valid(ci, gx, gy), "cell {ci} at ({gx},{gy})");
                }
            }
        }

        for &(gx, gy) in &[(-1, 0), (0, -1), (W, 0), (0, H)] {
            assert!(!mask.is_valid(0, gx, gy), "out of bounds ({gx},{gy})");
        }
        assert!(!mask.is_valid(4, 0, 0), "cell index past n_cells");
    }
}
