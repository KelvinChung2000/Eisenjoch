//! Alternative sweep orders: median, colored Gauss-Seidel, and Jacobi with
//! bisection.

use super::dist_cache::{DistCache, NetInfo};
use super::evaluate::{evaluate_cell_at, NetCostModel};
use super::net_info::{coord_to_node, CellNetMap};
use super::sweep::{bisect_2d, refresh_dist_row, SweepInputs, SweepState};
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::diag::{DiagCtx, MoveRecord};
use crate::placer::opt_trans::legality::{CellValidityMask, MuxSlotTracker};
use crate::placer::opt_trans::network::PipeNetwork;
use crate::placer::opt_trans::path_solver::WorkspacePool;
use rayon::prelude::*;

/// DIAGNOSTIC (EISENJOCH_OT_COLOR_DIAG=1): measure the cell net-adjacency coloring
/// that colored Gauss-Seidel would use, then exit. High-fanout nets form huge
/// cliques that blow up the chromatic number, so nets with more than
/// `EISENJOCH_OT_COLOR_FANOUT` (default 16) movable cells are excluded from the
/// conflict graph. If the resulting color count C is small (tens), colored-GS is
/// viable (C incremental refreshes per sweep); if large, a spatial decomposition
/// is needed instead.
/// Greedy net-adjacency coloring of cells for colored Gauss-Seidel. Two cells
/// receive distinct colors iff they share a net with at most `fanout_threshold`
/// movable cells. High-fanout nets (clocks) are EXCLUDED from the conflict graph
/// — they form huge cliques that would explode the color count; same-color cells
/// may share a high-fanout net and update with mild staleness, which is
/// acceptable since their per-pin pull is small and averaged.
pub(super) struct CellColoring {
    /// Per-cell color id in `0..num_colors`. Cells with no low-fanout net still
    /// get a valid color (0) — they are trivially independent.
    colors: Vec<u32>,
    pub(super) num_colors: u32,
    n_low_fanout_nets: usize,
    pub(super) n_high_fanout_excluded: usize,
    max_degree: u32,
}

