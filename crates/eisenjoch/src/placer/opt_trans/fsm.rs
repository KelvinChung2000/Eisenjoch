//! Discrete Fast Sweeping Method for shortest-path labels on the pipe graph;
//! produces the same `dist_int` and `path_weight` as
//! `path_solver::dijkstra_and_forward`. Long-range pipes are relaxed between
//! sweep rounds.

use super::network::{PipeNetwork, DIST_SCALE};
use super::path_solver::{link_likelihood_from_ints, PathSolverWorkspace};

/// Cap on sweep rounds against pathological loops; FSM normally converges in a few.
const MAX_SWEEP_ROUNDS: usize = 8;

pub(crate) fn fsm_dist_and_forward(
    network: &PipeNetwork,
    source_node: usize,
    ws: &mut PathSolverWorkspace,
    use_corridor: bool,
) -> usize {
    let inv_scale = 1.0 / DIST_SCALE;

    ws.dist_int[source_node] = 0;

    let mut relax_count = 0usize;
    let mut max_d: u32 = 0;

    for _round in 0..MAX_SWEEP_ROUNDS {
        let mut changed = false;

        for dir in 0..4u8 {
            let x_fwd = dir & 1 == 0;
            let y_fwd = dir & 2 == 0;
            let (count, max_after) = if use_corridor {
                sparse_sweep(network, ws, x_fwd, y_fwd, max_d)
            } else {
                full_sweep(network, ws, x_fwd, y_fwd, max_d)
            };
            relax_count += count;
            max_d = max_after;
            if count > 0 {
                changed = true;
            }
        }

        let (count, max_after) = long_pipe_relax(network, ws, use_corridor, max_d);
        relax_count += count;
        max_d = max_after;
        if count > 0 {
            changed = true;
        }

        if !changed {
            break;
        }
    }

    collect_settle_order(network, ws, use_corridor);

    // Accumulate `path_weight` from every upstream-settled neighbour, as
    // `dijkstra_and_forward` does.
    ws.path_weight[source_node] = 1.0;
    ws.dist[source_node] = 0.0;
    let adj = &network.flat_adjacency;
    let adj_neighbors = adj.neighbors.as_slice();
    let adj_pipe_idx = adj.pipe_idx.as_slice();
    let adj_offsets = adj.offsets.as_slice();
    for &node in ws.settle_order.iter() {
        let cur_int = ws.dist_int[node];
        ws.dist[node] = (cur_int as f64) * inv_scale;
        if node == source_node {
            continue;
        }
        let mut acc = 0.0f64;
        let edge_start = adj_offsets[node] as usize;
        let edge_end = adj_offsets[node + 1] as usize;
        for e in edge_start..edge_end {
            let neighbour = adj_neighbors[e] as usize;
            if use_corridor && !ws.in_corridor[neighbour] {
                continue;
            }
            let up_int = ws.dist_int[neighbour];
            if up_int >= cur_int {
                continue;
            }
            let up_weight = ws.path_weight[neighbour];
            if up_weight <= 0.0 || !up_weight.is_finite() {
                continue;
            }
            let pipe_idx = adj_pipe_idx[e] as usize;
            let cost_int = network.pipe_cost_int(pipe_idx);
            let likelihood = link_likelihood_from_ints(up_int, cur_int, cost_int);
            if likelihood > 0.0 && likelihood.is_finite() {
                acc += up_weight * likelihood;
            }
        }
        ws.path_weight[node] = acc;
    }

    relax_count
}

/// `corridor_marked` is in (y asc, x asc) order; each sweep direction picks a
/// visit order over it. A tile relaxes from its two sweep-predecessor
/// neighbours; the complementary sweeps cover the other two.
fn sparse_sweep(
    network: &PipeNetwork,
    ws: &mut PathSolverWorkspace,
    x_fwd: bool,
    y_fwd: bool,
    mut max_d: u32,
) -> (usize, u32) {
    let marked = &ws.corridor_marked;
    let width = network.width as usize;

    let mut count = 0usize;

    match (x_fwd, y_fwd) {
        (true, true) => {
            let nodes: Vec<usize> = marked.clone();
            for node in nodes {
                let (did_relax, new_dist) = relax_tile(network, ws, node, x_fwd, y_fwd, width);
                if did_relax {
                    count += 1;
                    if new_dist > max_d {
                        max_d = new_dist;
                    }
                }
            }
        }
        (false, false) => {
            let nodes: Vec<usize> = marked.iter().rev().copied().collect();
            for node in nodes {
                let (did_relax, new_dist) = relax_tile(network, ws, node, x_fwd, y_fwd, width);
                if did_relax {
                    count += 1;
                    if new_dist > max_d {
                        max_d = new_dist;
                    }
                }
            }
        }
        (false, true) => {
            let nodes = per_row_reversed(marked, width);
            for node in nodes {
                let (did_relax, new_dist) = relax_tile(network, ws, node, x_fwd, y_fwd, width);
                if did_relax {
                    count += 1;
                    if new_dist > max_d {
                        max_d = new_dist;
                    }
                }
            }
        }
        (true, false) => {
            let nodes = rows_reversed(marked, width);
            for node in nodes {
                let (did_relax, new_dist) = relax_tile(network, ws, node, x_fwd, y_fwd, width);
                if did_relax {
                    count += 1;
                    if new_dist > max_d {
                        max_d = new_dist;
                    }
                }
            }
        }
    }

    (count, max_d)
}

