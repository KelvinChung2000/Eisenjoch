//! Two-dimensional bisection per cell, and the sweeps built on it: Jacobi,
//! sequential and coloured Gauss-Seidel.

use std::time::{Duration, Instant};

use rayon::prelude::*;

use super::cell_order::{topological_order, CellColoring};
use super::dist_cache::DistCache;
use super::evaluate::NetCostModel;
use super::net_info::DRIVER_PIN;
use super::solve::refresh_dist_row;
use super::sweep::{SweepInputs, SweepState};
use crate::placer::opt_trans::network::Tile;
use crate::placer::opt_trans::path_solver::WorkspacePool;
use crate::placer::opt_trans::report::Report;

/// Coarse seed positions per axis.
const SEEDS_PER_AXIS: i32 = 8;

/// Best tile found and the effort it took.
#[derive(Default)]
pub(super) struct Bisection {
    pub(super) best: Tile,
    pub(super) probes: usize,
    pub(super) infinite_probes: usize,
    pub(super) improvements: usize,
}

/// The stretch of one axis still under search.
struct Window {
    lo: i32,
    hi: i32,
}

impl Window {
    fn around(center: i32, reach: i32, max: i32) -> Self {
        Self {
            lo: (center - reach).max(0),
            hi: (center + reach).min(max),
        }
    }

    fn is_narrow(&self) -> bool {
        self.hi - self.lo <= 1
    }

    fn quarter(&self) -> i32 {
        ((self.hi - self.lo) / 4).max(1)
    }

    fn probe(&self, in_upper_half: bool, max: i32) -> i32 {
        if in_upper_half {
            (self.hi - self.quarter()).max(0)
        } else {
            (self.lo + self.quarter()).min(max)
        }
    }

    fn keep_half(&mut self, upper: bool) {
        let center = i32::midpoint(self.lo, self.hi);
        if upper {
            self.lo = center;
        } else {
            self.hi = center;
        }
    }

    fn shrink_around(&mut self, best: i32) {
        let quarter = self.quarter();
        self.lo = (best - quarter).max(self.lo);
        self.hi = (best + quarter).min(self.hi);
    }
}

/// A coarse seed grid over the chip picks the basin, then a quadtree refines
/// around the winner: about K² + 4·log₂(step) evaluations. The result never
/// costs more than `start`; probing quadrants couples x and y.
pub(super) fn bisect_2d(model: &NetCostModel<'_>, cell: usize, start: Tile) -> Bisection {
    let (max_x, max_y) = (model.network.width - 1, model.network.height - 1);
    let mut found = Bisection {
        best: start,
        ..Bisection::default()
    };
    let mut best_cost = model.cost(cell, start);
    let mut improves = |found: &mut Bisection, tile: Tile| {
        let cost = model.cost(cell, tile);
        found.probes += 1;
        found.infinite_probes += usize::from(!cost.is_finite());
        let is_better = cost < best_cost;
        if is_better {
            found.best = tile;
            best_cost = cost;
        }
        is_better
    };

    let seed_step = |max: i32| (f64::from(max) / f64::from(SEEDS_PER_AXIS - 1)).max(1.0);
    let (step_x, step_y) = (seed_step(max_x), seed_step(max_y));
    let seed = |i: i32, step: f64, max: i32| ((f64::from(i) * step).round() as i32).min(max);
    for j in 0..SEEDS_PER_AXIS {
        for i in 0..SEEDS_PER_AXIS {
            let tile = (seed(i, step_x, max_x), seed(j, step_y, max_y));
            found.improvements += usize::from(improves(&mut found, tile));
        }
    }

    let mut x = Window::around(found.best.0, step_x.round() as i32, max_x);
    let mut y = Window::around(found.best.1, step_y.round() as i32, max_y);
    for _ in 0..model.cfg.dcd_iters_per_cell.max(1) + 4 {
        if x.is_narrow() && y.is_narrow() {
            break;
        }
        let mut winner = None;
        for (upper_x, upper_y) in [(false, false), (true, false), (false, true), (true, true)] {
            let tile = (x.probe(upper_x, max_x), y.probe(upper_y, max_y));
            if improves(&mut found, tile) {
                winner = Some((upper_x, upper_y));
            }
        }
        if let Some((upper_x, upper_y)) = winner {
            found.improvements += 1;
            x.keep_half(upper_x);
            y.keep_half(upper_y);
        } else {
            x.shrink_around(found.best.0);
            y.shrink_around(found.best.1);
        }
    }
    found
}

/// The bisected tile, or the current one for a cell without nets.
fn bisected_tile(model: &NetCostModel<'_>, cell: usize, from: Tile) -> Tile {
    if model.cell_nets[cell].is_empty() {
        from
    } else {
        bisect_2d(model, cell, from).best
    }
}

