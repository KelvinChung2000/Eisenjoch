//! Start states for placement: a legal initial placement, solver start
//! positions, and an optional centroid placement of IO cells.

use crate::chipdb::BelId;
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::{CellId, PortData};
use rustc_hash::{FxHashMap, FxHashSet};

use super::analytic::clamp_positions;
use super::legalize::common::manhattan_ring;
pub use super::topological::init_positions_topological;
use super::validate::validate_arch_validity;
use super::PlacerError;

/// Cell types whose every BEL lies on a tile type that bonds a package pad.
fn io_cell_types(ctx: &Context) -> Result<FxHashSet<IdString>, PlacerError> {
    let chipdb = ctx.chipdb();
    let pad_bels = chipdb
        .package_pad_bels()
        .map_err(|err| PlacerError::PlacementFailed(format!("chipdb package table: {err}")))?;
    let io_tile_types: FxHashSet<i32> = pad_bels
        .iter()
        .map(|bel| chipdb.tile_type_index(bel.tile()))
        .collect();
    let cell_types: FxHashSet<IdString> = ctx
        .design
        .iter_alive_cells()
        .map(|(_id, cell)| cell.cell_type)
        .collect();
    Ok(cell_types
        .into_iter()
        .filter(|&cell_type| {
            let mut bels = ctx.bels_for_bucket(cell_type).peekable();
            bels.peek().is_some()
                && bels.all(|bel| io_tile_types.contains(&chipdb.tile_type_index(bel.id().tile())))
        })
        .collect())
}

/// Rebind IO cells near the centroid of their connected logic, in place of
/// the random BEL `initial_placement` gave them.
pub(crate) fn centroid_place_boundary_cells(ctx: &mut Context) -> Result<(), PlacerError> {
    let io_cell_types = io_cell_types(ctx)?;
    let targets: Vec<Target> = ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| {
            io_cell_types.contains(&cell.cell_type)
                && cell.bel.is_some()
                && !cell.bel_strength.is_locked()
        })
        .filter_map(|(cell, _)| logic_centroid(ctx, cell, &io_cell_types))
        .collect();
    if targets.is_empty() {
        return Ok(());
    }

    let moved = targets.len();
    bind_near_targets(ctx, targets)?;
    log::info!("Centroid-relocated {moved} IO cells");
    validate_arch_validity(ctx)
}

struct Target {
    cell: CellId,
    x: f64,
    y: f64,
}

/// Mean position of the placed logic cells that share a net with `cell`, one term
/// per pin. `None` when there is none.
fn logic_centroid(
    ctx: &Context,
    cell: CellId,
    io_cell_types: &FxHashSet<IdString>,
) -> Option<Target> {
    let (mut sum_x, mut sum_y, mut count) = (0.0, 0.0, 0usize);
    for net_id in ctx
        .design
        .cell(cell)
        .ports()
        .values()
        .filter_map(PortData::net)
    {
        let net = ctx.design.net(net_id);
        let users = net.users().iter().filter(|user| user.is_valid());
        for pin in net.driver().into_iter().chain(users.copied()) {
            if pin.cell == cell || io_cell_types.contains(&ctx.design.cell(pin.cell).cell_type) {
                continue;
            }
            if let Some(loc) = ctx.cell_loc(pin.cell) {
                sum_x += f64::from(loc.x);
                sum_y += f64::from(loc.y);
                count += 1;
            }
        }
    }
    (count > 0).then(|| Target {
        cell,
        x: sum_x / count as f64,
        y: sum_y / count as f64,
    })
}

