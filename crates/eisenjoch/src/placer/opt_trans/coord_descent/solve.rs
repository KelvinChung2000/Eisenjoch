//! Per-net solves that fill the distance cache, windowed across threads, and
//! the pipe-field updates (cost, usage, history) between sweeps.

use rayon::prelude::*;

use super::bresenham::solve_all_nets_bresenham_logit;
use super::dist_cache::{manhattan, DistRow};
use super::net_info::NetInfo;
use super::solve_stats::SolveStats;
use crate::placer::opt_trans::config::{GraphModel, OptTransPlacerCfg, PathModel};
use crate::placer::opt_trans::displacement::DisplacementTable;
use crate::placer::opt_trans::network::{cost_to_int, PipeNetwork};
use crate::placer::opt_trans::path_solver::{
    auto_batch_size, DialLogitResult, NetSolver, PathSolverWorkspace, WorkspacePool,
};
use crate::placer::opt_trans::report::mebibytes;
use crate::placer::opt_trans::resistance::effective_capacity;
use crate::placer::opt_trans::tile_cache::SpanCostTable;

#[derive(Clone, Copy)]
pub(super) struct SolveInputs<'a> {
    pub(super) network: &'a PipeNetwork,
    pub(super) net_infos: &'a [NetInfo],
    pub(super) cfg: &'a OptTransPlacerCfg,
    pub(super) solve_pool: &'a rayon::ThreadPool,
    pub(super) ws_pool: &'a WorkspacePool,
    pub(super) displacement: Option<&'a DisplacementTable>,
}

#[derive(Default)]
pub(super) struct SolveOutcome {
    /// Per pipe; empty unless the pass collects usage.
    pub(super) edge_usage: Vec<f64>,
    pub(super) energy: f64,
    pub(super) stats: SolveStats,
}

/// Which side of a solve the caller needs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SolvePass {
    /// Distance labels for the coming sweep.
    Labels,
    /// Pipe usage and energy of the swept positions. The Dial-logit model also
    /// leaves labels, which serve as the next iteration's label pass.
    Usage,
}

/// `rows` holds one distance row per net.
pub(super) fn solve_all_nets(
    inputs: &SolveInputs<'_>,
    rows: &mut [DistRow],
    pass: SolvePass,
) -> SolveOutcome {
    match inputs.cfg.path_model {
        PathModel::BresenhamLogit => solve_all_nets_bresenham_logit(inputs, rows, pass),
        PathModel::DialLogit => solve_all_nets_dial_logit(inputs, rows, pass),
    }
}

fn solve_all_nets_dial_logit(
    inputs: &SolveInputs<'_>,
    rows: &mut [DistRow],
    pass: SolvePass,
) -> SolveOutcome {
    let SolveInputs {
        network,
        cfg,
        ws_pool,
        displacement,
        ..
    } = *inputs;
    let solver = NetSolver {
        network,
        cfg: &cfg.path_solver,
        displacement,
        collect_usage: pass == SolvePass::Usage,
    };
    let hub_labels = cfg.uses_hub_labels();
    let outcome = solve_windowed(
        inputs,
        rows,
        pass,
        || ws_pool.checkout(),
        |ws, info, row, out| {
            let result = if hub_labels {
                solve_from_hub(&solver, info, ws, &mut out.stats)
            } else {
                solver.solve(info.driver_node(), &unit_demand_over_sinks(info), ws)
            };
            out.stats.record_search(&result);
            out.stats
                .record_net(info.sinks().len(), ws.settle_order.len(), &result);
            if hub_labels {
                let one_wire_per_net = |&(pipe, load): &(u32, f64)| (pipe, load.min(1.0));
                out.flows
                    .extend(ws.edge_flows().iter().map(one_wire_per_net));
            } else {
                out.flows.extend_from_slice(ws.edge_flows());
            }
            write_dist_row(row, info, network, cfg.cache_radius, ws);
            info.path_weight * result.energy
        },
    );
    if pass == SolvePass::Usage {
        let (workspaces, bytes) = ws_pool.pool_stats();
        log::info!(
            "MEM_POOL: workspaces={workspaces} workspace_mb={:.0} n_pipes={}",
            mebibytes(bytes),
            network.pipes.len(),
        );
    }
    outcome
}

