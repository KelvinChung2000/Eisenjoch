//! Tile-level pipe network for the Beckmann placer: one node per tile,
//! 4-connected inter-tile pipes plus long-range span pipes from chipdb routing.

mod build;
mod report;

use rustc_hash::FxHashMap;

use super::tile_cache::SpanCostTable;

/// Grid coordinates `(x, y)`.
pub(super) type Tile = (i32, i32);

/// One exists per routing span of every tile, so its size multiplies the pipe
/// count: node indices fit u32 and only what the solver reads is kept.
#[derive(Debug, Clone)]
pub(super) struct Pipe {
    pub(super) from: u32,
    pub(super) to: u32,
    pub(super) dx: i32,
    pub(super) dy: i32,
    /// From chipdb geometry; constant.
    pub(super) base_resistance: f64,
    /// Wire count.
    pub(super) capacity: f64,
    /// Expected fractional net usage.
    pub(super) net_count: f64,
}

impl Pipe {
    /// An unused pipe between two nodes of a grid `width` tiles wide.
    pub(super) fn between(
        from: usize,
        to: usize,
        width: i32,
        base_resistance: f64,
        capacity: f64,
    ) -> Self {
        let (from_x, from_y) = node_xy(from, width);
        let (to_x, to_y) = node_xy(to, width);
        Self {
            from: from as u32,
            to: to as u32,
            dx: to_x - from_x,
            dy: to_y - from_y,
            base_resistance,
            capacity,
            net_count: 0.0,
        }
    }

    #[inline]
    pub(super) fn span(&self) -> i32 {
        self.dx.abs() + self.dy.abs()
    }
}

#[inline]
fn node_xy(node: usize, width: i32) -> Tile {
    let node = node as i32;
    (node % width, node / width)
}

/// `int_cost = round(f64_cost * DIST_SCALE)`: keeps 0.01 steps of r_eff distinct
/// while typical paths fit in u32.
pub(super) const DIST_SCALE: f64 = 100.0;

/// Stays below `u32::MAX`, which marks an unreached node.
fn scale_cost(cost: f64) -> u32 {
    (cost * DIST_SCALE).round().min(f64::from(u32::MAX - 1)) as u32
}

/// At least 1, since Dial needs strictly positive weights.
pub(super) fn cost_to_int(cost: f64) -> u32 {
    scale_cost(cost).max(1)
}

const NO_PIPE: u32 = u32::MAX;

/// Cardinal pipe indices per tile for the Fast Sweeping solver. Costs are read
/// live from `PipeNetwork::pipe_costs_int`, so BPR refreshes need no rebuild.
pub(super) struct TileGrid {
    east: Vec<u32>,
    south: Vec<u32>,
    /// Every other pipe, relaxed between sweep rounds.
    pub(super) long_pipes: Vec<u32>,
}

impl TileGrid {
    fn build(pipes: &[Pipe], n_nodes: usize) -> Self {
        let mut grid = Self {
            east: vec![NO_PIPE; n_nodes],
            south: vec![NO_PIPE; n_nodes],
            long_pipes: Vec::new(),
        };
        for (idx, pipe) in pipes.iter().enumerate() {
            match (pipe.dx, pipe.dy) {
                (1, 0) => grid.east[pipe.from as usize] = idx as u32,
                (0, 1) => grid.south[pipe.from as usize] = idx as u32,
                _ => grid.long_pipes.push(idx as u32),
            }
        }
        grid
    }

    /// The pipe from `node` to the tile at `x + 1`.
    #[inline]
    pub(super) fn east(&self, node: usize) -> Option<usize> {
        Some(self.east[node])
            .filter(|&pipe| pipe != NO_PIPE)
            .map(|pipe| pipe as usize)
    }

    /// The pipe from `node` to the tile at `y + 1`.
    #[inline]
    pub(super) fn south(&self, node: usize) -> Option<usize> {
        Some(self.south[node])
            .filter(|&pipe| pipe != NO_PIPE)
            .map(|pipe| pipe as usize)
    }
}

