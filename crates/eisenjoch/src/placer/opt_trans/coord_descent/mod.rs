//! Discrete coordinate descent over all movable cells: sweeps score moves
//! against frozen pipe costs and cached distance labels; pipe usage and costs
//! refresh between sweeps.

mod bisection;
mod branch_bound;
mod bresenham;
mod cell_order;
mod design_dump;
mod dist_cache;
mod evaluate;
mod fullscan;
mod line_estimate;
mod net_info;
mod recorder;
mod report;
mod solve;
mod solve_stats;
mod sweep;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;

use super::config::{OptTransPlacerCfg, PathModel, SweepMode};
use super::displacement::DisplacementTable;
use super::legality::{CellValidityMask, MuxSlotTracker};
use super::network::PipeNetwork;
use super::path_solver::WorkspacePool;
use super::positions::Positions;
use super::region_min;
use super::report::{mebibytes, Report};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::analytic;
use crate::placer::type_aware::TypeAwarePlacement;
use bisection::{
    place_dcd_sweep_colored_gs, place_dcd_sweep_jacobi_bisection,
    place_dcd_sweep_sequential_bisection,
};
use branch_bound::place_dcd_sweep_jacobi_bb;
use cell_order::{measure_coloring_and_exit, CellColoring};
use dist_cache::DistCache;
use evaluate::PullTerms;
use fullscan::place_dcd_sweep;
use line_estimate::continuous_line_estimate;
use net_info::{nets_by_cell, update_pin_nodes, CellNets, NameFilteredNets, NetInfo};
use recorder::{SweepRecorder, SweepSummary};
use report::EnergyDecomposition;
use solve::{
    apply_usage_for_next_iter, solve_all_nets, update_pipe_costs, SolveInputs, SolveOutcome,
    SolvePass,
};
use sweep::{place_dcd_sweep_median, SweepInputs, SweepState};

/// The movable cells and what the netlist and the device fix about them.
pub(super) struct DescentInputs<'a> {
    pub(super) cell_to_idx: &'a FxHashMap<CellId, usize>,
    pub(super) idx_to_cell: &'a [CellId],
    pub(super) cell_buckets: &'a [IdString],
    pub(super) cell_pin_weights: &'a [f64],
    pub(super) type_aware: &'a TypeAwarePlacement,
    pub(super) solve_pool: &'a rayon::ThreadPool,
}

/// How good the positions are after an outer iteration.
#[derive(Clone, Copy, Debug)]
struct Objective {
    energy: f64,
    line: f64,
    friction: f64,
    max_overflow: f64,
    n_overflow: usize,
    overflow_excess: f64,
}

/// Moves the cells until they settle and returns the final energy.
pub(super) fn descend(
    ctx: &Context,
    positions: &mut Positions,
    network: &mut PipeNetwork,
    cfg: &OptTransPlacerCfg,
    inputs: &DescentInputs<'_>,
) -> f64 {
    let max_iters = cfg.max_outer_iters.max(1);
    let mut descent = Descent::new(ctx, positions, network, cfg, inputs);
    let mut stopping = StoppingRule::default();
    let mut objective: Option<Objective> = None;
    for outer in 0..max_iters {
        let start = Instant::now();
        let theta = softmin_theta(cfg, outer, max_iters, stopping.finish_annealing);
        let displacement = descent.price_pipes(outer);
        let labels = descent.solve_labels(outer, displacement.as_ref());
        let label_time = start.elapsed();
        descent.report_before_sweep(outer);

        let sweep_start = Instant::now();
        let moved = descent.sweep(outer, theta);
        let sweep_time = sweep_start.elapsed();

        let usage_start = Instant::now();
        descent.follow_moved_cells();
        let usage = descent.solve_usage(outer, displacement.as_ref());
        let refresh_time = label_time + usage_start.elapsed();

        let previous = objective;
        let current = descent.measure_objective(usage.energy);
        objective = Some(current);
        descent.update_tile_pressure(outer);
        descent.report_after_sweep(outer, moved, current, previous);
        let displaced = stopping.record_positions(descent.positions, cfg);
        let mut paths = labels.stats.paths;
        paths.merge(&usage.stats.paths);
        let keeps_usage_labels = outer > 0 && cfg.path_model == PathModel::DialLogit;
        log::info!(
            "  DCD {outer:3}: nets={} line={:.0} energy={:.3} dE={:+.3} friction={:.1} bins={:.1}x({}) excess={:.1} moved={moved} disp={displaced:.3} solves={} skip={} pops={} theta={theta:.3} refresh={}ms dcd={}ms total={}ms",
            descent.net_infos.len(),
            current.line,
            current.energy,
            previous.map_or(0.0, |previous| current.energy - previous.energy),
            current.friction,
            current.max_overflow,
            current.n_overflow,
            current.overflow_excess,
            paths.total_solves,
            if keeps_usage_labels { descent.net_infos.len() } else { 0 },
            paths.total_heap_pops,
            refresh_time.as_millis(),
            sweep_time.as_millis(),
            start.elapsed().as_millis(),
        );
        if stopping.is_done(cfg, outer, moved, theta) {
            break;
        }
    }
    let objective = objective.expect("the descent runs at least one iteration");
    descent.finish(&objective);
    objective.energy
}

