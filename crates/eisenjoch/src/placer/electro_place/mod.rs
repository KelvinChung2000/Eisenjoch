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
use crate::netlist::CellId;
use crate::placer::with_locked_others;

pub struct PlacerElectro;

impl super::Placer for PlacerElectro {
    type Config = ElectroPlaceCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), PlacerError> {
        place_electro(ctx, cfg)
    }
    fn place_cells(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        cells: &[CellId],
    ) -> Result<(), PlacerError> {
        let target = cells.iter().copied().collect();
        with_locked_others(ctx, &target, |ctx| place_electro(ctx, cfg))
    }
}