/// Bind each cell to the nearest free BEL of its bucket by tile Manhattan distance
/// that leaves its tile valid. A cell gives up the BEL it holds first. Targets far from
/// the chip centre have the strongest preference, so they pick first. Ties go to the
/// first BEL in bucket order.
fn bind_near_targets(ctx: &mut Context, targets: Vec<Target>) -> Result<(), PlacerError> {
    let (width, height) = (ctx.chipdb().width(), ctx.chipdb().height());
    let (centre_x, centre_y) = (f64::from(width / 2), f64::from(height / 2));
    let from_centre = |t: &Target| (t.x - centre_x).abs() + (t.y - centre_y).abs();
    let radius_past_every_edge = width + height;

    let mut by_bucket: FxHashMap<IdString, Vec<Target>> = FxHashMap::default();
    for target in targets {
        let bucket = ctx.resolve_bucket(ctx.design.cell(target.cell).cell_type);
        by_bucket.entry(bucket).or_default().push(target);
    }

    for (bucket, mut group) in by_bucket {
        group.sort_by(|a, b| from_centre(b).total_cmp(&from_centre(a)));
        for target in &group {
            if let Some(bel) = ctx.design.cell(target.cell).bel {
                ctx.unbind_bel(bel);
            }
        }

        let mut free_by_tile: FxHashMap<(i32, i32), Vec<(usize, BelId)>> = FxHashMap::default();
        let mut n_free = 0;
        for bel in ctx.bels_for_bucket(bucket).filter(|b| b.is_available()) {
            let loc = bel.loc();
            let tile = free_by_tile.entry((loc.x, loc.y)).or_default();
            tile.push((n_free, bel.id()));
            n_free += 1;
        }
        require_enough_bels(ctx, bucket, group.len(), n_free)?;

        for Target { cell, x, y } in group {
            let (tx, ty) = (x.round() as i32, y.round() as i32);
            let bound = (0..=radius_past_every_edge).find_map(|radius| {
                let mut candidates: Vec<(usize, BelId)> = manhattan_ring(radius)
                    .filter_map(|(dx, dy)| free_by_tile.get(&(tx + dx, ty + dy)))
                    .flatten()
                    .copied()
                    .collect();
                candidates.sort_unstable_by_key(|&(order, _)| order);
                candidates
                    .into_iter()
                    .map(|(_, bel)| bel)
                    .find(|&bel| bind_keeping_tile_valid(ctx, cell, bel))
            });
            let Some(bound) = bound else {
                return Err(no_valid_bel(ctx, cell));
            };
            let loc = ctx.bel(bound).loc();
            free_by_tile
                .get_mut(&(loc.x, loc.y))
                .expect("the bound BEL came from this tile's list")
                .retain(|&(_, bel)| bel != bound);
        }
    }
    Ok(())
}

fn require_enough_bels(
    ctx: &Context,
    bel_type: IdString,
    needed: usize,
    available: usize,
) -> Result<(), PlacerError> {
    if needed <= available {
        return Ok(());
    }
    Err(PlacerError::NoBelsAvailable(format!(
        "{} (need {needed} BELs but only {available} available)",
        ctx.name_of(bel_type),
    )))
}

/// Bind `cell` to the free `bel`, then keep the binding only if every bound
/// BEL in the tile still passes [`Context::is_bel_location_valid`].
fn bind_keeping_tile_valid(ctx: &mut Context, cell: CellId, bel: BelId) -> bool {
    assert!(
        ctx.bind_bel(bel, cell, PlaceStrength::Placer),
        "init binder offered occupied BEL {bel}"
    );
    let tile = bel.tile();
    let tile_is_valid = ctx.is_bel_location_valid(bel)
        && (0..ctx.chipdb().tile_type(tile).bels.get().len())
            .map(|index| BelId::new(tile, index as i32))
            .filter(|&tile_bel| tile_bel != bel && !ctx.bel(tile_bel).is_available())
            .all(|tile_bel| ctx.is_bel_location_valid(tile_bel));
    if !tile_is_valid {
        ctx.unbind_bel(bel);
    }
    tile_is_valid
}

/// Bind `cell` to the first free candidate that [`bind_keeping_tile_valid`] accepts.
fn bind_first_valid(
    ctx: &mut Context,
    cell: CellId,
    candidates: &[BelId],
) -> Result<(), PlacerError> {
    for &bel in candidates {
        if ctx.bel(bel).is_available() && bind_keeping_tile_valid(ctx, cell, bel) {
            return Ok(());
        }
    }
    Err(no_valid_bel(ctx, cell))
}