/// CSR adjacency: every pipe is listed under both endpoints, in pipe order,
/// since the solvers traverse pipes both ways. `neighbors[e]` is pre-resolved to
/// save a random read of `pipes[pipe_idx[e]]`.
#[derive(Default)]
pub(super) struct FlatAdjacency {
    pub(super) offsets: Vec<u32>,
    pub(super) neighbors: Vec<u32>,
    pub(super) pipe_idx: Vec<u32>,
    /// Per-edge copy of the integer cost, so the Dijkstra hot loop streams it
    /// instead of scattering through `pipe_idx`.
    pub(super) cost_int: Vec<u32>,
    /// f32 suffices at `DIST_SCALE=100` and halves the hot working set.
    pub(super) cost_f: Vec<f32>,
}

impl FlatAdjacency {
    fn build(n_nodes: usize, pipes: &[Pipe]) -> Self {
        let mut offsets = vec![0u32; n_nodes + 1];
        for pipe in pipes {
            offsets[pipe.from as usize + 1] += 1;
            offsets[pipe.to as usize + 1] += 1;
        }
        for i in 0..n_nodes {
            offsets[i + 1] += offsets[i];
        }
        let total = offsets[n_nodes] as usize;
        let mut neighbors = vec![0u32; total];
        let mut pipe_idx = vec![0u32; total];
        let mut next = offsets[..n_nodes].to_vec();
        for (idx, pipe) in pipes.iter().enumerate() {
            for (node, other) in [(pipe.from, pipe.to), (pipe.to, pipe.from)] {
                let slot = &mut next[node as usize];
                neighbors[*slot as usize] = other;
                pipe_idx[*slot as usize] = idx as u32;
                *slot += 1;
            }
        }
        Self {
            offsets,
            neighbors,
            pipe_idx,
            cost_int: vec![0u32; total],
            cost_f: vec![0.0f32; total],
        }
    }

    #[inline]
    pub(super) fn range(&self, node: usize) -> std::ops::Range<usize> {
        self.offsets[node] as usize..self.offsets[node + 1] as usize
    }
}

/// Uncongested switch-matrix cost per `port_key` of one tile type.
pub(super) type SwitchMatrixCosts = FxHashMap<u16, u32>;

pub(super) struct PipeNetwork {
    pub(super) pipes: Vec<Pipe>,
    /// Effective resistance per pipe; the span-cost table replaces it when present.
    pub(super) pipe_costs: Vec<f64>,
    /// `pipe_costs` in integer units.
    pub(super) pipe_costs_int: Vec<u32>,
    /// PathFinder `h` term: an over-capacity pipe accrues
    /// `step * base * overflow / eff_capacity` each outer iteration and it never
    /// decays, so present-cost limit cycles cannot re-form.
    pub(super) pipe_history: Vec<f64>,
    /// Present only in the two-level graph models.
    pub(super) span_costs: Option<SpanCostTable>,
    pub(super) flat_adjacency: FlatAdjacency,
    pub(super) tile_grid: TileGrid,
    pub(super) tile_type_by_node: Vec<u16>,
    /// Indexed by tile type; empty unless the graph model prices switch matrices.
    pub(super) switch_costs: Vec<SwitchMatrixCosts>,
    pub(super) width: i32,
    pub(super) height: i32,
}

impl PipeNetwork {
    pub(super) fn new(
        width: i32,
        height: i32,
        pipes: Vec<Pipe>,
        tile_type_by_node: Vec<u16>,
        switch_costs: Vec<SwitchMatrixCosts>,
    ) -> Self {
        let n_nodes = (width * height) as usize;
        assert_eq!(tile_type_by_node.len(), n_nodes, "one tile type per tile");
        let pipe_costs: Vec<f64> = pipes.iter().map(|pipe| pipe.base_resistance).collect();
        let mut network = Self {
            pipe_costs_int: pipe_costs.iter().map(|&cost| cost_to_int(cost)).collect(),
            pipe_costs,
            pipe_history: vec![0.0; pipes.len()],
            span_costs: None,
            flat_adjacency: FlatAdjacency::build(n_nodes, &pipes),
            tile_grid: TileGrid::build(&pipes, n_nodes),
            pipes,
            tile_type_by_node,
            switch_costs,
            width,
            height,
        };
        network.refresh_flat_edge_costs();
        network
    }

