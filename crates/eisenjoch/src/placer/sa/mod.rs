//! Simulated-annealing placer: random swaps accepted by the Metropolis
//! criterion on HPWL plus optional congestion cost. Not timing-driven.

pub mod algorithm;
pub mod config;
pub mod congestion;
pub mod swap;

pub use algorithm::place_sa;
pub use config::PlacerSaCfg;
pub use congestion::CongestionCache;
pub use swap::{revert_swap, try_swap, SwapResult};

use crate::context::Context;

pub struct PlacerSa;

impl super::Placer for PlacerSa {
    type Config = PlacerSaCfg;

    fn place(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), super::PlacerError> {
        place_sa(ctx, cfg)
    }
}
