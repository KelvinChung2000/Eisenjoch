//! Branch-and-bound sweeps: Jacobi B&B and sequential bisection.

use super::dist_cache::{DistCache, NetInfo};
use super::evaluate::{evaluate_cell_at, NetCostModel};
use super::net_info::{coord_to_node, net_path_weight};
use super::sweep::{bisect_2d, refresh_net_dist_cache, SweepInputs, SweepState};
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::diag::MoveRecord;
use crate::placer::opt_trans::path_solver::WorkspacePool;
use crate::placer::opt_trans::region_min::RegionMinPyramid;
use rayon::prelude::*;
use rustc_hash::FxHashMap;

/// Best-first branch-and-bound search over a per-net region-min pyramid.
///
/// Guaranteed to return the same `(x, y, cost)` that a full grid scan would
/// return under the frozen `dist_cache`. Typically visits orders of
/// magnitude fewer grid points than fullscan because any quadtree cell whose
/// admissible lower bound `L = Σ w_net · min_{node∈cell} dist[net][node]`
/// already exceeds the current best is pruned.
///
/// Entry `(bound, level, cx, cy)` in the min-heap represents: "this
/// pyramid cell covers a rectangle whose true minimum cost is ≥ `bound`".
/// Since bounds are admissible and the heap pops monotonically, the first
/// time a leaf (level 0) is popped its evaluated cost equals the true
/// minimum; we continue popping in case later leaves have smaller cost.
/// When the heap top's `bound ≥ best_cost`, no remaining region can
/// improve — safe to terminate.
/// Min-heap entry for the branch-and-bound pyramid search. Ordered by `bound`
/// ascending; ties by `level` descending so coarser regions expand first
/// (wider exploration).
#[derive(Copy, Clone)]
struct BbNode {
    bound: f64,
    level: i32,
    cx: i32,
    cy: i32,
}
impl PartialEq for BbNode {
    fn eq(&self, o: &Self) -> bool {
        self.bound == o.bound && self.level == o.level
    }
}
impl Eq for BbNode {}
impl Ord for BbNode {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        let a = o
            .bound
            .partial_cmp(&self.bound)
            .unwrap_or(std::cmp::Ordering::Equal);
        if a != std::cmp::Ordering::Equal {
            return a;
        }
        o.level.cmp(&self.level)
    }
}
impl PartialOrd for BbNode {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

fn bb_active_nets(
    cell_nets: &[(usize, usize)],
    net_infos: &[NetInfo],
    cfg: &OptTransPlacerCfg,
) -> Vec<(usize, f64)> {
    let mut v = Vec::with_capacity(cell_nets.len());
    for &(net_idx, pin_idx) in cell_nets {
        let info = &net_infos[net_idx];
        if !info.pins[pin_idx].is_driver {
            v.push((net_idx, net_path_weight(info, cfg)));
        }
    }
    v
}

/// Compute the admissible lower bound at pyramid cell `(level, cx, cy)`.
/// `level == 0` reads `dist_cache` directly (true cost); `level >= 1` reads
/// the per-net region-min pyramid.
#[inline]
fn bb_bound(
    active_nets: &[(usize, f64)],
    dist_cache: &DistCache,
    pyramids: &[RegionMinPyramid],
    w: i32,
    level: i32,
    cx: i32,
    cy: i32,
) -> f64 {
    let mut b = 0.0;
    for &(ni, wt) in active_nets {
        let m = if level == 0 {
            let node = (cy as usize) * (w as usize) + (cx as usize);
            dist_cache.get(ni, node)
        } else {
            pyramids[ni].at(level, cx, cy) as f64
        };
        if !m.is_finite() {
            return f64::INFINITY;
        }
        b += wt * m;
    }
    b
}

#[inline]
fn bb_child_dims(
    pyramids: &[RegionMinPyramid],
    w: i32,
    h: i32,
    child_level: i32,
) -> (i32, i32) {
    if child_level == 0 {
        (w, h)
    } else {
        let lvl = &pyramids[0].levels[(child_level - 1) as usize];
        (lvl.w, lvl.h)
    }
}

pub(super) fn bb_2d(
    cell_nets: &[(usize, usize)],
    model: &NetCostModel<'_>,
    pyramids: &[RegionMinPyramid],
    start_x: i32,
    start_y: i32,
    start_cost: f64,
) -> (i32, i32, f64, usize) {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        cfg,
    } = *model;
    use std::collections::BinaryHeap;

