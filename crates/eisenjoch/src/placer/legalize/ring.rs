//! Greedy nearest-available-BEL legalization over expanding Manhattan rings.

use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::type_aware::TypeAwarePlacement;
use crate::placer::PlacerError;

use rustc_hash::{FxHashMap, FxHashSet};

use super::common::{
    bind_cluster, distance_sq, group_by_type, has_bel_bucket, keep_if_arch_valid, manhattan_ring,
    unbind_movable_cells, ClusterShape, PinOwnership, MAX_SEARCH_RADIUS,
};
use super::snap::snap_to_tiles;

type BelsByTile = FxHashMap<(i32, i32), Vec<BelId>>;

struct RingPick {
    bel: BelId,
    index_in_tile: usize,
    tile: (i32, i32),
    dist_sq: f64,
}

#[derive(Default)]
struct Rejects {
    shared_mux: u64,
    arch_validity: u64,
}

/// The legal BEL nearest to `(x, y)` on the first ring around `centre` that holds one.
/// The arch rule is per tile, so a `refused` BEL stays listed for other cells.
fn nearest_legal_bel(
    bels_by_tile: &BelsByTile,
    centre: (i32, i32),
    (x, y): (f64, f64),
    refused: &FxHashSet<BelId>,
    mut is_legal: impl FnMut(BelId) -> bool,
) -> Option<RingPick> {
    (0..=MAX_SEARCH_RADIUS).find_map(|radius| {
        let mut best: Option<RingPick> = None;
        for (dx, dy) in manhattan_ring(radius) {
            let tile = (centre.0 + dx, centre.1 + dy);
            let Some(bels) = bels_by_tile.get(&tile) else {
                continue;
            };
            let legal = bels
                .iter()
                .enumerate()
                .rev()
                .find(|(_, bel)| !refused.contains(bel) && is_legal(**bel));
            let Some((index_in_tile, &bel)) = legal else {
                continue;
            };
            let dist_sq = distance_sq(tile.0, tile.1, x, y);
            if best.as_ref().is_none_or(|best| dist_sq < best.dist_sq) {
                best = Some(RingPick {
                    bel,
                    index_in_tile,
                    tile,
                    dist_sq,
                });
            }
        }
        best
    })
}

/// Orders cells by the squared distance to the nearest BEL in their own coarse
/// square, so that cells near a BEL choose first. Cells without one go last.
fn sort_by_coarse_distance(
    members: &[usize],
    bels_by_tile: &BelsByTile,
    centre_of: impl Fn(usize) -> (i32, i32),
) -> Vec<usize> {
    const SQUARE: i32 = 8;
    let mut squares: FxHashMap<(i32, i32), Vec<(i32, i32)>> = FxHashMap::default();
    for &(x, y) in bels_by_tile.keys() {
        let square = squares.entry((x / SQUARE, y / SQUARE)).or_default();
        square.push((x, y));
    }
    let mut keyed: Vec<(usize, f64)> = members
        .iter()
        .map(|&i| {
            let (tx, ty) = centre_of(i);
            let nearest = squares
                .get(&(tx / SQUARE, ty / SQUARE))
                .into_iter()
                .flatten()
                .map(|&(x, y)| distance_sq(x, y, f64::from(tx), f64::from(ty)))
                .fold(f64::MAX, f64::min);
            (i, nearest)
        })
        .collect();
    keyed.sort_by(|a, b| a.1.total_cmp(&b.1));
    keyed.into_iter().map(|(i, _)| i).collect()
}

/// `EISENJOCH_RING_PRESPREAD=0` disables the pre-spread, which moves co-located cells
/// apart so that each ring search starts at a tile with free capacity.
pub(super) fn legalize_ring(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    let started = std::time::Instant::now();
    let (cell_x, cell_y) = if crate::env::switch("EISENJOCH_RING_PRESPREAD").unwrap_or(true) {
        let type_aware = TypeAwarePlacement::build(ctx, 0, 0);
        let snapped = snap_to_tiles(ctx, cells, cell_x, cell_y, &type_aware);
        (snapped.x, snapped.y)
    } else {
        (cell_x.to_vec(), cell_y.to_vec())
    };
    unbind_movable_cells(ctx, cells);

    let mut ownership = PinOwnership::of_bound_cells(ctx);
    let shapes: Vec<ClusterShape> = cells
        .iter()
        .map(|&cell| ClusterShape::of(ctx, cell))
        .collect();
    let centre_of = |i: usize| (cell_x[i].round() as i32, cell_y[i].round() as i32);
    let mut rejects = Rejects::default();
    let mut total_displacement = 0.0;

    for (&cell_type, members) in &group_by_type(ctx, cells) {
        if !has_bel_bucket(ctx, cell_type, members.len())? {
            continue;
        }
        let mut bels_by_tile = BelsByTile::default();
        for bel in ctx.bels_for_bucket(cell_type).filter(|b| b.is_available()) {
            let loc = bel.loc();
            bels_by_tile
                .entry((loc.x, loc.y))
                .or_default()
                .push(bel.id());
        }

        for i in sort_by_coarse_distance(members, &bels_by_tile, centre_of) {
            let cell = cells[i];
            let centre = centre_of(i);
            let mut refused: FxHashSet<BelId> = FxHashSet::default();
            loop {
                let is_legal = |bel| {
                    let fits = shapes[i].fits(ctx, &ownership, bel);
                    rejects.shared_mux += u64::from(!fits);
                    fits
                };
                let target = (cell_x[i], cell_y[i]);
                let pick = nearest_legal_bel(&bels_by_tile, centre, target, &refused, is_legal)
                    .ok_or_else(|| {
                        PlacerError::PlacementFailed(format!(
                            "No legal BEL found for cell {} of type {} near {centre:?} \
                             ({} shared-mux rejections, {} arch-validity rejections)",
                            ctx.name_of(ctx.design.cell(cell).name),
                            ctx.name_of(cell_type),
                            rejects.shared_mux,
                            rejects.arch_validity,
                        ))
                    })?;

                let bound = bind_cluster(ctx, cell, pick.bel, PlaceStrength::Placer)?;
                if !keep_if_arch_valid(ctx, &bound) {
                    rejects.arch_validity += 1;
                    refused.insert(pick.bel);
                    continue;
                }
                bels_by_tile
                    .get_mut(&pick.tile)
                    .expect("the chosen tile holds its own BEL list")
                    .swap_remove(pick.index_in_tile);
                ownership.record_all(ctx, &bound);
                total_displacement += pick.dist_sq;
                break;
            }
        }
    }

    log::info!(
        "  Legalization: {:.0}ms, rms_disp={:.2}, total_sq_disp={total_displacement:.1}, shared_mux_rejects={} arch_validity_rejects={}",
        started.elapsed().as_secs_f64() * 1000.0,
        (total_displacement / cells.len().max(1) as f64).sqrt(),
        rejects.shared_mux,
        rejects.arch_validity,
    );
    Ok(total_displacement)
}