/// Exponential anneal over the outer iterations; 0 turns the softmin off.
fn softmin_theta(
    cfg: &OptTransPlacerCfg,
    outer: usize,
    max_iters: usize,
    finish_annealing: bool,
) -> f64 {
    let softmin = &cfg.softmin;
    if !softmin.enabled {
        return 0.0;
    }
    if max_iters <= 1 || finish_annealing {
        return softmin.theta_end;
    }
    let progress = outer as f64 / (max_iters as f64 - 1.0);
    let start = softmin.theta_start.max(1e-9);
    let end = softmin.theta_end.max(1e-9);
    start * (end / start).powf(progress)
}

/// A continuation method: the converged state is taken as it is, with no
/// rollback to a best iterate.
#[derive(Default)]
struct StoppingRule {
    stalled_iters: usize,
    finish_annealing: bool,
    previous: Option<Positions>,
}

impl StoppingRule {
    /// Returns the mean displacement since the previous iteration, in tiles.
    fn record_positions(&mut self, positions: &Positions, cfg: &OptTransPlacerCfg) -> f64 {
        let displacement = self.previous.as_ref().map_or(f64::INFINITY, |previous| {
            positions.mean_displacement(previous)
        });
        if displacement < cfg.convergence.displacement {
            self.stalled_iters += 1;
        } else {
            self.stalled_iters = 0;
        }
        self.previous = Some(positions.clone());
        displacement
    }

    /// A stationary warm softmin can still move when its distribution sharpens,
    /// so it finishes at the end temperature before the descent may stop.
    fn is_done(&mut self, cfg: &OptTransPlacerCfg, outer: usize, moved: usize, theta: f64) -> bool {
        if moved > 0 && self.stalled_iters < cfg.convergence.stalls {
            return false;
        }
        let is_softmin_sweep = matches!(
            cfg.sweep_mode,
            SweepMode::JacobiFullscan | SweepMode::JacobiHub
        );
        let is_warm = cfg.softmin.enabled && theta < cfg.softmin.theta_end;
        if is_softmin_sweep && is_warm && outer + 1 < cfg.max_outer_iters {
            self.finish_annealing = true;
            self.stalled_iters = 0;
            return false;
        }
        log::info!(
            "  DCD converged in iteration {outer}: moved={moved}, avg per-cell displacement < {:.3} tile for {} iters",
            cfg.convergence.displacement,
            self.stalled_iters,
        );
        true
    }
}

