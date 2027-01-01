//! Greedy nearest-BEL legalization for ElectroPlace.

use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;

use rustc_hash::FxHashSet;

use super::common::{
    bind_cluster, distance_sq, keep_if_arch_valid, unbind_movable_cells, ClusterShape, PinOwnership,
};

/// Clusters go first, since a lone cell can take a slot that only one cluster fits.
pub(crate) fn legalize_electro(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    unbind_movable_cells(ctx, cells);
    let mut ownership = PinOwnership::of_bound_cells(ctx);
    let (clusters, lone): (Vec<usize>, Vec<usize>) =
        (0..cells.len()).partition(|&i| ctx.design.cell(cells[i]).cluster.is_some());
    clusters.into_iter().chain(lone).try_fold(0.0, |total, i| {
        let shape = ClusterShape::of(ctx, cells[i]);
        let position = (cell_x[i], cell_y[i]);
        Ok(total + bind_nearest(ctx, &mut ownership, &shape, cells[i], position)?)
    })
}

/// Bind `cell` and its cluster children to the nearest BEL where all of them are legal.
/// Returns the squared distance from `position`.
pub(super) fn bind_nearest(
    ctx: &mut Context,
    ownership: &mut PinOwnership,
    shape: &ClusterShape,
    cell: CellId,
    (x, y): (f64, f64),
) -> Result<f64, PlacerError> {
    let cell_type = ctx.design.cell(cell).cell_type;
    let mut refused: FxHashSet<BelId> = FxHashSet::default();
    loop {
        let mut nearest = None;
        let mut nearest_dist = f64::INFINITY;
        for bel in ctx.bels_for_bucket(cell_type).filter(|b| b.is_available()) {
            let loc = bel.loc();
            let dist = distance_sq(loc.x, loc.y, x, y);
            if dist < nearest_dist
                && !refused.contains(&bel.id())
                && shape.fits(ctx, ownership, bel.id())
            {
                nearest_dist = dist;
                nearest = Some(bel.id());
            }
        }
        let bel = nearest.ok_or_else(|| {
            PlacerError::NoBelsAvailable(format!(
                "{} (no legal BEL for cell {})",
                ctx.name_of(cell_type),
                ctx.name_of(ctx.design.cell(cell).name),
            ))
        })?;
        let bound = bind_cluster(ctx, cell, bel, PlaceStrength::Placer)?;
        if keep_if_arch_valid(ctx, &bound) {
            ownership.record_all(ctx, &bound);
            return Ok(nearest_dist);
        }
        refused.insert(bel);
    }
}
