//! HeAP analytical placer: quadratic wirelength solve, per-bucket cut-based
//! spreading ported from nextpnr, then legalization onto BELs of matching type.

pub mod algorithm;
pub mod analytical;
pub mod config;
pub mod equation_system;
pub mod legalize;
pub mod spreading;
pub mod state;

pub use algorithm::count_bels_in_region;
pub use algorithm::place_heap;
pub use config::PlacerHeapCfg;
pub use state::HeapState;

use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::FxHashSet;

pub struct PlacerHeap;

impl super::Placer for PlacerHeap {
    type Config = PlacerHeapCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), super::PlacerError> {
        place_heap(ctx, cfg)
    }

    fn place_cells(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        cells: &[CellId],
    ) -> Result<(), super::PlacerError> {
        let cells_set: FxHashSet<CellId> = cells.iter().copied().collect();
        super::with_locked_others(ctx, &cells_set, |ctx| place_heap(ctx, cfg))
    }
}