fn no_valid_bel(ctx: &Context, cell: CellId) -> PlacerError {
    let cell_name = ctx.name_of(ctx.cell(cell).name_id());
    PlacerError::InitialPlacementFailed(format!(
        "{cell_name}: no free BEL of its type leaves its tile valid"
    ))
}

fn cells_by_type(ctx: &Context) -> FxHashMap<IdString, Vec<CellId>> {
    let mut map: FxHashMap<IdString, Vec<CellId>> = FxHashMap::default();
    for (cell_idx, cell) in ctx.design.iter_alive_cells() {
        map.entry(cell.cell_type).or_default().push(cell_idx);
    }
    map
}

/// Place `cell` on a random valid BEL inside its region.
fn place_in_region(ctx: &mut Context, cell: CellId, region: u32) -> Result<(), PlacerError> {
    let cell_type = ctx.design.cell(cell).cell_type;
    let mut available: Vec<BelId> = ctx
        .bels_for_bucket_in_region(cell_type, region)
        .filter(|&b| ctx.bel(b).is_available())
        .collect();
    if available.is_empty() {
        return Err(PlacerError::NoBelsAvailable(format!(
            "{} in region (cell {})",
            ctx.name_of(cell_type),
            ctx.name_of(ctx.design.cell(cell).name)
        )));
    }
    ctx.rng_mut().shuffle(&mut available);
    bind_first_valid(ctx, cell, &available)
}

/// Splits the unplaced cells of `cells` into region-constrained and free ones.
fn unplaced_by_region(ctx: &Context, cells: &[CellId]) -> (Vec<(CellId, u32)>, Vec<CellId>) {
    let mut constrained = Vec::new();
    let mut free = Vec::new();
    for &cell in cells {
        let info = ctx.design.cell(cell);
        match info.region {
            _ if info.is_placed() => {}
            Some(region) => constrained.push((cell, region)),
            None => free.push(cell),
        }
    }
    (constrained, free)
}

/// Place every unplaced cell on a random valid BEL, inside its region if it has one.
pub fn initial_placement(ctx: &mut Context) -> Result<(), PlacerError> {
    ctx.populate_bel_buckets();

    for (&cell_type, cells) in &cells_by_type(ctx) {
        let (constrained, free) = unplaced_by_region(ctx, cells);
        for (cell, region) in constrained {
            place_in_region(ctx, cell, region)?;
        }
        if free.is_empty() {
            continue;
        }
        if !ctx.has_bel_type(cell_type) {
            return Err(PlacerError::NoBelsAvailable(
                ctx.name_of(cell_type).to_owned(),
            ));
        }

        let mut available: Vec<BelId> = ctx
            .bels_for_bucket(cell_type)
            .filter(|b| b.is_available())
            .map(|b| b.id())
            .collect();
        ctx.rng_mut().shuffle(&mut available);
        require_enough_bels(ctx, cell_type, free.len(), available.len())?;

        let mut candidates = available.as_slice();
        for cell in free {
            bind_first_valid(ctx, cell, candidates)?;
            while let [first, rest @ ..] = candidates {
                if ctx.bel(*first).is_available() {
                    break;
                }
                candidates = rest;
            }
        }
    }

    validate_arch_validity(ctx)
}

