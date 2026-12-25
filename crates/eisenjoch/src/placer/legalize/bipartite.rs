//! Legalization by minimum-cost bipartite matching (Jonker-Volgenant).

use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;

use ndarray::Array2;

use super::common::{
    bind_cluster, distance_sq, group_by_type, has_bel_bucket, unbind_movable_cells,
};

/// The cost matrix is dense, so a larger cell type would exhaust memory.
const MAX_CELLS_PER_TYPE: usize = 10_000;

pub(super) fn legalize_bipartite(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    unbind_movable_cells(ctx, cells);

    let mut total_displacement = 0.0;
    for (&cell_type, members) in &group_by_type(ctx, cells) {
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

        let mut square_costs = Array2::<f64>::zeros((bels.len(), bels.len()));
        for (row, &i) in members.iter().enumerate() {
            for (column, &(_, x, y)) in bels.iter().enumerate() {
                square_costs[[row, column]] = distance_sq(x, y, cell_x[i], cell_y[i]);
            }
        }
        let (column_of_row, _) = lapjv::lapjv(&square_costs)
            .map_err(|e| PlacerError::PlacementFailed(format!("LAPJV solver failed: {e:?}")))?;

        for (&i, &column) in members.iter().zip(&column_of_row) {
            let (bel, x, y) = bels[column];
            total_displacement += distance_sq(x, y, cell_x[i], cell_y[i]);
            bind_cluster(ctx, cells[i], bel, PlaceStrength::Placer)?;
        }
    }
    Ok(total_displacement)
}
