//! Best-first branch-and-bound over the region-minimum pyramids, the Jacobi
//! sweep built on it and its optional swap moves.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::cell_order::topological_order;
use super::dist_cache::DistCache;
use super::evaluate::NetCostModel;
use super::net_info::DRIVER_PIN;
use super::sweep::{SweepInputs, SweepState};
use crate::placer::opt_trans::network::Tile;
use crate::placer::opt_trans::region_min::RegionMinPyramid;
use crate::placer::opt_trans::report::Report;

/// A pyramid cell to expand. Ordered so that a max-heap pops the lowest bound,
/// ties to the finer level.
#[derive(Copy, Clone)]
struct BbNode {
    bound: f64,
    level: i32,
    cell: Tile,
}

impl Ord for BbNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .bound
            .total_cmp(&self.bound)
            .then_with(|| other.level.cmp(&self.level))
    }
}

impl PartialOrd for BbNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for BbNode {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for BbNode {}

pub(super) struct TiedOptima {
    /// Every tile tied at the lowest cost, `start` only if nothing beats its full
    /// cost. The labels alone price the others, so the list can be empty.
    pub(super) tiles: Vec<Tile>,
    pub(super) cost: f64,
    evaluations: usize,
}

/// The tiles a full grid scan would find cheapest under the frozen labels,
/// `start` among them if nothing beats it. Bounds are admissible, so nothing
/// can improve once the heap top exceeds the best cost.
pub(super) fn branch_and_bound(
    model: &NetCostModel<'_>,
    pyramids: &[RegionMinPyramid],
    cell: usize,
    start: Tile,
) -> TiedOptima {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        ..
    } = *model;
    let start_cost = model.cost(cell, start);
    let mut optima = TiedOptima {
        tiles: vec![start],
        cost: start_cost,
        evaluations: 0,
    };
    let nets = &model.cell_nets[cell];
    let Some(&(any_net, _)) = nets.first() else {
        return optima;
    };
    let priced_nets: Vec<(usize, f64)> = nets
        .iter()
        .filter(|&&(_, pin_idx)| pin_idx != DRIVER_PIN)
        .map(|&(net_idx, _)| (net_idx, net_infos[net_idx].path_weight))
        .collect();
    let lower_bound = |level: i32, (x, y): Tile| {
        let mut bound = 0.0;
        for &(net_idx, weight) in &priced_nets {
            let minimum = if level == 0 {
                dist_cache.get(net_idx, network.node_index(x, y), (x, y))
            } else {
                f64::from(pyramids[net_idx].at(level, x, y))
            };
            if !minimum.is_finite() {
                return f64::INFINITY;
            }
            bound += weight * minimum;
        }
        bound
    };

    let pyramid = &pyramids[any_net];
    let mut queue: BinaryHeap<BbNode> = BinaryHeap::new();
    let push = |queue: &mut BinaryHeap<BbNode>, best_cost: f64, level: i32, cell: Tile| {
        let bound = lower_bound(level, cell);
        if bound.is_finite() && bound <= best_cost {
            queue.push(BbNode { bound, level, cell });
        }
    };
    push(&mut queue, optima.cost, pyramid.max_level(), (0, 0));
    while let Some(BbNode { bound, level, cell }) = queue.pop() {
        if bound > optima.cost {
            break;
        }
        if level == 0 {
            optima.evaluations += 1;
            if bound < optima.cost {
                optima.cost = bound;
                optima.tiles.clear();
            }
            if !optima.tiles.contains(&cell) {
                optima.tiles.push(cell);
            }
            continue;
        }
        let (width, height) = pyramid.dims(level - 1);
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let child = (2 * cell.0 + dx, 2 * cell.1 + dy);
            if child.0 < width && child.1 < height {
                push(&mut queue, optima.cost, level - 1, child);
            }
        }
    }
    if start_cost > optima.cost {
        optima.tiles.retain(|&tile| tile != start);
    }
    optima
}

