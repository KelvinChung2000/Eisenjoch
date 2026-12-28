//! Post-legalisation refinement, a port of upstream `placer1_refine`
//! (`common/place/placer1.cc`) that HeAP runs after strict legalisation.

mod algorithm;
mod config;
mod cost;
mod exit_delay;

pub(super) use algorithm::displaced_root_bel;
pub use algorithm::refine_placement;
pub use config::{RefineCfg, RefineDelays, RefineStats, RefineTiming};
pub use exit_delay::{ExitDelayError, ExitDelays};