    let w = network.width;
    let h = network.height;
    if w <= 0 || h <= 0 || cell_nets.is_empty() {
        return (start_x, start_y, start_cost, 0);
    }

    let active_nets = bb_active_nets(cell_nets, net_infos, cfg);
    let max_level = pyramids.first().map(|p| p.max_level()).unwrap_or(0);

    let mut best_x = start_x;
    let mut best_y = start_y;
    let mut best_cost = start_cost;
    let mut n_evals = 0usize;
    let mut pq: BinaryHeap<BbNode> = BinaryHeap::new();

    if max_level >= 1 {
        let b = bb_bound(&active_nets, dist_cache, pyramids, w, max_level, 0, 0);
        if b.is_finite() && b < best_cost {
            pq.push(BbNode {
                bound: b,
                level: max_level,
                cx: 0,
                cy: 0,
            });
        }
    } else {
        for gy in 0..h {
            for gx in 0..w {
                let c = bb_bound(&active_nets, dist_cache, pyramids, w, 0, gx, gy);
                if c.is_finite() && c < best_cost {
                    pq.push(BbNode {
                        bound: c,
                        level: 0,
                        cx: gx,
                        cy: gy,
                    });
                }
            }
        }
    }

    while let Some(node) = pq.pop() {
        if node.bound >= best_cost {
            break;
        }
        if node.level == 0 {
            n_evals += 1;
            if node.bound < best_cost {
                best_cost = node.bound;
                best_x = node.cx;
                best_y = node.cy;
            }
            continue;
        }
        let child_level = node.level - 1;
        let (child_w, child_h) = bb_child_dims(pyramids, w, h, child_level);
        for (dx, dy) in [(0i32, 0i32), (1, 0), (0, 1), (1, 1)] {
            let ccx = 2 * node.cx + dx;
            let ccy = 2 * node.cy + dy;
            if ccx >= child_w || ccy >= child_h {
                continue;
            }
            let b = bb_bound(&active_nets, dist_cache, pyramids, w, child_level, ccx, ccy);
            if b.is_finite() && b < best_cost {
                pq.push(BbNode {
                    bound: b,
                    level: child_level,
                    cx: ccx,
                    cy: ccy,
                });
            }
        }
    }

    (best_x, best_y, best_cost, n_evals)
}