pub(super) fn build_cell_coloring(
    net_infos: &[NetInfo],
    cell_net_map: &CellNetMap,
    n: usize,
    fanout_threshold: usize,
) -> CellColoring {
    let n_nets = net_infos.len();
    let mut net_cells: Vec<Vec<usize>> = vec![Vec::new(); n_nets];
    for (ni, info) in net_infos.iter().enumerate() {
        for pin in &info.pins {
            if let Some(ci) = pin.cell_idx {
                if !pin.is_fixed && ci < n {
                    net_cells[ni].push(ci);
                }
            }
        }
    }
    let mut n_high = 0usize;
    let mut n_low = 0usize;
    for cells in net_cells.iter_mut() {
        if cells.len() > fanout_threshold {
            cells.clear(); // exclude high-fanout net from the conflict graph
            n_high += 1;
        } else if cells.len() >= 2 {
            n_low += 1;
        }
    }

    // Approx degree = sum over low-fanout nets of (net_size - 1). Used only to
    // order cells largest-first (Welsh-Powell) for a tighter color count.
    let mut degree: Vec<u32> = vec![0; n];
    for cells in net_cells.iter() {
        let k = cells.len();
        if k >= 2 {
            for &ci in cells {
                degree[ci] += (k - 1) as u32;
            }
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by(|&a, &b| degree[b].cmp(&degree[a]));

    // Greedy coloring with a stamp-based forbidden set (no per-cell allocation).
    let mut colors: Vec<u32> = vec![u32::MAX; n];
    let mut stamp: Vec<u32> = vec![0u32; 1];
    let mut cur_stamp = 0u32;
    let mut num_colors = 0u32;
    for &c in &order {
        cur_stamp += 1;
        for &(ni, _) in &cell_net_map.map[c] {
            for &other in &net_cells[ni] {
                if other == c {
                    continue;
                }
                let col = colors[other];
                if col != u32::MAX {
                    let cu = col as usize;
                    if cu >= stamp.len() {
                        stamp.resize(cu + 1, 0);
                    }
                    stamp[cu] = cur_stamp;
                }
            }
        }
        let mut chosen = 0u32;
        while (chosen as usize) < stamp.len() && stamp[chosen as usize] == cur_stamp {
            chosen += 1;
        }
        colors[c] = chosen;
        if chosen + 1 > num_colors {
            num_colors = chosen + 1;
        }
    }
    // Cells touched by no low-fanout net never entered the loop body's forbidden
    // path but still got a color (the loop colors every cell). num_colors >= 1
    // whenever n > 0.
    if num_colors == 0 {
        num_colors = 1;
    }

    CellColoring {
        colors,
        num_colors,
        n_low_fanout_nets: n_low,
        n_high_fanout_excluded: n_high,
        max_degree: degree.iter().copied().max().unwrap_or(0),
    }
}

/// DIAGNOSTIC (EISENJOCH_OT_COLOR_DIAG=1): print the coloring stats and exit.
pub(super) fn measure_cell_coloring(net_infos: &[NetInfo], cell_net_map: &CellNetMap, n: usize) {
    let threshold = crate::env::var::<usize>("EISENJOCH_OT_COLOR_FANOUT").unwrap_or(16);
    let col = build_cell_coloring(net_infos, cell_net_map, n, threshold);
    let mut sizes: Vec<usize> = vec![0; col.num_colors as usize];
    for &c in &col.colors {
        if c != u32::MAX {
            sizes[c as usize] += 1;
        }
    }
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    let top: Vec<usize> = sizes.iter().take(8).copied().collect();
    eprintln!(
        "  COLOR_DIAG: cells={} fanout_threshold={} nets_total={} low_fanout_nets={} high_fanout_excluded={} => C={} max_degree={} top_color_sizes={:?}",
        n, threshold, net_infos.len(), col.n_low_fanout_nets, col.n_high_fanout_excluded, col.num_colors, col.max_degree, top,
    );
    eprintln!(
        "  COLOR_DIAG: colored-GS would need ~C={} incremental refreshes/sweep; viable if C is small (tens). Exiting.",
        col.num_colors,
    );
    std::process::exit(0);
}

/// DIAGNOSTIC sweep: move each cell to its true-HPWL optimum (the median of its
/// connected nets' other-pin bbox bounds) against frozen positions, then commit
/// with the capacity gate. Bypasses the dist_cache/Dijkstra star objective
/// entirely. Compare its HPWL trajectory against the star sweeps: if median wins
/// big, objective fidelity is the cap; if it ties, the convergence/local-CD
/// paradigm is the cap.
pub(super) fn place_dcd_sweep_median(inputs: &SweepInputs<'_>, state: SweepState<'_>) -> usize {
    let SweepInputs {
        cell_net_map,
        network,
        validity,
        mux_tracker,
        ..
    } = *inputs;
    let SweepState {
        net_infos,
        cell_x,
        cell_y,
        diag,
    } = state;
    let n = cell_x.len();
    let width = network.width as usize;

    // Phase 1: parallel — each cell computes its median target against frozen
    // positions. The cell's HPWL contribution is piecewise-linear convex in x
    // (and y); the minimizer is the median of the per-net {lo, hi} breakpoints.
    let best: Vec<(i32, i32)> = (0..n)
        .into_par_iter()
        .map(|ci| {
            let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
            let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
            let cell_nets = &cell_net_map.map[ci];
            if cell_nets.is_empty() {
                return (old_gx, old_gy);
            }
            let mut xs: Vec<f32> = Vec::with_capacity(cell_nets.len() * 2);
            let mut ys: Vec<f32> = Vec::with_capacity(cell_nets.len() * 2);
            for &(net_idx, pin_idx) in cell_nets {
                let pins = &net_infos[net_idx].pins;
                let mut lo_x = f32::INFINITY;
                let mut hi_x = f32::NEG_INFINITY;
                let mut lo_y = f32::INFINITY;
                let mut hi_y = f32::NEG_INFINITY;
                let mut any = false;
                for (pi, pin) in pins.iter().enumerate() {
                    if pi == pin_idx {
                        continue;
                    }
                    let nx = (pin.node % width) as f32;
                    let ny = (pin.node / width) as f32;
                    lo_x = lo_x.min(nx);
                    hi_x = hi_x.max(nx);
                    lo_y = lo_y.min(ny);
                    hi_y = hi_y.max(ny);
                    any = true;
                }
                if any {
                    xs.push(lo_x);
                    xs.push(hi_x);
                    ys.push(lo_y);
                    ys.push(hi_y);
                }
            }
            if xs.is_empty() {
                return (old_gx, old_gy);
            }
            xs.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
            ys.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
            let tx = xs[xs.len() / 2].round() as i32;
            let ty = ys[ys.len() / 2].round() as i32;
            if validity.is_valid(ci, tx, ty) {
                (tx, ty)
            } else {
                (old_gx, old_gy)
            }
        })
        .collect();

    // Phase 2: serial commit with capacity gate (no dist_cache refresh — the
    // median objective never reads it).
    let mut moved = 0usize;
    for (ci, &(new_gx, new_gy)) in best.iter().enumerate() {
        let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
        let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
        if new_gx == old_gx && new_gy == old_gy {
            continue;
        }
        if !mux_tracker.try_commit(ci, old_gx, old_gy, new_gx, new_gy) {
            continue;
        }
        cell_x[ci] = network.net_to_tile(new_gx as f64);
        cell_y[ci] = network.net_to_tile(new_gy as f64);
        let new_node = coord_to_node(network, new_gx, new_gy);
        for &(net_idx, pin_idx) in &cell_net_map.map[ci] {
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
    moved
}

/// Colored Gauss-Seidel sweep (v1, sequential incremental refresh).
///
/// Cells are greedy-colored by net-adjacency (high-fanout nets excluded). Colors
/// are processed in sequence; within a color all cells argmin in PARALLEL via
/// bisection against the CURRENT dist_cache, which already reflects earlier
/// colors' moves this sweep (the Gauss-Seidel freshness that damped Jacobi
/// lacks). After committing a color, only the touched nets' dist_cache rows are
/// refreshed before the next color. The objective and spreading are unchanged
/// (existing star/corridor + BPR; no density). The v1 per-color refresh is
/// SEQUENTIAL (safe Rust) — fine for small designs (sv3) to validate the
/// fresh-field hypothesis; parallelizing it (for FPGA01 scale) is a follow-up.
#[allow(clippy::too_many_arguments)]
pub(super) fn place_dcd_sweep_colored_gs(
    net_infos: &mut [NetInfo],
    cell_net_map: &CellNetMap,
    dist_cache: &mut DistCache,
    coloring: &CellColoring,
    cell_x: &mut [f64],
    cell_y: &mut [f64],
    network: &PipeNetwork,
    cfg: &OptTransPlacerCfg,
    validity: &CellValidityMask,
    mux_tracker: &MuxSlotTracker,
    diag: &mut DiagCtx,
    ws_pool: &WorkspacePool,
) -> usize {
    let n = cell_x.len();
    // Per-sweep displacement cap (damping): limit each cell's move to within
    // `move_cap` tiles of its current position. Counteracts the over-compaction
    // cascade caused by the half-fresh field (fresh distances, stale congestion):
    // small per-sweep steps let the outer congestion refresh keep pace. Default
    // = unlimited (i32::MAX) so behaviour is unchanged unless EISENJOCH_OT_COLOR_MOVE_CAP
    // is set.
    let move_cap = crate::env::var::<i32>("EISENJOCH_OT_COLOR_MOVE_CAP").unwrap_or(i32::MAX);

    let mut by_color: Vec<Vec<usize>> = vec![Vec::new(); coloring.num_colors as usize];
    for (ci, &color) in coloring.colors[..n].iter().enumerate() {
        let c = color as usize;
        if c < by_color.len() {
            by_color[c].push(ci);
        }
    }

    let mut moved = 0usize;

    for color_cells in &by_color {
        if color_cells.is_empty() {
            continue;
        }
        // Phase 1: parallel argmin against the CURRENT (fresh) dist_cache.
        let best: Vec<(usize, i32, i32)> = {
            let model = NetCostModel {
                net_infos,
                dist_cache,
                network,
                cfg,
            };
            let cx: &[f64] = cell_x;
            let cy: &[f64] = cell_y;
            color_cells
                .par_iter()
                .map(|&ci| {
                    let cell_nets = &cell_net_map.map[ci];
                    let ogx = network.tile_to_net(cx[ci]).round() as i32;
                    let ogy = network.tile_to_net(cy[ci]).round() as i32;
                    if cell_nets.is_empty() {
                        return (ci, ogx, ogy);
                    }
                    let cur = evaluate_cell_at(ci, ogx, ogy, cell_nets, &model, validity);
                    let (bx, by, _bc, _a, _b, _c) =
                        bisect_2d(ci, cell_nets, &model, validity, ogx, ogy, cur);
                    if move_cap != i32::MAX {
                        let cbx = bx.clamp(ogx - move_cap, ogx + move_cap);
                        let cby = by.clamp(ogy - move_cap, ogy + move_cap);
                        if (cbx, cby) != (bx, by) && !validity.is_valid(ci, cbx, cby) {
                            return (ci, ogx, ogy); // capped target invalid -> hold
                        }
                        return (ci, cbx, cby);
                    }
                    (ci, bx, by)
                })
                .collect()
        };

        // Phase 2: serial commit (capacity gate) + collect touched nets.
        let mut touched: Vec<usize> = Vec::new();
        for (ci, ngx, ngy) in best {
            let ogx = network.tile_to_net(cell_x[ci]).round() as i32;
            let ogy = network.tile_to_net(cell_y[ci]).round() as i32;
            if ngx == ogx && ngy == ogy {
                continue;
            }
            if !mux_tracker.try_commit(ci, ogx, ogy, ngx, ngy) {
                continue;
            }
            cell_x[ci] = network.net_to_tile(ngx as f64);
            cell_y[ci] = network.net_to_tile(ngy as f64);
            let new_node = coord_to_node(network, ngx, ngy);
            for &(net_idx, pin_idx) in &cell_net_map.map[ci] {
                net_infos[net_idx].pins[pin_idx].node = new_node;
                touched.push(net_idx);
            }
            if diag.enabled {
                diag.record_move(MoveRecord {
                    old_gx: ogx,
                    old_gy: ogy,
                    new_gx: ngx,
                    new_gy: ngy,
                });
            }
            moved += 1;
        }

        // Phase 3: incremental refresh of only the touched nets so the next color
        // sees the fresh field. Parallel over DISJOINT dist_cache rows — safe (no
        // unsafe): each row is independent and gets a pooled workspace via
        // for_each_init, so a colour costs no workspace allocation.
        touched.sort_unstable();
        touched.dedup();
        let mut touched_mask = vec![false; net_infos.len()];
        for &net_idx in &touched {
            touched_mask[net_idx] = true;
        }
        let ni: &[NetInfo] = net_infos;
        dist_cache.rows.par_iter_mut().enumerate().for_each_init(
            || ws_pool.checkout(),
            |tls, (net_idx, row)| {
                if touched_mask[net_idx] {
                    refresh_dist_row(row, &ni[net_idx], network, tls);
                }
            },
        );
    }
    moved
}

/// Jacobi DCD sweep using parallel 2D bisection.
///
/// Mirrors `place_dcd_sweep` (Jacobi + fullscan) but swaps the per-cell
/// search to `bisect_2d`, which costs ~112 evals/cell vs fullscan's 16k.
/// The whole sweep evaluates against a frozen `dist_cache` snapshot — no
/// in-sweep refresh. The outer loop updates the field between sweeps.
pub(super) fn place_dcd_sweep_jacobi_bisection(
    inputs: &SweepInputs<'_>,
    state: SweepState<'_>,
    dist_cache: &DistCache,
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

    // Phase 1: parallel evaluation. Each cell finds its best position against
    // the frozen dist_cache. No commits, no shared mutation.
    let model = NetCostModel {
        net_infos,
        dist_cache,
        network,
        cfg,
    };
    let best: Vec<(i32, i32)> = (0..n)
        .into_par_iter()
        .map(|ci| {
            let cell_nets = &cell_net_map.map[ci];
            if cell_nets.is_empty() {
                let gx = network.tile_to_net(cell_x[ci]).round() as i32;
                let gy = network.tile_to_net(cell_y[ci]).round() as i32;
                return (gx, gy);
            }
            let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
            let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
            let cur_cost = evaluate_cell_at(ci, old_gx, old_gy, cell_nets, &model, validity);
            let (bx, by, _bc, _np, _ni, _im) =
                bisect_2d(ci, cell_nets, &model, validity, old_gx, old_gy, cur_cost);
            (bx, by)
        })
        .collect();

    // Phase 2: serial commit (positions only — no dist_cache refresh).
    let mut moved = 0usize;
    for (ci, &(new_gx, new_gy)) in best.iter().enumerate() {
        let old_gx = network.tile_to_net(cell_x[ci]).round() as i32;
        let old_gy = network.tile_to_net(cell_y[ci]).round() as i32;
        if new_gx == old_gx && new_gy == old_gy {
            continue;
        }
        if !mux_tracker.try_commit(ci, old_gx, old_gy, new_gx, new_gy) {
            continue;
        }
        cell_x[ci] = network.net_to_tile(new_gx as f64);
        cell_y[ci] = network.net_to_tile(new_gy as f64);
        let new_node = coord_to_node(network, new_gx, new_gy);
        for &(net_idx, pin_idx) in &cell_net_map.map[ci] {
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
    moved
}
