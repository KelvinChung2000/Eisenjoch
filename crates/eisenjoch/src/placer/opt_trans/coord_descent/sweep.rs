//! The base DCD sweep: plan moves per cell, softmin over candidates, bisect in
//! 2D, and refresh the distance rows of moved cells.

use super::dist_cache::{analytic_dist, DistCache, NetInfo};
use super::evaluate::{evaluate_cell_at, NetCostModel};
use super::net_info::{position_to_node, source_node, CellNetMap};
use super::solve::write_dist_row;
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::diag::{self, DiagCtx, MoveRecord, PlateauStat};
use crate::placer::opt_trans::legality::{CellValidityMask, MuxSlotTracker};
use crate::placer::opt_trans::network::PipeNetwork;
use crate::placer::opt_trans::path_solver::{self, PathSolverWorkspace};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

/// Jacobi-style simultaneous DCD.
///
/// Phase 1: for every cell, independently find its best position against the
///   frozen dist_cache and net_infos (no commits).
/// Phase 2: apply damped update to all cells at once:
///     cell_pos ← alpha * best_pos + (1 - alpha) * cell_pos
///
/// The damping (alpha ∈ (0, 1]) prevents overshoot when multiple cells
/// compete for the same region — each cell moves partway toward its ideal,
/// and shared-net conflicts resolve by compromise rather than greedy race.
/// Online log-sum-exp softmin accumulator.
///
/// Tracks the softmin-weighted expected position `(Σ w_i·gx_i, Σ w_i·gy_i) / Σ w_i`
/// where `w_i = exp(-theta · (c_i − c_min))`. Uses a running `anchor` at the
/// lowest cost seen so far so `exp()` stays bounded in `[0, 1]`; when a new
/// lower cost arrives the accumulated sums are rescaled down to keep the
/// anchor fresh. Also tracks the hard argmin for fallback.
/// Number of ranked fallback candidates retained per cell probe. Used when
/// the primary argmin/softmin tile is rejected by the mux-slot tracker:
/// the caller walks these in order and commits the first one that still
/// fits.
const PROBE_TOPK: usize = 8;

/// One cell's move plan: current position plus ranked candidate destinations,
/// primary first. Produced by the sweep's probe phase and consumed by its
/// commit phase; splitting the two is what lets commits run in a fixed order.
struct CellPlan {
    old_gx: i32,
    old_gy: i32,
    cands: [(i32, i32); PROBE_TOPK + 1],
    n_cands: usize,
    stats: Option<PlateauStat>,
}

/// Cells probed per deterministic chunk, via `EISENJOCH_OT_DET_CHUNK`.
///
/// `None` (unset) means one chunk covering the sweep -- pure Jacobi, every cell
/// probing the sweep-start occupancy. Smaller values interleave probe and
/// commit, so later chunks see earlier commits. Only read when
/// `deterministic_sweep()` is on. A non-numeric or zero value is a
/// configuration error and panics rather than silently falling back.
fn det_sweep_chunk() -> Option<usize> {
    use std::sync::OnceLock;
    static CHUNK: OnceLock<Option<usize>> = OnceLock::new();
    *CHUNK.get_or_init(|| {
        let n = crate::env::var::<usize>("EISENJOCH_OT_DET_CHUNK")?;
        assert!(n > 0, "EISENJOCH_OT_DET_CHUNK must be > 0, got {n}");
        Some(n)
    })
}

