//! Discrete Fast Sweeping Method for shortest-path labels on the pipe graph;
//! produces the same `dist_int` and `path_weight` as the Dijkstra solver.
//! Long-range pipes are relaxed between sweep rounds.

use super::network::{PipeNetwork, DIST_SCALE};
use super::path_solver::{link_likelihood_from_ints, PathSolverWorkspace};

/// Cap on sweep rounds against pathological loops; FSM normally converges in a few.
const MAX_SWEEP_ROUNDS: usize = 8;

#[derive(Clone, Copy)]
struct SweepDirection {
    x_forward: bool,
    y_forward: bool,
}

/// Labels every corridor node from `source` and returns the relaxation count.
pub(super) fn fsm_dist_and_forward(
    network: &PipeNetwork,
    source: usize,
    ws: &mut PathSolverWorkspace,
) -> usize {
    let width = network.width as usize;
    let sweeps = [(true, true), (false, true), (true, false), (false, false)].map(
        |(x_forward, y_forward)| {
            let direction = SweepDirection {
                x_forward,
                y_forward,
            };
            (
                direction,
                visit_order(&ws.corridor_marked, width, direction),
            )
        },
    );
    ws.dist_int[source] = 0;
    let mut relax_count = 0usize;
    for _ in 0..MAX_SWEEP_ROUNDS {
        let mut relaxed = 0usize;
        for (direction, nodes) in &sweeps {
            for &node in nodes {
                relaxed += usize::from(relax_tile(network, &mut ws.dist_int, node, *direction));
            }
        }
        relaxed += relax_long_pipes(network, ws);
        relax_count += relaxed;
        if relaxed == 0 {
            break;
        }
    }
    collect_settle_order(ws);
    accumulate_path_weights(network, source, ws);
    relax_count
}

/// Corridor nodes, given in (y asc, x asc) order, in the order one sweep visits them.
fn visit_order(marked: &[usize], width: usize, direction: SweepDirection) -> Vec<usize> {
    let mut rows: Vec<&[usize]> = marked.chunk_by(|a, b| a / width == b / width).collect();
    if !direction.y_forward {
        rows.reverse();
    }
    let mut order = Vec::with_capacity(marked.len());
    for row in rows {
        if direction.x_forward {
            order.extend_from_slice(row);
        } else {
            order.extend(row.iter().rev());
        }
    }
    order
}

/// Relaxes `node` from its two sweep-predecessor neighbours; the complementary
/// sweeps cover the other two. Returns whether the label dropped.
#[inline]
fn relax_tile(
    network: &PipeNetwork,
    dist_int: &mut [u32],
    node: usize,
    direction: SweepDirection,
) -> bool {
    let width = network.width as usize;
    let x = node % width;
    let grid = &network.tile_grid;
    let along_x = if direction.x_forward {
        (x > 0).then(|| (node - 1, grid.east(node - 1)))
    } else {
        (x + 1 < width).then(|| (node + 1, grid.east(node)))
    };
    let along_y = if direction.y_forward {
        (node >= width).then(|| (node - width, grid.south(node - width)))
    } else {
        (node + width < dist_int.len()).then(|| (node + width, grid.south(node)))
    };
    let mut best = dist_int[node];
    for (predecessor, pipe) in [along_x, along_y].into_iter().flatten() {
        if let Some(pipe_idx) = pipe {
            best = best.min(dist_int[predecessor].saturating_add(network.pipe_cost_int(pipe_idx)));
        }
    }
    let dropped = best < dist_int[node];
    dist_int[node] = best;
    dropped
}

fn relax_long_pipes(network: &PipeNetwork, ws: &mut PathSolverWorkspace) -> usize {
    let mut relaxed = 0usize;
    for &pipe_idx in &ws.corridor_long_pipes {
        let pipe = &network.pipes[pipe_idx as usize];
        let cost = network.pipe_cost_int(pipe_idx as usize);
        let ends = [pipe.from as usize, pipe.to as usize];
        let labels = ends.map(|node| ws.dist_int[node]);
        for (label, other) in [(labels[0], ends[1]), (labels[1], ends[0])] {
            let candidate = label.saturating_add(cost);
            if candidate < ws.dist_int[other] {
                ws.dist_int[other] = candidate;
                relaxed += 1;
            }
        }
    }
    relaxed
}