    /// A one-tile-type network from `(from, to, base cost)` pipes of capacity 10.
    #[cfg(test)]
    pub(super) fn from_edges(width: i32, height: i32, edges: &[(usize, usize, f64)]) -> Self {
        let pipes = edges
            .iter()
            .map(|&(from, to, cost)| Pipe::between(from, to, width, cost, 10.0))
            .collect();
        let tile_types = vec![0; (width * height) as usize];
        Self::new(width, height, pipes, tile_types, Vec::new())
    }

    /// The 4-connected `width` by `height` grid with every pipe at `cost`.
    #[cfg(test)]
    pub(super) fn uniform_grid(width: i32, height: i32, cost: f64) -> Self {
        let node = |x: i32, y: i32| (y * width + x) as usize;
        let mut edges = Vec::new();
        for y in 0..height {
            edges.extend((0..width - 1).map(|x| (node(x, y), node(x + 1, y), cost)));
        }
        for y in 0..height - 1 {
            edges.extend((0..width).map(|x| (node(x, y), node(x, y + 1), cost)));
        }
        Self::from_edges(width, height, &edges)
    }

    #[inline]
    pub(super) fn node_index(&self, x: i32, y: i32) -> usize {
        (y * self.width + x) as usize
    }

    #[inline]
    pub(super) fn node_xy(&self, node: usize) -> Tile {
        node_xy(node, self.width)
    }

    /// The node at a position, rounded to a tile and clamped to the grid.
    #[inline]
    pub(super) fn nearest_node(&self, (x, y): (f64, f64)) -> usize {
        let x = (x.round() as i32).clamp(0, self.width - 1);
        let y = (y.round() as i32).clamp(0, self.height - 1);
        self.node_index(x, y)
    }

    pub(super) fn num_nodes(&self) -> usize {
        (self.width * self.height) as usize
    }

    /// Read costs through this and `pipe_cost_int`, so that the span-cost table,
    /// which buckets pipes by type, cannot drop the per-pipe history.
    #[inline]
    pub(super) fn pipe_cost(&self, pipe_idx: usize) -> f64 {
        let bpr = match &self.span_costs {
            Some(table) => table.costs[table.pipe_entry[pipe_idx] as usize],
            None => self.pipe_costs[pipe_idx],
        };
        bpr + self.pipe_history[pipe_idx]
    }

    /// A pipe with no history adds exactly zero to its BPR cost.
    #[inline]
    pub(super) fn pipe_cost_int(&self, pipe_idx: usize) -> u32 {
        let bpr = match &self.span_costs {
            Some(table) => table.costs_int[table.pipe_entry[pipe_idx] as usize],
            None => self.pipe_costs_int[pipe_idx],
        };
        bpr.saturating_add(scale_cost(self.pipe_history[pipe_idx]))
    }

    /// Usage-independent switch-matrix cost the span-cost table adds to this pipe.
    pub(super) fn pipe_static_cost(&self, pipe_idx: usize) -> f64 {
        self.span_costs.as_ref().map_or(0.0, |table| {
            table.static_costs[table.pipe_entry[pipe_idx] as usize]
        })
    }

    /// Call after every change to the pipe costs, the span-cost table or the
    /// history, so the packed per-edge costs stay current.
    pub(super) fn refresh_flat_edge_costs(&mut self) {
        let mut adj = std::mem::take(&mut self.flat_adjacency);
        for (edge, &pipe_idx) in adj.pipe_idx.iter().enumerate() {
            adj.cost_int[edge] = self.pipe_cost_int(pipe_idx as usize);
            adj.cost_f[edge] = self.pipe_cost(pipe_idx as usize) as f32;
        }
        self.flat_adjacency = adj;
    }

