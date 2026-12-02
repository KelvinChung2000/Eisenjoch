//! Post-placement checks: every cell placed, inside its region, on a BEL the
//! architecture accepts.

use super::PlacerError;
use crate::context::Context;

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
