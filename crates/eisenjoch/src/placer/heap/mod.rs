//! HeAP analytical placer: quadratic wirelength solve, per-bucket cut-based
//! spreading ported from nextpnr, then legalization onto BELs of matching type.

mod algorithm;
mod analytical;
mod config;
mod legalize;
mod spreading;
mod state;

pub use algorithm::place_heap;
pub use config::PlacerHeapCfg;
pub use state::HeapState;

use crate::context::Context;

pub struct PlacerHeap;

impl super::Placer for PlacerHeap {
    type Config = PlacerHeapCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), super::PlacerError> {
        place_heap(ctx, cfg)
    }
}
