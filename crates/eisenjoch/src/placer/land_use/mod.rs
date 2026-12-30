//! Land-use and transport equilibrium placer.

mod algorithm;
mod config;
mod control_sets;
mod interaction;
mod sinkhorn;
mod timing;
mod transform;
mod zones;

pub use algorithm::place_land_use;
pub use config::{
    AnnealCfg, CriticalityEstimate, LandUseCfg, LutCapacity, SinkhornCfg, SiteGrouping, TimingTerm,
    TimingWeighting,
};

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;

fn failed(msg: impl Into<String>) -> PlacerError {
    PlacerError::PlacementFailed(msg.into())
}

pub struct PlacerLandUse;

impl super::Placer for PlacerLandUse {
    type Config = LandUseCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), PlacerError> {
        place_land_use(ctx, cfg)
    }

    fn place_cells(
        &self,
        _: &mut Context,
        _: &Self::Config,
        _: &[CellId],
    ) -> Result<(), PlacerError> {
        Err(failed(
            "land_use cannot place a subset of the cells. Use heap, sa, electro or opt_trans",
        ))
    }
}
