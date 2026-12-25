//! State shared by the sweeps, and the sweeps that move cells without a search
//! of their own.

use rayon::prelude::*;

use super::dist_cache::DistCache;
use super::evaluate::{NetCostModel, PullTerms};
use super::net_info::{CellNets, NetInfo};
use super::recorder::SweepRecorder;
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::legality::{CellValidityMask, MuxSlotTracker};
use crate::placer::opt_trans::network::{PipeNetwork, Tile};
use crate::placer::opt_trans::positions::Positions;

/// What a sweep reads.
#[derive(Clone, Copy)]
pub(super) struct SweepInputs<'a> {
    pub(super) cell_nets: &'a CellNets,
    pub(super) network: &'a PipeNetwork,
    pub(super) cfg: &'a OptTransPlacerCfg,
    pub(super) validity: &'a CellValidityMask,
    pub(super) mux_tracker: &'a MuxSlotTracker,
    pub(super) pulls: &'a PullTerms,
}

impl<'a> SweepInputs<'a> {
    pub(super) fn cost_model(
        &self,
        net_infos: &'a [NetInfo],
        dist_cache: &'a DistCache,
    ) -> NetCostModel<'a> {
        NetCostModel {
            net_infos,
            cell_nets: self.cell_nets,
            dist_cache,
            pulls: self.pulls,
            network: self.network,
            cfg: self.cfg,
            validity: self.validity,
        }
    }
}

/// What a sweep moves.
pub(super) struct SweepState<'a> {
    pub(super) net_infos: &'a mut [NetInfo],
    pub(super) positions: &'a mut Positions,
    pub(super) recorder: Option<&'a mut SweepRecorder>,
}

impl SweepState<'_> {
    /// Moves `cell` unless it is already on `to` or the tile's output-mux slots
    /// are full, and returns whether it moved.
    pub(super) fn try_move(&mut self, inputs: &SweepInputs<'_>, cell: usize, to: Tile) -> bool {
        let from = self.positions.tile(cell);
        if from == to || !inputs.mux_tracker.try_commit(cell, from, to) {
            return false;
        }
        self.place(inputs, cell, to);
        if let Some(recorder) = &mut self.recorder {
            recorder.record_move(from, to);
        }
        true
    }

    /// Puts `cell` and all of its pins on `to`, past the output-mux gate.
    pub(super) fn place(&mut self, inputs: &SweepInputs<'_>, cell: usize, to: Tile) {
        self.positions.set_tile(cell, to);
        let node = inputs.network.node_index(to.0, to.1);
        for &(net_idx, pin_idx) in &inputs.cell_nets[cell] {
            self.net_infos[net_idx].pins[pin_idx].node = node;
        }
    }

    /// Moves each cell to its own target in cell order and returns how many moved.
    pub(super) fn move_all(&mut self, inputs: &SweepInputs<'_>, targets: Vec<Tile>) -> usize {
        let mut moved = 0;
        for (cell, to) in targets.into_iter().enumerate() {
            moved += usize::from(self.try_move(inputs, cell, to));
        }
        moved
    }
}

/// Diagnostic: moves each cell to its true-HPWL optimum, ignoring the distance
/// fields, to tell objective fidelity apart from local-descent limits. HPWL is
/// piecewise-linear convex per axis, so the optimum is the median of the low and
/// high bounds of the other pins of each net.
pub(super) fn place_dcd_sweep_median(inputs: &SweepInputs<'_>, mut state: SweepState<'_>) -> usize {
    let SweepInputs {
        cell_nets,
        network,
        validity,
        ..
    } = *inputs;
    let median_tile = |cell: usize| -> Option<Tile> {
        let median = |coordinate: fn(Tile) -> i32| {
            let mut bounds: Vec<i32> = Vec::with_capacity(cell_nets[cell].len() * 2);
            for &(net_idx, pin_idx) in &cell_nets[cell] {
                let pins = state.net_infos[net_idx].pins.iter().enumerate();
                let others = || {
                    pins.clone()
                        .filter(|&(idx, _)| idx != pin_idx)
                        .map(|(_, pin)| coordinate(network.node_xy(pin.node)))
                };
                bounds.extend(others().min());
                bounds.extend(others().max());
            }
            bounds.sort_unstable();
            bounds.get(bounds.len() / 2).copied()
        };
        let tile = (median(|(x, _)| x)?, median(|(_, y)| y)?);
        validity.is_valid(cell, tile).then_some(tile)
    };
    let targets = (0..state.positions.len())
        .into_par_iter()
        .map(|cell| median_tile(cell).unwrap_or_else(|| state.positions.tile(cell)))
        .collect();
    state.move_all(inputs, targets)
}