/// Every terminal needs a physical branch to the meeting point. That point can
/// lie on a disconnected routing island, in which case the search starts again
/// from the driver.
fn solve_from_hub(
    solver: &NetSolver<'_>,
    info: &NetInfo,
    ws: &mut PathSolverWorkspace,
    stats: &mut SolveStats,
) -> DialLogitResult {
    let demands: Vec<(usize, f64)> = info.pins.iter().map(|pin| (pin.node, 1.0)).collect();
    let hub = info.terminal_hub(solver.network);
    let result = solver.solve(hub, &demands, ws);
    if hub == info.driver_node() || result.missing_demand <= 0.0 {
        return result;
    }
    stats.record_search(&result);
    solver.solve(info.driver_node(), &demands, ws)
}

/// One unit of demand split evenly over the sink pins.
fn unit_demand_over_sinks(info: &NetInfo) -> Vec<(usize, f64)> {
    let per_sink = 1.0 / info.sinks().len() as f64;
    info.sinks()
        .iter()
        .map(|pin| (pin.node, per_sink))
        .collect()
}

/// Solves one net from its driver and replaces its row, so later cells see the
/// live field. Touches only `row` and `ws`, so disjoint rows refresh in parallel.
pub(super) fn refresh_dist_row(
    row: &mut DistRow,
    info: &NetInfo,
    network: &PipeNetwork,
    cfg: &OptTransPlacerCfg,
    ws: &mut PathSolverWorkspace,
) {
    let solver = NetSolver {
        network,
        cfg: &cfg.path_solver,
        displacement: None,
        collect_usage: false,
    };
    solver.solve(info.driver_node(), &unit_demand_over_sinks(info), ws);
    write_dist_row(row, info, network, cfg.cache_radius, ws);
}

/// Nets per solve thread between two usage merges. The `(pipe, flow)` pairs
/// held at once are bounded by two windows of this many nets per thread, so
/// they scale with threads × search window and not with the design.
const WINDOW_NETS_PER_THREAD: usize = 256;
const CHUNK_NETS: usize = 32;

/// One chunk of a solve window, with its nets in net order.
#[derive(Default)]
pub(super) struct ChunkOut {
    pub(super) stats: SolveStats,
    /// `(pipe, flow)` pairs.
    pub(super) flows: Vec<(u32, f64)>,
    /// One per net.
    energies: Vec<f64>,
}

/// `solve_net(ws, info, slot, chunk)` appends a net's flows and returns its
/// energy. Usage is added in net order, so it matches a one-thread run whatever
/// the chunking; energy is summed in batches. The previous window merges while
/// the next one solves.
pub(super) fn solve_windowed<T: Send, W>(
    inputs: &SolveInputs<'_>,
    slots: &mut [T],
    pass: SolvePass,
    init: impl Fn() -> W + Sync + Send,
    solve_net: impl Fn(&mut W, &NetInfo, &mut T, &mut ChunkOut) -> f64 + Sync + Send,
) -> SolveOutcome {
    let SolveInputs {
        network,
        net_infos,
        cfg,
        solve_pool,
        ..
    } = *inputs;
    assert_eq!(slots.len(), net_infos.len(), "one slot per net");
    let window = solve_pool.current_num_threads() * WINDOW_NETS_PER_THREAD;
    let batch_size = auto_batch_size(cfg.net_parallel_batch_size, net_infos.len(), solve_pool);

    let mut outcome = SolveOutcome::default();
    if pass == SolvePass::Usage {
        outcome.edge_usage = vec![0.0; network.pipes.len()];
    }
    let mut batch_energy = 0.0f64;
    let mut merged_nets = 0usize;
    let mut merge = |chunks: Vec<ChunkOut>| {
        for chunk in chunks {
            for &(pipe, flow) in &chunk.flows {
                outcome.edge_usage[pipe as usize] += flow;
            }
            for energy in chunk.energies {
                batch_energy += energy;
                merged_nets += 1;
                if merged_nets.is_multiple_of(batch_size) || merged_nets == net_infos.len() {
                    outcome.energy += batch_energy;
                    batch_energy = 0.0;
                }
            }
            outcome.stats.merge(&chunk.stats);
        }
    };
    let solve_chunk = |ws: &mut W, (infos, slots): (&[NetInfo], &mut [T])| {
        let mut chunk = ChunkOut::default();
        for (info, slot) in infos.iter().zip(slots) {
            let energy = solve_net(ws, info, slot, &mut chunk);
            chunk.energies.push(energy);
        }
        chunk
    };

    solve_pool.install(|| {
        let mut solved: Vec<ChunkOut> = Vec::new();
        for (infos, slots) in net_infos.chunks(window).zip(slots.chunks_mut(window)) {
            let previous = std::mem::take(&mut solved);
            ((), solved) = rayon::join(
                || merge(previous),
                || {
                    infos
                        .par_chunks(CHUNK_NETS)
                        .zip(slots.par_chunks_mut(CHUNK_NETS))
                        .map_init(&init, &solve_chunk)
                        .collect()
                },
            );
        }
        merge(solved);
    });
    outcome
}

