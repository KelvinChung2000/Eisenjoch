//! Legalization: continuous cell positions to discrete BEL bindings.

pub(crate) mod bel_grid;
pub mod bipartite;
pub mod common;
pub mod greedy;
mod pin_access;
pub mod ring;
pub mod snap;
pub mod sorted;

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::type_aware::TypeAwarePlacement;
use crate::placer::PlacerError;

pub use bipartite::{BipartiteLegalizer, DistanceCost, LegalizeCost};
pub use greedy::{legalize_electro, GreedyLegalizer};
pub use ring::{legalize_ring, RingLegalizer};
pub use snap::{snap_to_clb_grid, SnapLegalizer};
pub use sorted::{sorted_legalize, SortedLegalizer};

/// Rebind every movable cell, cluster children included, to a valid BEL near its
/// continuous position. Returns total squared displacement.
pub trait Legalizer {
    fn legalize(
        &self,
        ctx: &mut Context,
        idx_to_cell: &[CellId],
        cell_x: &[f64],
        cell_y: &[f64],
        type_aware: &TypeAwarePlacement,
    ) -> Result<f64, PlacerError>;
}

/// Fails with [`PlacerError::PlacementFailed`] when `name` names no legaliser.
pub fn create_legalizer(name: &str) -> Result<Box<dyn Legalizer>, PlacerError> {
    Ok(match name {
        "ring" => Box::new(RingLegalizer {
            x_offset: 0.0,
            y_offset: 0.0,
        }),
        "pin_access" => Box::new(sorted::PinAccessLegalizer),
        "sorted" => Box::new(SortedLegalizer),
        "bipartite" => Box::new(BipartiteLegalizer {
            cost: Box::new(DistanceCost),
            lap_max_cells: 10000,
        }),
        "greedy" => Box::new(GreedyLegalizer),
        "snap" => Box::new(SnapLegalizer),
        other => {
            return Err(PlacerError::PlacementFailed(format!(
                "legalization={other:?} is not a legaliser: use pin_access, sorted, ring, bipartite, greedy or snap"
            )))
        }
    })
}

/// `EISENJOCH_LEG_TIMERS`: print per-phase legalisation timings to stderr.
pub(crate) fn leg_timers() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env::flag("EISENJOCH_LEG_TIMERS"))
}

/// `cell_x`/`cell_y` are physical coordinates. Returns total squared displacement.
pub fn legalize(
    ctx: &mut Context,
    idx_to_cell: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
    strategy: &str,
) -> Result<f64, PlacerError> {
    let t = std::time::Instant::now();
    let type_aware = TypeAwarePlacement::build(ctx, 0, 0);
    if leg_timers() {
        log::info!("  LEG_T type_aware: {:.3}s", t.elapsed().as_secs_f64());
    }
    let legalizer = create_legalizer(strategy)?;
    let displacement = legalizer.legalize(ctx, idx_to_cell, cell_x, cell_y, &type_aware)?;
    if leg_timers() {
        log::info!("  LEG_T legalizer: {:.3}s", t.elapsed().as_secs_f64());
    }
    common::verify_cluster_placement(ctx)?;
    if leg_timers() {
        log::info!("  LEG_T verify_cluster: {:.3}s", t.elapsed().as_secs_f64());
    }
    common::verify_shared_mux_legality(ctx)?;
    if leg_timers() {
        log::info!("  LEG_T verify_mux: {:.3}s", t.elapsed().as_secs_f64());
    }
    Ok(displacement)
}