/// Variant of `bb_2d` that returns ALL positions tied at the minimum cost.
fn bb_2d_multi(
    cell_nets: &[(usize, usize)],
    model: &NetCostModel<'_>,
    pyramids: &[RegionMinPyramid],
    start_x: i32,
    start_y: i32,
    start_cost: f64,
) -> (Vec<(i32, i32)>, f64, usize) {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        cfg,
    } = *model;
    use std::collections::BinaryHeap;

    let w = network.width;
    let h = network.height;
    if w <= 0 || h <= 0 || cell_nets.is_empty() {
        return (vec![(start_x, start_y)], start_cost, 0);
    }

    let active_nets = bb_active_nets(cell_nets, net_infos, cfg);
    let max_level = pyramids.first().map(|p| p.max_level()).unwrap_or(0);
    let mut best_cost = start_cost;
    let mut tied: Vec<(i32, i32)> = vec![(start_x, start_y)];
    let mut n_evals = 0usize;
    let mut pq: BinaryHeap<BbNode> = BinaryHeap::new();

    if max_level >= 1 {
        let b = bb_bound(&active_nets, dist_cache, pyramids, w, max_level, 0, 0);
        if b.is_finite() && b <= best_cost {
            pq.push(BbNode {
                bound: b,
                level: max_level,
                cx: 0,
                cy: 0,
            });
        }
    } else {
        for gy in 0..h {
            for gx in 0..w {
                let c = bb_bound(&active_nets, dist_cache, pyramids, w, 0, gx, gy);
                if c.is_finite() && c <= best_cost {
                    pq.push(BbNode {
                        bound: c,
                        level: 0,
                        cx: gx,
                        cy: gy,
                    });
                }
            }
        }
    }

    while let Some(node) = pq.pop() {
        if node.bound > best_cost {
            break;
        }
        if node.level == 0 {
            n_evals += 1;
            if node.bound < best_cost {
                best_cost = node.bound;
                tied.clear();
                tied.push((node.cx, node.cy));
            } else if node.bound == best_cost
                && !tied.iter().any(|&(x, y)| x == node.cx && y == node.cy)
            {
                tied.push((node.cx, node.cy));
            }
            continue;
        }
        let child_level = node.level - 1;
        let (child_w, child_h) = bb_child_dims(pyramids, w, h, child_level);
        for (dx, dy) in [(0i32, 0i32), (1, 0), (0, 1), (1, 1)] {
            let ccx = 2 * node.cx + dx;
            let ccy = 2 * node.cy + dy;
            if ccx >= child_w || ccy >= child_h {
                continue;
            }
            let b = bb_bound(&active_nets, dist_cache, pyramids, w, child_level, ccx, ccy);
            if b.is_finite() && b <= best_cost {
                pq.push(BbNode {
                    bound: b,
                    level: child_level,
                    cx: ccx,
                    cy: ccy,
                });
            }
        }
    }

    if start_cost > best_cost {
        tied.retain(|&(x, y)| (x, y) != (start_x, start_y));
    }

    (tied, best_cost, n_evals)
}