/// Rows ascending, x descending within each row (SE→NW).
fn per_row_reversed(marked: &[usize], width: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(marked.len());
    let mut i = 0;
    while i < marked.len() {
        let y = marked[i] / width;
        let start = i;
        while i < marked.len() && marked[i] / width == y {
            i += 1;
        }
        for &node in marked[start..i].iter().rev() {
            out.push(node);
        }
    }
    out
}

/// Rows descending, x ascending within each row (NW→SE).
fn rows_reversed(marked: &[usize], width: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(marked.len());
    let mut row_starts: Vec<usize> = Vec::with_capacity(32);
    let mut i = 0;
    while i < marked.len() {
        row_starts.push(i);
        let y = marked[i] / width;
        while i < marked.len() && marked[i] / width == y {
            i += 1;
        }
    }
    row_starts.push(marked.len());
    for win in row_starts.windows(2).rev() {
        let (start, end) = (win[0], win[1]);
        for &node in &marked[start..end] {
            out.push(node);
        }
    }
    out
}

/// Returns `(did_relax, new_dist)`; `new_dist` is meaningful only when `did_relax`.
#[inline]
fn relax_tile(
    network: &PipeNetwork,
    ws: &mut PathSolverWorkspace,
    node: usize,
    x_fwd: bool,
    y_fwd: bool,
    width: usize,
) -> (bool, u32) {
    let y = node / width;
    let x = node - y * width;
    let tg = &network.tile_grid;
    let pipe_e: &[u32] = &tg.pipe_e;
    let pipe_s: &[u32] = &tg.pipe_s;

    let cur = ws.dist_int[node];
    let mut new_d = cur;

    // West predecessor: pipe_e[y, x-1] carries (x-1, y) → (x, y).
    if x_fwd && x > 0 {
        let slot = node - 1;
        let pipe = pipe_e[slot];
        if pipe != u32::MAX {
            let up = ws.dist_int[slot];
            if up != u32::MAX {
                let cand = up.saturating_add(network.pipe_cost_int(pipe as usize));
                if cand < new_d {
                    new_d = cand;
                }
            }
        }
    }
    if !x_fwd && x + 1 < width {
        let slot = node;
        let pipe = pipe_e[slot];
        if pipe != u32::MAX {
            let up = ws.dist_int[slot + 1];
            if up != u32::MAX {
                let cand = up.saturating_add(network.pipe_cost_int(pipe as usize));
                if cand < new_d {
                    new_d = cand;
                }
            }
        }
    }
    if y_fwd && y > 0 {
        let slot = node - width;
        let pipe = pipe_s[slot];
        if pipe != u32::MAX {
            let up = ws.dist_int[slot];
            if up != u32::MAX {
                let cand = up.saturating_add(network.pipe_cost_int(pipe as usize));
                if cand < new_d {
                    new_d = cand;
                }
            }
        }
    }
    if !y_fwd && y + 1 < network.height as usize {
        let slot = node;
        let pipe = pipe_s[slot];
        if pipe != u32::MAX {
            let up = ws.dist_int[slot + width];
            if up != u32::MAX {
                let cand = up.saturating_add(network.pipe_cost_int(pipe as usize));
                if cand < new_d {
                    new_d = cand;
                }
            }
        }
    }

    if new_d < cur {
        ws.dist_int[node] = new_d;
        (true, new_d)
    } else {
        (false, cur)
    }
}

