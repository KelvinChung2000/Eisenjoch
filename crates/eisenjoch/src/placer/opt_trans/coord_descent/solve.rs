//! Per-net solves that fill the distance cache, windowed across threads, and
//! the pipe-field updates (conductance, usage, history) between sweeps.

use super::bresenham::solve_all_nets_bresenham_logit;
use super::dist_cache::{
    analytic_dist, analytic_k_seed, cache_radius_tiles, DistCache, NetInfo, ANALYTIC_PHASE,
};
use super::net_info::{net_path_weight, source_node, SolveAccum};
use crate::placer::opt_trans::config::{GraphModel, OptTransPlacerCfg, PathModel};
use crate::placer::opt_trans::network::PipeNetwork;
use crate::placer::opt_trans::path_solver::{self, PathSolverWorkspace, PathStats, WorkspacePool};
use crate::placer::opt_trans::resistance::ResistanceModel;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};

#[derive(Clone, Copy)]
pub(super) struct SolveInputs<'a> {
    pub(super) network: &'a PipeNetwork,
    pub(super) net_infos: &'a [NetInfo],
    pub(super) cfg: &'a OptTransPlacerCfg,
    pub(super) solve_pool: &'a rayon::ThreadPool,
    pub(super) ws_pool: &'a WorkspacePool,
}

/// A rectilinear 1-median minimizes the unweighted sum of terminal-to-hub
/// distances in a uniform fabric. For an even pin count, use the midpoint of the
/// median interval so a two-pin connection can move coherently at both ends.
pub(super) fn terminal_hub(info: &NetInfo, width: usize) -> usize {
    fn middle(axis: &mut [usize]) -> usize {
        let k = axis.len() / 2;
        let even = axis.len().is_multiple_of(2);
        let (lower, hi, _) = axis.select_nth_unstable(k);
        if even {
            let lo = *lower.iter().max().unwrap();
            lo + (*hi - lo) / 2
        } else {
            *hi
        }
    }
    let a = info.pins[0].node;
    if info.pins.len() == 2 {
        let b = info.pins[1].node;
        return ((a / width + b / width) / 2) * width + (a % width + b % width) / 2;
    }
    let mut axis: Vec<_> = info.pins.iter().map(|p| p.node % width).collect();
    let x = middle(&mut axis);
    axis.clear();
    axis.extend(info.pins.iter().map(|p| p.node / width));
    middle(&mut axis) * width + x
}