/// Keeps only nodes within `radius` of a pin, the only positions DCD queries.
fn write_dist_row(
    row: &mut DistRow,
    info: &NetInfo,
    network: &PipeNetwork,
    radius: i32,
    ws: &mut PathSolverWorkspace,
) {
    let PathSolverWorkspace {
        pin_xy_scratch: pin_tiles,
        settle_order,
        dist,
        ..
    } = ws;
    pin_tiles.clear();
    pin_tiles.extend(info.pins.iter().map(|pin| network.node_xy(pin.node)));
    row.clear();
    row.reserve(settle_order.len() / 4 + 8);
    for &node in settle_order.iter() {
        let tile = network.node_xy(node);
        if pin_tiles.iter().any(|&pin| manhattan(tile, pin) <= radius) {
            row.insert(node as u32, dist[node] as f32);
        }
    }
    shrink_dist_row(row);
}

/// `clear()` keeps hashbrown's table, so a row that once ballooned would stay ballooned.
pub(super) fn shrink_dist_row(row: &mut DistRow) {
    if row.capacity() > 4 * row.len().max(8) {
        row.shrink_to_fit();
    }
}

/// Re-prices every pipe at its current usage.
pub(super) fn update_pipe_costs(
    network: &mut PipeNetwork,
    solve_pool: &rayon::ThreadPool,
    cfg: &OptTransPlacerCfg,
) {
    let model = &cfg.resistance;
    if matches!(
        cfg.graph_model,
        GraphModel::TwoLevelSpan | GraphModel::TwoLevelPip
    ) {
        network.span_costs = Some(SpanCostTable::build(network, model));
    } else {
        let PipeNetwork {
            pipes,
            pipe_costs,
            pipe_costs_int,
            ..
        } = network;
        solve_pool.install(|| {
            pipes
                .par_iter()
                .zip(pipe_costs.par_iter_mut())
                .zip(pipe_costs_int.par_iter_mut())
                .for_each(|((pipe, cost), cost_int)| {
                    *cost = model.effective_resistance(pipe).max(1e-12);
                    *cost_int = cost_to_int(*cost);
                });
        });
    }
    network.refresh_flat_edge_costs();
}

/// PathFinder `h` dual ascent, driven by raw per-iteration usage: the EMA
/// forgets, and an overflow smoothed away before it is priced never enters the
/// dual. No decay, by design.
pub(super) fn update_pipe_history(network: &mut PipeNetwork, usage: &[f64], step: f64) {
    if step <= 0.0 {
        return;
    }
    for ((pipe, history), usage) in network
        .pipes
        .iter()
        .zip(&mut network.pipe_history)
        .zip(usage)
    {
        let capacity = effective_capacity(pipe);
        if capacity > 0.0 && *usage > capacity {
            *history += step * pipe.base_resistance * ((usage - capacity) / capacity);
        }
    }
}

/// The history reads the raw usage, so it goes first, before the EMA blends it.
pub(super) fn apply_usage_for_next_iter(
    network: &mut PipeNetwork,
    usage: &[f64],
    cfg: &OptTransPlacerCfg,
    solve_pool: &rayon::ThreadPool,
) {
    update_pipe_history(network, usage, cfg.hardening_step);
    let alpha = cfg.blend_alpha;
    solve_pool.install(|| {
        network
            .pipes
            .par_iter_mut()
            .zip(usage.par_iter())
            .for_each(|(pipe, &new_usage)| {
                pipe.net_count = alpha * pipe.net_count + (1.0 - alpha) * new_usage;
            });
    });
}
