//! Legalization: continuous cell positions to discrete BEL bindings.

mod bel_grid;
mod bipartite;
pub(crate) mod common;
mod greedy;
mod pin_access;
mod ring;
mod snap;
mod sorted;

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;
use std::time::Instant;

pub(crate) use greedy::legalize_electro;

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[strum(serialize_all = "snake_case")]
pub enum LegalizerKind {
    /// Nearest-site placement, ranking sites within the first tile by pin access.
    #[default]
    PinAccess,
    Sorted,
    Ring,
    Bipartite,
    Greedy,
    Snap,
}

struct PhaseTimer(Instant);

impl PhaseTimer {
    fn start() -> Self {
        Self(Instant::now())
    }

    /// `EISENJOCH_LEG_TIMERS`: log the time since the start when a phase ends.
    fn log(&self, phase: &str) {
        if crate::env::flag("EISENJOCH_LEG_TIMERS") {
            log::info!("  LEG_T {phase}: {:.3}s", self.0.elapsed().as_secs_f64());
        }
    }
}

/// Rebind every cell of `cells` with its cluster children to a valid BEL near its
/// continuous position, in physical coordinates. Then check the result. `cells`
/// holds cluster roots and lone cells. Returns total squared displacement.
pub fn legalize(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
    kind: LegalizerKind,
) -> Result<f64, PlacerError> {
    let timer = PhaseTimer::start();
    let displacement = match kind {
        LegalizerKind::PinAccess => sorted::legalize_by_pin_access(ctx, cells, cell_x, cell_y),
        LegalizerKind::Sorted => sorted::legalize_sorted(ctx, cells, cell_x, cell_y),
        LegalizerKind::Ring => ring::legalize_ring(ctx, cells, cell_x, cell_y),
        LegalizerKind::Bipartite => bipartite::legalize_bipartite(ctx, cells, cell_x, cell_y),
        LegalizerKind::Greedy => legalize_electro(ctx, cells, cell_x, cell_y),
        LegalizerKind::Snap => snap::legalize_snap(ctx, cells, cell_x, cell_y),
    }?;
    timer.log("legalizer");
    common::verify_cluster_placement(ctx)?;
    timer.log("verify_cluster");
    common::verify_shared_mux_legality(ctx)?;
    timer.log("verify_mux");
    Ok(displacement)
}
