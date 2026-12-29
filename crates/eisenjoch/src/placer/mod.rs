//! Placer trait and implementations.

pub mod analytic;
pub mod electro_place;
pub mod heap;
pub mod init;
pub mod land_use;
pub mod legalize;
pub mod lone_luts;
pub mod opt_trans;
pub mod phys_opt;
pub mod pipeline;
pub mod place_common;
pub mod prices;
pub mod refine;
pub mod report;
pub mod routability;
pub mod sa;
mod topological;
pub mod type_aware;
pub mod validate;

pub use phys_opt::{
    insert_hold_buffers, optimise_setup, phys_opt, HoldBufferCfg, HoldBufferStats, PhysOptStats,
    SetupOptCfg, SetupOptStats,
};
pub use refine::{refine_placement, RefineCfg, RefineDelays, RefineStats};

pub use electro_place::PlacerElectro;
pub use heap::PlacerHeap;
pub use land_use::PlacerLandUse;
pub use legalize::LegalizerKind;
pub use opt_trans::PlacerOptTrans;
pub use pipeline::PlacerPipeline;
pub use prices::{PriceMap, PricedPlacer, SitePrices, SiteResource};
pub use sa::PlacerSa;

use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::FxHashSet;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr, strum::VariantNames,
)]
#[strum(serialize_all = "snake_case")]
pub enum PlacerKind {
    Heap,
    Sa,
    OptTrans,
    LandUse,
    Electro,
}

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
    #[error("trial routes: {0}")]
    TrialRoutes(#[from] crate::router::RouterError),
    #[error(transparent)]
    ExitDelay(#[from] refine::ExitDelayError),
    #[error(transparent)]
    Setting(#[from] crate::context::BoolSettingError),
    #[error(transparent)]
    Cancelled(#[from] crate::live::Cancelled),
}

pub trait Placer {
    type Config;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), PlacerError>;

    /// Place only `cells`, treating every other placed cell as fixed.
    fn place_cells(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        cells: &[CellId],
    ) -> Result<(), PlacerError> {
        let target: FxHashSet<CellId> = cells.iter().copied().collect();
        with_locked_others(ctx, &target, |ctx| self.place(ctx, cfg))
    }
}

/// Lock every placed cell outside `target_cells` as `Fixed`, run `f`, then
/// restore the original strengths.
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