fn full_sweep(
    network: &PipeNetwork,
    ws: &mut PathSolverWorkspace,
    x_fwd: bool,
    y_fwd: bool,
    mut max_d: u32,
) -> (usize, u32) {
    let w = network.width;
    let h = network.height;
    let width = w as usize;
    let mut count = 0usize;

    for yi in 0..h {
        let y = if y_fwd { yi } else { h - 1 - yi };
        let row_base = (y * w) as usize;
        for xi in 0..w {
            let x = if x_fwd { xi } else { w - 1 - xi };
            let node = row_base + x as usize;
            let (did_relax, new_dist) = relax_tile(network, ws, node, x_fwd, y_fwd, width);
            if did_relax {
                count += 1;
                if new_dist > max_d {
                    max_d = new_dist;
                }
            }
        }
    }

    (count, max_d)
}

/// With a corridor, only the pre-filtered `corridor_long_pipes`.
fn long_pipe_relax(
    network: &PipeNetwork,
    ws: &mut PathSolverWorkspace,
    use_corridor: bool,
    mut max_d: u32,
) -> (usize, u32) {
    let pipes = &network.pipes;
    let mut count = 0usize;

    let pipe_iter: &[u32] = if use_corridor {
        &ws.corridor_long_pipes
    } else {
        &network.tile_grid.long_pipes
    };

    for &pipe_idx in pipe_iter {
        let pipe = &pipes[pipe_idx as usize];
        let cost = network.pipe_cost_int(pipe_idx as usize);
        let from = pipe.from as usize;
        let to = pipe.to as usize;
        let df = ws.dist_int[from];
        let dt = ws.dist_int[to];
        if df != u32::MAX {
            let cand = df.saturating_add(cost);
            if cand < dt {
                ws.dist_int[to] = cand;
                if cand > max_d {
                    max_d = cand;
                }
                count += 1;
            }
        }
        if dt != u32::MAX {
            let cand = dt.saturating_add(cost);
            if cand < ws.dist_int[from] {
                ws.dist_int[from] = cand;
                if cand > max_d {
                    max_d = cand;
                }
                count += 1;
            }
        }
    }

    (count, max_d)
}

/// Ties keep scan order. A stable sort, not per-distance buckets: labels pass
/// 10^7 under congestion, so buckets would cost a `Vec` header per distance unit.
fn collect_settle_order(network: &PipeNetwork, ws: &mut PathSolverWorkspace, use_corridor: bool) {
    let dist_int = &ws.dist_int;
    if use_corridor && !ws.corridor_marked.is_empty() {
        let reached = ws.corridor_marked.iter().copied();
        ws.settle_order
            .extend(reached.filter(|&n| dist_int[n] != u32::MAX));
    } else {
        let total = (network.width * network.height) as usize;
        ws.settle_order
            .extend((0..total).filter(|&n| dist_int[n] != u32::MAX));
    }
    ws.settle_order.sort_by_key(|&n| dist_int[n]);
}

#[cfg(test)]
mod tests {
    use super::super::network::{Direction, Node, Pipe, PipeNetwork, PipeType, TileGrid};
    use super::super::path_solver::{dijkstra_single_source_for_test, PathSolverWorkspace};
    use super::*;

