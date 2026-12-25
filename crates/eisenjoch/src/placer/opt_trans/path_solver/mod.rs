//! Per-net shortest-path labels and Dial-logit usage over the pipe network.

mod corridor;
#[cfg(test)]
mod tests;
mod workspace;

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::LazyLock;

pub(super) use corridor::mark_corridor;
pub(super) use workspace::{PathSolverWorkspace, WorkspacePool};

use super::config::PathSolverCfg;
use super::displacement::DisplacementTable;
use super::fsm;
use super::network::{PipeNetwork, DIST_SCALE};

pub(super) const LOGIT_THETA: f64 = 0.25;

/// About 8 Rayon chunks per worker, floored at the configured minimum. Energy
/// is summed per chunk, so this also fixes float rounding.
pub(super) fn auto_batch_size(cfg_min: usize, n_items: usize, pool: &rayon::ThreadPool) -> usize {
    (n_items / (pool.current_num_threads() * 8)).max(cfg_min.max(1))
}

/// `exp(-LOGIT_THETA · slack / DIST_SCALE)` indexed by integer slack. Past the
/// table the weight is ~1.3e-9, below the callers' noise floor, so it reads as 0.0.
const LIKELIHOOD_LUT_SIZE: usize = 8192;

static LIKELIHOOD_LUT: LazyLock<[f32; LIKELIHOOD_LUT_SIZE]> = LazyLock::new(|| {
    std::array::from_fn(|slack| (-LOGIT_THETA * (slack as f64) / DIST_SCALE).exp() as f32)
});

/// Weight of the edge between two labels, from
/// `slack = dist_from_int + cost_int - dist_to_int`, non-negative by Dijkstra optimality.
#[inline]
pub(super) fn link_likelihood_from_ints(
    dist_from_int: u32,
    dist_to_int: u32,
    cost_int: u32,
) -> f64 {
    let slack = dist_from_int
        .saturating_add(cost_int)
        .saturating_sub(dist_to_int);
    LIKELIHOOD_LUT
        .get(slack as usize)
        .map_or(0.0, |&weight| f64::from(weight))
}

/// Ordered so that a max-heap pops the nearest node, ties to the lower index.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HeapEntry {
    dist: f64,
    node: usize,
}

impl Eq for HeapEntry {}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .dist
            .total_cmp(&self.dist)
            .then_with(|| other.node.cmp(&self.node))
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PathStats {
    pub(super) total_solves: usize,
    pub(super) total_heap_pops: usize,
    pub(super) max_heap_pops: usize,
    pub(super) failures: usize,
}

impl PathStats {
    pub(super) fn merge(&mut self, other: &Self) {
        self.total_solves += other.total_solves;
        self.total_heap_pops += other.total_heap_pops;
        self.max_heap_pops = self.max_heap_pops.max(other.max_heap_pops);
        self.failures += other.failures;
    }
}

#[derive(Debug, Default)]
pub(super) struct DialLogitResult {
    pub(super) heap_pops: usize,
    /// `Σ demand * label`; R_eff labels blend wirelength and congestion.
    pub(super) energy: f64,
    pub(super) missing_demand: f64,
    /// Every unique sink settled, so the sink-bounded cap armed.
    pub(super) cap_armed: bool,
    /// Settled nodes past the farthest sink; they carry no load and only fill
    /// the distance cache near pins.
    pub(super) settle_above_sink: usize,
    /// Settled nodes with nonzero back-pass load.
    pub(super) load_nonzero: usize,
    /// Settled nodes carrying at least `LOAD_MATERIAL_FRAC` of the net's demand.
    pub(super) load_material: usize,
}

/// Share of a net's demand below which a node's load cannot move the congestion
/// field. Diagnostic only.
const LOAD_MATERIAL_FRAC: f64 = 1e-6;

/// Cost of the cheapest path from `source` to every node, `INFINITY` where none leads.
pub(super) fn dijkstra_single_source(
    network: &PipeNetwork,
    source: usize,
    pipe_cost: impl Fn(usize) -> f64,
) -> Vec<f64> {
    let adj = &network.flat_adjacency;
    let mut dist = vec![f64::INFINITY; network.num_nodes()];
    dist[source] = 0.0;
    let mut heap = BinaryHeap::from([HeapEntry {
        dist: 0.0,
        node: source,
    }]);
    while let Some(HeapEntry { dist: label, node }) = heap.pop() {
        if label > dist[node] {
            continue;
        }
        for e in adj.range(node) {
            let next = adj.neighbors[e] as usize;
            let candidate = label + pipe_cost(adj.pipe_idx[e] as usize);
            if candidate < dist[next] {
                dist[next] = candidate;
                heap.push(HeapEntry {
                    dist: candidate,
                    node: next,
                });
            }
        }
    }
    dist
}

