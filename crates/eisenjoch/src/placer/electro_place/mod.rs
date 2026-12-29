//! RePlAce-style analytical placer following upstream `placer_static.cc`:
//! Nesterov descent on weighted-average wirelength plus a DCT density penalty.

mod algorithm;
pub mod config;
mod density;
mod wirelength;

pub use algorithm::place_electro;
pub use config::ElectroPlaceCfg;

use super::PlacerError;
use crate::context::Context;

pub struct PlacerElectro;

impl super::Placer for PlacerElectro {
    type Config = ElectroPlaceCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), PlacerError> {
        place_electro(ctx, cfg)
    }
}
