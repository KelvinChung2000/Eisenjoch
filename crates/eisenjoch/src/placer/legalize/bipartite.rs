//! Legalization by minimum-cost bipartite matching (Jonker-Volgenant). The matching sees
//! one BEL per cell, so a cell whose match turns out illegal takes the nearest legal BEL.

use crate::chipdb::BelId;
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;

use ndarray::Array2;

use super::common::{
    bind_cluster, distance_sq, group_by_type, has_bel_bucket, keep_if_arch_valid,
    unbind_movable_cells, ClusterShape, PinOwnership,
};
use super::greedy::bind_nearest;

/// The cost matrix is dense, so a larger cell type would exhaust memory.
const MAX_CELLS_PER_TYPE: usize = 10_000;

pub(super) fn legalize_bipartite(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    unbind_movable_cells(ctx, cells);

    let mut ownership = PinOwnership::of_bound_cells(ctx);
    let shapes: Vec<ClusterShape> = cells
        .iter()
        .map(|&cell| ClusterShape::of(ctx, cell))
        .collect();
    let mut groups: Vec<(IdString, Vec<usize>)> = group_by_type(ctx, cells).into_iter().collect();
    for (_, members) in &mut groups {
        members.sort_by_key(|&i| !shapes[i].has_children());
    }
    groups.sort_by_key(|(_, members)| !shapes[members[0]].has_children());

    let farthest = f64::from(ctx.chipdb().width() + ctx.chipdb().height()).powi(2);
    let mut total_displacement = 0.0;
    for (cell_type, members) in groups {
        let n_cells = members.len();
        if n_cells > MAX_CELLS_PER_TYPE {
            return Err(PlacerError::PlacementFailed(format!(
                "Cell type {} has {n_cells} cells and bipartite legalisation takes at most \
                 {MAX_CELLS_PER_TYPE}. Use pin_access, sorted or ring",
                ctx.name_of(cell_type),
            )));
        }
        if !has_bel_bucket(ctx, cell_type, n_cells)? {
            continue;
        }

        let bels: Vec<(BelId, i32, i32)> = ctx
            .bels_for_bucket(cell_type)
            .filter(|bel| bel.is_available())
            .map(|bel| (bel.id(), bel.loc().x, bel.loc().y))
            .collect();
        if bels.len() < n_cells {
            return Err(PlacerError::NoBelsAvailable(format!(
                "{} (need {n_cells} BELs but only {} available)",
                ctx.name_of(cell_type),
                bels.len(),
            )));
        }

        let no_fit = farthest * bels.len() as f64;
        let mut square_costs = Array2::<f64>::zeros((bels.len(), bels.len()));
        for (row, &i) in members.iter().enumerate() {
            for (column, &(bel, x, y)) in bels.iter().enumerate() {
                let fits = !shapes[i].has_children() || shapes[i].fits(ctx, &ownership, bel);
                let distance = distance_sq(x, y, cell_x[i], cell_y[i]);
                square_costs[[row, column]] = if fits { distance } else { no_fit };
            }
        }
        let (column_of_row, _) = lapjv::lapjv(&square_costs)
            .map_err(|e| PlacerError::PlacementFailed(format!("LAPJV solver failed: {e:?}")))?;

        let mut unmatched = Vec::new();
        for (&i, &column) in members.iter().zip(&column_of_row) {
            let (bel, x, y) = bels[column];
            if !ctx.bel(bel).is_available() || !shapes[i].fits(ctx, &ownership, bel) {
                unmatched.push(i);
                continue;
            }
            let bound = bind_cluster(ctx, cells[i], bel, PlaceStrength::Placer)?;
            if keep_if_arch_valid(ctx, &bound) {
                ownership.record_all(ctx, &bound);
                total_displacement += distance_sq(x, y, cell_x[i], cell_y[i]);
            } else {
                unmatched.push(i);
            }
        }
        for i in unmatched {
            let position = (cell_x[i], cell_y[i]);
            total_displacement +=
                bind_nearest(ctx, &mut ownership, &shapes[i], cells[i], position)?;
        }
    }
    Ok(total_displacement)
}
