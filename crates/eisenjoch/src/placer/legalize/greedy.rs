//! Greedy nearest-BEL legalization for ElectroPlace.

use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;

use super::common::{bind_cluster, distance_sq, unbind_movable_cells};

pub(crate) fn legalize_electro(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    unbind_movable_cells(ctx, cells);

    let mut total_displacement = 0.0;
    for (i, &cell_id) in cells.iter().enumerate() {
        let cell_type = ctx.design.cell(cell_id).cell_type;
        let mut nearest = None;
        let mut nearest_dist = f64::INFINITY;
        for bel in ctx.bels_for_bucket(cell_type).filter(|b| b.is_available()) {
            let loc = bel.loc();
            let dist = distance_sq(loc.x, loc.y, cell_x[i], cell_y[i]);
            if dist < nearest_dist {
                nearest_dist = dist;
                nearest = Some(bel.id());
            }
        }

        let bel = nearest
            .ok_or_else(|| PlacerError::NoBelsAvailable(ctx.name_of(cell_type).to_owned()))?;
        bind_cluster(ctx, cell_id, bel, PlaceStrength::Placer)?;
        total_displacement += nearest_dist;
    }
    Ok(total_displacement)
}
