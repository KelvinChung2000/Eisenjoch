//! Discrete coordinate descent over all movable cell coordinates: sweeps score
//! moves against a frozen resistance field and cached Dial-logit costs, and
//! pipe usage and conductance refresh between sweeps.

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
    log::info!(
        "  ALG_T collect_net_infos_total: {:.2}s",
        COLLECT_NS.load(AtomicOrdering::Relaxed) as f64 / 1e9
    );
    log::info!(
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
use super::region_min::{self, RegionMinPyramid};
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
    refresh_net_infos, want_topo_order, CellNetMap, NameFilteredNets, SolveAccum,
    FANOUT_HIST_LABELS, HIST_BUCKETS, SETTLE_HIST_LABELS,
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

/// Moves every cell whose start tile its type cannot occupy onto its bound BEL,
/// since DCD finds no valid candidate near such a cell and leaves it there.
/// Returns how many cells moved; panics on an unbound cell.
fn snap_invalid_starts_to_bels(
    ctx: &Context,
    idx_to_cell: &[CellId],
    validity: &CellValidityMask,
    network: &PipeNetwork,
    cell_x: &mut [f64],
    cell_y: &mut [f64],
) -> usize {
    let mut n_snapped = 0;
    for (i, &cell_id) in idx_to_cell.iter().enumerate() {
        let gx = network.tile_to_net(cell_x[i]).round() as i32;
        let gy = network.tile_to_net(cell_y[i]).round() as i32;
        if validity.is_valid(i, gx, gy) {
            continue;
        }
        let bel = ctx.design.cell(cell_id).bel.unwrap_or_else(|| {
            panic!("cell {cell_id:?} starts DCD on an invalid tile with no bound BEL")
        });
        let loc = ctx.bel(bel).loc();
        cell_x[i] = f64::from(loc.x - network.x0);
        cell_y[i] = f64::from(loc.y - network.y0);
        n_snapped += 1;
    }
    n_snapped
}

pub(super) fn run_inner_outer(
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
    // One pool for the whole placement: workspaces are chip-sized.
    let ws_pool = WorkspacePool::new(n_nodes);
    let max_iter = cfg.max_outer_iters.max(1);
    let mut diag_ctx = DiagCtx::from_env();

    let validity =
        CellValidityMask::build(ctx, idx_to_cell, type_aware, network.width, network.height);
    let validity = &validity;
    let n_snapped =
        snap_invalid_starts_to_bels(ctx, idx_to_cell, validity, network, cell_x, cell_y);
    log::info!("DCD start: {n_snapped} cells moved from an invalid tile to their bound BEL");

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
        log::info!(
            "DCD diag: instrumentation ON, output dir $TMPDIR/eisenjoch_ot_diag (or $EISENJOCH_OT_DIAG_DIR)"
        );
    }

    log::info!(
        "DCD placer: {} cells, {} nodes, outer_iters={}, dcd_iters_per_cell={}, graph_model={:?}",
        n,
        n_nodes,
        max_iter,
        cfg.dcd_iters_per_cell,
        cfg.graph_model,
    );
    report_static_memory(network, validity);
    if cfg.softmin_enabled {
        log::info!(
            "Softmin position update: enabled, theta {:.3} -> {:.3} (anneal over {} iters)",
            cfg.softmin_theta_start,
            cfg.softmin_theta_end,
            max_iter,
        );
    } else {
        log::info!("Softmin position update: disabled (hard argmin commit)");
    }

    // Continuation method: take the converged state instead of rolling back to
    // a best iterate. Stop once average per-cell displacement stays below
    // `EISENJOCH_OT_DISP_TOL` tiles for `EISENJOCH_OT_DISP_STALL` iterations.
    let disp_tol = crate::env::var::<f64>("EISENJOCH_OT_DISP_TOL").map_or(0.5, |v| v.max(0.0));
    let max_disp_stalls = crate::env::var::<usize>("EISENJOCH_OT_DISP_STALL").unwrap_or(3);
    let mut disp_stalls = 0usize;
    let mut finish_annealing = false;
    let mut prev_cell_x: Option<Vec<f64>> = None;
    let mut prev_cell_y: Option<Vec<f64>> = None;
    let mut prev_state: Option<ObjState> = None;
    let mut last_state: Option<ObjState> = None;
    // Pin layout after the previous post-solve; nets whose layout is unchanged
    // reuse their `dist_cache` row.
    let mut prev_solve_pin_sigs: Vec<Vec<usize>> = Vec::new();
    let mut netmap_cache: Option<Arc<CellNetMap>> = None;
    let named_nets = NameFilteredNets::new(ctx, alive_net_ids, cfg);
    let mut netinfo_buf: Vec<NetInfo> = Vec::new();
    let mut post_netinfo_buf: Vec<NetInfo> = Vec::new();
    log::info!(
        "  ALG_T dcd_setup_done: {:.2}s (pre-loop)",
        t_dcd_entry.elapsed().as_secs_f64()
    );
    for outer in 0..max_iter {
        let t_outer = std::time::Instant::now();

        let theta_iter = softmin_theta(cfg, outer, max_iter, finish_annealing);
        let t_collect = std::time::Instant::now();
        // Taken, not borrowed: an exit that never returns it costs one rebuild,
        // never a wrong answer.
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

        compute_path_weights(&mut dist_cache, &net_infos, cfg);
        if cfg.steiner_weight > 0.0 {
            compute_steiner_centroids(&mut dist_cache, &net_infos, network);
        }
        if cfg.mst_edge_weight > 0.0 {
            compute_mst_neighbors(&mut dist_cache, &net_infos, network);
        }

        let skip_mask: Option<Vec<bool>> =
            if dist_cache_was_realloced || prev_solve_pin_sigs.len() != net_infos.len() {
                None
            } else {
                Some(nets_with_unchanged_pins(&net_infos, &prev_solve_pin_sigs))
            };
        let n_skipped = skip_mask
            .as_ref()
            .map_or(0, |m| m.iter().filter(|b| **b).count());

        let t_refresh = std::time::Instant::now();
        if set_analytic_phase(outer) {
            log::info!(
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
        log::info!(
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
            log::info!(
                "    determinism_pre[outer={}]: pos_in={:016x} dist={:016x} energy={:.17e}",
                outer,
                positions_hash(cell_x, cell_y),
                dist_cache_hash(&dist_cache),
                pre_solve.energy,
            );
        }
        let pre_refresh_ms = t_refresh.elapsed().as_millis();
        let (entries_pre, capacity_pre, est_pre) = dist_cache.memory_stats();
        log::info!(
            "    rss_probe[outer={}]: pre_refresh_rss={:.0}MB post_pre_solve_rss={:.0}MB cache_entries={} cache_cap={} cache_est_mb={:.0}",
            outer,
            rss_before_pre_solve as f64 / 1024.0,
            process_rss_kb() as f64 / 1024.0,
            entries_pre,
            capacity_pre,
            est_pre as f64 / (1024.0 * 1024.0),
        );
        report_pre_solve_diag(outer, &pre_solve);

        // Iteration 0: confirm LUT/FF cells land on CLB tiles, not BRAM/DSP/IO columns.
        if outer == 0 {
            report_cell_tile_types(ctx, network, cell_x, cell_y);
        }

        // `EISENJOCH_OT_HPWL_CHECK`: must run right after the pre-sweep solve,
        // while `dist_cache` matches the pin nodes the sweep is about to move.
        if crate::env::flag("EISENJOCH_OT_HPWL_CHECK") {
            report_hpwl_check(network, &net_infos, &dist_cache);
        }

        // `EISENJOCH_OT_BIS_FS_DIAG=1`: compare bisection with fullscan on
        // iteration 0; the fullscan dominates wall time at FPGA scale.
        if outer == 0 && crate::env::flag("EISENJOCH_OT_BIS_FS_DIAG") {
            let model = NetCostModel {
                net_infos: &net_infos,
                dist_cache: &dist_cache,
                network,
                cfg,
            };
            report_bisection_vs_fullscan(&model, &cell_net_map, validity, cell_x, cell_y);
        }

        report_pipe_congestion(ctx, network);

        if outer == 0 && diag_ctx.enabled {
            let rows = collect_cell_metadata(ctx, &cell_net_map, &net_infos, idx_to_cell);
            diag_ctx.dump_cell_metadata(&rows);
            let (summary_lines, fixed_rows) =
                collect_design_summary(ctx, network, idx_to_cell, cell_buckets, type_aware);
            diag_ctx.dump_design_summary(&summary_lines);
            diag_ctx.dump_fixed_cells(&fixed_rows);
        }

        if crate::env::flag("EISENJOCH_OT_DETERMINISM") {
            log::info!(
                "    det_presweep[outer={}]: pos={:016x}",
                outer,
                positions_hash(cell_x, cell_y)
            );
        }
        diag_ctx.sweep_begin(n, outer);
        log::info!(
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

                // Build pyramids from the current dist_cache, then optimize cells
                // in topological order.
                let t_pyr = std::time::Instant::now();
                let pyramids =
                    region_min::build_all(&dist_cache.rows, network.width, network.height);
                let pyr_ms = t_pyr.elapsed().as_millis();
                if want_perf {
                    let bytes: usize = pyramids.iter().map(|p| p.heap_bytes()).sum();
                    log::info!(
                        "    bb_pyramid_build: {}ms, {} nets, {:.1} MB",
                        pyr_ms,
                        pyramids.len(),
                        bytes as f64 / (1024.0 * 1024.0),
                    );
                }
                // `EISENJOCH_OT_BB_VS_FS_DIAG`: BB must match the fullscan argmin
                // cost; positions may differ on ties.
                if outer == 0 && crate::env::flag("EISENJOCH_OT_BB_VS_FS_DIAG") {
                    let model = NetCostModel {
                        net_infos: &net_infos,
                        dist_cache: &dist_cache,
                        network,
                        cfg,
                    };
                    report_bb_vs_fullscan(
                        &model,
                        &cell_net_map,
                        validity,
                        &pyramids,
                        cell_x,
                        cell_y,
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
                    log::info!(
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
            log::info!(
                "    det_postsweep[outer={}]: pos={:016x} moved={}",
                outer,
                positions_hash(cell_x, cell_y),
                moved
            );
        }
        log::info!(
            "PHASE_MARK outer={} leave=dcd_sweep rss={:.0}MB",
            outer,
            process_rss_kb() as f64 / 1024.0
        );
        let dcd_ms = t_dcd.elapsed().as_millis();

        analytic::clamp_positions(cell_x, cell_y, phys_max_x, phys_max_y);

        log::info!(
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
            // Past outer=0 the pre-solve skips every net, so the post-solve
            // carries the refresh cost.
            report_post_solve_diag(outer, &post_solve);
            apply_usage_for_next_iter(network, &post_solve.edge_usage, cfg, solve_pool);
            let refresh_ms = pre_refresh_ms + t_post_refresh.elapsed().as_millis();
            log::info!(
                "    rss_probe[outer={}]: pre_post_solve={:.0}MB post_post_solve={:.0}MB after_apply={:.0}MB",
                outer,
                rss_before_post as f64 / 1024.0,
                rss_after_post as f64 / 1024.0,
                process_rss_kb() as f64 / 1024.0,
            );

            if crate::env::flag("EISENJOCH_OT_DETERMINISM") {
                log::info!(
                    "    determinism[outer={}]: pos={:016x} usage={:016x} cost={:016x} energy={:.17e}",
                    outer,
                    positions_hash(cell_x, cell_y),
                    edge_usage_hash(&post_solve.edge_usage),
                    pipe_cost_hash(network),
                    post_solve.energy,
                );
            }
            let mut solve_stats = pre_solve.stats;
            solve_stats.total_solves += post_solve.stats.total_solves;
            solve_stats.total_heap_pops += post_solve.stats.total_heap_pops;
            solve_stats.max_heap_pops = solve_stats
                .max_heap_pops
                .max(post_solve.stats.max_heap_pops);
            solve_stats.failures += post_solve.stats.failures;
            prev_solve_pin_sigs.clear();
            prev_solve_pin_sigs.extend(
                post_net_infos
                    .iter()
                    .map(|info| info.pins.iter().map(|p| p.node).collect::<Vec<usize>>()),
            );
            (post_solve.energy, refresh_ms, solve_stats)
        };

        let t_line = std::time::Instant::now();
        let line = demand::continuous_line_estimate(
            ctx,
            cell_to_idx,
            cell_x,
            cell_y,
            network,
            &cfg.net_filter,
        );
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

        // `accepted` means this iteration's line dropped; display only, it never
        // gates progress.
        let accepted = prev_state.is_none_or(|prev| state.line < prev.line);
        let d_energy = prev_state.map_or(0.0, |prev| state.energy - prev.energy);
        let d_friction = prev_state.map_or(0.0, |prev| state.friction - prev.friction);
        if !mux_tracker.is_legal() {
            mux_tracker.report(&format!("sweep {outer} LEAK"));
        }

        // Next iteration's `evaluate_cell_at` reads the drained pressure. The
        // resize guards against `n_nodes` changing under `ensure_shape`.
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
            report_tile_pressure(outer, drained, &dist_cache.tile_pressure, cfg);
        }

        // The fixed-point convergence signal.
        let disp_avg = match (&prev_cell_x, &prev_cell_y) {
            (Some(px), Some(py)) => mean_manhattan_displacement(cell_x, cell_y, px, py),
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

        report_energy_decomposition(network, resistance_model);

        // `EISENJOCH_OT_SWAP_PROBE=N`: count random pairs whose swap would lower
        // frozen-field sink cost. Many means a coordinate-descent trap; few
        // points at driver blindness or missing cluster moves.
        if let Some(n_probe) = crate::env::var::<usize>("EISENJOCH_OT_SWAP_PROBE") {
            if n_probe > 0 && n >= 2 {
                let model = NetCostModel {
                    net_infos: &post_net_infos,
                    dist_cache: &dist_cache,
                    network,
                    cfg,
                };
                report_swap_probe(
                    n_probe,
                    outer,
                    &model,
                    &post_cell_net_map,
                    validity,
                    cell_x,
                    cell_y,
                );
            }
        }

        log::info!(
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
        log::info!(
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
        let converged_or_stalled = moved == 0 || disp_stalls >= max_disp_stalls;
        let softmin_sweep = matches!(
            cfg.sweep_mode,
            super::config::SweepMode::JacobiFullscan | super::config::SweepMode::JacobiHub
        );
        let anneal_unfinished =
            cfg.softmin_enabled && theta_iter < cfg.softmin_theta_end && outer + 1 < max_iter;
        if converged_or_stalled && softmin_sweep && anneal_unfinished {
            finish_annealing = true;
            disp_stalls = 0;
            continue;
        }
        if moved == 0 {
            log::info!("  DCD converged: no cells moved in iteration {outer}");
            break;
        }
        if disp_stalls >= max_disp_stalls {
            log::info!(
                "  DCD converged: avg per-cell displacement < {disp_tol:.3} tile for {disp_stalls} iters",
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
    log::info!(
        "DCD done: energy={:.3} line={:.0} friction={:.1} bins={:.1}x({}) excess={:.1}",
        final_state.energy,
        final_state.line,
        final_state.friction,
        final_state.max_overflow,
        final_state.n_overflow,
        final_state.overflow_excess,
    );
    log::info!(
        "MuxSlotTracker: {} commit rejections over entire DCD",
        mux_tracker.rejected(),
    );
    mux_tracker.report("post-DCD");
    final_state.energy
}

/// Exponential anneal from `theta_start` to `theta_end` over the outer iterations.
fn softmin_theta(
    cfg: &OptTransPlacerCfg,
    outer: usize,
    max_iter: usize,
    finish_annealing: bool,
) -> f64 {
    if !cfg.softmin_enabled {
        0.0
    } else if max_iter <= 1 || finish_annealing {
        cfg.softmin_theta_end
    } else {
        let t = outer as f64 / (max_iter as f64 - 1.0);
        let s = cfg.softmin_theta_start.max(1e-9);
        let e = cfg.softmin_theta_end.max(1e-9);
        s * (e / s).powf(t)
    }
}

fn nets_with_unchanged_pins(
    net_infos: &[NetInfo],
    prev_solve_pin_sigs: &[Vec<usize>],
) -> Vec<bool> {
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
        .collect()
}

const CONGESTED_UTIL: f64 = 0.5;
const SATURATED_UTIL: f64 = 0.9;

fn positions_hash(cell_x: &[f64], cell_y: &[f64]) -> u64 {
    let mut h: u64 = 0;
    for (x, y) in cell_x.iter().zip(cell_y.iter()) {
        h = h
            .rotate_left(5)
            .wrapping_add(x.to_bits())
            .rotate_left(7)
            .wrapping_add(y.to_bits());
    }
    h
}

fn dist_cache_hash(dist_cache: &DistCache) -> u64 {
    let mut h_dist: u64 = 0;
    for row in &dist_cache.rows {
        // Order-independent per row so hashmap traversal order cannot
        // colour the result.
        let mut r: u64 = 0;
        for (k, v) in row {
            r = r.wrapping_add(
                u64::from(*k).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(v.to_bits()),
            );
        }
        h_dist = h_dist.rotate_left(5).wrapping_add(r);
    }
    h_dist
}

fn edge_usage_hash(edge_usage: &[f64]) -> u64 {
    let mut h_usage: u64 = 0;
    for u in edge_usage {
        h_usage = h_usage.rotate_left(5).wrapping_add(u.to_bits());
    }
    h_usage
}

fn pipe_cost_hash(network: &PipeNetwork) -> u64 {
    let mut h_cost: u64 = 0;
    for pipe_idx in 0..network.num_pipes() {
        h_cost = h_cost
            .rotate_left(5)
            .wrapping_add(network.pipe_cost(pipe_idx).to_bits());
    }
    h_cost
}

fn pipe_span(pipe: &super::network::Pipe) -> i32 {
    match pipe.pipe_type {
        super::network::PipeType::InterTile(_) => 1i32,
        super::network::PipeType::LongRange { dx, dy } => dx.abs() + dy.abs(),
    }
}

fn report_static_memory(network: &PipeNetwork, validity: &CellValidityMask) {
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
    log::info!(
        "MEM_STATIC: pipes={:.0}MB nodes={:.0}MB adjacency={:.0}MB pipe_cost_vecs={:.0}MB validity_mask={:.0}MB n_pipes={} n_edges={} rss={:.0}MB",
        mb(pipes_b), mb(nodes_b), mb(adj_b), mb(costvecs_b),
        mb(validity.heap_bytes()),
        network.pipes.len(), adj.neighbors.len(),
        process_rss_kb() as f64 / 1024.0,
    );
}

fn report_cell_tile_types(ctx: &Context, network: &PipeNetwork, cell_x: &[f64], cell_y: &[f64]) {
    let n = cell_x.len();
    let mut by_tt: FxHashMap<String, usize> = FxHashMap::default();
    let coarsen_i = network.coarsen as i32;
    for i in 0..n {
        let gx = network.tile_to_net(cell_x[i]).round() as i32;
        let gy = network.tile_to_net(cell_y[i]).round() as i32;
        let fx = gx * coarsen_i;
        let fy = gy * coarsen_i;
        let fx = fx.clamp(0, ctx.chipdb().width() - 1);
        let fy = fy.clamp(0, ctx.chipdb().height() - 1);
        let tile = ctx.chipdb().tile_by_xy(fx, fy);
        let name = ctx.chipdb().tile_type_name(tile).to_owned();
        *by_tt.entry(name).or_insert(0) += 1;
    }
    let mut items: Vec<_> = by_tt.into_iter().collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.1));
    log::info!("  Cell placement by tile type (iter 0, {n} cells):");
    for (name, cnt) in items.iter().take(15) {
        log::info!("    {name}: {cnt}");
    }
}

/// Hops a greedy longest-first decomposition needs for `d` tiles,
/// assuming the UltraScale span set {12,4,2,1}.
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

/// Cost of a monotone greedy walk priced at the current `R_eff`.
/// Compared with the Dijkstra label, it separates what the search
/// buys from what BPR pricing buys.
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
            let cost = f64::from(adj.cost_f[k]);
            let rate = cost / f64::from(prog);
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

fn report_hpwl_check(network: &PipeNetwork, net_infos: &[NetInfo], dist_cache: &DistCache) {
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
        let hpwl = f64::from(mxx - mnx) + f64::from(mxy - mny);
        // Closed-form control: the star sum priced as pure Manhattan plus
        // greedy span hops. At exp=1.0, `star` exceeds `manh` only through
        // switch-matrix cost or a detour around congestion.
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
                manh += f64::from(dx + dy);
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
        sum_hops += f64::from(hops);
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
    log::info!(
        "    HPWL_check (pre-sweep): n_valid={n_valid} sum_hpwl={sum_hpwl:.0} sum_star={sum_star:.0} global_ratio={global_ratio:.3} mean_hpwl={mean_hpwl:.1} mean_star={mean_star:.1}  hpwl/star buckets: >5x={n_ratio_gt5} >2x={n_ratio_gt2} <0.5x={n_ratio_lt05} <0.2x={n_ratio_lt02}",
    );
    // `star/manh` of 1.000 means the search adds nothing over a Manhattan lookup.
    log::info!(
        "    ClosedForm_check: sum_manh={:.0} star/manh={:.4} sum_hops={:.0} hops/sink={:.2} detour>5%={} detour>25%={} (of {} nets)",
        sum_manh,
        if sum_manh > 0.0 { sum_star / sum_manh } else { 0.0 },
        sum_hops,
        if n_valid > 0 { sum_hops / n_valid as f64 } else { 0.0 },
        n_detour_gt5pct,
        n_detour_gt25pct,
        n_valid,
    );
    // `straight` uses the same R_eff as `star`, so 1.000 means the search
    // found nothing a monotone walk missed.
    log::info!(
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
        log::info!("    Top {n_show} nets by hpwl/star (HPWL overstates routing):");
        for (r, ni, h, s, f) in ratios.iter().take(n_show) {
            log::info!(
                "      net={} fanout={} hpwl={:.0} star={:.1} ratio={:.2}  name={}",
                ni,
                f,
                h,
                s,
                r,
                net_infos[*ni].debug_name,
            );
        }
    }
    ratios.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    if !ratios.is_empty() {
        let n_show_lo = ratios.len().min(10);
        log::info!("    Top {n_show_lo} nets by star/hpwl (HPWL understates routing):");
        for (r, ni, h, s, f) in ratios.iter().take(n_show_lo) {
            log::info!(
                "      net={} fanout={} hpwl={:.0} star={:.1} ratio={:.2}  name={}",
                ni,
                f,
                h,
                s,
                r,
                net_infos[*ni].debug_name,
            );
        }
    }
}

fn report_bisection_vs_fullscan(
    model: &NetCostModel<'_>,
    cell_net_map: &CellNetMap,
    validity: &CellValidityMask,
    cell_x: &[f64],
    cell_y: &[f64],
) {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        cfg,
    } = *model;
    let n = cell_x.len();
    let mut rows: Vec<String> = Vec::new();
    rows.push("ci,cur_x,cur_y,cur_cost,fs_x,fs_y,fs_cost,bis_x,bis_y,bis_cost,d_bis_fs,d_cur_fs,d_cur_bis,cost_gap_bis_fs,cost_gap_cur_fs,n_nets,n_finite_positions,pct_finite_positions,n_finite_per_net_min,n_finite_per_net_max,cur_finite,bis_finite,fs_finite,n_probes,n_probes_inf,n_improve_steps".to_owned());

    // Per cell, the positions where every net has a finite label: the
    // searchable region.
    let grid_area = (network.width as usize) * (network.height as usize);
    let mut mismatch = 0usize;
    let mut sum_d = 0i64;
    let mut max_d = 0i32;
    let mut sum_gap = 0.0f64;
    let mut max_gap = 0.0f64;
    let mut n_examined = 0usize;
    for ci in 0..n {
        let cell_nets = &cell_net_map.map[ci];
        if cell_nets.is_empty() {
            continue;
        }
        let cur_gx_tmp = network.tile_to_net(cell_x[ci]).round() as i32;
        let cur_gy_tmp = network.tile_to_net(cell_y[ci]).round() as i32;
        let cur_cost_tmp = evaluate_cell_at(ci, cur_gx_tmp, cur_gy_tmp, cell_nets, model, validity);
        let (bis_x, bis_y, _bis_c, n_probes, n_probes_inf, n_improve_steps) = bisect_2d(
            ci,
            cell_nets,
            model,
            validity,
            cur_gx_tmp,
            cur_gy_tmp,
            cur_cost_tmp,
        );
        let (fs_x, fs_y) = fullscan_find_best_position(
            ci, cell_nets, net_infos, dist_cache, network, cfg, validity,
        );
        let bis_cost = evaluate_cell_at(ci, bis_x, bis_y, cell_nets, model, validity);
        let fs_cost = evaluate_cell_at(ci, fs_x, fs_y, cell_nets, model, validity);
        let cur_gx = network.tile_to_net(cell_x[ci]).round() as i32;
        let cur_gy = network.tile_to_net(cell_y[ci]).round() as i32;
        let cur_cost = evaluate_cell_at(ci, cur_gx, cur_gy, cell_nets, model, validity);
        let d_bis_fs = (bis_x - fs_x).abs() + (bis_y - fs_y).abs();
        let d_cur_fs = (cur_gx - fs_x).abs() + (cur_gy - fs_y).abs();
        let d_cur_bis = (cur_gx - bis_x).abs() + (cur_gy - bis_y).abs();
        let gap_bis_fs = (bis_cost - fs_cost).max(0.0);
        let gap_cur_fs = (cur_cost - fs_cost).max(0.0);
        if bis_x != fs_x || bis_y != fs_y {
            mismatch += 1;
        }
        sum_d += i64::from(d_bis_fs);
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
        let mut n_finite_positions = 0usize;
        let mut per_net_counts: Vec<usize> = Vec::with_capacity(cell_nets.len());
        for &(net_idx, pin_idx) in cell_nets {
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
                for &(net_idx, pin_idx) in cell_nets {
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
        let cur_finite = u8::from(cur_cost.is_finite());
        let bis_finite = u8::from(bis_cost.is_finite());
        let fs_finite = u8::from(fs_cost.is_finite());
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
    log::info!(
        "    Bisection vs fullscan (iter 0, {n_examined} cells): mismatch={mismatch}/{n_examined}  avg_manhattan={avg_d:.2}  max_manhattan={max_d}  avg_cost_gap={avg_gap:.3}  max_cost_gap={max_gap:.3}",
    );
    let path = crate::env::var::<std::path::PathBuf>("EISENJOCH_OT_BIS_FS_DIAG_PATH")
        .unwrap_or_else(|| std::env::temp_dir().join("eisenjoch_bis_fs_diag.csv"));
    if let Err(e) = std::fs::write(&path, rows.join("\n")) {
        log::info!("    could not write {}: {}", path.display(), e);
    } else {
        log::info!("    wrote per-cell diag to {}", path.display());
    }
}

fn report_pipe_congestion(ctx: &Context, network: &PipeNetwork) {
    let total_pipes = network.pipes.len();
    let mut n_used = 0usize;
    let mut n_congested = 0usize;
    let mut n_saturated = 0usize;
    let mut max_util = 0.0f64;
    let mut sum_util = 0.0f64;
    let mut n_with_cap = 0usize;
    let mut n_over = 0usize;
    let mut max_excess = 0.0f64; // max(net_count - capacity) in wires
    let mut sum_excess = 0.0f64;
    let mut excess_1 = 0usize;
    let mut excess_2_5 = 0usize;
    let mut excess_6_20 = 0usize;
    let mut excess_gt20 = 0usize;
    let mut over_cap1 = 0usize;
    let mut over_cap2 = 0usize;
    let mut over_cap3_5 = 0usize;
    let mut over_cap_gt5 = 0usize;
    let mut over_span1 = 0usize;
    let mut over_span2_3 = 0usize;
    let mut over_span4_6 = 0usize;
    let mut over_span7_12 = 0usize;
    let mut over_span_gt12 = 0usize;
    let mut exc1_cap1 = 0usize;
    let mut exc1_cap2_5 = 0usize;
    let mut exc1_cap_gt5 = 0usize;
    let mut worst_net_count = 0.0f64;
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
        if util > CONGESTED_UTIL {
            n_congested += 1;
        }
        if util > SATURATED_UTIL {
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
            let span = pipe_span(pipe);
            if excess > max_excess {
                max_excess = excess;
                worst_net_count = pipe.net_count;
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
    log::info!(
        "    Overflow: over={} ({:.1}% of used) avg_excess={:.2} max_excess={:.2} (nc={:.2} cap={:.0} span={})  excess_buckets: <=1={} 1-5={} 5-20={} >20={}  by_cap: cap1={} cap2={} cap3-5={} cap>5={}  by_span: s1={} s2-3={} s4-6={} s7-12={} s>12={}  le1_cross: cap1={} cap2-5={} cap>5={}",
        n_over,
        100.0 * n_over as f64 / n_used.max(1) as f64,
        avg_excess, max_excess, worst_net_count, worst_cap, worst_span,
        excess_1, excess_2_5, excess_6_20, excess_gt20,
        over_cap1, over_cap2, over_cap3_5, over_cap_gt5,
        over_span1, over_span2_3, over_span4_6, over_span7_12, over_span_gt12,
        exc1_cap1, exc1_cap2_5, exc1_cap_gt5,
    );
    log::info!(
        "    Congestion: pipes={total_pipes} used={n_used} congested(>50%)={n_congested} saturated(>90%)={n_saturated} max_util={max_util:.2} avg_util={avg_util:.4}",
    );

    if crate::env::flag("EISENJOCH_OT_HOT_NETS") {
        let mut ranked: Vec<(f64, usize, f64, f64, i32)> = Vec::new();
        for (pi, pipe) in network.pipes.iter().enumerate() {
            if pipe.capacity <= 0.0 || pipe.net_count <= pipe.capacity {
                continue;
            }
            let span = pipe_span(pipe);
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
                .to_owned();
            let tt_to = ctx
                .chipdb()
                .tile_type_name(ctx.chipdb().tile_by_xy(node_to.tile_x, node_to.tile_y))
                .to_owned();
            log::info!(
                "    HotPipe[{}]: excess={:.2} usage={:.2} cap={:.0} span={} endpoints=({},{}:{})<->({},{}:{})",
                pi, excess, nc, cap, span,
                node_from.tile_x, node_from.tile_y, tt_from,
                node_to.tile_x, node_to.tile_y, tt_to,
            );
        }
    }
}

fn report_bb_vs_fullscan(
    model: &NetCostModel<'_>,
    cell_net_map: &CellNetMap,
    validity: &CellValidityMask,
    pyramids: &[RegionMinPyramid],
    cell_x: &[f64],
    cell_y: &[f64],
) {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        cfg,
    } = *model;
    let n = cell_x.len();
    let mut cost_mismatch = 0usize;
    let mut pos_mismatch = 0usize;
    let mut max_cost_gap = 0.0f64;
    let mut sum_cost_gap = 0.0f64;
    for ci in 0..n {
        let cell_nets = &cell_net_map.map[ci];
        if cell_nets.is_empty() {
            continue;
        }
        let ogx = network.tile_to_net(cell_x[ci]).round() as i32;
        let ogy = network.tile_to_net(cell_y[ci]).round() as i32;
        let cur = evaluate_cell_at(ci, ogx, ogy, cell_nets, model, validity);
        let (bx, by, bc, _ne) = bb_2d(cell_nets, model, pyramids, ogx, ogy, cur);
        let (fx, fy) = fullscan_find_best_position(
            ci, cell_nets, net_infos, dist_cache, network, cfg, validity,
        );
        let fc = evaluate_cell_at(ci, fx, fy, cell_nets, model, validity);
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
    log::info!(
        "    BB vs fullscan (iter 0, {n} cells): cost_mismatch={cost_mismatch}  pos_mismatch={pos_mismatch}  avg_cost_gap={avg:.6}  max_cost_gap={max_cost_gap:.6}",
    );
}

fn report_post_solve_diag(outer: usize, post_solve: &SolveAccum) {
    let solves = post_solve.diag_solves.max(1);
    let settle_avg = post_solve.diag_settle_sum as f64 / solves as f64;
    let above_avg = post_solve.diag_above_sum as f64 / solves as f64;
    log::info!(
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
    log::info!(
        "    load_support[outer={}]: settle_avg={:.0} load_nz_avg={:.0} ({:.1}%) load_material_avg={:.0} ({:.1}%)",
        outer,
        settle_avg,
        nz_avg,
        if settle_avg > 0.0 { 100.0 * nz_avg / settle_avg } else { 0.0 },
        mat_avg,
        if settle_avg > 0.0 { 100.0 * mat_avg / settle_avg } else { 0.0 },
    );
    let heur_avg = post_solve.diag_heur_prune_sum as f64 / solves as f64;
    log::info!(
        "    prune_ceiling[outer={}]: settle_avg={:.0} heuristic_prunable_avg={:.0} ({:.1}%) vs oracle_zero_load={:.1}%",
        outer,
        settle_avg,
        heur_avg,
        if settle_avg > 0.0 { 100.0 * heur_avg / settle_avg } else { 0.0 },
        if settle_avg > 0.0 { 100.0 * (settle_avg - nz_avg) / settle_avg } else { 0.0 },
    );
    let total_settles: u64 = post_solve.diag_hist_settles.iter().sum();
    let hist: Vec<String> = (0..HIST_BUCKETS)
        .map(|b| {
            format!(
                "{}: {}nets/{:.1}%work",
                SETTLE_HIST_LABELS[b],
                post_solve.diag_hist_nets[b],
                if total_settles > 0 {
                    100.0 * post_solve.diag_hist_settles[b] as f64 / total_settles as f64
                } else {
                    0.0
                }
            )
        })
        .collect();
    log::info!("    settle_hist[outer={}]: {}", outer, hist.join("  "));
    let fan: Vec<String> = (0..HIST_BUCKETS)
        .map(|b| {
            format!(
                "{}: {}nets/{:.1}%work",
                FANOUT_HIST_LABELS[b],
                post_solve.diag_fan_nets[b],
                if total_settles > 0 {
                    100.0 * post_solve.diag_fan_settles[b] as f64 / total_settles as f64
                } else {
                    0.0
                }
            )
        })
        .collect();
    log::info!("    fanout_hist[outer={}]: {}", outer, fan.join("  "));
}

fn report_pre_solve_diag(outer: usize, pre_solve: &SolveAccum) {
    let solves = pre_solve.diag_solves.max(1);
    log::info!(
            "    pre_solve_diag[outer={}]: solves={} cap_armed={} ({:.1}%) settle_avg={:.0} settle_max={} init_count={}",
            outer,
            pre_solve.diag_solves,
            pre_solve.diag_cap_armed,
            100.0 * pre_solve.diag_cap_armed as f64 / solves as f64,
            pre_solve.diag_settle_sum as f64 / solves as f64,
            pre_solve.diag_settle_max,
            pre_solve.diag_init_count,
        );
}

fn report_tile_pressure(
    outer: usize,
    drained: u64,
    tile_pressure: &[f64],
    cfg: &OptTransPlacerCfg,
) {
    let (mut sum, mut maxp, mut nonzero) = (0.0f64, 0.0f64, 0usize);
    for &p in tile_pressure {
        if p > 0.0 {
            sum += p;
            nonzero += 1;
            if p > maxp {
                maxp = p;
            }
        }
    }
    log::info!(
        "    tile_pressure[outer={}]: drained_rejects={} nonzero_tiles={} max={:.3} mean_nz={:.3} weight={:.3} decay={:.3} step={:.3}",
        outer, drained, nonzero, maxp,
        if nonzero > 0 { sum / nonzero as f64 } else { 0.0 },
        cfg.tile_pressure_weight, cfg.tile_pressure_decay, cfg.tile_pressure_step,
    );
}

fn mean_manhattan_displacement(
    cell_x: &[f64],
    cell_y: &[f64],
    prev_x: &[f64],
    prev_y: &[f64],
) -> f64 {
    let n = cell_x.len();
    let mut sum = 0.0f64;
    for i in 0..n {
        sum += (cell_x[i] - prev_x[i]).abs();
        sum += (cell_y[i] - prev_y[i]).abs();
    }
    if n == 0 {
        0.0
    } else {
        sum / n as f64
    }
}

#[derive(Debug, Default)]
pub(super) struct EnergyDecomposition {
    pub(super) base: f64,
    pub(super) static_cost: f64,
    pub(super) congestion: f64,
    pub(super) effective: f64,
    pub(super) saturated_pipes: usize,
    pub(super) max_util: f64,
    pub(super) congestion_ratio_buckets: [usize; 4],
}

impl EnergyDecomposition {
    pub(super) fn congestion_share(&self) -> f64 {
        if self.effective > 0.0 {
            self.congestion / self.effective
        } else {
            0.0
        }
    }
}

pub(super) fn energy_decomposition(
    network: &PipeNetwork,
    resistance_model: &ResistanceModel,
) -> EnergyDecomposition {
    let mut d = EnergyDecomposition::default();
    for (pipe_idx, pipe) in network.pipes.iter().enumerate() {
        let nc = pipe.net_count;
        if nc <= 0.0 {
            continue;
        }
        let congested = resistance_model.effective_resistance(pipe) + network.pipe_hist(pipe_idx);
        let static_cost = network.pipe_static_cost(pipe_idx);
        d.base += pipe.base_resistance * nc;
        d.static_cost += static_cost * nc;
        d.congestion += (congested - pipe.base_resistance) * nc;
        d.effective += (congested + static_cost) * nc;
        if pipe.capacity > 0.0 {
            let u = nc / pipe.capacity;
            d.max_util = d.max_util.max(u);
            if u > SATURATED_UTIL {
                d.saturated_pipes += 1;
            }
        }
        if pipe.base_resistance > 0.0 {
            let ratio = congested / pipe.base_resistance;
            let bucket = match ratio {
                r if r < 2.0 => 0,
                r if r < 10.0 => 1,
                r if r < 100.0 => 2,
                _ => 3,
            };
            d.congestion_ratio_buckets[bucket] += 1;
        }
    }
    d
}

fn report_energy_decomposition(network: &PipeNetwork, resistance_model: &ResistanceModel) {
    let d = energy_decomposition(network, resistance_model);
    let [reff_below_2x, reff_2x_10x, reff_10x_100x, reff_ge_100x] = d.congestion_ratio_buckets;
    // None of `beckmann`, `base` or `max_util` includes the hardening term,
    // so they stay comparable across congestion arms, unlike `cong_share`.
    let beckmann = super::congestion::compute_beckmann_potential(network);
    let hist_total: f64 = network.pipe_history.iter().sum();
    log::info!(
        "    E_decomp: base={:.1} static={:.1} cong={:.1} eff={:.1} cong_share={:.1}% sat_pipes={} max_util={:.2}  R_buckets: 1-2x={} 2-10x={} 10-100x={} >=100x={}",
        d.base, d.static_cost, d.congestion, d.effective, d.congestion_share() * 100.0,
        d.saturated_pipes, d.max_util,
        reff_below_2x, reff_2x_10x, reff_10x_100x, reff_ge_100x,
    );
    log::info!("    E_potential: beckmann={beckmann:.1} history_total={hist_total:.1}",);
    if network.span_cost_table.enabled {
        let s = &network.span_cost_table.stats;
        let hit_rate = if s.lookups > 0 {
            100.0 * s.hits as f64 / s.lookups as f64
        } else {
            0.0
        };
        log::info!(
            "    SpanCache: epoch={} entries={} lookups={} hits={} misses={} hit_rate={:.1}%",
            s.epoch,
            s.entries,
            s.lookups,
            s.hits,
            s.misses,
            hit_rate,
        );
    }
}

fn report_swap_probe(
    n_probe: usize,
    outer: usize,
    model: &NetCostModel<'_>,
    cell_net_map: &CellNetMap,
    validity: &CellValidityMask,
    cell_x: &[f64],
    cell_y: &[f64],
) {
    let NetCostModel { network, cfg, .. } = *model;
    let n = cell_x.len();
    let mut rng_state = cfg
        .seed
        .wrapping_add(outer as u64)
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    if rng_state == 0 {
        rng_state = 1;
    }
    let mut xorshift64 = || -> u64 {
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
    for _ in 0..n_probe {
        let i = (xorshift64() as usize) % n;
        let mut j = (xorshift64() as usize) % n;
        while j == i {
            j = (xorshift64() as usize) % n;
        }
        let nets_i = &cell_net_map.map[i];
        let nets_j = &cell_net_map.map[j];
        if nets_i.is_empty() || nets_j.is_empty() {
            continue;
        }
        let xi = network.tile_to_net(cell_x[i]).round() as i32;
        let yi = network.tile_to_net(cell_y[i]).round() as i32;
        let xj = network.tile_to_net(cell_x[j]).round() as i32;
        let yj = network.tile_to_net(cell_y[j]).round() as i32;
        let pre_i = evaluate_cell_at(i, xi, yi, nets_i, model, validity);
        let pre_j = evaluate_cell_at(j, xj, yj, nets_j, model, validity);
        let post_i = evaluate_cell_at(i, xj, yj, nets_i, model, validity);
        let post_j = evaluate_cell_at(j, xi, yi, nets_j, model, validity);
        let all_finite =
            pre_i.is_finite() && pre_j.is_finite() && post_i.is_finite() && post_j.is_finite();
        if !all_finite {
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
    let bp = best_pair.map_or_else(
        || "best=none".to_owned(),
        |(i, j, d)| format!("best=(ci={i},cj={j},d=-{d:.2})"),
    );
    log::info!(
        "    SwapProbe: tested={n_tested} improving={n_improve} ({pct:.1}%) avg_delta={avg_delta:+.3} avg_improve={avg_imp:.2} max_improve={max_improve:.2} {bp}",
    );
}
