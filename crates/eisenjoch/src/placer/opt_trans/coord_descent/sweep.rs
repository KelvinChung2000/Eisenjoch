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
use crate::speculation::speculate_round;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::convert::Infallible;

/// Ranked fallback candidates kept per probe, walked in order when the mux-slot
/// tracker rejects the primary pick.
const PROBE_TOPK: usize = 8;

/// One cell's position plus ranked candidates, primary first. Splitting probe
/// from commit lets commits run in a fixed order.
struct CellPlan {
    old_gx: i32,
    old_gy: i32,
    cands: [(i32, i32); PROBE_TOPK + 1],
    n_cands: usize,
    stats: Option<PlateauStat>,
}

/// `EISENJOCH_OT_DET_CHUNK`: cells probed per deterministic chunk. Unset is one
/// chunk, pure Jacobi; smaller chunks let later cells see earlier commits.
/// Zero or non-numeric panics.
fn det_sweep_chunk() -> Option<usize> {
    use std::sync::OnceLock;
    static CHUNK: OnceLock<Option<usize>> = OnceLock::new();
    *CHUNK.get_or_init(|| {
        let n = crate::env::var::<usize>("EISENJOCH_OT_DET_CHUNK")?;
        assert!(n > 0, "EISENJOCH_OT_DET_CHUNK must be > 0, got {n}");
        Some(n)
    })
}

/// `EISENJOCH_OT_DET_SWEEP=1` commits moves in cell order instead of racing.
/// Off by default because it changes which cell wins a contested slot.
fn deterministic_sweep() -> bool {
    use std::sync::OnceLock;
    static DET: OnceLock<bool> = OnceLock::new();
    *DET.get_or_init(|| crate::env::flag("EISENJOCH_OT_DET_SWEEP"))
}

/// Online log-sum-exp softmin: weights `exp(-theta · (c_i − anchor))` with the
/// anchor at the lowest cost seen, rescaling the sums when it drops so `exp()`
/// stays in [0, 1]. Also tracks the hard argmin.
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
    /// Ascending by cost; `topk[0]` is the argmin.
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
        // Keep the top K ascending by cost.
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
        self.s_wx += w * f64::from(gx);
        self.s_wy += w * f64::from(gy);
    }

    pub(super) fn argmin(&self) -> (i32, i32) {
        (self.best_x, self.best_y)
    }

    /// Falls back to the argmin if no probe was finite or the weights underflowed.
    pub(super) fn softmin_continuous(&self) -> (f64, f64) {
        if self.s_w > 0.0 && self.s_w.is_finite() {
            (self.s_wx / self.s_w, self.s_wy / self.s_w)
        } else {
            (f64::from(self.best_x), f64::from(self.best_y))
        }
    }

    /// The argmin when `theta <= 0` or the rounded tile is invalid for this cell.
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

/// One pass over the grid computing the argmin and the softmin under `theta`;
/// `theta <= 0` falls back to the argmin.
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
    // Prime with the current position so a fully-INF scan still returns it.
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
        // Skipping tiles that would overflow output-mux capacity lets argmin and
        // softmin fall through to the next legal position.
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

/// Jacobi-style DCD: every cell finds its best position against the frozen
/// field, then all move at once, damped so cells competing for a region compromise.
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

    // Racy by default: probe and commit in one parallel map, so a contested slot
    // goes to whichever thread wins the CAS. `deterministic_sweep()` probes
    // against frozen occupancy and commits in cell index order instead. Only
    // mux-slot occupancy is live; `net_infos` is frozen either way.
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
                    (alpha * f64::from(cand_gx) + (1.0 - alpha) * f64::from(old_gx)).round() as i32;
                let new_gy =
                    (alpha * f64::from(cand_gy) + (1.0 - alpha) * f64::from(old_gy)).round() as i32;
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
            // Probe a chunk against occupancy frozen at its start, then commit
            // in index order. Bounds come from the cell index, never the worker
            // count, so the result is thread-independent.
            let chunk = det_sweep_chunk().unwrap_or(n).min(n).max(1);
            let mut out: Vec<(i32, i32, bool, Option<PlateauStat>)> = Vec::with_capacity(n);
            for start in (0..n).step_by(chunk) {
                let cells = (start..(start + chunk).min(n)).collect();
                let Ok(()) = speculate_round(
                    &mut out,
                    cells,
                    |_, ci| (ci, plan_cell(ci)),
                    |out, (ci, plan)| {
                        let (gx, gy, committed) = commit_cell(ci, &plan);
                        out.push((gx, gy, committed, plan.stats));
                        Ok::<(), Infallible>(())
                    },
                );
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

    if collect_stats {
        for (ci, (_, _, _, stat)) in probes.iter().enumerate() {
            if let Some(s) = stat {
                diag.record_plateau(ci, *s);
            }
        }
    }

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
        cell_x[ci] = network.net_to_tile(f64::from(new_gx));
        cell_y[ci] = network.net_to_tile(f64::from(new_gy));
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

/// A `K x K` coarse seed over the chip picks the basin, then a quadtree refines
/// within ±q of the winner: about K² + 4·log₂(q) evaluations. Energy-monotone,
/// so the result never exceeds `start_cost`; probing quadrants couples x and y.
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
    let step_x = (f64::from(max_x) / f64::from((k - 1).max(1))).max(1.0);
    let step_y = (f64::from(max_y) / f64::from((k - 1).max(1))).max(1.0);

    let eval = |gx: i32, gy: i32| -> f64 {
        evaluate_cell_at(cell_idx, gx, gy, cell_nets, model, validity)
    };

    let mut best_x = start_x;
    let mut best_y = start_y;
    let mut best_cost = start_cost;
    let mut n_probes = 0usize;
    let mut n_inf = 0usize;
    let mut n_improve = 0usize;

    for j in 0..k {
        for i in 0..k {
            let gx = (f64::from(i) * step_x).round() as i32;
            let gy = (f64::from(j) * step_y).round() as i32;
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

/// Re-run Dial-logit loading for one net after its driver moves, so later cells
/// see the live field.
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

/// Touches only `row` and `ws`, so it is safe across disjoint rows via
/// `rows.par_iter_mut()`, which the colored-GS refresh relies on. A driver-less
/// or sink-less net leaves its row unchanged.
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
