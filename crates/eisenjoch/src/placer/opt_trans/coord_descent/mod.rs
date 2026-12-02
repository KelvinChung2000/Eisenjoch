//! Discrete coordinate descent placer over all movable cell coordinates.
//!
//! The DCD loop treats placement as a `2 * n_cells` dimensional discrete
//! optimization problem. Within a sweep the resistance field is frozen, trial
//! moves are evaluated with cached Dial-logit soft costs, and only the winning
//! moves update the cached distance fields. Pipe usage and effective
//! conductance are refreshed between sweeps.

mod branch_bound;
mod bresenham;
mod dist_cache;
mod evaluate;
mod net_info;
mod solve;
mod sweep;
mod sweep_variants;
#[cfg(test)]
mod tests;

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::Arc;

static COLLECT_NS: AtomicU64 = AtomicU64::new(0);
static LINE_NS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn report_collect_time() {
    eprintln!(
        "  ALG_T collect_net_infos_total: {:.2}s",
        COLLECT_NS.load(AtomicOrdering::Relaxed) as f64 / 1e9
    );
    eprintln!(
        "  ALG_T line_estimate_total: {:.2}s",
        LINE_NS.load(AtomicOrdering::Relaxed) as f64 / 1e9
    );
}

use rustc_hash::FxHashMap;

use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, NetId};
use crate::placer::analytic;
use crate::placer::opt_trans::legality::{CellValidityMask, MuxSlotTracker};
use crate::placer::type_aware::TypeAwarePlacement;

use super::config::{GraphModel, OptTransPlacerCfg, PathModel};
use super::demand;
use super::diag::{DiagCtx, SweepSummary};
use super::network::PipeNetwork;
use super::path_solver::WorkspacePool;
use super::region_min::{self};
use super::resistance::ResistanceModel;
use branch_bound::{bb_2d, place_dcd_sweep_jacobi_bb, place_dcd_sweep_sequential_bisection};
use bresenham::solve_bresenham_usage_only;
use dist_cache::{
    analytic_dist, analytic_k_seed, analytic_until, process_rss_kb, set_analytic_phase, DistCache,
    NetInfo,
};
use evaluate::{
    collect_cell_metadata, collect_design_summary, compute_bounding_boxes, evaluate_cell_at,
    fullscan_find_best_position, per_net_hpwl, NetCostModel,
};
use net_info::{
    compute_mst_neighbors, compute_path_weights, compute_steiner_centroids, coord_to_node,
    refresh_net_infos, want_topo_order, CellNetMap, NameFilteredNets,
};
use solve::{
    apply_usage_for_next_iter, report_reff_distribution, solve_distance_cache,
    solve_usage_and_energy, update_effective_conductance, SolveInputs,
};
use sweep::{bisect_2d, place_dcd_sweep, SweepInputs, SweepState};
use sweep_variants::{
    build_cell_coloring, measure_cell_coloring, place_dcd_sweep_colored_gs,
    place_dcd_sweep_jacobi_bisection, place_dcd_sweep_median,
};

#[derive(Clone, Copy, Debug)]
struct ObjState {
    energy: f64,
    line: f64,
    friction: f64,
    max_overflow: f64,
    n_overflow: usize,
    overflow_excess: f64,
}

#[derive(Clone, Copy)]
pub(super) struct DcdInputs<'a> {
    pub(super) cell_to_idx: &'a FxHashMap<CellId, usize>,
    pub(super) idx_to_cell: &'a [CellId],
    pub(super) alive_net_ids: &'a [NetId],
    pub(super) solve_pool: &'a rayon::ThreadPool,
    pub(super) resistance_model: &'a ResistanceModel,
    pub(super) type_aware: &'a TypeAwarePlacement,
    pub(super) cell_buckets: &'a [IdString],
    pub(super) cell_pin_weights: &'a [f64],
    pub(super) phys_max_x: f64,
    pub(super) phys_max_y: f64,
    pub(super) phys_grid_w: usize,
    pub(super) phys_grid_h: usize,
}