/// Cells search in parallel against the frozen field and commit in topological
/// order. A cell stays put when its tile is among the tied optima.
pub(super) fn place_dcd_sweep_jacobi_bb(
    inputs: &SweepInputs<'_>,
    mut state: SweepState<'_>,
    dist_cache: &DistCache,
    pyramids: &[RegionMinPyramid],
) -> usize {
    let n_cells = state.positions.len();
    let order = topological_order(state.net_infos, n_cells);
    let model = inputs.cost_model(state.net_infos, dist_cache);
    let optima: Vec<TiedOptima> = (0..n_cells)
        .into_par_iter()
        .map(|cell| branch_and_bound(&model, pyramids, cell, state.positions.tile(cell)))
        .collect();

    let mut moved = 0usize;
    for &cell in &order {
        let tiles = &optima[cell].tiles;
        if tiles.contains(&state.positions.tile(cell)) {
            continue;
        }
        moved +=
            usize::from(first_choice_then_ties(tiles).any(|to| state.try_move(inputs, cell, to)));
    }
    if inputs.cfg.swap_moves {
        moved += swap_into_occupied_tiles(inputs, &mut state, dist_cache, &order, &optima);
    }
    if inputs.cfg.diagnostics.wants(Report::BranchBoundStats) {
        log::info!(
            "    bb: moved={moved} total_evals={} cells_with_ties={}",
            optima.iter().map(|o| o.evaluations).sum::<usize>(),
            optima.iter().filter(|o| o.tiles.len() > 1).count(),
        );
    }
    moved
}

/// The first tile in x-then-y order, then every tied tile in the order the
/// search found it. A rejected first choice is therefore tried, and counted as
/// rejected, twice.
fn first_choice_then_ties(tiles: &[Tile]) -> impl Iterator<Item = Tile> + '_ {
    tiles.iter().min().into_iter().chain(tiles).copied()
}

/// Swaps a cell with an occupant of the optimum it could not take, on a strict
/// decrease of the frozen-field cost. Returns how many pairs swapped.
fn swap_into_occupied_tiles(
    inputs: &SweepInputs<'_>,
    state: &mut SweepState<'_>,
    dist_cache: &DistCache,
    order: &[usize],
    optima: &[TiedOptima],
) -> usize {
    let SweepInputs {
        cell_nets,
        mux_tracker,
        ..
    } = *inputs;
    let mut occupants: FxHashMap<Tile, Vec<usize>> = FxHashMap::default();
    for cell in (0..cell_nets.len()).filter(|&cell| !cell_nets[cell].is_empty()) {
        occupants
            .entry(state.positions.tile(cell))
            .or_default()
            .push(cell);
    }
    let shares_net = |a: usize, b: usize| {
        let nets_of_b = &cell_nets[b];
        cell_nets[a]
            .iter()
            .any(|&(net, _)| nets_of_b.iter().any(|&(other, _)| other == net))
    };

    let mut has_swapped = vec![false; cell_nets.len()];
    let (mut applied, mut attempted) = (0usize, 0usize);
    for &cell in order {
        let from = state.positions.tile(cell);
        let tiles = &optima[cell].tiles;
        if has_swapped[cell] || cell_nets[cell].is_empty() || tiles.contains(&from) {
            continue;
        }
        let Some(&to) = tiles.iter().min() else {
            continue;
        };
        let model = inputs.cost_model(state.net_infos, dist_cache);
        let (cost_now, cost_there) = (model.cost(cell, from), model.cost(cell, to));
        if !cost_now.is_finite() || !cost_there.is_finite() {
            continue;
        }
        let mut lowers_cost = |other: usize| {
            let keeps_slot_counts =
                mux_tracker.drives_external(cell) == mux_tracker.drives_external(other);
            let has_exact_delta = !shares_net(cell, other);
            if has_swapped[other] || !keeps_slot_counts || !has_exact_delta {
                return false;
            }
            let (other_now, other_there) = (model.cost(other, to), model.cost(other, from));
            if !other_now.is_finite() || !other_there.is_finite() {
                return false;
            }
            attempted += 1;
            (cost_there + other_there) - (cost_now + other_now) < -1e-9
        };
        let partner = occupants
            .get(&to)
            .and_then(|cells| cells.iter().copied().find(|&other| lowers_cost(other)));
        let Some(partner) = partner else { continue };

        for (arriving, leaving, tile) in [(cell, partner, to), (partner, cell, from)] {
            state.place(inputs, arriving, tile);
            has_swapped[arriving] = true;
            let cells = occupants.get_mut(&tile).expect("both cells were listed");
            let slot = cells.iter_mut().find(|occupant| **occupant == leaving);
            *slot.expect("both cells were listed") = arriving;
        }
        applied += 1;
    }
    log::info!("    swap_moves: applied={applied} attempted={attempted}");
    applied
}