fn solve_all_nets_with_displacement(
    inputs: &SolveInputs<'_>,
    dist_cache: &mut DistCache,
    collect_usage: bool,
    skip_mask: Option<&[bool]>,
    displacement: Option<&crate::placer::opt_trans::displacement::DisplacementTable>,
) -> SolveAccum {
    let SolveInputs {
        network,
        net_infos,
        cfg,
        solve_pool,
        ws_pool,
    } = *inputs;
    if cfg.path_model == PathModel::BresenhamLogit {
        return solve_all_nets_bresenham_logit(
            network,
            net_infos,
            cfg,
            solve_pool,
            &mut dist_cache.rows,
            collect_usage,
        );
    }

    // Inside the leading analytic phase nothing reads the labels, so skipping
    // every net is the whole point: this is where the refresh time goes.
    let analytic_skip: Option<Vec<bool>> =
        if ANALYTIC_PHASE.load(std::sync::atomic::Ordering::Relaxed) {
            Some(vec![true; net_infos.len()])
        } else {
            None
        };
    let skip_mask = match analytic_skip.as_deref() {
        Some(m) => Some(m),
        None => skip_mask,
    };

    let hub_labels = dist_cache.hub_labels;
    let batch_size =
        path_solver::auto_batch_size(cfg.net_parallel_batch_size, net_infos.len(), solve_pool);

    assert_eq!(
        dist_cache.rows.len(),
        net_infos.len(),
        "DistCache must hold exactly one row per net being solved"
    );

    let mut edge_usage = vec![
        0.0;
        if collect_usage {
            network.num_pipes()
        } else {
            0
        }
    ];
    let init_count = AtomicU32::new(0);
    let (chunks, energy) = solve_windowed(
        net_infos,
        &mut dist_cache.rows,
        batch_size,
        solve_pool,
        &mut edge_usage,
        || {
            init_count.fetch_add(1, AtomicOrdering::Relaxed);
            ws_pool.checkout()
        },
        |ws, net_idx, info, dist_out, out: &mut ChunkUsage, flows| {
            // Skip-refresh: reuse the previous iter's dist_cache row for this
            // net when the caller says its pin signature is unchanged. Pipe
            // costs may have drifted slightly via BPR, but the cached labels
            // are a good-enough approximation for the DCD sweep's argmin.
            if skip_mask.map(|m| m[net_idx]).unwrap_or(false) {
                return 0.0;
            }
            let Some(source) = source_node(info) else {
                out.stats.failures += 1;
                return 0.0;
            };
            // Every terminal needs a physical branch to the meeting point.
            // The legacy driver-rooted field splits one unit among its sinks.
            let n_sinks = info.pins.iter().filter(|p| !p.is_driver).count();
            if n_sinks == 0 {
                out.stats.failures += 1;
                return 0.0;
            }
            let per_sink = if hub_labels {
                1.0
            } else {
                1.0 / n_sinks as f64
            };
            let sink_demands: Vec<_> = info
                .pins
                .iter()
                .filter(|p| hub_labels || !p.is_driver)
                .map(|p| (p.node, per_sink))
                .collect();
            let origin = if hub_labels {
                terminal_hub(info, network.width as usize)
            } else {
                source
            };
            let solve = |ws: &mut PathSolverWorkspace, origin| {
                ws.begin_net();
                path_solver::dial_logit_load_dispatch(
                    network,
                    origin,
                    &sink_demands,
                    ws,
                    collect_usage,
                    displacement,
                    cfg.graph_model,
                )
            };
            let mut result = solve(ws, origin);
            // A geometric meeting point can lie on a disconnected routing
            // island. Retry from the physical driver before recording usage.
            if origin != source && result.missing_demand > 0.0 {
                out.stats.total_solves += 1;
                out.stats.total_heap_pops += result.heap_pops;
                out.stats.max_heap_pops = out.stats.max_heap_pops.max(result.heap_pops);
                result = solve(ws, source);
            }

            out.stats.total_solves += 1;
            out.stats.total_heap_pops += result.heap_pops;
            out.stats.max_heap_pops = out.stats.max_heap_pops.max(result.heap_pops);
            if result.missing_demand > 0.0 {
                out.stats.failures += 1;
            }

            let settle_len = ws.settle_order.len() as u64;
            out.diag_solves += 1;
            out.diag_settle_sum += settle_len;
            out.diag_above_sum += result.settle_above_sink as u64;
            out.diag_load_nz_sum += result.load_nonzero as u64;
            out.diag_heur_prune_sum += result.heuristic_prunable as u64;
            out.diag_load_mat_sum += result.load_material as u64;
            let bucket = match settle_len {
                0..=99 => 0,
                100..=999 => 1,
                1_000..=4_999 => 2,
                5_000..=19_999 => 3,
                20_000..=59_999 => 4,
                _ => 5,
            };
            out.diag_hist_nets[bucket] += 1;
            out.diag_hist_settles[bucket] += settle_len;
            let fan_bucket = match n_sinks {
                0..=1 => 0,
                2..=4 => 1,
                5..=16 => 2,
                17..=64 => 3,
                65..=256 => 4,
                _ => 5,
            };
            out.diag_fan_nets[fan_bucket] += 1;
            out.diag_fan_settles[fan_bucket] += settle_len;
            if settle_len as u32 > out.diag_settle_max {
                out.diag_settle_max = settle_len as u32;
            }
            if result.corridor_fallback {
                out.diag_corridor_fallback += 1;
            }
            if result.cap_armed {
                out.diag_cap_armed += 1;
            }
            if hub_labels {
                // The workspace has already combined all branches of this
                // net. A shared trunk can occupy at most one wire per net.
                flows.extend(
                    ws.edge_flows()
                        .iter()
                        .map(|&(pipe, load)| (pipe, load.min(1.0))),
                );
            } else {
                flows.extend_from_slice(ws.edge_flows());
            }
            write_dist_row(dist_out, info, network, ws);
            net_path_weight(info, cfg) * result.energy
        },
    );

    let mut accum = merge_chunk_usage(chunks, init_count.load(AtomicOrdering::Relaxed));
    accum.edge_usage = edge_usage;
    accum.energy = energy;
    if collect_usage {
        let (n_ws, bytes) = ws_pool.pool_stats();
        eprintln!(
            "MEM_POOL: workspaces={} workspace_mb={:.0} n_pipes={}",
            n_ws,
            bytes as f64 / (1024.0 * 1024.0),
            network.num_pipes(),
        );
    }
    accum
}