pub fn run_inner_outer(
    ctx: &mut Context,
    cell_x: &mut [f64],
    cell_y: &mut [f64],
    network: &mut PipeNetwork,
    cfg: &OptTransPlacerCfg,
    inputs: &DcdInputs<'_>,
) -> f64 {
    let DcdInputs {
        cell_to_idx,
        idx_to_cell,
        alive_net_ids,
        solve_pool,
        resistance_model,
        type_aware,
        cell_buckets,
        cell_pin_weights,
        phys_max_x,
        phys_max_y,
        phys_grid_w,
        phys_grid_h,
    } = *inputs;
    let t_dcd_entry = std::time::Instant::now();
    let n = cell_x.len();
    let n_nodes = network.num_nodes();
    let mut dist_cache = DistCache::new(0, n_nodes);
    // One pool for the whole placement: solver workspaces are chip-sized and
    // were previously rebuilt for every rayon task on every outer iteration.
    let ws_pool = WorkspacePool::new(n_nodes);
    let max_iter = cfg.max_outer_iters.max(1);
    let mut diag_ctx = DiagCtx::from_env();

    // Per-cell validity mask. Rejects candidate positions where the cell's
    // bucket has no compatible BEL, propagating through every helper via
    // `evaluate_cell_at` returning f64::INFINITY.
    let validity =
        CellValidityMask::build(ctx, idx_to_cell, type_aware, network.width, network.height);
    let validity = &validity;

    // Runtime mux-slot tracker: hard commit-time gate that rejects moves into
    // tiles whose output-mux slots are full. Capacity is derived from the
    // chipdb (count of distinct output-node roots per tile). Seeded from the
    // current grid positions of every external-fanout cell.
    let mut mux_tracker = MuxSlotTracker::build(ctx, idx_to_cell, network.x0, network.y0);
    {
        let init_gx: Vec<i32> = cell_x
            .iter()
            .map(|&x| network.tile_to_net(x).round() as i32)
            .collect();
        let init_gy: Vec<i32> = cell_y
            .iter()
            .map(|&y| network.tile_to_net(y).round() as i32)
            .collect();
        mux_tracker.seed_positions(&init_gx, &init_gy);
    }
    mux_tracker.report("post-seed");
    if diag_ctx.enabled {
        eprintln!(
            "DCD diag: instrumentation ON, output dir $TMPDIR/eisenjoch_ot_diag (or $EISENJOCH_OT_DIAG_DIR)"
        );
    }

    eprintln!(
        "DCD placer: {} cells, {} nodes, outer_iters={}, dcd_iters_per_cell={}, graph_model={:?}",
        n, n_nodes, max_iter, cfg.dcd_iters_per_cell, cfg.graph_model,
    );
    {
        let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
        let adj = &network.flat_adjacency;
        let pipes_b = network.pipes.capacity() * std::mem::size_of::<super::network::Pipe>();
        let nodes_b = network.nodes.capacity() * std::mem::size_of::<super::network::Node>();
        let adj_b = (adj.offsets.capacity()
            + adj.neighbors.capacity()
            + adj.pipe_idx.capacity()
            + adj.cost_int.capacity())
            * 4
            + adj.cost_f.capacity() * 4;
        let costvecs_b = network.pipe_costs.capacity() * 8
            + network.pipe_costs_int.capacity() * 4
            + network.pipe_history.capacity() * 8
            + network.span_cost_table.pipe_entry.capacity() * 4
            + network.span_cost_table.costs.capacity() * 8
            + network.span_cost_table.costs_int.capacity() * 4;
        eprintln!(
            "MEM_STATIC: pipes={:.0}MB nodes={:.0}MB adjacency={:.0}MB pipe_cost_vecs={:.0}MB validity_mask={:.0}MB n_pipes={} n_edges={} rss={:.0}MB",
            mb(pipes_b), mb(nodes_b), mb(adj_b), mb(costvecs_b),
            mb(validity.heap_bytes()),
            network.pipes.len(), adj.neighbors.len(),
            process_rss_kb() as f64 / 1024.0,
        );
    }
    if cfg.softmin_enabled {
        eprintln!(
            "Softmin position update: enabled, theta {:.3} -> {:.3} (anneal over {} iters)",
            cfg.softmin_theta_start, cfg.softmin_theta_end, max_iter,
        );
    } else {
        eprintln!("Softmin position update: disabled (hard argmin commit)");
    }

    // DCD is a continuation method: per-iter BPR field strengthens as usage
    // feeds back. We trust the schedule and take the converged state — no
    // rollback to "best" iterate. Convergence is measured by per-cell
    // displacement between consecutive iters (a fixed-point signal that does
    // not depend on the BPR ramp). EISENJOCH_OT_DISP_TOL sets the average-tile
    // threshold (default 0.5); EISENJOCH_OT_DISP_STALL sets how many consecutive
    // sub-threshold iters trigger stop (default 3).
    let disp_tol = crate::env::var::<f64>("EISENJOCH_OT_DISP_TOL")
        .map(|v| v.max(0.0))
        .unwrap_or(0.5);
    let max_disp_stalls = crate::env::var::<usize>("EISENJOCH_OT_DISP_STALL").unwrap_or(3);
    let mut disp_stalls = 0usize;
    let mut finish_annealing = false;
    let mut prev_cell_x: Option<Vec<f64>> = None;
    let mut prev_cell_y: Option<Vec<f64>> = None;
    let mut prev_state: Option<ObjState> = None;
    let mut last_state: Option<ObjState> = None;
    // Per-net pin-node signature captured at the end of the previous outer
    // iter's post-solve. Compared against the current iter's pre-solve pin
    // layout to decide which nets' `dist_cache` rows can be reused.
    let mut prev_solve_pin_sigs: Vec<Vec<usize>> = Vec::new();
    let mut netmap_cache: Option<Arc<CellNetMap>> = None;
    let named_nets = NameFilteredNets::new(ctx, alive_net_ids, cfg);
    let mut netinfo_buf: Vec<NetInfo> = Vec::new();
    let mut post_netinfo_buf: Vec<NetInfo> = Vec::new();
    eprintln!(
        "  ALG_T dcd_setup_done: {:.2}s (pre-loop)",
        t_dcd_entry.elapsed().as_secs_f64()
    );
    for outer in 0..max_iter {
        let t_outer = std::time::Instant::now();

        // Exponential θ anneal: `theta_start → theta_end` over `max_iter`
        // outer iterations. `theta_iter = theta_start · (end/start)^(i/(N-1))`.
        // At iter 0 → theta_start (broad, exploratory); at last iter →
        // theta_end (sharp, argmin-like).
        let theta_iter = if !cfg.softmin_enabled {
            0.0
        } else if max_iter <= 1 || finish_annealing {
            cfg.softmin_theta_end
        } else {
            let t = outer as f64 / (max_iter as f64 - 1.0);
            let s = cfg.softmin_theta_start.max(1e-9);
            let e = cfg.softmin_theta_end.max(1e-9);
            s * (e / s).powf(t)
        };
        let t_collect = std::time::Instant::now();
        // Taken rather than borrowed so the rest of the iteration keeps an
        // owned vector. A path that leaves the loop without giving it back
        // costs one rebuild, never a wrong answer.
        let mut net_infos = std::mem::take(&mut netinfo_buf);
        refresh_net_infos(
            &mut net_infos,
            ctx,
            &named_nets,
            cell_to_idx,
            cell_x,
            cell_y,
            network,
        );
        COLLECT_NS.fetch_add(
            t_collect.elapsed().as_nanos() as u64,
            AtomicOrdering::Relaxed,
        );
        let cell_net_map =
            CellNetMap::build_cached(&net_infos, n, want_topo_order(cfg), &mut netmap_cache);
        if outer == 0 && crate::env::flag("EISENJOCH_OT_COLOR_DIAG") {
            measure_cell_coloring(&net_infos, &cell_net_map, n);
        }
        let prev_dist_cache_shape = (dist_cache.n_nets, dist_cache.n_nodes);
        dist_cache.ensure_shape(net_infos.len(), n_nodes);
        // Analytic labels and Bresenham templates are driver-relative. Preserve
        // those explicit model selections when running the Jacobi planner.
        dist_cache.hub_labels = cfg.sweep_mode == super::config::SweepMode::JacobiHub
            && cfg.path_model == PathModel::DialLogit
            && !analytic_dist()
            && analytic_until() == 0;
        let dist_cache_was_realloced =
            prev_dist_cache_shape != (dist_cache.n_nets, dist_cache.n_nodes) || outer == 0;

        // Refresh per-net 1-Steiner centroids before the Jacobi sweep so
        // every `evaluate_cell_at` call in this iter uses a hub consistent
        // with the current pin layout. Skip when the term is disabled.
        compute_path_weights(&mut dist_cache, &net_infos, cfg);
        if cfg.steiner_weight > 0.0 {
            compute_steiner_centroids(&mut dist_cache, &net_infos, network);
        }
        if cfg.mst_edge_weight > 0.0 {
            compute_mst_neighbors(&mut dist_cache, &net_infos, network);
        }

        // Skip-refresh: reuse last iter's dist_cache row for any net whose
        // pin node signature is identical to the pin layout from the
        // previous outer iter's post-solve. BPR drift on pipe costs makes
        // the cached labels mildly stale, but within the trust region of
        // the DCD sweep's argmin this is empirically negligible.
        let skip_mask: Option<Vec<bool>> =
            if dist_cache_was_realloced || prev_solve_pin_sigs.len() != net_infos.len() {
                None
            } else {
                Some(
                    net_infos
                        .iter()
                        .enumerate()
                        .map(|(i, info)| {
                            let sig = &prev_solve_pin_sigs[i];
                            if sig.len() != info.pins.len() {
                                return false;
                            }
                            info.pins
                                .iter()
                                .zip(sig.iter())
                                .all(|(pin, &node)| pin.node == node)
                        })
                        .collect(),
                )
            };
        let n_skipped = skip_mask
            .as_ref()
            .map(|m| m.iter().filter(|b| **b).count())
            .unwrap_or(0);

        let t_refresh = std::time::Instant::now();
        if set_analytic_phase(outer) {
            eprintln!(
                "    analytic_phase[outer={}]: solve skipped, k={}",
                outer,
                analytic_k_seed()
            );
        }
        update_effective_conductance(network, solve_pool, resistance_model, cfg.graph_model);
        report_reff_distribution(network, resistance_model, outer);
        let displacement_table = if matches!(
            cfg.graph_model,
            GraphModel::DisplacementPure
                | GraphModel::DisplacementSparse
                | GraphModel::CorridorWarmstart
        ) {
            super::displacement::DisplacementTable::build(network)
        } else {
            None
        };
        eprintln!(
            "PHASE_MARK outer={} enter=pre_solve rss={:.0}MB",
            outer,
            process_rss_kb() as f64 / 1024.0
        );
        let rss_before_pre_solve = process_rss_kb();
        let pre_solve = solve_distance_cache(
            &SolveInputs {
                network,
                net_infos: &net_infos,
                cfg,
                solve_pool,
                ws_pool: &ws_pool,
            },
            &mut dist_cache,
            skip_mask.as_deref(),
            displacement_table.as_ref(),
        );
        if crate::env::flag("EISENJOCH_OT_DETERMINISM") {
            let mut h_dist: u64 = 0;
            for row in dist_cache.rows.iter() {
                // Order-independent per row so hashmap traversal order cannot
                // colour the result.
                let mut r: u64 = 0;
                for (k, v) in row.iter() {
                    r = r.wrapping_add(
                        (*k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (v.to_bits() as u64),
                    );
                }
                h_dist = h_dist.rotate_left(5).wrapping_add(r);
            }
            let mut h_pos0: u64 = 0;
            for (x, y) in cell_x.iter().zip(cell_y.iter()) {
                h_pos0 = h_pos0
                    .rotate_left(5)
                    .wrapping_add(x.to_bits())
                    .rotate_left(7)
                    .wrapping_add(y.to_bits());
            }
            eprintln!(
                "    determinism_pre[outer={}]: pos_in={:016x} dist={:016x} energy={:.17e}",
                outer, h_pos0, h_dist, pre_solve.energy,
            );
        }
        let pre_refresh_ms = t_refresh.elapsed().as_millis();
        let (entries_pre, capacity_pre, est_pre) = dist_cache.memory_stats();
        eprintln!(
            "    rss_probe[outer={}]: pre_refresh_rss={:.0}MB post_pre_solve_rss={:.0}MB cache_entries={} cache_cap={} cache_est_mb={:.0}",
            outer,
            rss_before_pre_solve as f64 / 1024.0,
            process_rss_kb() as f64 / 1024.0,
            entries_pre,
            capacity_pre,
            est_pre as f64 / (1024.0 * 1024.0),
        );
        {
            let solves = pre_solve.diag_solves.max(1);
            eprintln!(
                "    pre_solve_diag[outer={}]: solves={} fallback={} ({:.1}%) cap_armed={} ({:.1}%) settle_avg={:.0} settle_max={} init_count={}",
                outer,
                pre_solve.diag_solves,
                pre_solve.diag_corridor_fallback,
                100.0 * pre_solve.diag_corridor_fallback as f64 / solves as f64,
                pre_solve.diag_cap_armed,
                100.0 * pre_solve.diag_cap_armed as f64 / solves as f64,
                pre_solve.diag_settle_sum as f64 / solves as f64,
                pre_solve.diag_settle_max,
                pre_solve.diag_init_count,
            );
        }

        // Cell-placement-by-tile-type histogram (iter 0 only). Confirms that
        // LUT/FF cells land on CLB tiles, not BRAM/DSP/IO columns.
        if outer == 0 {
            use rustc_hash::FxHashMap as _Map;
            let mut by_tt: _Map<String, usize> = _Map::default();
            let coarsen_i = network.coarsen as i32;
            for i in 0..n {
                let gx = network.tile_to_net(cell_x[i]).round() as i32;
                let gy = network.tile_to_net(cell_y[i]).round() as i32;
                // Coarse -> fine center tile
                let fx = gx * coarsen_i;
                let fy = gy * coarsen_i;
                let fx = fx.clamp(0, ctx.chipdb().width() - 1);
                let fy = fy.clamp(0, ctx.chipdb().height() - 1);
                let tile = ctx.chipdb().tile_by_xy(fx, fy);
                let name = ctx.chipdb().tile_type_name(tile).to_string();
                *by_tt.entry(name).or_insert(0) += 1;
            }
            let mut items: Vec<_> = by_tt.into_iter().collect();
            items.sort_by_key(|item| std::cmp::Reverse(item.1));
            eprintln!("  Cell placement by tile type (iter 0, {} cells):", n);
            for (name, cnt) in items.iter().take(15) {
                eprintln!("    {}: {}", name, cnt);
            }
        }

        // HPWL vs routed-star sanity check. Runs RIGHT after the pre-sweep
        // solve so `dist_cache.dist[net][node]` is consistent
        // with the current pin.node values in net_infos. The sweep below will
        // update pin.node, so running this after the sweep compares stale
        // dist_cache entries against post-sweep pin positions — meaningless.
        if crate::env::flag("EISENJOCH_OT_HPWL_CHECK") {
            /// Hops a greedy longest-first decomposition needs to cover `d`
            /// tiles. Assumes the UltraScale span set {12,4,2,1}; this is a
            /// diagnostic only, so it is not read from the chipdb.
            fn greedy_span_hops(d: i32) -> u32 {
                let mut left = d;
                let mut hops = 0u32;
                for span in [12, 4, 2, 1] {
                    while left >= span {
                        left -= span;
                        hops += 1;
                    }
                }
                hops
            }

            /// Cost of a MONOTONE straight walk from `src` to `dst`, priced at
            /// the current `R_eff`. At each node take the neighbour with the
            /// best cost-per-tile-of-progress that never moves away on either
            /// axis -- O(degree) per hop, no search, no heap. This is the
            /// closed-form competitor: comparing it to the Dijkstra label
            /// isolates what the SEARCH buys from what BPR pricing buys, which
            /// a tiles-vs-cost ratio cannot separate once pipes saturate.
            fn straight_cost(network: &PipeNetwork, src: usize, dst: usize) -> Option<f64> {
                let adj = &network.flat_adjacency;
                let (tx, ty) = (network.nodes[dst].tile_x, network.nodes[dst].tile_y);
                let mut cur = src;
                let mut total = 0.0f64;
                for _ in 0..1024 {
                    let (cx, cy) = (network.nodes[cur].tile_x, network.nodes[cur].tile_y);
                    let rem = (tx - cx).abs() + (ty - cy).abs();
                    if rem == 0 {
                        return Some(total);
                    }
                    let (s, e) = (adj.offsets[cur] as usize, adj.offsets[cur + 1] as usize);
                    let mut best: Option<(f64, f64, usize)> = None;
                    for k in s..e {
                        let nb = adj.neighbors[k] as usize;
                        let (nx, ny) = (network.nodes[nb].tile_x, network.nodes[nb].tile_y);
                        if (tx - nx).abs() > (tx - cx).abs() || (ty - ny).abs() > (ty - cy).abs() {
                            continue;
                        }
                        let prog = rem - ((tx - nx).abs() + (ty - ny).abs());
                        if prog <= 0 {
                            continue;
                        }
                        let cost = adj.cost_f[k] as f64;
                        let rate = cost / prog as f64;
                        if best.is_none_or(|(br, _, _)| rate < br) {
                            best = Some((rate, cost, nb));
                        }
                    }
                    let (_, cost, nb) = best?;
                    total += cost;
                    cur = nb;
                }
                None
            }

            let mut n_valid = 0usize;
            let mut sum_hpwl = 0.0f64;
            let mut sum_star = 0.0f64;
            let mut n_ratio_gt2 = 0usize;
            let mut n_ratio_gt5 = 0usize;
            let mut n_ratio_lt05 = 0usize;
            let mut n_ratio_lt02 = 0usize;
            let mut sum_manh = 0.0f64;
            let mut sum_hops = 0.0f64;
            let mut sum_straight = 0.0f64;
            let mut n_straight_fail = 0usize;
            let mut n_search_wins = 0usize;
            let mut n_detour_gt5pct = 0usize;
            let mut n_detour_gt25pct = 0usize;
            let mut ratios: Vec<(f64, usize, f64, f64, u32)> = Vec::new();
            for (net_idx, info) in net_infos.iter().enumerate() {
                if info.pins.is_empty() {
                    continue;
                }
                let Some(first) = info.pins.first() else {
                    continue;
                };
                let first_node = &network.nodes[first.node];
                let (mut mnx, mut mxx) = (first_node.tile_x, first_node.tile_x);
                let (mut mny, mut mxy) = (first_node.tile_y, first_node.tile_y);
                for pin in info.pins.iter().skip(1) {
                    let node = &network.nodes[pin.node];
                    if node.tile_x < mnx {
                        mnx = node.tile_x;
                    }
                    if node.tile_x > mxx {
                        mxx = node.tile_x;
                    }
                    if node.tile_y < mny {
                        mny = node.tile_y;
                    }
                    if node.tile_y > mxy {
                        mxy = node.tile_y;
                    }
                }
                let hpwl = (mxx - mnx) as f64 + (mxy - mny) as f64;
                // Closed-form control for the Dijkstra: the same star sum priced
                // as pure Manhattan, plus the hop count a greedy span
                // decomposition would need. At exp=1.0 wire cost is
                // span-invariant, so `star` can only exceed `manh` via the
                // per-hop switch-matrix term or via a genuine detour around
                // congestion -- which is exactly what we need to size before
                // replacing the path solve with a closed form.
                let driver_node = info.pins.iter().find(|p| p.is_driver).map(|p| p.node);
                let driver_xy = driver_node.map(|nd| {
                    let n = &network.nodes[nd];
                    (n.tile_x, n.tile_y)
                });
                let mut star = 0.0f64;
                let mut straight = 0.0f64;
                let mut manh = 0.0f64;
                let mut hops = 0u32;
                let mut ok = true;
                let mut fanout = 0u32;
                for pin in &info.pins {
                    if pin.is_driver {
                        continue;
                    }
                    fanout += 1;
                    let d = dist_cache.get(net_idx, pin.node);
                    if !d.is_finite() {
                        ok = false;
                        break;
                    }
                    star += d;
                    if let Some((sx, sy)) = driver_xy {
                        let n = &network.nodes[pin.node];
                        let (dx, dy) = ((n.tile_x - sx).abs(), (n.tile_y - sy).abs());
                        manh += (dx + dy) as f64;
                        hops += greedy_span_hops(dx) + greedy_span_hops(dy);
                    }
                    if let Some(dn) = driver_node {
                        match straight_cost(network, dn, pin.node) {
                            Some(c) => straight += c,
                            None => n_straight_fail += 1,
                        }
                    }
                }
                if !ok || fanout == 0 {
                    continue;
                }
                n_valid += 1;
                sum_hpwl += hpwl;
                sum_star += star;
                sum_manh += manh;
                sum_hops += hops as f64;
                sum_straight += straight;
                if straight > star * 1.05 {
                    n_search_wins += 1;
                }
                if manh > 0.5 {
                    let dr = star / manh;
                    if dr > 1.05 {
                        n_detour_gt5pct += 1;
                    }
                    if dr > 1.25 {
                        n_detour_gt25pct += 1;
                    }
                }
                if star > 0.5 {
                    let r = hpwl / star;
                    if r > 2.0 {
                        n_ratio_gt2 += 1;
                    }
                    if r > 5.0 {
                        n_ratio_gt5 += 1;
                    }
                    if r < 0.5 {
                        n_ratio_lt05 += 1;
                    }
                    if r < 0.2 {
                        n_ratio_lt02 += 1;
                    }
                    ratios.push((r, net_idx, hpwl, star, fanout));
                }
            }
            let mean_hpwl = if n_valid > 0 {
                sum_hpwl / n_valid as f64
            } else {
                0.0
            };
            let mean_star = if n_valid > 0 {
                sum_star / n_valid as f64
            } else {
                0.0
            };
            let global_ratio = if sum_star > 0.0 {
                sum_hpwl / sum_star
            } else {
                0.0
            };
            eprintln!(
                "    HPWL_check (pre-sweep): n_valid={} sum_hpwl={:.0} sum_star={:.0} global_ratio={:.3} mean_hpwl={:.1} mean_star={:.1}  hpwl/star buckets: >5x={} >2x={} <0.5x={} <0.2x={}",
                n_valid, sum_hpwl, sum_star, global_ratio, mean_hpwl, mean_star,
                n_ratio_gt5, n_ratio_gt2, n_ratio_lt05, n_ratio_lt02,
            );
            // Closed-form control. `star/manh` is the entire value the Dijkstra
            // adds over an O(1) Manhattan lookup: 1.000 means the search is
            // recomputing a number we already know.
            eprintln!(
                "    ClosedForm_check: sum_manh={:.0} star/manh={:.4} sum_hops={:.0} hops/sink={:.2} detour>5%={} detour>25%={} (of {} nets)",
                sum_manh,
                if sum_manh > 0.0 { sum_star / sum_manh } else { 0.0 },
                sum_hops,
                if n_valid > 0 { sum_hops / n_valid as f64 } else { 0.0 },
                n_detour_gt5pct,
                n_detour_gt25pct,
                n_valid,
            );
            // The decisive ratio. `straight` is priced at the SAME R_eff as
            // `star`, so straight/star == 1.000 means the search found nothing
            // a monotone greedy walk missed, at any congestion level.
            eprintln!(
                "    SearchValue_check: sum_straight={:.0} sum_star={:.0} straight/star={:.4} search_wins>5%={} of {} nets (walk_fail={})",
                sum_straight,
                sum_star,
                if sum_star > 0.0 { sum_straight / sum_star } else { 0.0 },
                n_search_wins,
                n_valid,
                n_straight_fail,
            );
            ratios.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            let n_show = ratios.len().min(10);
            if n_show > 0 {
                eprintln!(
                    "    Top {} nets by hpwl/star (HPWL overstates routing):",
                    n_show
                );
                for (r, ni, h, s, f) in ratios.iter().take(n_show) {
                    eprintln!(
                        "      net={} fanout={} hpwl={:.0} star={:.1} ratio={:.2}  name={}",
                        ni, f, h, s, r, net_infos[*ni].debug_name,
                    );
                }
            }
            ratios.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            if !ratios.is_empty() {
                let n_show_lo = ratios.len().min(10);
                eprintln!(
                    "    Top {} nets by star/hpwl (HPWL understates routing):",
                    n_show_lo
                );
                for (r, ni, h, s, f) in ratios.iter().take(n_show_lo) {
                    eprintln!(
                        "      net={} fanout={} hpwl={:.0} star={:.1} ratio={:.2}  name={}",
                        ni, f, h, s, r, net_infos[*ni].debug_name,
                    );
                }
            }
        }

        // Debug: compare DCD bisection vs full scan on iter 0. Gated on
        // EISENJOCH_OT_BIS_FS_DIAG=1 — the fullscan_find_best_position call inside
        // this loop runs O(grid_area * n_nets_per_cell) per cell and dominates
        // iter 0 wall time on FPGA-scale designs.
        if outer == 0 && crate::env::flag("EISENJOCH_OT_BIS_FS_DIAG") {
            let want_csv = true;
            let mut rows: Vec<String> = Vec::new();
            if want_csv {
                rows.push("ci,cur_x,cur_y,cur_cost,fs_x,fs_y,fs_cost,bis_x,bis_y,bis_cost,d_bis_fs,d_cur_fs,d_cur_bis,cost_gap_bis_fs,cost_gap_cur_fs,n_nets,n_finite_positions,pct_finite_positions,n_finite_per_net_min,n_finite_per_net_max,cur_finite,bis_finite,fs_finite,n_probes,n_probes_inf,n_improve_steps".to_string());
            }
            // Precompute, per cell, the count of (x,y) positions where ALL of its
            // nets have finite dist (i.e. where evaluate_cell_at would return
            // finite cost). This gives the "searchable region" size.
            let grid_area = (network.width as usize) * (network.height as usize);
            let mut mismatch = 0usize;
            let mut sum_d = 0i64;
            let mut max_d = 0i32;
            let mut sum_gap = 0.0f64;
            let mut max_gap = 0.0f64;
            let mut n_examined = 0usize;
            let model = NetCostModel {
                net_infos: &net_infos,
                dist_cache: &dist_cache,
                network,
                cfg,
            };
            for ci in 0..n {
                let cell_nets = &cell_net_map.map[ci];
                if cell_nets.is_empty() {
                    continue;
                }
                let cur_gx_tmp = network.tile_to_net(cell_x[ci]).round() as i32;
                let cur_gy_tmp = network.tile_to_net(cell_y[ci]).round() as i32;
                let cur_cost_tmp =
                    evaluate_cell_at(ci, cur_gx_tmp, cur_gy_tmp, cell_nets, &model, validity);
                let (bis_x, bis_y, _bis_c, n_probes, n_probes_inf, n_improve_steps) = bisect_2d(
                    ci,
                    cell_nets,
                    &model,
                    validity,
                    cur_gx_tmp,
                    cur_gy_tmp,
                    cur_cost_tmp,
                );
                let (fs_x, fs_y) = fullscan_find_best_position(
                    ci,
                    cell_nets,
                    &net_infos,
                    &dist_cache,
                    network,
                    cfg,
                    validity,
                );
                let bis_cost = evaluate_cell_at(ci, bis_x, bis_y, cell_nets, &model, validity);
                let fs_cost = evaluate_cell_at(ci, fs_x, fs_y, cell_nets, &model, validity);
                let cur_gx = network.tile_to_net(cell_x[ci]).round() as i32;
                let cur_gy = network.tile_to_net(cell_y[ci]).round() as i32;
                let cur_cost = evaluate_cell_at(ci, cur_gx, cur_gy, cell_nets, &model, validity);
                let d_bis_fs = (bis_x - fs_x).abs() + (bis_y - fs_y).abs();
                let d_cur_fs = (cur_gx - fs_x).abs() + (cur_gy - fs_y).abs();
                let d_cur_bis = (cur_gx - bis_x).abs() + (cur_gy - bis_y).abs();
                let gap_bis_fs = (bis_cost - fs_cost).max(0.0);
                let gap_cur_fs = (cur_cost - fs_cost).max(0.0);
                if bis_x != fs_x || bis_y != fs_y {
                    mismatch += 1;
                }
                sum_d += d_bis_fs as i64;
                if d_bis_fs > max_d {
                    max_d = d_bis_fs;
                }
                if gap_bis_fs.is_finite() {
                    sum_gap += gap_bis_fs;
                    if gap_bis_fs > max_gap {
                        max_gap = gap_bis_fs;
                    }
                }
                n_examined += 1;
                if want_csv {
                    // Count positions where every net touching this cell has
                    // finite dist. Expensive (O(grid * n_nets)) but one-off.
                    let mut n_finite_positions = 0usize;
                    let mut per_net_counts: Vec<usize> = Vec::with_capacity(cell_nets.len());
                    for &(net_idx, pin_idx) in cell_nets.iter() {
                        let pin = &net_infos[net_idx].pins[pin_idx];
                        if pin.is_driver {
                            per_net_counts.push(grid_area);
                            continue;
                        }
                        // Sparse rows only hold finite settled entries, so
                        // every key counts.
                        let c = dist_cache.row(net_idx).len();
                        per_net_counts.push(c);
                    }
                    for gy in 0..network.height {
                        for gx in 0..network.width {
                            let node = coord_to_node(network, gx, gy);
                            let mut all_finite = true;
                            for &(net_idx, pin_idx) in cell_nets.iter() {
                                let pin = &net_infos[net_idx].pins[pin_idx];
                                if pin.is_driver {
                                    continue;
                                }
                                if !dist_cache.get(net_idx, node).is_finite() {
                                    all_finite = false;
                                    break;
                                }
                            }
                            if all_finite {
                                n_finite_positions += 1;
                            }
                        }
                    }
                    let pct_finite = 100.0 * n_finite_positions as f64 / grid_area as f64;
                    let min_per_net = per_net_counts.iter().copied().min().unwrap_or(0);
                    let max_per_net = per_net_counts.iter().copied().max().unwrap_or(0);
                    let cur_finite = cur_cost.is_finite() as u8;
                    let bis_finite = bis_cost.is_finite() as u8;
                    let fs_finite = fs_cost.is_finite() as u8;
                    rows.push(format!(
                        "{},{},{},{:.3},{},{},{:.3},{},{},{:.3},{},{},{},{:.3},{:.3},{},{},{:.2},{},{},{},{},{},{},{},{}",
                        ci, cur_gx, cur_gy, cur_cost,
                        fs_x, fs_y, fs_cost,
                        bis_x, bis_y, bis_cost,
                        d_bis_fs, d_cur_fs, d_cur_bis,
                        gap_bis_fs, gap_cur_fs,
                        cell_nets.len(),
                        n_finite_positions, pct_finite,
                        min_per_net, max_per_net,
                        cur_finite, bis_finite, fs_finite,
                        n_probes, n_probes_inf, n_improve_steps,
                    ));
                }
            }
            let avg_d = if n_examined > 0 {
                sum_d as f64 / n_examined as f64
            } else {
                0.0
            };
            let avg_gap = if n_examined > 0 {
                sum_gap / n_examined as f64
            } else {
                0.0
            };
            eprintln!(
                "    Bisection vs fullscan (iter 0, {} cells): mismatch={}/{}  avg_manhattan={:.2}  max_manhattan={}  avg_cost_gap={:.3}  max_cost_gap={:.3}",
                n_examined, mismatch, n_examined, avg_d, max_d, avg_gap, max_gap,
            );
            if want_csv {
                let path = crate::env::var::<std::path::PathBuf>("EISENJOCH_OT_BIS_FS_DIAG_PATH")
                    .unwrap_or_else(|| std::env::temp_dir().join("eisenjoch_bis_fs_diag.csv"));
                if let Err(e) = std::fs::write(&path, rows.join("\n")) {
                    eprintln!("    could not write {}: {}", path.display(), e);
                } else {
                    eprintln!("    wrote per-cell diag to {}", path.display());
                }
            }
        }

        // Congestion diagnostic: how many pipes are actually congested?
        {
            let total_pipes = network.pipes.len();
            let mut n_used = 0usize;
            let mut n_congested = 0usize; // usage > 50% capacity
            let mut n_saturated = 0usize; // usage > 90% capacity
            let mut max_util = 0.0f64;
            let mut sum_util = 0.0f64;
            let mut n_with_cap = 0usize;
            // Overflow breakdown: absolute excess (net_count - capacity) for
            // pipes where net_count > capacity. Distinguishes "just 1 net too
            // many" (mild) from "15 nets on a cap-1 pipe" (severe / barrier
            // rejecting outright).
            let mut n_over = 0usize; // net_count > capacity
            let mut max_excess = 0.0f64; // max(net_count - capacity) in wires
            let mut sum_excess = 0.0f64;
            let mut excess_1 = 0usize; // excess == 1
            let mut excess_2_5 = 0usize; // 2..=5
            let mut excess_6_20 = 0usize; // 6..=20
            let mut excess_gt20 = 0usize; // >20
                                          // Capacity bucketing of OVERLOADED pipes to see if saturation hits
                                          // skinny (cap=1..2) wires vs fat pipes.
            let mut over_cap1 = 0usize;
            let mut over_cap2 = 0usize;
            let mut over_cap3_5 = 0usize;
            let mut over_cap_gt5 = 0usize;
            // Span breakdown of OVERLOADED pipes. Shows whether saturation
            // concentrates on span-1 (local wires) or long-range shortcuts.
            let mut over_span1 = 0usize;
            let mut over_span2_3 = 0usize;
            let mut over_span4_6 = 0usize;
            let mut over_span7_12 = 0usize;
            let mut over_span_gt12 = 0usize;
            // Cross-tab: excess=1 by cap tier (answers "is excess-1 on cap=1 or fat?")
            let mut exc1_cap1 = 0usize;
            let mut exc1_cap2_5 = 0usize;
            let mut exc1_cap_gt5 = 0usize;
            // Worst offender
            let mut worst_nc = 0.0f64;
            let mut worst_cap = 0.0f64;
            let mut worst_span = 0i32;
            for pipe in &network.pipes {
                if pipe.capacity <= 0.0 {
                    continue;
                }
                n_with_cap += 1;
                let util = pipe.net_count / pipe.capacity;
                if pipe.net_count > 0.0 {
                    n_used += 1;
                }
                if util > 0.5 {
                    n_congested += 1;
                }
                if util > 0.9 {
                    n_saturated += 1;
                }
                if util > max_util {
                    max_util = util;
                }
                sum_util += util;
                let nc = pipe.net_count;
                let cap = pipe.capacity;
                if nc > cap {
                    n_over += 1;
                    let excess = nc - cap;
                    sum_excess += excess;
                    // Span: 1 for InterTile; |dx|+|dy| for LongRange.
                    let span = match pipe.pipe_type {
                        super::network::PipeType::InterTile(_) => 1i32,
                        super::network::PipeType::LongRange { dx, dy } => dx.abs() + dy.abs(),
                    };
                    if excess > max_excess {
                        max_excess = excess;
                        worst_nc = pipe.net_count;
                        worst_cap = pipe.capacity;
                        worst_span = span;
                    }
                    if excess <= 1.0 {
                        excess_1 += 1;
                        let cap_i = cap.round() as i64;
                        match cap_i {
                            1 => exc1_cap1 += 1,
                            2..=5 => exc1_cap2_5 += 1,
                            _ => exc1_cap_gt5 += 1,
                        }
                    } else if excess <= 5.0 {
                        excess_2_5 += 1;
                    } else if excess <= 20.0 {
                        excess_6_20 += 1;
                    } else {
                        excess_gt20 += 1;
                    }
                    match cap.round() as i64 {
                        1 => over_cap1 += 1,
                        2 => over_cap2 += 1,
                        3..=5 => over_cap3_5 += 1,
                        _ => over_cap_gt5 += 1,
                    }
                    match span {
                        1 => over_span1 += 1,
                        2..=3 => over_span2_3 += 1,
                        4..=6 => over_span4_6 += 1,
                        7..=12 => over_span7_12 += 1,
                        _ => over_span_gt12 += 1,
                    }
                }
            }
            let avg_util = if n_with_cap > 0 {
                sum_util / n_with_cap as f64
            } else {
                0.0
            };
            let avg_excess = if n_over > 0 {
                sum_excess / n_over as f64
            } else {
                0.0
            };
            eprintln!(
                "    Overflow: over={} ({:.1}% of used) avg_excess={:.2} max_excess={:.2} (nc={:.2} cap={:.0} span={})  excess_buckets: <=1={} 1-5={} 5-20={} >20={}  by_cap: cap1={} cap2={} cap3-5={} cap>5={}  by_span: s1={} s2-3={} s4-6={} s7-12={} s>12={}  le1_cross: cap1={} cap2-5={} cap>5={}",
                n_over,
                100.0 * n_over as f64 / n_used.max(1) as f64,
                avg_excess, max_excess, worst_nc, worst_cap, worst_span,
                excess_1, excess_2_5, excess_6_20, excess_gt20,
                over_cap1, over_cap2, over_cap3_5, over_cap_gt5,
                over_span1, over_span2_3, over_span4_6, over_span7_12, over_span_gt12,
                exc1_cap1, exc1_cap2_5, exc1_cap_gt5,
            );
            eprintln!(
                "    Congestion: pipes={} used={} congested(>50%)={} saturated(>90%)={} max_util={:.2} avg_util={:.4}",
                total_pipes, n_used, n_congested, n_saturated, max_util, avg_util,
            );

            if crate::env::flag("EISENJOCH_OT_HOT_NETS") {
                let mut ranked: Vec<(f64, usize, f64, f64, i32)> = Vec::new();
                for (pi, pipe) in network.pipes.iter().enumerate() {
                    if pipe.capacity <= 0.0 || pipe.net_count <= pipe.capacity {
                        continue;
                    }
                    let span = match pipe.pipe_type {
                        super::network::PipeType::InterTile(_) => 1i32,
                        super::network::PipeType::LongRange { dx, dy } => dx.abs() + dy.abs(),
                    };
                    ranked.push((
                        pipe.net_count - pipe.capacity,
                        pi,
                        pipe.net_count,
                        pipe.capacity,
                        span,
                    ));
                }
                ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
                for (excess, pi, nc, cap, span) in ranked.iter().take(5) {
                    let node_from = &network.nodes[network.pipes[*pi].from as usize];
                    let node_to = &network.nodes[network.pipes[*pi].to as usize];
                    let tt_from = ctx
                        .chipdb()
                        .tile_type_name(ctx.chipdb().tile_by_xy(node_from.tile_x, node_from.tile_y))
                        .to_string();
                    let tt_to = ctx
                        .chipdb()
                        .tile_type_name(ctx.chipdb().tile_by_xy(node_to.tile_x, node_to.tile_y))
                        .to_string();
                    eprintln!(
                        "    HotPipe[{}]: excess={:.2} usage={:.2} cap={:.0} span={} endpoints=({},{}:{})<->({},{}:{})",
                        pi, excess, nc, cap, span,
                        node_from.tile_x, node_from.tile_y, tt_from,
                        node_to.tile_x, node_to.tile_y, tt_to,
                    );
                }
            }
        }

        if outer == 0 && diag_ctx.enabled {
            let rows = collect_cell_metadata(ctx, &cell_net_map, &net_infos, idx_to_cell);
            diag_ctx.dump_cell_metadata(&rows);
            let (summary_lines, fixed_rows) =
                collect_design_summary(ctx, network, idx_to_cell, cell_buckets, type_aware);
            diag_ctx.dump_design_summary(&summary_lines);
            diag_ctx.dump_fixed_cells(&fixed_rows);
        }

        if crate::env::flag("EISENJOCH_OT_DETERMINISM") {
            let mut h: u64 = 0;
            for (x, y) in cell_x.iter().zip(cell_y.iter()) {
                h = h
                    .rotate_left(5)
                    .wrapping_add(x.to_bits())
                    .rotate_left(7)
                    .wrapping_add(y.to_bits());
            }
            eprintln!("    det_presweep[outer={}]: pos={:016x}", outer, h);
        }
        diag_ctx.sweep_begin(n, outer);
        eprintln!(
            "PHASE_MARK outer={} enter=dcd_sweep rss={:.0}MB",
            outer,
            process_rss_kb() as f64 / 1024.0
        );
        let t_dcd = std::time::Instant::now();
        let sweep_inputs = SweepInputs {
            cell_net_map: &cell_net_map,
            network,
            cfg,
            validity,
            mux_tracker: &mux_tracker,
        };
        let moved = match cfg.sweep_mode {
            super::config::SweepMode::JacobiHub | super::config::SweepMode::JacobiFullscan => {
                place_dcd_sweep(
                    &sweep_inputs,
                    SweepState {
                        net_infos: &mut net_infos,
                        cell_x,
                        cell_y,
                        diag: &mut diag_ctx,
                    },
                    &dist_cache,
                    theta_iter,
                )
            }
            super::config::SweepMode::SequentialBisection => place_dcd_sweep_sequential_bisection(
                &sweep_inputs,
                SweepState {
                    net_infos: &mut net_infos,
                    cell_x,
                    cell_y,
                    diag: &mut diag_ctx,
                },
                &mut dist_cache,
                &ws_pool,
            ),
            super::config::SweepMode::JacobiBisection => place_dcd_sweep_jacobi_bisection(
                &sweep_inputs,
                SweepState {
                    net_infos: &mut net_infos,
                    cell_x,
                    cell_y,
                    diag: &mut diag_ctx,
                },
                &dist_cache,
            ),
            super::config::SweepMode::JacobiBB => {
                let want_perf = crate::env::flag("EISENJOCH_OT_BB_PERF");

                // Forward pass: build pyramids from current dist_cache, then
                // optimize every cell in topological order (drivers before
                // sinks).
                let t_pyr = std::time::Instant::now();
                let pyramids =
                    region_min::build_all(&dist_cache.rows, network.width, network.height);
                let pyr_ms = t_pyr.elapsed().as_millis();
                if want_perf {
                    let bytes: usize = pyramids.iter().map(|p| p.heap_bytes()).sum();
                    eprintln!(
                        "    bb_pyramid_build: {}ms, {} nets, {:.1} MB",
                        pyr_ms,
                        pyramids.len(),
                        bytes as f64 / (1024.0 * 1024.0),
                    );
                }
                // First-iter verification: BB must match fullscan argmin
                // (same cost). Different (x,y) is allowed when the cost surface
                // has ties.
                if outer == 0 && crate::env::flag("EISENJOCH_OT_BB_VS_FS_DIAG") {
                    let mut cost_mismatch = 0usize;
                    let mut pos_mismatch = 0usize;
                    let mut max_cost_gap = 0.0f64;
                    let mut sum_cost_gap = 0.0f64;
                    let model = NetCostModel {
                        net_infos: &net_infos,
                        dist_cache: &dist_cache,
                        network,
                        cfg,
                    };
                    for ci in 0..n {
                        let cell_nets = &cell_net_map.map[ci];
                        if cell_nets.is_empty() {
                            continue;
                        }
                        let ogx = network.tile_to_net(cell_x[ci]).round() as i32;
                        let ogy = network.tile_to_net(cell_y[ci]).round() as i32;
                        let cur = evaluate_cell_at(ci, ogx, ogy, cell_nets, &model, validity);
                        let (bx, by, bc, _ne) = bb_2d(cell_nets, &model, &pyramids, ogx, ogy, cur);
                        let (fx, fy) = fullscan_find_best_position(
                            ci,
                            cell_nets,
                            &net_infos,
                            &dist_cache,
                            network,
                            cfg,
                            validity,
                        );
                        let fc = evaluate_cell_at(ci, fx, fy, cell_nets, &model, validity);
                        if bx != fx || by != fy {
                            pos_mismatch += 1;
                        }
                        let gap = (bc - fc).abs();
                        if gap > 1e-9 {
                            cost_mismatch += 1;
                        }
                        if gap.is_finite() {
                            if gap > max_cost_gap {
                                max_cost_gap = gap;
                            }
                            sum_cost_gap += gap;
                        }
                    }
                    let avg = sum_cost_gap / n.max(1) as f64;
                    eprintln!(
                        "    BB vs fullscan (iter 0, {} cells): cost_mismatch={}  pos_mismatch={}  avg_cost_gap={:.6}  max_cost_gap={:.6}",
                        n, cost_mismatch, pos_mismatch, avg, max_cost_gap,
                    );
                }
                place_dcd_sweep_jacobi_bb(
                    &sweep_inputs,
                    SweepState {
                        net_infos: &mut net_infos,
                        cell_x,
                        cell_y,
                        diag: &mut diag_ctx,
                    },
                    &dist_cache,
                    &pyramids,
                    cell_net_map
                        .topo_order
                        .as_ref()
                        .expect("JacobiBB needs the topological order"),
                )
            }
            super::config::SweepMode::MedianDiag => place_dcd_sweep_median(
                &sweep_inputs,
                SweepState {
                    net_infos: &mut net_infos,
                    cell_x,
                    cell_y,
                    diag: &mut diag_ctx,
                },
            ),
            super::config::SweepMode::ColoredGs => {
                let threshold = crate::env::var::<usize>("EISENJOCH_OT_COLOR_FANOUT").unwrap_or(16);
                let coloring = build_cell_coloring(&net_infos, &cell_net_map, n, threshold);
                if outer == 0 {
                    eprintln!(
                        "    ColoredGS: C={} colors (fanout_threshold={}, {} high-fanout nets excluded)",
                        coloring.num_colors, threshold, coloring.n_high_fanout_excluded,
                    );
                }
                place_dcd_sweep_colored_gs(
                    &mut net_infos,
                    &cell_net_map,
                    &mut dist_cache,
                    &coloring,
                    cell_x,
                    cell_y,
                    network,
                    cfg,
                    validity,
                    &mux_tracker,
                    &mut diag_ctx,
                    &ws_pool,
                )
            }
        };
        if crate::env::flag("EISENJOCH_OT_DETERMINISM") {
            let mut h: u64 = 0;
            for (x, y) in cell_x.iter().zip(cell_y.iter()) {
                h = h
                    .rotate_left(5)
                    .wrapping_add(x.to_bits())
                    .rotate_left(7)
                    .wrapping_add(y.to_bits());
            }
            eprintln!(
                "    det_postsweep[outer={}]: pos={:016x} moved={}",
                outer, h, moved
            );
        }
        eprintln!(
            "PHASE_MARK outer={} leave=dcd_sweep rss={:.0}MB",
            outer,
            process_rss_kb() as f64 / 1024.0
        );
        let dcd_ms = t_dcd.elapsed().as_millis();

        analytic::clamp_positions(cell_x, cell_y, phys_max_x, phys_max_y);

        eprintln!(
            "PHASE_MARK outer={} enter=post_refresh rss={:.0}MB",
            outer,
            process_rss_kb() as f64 / 1024.0
        );
        let t_post_refresh = std::time::Instant::now();
        let t_collect2 = std::time::Instant::now();
        let mut post_net_infos = std::mem::take(&mut post_netinfo_buf);
        refresh_net_infos(
            &mut post_net_infos,
            ctx,
            &named_nets,
            cell_to_idx,
            cell_x,
            cell_y,
            network,
        );
        COLLECT_NS.fetch_add(
            t_collect2.elapsed().as_nanos() as u64,
            AtomicOrdering::Relaxed,
        );
        let post_cell_net_map =
            CellNetMap::build_cached(&post_net_infos, n, want_topo_order(cfg), &mut netmap_cache);
        let (state_energy, refresh_ms, solve_stats) = if cfg.path_model == PathModel::BresenhamLogit
        {
            let post_solve = solve_bresenham_usage_only(network, &post_net_infos, cfg, solve_pool);
            apply_usage_for_next_iter(network, &post_solve.edge_usage, cfg, solve_pool);
            let refresh_ms = pre_refresh_ms + t_post_refresh.elapsed().as_millis();

            let mut solve_stats = pre_solve.stats;
            solve_stats.total_solves += post_solve.stats.total_solves;
            solve_stats.failures += post_solve.stats.failures;
            (post_solve.energy, refresh_ms, solve_stats)
        } else {
            dist_cache.ensure_shape(post_net_infos.len(), n_nodes);
            let rss_before_post = process_rss_kb();
            let post_solve = solve_usage_and_energy(
                &SolveInputs {
                    network,
                    net_infos: &post_net_infos,
                    cfg,
                    solve_pool,
                    ws_pool: &ws_pool,
                },
                &mut dist_cache,
                displacement_table.as_ref(),
            );
            let rss_after_post = process_rss_kb();
            {
                // The post-solve is the only full solve pass after outer=0
                // (the pre-solve skips every net), so this is where the
                // refresh cost actually is.
                let solves = post_solve.diag_solves.max(1);
                let settle_avg = post_solve.diag_settle_sum as f64 / solves as f64;
                let above_avg = post_solve.diag_above_sum as f64 / solves as f64;
                eprintln!(
                    "    post_solve_diag[outer={}]: solves={} cap_armed={} ({:.1}%) settle_avg={:.0} above_sink_avg={:.0} ({:.1}%) settle_max={}",
                    outer,
                    post_solve.diag_solves,
                    post_solve.diag_cap_armed,
                    100.0 * post_solve.diag_cap_armed as f64 / solves as f64,
                    settle_avg,
                    above_avg,
                    if settle_avg > 0.0 { 100.0 * above_avg / settle_avg } else { 0.0 },
                    post_solve.diag_settle_max,
                );
                let nz_avg = post_solve.diag_load_nz_sum as f64 / solves as f64;
                let mat_avg = post_solve.diag_load_mat_sum as f64 / solves as f64;
                eprintln!(
                    "    load_support[outer={}]: settle_avg={:.0} load_nz_avg={:.0} ({:.1}%) load_material_avg={:.0} ({:.1}%)",
                    outer,
                    settle_avg,
                    nz_avg,
                    if settle_avg > 0.0 { 100.0 * nz_avg / settle_avg } else { 0.0 },
                    mat_avg,
                    if settle_avg > 0.0 { 100.0 * mat_avg / settle_avg } else { 0.0 },
                );
                let heur_avg = post_solve.diag_heur_prune_sum as f64 / solves as f64;
                eprintln!(
                    "    prune_ceiling[outer={}]: settle_avg={:.0} heuristic_prunable_avg={:.0} ({:.1}%) vs oracle_zero_load={:.1}%",
                    outer,
                    settle_avg,
                    heur_avg,
                    if settle_avg > 0.0 { 100.0 * heur_avg / settle_avg } else { 0.0 },
                    if settle_avg > 0.0 { 100.0 * (settle_avg - nz_avg) / settle_avg } else { 0.0 },
                );
                let total_settles: u64 = post_solve.diag_hist_settles.iter().sum();
                let labels = ["<100", "<1k", "<5k", "<20k", "<60k", ">=60k"];
                let hist: Vec<String> = (0..6)
                    .map(|b| {
                        format!(
                            "{}: {}nets/{:.1}%work",
                            labels[b],
                            post_solve.diag_hist_nets[b],
                            if total_settles > 0 {
                                100.0 * post_solve.diag_hist_settles[b] as f64
                                    / total_settles as f64
                            } else {
                                0.0
                            }
                        )
                    })
                    .collect();
                eprintln!("    settle_hist[outer={}]: {}", outer, hist.join("  "));
                let fan_labels = [
                    "fan1",
                    "fan2-4",
                    "fan5-16",
                    "fan17-64",
                    "fan65-256",
                    "fan>256",
                ];
                let fan: Vec<String> = (0..6)
                    .map(|b| {
                        format!(
                            "{}: {}nets/{:.1}%work",
                            fan_labels[b],
                            post_solve.diag_fan_nets[b],
                            if total_settles > 0 {
                                100.0 * post_solve.diag_fan_settles[b] as f64 / total_settles as f64
                            } else {
                                0.0
                            }
                        )
                    })
                    .collect();
                eprintln!("    fanout_hist[outer={}]: {}", outer, fan.join("  "));
            }
            apply_usage_for_next_iter(network, &post_solve.edge_usage, cfg, solve_pool);
            let refresh_ms = pre_refresh_ms + t_post_refresh.elapsed().as_millis();
            eprintln!(
                "    rss_probe[outer={}]: pre_post_solve={:.0}MB post_post_solve={:.0}MB after_apply={:.0}MB",
                outer,
                rss_before_post as f64 / 1024.0,
                rss_after_post as f64 / 1024.0,
                process_rss_kb() as f64 / 1024.0,
            );

            if crate::env::flag("EISENJOCH_OT_DETERMINISM") {
                let mut h_pos: u64 = 0;
                for (x, y) in cell_x.iter().zip(cell_y.iter()) {
                    h_pos = h_pos
                        .rotate_left(5)
                        .wrapping_add(x.to_bits())
                        .rotate_left(7)
                        .wrapping_add(y.to_bits());
                }
                let mut h_usage: u64 = 0;
                for u in &post_solve.edge_usage {
                    h_usage = h_usage.rotate_left(5).wrapping_add(u.to_bits());
                }
                let mut h_cost: u64 = 0;
                for pipe_idx in 0..network.num_pipes() {
                    h_cost = h_cost
                        .rotate_left(5)
                        .wrapping_add(network.pipe_cost(pipe_idx).to_bits());
                }
                eprintln!(
                    "    determinism[outer={}]: pos={:016x} usage={:016x} cost={:016x} energy={:.17e}",
                    outer, h_pos, h_usage, h_cost, post_solve.energy,
                );
            }
            let mut solve_stats = pre_solve.stats;
            solve_stats.total_solves += post_solve.stats.total_solves;
            solve_stats.total_heap_pops += post_solve.stats.total_heap_pops;
            solve_stats.max_heap_pops = solve_stats
                .max_heap_pops
                .max(post_solve.stats.max_heap_pops);
            solve_stats.failures += post_solve.stats.failures;
            // Capture post-solve pin layout: this is what the next iter's
            // pre-solve will see as "current" pin state, so comparing against
            // this tells us which nets can skip re-solving.
            prev_solve_pin_sigs.clear();
            prev_solve_pin_sigs.extend(
                post_net_infos
                    .iter()
                    .map(|info| info.pins.iter().map(|p| p.node).collect::<Vec<usize>>()),
            );
            (post_solve.energy, refresh_ms, solve_stats)
        };

        let t_line = std::time::Instant::now();
        let line = demand::continuous_line_estimate(ctx, cell_to_idx, cell_x, cell_y, network);
        LINE_NS.fetch_add(t_line.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
        let friction = super::congestion::compute_friction_energy(network);
        let (max_overflow, n_overflow, overflow_excess) = type_aware.compute_overflow(
            cell_buckets,
            cell_pin_weights,
            cell_x,
            cell_y,
            phys_grid_w,
            phys_grid_h,
        );

        let state = ObjState {
            energy: state_energy,
            line,
            friction,
            max_overflow,
            n_overflow,
            overflow_excess,
        };

        // Continuation step: trust the schedule, take this iter's state. The
        // diag `accepted` flag is true when this iter's line dropped versus
        // the previous iter (placement quality improved); `d_friction` is the
        // step delta. These are display-only — they do not gate progress.
        let accepted = prev_state.is_none_or(|prev| state.line < prev.line);
        let d_energy = prev_state.map_or(0.0, |prev| state.energy - prev.energy);
        let d_friction = prev_state.map_or(0.0, |prev| state.friction - prev.friction);
        if !mux_tracker.is_legal() {
            mux_tracker.report(&format!("sweep {} LEAK", outer));
        }

        // Drain this iter's per-tile reject counts into the Lagrangian
        // pressure field. Next iter's `evaluate_cell_at` will see the
        // updated `dist_cache.tile_pressure`. We resize defensively in
        // case `n_nodes` changed under `ensure_shape` (shouldn't, but
        // guards against future net_count refreshes that may shrink/grow
        // the grid).
        if cfg.tile_pressure_weight > 0.0 {
            if dist_cache.tile_pressure.len() != n_nodes {
                dist_cache.tile_pressure.resize(n_nodes, 0.0);
            }
            let width = network.width;
            let drained = mux_tracker.drain_rejection_pressure(
                cfg.tile_pressure_decay,
                cfg.tile_pressure_step,
                &mut dist_cache.tile_pressure,
                |gx, gy| (gy as usize) * (width as usize) + (gx as usize),
            );
            let (mut sum, mut maxp, mut nonzero) = (0.0f64, 0.0f64, 0usize);
            for &p in &dist_cache.tile_pressure {
                if p > 0.0 {
                    sum += p;
                    nonzero += 1;
                    if p > maxp {
                        maxp = p;
                    }
                }
            }
            eprintln!(
                "    tile_pressure[outer={}]: drained_rejects={} nonzero_tiles={} max={:.3} mean_nz={:.3} weight={:.3} decay={:.3} step={:.3}",
                outer, drained, nonzero, maxp,
                if nonzero > 0 { sum / nonzero as f64 } else { 0.0 },
                cfg.tile_pressure_weight, cfg.tile_pressure_decay, cfg.tile_pressure_step,
            );
        }

        // Average per-cell Manhattan displacement vs the previous iter's
        // committed positions. At a fixed point cells stop moving (or only
        // jitter sub-tile via softmin). Threshold-stalling on this is the
        // proper convergence signal for a continuation method.
        let disp_avg = match (&prev_cell_x, &prev_cell_y) {
            (Some(px), Some(py)) => {
                let mut sum = 0.0f64;
                for i in 0..n {
                    sum += (cell_x[i] - px[i]).abs();
                    sum += (cell_y[i] - py[i]).abs();
                }
                if n == 0 {
                    0.0
                } else {
                    sum / n as f64
                }
            }
            _ => f64::INFINITY,
        };
        if disp_avg < disp_tol {
            disp_stalls += 1;
        } else {
            disp_stalls = 0;
        }
        prev_cell_x = Some(cell_x.to_vec());
        prev_cell_y = Some(cell_y.to_vec());
        prev_state = Some(state);
        last_state = Some(state);

        // Diagnostic: per-net HPWL (tile coords via network nodes) and sweep summary.
        if diag_ctx.enabled {
            let (net_names, net_fanout, net_hpwl) = per_net_hpwl(&post_net_infos, network);
            let bb = compute_bounding_boxes(cell_x, cell_y, &post_net_infos, network);
            diag_ctx.sweep_end(
                &SweepSummary {
                    n_cells: n,
                    line,
                    friction,
                    max_overflow,
                    n_overflow,
                    overflow_excess,
                    moves_committed: moved,
                    accepted,
                    d_friction,
                },
                &net_names,
                &net_fanout,
                &net_hpwl,
                &bb,
            );
        }

        // Energy decomposition: how much of the current energy is the
        // underlying wire-length cost vs. the congestion penalty. For each
        // pipe, `base_resistance * net_count` is the part the pipe would
        // cost if R_eff were at its floor (no congestion), while
        // `R_eff * net_count` is what it actually costs now. The difference
        // is the congestion contribution. This is weighted by `net_count`
        // rather than real tree traversals, so it is an approximation of
        // the exact tree-cost decomposition — but it tracks R_eff and
        // usage directly and is cheap per iter.
        let mut sum_base = 0.0f64;
        let mut sum_eff = 0.0f64;
        let mut n_sat = 0usize;
        let mut max_util = 0.0f64;
        for (pipe_idx, pipe) in network.pipes.iter().enumerate() {
            let nc = pipe.net_count;
            if nc <= 0.0 {
                continue;
            }
            let r_eff = network.pipe_cost(pipe_idx);
            sum_base += pipe.base_resistance * nc;
            sum_eff += r_eff * nc;
            if pipe.capacity > 0.0 {
                let u = nc / pipe.capacity;
                if u > max_util {
                    max_util = u;
                }
                if u > 0.9 {
                    n_sat += 1;
                }
            }
        }
        let cong_share = if sum_eff > 0.0 {
            (sum_eff - sum_base) / sum_eff
        } else {
            0.0
        };
        // R_eff / base ratio distribution on USED pipes. Buckets quantify
        // which congestion regime each pipe is in; pool-flipping across
        // iters is what drives energy oscillation.
        let mut r_lo = 0usize; // <=2x base (healthy)
        let mut r_med = 0usize; // 2x..10x
        let mut r_hi = 0usize; // 10x..100x
        let mut r_sat = 0usize; // >=100x (near / at eps clamp)
        for (pipe_idx, pipe) in network.pipes.iter().enumerate() {
            if pipe.net_count == 0.0 || pipe.base_resistance <= 0.0 {
                continue;
            }
            let r_eff = network.pipe_cost(pipe_idx);
            let ratio = r_eff / pipe.base_resistance;
            if ratio < 2.0 {
                r_lo += 1;
            } else if ratio < 10.0 {
                r_med += 1;
            } else if ratio < 100.0 {
                r_hi += 1;
            } else {
                r_sat += 1;
            }
        }
        // `beckmann` is the potential the iteration ought to be descending;
        // `base`/`max_util` are the congestion-free wirelength cost and the
        // real occupancy peak. None of the three contains the hardening term,
        // so they stay comparable across congestion arms — unlike
        // `cong_share`, which rises by construction once history is on.
        let beckmann = super::congestion::compute_beckmann_potential(network);
        let hist_total: f64 = network.pipe_history.iter().sum();
        eprintln!(
            "    E_decomp: base={:.1} eff={:.1} cong={:.1} cong_share={:.1}% sat_pipes={} max_util={:.2}  R_buckets: 1-2x={} 2-10x={} 10-100x={} >=100x={}",
            sum_base, sum_eff, sum_eff - sum_base, cong_share * 100.0, n_sat, max_util,
            r_lo, r_med, r_hi, r_sat,
        );
        eprintln!(
            "    E_potential: beckmann={:.1} history_total={:.1}",
            beckmann, hist_total,
        );
        if network.span_cost_table.enabled {
            let s = &network.span_cost_table.stats;
            let hit_rate = if s.lookups > 0 {
                100.0 * s.hits as f64 / s.lookups as f64
            } else {
                0.0
            };
            eprintln!(
                "    SpanCache: epoch={} entries={} lookups={} hits={} misses={} hit_rate={:.1}%",
                s.epoch, s.entries, s.lookups, s.hits, s.misses, hit_rate,
            );
        }

        // Random pair-swap probe: tests whether the current placement is a
        // coordinate-descent local minimum (exact single-cell argmin) but NOT
        // a coupled-move minimum. For N random pairs (i, j), compute whether
        // swapping P_i <-> P_j would reduce sink-side cost under the frozen
        // dist_cache. Uses `evaluate_cell_at` which sums Σ_sinks dist_cache[net][node]
        // and skips driver-side cost. If many pairs show improvement, the
        // plateau is a CD trap; if few, the plateau is driven by driver-
        // blindness or missing cluster moves.
        if let Some(n_probe) = crate::env::var::<usize>("EISENJOCH_OT_SWAP_PROBE") {
            if n_probe > 0 && n >= 2 {
                // xorshift64 (no external rand dep needed for a diagnostic)
                let mut rng_state = cfg
                    .seed
                    .wrapping_add(outer as u64)
                    .wrapping_add(0x9E37_79B9_7F4A_7C15);
                if rng_state == 0 {
                    rng_state = 1;
                }
                let mut xs = || -> u64 {
                    let mut x = rng_state;
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    rng_state = x;
                    x
                };
                let mut n_tested = 0usize;
                let mut n_improve = 0usize;
                let mut sum_improve = 0.0f64;
                let mut max_improve = 0.0f64;
                let mut best_pair: Option<(usize, usize, f64)> = None;
                let mut sum_delta = 0.0f64;
                let model = NetCostModel {
                    net_infos: &post_net_infos,
                    dist_cache: &dist_cache,
                    network,
                    cfg,
                };
                for _ in 0..n_probe {
                    let i = (xs() as usize) % n;
                    let mut j = (xs() as usize) % n;
                    while j == i {
                        j = (xs() as usize) % n;
                    }
                    let nets_i = &post_cell_net_map.map[i];
                    let nets_j = &post_cell_net_map.map[j];
                    if nets_i.is_empty() || nets_j.is_empty() {
                        continue;
                    }
                    let xi = network.tile_to_net(cell_x[i]).round() as i32;
                    let yi = network.tile_to_net(cell_y[i]).round() as i32;
                    let xj = network.tile_to_net(cell_x[j]).round() as i32;
                    let yj = network.tile_to_net(cell_y[j]).round() as i32;
                    let pre_i = evaluate_cell_at(i, xi, yi, nets_i, &model, validity);
                    let pre_j = evaluate_cell_at(j, xj, yj, nets_j, &model, validity);
                    let post_i = evaluate_cell_at(i, xj, yj, nets_i, &model, validity);
                    let post_j = evaluate_cell_at(j, xi, yi, nets_j, &model, validity);
                    if !(pre_i.is_finite()
                        && pre_j.is_finite()
                        && post_i.is_finite()
                        && post_j.is_finite())
                    {
                        continue;
                    }
                    let delta = (post_i + post_j) - (pre_i + pre_j);
                    n_tested += 1;
                    sum_delta += delta;
                    if delta < -1e-9 {
                        n_improve += 1;
                        let imp = -delta;
                        sum_improve += imp;
                        if imp > max_improve {
                            max_improve = imp;
                            best_pair = Some((i, j, imp));
                        }
                    }
                }
                let pct = if n_tested > 0 {
                    100.0 * n_improve as f64 / n_tested as f64
                } else {
                    0.0
                };
                let avg_imp = if n_improve > 0 {
                    sum_improve / n_improve as f64
                } else {
                    0.0
                };
                let avg_delta = if n_tested > 0 {
                    sum_delta / n_tested as f64
                } else {
                    0.0
                };
                let bp = best_pair
                    .map(|(i, j, d)| format!("best=(ci={},cj={},d=-{:.2})", i, j, d))
                    .unwrap_or_else(|| "best=none".to_string());
                eprintln!(
                    "    SwapProbe: tested={} improving={} ({:.1}%) avg_delta={:+.3} avg_improve={:.2} max_improve={:.2} {}",
                    n_tested, n_improve, pct, avg_delta, avg_imp, max_improve, bp,
                );
            }
        }

        eprintln!(
            "  DCD {:3}: nets={} line={:.0} energy={:.3} dE={:+.3} friction={:.1} bins={:.1}x({}) excess={:.1} moved={} disp={:.3} solves={} skip={} pops={} theta={:.3} refresh={}ms dcd={}ms total={}ms",
            outer,
            post_net_infos.len(),
            line,
            state.energy,
            d_energy,
            friction,
            max_overflow,
            n_overflow,
            overflow_excess,
            moved,
            disp_avg,
            solve_stats.total_solves,
            n_skipped,
            solve_stats.total_heap_pops,
            theta_iter,
            refresh_ms,
            dcd_ms,
            t_outer.elapsed().as_millis(),
        );

        let (entries, capacity, est_bytes) = dist_cache.memory_stats();
        eprintln!(
            "    cache_stats: entries={} capacity={} est_mb={:.0} rss_mb={:.0}",
            entries,
            capacity,
            est_bytes as f64 / (1024.0 * 1024.0),
            process_rss_kb() as f64 / 1024.0,
        );

        netinfo_buf = net_infos;
        post_netinfo_buf = post_net_infos;

        // A stationary warm softmin can still move when its distribution
        // sharpens. Finish at the configured end temperature before stopping.
        if (moved == 0 || disp_stalls >= max_disp_stalls)
            && matches!(
                cfg.sweep_mode,
                super::config::SweepMode::JacobiFullscan | super::config::SweepMode::JacobiHub
            )
            && cfg.softmin_enabled
            && theta_iter < cfg.softmin_theta_end
            && outer + 1 < max_iter
        {
            finish_annealing = true;
            disp_stalls = 0;
            continue;
        }
        if moved == 0 {
            eprintln!("  DCD converged: no cells moved in iteration {}", outer);
            break;
        }
        if disp_stalls >= max_disp_stalls {
            eprintln!(
                "  DCD converged: avg per-cell displacement < {:.3} tile for {} iters",
                disp_tol, disp_stalls,
            );
            break;
        }
    }

    diag_ctx.finalize(network);

    let final_state = last_state.unwrap_or(ObjState {
        energy: 0.0,
        line: 0.0,
        friction: 0.0,
        max_overflow: 0.0,
        n_overflow: 0,
        overflow_excess: 0.0,
    });
    eprintln!(
        "DCD done: energy={:.3} line={:.0} friction={:.1} bins={:.1}x({}) excess={:.1}",
        final_state.energy,
        final_state.line,
        final_state.friction,
        final_state.max_overflow,
        final_state.n_overflow,
        final_state.overflow_excess,
    );
    eprintln!(
        "MuxSlotTracker: {} commit rejections over entire DCD",
        mux_tracker.rejected(),
    );
    mux_tracker.report("post-DCD");
    final_state.energy
}