/// Branch-and-bound DCD sweep.
///
/// Process cells in `iter_order` (topo forward or reversed). For each cell:
/// 1. Find ALL cost-tied optimum candidates via `bb_2d_multi`.
/// 2. Prefer the current position when it is tied; otherwise use lexicographic order.
/// 3. Commit cell to the winner.
pub(super) fn place_dcd_sweep_jacobi_bb(
    inputs: &SweepInputs<'_>,
    state: SweepState<'_>,
    dist_cache: &DistCache,
    pyramids: &[RegionMinPyramid],
    iter_order: &[usize],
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
    let want_perf = crate::env::flag("EISENJOCH_OT_BB_PERF");

    // Phase A (parallel): compute each cell's tied-cost candidate list against
    // the frozen dist_cache. This is the expensive step and is embarrassingly
    // parallel — all cells read the same frozen caches and write only into
    // their own Vec slot.
    let model = NetCostModel {
        net_infos,
        dist_cache,
        network,
        cfg,
    };
    let tied_per_cell: Vec<(Vec<(i32, i32)>, usize)> = iter_order
        .par_iter()
        .map(|&ci| {
            let cell_nets = &cell_net_map.map[ci];
            if cell_nets.is_empty() {
                let gx = network.tile_to_net(cell_x[ci]).round() as i32;
                let gy = network.tile_to_net(cell_y[ci]).round() as i32;
                return (vec![(gx, gy)], 0);
            }
            let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
            let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
            let cur_cost = evaluate_cell_at(ci, old_gx, old_gy, cell_nets, &model, validity);
            let (tied, _best_cost, n_evals) =
                bb_2d_multi(cell_nets, &model, pyramids, old_gx, old_gy, cur_cost);
            (tied, n_evals)
        })
        .collect();

    // Phase B (sequential): commit in topo order.
    let mut moved = 0usize;
    let mut total_ties = 0usize;
    let mut total_evals = 0usize;

    for (order_idx, &ci) in iter_order.iter().enumerate() {
        let cell_nets = &cell_net_map.map[ci];
        if cell_nets.is_empty() {
            continue;
        }

        let (tied, n_evals) = &tied_per_cell[order_idx];
        total_evals += n_evals;
        if tied.len() > 1 {
            total_ties += 1;
        }
        if tied.is_empty() {
            // No valid candidate position under the current dist_cache and
            // validity mask — leave cell where it is.
            continue;
        }

        let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
        let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
        let (new_gx, new_gy) = if tied.iter().any(|&(x, y)| x == old_gx && y == old_gy) {
            (old_gx, old_gy)
        } else {
            tied.iter().copied().min().unwrap()
        };
        if new_gx != old_gx || new_gy != old_gy {
            if !mux_tracker.try_commit(ci, old_gx, old_gy, new_gx, new_gy) {
                // Destination's mux slots are full — pick the next tied
                // candidate that fits, preferring candidates that are not
                // the current position.
                let mut accepted = false;
                for &(cx, cy) in tied.iter() {
                    if cx == old_gx && cy == old_gy {
                        accepted = true;
                        break;
                    }
                    if mux_tracker.try_commit(ci, old_gx, old_gy, cx, cy) {
                        cell_x[ci] = network.net_to_tile(cx as f64);
                        cell_y[ci] = network.net_to_tile(cy as f64);
                        let new_node = coord_to_node(network, cx, cy);
                        for &(net_idx, pin_idx) in cell_nets {
                            net_infos[net_idx].pins[pin_idx].node = new_node;
                        }
                        if diag.enabled {
                            diag.record_move(MoveRecord {
                                old_gx,
                                old_gy,
                                new_gx: cx,
                                new_gy: cy,
                            });
                        }
                        moved += 1;
                        accepted = true;
                        break;
                    }
                }
                if !accepted {
                    // All tied candidates full — leave cell at old position.
                }
                continue;
            }
            cell_x[ci] = network.net_to_tile(new_gx as f64);
            cell_y[ci] = network.net_to_tile(new_gy as f64);
            let new_node = coord_to_node(network, new_gx, new_gy);
            for &(net_idx, pin_idx) in cell_nets {
                net_infos[net_idx].pins[pin_idx].node = new_node;
            }
            if diag.enabled {
                diag.record_move(MoveRecord {
                    old_gx,
                    old_gy,
                    new_gx,
                    new_gy,
                });
            }
            moved += 1;
        }
    }

    // Swap-move pass: escape coupled-move local minima. When a cell's
    // frozen-field argmin tile is occupied (so the cell could not move there in
    // Phase B), try swapping it with an occupant of that tile. A swap is
    // capacity-neutral (each tile loses one cell and gains one), so the
    // MuxSlotTracker counts stay correct without any update — provided both
    // cells have the same external-fanout status (only such cells are counted).
    // The only other requirements are mutual validity and a strict cost
    // decrease under the frozen dist_cache. Gated behind EISENJOCH_OT_SWAP_MOVES=1.
    if crate::env::flag("EISENJOCH_OT_SWAP_MOVES") {
        // Tile -> occupant cell indices, from post-Phase-B positions.
        let mut occ: FxHashMap<(i32, i32), Vec<usize>> = FxHashMap::default();
        for ci in 0..cell_x.len() {
            if cell_net_map.map[ci].is_empty() {
                continue;
            }
            let gx = network.tile_to_net(cell_x[ci]).round() as i32;
            let gy = network.tile_to_net(cell_y[ci]).round() as i32;
            occ.entry((gx, gy)).or_default().push(ci);
        }

        let mut swapped = vec![false; cell_x.len()];
        let mut swaps_applied = 0usize;
        let mut swaps_attempted = 0usize;

        for (order_idx, &ci) in iter_order.iter().enumerate() {
            if swapped[ci] {
                continue;
            }
            let nets_i = &cell_net_map.map[ci];
            if nets_i.is_empty() {
                continue;
            }
            let (tied, _) = &tied_per_cell[order_idx];
            if tied.is_empty() {
                continue;
            }
            let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
            let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
            // If the cell already sits on one of its argmin tiles it is not
            // blocked — there is nothing to swap for.
            if tied.iter().any(|&(x, y)| x == old_gx && y == old_gy) {
                continue;
            }
            let (tx, ty) = tied.iter().copied().min().unwrap();
            if !validity.is_valid(ci, tx, ty) {
                continue;
            }
            let model = NetCostModel {
                net_infos,
                dist_cache,
                network,
                cfg,
            };
            let cur_i = evaluate_cell_at(ci, old_gx, old_gy, nets_i, &model, validity);
            let want_i = evaluate_cell_at(ci, tx, ty, nets_i, &model, validity);
            if !cur_i.is_finite() || !want_i.is_finite() {
                continue;
            }
            // Candidate occupants of the desired tile (clone to drop the borrow
            // on `occ` before any mutation below).
            let cand: Vec<usize> = match occ.get(&(tx, ty)) {
                Some(v) => v
                    .iter()
                    .copied()
                    .filter(|&j| j != ci && !swapped[j])
                    .collect(),
                None => continue,
            };
            for j in cand {
                let nets_j = &cell_net_map.map[j];
                if nets_j.is_empty() {
                    continue;
                }
                // Capacity-neutrality holds only when both cells are counted
                // the same way by the tracker.
                if mux_tracker.drives_external(ci) != mux_tracker.drives_external(j) {
                    continue;
                }
                // Skip pairs sharing a net so the independent delta is exact.
                let shares = nets_i
                    .iter()
                    .any(|&(ni, _)| nets_j.iter().any(|&(nj, _)| nj == ni));
                if shares {
                    continue;
                }
                if !validity.is_valid(j, old_gx, old_gy) {
                    continue;
                }
                let model = NetCostModel {
                    net_infos,
                    dist_cache,
                    network,
                    cfg,
                };
                let cur_j = evaluate_cell_at(j, tx, ty, nets_j, &model, validity);
                let want_j = evaluate_cell_at(j, old_gx, old_gy, nets_j, &model, validity);
                if !cur_j.is_finite() || !want_j.is_finite() {
                    continue;
                }
                swaps_attempted += 1;
                let delta = (want_i + want_j) - (cur_i + cur_j);
                if delta < -1e-9 {
                    cell_x[ci] = network.net_to_tile(tx as f64);
                    cell_y[ci] = network.net_to_tile(ty as f64);
                    cell_x[j] = network.net_to_tile(old_gx as f64);
                    cell_y[j] = network.net_to_tile(old_gy as f64);
                    let node_i = coord_to_node(network, tx, ty);
                    let node_j = coord_to_node(network, old_gx, old_gy);
                    for &(net_idx, pin_idx) in nets_i {
                        net_infos[net_idx].pins[pin_idx].node = node_i;
                    }
                    for &(net_idx, pin_idx) in nets_j {
                        net_infos[net_idx].pins[pin_idx].node = node_j;
                    }
                    swapped[ci] = true;
                    swapped[j] = true;
                    // Maintain the occupancy index: ci now at (tx,ty), j at old.
                    if let Some(v) = occ.get_mut(&(tx, ty)) {
                        if let Some(pos) = v.iter().position(|&c| c == j) {
                            v[pos] = ci;
                        }
                    }
                    if let Some(v) = occ.get_mut(&(old_gx, old_gy)) {
                        if let Some(pos) = v.iter().position(|&c| c == ci) {
                            v[pos] = j;
                        }
                    }
                    swaps_applied += 1;
                    break;
                }
            }
        }

        moved += swaps_applied;
        eprintln!(
            "    swap_moves: applied={} attempted={}",
            swaps_applied, swaps_attempted,
        );
    }

    if want_perf {
        eprintln!(
            "    bb: moved={} total_evals={} cells_with_ties={}",
            moved, total_evals, total_ties,
        );
    }

    moved
}