/// Nets per solve thread between two usage merges. The `(pipe, flow)` pairs
/// held at once are bounded by two windows of this many nets per thread, so
/// they scale with threads × search window and not with the design.
const SOLVE_WINDOW_NETS_PER_THREAD: usize = 256;

/// One chunk of a solve window: its own stats, plus the usage pairs and energy
/// of each of its nets in net order.
struct ChunkOut<S> {
    stats: S,
    flows: Vec<(u32, f64)>,
    energies: Vec<f64>,
}

/// Solve every net window by window and fold usage and energy in net order.
///
/// `solve_net(ws, net_idx, info, slot, stats, flows)` solves one net, appends
/// its `(pipe, flow)` pairs to `flows` and returns its energy.
///
/// Usage is added into `edge_usage` pair by pair in net index order, so it is
/// the sum a one-thread run computes whatever the thread count or chunking.
/// Summing per-workspace totals instead let scheduling decide which nets
/// shared a partial sum, and held one `n_pipes` array per thread. The
/// previous window merges while the next one solves.
///
/// Energy is summed in `batch_size` groups of consecutive nets, then over the
/// groups, which is the association the chunked solve has always used.
pub(super) fn solve_windowed<T: Send, S: Default + Send, W>(
    net_infos: &[NetInfo],
    slots: &mut [T],
    batch_size: usize,
    solve_pool: &rayon::ThreadPool,
    edge_usage: &mut [f64],
    init: impl Fn() -> W + Sync + Send,
    solve_net: impl Fn(&mut W, usize, &NetInfo, &mut T, &mut S, &mut Vec<(u32, f64)>) -> f64
        + Sync
        + Send,
) -> (Vec<S>, f64) {
    assert_eq!(slots.len(), net_infos.len());
    let threads = solve_pool.current_num_threads().max(1);
    let window = threads * SOLVE_WINDOW_NETS_PER_THREAD;
    let chunk = (window / (threads * 8)).max(1);
    let batch_size = batch_size.max(1);

    let mut stats: Vec<S> = Vec::new();
    let mut energy = 0.0f64;
    let mut group_energy = 0.0f64;
    let mut merged_nets = 0usize;
    let mut merge = |outs: Vec<ChunkOut<S>>| {
        for out in outs {
            for &(pipe, flow) in &out.flows {
                edge_usage[pipe as usize] += flow;
            }
            for e in out.energies {
                group_energy += e;
                merged_nets += 1;
                if merged_nets.is_multiple_of(batch_size) || merged_nets == net_infos.len() {
                    energy += group_energy;
                    group_energy = 0.0;
                }
            }
            stats.push(out.stats);
        }
    };

    solve_pool.install(|| {
        let mut pending: Option<Vec<ChunkOut<S>>> = None;
        for (w_idx, (infos, slots)) in net_infos
            .chunks(window)
            .zip(slots.chunks_mut(window))
            .enumerate()
        {
            let prev = pending.take();
            let ((), outs) = rayon::join(
                || prev.map_or((), &mut merge),
                || {
                    infos
                        .par_chunks(chunk)
                        .zip(slots.par_chunks_mut(chunk))
                        .enumerate()
                        .map_init(&init, |ws, (c_idx, (infos, slots))| {
                            let mut out = ChunkOut {
                                stats: S::default(),
                                flows: Vec::new(),
                                energies: Vec::with_capacity(infos.len()),
                            };
                            let first = w_idx * window + c_idx * chunk;
                            for (i, (info, slot)) in infos.iter().zip(slots.iter_mut()).enumerate()
                            {
                                let e = solve_net(
                                    ws,
                                    first + i,
                                    info,
                                    slot,
                                    &mut out.stats,
                                    &mut out.flows,
                                );
                                out.energies.push(e);
                            }
                            out
                        })
                        .collect::<Vec<_>>()
                },
            );
            pending = Some(outs);
        }
        if let Some(outs) = pending {
            merge(outs);
        }
    });
    (stats, energy)
}