struct SearchOutcome {
    heap_pops: usize,
    cap_armed: bool,
    settle_above_sink: usize,
}

/// Fused binary-heap Dijkstra and Dial forward pass: a settled node pulls
/// `path_weight` from upstream-settled neighbours in the same edge loop. A heap,
/// not distance buckets, because BPR pushes integer costs past 10⁷. The search
/// stops `cache_slack` past the farthest sink once every sink has settled.
fn dijkstra_and_forward(
    network: &PipeNetwork,
    source_node: usize,
    cache_slack: u32,
    ws: &mut PathSolverWorkspace,
) -> SearchOutcome {
    let PathSolverWorkspace {
        dist,
        dist_int,
        path_weight,
        settle_order,
        touched_nodes,
        in_corridor,
        sink_nodes,
        heap,
        ..
    } = ws;
    let adj = &network.flat_adjacency;
    let adj_neighbors = adj.neighbors.as_slice();
    let adj_cost_int = adj.cost_int.as_slice();

    touched_nodes.push(source_node);
    dist_int[source_node] = 0;
    path_weight[source_node] = 1.0;
    heap.push(HeapEntry {
        dist: 0.0,
        node: source_node,
    });

    let mut sinks_settled = 0usize;
    let mut max_sink_dist: u32 = 0;
    let mut max_dist_cap = u32::MAX;

    while let Some(HeapEntry { dist: label, node }) = heap.pop() {
        let cur = label as u32;
        if cur > max_dist_cap {
            break;
        }
        let is_stale = dist_int[node] < cur;
        if is_stale {
            continue;
        }
        settle_order.push(node);

        if sinks_settled < sink_nodes.len() && sink_nodes.contains(&node) {
            sinks_settled += 1;
            max_sink_dist = cur;
            if sinks_settled == sink_nodes.len() {
                max_dist_cap = max_sink_dist.saturating_add(cache_slack);
            }
        }

        let mut acc_weight = path_weight[node];
        let labels_only = sinks_settled == sink_nodes.len() && cur > max_sink_dist;
        for e in adj.range(node) {
            let neighbour = adj_neighbors[e] as usize;
            if !in_corridor[neighbour] {
                continue;
            }
            let cost_int = adj_cost_int[e];
            let neigh_dist_int = dist_int[neighbour];
            if neigh_dist_int < cur {
                let neigh_weight = path_weight[neighbour];
                if !labels_only && neigh_weight > 0.0 && neigh_weight.is_finite() {
                    acc_weight +=
                        neigh_weight * link_likelihood_from_ints(neigh_dist_int, cur, cost_int);
                }
            } else {
                let candidate = cur.saturating_add(cost_int);
                if candidate < neigh_dist_int {
                    if neigh_dist_int == u32::MAX {
                        touched_nodes.push(neighbour);
                    }
                    dist_int[neighbour] = candidate;
                    heap.push(HeapEntry {
                        dist: f64::from(candidate),
                        node: neighbour,
                    });
                }
            }
        }
        path_weight[node] = acc_weight;
    }

    let mut settle_above_sink = 0usize;
    for &node in settle_order.iter() {
        dist[node] = f64::from(dist_int[node]) * (1.0 / DIST_SCALE);
        settle_above_sink += usize::from(dist_int[node] > max_sink_dist);
    }
    SearchOutcome {
        heap_pops: settle_order.len(),
        cap_armed: max_dist_cap != u32::MAX,
        settle_above_sink,
    }
}

/// Solves nets one at a time against a fixed set of pipe costs.
#[derive(Clone, Copy)]
pub(super) struct NetSolver<'a> {
    pub(super) network: &'a PipeNetwork,
    pub(super) cfg: &'a PathSolverCfg,
    /// Serves uniform nets without a search.
    pub(super) displacement: Option<&'a DisplacementTable>,
    pub(super) collect_usage: bool,
}