/// Commit moves in cell order instead of racing, via `EISENJOCH_OT_DET_SWEEP=1`.
///
/// Off by default: it changes which cell wins a contested tile slot, so it is
/// a placement-behaviour change, not just a reproducibility one. A non-numeric
/// value is a configuration error and panics rather than silently falling back.
fn deterministic_sweep() -> bool {
    use std::sync::OnceLock;
    static DET: OnceLock<bool> = OnceLock::new();
    *DET.get_or_init(|| crate::env::flag("EISENJOCH_OT_DET_SWEEP"))
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SoftminAccumulator {
    anchor: f64,
    s_w: f64,
    s_wx: f64,
    s_wy: f64,
    pub(super) best_x: i32,
    pub(super) best_y: i32,
    best_cost: f64,
    theta: f64,
    /// Ranked fallback candidates sorted ascending by cost.
    /// `topk[0]` is the argmin; `topk[topk_len-1]` is the highest-cost
    /// candidate we're still retaining.
    topk: [(f64, i32, i32); PROBE_TOPK],
    topk_len: usize,
}

impl SoftminAccumulator {
    pub(super) fn new(theta: f64) -> Self {
        Self {
            anchor: f64::INFINITY,
            s_w: 0.0,
            s_wx: 0.0,
            s_wy: 0.0,
            best_x: 0,
            best_y: 0,
            best_cost: f64::INFINITY,
            theta: theta.max(0.0),
            topk: [(f64::INFINITY, 0, 0); PROBE_TOPK],
            topk_len: 0,
        }
    }

    /// Ranked fallback candidates (argmin first, then 2nd-best, ...). Used
    /// by the commit path when the primary pick is rejected by the tracker.
    pub(super) fn topk(&self) -> &[(f64, i32, i32)] {
        &self.topk[..self.topk_len]
    }

    #[inline]
    pub(super) fn observe(&mut self, gx: i32, gy: i32, cost: f64) {
        if !cost.is_finite() {
            return;
        }
        if cost < self.best_cost {
            self.best_cost = cost;
            self.best_x = gx;
            self.best_y = gy;
        }
        // Maintain the top-K sorted ascending by cost. Fast path when the
        // buffer has a worse-than-`cost` last entry; otherwise we're not
        // in the K best and can skip.
        if self.topk_len < PROBE_TOPK {
            let mut i = self.topk_len;
            while i > 0 && self.topk[i - 1].0 > cost {
                self.topk[i] = self.topk[i - 1];
                i -= 1;
            }
            self.topk[i] = (cost, gx, gy);
            self.topk_len += 1;
        } else if cost < self.topk[PROBE_TOPK - 1].0 {
            let mut i = PROBE_TOPK - 1;
            self.topk[i] = (cost, gx, gy);
            while i > 0 && self.topk[i - 1].0 > self.topk[i].0 {
                self.topk.swap(i - 1, i);
                i -= 1;
            }
        }
        // If this probe lowers the anchor, shift accumulated sums down so
        // they remain expressed relative to the new anchor.
        if cost < self.anchor {
            if self.anchor.is_finite() && self.theta > 0.0 && self.s_w > 0.0 {
                let shift = self.anchor - cost;
                let scale = (-self.theta * shift).exp();
                if scale.is_finite() {
                    self.s_w *= scale;
                    self.s_wx *= scale;
                    self.s_wy *= scale;
                } else {
                    self.s_w = 0.0;
                    self.s_wx = 0.0;
                    self.s_wy = 0.0;
                }
            }
            self.anchor = cost;
        }
        let w = (-self.theta * (cost - self.anchor)).exp();
        if !w.is_finite() || w <= 0.0 {
            return;
        }
        self.s_w += w;
        self.s_wx += w * gx as f64;
        self.s_wy += w * gy as f64;
    }

    pub(super) fn argmin(&self) -> (i32, i32) {
        (self.best_x, self.best_y)
    }

    /// Softmin expected position as continuous `(fx, fy)`. Falls back to the
    /// argmin if we saw no finite probe or the weights underflowed.
    pub(super) fn softmin_continuous(&self) -> (f64, f64) {
        if self.s_w > 0.0 && self.s_w.is_finite() {
            (self.s_wx / self.s_w, self.s_wy / self.s_w)
        } else {
            (self.best_x as f64, self.best_y as f64)
        }
    }

    /// Rounded + grid-clamped softmin tile. Returns argmin when softmin is
    /// disabled (`theta <= 0`) or when the rounded tile is invalid for this
    /// cell (validity mask rejects it).
    fn softmin_tile(
        &self,
        cell_idx: usize,
        validity: &CellValidityMask,
        width: i32,
        height: i32,
    ) -> (i32, i32) {
        if self.theta <= 0.0 {
            return self.argmin();
        }
        let (fx, fy) = self.softmin_continuous();
        let gx = fx.round() as i32;
        let gy = fy.round() as i32;
        let gx = gx.clamp(0, width.saturating_sub(1).max(0));
        let gy = gy.clamp(0, height.saturating_sub(1).max(0));
        if validity.is_valid(cell_idx, gx, gy) {
            (gx, gy)
        } else {
            self.argmin()
        }
    }
}

/// Unified fullscan probe: one pass over the W×H grid computing both the
/// hard argmin and the softmin accumulator under a given `theta`. When
/// `theta <= 0` the softmin result falls back to argmin so callers can use
/// a single code path.
#[allow(clippy::too_many_arguments)]
pub(super) fn fullscan_sweep_probe(
    cell_idx: usize,
    current_tile: (i32, i32),
    cell_nets: &[(usize, usize)],
    model: &NetCostModel<'_>,
    validity: &CellValidityMask,
    mux_tracker: &MuxSlotTracker,
    theta: f64,
    collect_stats: bool,
) -> (SoftminAccumulator, Option<PlateauStat>) {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        ..
    } = *model;
    let (cur_x, cur_y) = current_tile;
    let mut acc = SoftminAccumulator::new(theta);
    // Prime argmin with current position so a fully-INF scan still returns
    // something sensible.
    acc.best_x = cur_x;
    acc.best_y = cur_y;

    let mut cost_buf: Vec<f64> = if collect_stats {
        Vec::with_capacity((network.width as usize) * (network.height as usize))
    } else {
        Vec::new()
    };
    let mut stat = PlateauStat {
        cost_min: f64::INFINITY,
        cost_max: f64::NEG_INFINITY,
        ..PlateauStat::default()
    };

    let mut probe = |gx, gy| {
        // Mux-slot filter: skip candidates that would exceed destination
        // tile's output-mux capacity. This lets argmin/softmin fall
        // through to the next-best *legal* position automatically, with
        // no INF sentinels.
        if !mux_tracker.would_fit(cell_idx, cur_x, cur_y, gx, gy) {
            return;
        }
        let cost = evaluate_cell_at(cell_idx, gx, gy, cell_nets, model, validity);
        if collect_stats {
            diag::update_plateau(&mut stat, cost);
            if cost.is_finite() {
                cost_buf.push(cost);
            }
        }
        acc.observe(gx, gy, cost);
    };

    // A missing label on any sink net makes the candidate infinite. Use the
    // sparsest such row as the candidate set when sorting it costs less than
    // scanning the grid. Diagnostics count rejected tiles and need a full scan.
    let area = network.width as usize * network.height as usize;
    let sparse_row = if collect_stats || analytic_dist() {
        None
    } else {
        cell_nets
            .iter()
            .filter(|&&(ni, pi)| dist_cache.hub_labels || !net_infos[ni].pins[pi].is_driver)
            // An offset pin's row is indexed by the child, not the root
            // position under enumeration. Only unshifted rows constrain it.
            .filter(|&&(ni, pi)| {
                !dist_cache.hub_labels || net_infos[ni].pin_src[pi].cluster_offset().is_none()
            })
            .map(|&(ni, _)| dist_cache.row(ni))
            .min_by_key(|row| row.len())
            .filter(|row| row.capacity() + row.len() * (row.len().max(1).ilog2() as usize) < area)
    };
    if let Some(row) = sparse_row {
        // Row-major order preserves ties, fallback ranking and softmin rounding.
        let mut nodes: Vec<_> = row.keys().copied().collect();
        nodes.sort_unstable();
        let width = network.width as u32;
        for node in nodes {
            if (node as usize) < area {
                probe((node % width) as i32, (node / width) as i32);
            }
        }
    } else {
        for gy in 0..network.height {
            for gx in 0..network.width {
                probe(gx, gy);
            }
        }
    }

    let stats = if collect_stats {
        if acc.best_cost.is_finite() {
            diag::classify_plateau(&mut stat, &cost_buf, acc.best_cost);
        }
        Some(stat)
    } else {
        None
    };
    (acc, stats)
}