    fn build_grid(
        w: i32,
        h: i32,
        span1_cost: f64,
        long_pipes: &[(i32, i32, i32, i32, f64)],
    ) -> PipeNetwork {
        let mut nodes = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                nodes.push(Node {
                    tile_x: x,
                    tile_y: y,
                    pressure: 0.0,
                });
            }
        }
        let mut pipes = Vec::new();
        let idx = |x: i32, y: i32| (y * w + x) as usize;

        for y in 0..h {
            for x in 0..w - 1 {
                pipes.push(Pipe {
                    from: idx(x, y) as u32,
                    to: idx(x + 1, y) as u32,
                    base_resistance: span1_cost,
                    capacity: 10.0,
                    net_count: 0.0,
                    eff_conductance: 1.0 / span1_cost,
                    pipe_type: PipeType::InterTile(Direction::East),
                });
            }
        }
        for y in 0..h - 1 {
            for x in 0..w {
                pipes.push(Pipe {
                    from: idx(x, y) as u32,
                    to: idx(x, y + 1) as u32,
                    base_resistance: span1_cost,
                    capacity: 10.0,
                    net_count: 0.0,
                    eff_conductance: 1.0 / span1_cost,
                    pipe_type: PipeType::InterTile(Direction::South),
                });
            }
        }
        for &(sx, sy, dx, dy, cost) in long_pipes {
            pipes.push(Pipe {
                from: idx(sx, sy) as u32,
                to: idx(sx + dx, sy + dy) as u32,
                base_resistance: cost,
                capacity: 10.0,
                net_count: 0.0,
                eff_conductance: 1.0 / cost,
                pipe_type: PipeType::LongRange { dx, dy },
            });
        }

        let pipe_costs: Vec<f64> = pipes
            .iter()
            .map(|p| 1.0 / p.eff_conductance.max(1e-12))
            .collect();
        let pipe_costs_int: Vec<u32> = pipe_costs
            .iter()
            .map(|&c| ((c * DIST_SCALE).round() as u32).max(1))
            .collect();
        let tile_grid = TileGrid::build(&pipes, &nodes, w, h);
        let flat_adjacency =
            crate::placer::opt_trans::network::FlatAdjacency::build(nodes.len(), &pipes);
        let tile_templates = std::sync::Arc::new(Vec::new());
        let n_node_entries = nodes.len();

        let mut net = PipeNetwork {
            nodes,
            pipes,
            pipe_costs,
            pipe_history: vec![0.0; pipe_costs_int.len()],
            pipe_costs_int,
            span_cost_table: crate::placer::opt_trans::tile_cache::SpanCostTable::disabled(),
            flat_adjacency,
            tile_templates,
            tile_grid,
            tile_type_by_node: vec![0; n_node_entries],
            width: w,
            height: h,
            x0: 0,
            y0: 0,
            zero_bel_tiles: 0,
            total_bels: (w * h) as usize,
            coarsen: 1,
        };
        net.refresh_flat_edge_costs();
        net
    }

    #[test]
    fn fsm_matches_dijkstra_on_uniform_grid() {
        let network = build_grid(8, 8, 1.0, &[]);
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        fsm_dist_and_forward(&network, 0, &mut ws, false);
        let dij = dijkstra_single_source_for_test(&network, 0);
        for n in 0..network.num_nodes() {
            assert_eq!(ws.dist_int[n], dij[n], "mismatch at node {}", n);
        }
    }

    #[test]
    fn fsm_matches_dijkstra_with_long_pipe() {
        let network = build_grid(6, 6, 1.0, &[(0, 0, 5, 5, 1.5)]);
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        fsm_dist_and_forward(&network, 0, &mut ws, false);
        let dij = dijkstra_single_source_for_test(&network, 0);
        for n in 0..network.num_nodes() {
            assert_eq!(ws.dist_int[n], dij[n], "mismatch at node {}", n);
        }
    }

    /// Settle ordering must cost only what was reached, not one bucket per
    /// distance unit of an absolute 10^7 label.
    #[test]
    fn settle_order_does_not_scale_with_distance() {
        let mut bytes = Vec::new();
        for cost in [100, 50_000_000] {
            let mut network = build_grid(5, 5, 1.0, &[]);
            let slot = (2 * 5 + 2) as usize;
            let pipe_idx = network.tile_grid.pipe_e[slot] as usize;
            network.pipe_costs_int[pipe_idx] = cost;
            network.refresh_flat_edge_costs();

            let mut ws = PathSolverWorkspace::new(network.num_nodes());
            fsm_dist_and_forward(&network, 0, &mut ws, false);
            let dij = dijkstra_single_source_for_test(&network, 0);
            let order: Vec<u32> = ws.settle_order.iter().map(|&n| ws.dist_int[n]).collect();
            assert!(
                order.windows(2).all(|w| w[0] <= w[1]),
                "not ascending: {order:?}"
            );
            assert_eq!(ws.settle_order.len(), network.num_nodes());
            for n in 0..network.num_nodes() {
                assert_eq!(ws.dist_int[n], dij[n], "mismatch at node {}", n);
            }
            bytes.push(ws.heap_bytes());
        }
        assert_eq!(bytes[0], bytes[1]);
    }

    #[test]
    fn fsm_matches_dijkstra_with_nonuniform_costs() {
        let mut network = build_grid(5, 5, 1.0, &[]);
        let slot = (2 * 5 + 2) as usize;
        let pipe_idx = network.tile_grid.pipe_e[slot] as usize;
        network.pipe_costs[pipe_idx] = 10.0;
        network.pipe_costs_int[pipe_idx] =
            ((network.pipe_costs[pipe_idx] * DIST_SCALE).round() as u32).max(1);

        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        fsm_dist_and_forward(&network, 0, &mut ws, false);
        let dij = dijkstra_single_source_for_test(&network, 0);
        for n in 0..network.num_nodes() {
            assert_eq!(ws.dist_int[n], dij[n], "mismatch at node {}", n);
        }
    }
}