    /// Forgets all usage and congestion history.
    pub(super) fn reset(&mut self) {
        for pipe in &mut self.pipes {
            pipe.net_count = 0.0;
        }
        self.pipe_history.fill(0.0);
    }

    /// Prefers a pipe built `a -> b`; the reverse pipe also serves, since the
    /// solvers traverse pipes both ways.
    pub(super) fn pipe_between(&self, a: usize, b: usize) -> Option<usize> {
        let adj = &self.flat_adjacency;
        let mut reverse = None;
        for e in adj.range(a) {
            if adj.neighbors[e] as usize != b {
                continue;
            }
            let pipe_idx = adj.pipe_idx[e] as usize;
            if self.pipes[pipe_idx].from as usize == a {
                return Some(pipe_idx);
            }
            reverse.get_or_insert(pipe_idx);
        }
        reverse
    }

    /// `E_friction = Σ_pipe (usage / capacity)²`; each term is in [0, 1] for a
    /// non-overloaded pipe.
    pub(super) fn friction_energy(&self) -> f64 {
        let mut friction = 0.0f64;
        for pipe in self.pipes.iter().filter(|pipe| pipe.capacity > 0.0) {
            let ratio = pipe.net_count / pipe.capacity;
            friction += ratio * ratio;
        }
        friction
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The solvers sum over a node's edges in adjacency order, so the CSR must
    /// list each node's pipes in pipe order or every label shifts in the last bits.
    #[test]
    fn flat_adjacency_lists_each_nodes_pipes_in_pipe_order() {
        let diamond_reverse_and_self_loop = [(0, 1), (0, 2), (1, 3), (2, 3), (1, 0), (2, 2)];
        let edges = diamond_reverse_and_self_loop.map(|(from, to)| (from, to, 1.0));
        let network = PipeNetwork::from_edges(4, 1, &edges);
        let adj = &network.flat_adjacency;
        let mut node_pipes: Vec<Vec<(u32, u32)>> = vec![Vec::new(); 4];
        for (i, pipe) in network.pipes.iter().enumerate() {
            node_pipes[pipe.from as usize].push((pipe.to, i as u32));
            node_pipes[pipe.to as usize].push((pipe.from, i as u32));
        }
        for (node, expected) in node_pipes.iter().enumerate() {
            let listed: Vec<(u32, u32)> = adj
                .range(node)
                .map(|e| (adj.neighbors[e], adj.pipe_idx[e]))
                .collect();
            assert_eq!(&listed, expected, "mismatch at node {node}");
        }
        assert_eq!(adj.range(3).end, adj.neighbors.len());
    }

    /// A pair may carry both directions. The lookup must return the pipe built
    /// in the asked-for direction, or else the only one that joins the pair.
    #[test]
    fn pipe_between_prefers_the_pipe_built_in_that_direction() {
        let network = PipeNetwork::from_edges(3, 1, &[(0, 1, 1.0), (1, 0, 1.0), (1, 2, 1.0)]);
        for (a, b, expected) in [
            (0, 1, Some(0)),
            (1, 0, Some(1)),
            (1, 2, Some(2)),
            (2, 1, Some(2)),
            (0, 2, None),
        ] {
            assert_eq!(network.pipe_between(a, b), expected, "{a} -> {b}");
        }
    }

    /// A floor above zero would add a unit of cost to every edge without history.
    #[test]
    fn scaled_costs_have_no_floor() {
        assert_eq!(scale_cost(0.0), 0);
        assert_eq!(scale_cost(-1.0), 0);
        assert_eq!(scale_cost(1.0), DIST_SCALE as u32);
    }

    #[test]
    fn pipe_stays_small() {
        assert!(size_of::<Pipe>() <= 40, "{}", size_of::<Pipe>());
    }
}