/// Bind each cell to the BEL nearest its [`init_positions_topological`]
/// position. Region-constrained cells are placed randomly in their region first,
/// since topological coordinates ignore regions.
pub fn initial_placement_topological(ctx: &mut Context) -> Result<(), PlacerError> {
    ctx.populate_bel_buckets();

    for cells in cells_by_type(ctx).values() {
        for (cell, region) in unplaced_by_region(ctx, cells).0 {
            place_in_region(ctx, cell, region)?;
        }
    }

    let cells: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .filter(|&(id, cell)| !cell.is_placed() && cell.cluster.is_none_or(|root| root == id))
        .map(|(id, _)| id)
        .collect();
    if !cells.is_empty() {
        let mut cell_x = vec![0.0f64; cells.len()];
        let mut cell_y = vec![0.0f64; cells.len()];
        init_positions_topological(ctx, &cells, &mut cell_x, &mut cell_y);
        let positions = cell_x.into_iter().zip(cell_y);
        let targets = cells
            .into_iter()
            .zip(positions)
            .map(|(cell, (x, y))| Target { cell, x, y })
            .collect();
        bind_near_targets(ctx, targets)?;
    }
    validate_arch_validity(ctx)
}

/// Unlocked cluster roots and unclustered cells, as `(cell_to_idx, idx_to_cell)`.
pub(crate) fn collect_movable_cells(ctx: &Context) -> (FxHashMap<CellId, usize>, Vec<CellId>) {
    let idx_to_cell: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .filter(|&(id, cell)| {
            !cell.bel_strength.is_locked() && cell.cluster.is_none_or(|root| root == id)
        })
        .map(|(id, _)| id)
        .collect();
    let mut cell_to_idx = FxHashMap::default();
    for (idx, &cell) in idx_to_cell.iter().enumerate() {
        cell_to_idx.insert(cell, idx);
    }
    (cell_to_idx, idx_to_cell)
}

/// Cells without a BEL start at the grid center.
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
            cell_x[i] = f64::from(loc.x);
            cell_y[i] = f64::from(loc.y);
        } else {
            cell_x[i] = f64::from(w) / 2.0;
            cell_y[i] = f64::from(h) / 2.0;
        }
    }
}

fn unit_hash32(key: u32, multiplier: u32) -> f64 {
    f64::from(key.wrapping_mul(multiplier)) / (1u64 << 32) as f64
}

/// Drop every movable cell at the centroid of the fixed cells (else the grid
/// center), with deterministic jitter to break symmetry.
pub(crate) fn init_positions_center_drop(
    ctx: &Context,
    idx_to_cell: &[CellId],
    cell_x: &mut [f64],
    cell_y: &mut [f64],
) {
    let w = ctx.chipdb().width();
    let h = ctx.chipdb().height();

    let mut cx_sum = 0.0f64;
    let mut cy_sum = 0.0f64;
    let mut n_fixed = 0usize;
    for (cell_id, cell) in ctx.design.iter_alive_cells() {
        if !cell.bel_strength.is_locked() {
            continue;
        }
        if let Some(loc) = ctx.cell_loc(cell_id) {
            cx_sum += f64::from(loc.x);
            cy_sum += f64::from(loc.y);
            n_fixed += 1;
        }
    }

    let (center_x, center_y) = if n_fixed > 0 {
        (cx_sum / n_fixed as f64, cy_sum / n_fixed as f64)
    } else {
        (f64::from(w) / 2.0, f64::from(h) / 2.0)
    };

    let n = idx_to_cell.len();
    for i in 0..n {
        cell_x[i] = center_x + (unit_hash32(i as u32, 2654435761) - 0.5) * 2.0;
        cell_y[i] = center_y + (unit_hash32(i as u32 + 1, 2246822519) - 0.5) * 2.0;
    }

    let max_x = f64::from(w - 1);
    let max_y = f64::from(h - 1);
    clamp_positions(cell_x, cell_y, max_x, max_y);

    log::info!(
        "  center-drop init: centroid=({center_x:.1},{center_y:.1}), n_fixed={n_fixed}, n_movable={n}",
    );
}

#[cfg(test)]
mod tests {
    use super::unit_hash32;

    #[test]
    fn unit_hash32_spreads_small_keys_over_the_unit_interval() {
        let values: Vec<f64> = (0..4395u32).map(|i| unit_hash32(i, 2654435761)).collect();
        assert!(values.iter().all(|v| (0.0..1.0).contains(v)));
        let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        assert!(hi - lo > 0.99, "hash spans only [{lo}, {hi}]");
    }
}
