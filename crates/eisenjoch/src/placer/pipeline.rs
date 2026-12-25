//! Shared pre/post phases for all placement algorithms.

use crate::context::Context;

use super::opt_trans::InitStrategy;
use super::PlacerError;
use crate::placer::validate;

pub struct PlacerPipeline;

impl PlacerPipeline {
    /// Bind every cell with `init`.
    pub fn prepare_discrete(
        ctx: &mut Context,
        seed: u64,
        init: InitStrategy,
    ) -> Result<(), PlacerError> {
        ctx.reseed_rng(seed);
        init.initial_placement(ctx)
    }

    pub fn validate(ctx: &Context) -> Result<(), PlacerError> {
        validate::validate_all_placed(ctx)?;
        validate::validate_region_constraints(ctx)?;
        validate::validate_arch_validity(ctx)?;
        Ok(())
    }
}
