//! Shared pre/post phases for all placement algorithms.

use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::FxHashMap;

use super::opt_trans::InitStrategy;
use super::PlacerError;
use crate::placer::init;
use crate::placer::validate;

/// Movable cells and their initial positions, returned by [`PlacerPipeline::prepare`].
pub struct PlacerSetup {
    pub cell_to_idx: FxHashMap<CellId, usize>,
    pub idx_to_cell: Vec<CellId>,
    pub cell_x: Vec<f64>,
    pub cell_y: Vec<f64>,
}

pub struct PlacerPipeline;

impl PlacerPipeline {
    pub fn prepare(ctx: &mut Context, seed: u64) -> Result<PlacerSetup, PlacerError> {
        ctx.reseed_rng(seed);
        init::initial_placement(ctx)?;
        let (cell_to_idx, idx_to_cell) = init::collect_movable_cells(ctx);
        let mut cell_x = vec![0.0; idx_to_cell.len()];
        let mut cell_y = vec![0.0; idx_to_cell.len()];
        init::init_positions_from_bels(ctx, &idx_to_cell, &mut cell_x, &mut cell_y);
        Ok(PlacerSetup {
            cell_to_idx,
            idx_to_cell,
            cell_x,
            cell_y,
        })
    }

    /// Bind every cell with `init`, for placers that don't need continuous positions.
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
