//! Start states for placement: a legal initial placement, solver start
//! positions, and the boundary cells (IO, clock buffers) placed or locked first.

use crate::chipdb::BelId;
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::analytic::clamp_positions;
use super::PlacerError;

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