#[derive(Clone, Copy)]
pub(super) struct SweepInputs<'a> {
    pub(super) cell_net_map: &'a CellNetMap,
    pub(super) network: &'a PipeNetwork,
    pub(super) cfg: &'a OptTransPlacerCfg,
    pub(super) validity: &'a CellValidityMask,
    pub(super) mux_tracker: &'a MuxSlotTracker,
}

pub(super) struct SweepState<'a> {
    pub(super) net_infos: &'a mut [NetInfo],
    pub(super) cell_x: &'a mut [f64],
    pub(super) cell_y: &'a mut [f64],
    pub(super) diag: &'a mut DiagCtx,
}

pub(super) fn place_dcd_sweep(
    inputs: &SweepInputs<'_>,
    state: SweepState<'_>,
    dist_cache: &DistCache,
    theta: f64,
) -> usize {
    let SweepInputs {
        cell_net_map,
        network,
        cfg,
        validity,
        mux_tracker,
    } = *inputs;
    let SweepState {
        net_infos,
        cell_x,
        cell_y,
        diag,
    } = state;
    let n = cell_x.len();
    let alpha = cfg.jacobi_alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return 0;
    }

    let collect_stats = diag.enabled;
    let use_softmin = cfg.softmin_enabled && theta > 0.0;

    // Two phases, selected by `deterministic_sweep()`:
    //
    //   racy (default): probe and commit inside one parallel map. A cell sees
    //     occupancy other threads are still changing, so a contested tile slot
    //     goes to whichever thread reaches the CAS first -- the run-to-run and
    //     thread-count dependence measured in
    //     `docs/opt_trans_refresh_speedup.md`.
    //   deterministic: probe every cell against frozen occupancy, then commit
    //     in ascending cell index. Same candidates in the same rank order; a
    //     contested slot now goes to the lower cell index instead of the
    //     faster thread.
    //
    // Both share `plan_cell` and `commit_cell`, so the only difference is when
    // commits become visible. `net_infos` is frozen across the sweep either
    // way; only mux-slot occupancy is live.
    let probes: Vec<(i32, i32, bool, Option<PlateauStat>)> = {
        let plan_cell = |ci: usize| -> CellPlan {
            let cell_nets = &cell_net_map.map[ci];
            let mut plan = CellPlan {
                old_gx: network.tile_to_net(cell_x[ci]).round() as i32,
                old_gy: network.tile_to_net(cell_y[ci]).round() as i32,
                cands: [(0, 0); PROBE_TOPK + 1],
                n_cands: 0,
                stats: None,
            };
            if cell_nets.is_empty() {
                return plan;
            }
            let (acc, stats) = fullscan_sweep_probe(
                ci,
                (plan.old_gx, plan.old_gy),
                cell_nets,
                &NetCostModel {
                    net_infos,
                    dist_cache,
                    network,
                    cfg,
                },
                validity,
                mux_tracker,
                if use_softmin { theta } else { 0.0 },
                collect_stats,
            );
            plan.stats = stats;
            let (primary_gx, primary_gy) = if use_softmin {
                acc.softmin_tile(ci, validity, network.width, network.height)
            } else {
                acc.argmin()
            };
            plan.cands[0] = (primary_gx, primary_gy);
            plan.n_cands = 1;
            for &(_, cand_gx, cand_gy) in acc.topk() {
                if cand_gx == primary_gx && cand_gy == primary_gy {
                    continue;
                }
                plan.cands[plan.n_cands] = (cand_gx, cand_gy);
                plan.n_cands += 1;
            }
            plan
        };
        // Each candidate is damped against `old` and tried via `try_commit`;
        // first success wins. Cells stay put only if every candidate fails.
        let commit_cell = |ci: usize, plan: &CellPlan| -> (i32, i32, bool) {
            let (old_gx, old_gy) = (plan.old_gx, plan.old_gy);
            for &(cand_gx, cand_gy) in &plan.cands[..plan.n_cands] {
                let new_gx =
                    (alpha * cand_gx as f64 + (1.0 - alpha) * old_gx as f64).round() as i32;
                let new_gy =
                    (alpha * cand_gy as f64 + (1.0 - alpha) * old_gy as f64).round() as i32;
                // Staying put satisfies this ranked choice. Only rejected moves
                // should fall through to a lower-ranked candidate.
                if new_gx == old_gx && new_gy == old_gy {
                    return (old_gx, old_gy, false);
                }
                if !validity.is_valid(ci, new_gx, new_gy) {
                    continue;
                }
                if mux_tracker.try_commit(ci, old_gx, old_gy, new_gx, new_gy) {
                    return (new_gx, new_gy, true);
                }
            }
            (old_gx, old_gy, false)
        };

        if deterministic_sweep() {
            // Chunked schedule: probe a chunk in parallel against occupancy
            // frozen at chunk start, commit it in index order, then let the
            // next chunk see the update. Chunk bounds come from the cell index,
            // never the worker count, so the result is thread-independent.
            //
            // `chunk = n` is pure Jacobi -- every cell probes the sweep-start
            // state. Smaller chunks recover the Gauss-Seidel information that
            // the racy path was getting by accident, at the cost of more
            // barriers. This is the knob the race was setting implicitly.
            let chunk = det_sweep_chunk().unwrap_or(n).min(n).max(1);
            let mut out: Vec<(i32, i32, bool, Option<PlateauStat>)> = Vec::with_capacity(n);
            let mut start = 0usize;
            while start < n {
                let end = (start + chunk).min(n);
                let plans: Vec<CellPlan> = (start..end).into_par_iter().map(&plan_cell).collect();
                for (offset, plan) in plans.into_iter().enumerate() {
                    let ci = start + offset;
                    let (gx, gy, committed) = commit_cell(ci, &plan);
                    out.push((gx, gy, committed, plan.stats));
                }
                start = end;
            }
            out
        } else {
            (0..n)
                .into_par_iter()
                .map(|ci| {
                    let plan = plan_cell(ci);
                    let (gx, gy, committed) = commit_cell(ci, &plan);
                    (gx, gy, committed, plan.stats)
                })
                .collect()
        }
    };

    // Record plateau stats serially after the parallel phase.
    if collect_stats {
        for (ci, (_, _, _, stat)) in probes.iter().enumerate() {
            if let Some(s) = stat {
                diag.record_plateau(ci, *s);
            }
        }
    }

    // Apply the committed positions: update cell_x/cell_y and the pin nodes
    // in net_infos. These writes are sequential but cheap compared to the
    // parallel probe+commit pass.
    let mut moved = 0usize;
    let mut final_positions: Vec<(i32, i32)> = Vec::with_capacity(n);
    for (ci, &(new_gx, new_gy, committed, _)) in probes.iter().enumerate() {
        let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
        let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
        if !committed {
            if collect_stats {
                final_positions.push((old_gx, old_gy));
            }
            continue;
        }
        cell_x[ci] = network.net_to_tile(new_gx as f64);
        cell_y[ci] = network.net_to_tile(new_gy as f64);
        for &(net_idx, pin_idx) in &cell_net_map.map[ci] {
            let info = &mut net_infos[net_idx];
            let (px, py) = info.pin_src[pin_idx].position(cell_x, cell_y);
            info.pins[pin_idx].node = position_to_node(network, px, py);
        }
        if collect_stats {
            diag.record_move(MoveRecord {
                old_gx,
                old_gy,
                new_gx,
                new_gy,
            });
            final_positions.push((new_gx, new_gy));
        }
        moved += 1;
    }

    if collect_stats {
        diag.finalize_positions(&final_positions);
    }

    moved
}