struct Descent<'a> {
    ctx: &'a Context,
    cfg: &'a OptTransPlacerCfg,
    inputs: &'a DescentInputs<'a>,
    positions: &'a mut Positions,
    network: &'a mut PipeNetwork,
    nets: NameFilteredNets,
    net_infos: Vec<NetInfo>,
    cell_nets: CellNets,
    /// After a Dial-logit usage solve the labels match the swept positions, so
    /// only the first iteration solves for labels alone. The change in pipe
    /// costs since then is small enough for the argmin.
    dist_cache: DistCache,
    pulls: PullTerms,
    /// One pool for the whole descent, since workspaces are chip-sized.
    ws_pool: WorkspacePool,
    validity: CellValidityMask,
    mux_tracker: MuxSlotTracker,
    recorder: Option<SweepRecorder>,
    collect_time: Duration,
    line_time: Duration,
}

impl<'a> Descent<'a> {
    fn new(
        ctx: &'a Context,
        positions: &'a mut Positions,
        network: &'a mut PipeNetwork,
        cfg: &'a OptTransPlacerCfg,
        inputs: &'a DescentInputs<'a>,
    ) -> Self {
        let start = Instant::now();
        let n_cells = positions.len();
        let n_nodes = network.num_nodes();
        let cell_ids = inputs.idx_to_cell;
        let validity = CellValidityMask::build(
            ctx,
            cell_ids,
            inputs.type_aware,
            network.width,
            network.height,
        );
        let snapped = snap_invalid_starts_to_bels(ctx, cell_ids, &validity, positions);
        log::info!("DCD start: {snapped} cells moved from an invalid tile to their bound BEL");
        let mux_tracker = MuxSlotTracker::build(ctx, cell_ids);
        mux_tracker.seed_positions(positions);
        mux_tracker.report("post-seed");
        log::info!(
            "DCD placer: {n_cells} cells, {n_nodes} nodes, outer_iters={}, dcd_iters_per_cell={}, graph_model={:?}, softmin={:?}",
            cfg.max_outer_iters,
            cfg.dcd_iters_per_cell,
            cfg.graph_model,
            cfg.softmin,
        );
        report::static_memory(network, &validity);

        let nets = NameFilteredNets::new(ctx, cfg);
        let net_infos = nets.collect_net_infos(ctx, inputs.cell_to_idx, positions, network, cfg);
        let cell_nets = nets_by_cell(&net_infos, n_cells);
        if cfg.diagnostics.wants(Report::CellColoring) {
            measure_coloring_and_exit(&net_infos, &cell_nets, cfg.coloring);
        }
        let recorder = cfg.diagnostics.wants(Report::SweepCsv).then(|| {
            let recorder = SweepRecorder::create(&cfg.diagnostics.csv_dir, n_cells);
            design_dump::dump_design(ctx, network, cfg, inputs, &net_infos, &cell_nets);
            recorder
        });
        log::info!(
            "  ALG_T dcd_setup_done: {:.2}s (pre-loop)",
            start.elapsed().as_secs_f64()
        );
        Self {
            ctx,
            cfg,
            inputs,
            dist_cache: DistCache::new(net_infos.len(), cfg.uses_hub_labels()),
            pulls: PullTerms::new(n_nodes),
            ws_pool: WorkspacePool::new(n_nodes),
            positions,
            network,
            nets,
            net_infos,
            cell_nets,
            validity,
            mux_tracker,
            recorder,
            collect_time: Duration::ZERO,
            line_time: Duration::ZERO,
        }
    }

    fn solve_all_nets(
        &mut self,
        displacement: Option<&DisplacementTable>,
        pass: SolvePass,
    ) -> SolveOutcome {
        let inputs = SolveInputs {
            network: self.network,
            net_infos: &self.net_infos,
            cfg: self.cfg,
            solve_pool: self.inputs.solve_pool,
            ws_pool: &self.ws_pool,
            displacement,
        };
        solve_all_nets(&inputs, &mut self.dist_cache.rows, pass)
    }

    /// The leading iterations that run on the analytic field and skip the solve.
    fn is_analytic_phase(&self, outer: usize) -> bool {
        outer < self.cfg.analytic.until
    }

    fn update_analytic_field(&mut self, outer: usize) {
        let in_analytic_phase = self.is_analytic_phase(outer);
        self.dist_cache.update_analytic(
            &self.net_infos,
            self.network,
            &self.cfg.analytic,
            in_analytic_phase,
        );
    }