/// All cells bisect in parallel against the frozen field, then move together.
pub(super) fn place_dcd_sweep_jacobi_bisection(
    inputs: &SweepInputs<'_>,
    mut state: SweepState<'_>,
    dist_cache: &DistCache,
) -> usize {
    let model = inputs.cost_model(state.net_infos, dist_cache);
    let targets = (0..state.positions.len())
        .into_par_iter()
        .map(|cell| bisected_tile(&model, cell, state.positions.tile(cell)))
        .collect();
    state.move_all(inputs, targets)
}

/// Cells bisect one at a time in topological order, and each move refreshes the
/// labels of the nets the cell drives. Pipe usage stays frozen until the outer
/// loop.
pub(super) fn place_dcd_sweep_sequential_bisection(
    inputs: &SweepInputs<'_>,
    mut state: SweepState<'_>,
    dist_cache: &mut DistCache,
    ws_pool: &WorkspacePool,
) -> usize {
    let SweepInputs {
        cell_nets,
        network,
        cfg,
        ..
    } = *inputs;
    let mut ws = ws_pool.checkout();
    let (mut search_time, mut refresh_time) = (Duration::ZERO, Duration::ZERO);
    let (mut moved, mut refreshes, mut driver_moves) = (0usize, 0usize, 0usize);
    for cell in topological_order(state.net_infos, state.positions.len()) {
        let search_start = Instant::now();
        let model = inputs.cost_model(state.net_infos, dist_cache);
        let target = bisected_tile(&model, cell, state.positions.tile(cell));
        search_time += search_start.elapsed();
        if !state.try_move(inputs, cell, target) {
            continue;
        }
        moved += 1;

        let refresh_start = Instant::now();
        let refreshes_before = refreshes;
        let driven = cell_nets[cell].iter().filter(|(_, pin)| *pin == DRIVER_PIN);
        for &(net_idx, _) in driven {
            let info = &state.net_infos[net_idx];
            refresh_dist_row(&mut dist_cache.rows[net_idx], info, network, cfg, &mut ws);
            refreshes += 1;
        }
        driver_moves += usize::from(refreshes > refreshes_before);
        refresh_time += refresh_start.elapsed();
    }
    if cfg.diagnostics.wants(Report::SequentialStats) {
        log::info!(
            "    seq_perf: search={:.1}ms refresh={:.1}ms n_refresh={refreshes} driver_moves={driver_moves} total_moves={moved}",
            search_time.as_secs_f64() * 1e3,
            refresh_time.as_secs_f64() * 1e3,
        );
    }
    moved
}

/// Colours run in sequence. The cells of one colour bisect in parallel against
/// labels that already hold the moves of earlier colours, then only the touched
/// nets refresh.
pub(super) fn place_dcd_sweep_colored_gs(
    inputs: &SweepInputs<'_>,
    mut state: SweepState<'_>,
    dist_cache: &mut DistCache,
    coloring: &CellColoring,
    ws_pool: &WorkspacePool,
) -> usize {
    let SweepInputs {
        cell_nets,
        network,
        cfg,
        validity,
        ..
    } = *inputs;
    let mut moved = 0usize;
    for cells in &coloring.cells_by_color {
        let model = inputs.cost_model(state.net_infos, dist_cache);
        let targets: Vec<Tile> = cells
            .par_iter()
            .map(|&cell| {
                let from = state.positions.tile(cell);
                let best = bisected_tile(&model, cell, from);
                let Some(cap) = cfg.coloring.move_cap else {
                    return best;
                };
                let capped = (
                    best.0
                        .clamp(from.0.saturating_sub(cap), from.0.saturating_add(cap)),
                    best.1
                        .clamp(from.1.saturating_sub(cap), from.1.saturating_add(cap)),
                );
                if capped == best || validity.is_valid(cell, capped) {
                    capped
                } else {
                    from
                }
            })
            .collect();

        let mut is_touched = vec![false; state.net_infos.len()];
        for (&cell, target) in cells.iter().zip(targets) {
            if state.try_move(inputs, cell, target) {
                moved += 1;
                for &(net_idx, _) in &cell_nets[cell] {
                    is_touched[net_idx] = true;
                }
            }
        }
        dist_cache
            .rows
            .par_iter_mut()
            .zip(&*state.net_infos)
            .zip(is_touched)
            .filter(|&(_, touched)| touched)
            .for_each_init(
                || ws_pool.checkout(),
                |ws, ((row, info), _)| refresh_dist_row(row, info, network, cfg, ws),
            );
    }
    moved
}
