//! Shift-invariant displacement table: one Dijkstra from a central node gives
//! distances by relative offset `(dx, dy)`, valid where the pipe graph is
//! near-uniform. Nets on it skip their own search.

use rustc_hash::FxHashMap;

use super::config::GraphModel;
use super::network::{cost_to_int, PipeNetwork, DIST_SCALE};
use super::path_solver::{dijkstra_single_source, DialLogitResult, PathSolverWorkspace};

/// Half-width of the displacement table in tiles; covers most net bounding boxes.
const RADIUS: i32 = 20;

/// A pipe is hot when it costs more than this fraction of its base cost.
const HOT_PIPE_RATIO_NUM: u32 = 6;
const HOT_PIPE_RATIO_DEN: u32 = 5;

pub(super) struct DisplacementTable {
    /// Row by row from `(-RADIUS, -RADIUS)`, in `pipe_costs_int` units;
    /// `u32::MAX` means unreachable.
    dist: Vec<u32>,
    /// Most common tile type; pairs on it count as uniform.
    uniform_tile_type: u16,
    /// Nets whose L-paths touch a hot pipe need the full solve.
    rejects_hot_paths: bool,
}

fn offsets() -> impl Iterator<Item = (i32, i32)> {
    (-RADIUS..=RADIUS).flat_map(|dy| (-RADIUS..=RADIUS).map(move |dx| (dx, dy)))
}

/// The node at `(dx, dy)` from `(x, y)`, if the grid has one.
fn node_at_offset(network: &PipeNetwork, x: i32, y: i32, dx: i32, dy: i32) -> Option<usize> {
    let (x, y) = (x + dx, y + dy);
    let in_grid = (0..network.width).contains(&x) && (0..network.height).contains(&y);
    in_grid.then(|| network.node_index(x, y))
}

impl DisplacementTable {
    /// `None` when the graph model solves every net.
    pub(super) fn build(network: &PipeNetwork, graph_model: GraphModel) -> Option<Self> {
        let rejects_hot_paths = match graph_model {
            GraphModel::DisplacementPure => false,
            GraphModel::DisplacementSparse => true,
            _ => return None,
        };
        let uniform_tile_type = dominant_tile_type(network);
        let center = uniform_node_nearest_center(network, uniform_tile_type);
        let node_dist = dijkstra_single_source(network, center, |pipe_idx| {
            network.pipes[pipe_idx].base_resistance
        });
        let (x, y) = network.node_xy(center);
        let dist = offsets()
            .map(|(dx, dy)| match node_at_offset(network, x, y, dx, dy) {
                Some(node) if node == center => 0,
                Some(node) if node_dist[node].is_finite() => cost_to_int(node_dist[node]),
                _ => u32::MAX,
            })
            .collect();
        Some(Self {
            dist,
            uniform_tile_type,
            rejects_hot_paths,
        })
    }

    fn is_reachable(&self, dx: i32, dy: i32) -> bool {
        let stride = 2 * RADIUS + 1;
        dx.abs() <= RADIUS
            && dy.abs() <= RADIUS
            && self.dist[((dy + RADIUS) * stride + dx + RADIUS) as usize] != u32::MAX
    }

    /// The source and every sink sit on the dominant tile type, within the
    /// table's radius of each other.
    fn is_uniform_net(&self, network: &PipeNetwork, source: usize, sinks: &[(usize, f64)]) -> bool {
        let is_uniform = |node: usize| network.tile_type_by_node[node] == self.uniform_tile_type;
        let (x, y) = network.node_xy(source);
        is_uniform(source)
            && sinks.iter().all(|&(sink, _)| {
                let (sink_x, sink_y) = network.node_xy(sink);
                is_uniform(sink) && self.is_reachable(sink_x - x, sink_y - y)
            })
    }

    /// Fills labels within the radius from the table and splats sink demand on
    /// L-paths. `None` means that this net needs the full solve; the workspace
    /// is then untouched.
    pub(super) fn load(
        &self,
        network: &PipeNetwork,
        source: usize,
        sink_demands: &[(usize, f64)],
        ws: &mut PathSolverWorkspace,
        collect_usage: bool,
    ) -> Option<DialLogitResult> {
        if !self.is_uniform_net(network, source, sink_demands) {
            return None;
        }
        let touches_hot_pipe = || {
            sink_demands
                .iter()
                .flat_map(|&(sink, _)| l_path_pipes(network, source, sink))
                .any(|pipe_idx| is_hot(network, pipe_idx))
        };
        if self.rejects_hot_paths && touches_hot_pipe() {
            return None;
        }

        let (x, y) = network.node_xy(source);
        for ((dx, dy), &label) in offsets().zip(&self.dist) {
            if label == u32::MAX {
                continue;
            }
            if let Some(node) = node_at_offset(network, x, y, dx, dy) {
                ws.dist_int[node] = label;
                ws.dist[node] = f64::from(label) * (1.0 / DIST_SCALE);
                ws.settle_order.push(node);
            }
        }
        let mut energy = 0.0;
        for &(sink, demand) in sink_demands {
            energy += demand * ws.dist[sink];
        }
        if collect_usage {
            for &(sink, demand) in sink_demands {
                for pipe_idx in l_path_pipes(network, source, sink) {
                    ws.record_edge_usage(pipe_idx, demand);
                }
            }
        }
        Some(DialLogitResult {
            energy,
            cap_armed: true,
            ..DialLogitResult::default()
        })
    }
}

fn dominant_tile_type(network: &PipeNetwork) -> u16 {
    let mut counts: FxHashMap<u16, usize> = FxHashMap::default();
    for &tile_type in &network.tile_type_by_node {
        *counts.entry(tile_type).or_insert(0) += 1;
    }
    let dominant = counts.into_iter().max_by_key(|&(_, count)| count);
    dominant.expect("a pipe network has at least one tile").0
}

/// Ties go to the lower node index.
fn uniform_node_nearest_center(network: &PipeNetwork, uniform_tile_type: u16) -> usize {
    let (center_x, center_y) = (network.width / 2, network.height / 2);
    (0..network.num_nodes())
        .filter(|&node| network.tile_type_by_node[node] == uniform_tile_type)
        .min_by_key(|&node| {
            let (x, y) = network.node_xy(node);
            (x - center_x).abs() + (y - center_y).abs()
        })
        .expect("the dominant tile type has at least one tile")
}

/// Pipes of the L-path that runs along the source row, then the sink column.
fn l_path_pipes(
    network: &PipeNetwork,
    source: usize,
    sink: usize,
) -> impl Iterator<Item = usize> + '_ {
    let (source_x, source_y) = network.node_xy(source);
    let (sink_x, sink_y) = network.node_xy(sink);
    let row = (source_x.min(sink_x)..source_x.max(sink_x))
        .filter_map(move |x| network.tile_grid.east(network.node_index(x, source_y)));
    let column = (source_y.min(sink_y)..source_y.max(sink_y))
        .filter_map(move |y| network.tile_grid.south(network.node_index(sink_x, y)));
    row.chain(column)
}

fn is_hot(network: &PipeNetwork, pipe_idx: usize) -> bool {
    let base = (network.pipes[pipe_idx].base_resistance * DIST_SCALE).max(1.0) as u32;
    network.pipe_costs_int[pipe_idx] > base.saturating_mul(HOT_PIPE_RATIO_NUM) / HOT_PIPE_RATIO_DEN
}