impl NetSolver<'_> {
    /// Leaves the net's labels, settle order and pipe usage in `ws`.
    pub(super) fn solve(
        &self,
        source_node: usize,
        sink_demands: &[(usize, f64)],
        ws: &mut PathSolverWorkspace,
    ) -> DialLogitResult {
        ws.begin_net();
        self.displacement
            .and_then(|table| {
                table.load(
                    self.network,
                    source_node,
                    sink_demands,
                    ws,
                    self.collect_usage,
                )
            })
            .unwrap_or_else(|| self.search_and_load(source_node, sink_demands, ws))
    }

    /// The search never leaves the corridor: unreachable sinks surface as
    /// `missing_demand` and get no distance label.
    fn search_and_load(
        &self,
        source_node: usize,
        sink_demands: &[(usize, f64)],
        ws: &mut PathSolverWorkspace,
    ) -> DialLogitResult {
        let Self { network, cfg, .. } = *self;
        if !mark_corridor(network, source_node, sink_demands, cfg, ws) {
            return DialLogitResult::default();
        }
        ws.sink_nodes.clear();
        ws.sink_nodes
            .extend(sink_demands.iter().map(|&(node, _)| node));
        ws.sink_nodes.sort_unstable();
        ws.sink_nodes.dedup();
        let search = if cfg.fast_sweeping {
            SearchOutcome {
                heap_pops: fsm::fsm_dist_and_forward(network, source_node, ws),
                cap_armed: false,
                settle_above_sink: 0,
            }
        } else {
            dijkstra_and_forward(network, source_node, cfg.cache_slack, ws)
        };

        let mut result = DialLogitResult {
            heap_pops: search.heap_pops,
            cap_armed: search.cap_armed,
            settle_above_sink: search.settle_above_sink,
            ..DialLogitResult::default()
        };
        for &(node, demand) in sink_demands {
            let label = ws.dist[node];
            let weight = ws.path_weight[node];
            if label.is_finite() && weight > 0.0 && weight.is_finite() {
                ws.node_load[node] += demand;
                result.energy += demand * label;
            } else {
                result.missing_demand += demand.abs();
            }
        }

        if self.collect_usage && cfg.union_usage {
            book_shortest_path_tree(network, source_node, ws);
        } else {
            let loaded = if search.cap_armed {
                ws.settle_order.len() - search.settle_above_sink
            } else {
                ws.settle_order.len()
            };
            self.load_backward(loaded, sink_demands, ws, &mut result);
        }
        result
    }

    /// Splits each node's demand over its upstream neighbours in the
    /// integer-slack domain, over the first `loaded` settled nodes.
    fn load_backward(
        &self,
        loaded: usize,
        sink_demands: &[(usize, f64)],
        ws: &mut PathSolverWorkspace,
        result: &mut DialLogitResult,
    ) {
        let adj = &self.network.flat_adjacency;
        let net_demand: f64 = sink_demands.iter().map(|&(_, demand)| demand.abs()).sum();
        for i in (0..loaded).rev() {
            let node = ws.settle_order[i];
            let load = ws.node_load[node];
            if load == 0.0 {
                continue;
            }
            result.load_nonzero += 1;
            result.load_material += usize::from(load.abs() >= LOAD_MATERIAL_FRAC * net_demand);
            let node_weight = ws.path_weight[node];
            if node_weight <= 0.0 || !node_weight.is_finite() {
                continue;
            }
            let node_dist = ws.dist_int[node];
            for e in adj.range(node) {
                let pred = adj.neighbors[e] as usize;
                if !ws.in_corridor[pred] || ws.dist_int[pred] >= node_dist {
                    continue;
                }
                let likelihood =
                    link_likelihood_from_ints(ws.dist_int[pred], node_dist, adj.cost_int[e]);
                let share = ws.path_weight[pred] * likelihood / node_weight;
                if share <= 0.0 || !share.is_finite() {
                    continue;
                }
                let flow = load * share;
                ws.node_load[pred] += flow;
                if self.collect_usage {
                    ws.record_edge_usage(adj.pipe_idx[e] as usize, flow);
                }
            }
        }
    }
}

/// Walks each sink back along its first tight predecessor and books each edge
/// once. A node has one parent, so a booked edge means a booked rest of the path.
fn book_shortest_path_tree(
    network: &PipeNetwork,
    source_node: usize,
    ws: &mut PathSolverWorkspace,
) {
    let adj = &network.flat_adjacency;
    for i in 0..ws.sink_nodes.len() {
        let sink = ws.sink_nodes[i];
        if !ws.dist[sink].is_finite() {
            continue;
        }
        let mut node = sink;
        while node != source_node {
            let node_dist = ws.dist_int[node];
            let tight_edge = adj.range(node).find(|&e| {
                let pred = adj.neighbors[e] as usize;
                let pred_dist = ws.dist_int[pred];
                ws.in_corridor[pred]
                    && pred_dist != u32::MAX
                    && pred_dist + adj.cost_int[e] == node_dist
            });
            let Some(edge) = tight_edge else {
                panic!(
                    "union backtrack: settled node {node} (dist_int {node_dist}) has no tight \
                     predecessor while walking from sink {sink}, so labels and graph disagree"
                );
            };
            if !ws.record_edge_union(adj.pipe_idx[edge] as usize) {
                break;
            }
            node = adj.neighbors[edge] as usize;
        }
    }
}