/// Ties keep scan order. A stable sort, not per-distance buckets: labels pass
/// 10^7 under congestion, so buckets would cost a `Vec` header per distance unit.
fn collect_settle_order(ws: &mut PathSolverWorkspace) {
    let dist_int = &ws.dist_int;
    let reached = ws.corridor_marked.iter().copied();
    ws.settle_order
        .extend(reached.filter(|&node| dist_int[node] != u32::MAX));
    ws.settle_order.sort_by_key(|&node| dist_int[node]);
}

/// The Dial forward pass over every upstream-settled neighbour.
fn accumulate_path_weights(network: &PipeNetwork, source: usize, ws: &mut PathSolverWorkspace) {
    let adj = &network.flat_adjacency;
    for &node in &ws.settle_order {
        let label = ws.dist_int[node];
        ws.dist[node] = f64::from(label) * (1.0 / DIST_SCALE);
        if node == source {
            ws.path_weight[node] = 1.0;
            continue;
        }
        let mut weight = 0.0f64;
        for e in adj.range(node) {
            let upstream = adj.neighbors[e] as usize;
            let upstream_label = ws.dist_int[upstream];
            let upstream_weight = ws.path_weight[upstream];
            if ws.in_corridor[upstream]
                && upstream_label < label
                && upstream_weight > 0.0
                && upstream_weight.is_finite()
            {
                weight += upstream_weight
                    * link_likelihood_from_ints(upstream_label, label, adj.cost_int[e]);
            }
        }
        ws.path_weight[node] = weight;
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::PathSolverCfg;
    use super::super::path_solver::{dijkstra_single_source, mark_corridor};
    use super::*;
    use rstest::rstest;

    /// Sweeps from node 0 with the far corner as the only sink, so the corridor
    /// covers the whole grid, and checks every label against Dijkstra.
    fn sweep_and_compare(network: &PipeNetwork) -> PathSolverWorkspace {
        let n_nodes = network.num_nodes();
        let mut ws = PathSolverWorkspace::new(n_nodes);
        let cfg = PathSolverCfg {
            fast_sweeping: true,
            ..PathSolverCfg::default()
        };
        assert!(mark_corridor(
            network,
            0,
            &[(n_nodes - 1, 1.0)],
            &cfg,
            &mut ws
        ));
        assert_eq!(ws.corridor_marked.len(), n_nodes);
        fsm_dist_and_forward(network, 0, &mut ws);
        let reference = dijkstra_single_source(network, 0, |pipe_idx| {
            f64::from(network.pipe_cost_int(pipe_idx))
        });
        for (node, &expected) in reference.iter().enumerate() {
            assert_eq!(
                f64::from(ws.dist_int[node]),
                expected,
                "mismatch at node {node}"
            );
        }
        ws
    }

    #[test]
    fn fsm_matches_dijkstra_on_uniform_grid() {
        sweep_and_compare(&PipeNetwork::uniform_grid(8, 8, 1.0));
    }

    #[test]
    fn fsm_matches_dijkstra_with_long_pipe() {
        let mut edges: Vec<(usize, usize, f64)> = PipeNetwork::uniform_grid(6, 6, 1.0)
            .pipes
            .iter()
            .map(|pipe| (pipe.from as usize, pipe.to as usize, 1.0))
            .collect();
        edges.push((0, 35, 1.5));
        sweep_and_compare(&PipeNetwork::from_edges(6, 6, &edges));
    }

    /// Settle ordering must cost only what was reached, not one bucket per
    /// distance unit of an absolute 10^7 label.
    #[rstest]
    #[case::cheap(100)]
    #[case::slow_pipe(1000)]
    #[case::congested(50_000_000)]
    fn settle_order_ascends_and_does_not_scale_with_distance(#[case] cost: u32) {
        let uniform = sweep_and_compare(&PipeNetwork::uniform_grid(5, 5, 1.0));
        let mut network = PipeNetwork::uniform_grid(5, 5, 1.0);
        let pipe_idx = network.tile_grid.east(12).expect("the grid is 4-connected");
        network.pipe_costs_int[pipe_idx] = cost;
        network.refresh_flat_edge_costs();
        let ws = sweep_and_compare(&network);
        assert_eq!(ws.settle_order.len(), network.num_nodes());
        assert!(ws.settle_order.iter().map(|&n| ws.dist_int[n]).is_sorted());
        assert_eq!(ws.heap_bytes(), uniform.heap_bytes());
    }
}
