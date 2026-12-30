//! Land-use and transport equilibrium placer.

mod algorithm;
pub mod config;
mod control_sets;
mod interaction;
mod sinkhorn;
mod timing;
mod transform;
mod zones;

pub use algorithm::place_land_use;
pub use config::{
    AnnealCfg, CriticalityEstimate, LandUseCfg, LutSites, SinkhornCfg, SliceGrouping, TimingTerm,
    TimingUpdate, TimingWeighting,
};

use crate::context::Context;
use crate::placer::PlacerError;

pub struct PlacerLandUse;

impl super::Placer for PlacerLandUse {
    type Config = LandUseCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), PlacerError> {
        place_land_use(ctx, cfg)
    }
}