/// 2D coupled bisection with a `K x K` coarse seed and a quadtree refinement.
///
/// The seed samples a grid of `K x K` points across the whole chip and picks
/// the cheapest one as the initial `best`. This gives us the correct basin
/// even when the cost surface is multi-modal. The quadtree then refines in a
/// `2q x 2q` window around the seed winner (where `q` is the seed step),
/// recursively probing the four quadrant centers and descending into the best.
///
/// Properties:
///   - Evaluations per cell ≈ K² + 4·log₂(q)  (K=8 gives ~92 probes).
///   - Energy-monotone: only commits a probe when its cost beats the running
///     best, so the returned cost is ≤ `start_cost` by construction.
///   - Couples x and y: the four quadrant probes sample both axes at once, so
///     non-separable minima are visible to the descent.
pub(super) fn bisect_2d(
    cell_idx: usize,
    cell_nets: &[(usize, usize)],
    model: &NetCostModel<'_>,
    validity: &CellValidityMask,
    start_x: i32,
    start_y: i32,
    start_cost: f64,
) -> (i32, i32, f64, usize, usize, usize) {
    let NetCostModel { network, cfg, .. } = *model;
    let w = network.width;
    let h = network.height;
    if w <= 0 || h <= 0 {
        return (start_x, start_y, start_cost, 0, 0, 0);
    }
    let k = cfg.bisect_seed_k.max(2) as i32;
    let max_x = w - 1;
    let max_y = h - 1;
    let step_x = (max_x as f64 / (k - 1).max(1) as f64).max(1.0);
    let step_y = (max_y as f64 / (k - 1).max(1) as f64).max(1.0);

    let eval = |gx: i32, gy: i32| -> f64 {
        evaluate_cell_at(cell_idx, gx, gy, cell_nets, model, validity)
    };

    let mut best_x = start_x;
    let mut best_y = start_y;
    let mut best_cost = start_cost;
    let mut n_probes = 0usize;
    let mut n_inf = 0usize;
    let mut n_improve = 0usize;

    // Phase 1: K × K coarse seed.
    for j in 0..k {
        for i in 0..k {
            let gx = ((i as f64) * step_x).round() as i32;
            let gy = ((j as f64) * step_y).round() as i32;
            let gx = gx.clamp(0, max_x);
            let gy = gy.clamp(0, max_y);
            let c = eval(gx, gy);
            n_probes += 1;
            if !c.is_finite() {
                n_inf += 1;
            }
            if c < best_cost {
                best_x = gx;
                best_y = gy;
                best_cost = c;
                n_improve += 1;
            }
        }
    }

    // Phase 2: 2D quadtree within ±q around best.
    let q_seed_x = step_x.round() as i32;
    let q_seed_y = step_y.round() as i32;
    let mut lo_x = (best_x - q_seed_x).max(0);
    let mut hi_x = (best_x + q_seed_x).min(max_x);
    let mut lo_y = (best_y - q_seed_y).max(0);
    let mut hi_y = (best_y + q_seed_y).min(max_y);

    let max_quadtree_iters = cfg.dcd_iters_per_cell.max(1) + 4;
    for _ in 0..max_quadtree_iters {
        if hi_x - lo_x <= 1 && hi_y - lo_y <= 1 {
            break;
        }
        let cx = (lo_x + hi_x) / 2;
        let cy = (lo_y + hi_y) / 2;
        let qx = ((hi_x - lo_x) / 4).max(1);
        let qy = ((hi_y - lo_y) / 4).max(1);

        // Four quadrant centers.
        let probes = [
            ((lo_x + qx).min(max_x), (lo_y + qy).min(max_y)), // SW
            ((hi_x - qx).max(0), (lo_y + qy).min(max_y)),     // SE
            ((lo_x + qx).min(max_x), (hi_y - qy).max(0)),     // NW
            ((hi_x - qx).max(0), (hi_y - qy).max(0)),         // NE
        ];

        let mut winner: Option<(i32, i32, f64, usize)> = None;
        for (idx, &(px, py)) in probes.iter().enumerate() {
            let c = eval(px, py);
            n_probes += 1;
            if !c.is_finite() {
                n_inf += 1;
            }
            if c < best_cost {
                if let Some((_, _, wc, _)) = winner {
                    if c < wc {
                        winner = Some((px, py, c, idx));
                    }
                } else {
                    winner = Some((px, py, c, idx));
                }
            }
        }

        if let Some((wx, wy, wc, idx)) = winner {
            best_x = wx;
            best_y = wy;
            best_cost = wc;
            n_improve += 1;
            // Shrink window to the winning quadrant.
            match idx {
                0 => {
                    hi_x = cx;
                    hi_y = cy;
                } // SW
                1 => {
                    lo_x = cx;
                    hi_y = cy;
                } // SE
                2 => {
                    hi_x = cx;
                    lo_y = cy;
                } // NW
                _ => {
                    lo_x = cx;
                    lo_y = cy;
                } // NE
            }
        } else {
            // No improvement — shrink window around the current best.
            lo_x = (best_x - qx).max(lo_x);
            hi_x = (best_x + qx).min(hi_x);
            lo_y = (best_y - qy).max(lo_y);
            hi_y = (best_y + qy).min(hi_y);
        }
    }

    (best_x, best_y, best_cost, n_probes, n_inf, n_improve)
}

