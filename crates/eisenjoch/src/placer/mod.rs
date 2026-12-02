//! Placer trait and implementations.

pub mod analytic;
pub mod electro_place;
pub mod heap;
pub mod init;
pub mod legalize;
pub mod opt_trans;
pub mod pipeline;
pub mod place_common;
pub mod refine;
pub mod report;
pub mod routability;
pub mod sa;
pub mod type_aware;
pub mod validate;

pub use refine::{refine_placement, RefineCfg, RefineStats};

pub use electro_place::PlacerElectro;
pub use heap::PlacerHeap;
pub use legalize::Legalizer;
pub use opt_trans::PlacerOptTrans;
pub use pipeline::{PlacerPipeline, PlacerSetup};
pub use sa::PlacerSa;

use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::FxHashSet;

/// Errors that can occur during placement.
#[derive(Debug, thiserror::Error)]
pub enum PlacerError {
    #[error("No valid BELs available for cell type {0}")]
    NoBelsAvailable(String),
    #[error("Placement failed: {0}")]
    PlacementFailed(String),
    #[error("Initial placement failed: could not place cell {0}")]
    InitialPlacementFailed(String),
    #[error("timing analysis: {0}")]
    Timing(#[from] crate::sta::StaSessionError),
    #[error(transparent)]
    Cancelled(#[from] crate::live::Cancelled),
}

/// Trait for placement algorithms.
pub trait Placer {
    type Config;

    /// Full placement of all unplaced cells.
    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), PlacerError>;

    /// Place only the specified cells, treating all other placed cells as fixed.
    ///
    /// Default: returns error indicating incremental placement is not supported.
    /// Algorithms that naturally handle locked cells can delegate to `place()`.
    fn place_cells(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        cells: &[CellId],
    ) -> Result<(), PlacerError> {
        let _ = (ctx, cfg, cells);
        Err(PlacerError::PlacementFailed(
            "incremental placement not supported by this algorithm".into(),
        ))
    }
}

/// Lock all placed cells NOT in the given set, run a closure, then restore strengths.
///
/// Used by incremental placement: cells outside the target set are temporarily
/// locked as `Fixed` so the placer treats them as immovable.
pub(crate) fn with_locked_others<F>(
    ctx: &mut Context,
    target_cells: &FxHashSet<CellId>,
    f: F,
) -> Result<(), PlacerError>
where
    F: FnOnce(&mut Context) -> Result<(), PlacerError>,
{
    let mut restore_list: Vec<(CellId, PlaceStrength)> = Vec::new();
    for (ci, cell) in ctx.design.iter_alive_cells() {
        if !target_cells.contains(&ci) && cell.bel.is_some() && !cell.bel_strength.is_locked() {
            restore_list.push((ci, cell.bel_strength));
        }
    }

    for &(ci, _) in &restore_list {
        let bel = ctx.design.cell(ci).bel;
        ctx.design.cell_edit(ci).set_bel(bel, PlaceStrength::Fixed);
    }

    let result = f(ctx);

    for (ci, original_strength) in restore_list {
        let bel = ctx.design.cell(ci).bel;
        ctx.design.cell_edit(ci).set_bel(bel, original_strength);
    }

    result
}
