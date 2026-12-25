//! Beckmann optimal transport placer.
//!
//! Uses per-net Dial-logit soft path costs over a BPR pipe network, then
//! moves cells with discrete coordinate descent.

mod algorithm;
pub mod config;
mod coord_descent;
mod displacement;
mod fsm;
mod legality;
mod network;
mod path_solver;
mod positions;
mod region_min;
mod report;
mod resistance;
mod tile_cache;

pub use algorithm::place_opt_trans;
pub use config::{GraphModel, InitStrategy, OptTransPlacerCfg, PathModel, SweepMode};

use rustc_hash::FxHashSet;

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;

pub struct PlacerOptTrans;

impl super::Placer for PlacerOptTrans {
    type Config = OptTransPlacerCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), PlacerError> {
        place_opt_trans(ctx, cfg)
    }

    fn place_cells(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        cells: &[CellId],
    ) -> Result<(), PlacerError> {
        let target: FxHashSet<CellId> = cells.iter().copied().collect();
        super::with_locked_others(ctx, &target, |ctx| place_opt_trans(ctx, cfg))
    }
}