    /// Prices the pipes at the usage of the previous iteration.
    fn price_pipes(&mut self, outer: usize) -> Option<DisplacementTable> {
        update_pipe_costs(self.network, self.inputs.solve_pool, self.cfg);
        if self.cfg.diagnostics.wants(Report::ResistancePercentiles) {
            report::resistance_percentiles(self.network, &self.cfg.resistance, outer);
        }
        DisplacementTable::build(self.network, self.cfg.graph_model)
    }

    /// Readies every cost term the coming sweep reads.
    fn solve_labels(
        &mut self,
        outer: usize,
        displacement: Option<&DisplacementTable>,
    ) -> SolveOutcome {
        self.pulls
            .update_nets(&self.net_infos, self.network, self.cfg);
        let has_labels = outer > 0 || self.is_analytic_phase(outer);
        let solved = if has_labels && self.cfg.path_model == PathModel::DialLogit {
            SolveOutcome::default()
        } else {
            self.solve_all_nets(displacement, SolvePass::Labels)
        };
        self.update_analytic_field(outer);
        solved.stats.report("pre_solve", outer);
        if self.cfg.diagnostics.wants(Report::StateHashes) {
            log::info!(
                "    determinism_pre[outer={outer}]: pos_in={:016x} dist={:016x} energy={:.17e}",
                report::positions_hash(self.positions),
                report::dist_cache_hash(&self.dist_cache),
                solved.energy,
            );
        }
        solved
    }

    fn report_before_sweep(&mut self, outer: usize) {
        let diagnostics = &self.cfg.diagnostics;
        if outer == 0 {
            report::cell_tile_types(self.ctx, self.network, self.positions);
        }
        if diagnostics.wants(Report::LabelsVsHpwl) {
            report::labels_vs_hpwl(self.network, &self.net_infos, &self.dist_cache);
        }
        if outer == 0 && diagnostics.wants(Report::BisectionVsFullscan) {
            let model = self.sweep_inputs();
            let model = model.cost_model(&self.net_infos, &self.dist_cache);
            report::bisection_vs_fullscan(&model, self.positions);
        }
        report::pipe_congestion(self.network);
        if diagnostics.wants(Report::HotPipes) {
            report::hot_pipes(self.ctx, self.network);
        }
        if diagnostics.wants(Report::StateHashes) {
            log::info!(
                "    det_presweep[outer={outer}]: pos={:016x}",
                report::positions_hash(self.positions),
            );
        }
        if let Some(recorder) = &mut self.recorder {
            recorder.begin_sweep(outer);
        }
        report::log_memory(outer, "enter=dcd_sweep", &self.dist_cache);
    }