/// Sequential DCD sweep with bisection search and live dist_cache refresh.
///
/// Cells are processed in topological order (drivers before sinks). For each
/// cell we bisect on x, then on y, accepting only strict energy decreases.
/// After committing, nets where this cell is the driver have their Dial soft
/// costs recomputed so the next cell evaluates against the live field. Pipe
/// usage / R_eff stay frozen within the sweep; the outer loop refreshes them
/// between sweeps.
pub(super) fn place_dcd_sweep_sequential_bisection(
    inputs: &SweepInputs<'_>,
    state: SweepState<'_>,
    dist_cache: &mut DistCache,
    ws_pool: &WorkspacePool,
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
    let mut ws = ws_pool.checkout();
    let mut moved = 0usize;
    let max_iters = cfg.dcd_iters_per_cell.max(1);
    let want_perf = crate::env::flag("EISENJOCH_OT_SEQ_PERF");
    let mut t_search_ns: u128 = 0;
    let mut t_refresh_ns: u128 = 0;
    let mut n_refreshes: usize = 0;
    let mut n_driver_moves: usize = 0;

    let topo_order = cell_net_map
        .topo_order
        .as_ref()
        .expect("sequential bisection needs the topological order");
    for &ci in topo_order {
        let cell_nets = &cell_net_map.map[ci];
        if cell_nets.is_empty() {
            continue;
        }

        let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
        let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
        let model = NetCostModel {
            net_infos,
            dist_cache,
            network,
            cfg,
        };
        let cur_cost = evaluate_cell_at(ci, old_gx, old_gy, cell_nets, &model, validity);
        let _ = max_iters;

        let t0 = std::time::Instant::now();
        let (new_gx, new_gy, _best_cost, _np, _ni, _im) =
            bisect_2d(ci, cell_nets, &model, validity, old_gx, old_gy, cur_cost);
        if want_perf {
            t_search_ns += t0.elapsed().as_nanos();
        }

        if new_gx == old_gx && new_gy == old_gy {
            continue;
        }
        if !mux_tracker.try_commit(ci, old_gx, old_gy, new_gx, new_gy) {
            continue;
        }

        // Commit: update position, pin nodes.
        cell_x[ci] = network.net_to_tile(new_gx as f64);
        cell_y[ci] = network.net_to_tile(new_gy as f64);
        let new_node = coord_to_node(network, new_gx, new_gy);
        for &(net_idx, pin_idx) in cell_nets {
            net_infos[net_idx].pins[pin_idx].node = new_node;
        }

        // Region-aware refresh: only rebuild dist_cache when the cell crosses
        // a coarse region boundary. Within-region moves leave the resistance
        // field's apparent cost approximately unchanged, so we can defer the
        // path refresh to the between-sweep solve.
        let r = cfg.bisect_refresh_region.max(1);
        let crossed_region = (old_gx / r) != (new_gx / r) || (old_gy / r) != (new_gy / r);
        let t1 = std::time::Instant::now();
        let mut driver_count = 0usize;
        if crossed_region {
            for &(net_idx, pin_idx) in cell_nets {
                if net_infos[net_idx].pins[pin_idx].is_driver {
                    refresh_net_dist_cache(
                        net_idx,
                        &net_infos[net_idx],
                        dist_cache,
                        network,
                        cfg,
                        &mut ws,
                    );
                    driver_count += 1;
                }
            }
        }
        if want_perf {
            t_refresh_ns += t1.elapsed().as_nanos();
            n_refreshes += driver_count;
            if driver_count > 0 {
                n_driver_moves += 1;
            }
        }

        if diag.enabled {
            diag.record_move(MoveRecord {
                old_gx,
                old_gy,
                new_gx,
                new_gy,
            });
        }
        moved += 1;
    }

    if want_perf {
        eprintln!(
            "    seq_perf: search={:.1}ms refresh={:.1}ms n_refresh={} driver_moves={} total_moves={}",
            t_search_ns as f64 / 1e6,
            t_refresh_ns as f64 / 1e6,
            n_refreshes,
            n_driver_moves,
            moved,
        );
    }

    moved
}