/// Overwrite `row` with the labels of the solve just run on `ws`, keeping only
/// nodes within `cache_radius_tiles` of one of the net's pins.
///
/// DCD queries `dist_cache.get(net, candidate)` only at positions a cell on
/// this net might move to, a small window around each pin. Farther labels are
/// needed by the Dial back-pass but never read from the cache, and storing
/// them is what made chip-spanning nets dominate DistCache. Every writer goes
/// through here so the bound holds whichever sweep refreshed the row.
pub(super) fn write_dist_row(
    row: &mut FxHashMap<u32, f32>,
    info: &NetInfo,
    network: &PipeNetwork,
    ws: &mut PathSolverWorkspace,
) {
    let r = cache_radius_tiles();
    let width_n = network.width as usize;
    ws.pin_xy_scratch.clear();
    ws.pin_xy_scratch.reserve(info.pins.len());
    for pin in &info.pins {
        ws.pin_xy_scratch
            .push(((pin.node % width_n) as i32, (pin.node / width_n) as i32));
    }

    row.clear();
    row.reserve(ws.settle_order.len() / 4 + 8);
    for &node in &ws.settle_order {
        let nx = (node % width_n) as i32;
        let ny = (node / width_n) as i32;
        let near = ws
            .pin_xy_scratch
            .iter()
            .any(|&(px, py)| (nx - px).abs() + (ny - py).abs() <= r);
        if near {
            row.insert(node as u32, ws.dist[node] as f32);
        }
    }
    shrink_dist_row(row);
}

/// Reclaim capacity if a previous iter grew this row (e.g. the cell was near a
/// high-fanout net then moved away). `clear()` keeps hashbrown's table, so
/// without this a row that ever ballooned stays ballooned.
pub(super) fn shrink_dist_row(row: &mut FxHashMap<u32, f32>) {
    if row.capacity() > 4 * row.len().max(8) {
        row.shrink_to_fit();
    }
}

/// One chunk's scalar contribution to a solve pass.
#[derive(Default)]
pub(super) struct ChunkUsage {
    stats: PathStats,
    diag_corridor_fallback: u64,
    diag_cap_armed: u64,
    diag_solves: u64,
    diag_settle_sum: u64,
    diag_settle_max: u32,
    /// Settled nodes above `max_sink_dist`: zero-load tail kept only for
    /// `dist_cache`. See `DialLogitResult::settle_above_sink`.
    diag_above_sum: u64,
    diag_load_nz_sum: u64,
    diag_heur_prune_sum: u64,
    diag_load_mat_sum: u64,
    /// Settle-count histogram over nets, bucketed by settled-node count:
    /// [<100, <1k, <5k, <20k, <60k, >=60k]. `_nets` counts nets in the
    /// bucket, `_settles` the settles they account for — the mean alone
    /// hides whether a few chip-spanning nets dominate the pass.
    diag_hist_nets: [u64; 6],
    diag_hist_settles: [u64; 6],
    /// Same work split, keyed on FANOUT instead of settle count:
    /// [1, 2-4, 5-16, 17-64, 65-256, >256] sinks. Distinguishes "a few
    /// high-fanout nets dominate" from "many long 2-pin nets dominate" —
    /// the two have completely different fixes.
    diag_fan_nets: [u64; 6],
    diag_fan_settles: [u64; 6],
}