/// 1D bisection on one axis with energy-monotone acceptance.
///
/// `fixed_coord` is the coordinate held constant on the other axis.
/// Re-run Dial-logit loading for one net and overwrite `dist_cache[net_idx]`.
/// Used after a driver cell moves so subsequent cells see the live field.
pub(super) fn refresh_net_dist_cache(
    net_idx: usize,
    info: &NetInfo,
    dist_cache: &mut DistCache,
    network: &PipeNetwork,
    _cfg: &OptTransPlacerCfg,
    ws: &mut PathSolverWorkspace,
) {
    refresh_dist_row(dist_cache.row_mut(net_idx), info, network, ws);
}

/// Recompute one net's dist_cache row (driver-anchored corridor Dijkstra labels)
/// in place. It touches only the passed-in `row` (plus the per-thread `ws`), so
/// it is safe to call in parallel across DISJOINT rows via `rows.par_iter_mut()`
/// — this is what the colored-GS per-color refresh relies on (no unsafe needed,
/// unlike `solve_all_nets` which must also write shared edge_usage). A
/// driver-less or sink-less net leaves its row unchanged (matches the prior
/// single-net refresh semantics).
pub(super) fn refresh_dist_row(
    row: &mut FxHashMap<u32, f32>,
    info: &NetInfo,
    network: &PipeNetwork,
    ws: &mut PathSolverWorkspace,
) {
    let Some(source) = source_node(info) else {
        return;
    };
    let n_sinks = info.pins.iter().filter(|p| !p.is_driver).count();
    if n_sinks == 0 {
        return;
    }
    let per_sink = 1.0 / n_sinks as f64;
    let sink_demands: Vec<(usize, f64)> = info
        .pins
        .iter()
        .filter(|pin| !pin.is_driver)
        .map(|pin| (pin.node, per_sink))
        .collect();

    ws.begin_net();
    path_solver::dial_logit_load(network, source, &sink_demands, ws, false);
    write_dist_row(row, info, network, ws);
}