    fn sweep_inputs(&self) -> SweepInputs<'_> {
        SweepInputs {
            cell_nets: &self.cell_nets,
            network: self.network,
            cfg: self.cfg,
            validity: &self.validity,
            mux_tracker: &self.mux_tracker,
            pulls: &self.pulls,
        }
    }

    /// Returns how many cells moved.
    fn sweep(&mut self, outer: usize, theta: f64) -> usize {
        let cfg = self.cfg;
        let network = &*self.network;
        let inputs = SweepInputs {
            cell_nets: &self.cell_nets,
            network,
            cfg,
            validity: &self.validity,
            mux_tracker: &self.mux_tracker,
            pulls: &self.pulls,
        };
        let dist_cache = &mut self.dist_cache;
        let ws_pool = &self.ws_pool;
        let state = SweepState {
            net_infos: &mut self.net_infos,
            positions: self.positions,
            recorder: self.recorder.as_mut(),
        };
        let moved = match cfg.sweep_mode {
            SweepMode::JacobiHub | SweepMode::JacobiFullscan => {
                place_dcd_sweep(&inputs, state, dist_cache, theta)
            }
            SweepMode::SequentialBisection => {
                place_dcd_sweep_sequential_bisection(&inputs, state, dist_cache, ws_pool)
            }
            SweepMode::JacobiBisection => {
                place_dcd_sweep_jacobi_bisection(&inputs, state, dist_cache)
            }
            SweepMode::MedianDiag => place_dcd_sweep_median(&inputs, state),
            SweepMode::JacobiBB => {
                let pyramids =
                    region_min::build_all(&dist_cache.rows, network.width, network.height);
                if cfg.diagnostics.wants(Report::BranchBoundStats) {
                    let bytes = pyramids.iter().map(|p| p.heap_bytes()).sum();
                    log::info!(
                        "    bb_pyramids: {} nets, {:.1} MB",
                        pyramids.len(),
                        mebibytes(bytes)
                    );
                }
                if outer == 0 && cfg.diagnostics.wants(Report::BranchBoundVsFullscan) {
                    let model = inputs.cost_model(state.net_infos, dist_cache);
                    report::branch_bound_vs_fullscan(&model, &pyramids, state.positions);
                }
                place_dcd_sweep_jacobi_bb(&inputs, state, dist_cache, &pyramids)
            }
            SweepMode::ColoredGs => {
                let max_fanout = cfg.coloring.max_fanout;
                let coloring = CellColoring::build(state.net_infos, inputs.cell_nets, max_fanout);
                if outer == 0 {
                    log::info!(
                        "    ColoredGS: C={} colors (fanout_threshold={max_fanout}, {} high-fanout nets excluded)",
                        coloring.cells_by_color.len(),
                        coloring.high_fanout_nets,
                    );
                }
                place_dcd_sweep_colored_gs(&inputs, state, dist_cache, &coloring, ws_pool)
            }
        };
        if cfg.diagnostics.wants(Report::StateHashes) {
            log::info!(
                "    det_postsweep[outer={outer}]: pos={:016x} moved={moved}",
                report::positions_hash(self.positions),
            );
        }
        moved
    }

    /// Brings the pins of all nets to the swept positions, cluster children
    /// included.
    fn follow_moved_cells(&mut self) {
        let start = Instant::now();
        let Positions { x, y } = &mut *self.positions;
        let max_x = f64::from(self.network.width - 1);
        let max_y = f64::from(self.network.height - 1);
        analytic::clamp_positions(x, y, max_x, max_y);
        let cache = self.cfg.net_cache;
        if cache.net_infos {
            update_pin_nodes(&mut self.net_infos, self.positions, self.network);
        } else {
            self.net_infos = self.nets.collect_net_infos(
                self.ctx,
                self.inputs.cell_to_idx,
                self.positions,
                self.network,
                self.cfg,
            );
        }
        if !cache.cell_net_map {
            self.cell_nets = nets_by_cell(&self.net_infos, self.positions.len());
        }
        self.collect_time += start.elapsed();
    }

    /// Books the usage of the swept positions into the pipes for the next
    /// iteration.
    fn solve_usage(
        &mut self,
        outer: usize,
        displacement: Option<&DisplacementTable>,
    ) -> SolveOutcome {
        let is_dial_logit = self.cfg.path_model == PathModel::DialLogit;
        let solved = if is_dial_logit && self.is_analytic_phase(outer) {
            log::info!(
                "    analytic_phase[outer={outer}]: solve skipped, k={}",
                self.cfg.analytic.seed_rate
            );
            SolveOutcome {
                edge_usage: vec![0.0; self.network.pipes.len()],
                ..SolveOutcome::default()
            }
        } else {
            self.solve_all_nets(displacement, SolvePass::Usage)
        };
        apply_usage_for_next_iter(
            self.network,
            &solved.edge_usage,
            self.cfg,
            self.inputs.solve_pool,
        );
        if is_dial_logit {
            self.update_analytic_field(outer);
            solved.stats.report("post_solve", outer);
            if self.cfg.diagnostics.wants(Report::StateHashes) {
                let pipes = 0..self.network.pipes.len();
                log::info!(
                    "    determinism[outer={outer}]: pos={:016x} usage={:016x} cost={:016x} energy={:.17e}",
                    report::positions_hash(self.positions),
                    report::f64s_hash(solved.edge_usage.iter().copied()),
                    report::f64s_hash(pipes.map(|pipe| self.network.pipe_cost(pipe))),
                    solved.energy,
                );
            }
        }
        report::log_memory(outer, "leave=post_solve", &self.dist_cache);
        solved
    }

    fn measure_objective(&mut self, energy: f64) -> Objective {
        let start = Instant::now();
        let line = continuous_line_estimate(
            self.ctx,
            &self.nets,
            self.inputs.cell_to_idx,
            self.positions,
            self.network,
        );
        self.line_time += start.elapsed();
        let (max_overflow, n_overflow, overflow_excess) = self.inputs.type_aware.compute_overflow(
            self.inputs.cell_buckets,
            self.inputs.cell_pin_weights,
            &self.positions.x,
            &self.positions.y,
            self.network.width as usize,
            self.network.height as usize,
        );
        Objective {
            energy,
            line,
            friction: self.network.friction_energy(),
            max_overflow,
            n_overflow,
            overflow_excess,
        }
    }

    fn update_tile_pressure(&mut self, outer: usize) {
        let cfg = &self.cfg.tile_pressure;
        if cfg.weight > 0.0 {
            let pressure = &mut self.pulls.tile_pressure;
            let width = self.network.width;
            let drained = self
                .mux_tracker
                .drain_rejection_pressure(cfg.decay, cfg.step, pressure, width);
            report::tile_pressure(outer, drained, pressure, cfg);
        }
    }

    fn report_after_sweep(
        &mut self,
        outer: usize,
        moved: usize,
        objective: Objective,
        previous: Option<Objective>,
    ) {
        if !self.mux_tracker.is_legal() {
            self.mux_tracker.report(&format!("sweep {outer} LEAK"));
        }
        if let Some(recorder) = &mut self.recorder {
            recorder.end_sweep(&SweepSummary {
                objective,
                previous,
                moved,
                positions: self.positions,
                net_infos: &self.net_infos,
                network: self.network,
            });
        }
        let resistance = &self.cfg.resistance;
        EnergyDecomposition::of(self.network, resistance).report(self.network, resistance);
        let inputs = self.sweep_inputs();
        let model = inputs.cost_model(&self.net_infos, &self.dist_cache);
        report::swap_probe(&model, self.positions, outer);
    }

    fn finish(&self, objective: &Objective) {
        if let Some(recorder) = &self.recorder {
            recorder.finish(self.network);
        }
        log::info!(
            "DCD done: energy={:.3} line={:.0} friction={:.1} bins={:.1}x({}) excess={:.1}",
            objective.energy,
            objective.line,
            objective.friction,
            objective.max_overflow,
            objective.n_overflow,
            objective.overflow_excess,
        );
        log::info!(
            "MuxSlotTracker: {} commit rejections over entire DCD",
            self.mux_tracker.rejected(),
        );
        self.mux_tracker.report("post-DCD");
        log::info!(
            "  ALG_T collect_net_infos_total: {:.2}s, line_estimate_total: {:.2}s",
            self.collect_time.as_secs_f64(),
            self.line_time.as_secs_f64(),
        );
    }
}

/// Moves every cell whose start tile its type cannot occupy onto its bound BEL,
/// since DCD finds no valid candidate near such a cell and leaves it there.
/// Returns how many cells moved.
fn snap_invalid_starts_to_bels(
    ctx: &Context,
    idx_to_cell: &[CellId],
    validity: &CellValidityMask,
    positions: &mut Positions,
) -> usize {
    let mut snapped = 0;
    for (idx, &cell_id) in idx_to_cell.iter().enumerate() {
        if validity.is_valid(idx, positions.tile(idx)) {
            continue;
        }
        let cell = ctx.design.cell(cell_id);
        let bel = cell.bel.unwrap_or_else(|| {
            panic!(
                "cell {} starts the descent on an invalid tile with no bound BEL. \
                 Bind it to a BEL first.",
                ctx.name_of(cell.name)
            )
        });
        let loc = ctx.bel(bel).loc();
        positions.set_tile(idx, (loc.x, loc.y));
        snapped += 1;
    }
    snapped
}