/// Sum per-chunk scalar contributions. Usage and energy are folded by
/// `solve_windowed`.
pub(super) fn merge_chunk_usage(chunks: Vec<ChunkUsage>, init_count: u32) -> SolveAccum {
    let mut accum = SolveAccum {
        edge_usage: Vec::new(),
        energy: 0.0,
        stats: PathStats::default(),
        diag_corridor_fallback: 0,
        diag_cap_armed: 0,
        diag_solves: 0,
        diag_settle_sum: 0,
        diag_settle_max: 0,
        diag_above_sum: 0,
        diag_load_nz_sum: 0,
        diag_load_mat_sum: 0,
        diag_heur_prune_sum: 0,
        diag_hist_nets: [0; 6],
        diag_hist_settles: [0; 6],
        diag_fan_nets: [0; 6],
        diag_fan_settles: [0; 6],
        diag_init_count: init_count,
    };
    for chunk in chunks {
        accum.stats.total_solves += chunk.stats.total_solves;
        accum.stats.total_heap_pops += chunk.stats.total_heap_pops;
        accum.stats.max_heap_pops = accum.stats.max_heap_pops.max(chunk.stats.max_heap_pops);
        accum.stats.failures += chunk.stats.failures;
        accum.diag_corridor_fallback += chunk.diag_corridor_fallback;
        accum.diag_cap_armed += chunk.diag_cap_armed;
        accum.diag_solves += chunk.diag_solves;
        accum.diag_settle_sum += chunk.diag_settle_sum;
        accum.diag_above_sum += chunk.diag_above_sum;
        accum.diag_load_nz_sum += chunk.diag_load_nz_sum;
        accum.diag_heur_prune_sum += chunk.diag_heur_prune_sum;
        accum.diag_load_mat_sum += chunk.diag_load_mat_sum;
        for b in 0..6 {
            accum.diag_hist_nets[b] += chunk.diag_hist_nets[b];
            accum.diag_hist_settles[b] += chunk.diag_hist_settles[b];
            accum.diag_fan_nets[b] += chunk.diag_fan_nets[b];
            accum.diag_fan_settles[b] += chunk.diag_fan_settles[b];
        }
        accum.diag_settle_max = accum.diag_settle_max.max(chunk.diag_settle_max);
    }
    accum
}

/// Dump percentiles of `R_eff / base` across the pipe graph for the current
/// iteration. Gated on `EISENJOCH_DIAG=1` so it only runs during sweeps. Keeps
/// everything on one line so the CSV harness can parse it with a grep.
pub(super) fn report_reff_distribution(
    network: &PipeNetwork,
    resistance_model: &ResistanceModel,
    iter: usize,
) {
    if !crate::env::flag("EISENJOCH_DIAG") {
        return;
    }
    let pipes = &network.pipes;
    if pipes.is_empty() {
        return;
    }
    let mut ratios: Vec<f64> = pipes
        .iter()
        .map(|p| {
            let base = p.base_resistance.max(1e-12);
            resistance_model.effective_resistance(p) / base
        })
        .collect();
    ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = ratios.len();
    let p = |q: f64| ratios[((n as f64 * q) as usize).min(n - 1)];
    let hot101 = ratios.iter().filter(|r| **r > 1.01).count();
    let hot12 = ratios.iter().filter(|r| **r > 1.2).count();
    let hot2 = ratios.iter().filter(|r| **r > 2.0).count();
    eprintln!(
        "[diag] iter={iter} pipes={n} p50={:.4} p90={:.4} p99={:.4} max={:.4} hot1.01={hot101} hot1.2={hot12} hot2={hot2}",
        p(0.50),
        p(0.90),
        p(0.99),
        ratios[n - 1],
    );
}

pub(super) fn update_effective_conductance(
    network: &mut PipeNetwork,
    solve_pool: &rayon::ThreadPool,
    resistance_model: &ResistanceModel,
    graph_model: GraphModel,
) {
    use crate::placer::opt_trans::network::DIST_SCALE;
    if matches!(
        graph_model,
        GraphModel::TwoLevelSpan | GraphModel::TwoLevelPip
    ) {
        if graph_model == GraphModel::TwoLevelPip {
            let stats = crate::placer::opt_trans::tile_cache::rebuild_span_cost_table_pip(
                network,
                resistance_model,
            );
            let avg_us = if stats.dijkstra_calls > 0 {
                stats.dijkstra_total_us as f64 / stats.dijkstra_calls as f64
            } else {
                0.0
            };
            eprintln!(
                "    SwitchMatrix: type_usage_pairs={} lookups={} hits={} dijkstra_calls={} avg_us={:.1} total_ms={:.1}",
                stats.unique_type_usage_pairs,
                stats.switch_lookups,
                stats.switch_cache_hits,
                stats.dijkstra_calls,
                avg_us,
                stats.dijkstra_total_us as f64 / 1000.0,
            );
        } else {
            crate::placer::opt_trans::tile_cache::rebuild_span_cost_table(
                network,
                resistance_model,
            );
        }
        network.refresh_flat_edge_costs();
        return;
    }
    network.span_cost_table.reset_disabled();
    solve_pool.install(|| {
        let pipes = &mut network.pipes;
        let pipe_costs = &mut network.pipe_costs;
        let pipe_costs_int = &mut network.pipe_costs_int;
        pipes
            .par_iter_mut()
            .zip(pipe_costs.par_iter_mut())
            .zip(pipe_costs_int.par_iter_mut())
            .for_each(|((pipe, cost), cost_int)| {
                let r_eff = resistance_model.effective_resistance(pipe);
                let r = r_eff.max(1e-12);
                pipe.eff_conductance = 1.0 / r;
                *cost = r;
                let scaled = (r * DIST_SCALE).round();
                *cost_int = if scaled >= u32::MAX as f64 {
                    u32::MAX - 1
                } else {
                    (scaled as u32).max(1)
                };
            });
    });
    network.refresh_flat_edge_costs();
}

fn update_net_count_from_usage(
    network: &mut PipeNetwork,
    usage: &[f64],
    blend_alpha: f64,
    solve_pool: &rayon::ThreadPool,
) {
    solve_pool.install(|| {
        network
            .pipes
            .par_iter_mut()
            .zip(usage.par_iter())
            .for_each(|(pipe, &u)| {
                pipe.net_count = blend_alpha * pipe.net_count + (1.0 - blend_alpha) * u;
            });
    });
}

pub(super) fn solve_distance_cache(
    inputs: &SolveInputs<'_>,
    dist_cache: &mut DistCache,
    skip_mask: Option<&[bool]>,
    displacement: Option<&crate::placer::opt_trans::displacement::DisplacementTable>,
) -> SolveAccum {
    let SolveInputs {
        network, net_infos, ..
    } = *inputs;
    let accum =
        solve_all_nets_with_displacement(inputs, dist_cache, false, skip_mask, displacement);
    if ANALYTIC_PHASE.load(std::sync::atomic::Ordering::Relaxed) {
        dist_cache.seed_analytic(net_infos, network.width as usize, analytic_k_seed());
    } else if analytic_dist() {
        dist_cache.calibrate_analytic(net_infos, network.width as usize);
    }
    accum
}

pub(super) fn solve_usage_and_energy(
    inputs: &SolveInputs<'_>,
    dist_cache: &mut DistCache,
    displacement: Option<&crate::placer::opt_trans::displacement::DisplacementTable>,
) -> SolveAccum {
    let SolveInputs {
        network, net_infos, ..
    } = *inputs;
    let accum = solve_all_nets_with_displacement(inputs, dist_cache, true, None, displacement);
    if ANALYTIC_PHASE.load(std::sync::atomic::Ordering::Relaxed) {
        dist_cache.seed_analytic(net_infos, network.width as usize, analytic_k_seed());
    } else if analytic_dist() {
        dist_cache.calibrate_analytic(net_infos, network.width as usize);
    }
    accum
}

/// Dual ascent on the per-pipe capacity constraint (PathFinder's `h`).
///
/// Driven by the **raw** per-iter usage rather than the EMA-blended
/// `net_count`: the EMA deliberately forgets, and an overflow that is smoothed
/// away before it is priced never enters the dual. Monotone by construction —
/// there is no decay term, and there must not be one.
pub(super) fn update_pipe_history(network: &mut PipeNetwork, usage: &[f64], step: f64) {
    if step <= 0.0 {
        return;
    }
    let hist = &mut network.pipe_history;
    for (pipe_idx, pipe) in network.pipes.iter().enumerate() {
        let eff_cap = crate::placer::opt_trans::resistance::effective_capacity(pipe);
        if eff_cap <= 0.0 {
            continue;
        }
        let overflow = usage[pipe_idx] - eff_cap;
        if overflow > 0.0 {
            hist[pipe_idx] += step * pipe.base_resistance * (overflow / eff_cap);
        }
    }
}

pub(super) fn apply_usage_for_next_iter(
    network: &mut PipeNetwork,
    usage: &[f64],
    cfg: &OptTransPlacerCfg,
    solve_pool: &rayon::ThreadPool,
) {
    // History first: it reads the raw usage, before the EMA folds it away.
    update_pipe_history(network, usage, cfg.hardening_step);
    update_net_count_from_usage(network, usage, cfg.blend_alpha, solve_pool);
}
