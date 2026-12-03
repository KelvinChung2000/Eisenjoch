use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::{LazyLock, Mutex, OnceLock};

use rustc_hash::FxHashMap;

use super::network::{Pipe, PipeNetwork, DIST_SCALE};

pub(crate) const LOGIT_THETA: f64 = 0.25;

/// About 8 Rayon chunks per worker, floored at the configured minimum. Energy
/// is summed per chunk, so this also fixes float rounding.
pub(crate) fn auto_batch_size(cfg_min: usize, n_items: usize, pool: &rayon::ThreadPool) -> usize {
    let cfg_min = cfg_min.max(1);
    let threads = pool.current_num_threads().max(1);
    (n_items / (threads * 8)).max(cfg_min)
}

/// `exp(-LOGIT_THETA · slack / DIST_SCALE)` indexed by integer slack. Past the
/// table the weight is ~1.3e-9, below the callers' noise floor, so it reads as 0.0.
const LIKELIHOOD_LUT_SIZE: usize = 8192;

static LIKELIHOOD_LUT: LazyLock<[f32; LIKELIHOOD_LUT_SIZE]> = LazyLock::new(|| {
    let mut table = [0.0f32; LIKELIHOOD_LUT_SIZE];
    for (i, slot) in table.iter_mut().enumerate() {
        let exponent = -LOGIT_THETA * (i as f64) / DIST_SCALE;
        *slot = exponent.exp() as f32;
    }
    table
});

/// `EISENJOCH_OT_UNION_USAGE=1` books a net's usage as one unit per edge of its
/// shortest-path tree instead of the Dial-logit split. Conserved flow cannot
/// price a broadcast: injecting 1 under-counts branches by K, injecting K
/// over-prices the trunk; the tree's edge set is what routing consumes.
fn use_union_usage() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env::flag("EISENJOCH_OT_UNION_USAGE"))
}

/// `EISENJOCH_OT_USE_FSM=1` routes `dial_logit_load` through `fsm::fsm_dist_and_forward`.
fn use_fsm() -> bool {
    static FLAG: OnceLock<bool> = OnceLock::new();
    *FLAG.get_or_init(|| crate::env::flag("EISENJOCH_OT_USE_FSM"))
}
const CORRIDOR_STRETCH_DEFAULT: f64 = 1.35;
const CORRIDOR_MIN_HALO_DEFAULT: i32 = 12;
const CORRIDOR_REL_HALO_NUM_DEFAULT: i32 = 1;
const CORRIDOR_REL_HALO_DEN_DEFAULT: i32 = 4;
const CORRIDOR_STRETCH_TIGHT: f64 = 1.10;
const CORRIDOR_MIN_HALO_TIGHT: i32 = 4;
const CORRIDOR_REL_HALO_NUM_TIGHT: i32 = 1;
const CORRIDOR_REL_HALO_DEN_TIGHT: i32 = 8;

/// Cap on the additive corridor halo, which otherwise grows with pin span;
/// override via `EISENJOCH_OT_CORRIDOR_HALO_MAX`. It does not bound the settle
/// count, since the `stretch*direct` term still scales with span.
const CORRIDOR_MAX_HALO_DEFAULT: i32 = 12;

/// Path cost Dijkstra spends past the farthest sink so DCD can query distances
/// near pins, in units of one span-1 pipe at base price; override via
/// `EISENJOCH_OT_CACHE_SLACK_COST`. It covers fewer tiles where prices are higher.
const CACHE_SLACK_COST_DEFAULT: u32 = 8;

fn cache_slack_int() -> u32 {
    use super::network::DIST_SCALE;
    static SLACK: OnceLock<u32> = OnceLock::new();
    *SLACK.get_or_init(|| {
        let cost = crate::env::var::<u32>("EISENJOCH_OT_CACHE_SLACK_COST")
            .unwrap_or(CACHE_SLACK_COST_DEFAULT);
        cost.saturating_mul(DIST_SCALE as u32)
    })
}

#[derive(Clone, Copy)]
struct CorridorParams {
    stretch: f64,
    min_halo: i32,
    rel_num: i32,
    rel_den: i32,
    max_halo: i32,
}

fn corridor_params() -> CorridorParams {
    static PARAMS: OnceLock<CorridorParams> = OnceLock::new();
    *PARAMS.get_or_init(|| {
        let tight = crate::env::flag("EISENJOCH_OT_CORRIDOR_TIGHT");
        let max_halo = crate::env::var::<i32>("EISENJOCH_OT_CORRIDOR_HALO_MAX")
            .map(|v| v.max(1))
            .unwrap_or(CORRIDOR_MAX_HALO_DEFAULT);
        if tight {
            CorridorParams {
                stretch: CORRIDOR_STRETCH_TIGHT,
                min_halo: CORRIDOR_MIN_HALO_TIGHT,
                rel_num: CORRIDOR_REL_HALO_NUM_TIGHT,
                rel_den: CORRIDOR_REL_HALO_DEN_TIGHT,
                max_halo,
            }
        } else {
            CorridorParams {
                stretch: CORRIDOR_STRETCH_DEFAULT,
                min_halo: CORRIDOR_MIN_HALO_DEFAULT,
                rel_num: CORRIDOR_REL_HALO_NUM_DEFAULT,
                rel_den: CORRIDOR_REL_HALO_DEN_DEFAULT,
                max_halo,
            }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeapEntry {
    pub dist: f64,
    pub node: usize,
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

pub struct PathSolverWorkspace {
    /// Real-valued copy of `dist_int`, filled after Dijkstra.
    pub dist: Vec<f64>,
    /// `u32::MAX` means unreached.
    pub(crate) dist_int: Vec<u32>,
    /// Dial forward weight at each reached node.
    pub(crate) path_weight: Vec<f64>,
    /// Dial backward demand loaded through each reached node.
    pub(crate) node_load: Vec<f64>,
    /// This net's `(pipe, flow)` in first-touch order, sized by what the net
    /// reached rather than the chip, since a workspace exists per thread.
    edge_flow: Vec<(u32, f64)>,
    /// Index into `edge_flow` by pipe, for nets that touch a pipe more than
    /// once (displacement L-paths, union dedup).
    edge_slot: FxHashMap<u32, u32>,

    /// Settle order, hence ascending distance.
    pub(crate) settle_order: Vec<usize>,

    /// Every node whose `dist_int` this net wrote, settled or not. Sink-bounded
    /// termination leaves relaxed nodes in the heap, so resetting only
    /// `settle_order` would leak their labels into the next net.
    pub(crate) touched_nodes: Vec<usize>,

    /// Reset sparsely through `corridor_marked`.
    pub(crate) in_corridor: Vec<bool>,
    pub(crate) corridor_marked: Vec<usize>,
    /// `(min_x, min_y, max_x, max_y)`; `None` without a corridor.
    pub(crate) corridor_bbox: Option<(i32, i32, i32, i32)>,
    /// Long pipes with both ends in the corridor, so FSM need not scan the chip's.
    pub(crate) corridor_long_pipes: Vec<u32>,

    pub(crate) corridor_sinks: Vec<CorridorSink>,

    /// Deduped sink nodes for sink-bounded termination, reused across nets.
    pub(crate) sink_nodes_scratch: Vec<usize>,

    /// Pin tiles for the DistCache radius filter in `coord_descent::solve`.
    pub(crate) pin_xy_scratch: Vec<(i32, i32)>,

    pub heap: BinaryHeap<HeapEntry>,
}

/// Workspaces own per-node arrays, so they are reused rather than rebuilt per
/// task; only about one per thread is ever live.
pub(crate) struct WorkspacePool {
    free: Mutex<Vec<PathSolverWorkspace>>,
    n_nodes: usize,
}

impl WorkspacePool {
    pub(crate) fn new(n_nodes: usize) -> Self {
        Self {
            free: Mutex::new(Vec::new()),
            n_nodes,
        }
    }

    /// Pooled workspaces and the heap bytes they hold.
    pub(crate) fn pool_stats(&self) -> (usize, usize) {
        let free = self.free.lock().expect("workspace pool mutex poisoned");
        (free.len(), free.iter().map(|ws| ws.heap_bytes()).sum())
    }

    /// Take a workspace out of the pool, growing it if every one is in use.
    /// The guard puts it back when dropped.
    pub(crate) fn checkout(&self) -> WorkspaceGuard<'_> {
        let pooled = self
            .free
            .lock()
            .expect("workspace pool mutex poisoned")
            .pop();
        let ws = match pooled {
            Some(ws) => ws,
            None => PathSolverWorkspace::new(self.n_nodes),
        };
        WorkspaceGuard {
            pool: self,
            ws: Some(ws),
        }
    }
}

pub(crate) struct WorkspaceGuard<'a> {
    pool: &'a WorkspacePool,
    ws: Option<PathSolverWorkspace>,
}

impl std::ops::Deref for WorkspaceGuard<'_> {
    type Target = PathSolverWorkspace;
    fn deref(&self) -> &PathSolverWorkspace {
        self.ws.as_ref().expect("workspace taken")
    }
}

impl std::ops::DerefMut for WorkspaceGuard<'_> {
    fn deref_mut(&mut self) -> &mut PathSolverWorkspace {
        self.ws.as_mut().expect("workspace taken")
    }
}

impl Drop for WorkspaceGuard<'_> {
    fn drop(&mut self) {
        if let Some(ws) = self.ws.take() {
            self.pool
                .free
                .lock()
                .expect("workspace pool mutex poisoned")
                .push(ws);
        }
    }
}

impl PathSolverWorkspace {
    pub(crate) fn new(n_nodes: usize) -> Self {
        Self {
            dist: vec![f64::INFINITY; n_nodes],
            dist_int: vec![u32::MAX; n_nodes],
            path_weight: vec![0.0; n_nodes],
            node_load: vec![0.0; n_nodes],
            edge_flow: Vec::with_capacity(1024),
            edge_slot: FxHashMap::default(),
            settle_order: Vec::with_capacity(1024),
            touched_nodes: Vec::with_capacity(1024),
            in_corridor: vec![false; n_nodes],
            corridor_marked: Vec::with_capacity(1024),
            corridor_bbox: None,
            corridor_long_pipes: Vec::with_capacity(64),
            corridor_sinks: Vec::with_capacity(16),
            sink_nodes_scratch: Vec::with_capacity(16),
            pin_xy_scratch: Vec::with_capacity(16),
            heap: BinaryHeap::with_capacity(4096),
        }
    }

    /// Sparse reset of the previous solve's state.
    pub(crate) fn begin_net(&mut self) {
        // `touched_nodes` covers Dijkstra; `settle_order` covers the displacement
        // path, which settles without relaxing.
        for &node in self.touched_nodes.iter().chain(self.settle_order.iter()) {
            self.dist[node] = f64::INFINITY;
            self.dist_int[node] = u32::MAX;
            self.path_weight[node] = 0.0;
            self.node_load[node] = 0.0;
        }
        for &node in &self.corridor_marked {
            self.in_corridor[node] = false;
        }
        self.settle_order.clear();
        self.touched_nodes.clear();
        self.edge_flow.clear();
        self.edge_slot.clear();
        self.corridor_marked.clear();
        self.corridor_bbox = None;
        self.corridor_long_pipes.clear();
        self.corridor_sinks.clear();
        self.heap.clear();
    }

    /// Marks bbox nodes that pass the Steiner check; hot loops read the bitmap.
    fn mark_corridor(&mut self, network: &PipeNetwork, corridor: &Corridor) {
        let sinks = &self.corridor_sinks[..];
        let width = network.width;
        let height = network.height;
        let bitmap_len = self.in_corridor.len();
        // FSM scopes its raster sweeps to this bbox.
        self.corridor_bbox = Some((
            corridor.min_x.max(0),
            corridor.min_y.max(0),
            corridor.max_x.min(width - 1),
            corridor.max_y.min(height - 1),
        ));
        for ty in corridor.min_y..=corridor.max_y {
            if ty < 0 || ty >= height {
                continue;
            }
            for tx in corridor.min_x..=corridor.max_x {
                if tx < 0 || tx >= width {
                    continue;
                }
                if corridor.contains_xy(tx, ty, sinks) {
                    let idx = (ty * width + tx) as usize;
                    if idx < bitmap_len {
                        self.in_corridor[idx] = true;
                        self.corridor_marked.push(idx);
                    }
                }
            }
        }
        // Only `fsm::long_pipe_relax` reads `corridor_long_pipes`, and building
        // it scans every long pipe on the chip.
        if use_fsm() {
            for &pipe_idx in &network.tile_grid.long_pipes {
                let pipe = &network.pipes[pipe_idx as usize];
                if self.in_corridor[pipe.from as usize] && self.in_corridor[pipe.to as usize] {
                    self.corridor_long_pipes.push(pipe_idx);
                }
            }
        }
    }

    /// Book one unit on `pipe_idx` if this net has not already used it.
    /// Idempotent within a net — that idempotence *is* the union.
    fn record_edge_union(&mut self, pipe_idx: usize) -> bool {
        let slot = self.edge_flow.len() as u32;
        if self.edge_slot.insert(pipe_idx as u32, slot).is_some() {
            return false;
        }
        self.edge_flow.push((pipe_idx as u32, 1.0));
        true
    }

    fn record_edge_usage(&mut self, pipe_idx: usize, flow: f64) {
        let slot = self.edge_flow.len() as u32;
        match self.edge_slot.entry(pipe_idx as u32) {
            std::collections::hash_map::Entry::Occupied(e) => {
                self.edge_flow[*e.get() as usize].1 += flow;
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(slot);
                self.edge_flow.push((pipe_idx as u32, flow));
            }
        }
    }

    /// The current net's usage as `(pipe, flow)`, each pipe once, in the
    /// order the net first touched them.
    pub(crate) fn edge_flows(&self) -> &[(u32, f64)] {
        &self.edge_flow
    }

    /// Bytes held on the heap. Grows with the node count and with the largest
    /// net solved, never with the pipe count.
    pub(crate) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.dist.capacity() * size_of::<f64>()
            + self.dist_int.capacity() * size_of::<u32>()
            + self.path_weight.capacity() * size_of::<f64>()
            + self.node_load.capacity() * size_of::<f64>()
            + self.edge_flow.capacity() * size_of::<(u32, f64)>()
            + self.edge_slot.capacity() * (size_of::<(u32, u32)>() + 1)
            + self.settle_order.capacity() * size_of::<usize>()
            + self.touched_nodes.capacity() * size_of::<usize>()
            + self.in_corridor.capacity()
            + self.corridor_marked.capacity() * size_of::<usize>()
            + self.corridor_long_pipes.capacity() * size_of::<u32>()
            + self.corridor_sinks.capacity() * size_of::<CorridorSink>()
            + self.sink_nodes_scratch.capacity() * size_of::<usize>()
            + self.pin_xy_scratch.capacity() * size_of::<(i32, i32)>()
            + self.heap.capacity() * size_of::<HeapEntry>()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PathStats {
    pub total_solves: usize,
    pub total_heap_pops: usize,
    pub max_heap_pops: usize,
    pub failures: usize,
}

pub(crate) struct DialLogitResult {
    pub heap_pops: usize,
    pub energy: f64,
    pub missing_demand: f64,
    /// Every unique sink settled, so the sink-bounded cap armed.
    pub cap_armed: bool,
    /// Settled nodes above `max_sink_dist`; they carry no load and only fill
    /// `dist_cache` near pins.
    pub settle_above_sink: usize,
    /// Settled nodes with nonzero back-pass load.
    pub load_nonzero: usize,
    /// Settled nodes carrying at least `LOAD_MATERIAL_FRAC` of the net's demand.
    pub load_material: usize,
    /// Settled nodes an admissible Manhattan A* bound could have excluded.
    pub heuristic_prunable: usize,
}

/// Share of a net's demand below which a node's load cannot move the congestion
/// field. Diagnostic only.
const LOAD_MATERIAL_FRAC: f64 = 1e-6;

#[derive(Debug)]
struct Corridor {
    source_x: i32,
    source_y: i32,
    halo: i32,
    stretch: f64,
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CorridorSink {
    x: i32,
    y: i32,
    direct: i32,
}

/// Writes sinks into the caller's scratch vec.
fn build_corridor(
    network: &PipeNetwork,
    source_node: usize,
    sink_demands: &[(usize, f64)],
    sinks_out: &mut Vec<CorridorSink>,
) -> Option<Corridor> {
    let source = network.nodes.get(source_node)?;
    let mut min_x = source.tile_x;
    let mut max_x = source.tile_x;
    let mut min_y = source.tile_y;
    let mut max_y = source.tile_y;
    let mut max_direct = 0i32;

    sinks_out.clear();
    for &(node, demand) in sink_demands {
        if demand == 0.0 {
            continue;
        }
        let sink = network.nodes.get(node)?;
        min_x = min_x.min(sink.tile_x);
        max_x = max_x.max(sink.tile_x);
        min_y = min_y.min(sink.tile_y);
        max_y = max_y.max(sink.tile_y);
        let direct = manhattan_xy(source.tile_x, source.tile_y, sink.tile_x, sink.tile_y).max(1);
        max_direct = max_direct.max(direct);
        sinks_out.push(CorridorSink {
            x: sink.tile_x,
            y: sink.tile_y,
            direct,
        });
    }

    if sinks_out.is_empty() {
        return None;
    }

    let params = corridor_params();
    let rel_halo = (max_direct * params.rel_num + params.rel_den - 1) / params.rel_den;
    let halo = params.min_halo.max(rel_halo).min(params.max_halo);
    Some(Corridor {
        source_x: source.tile_x,
        source_y: source.tile_y,
        halo,
        stretch: params.stretch,
        min_x: (min_x - halo).max(0),
        max_x: (max_x + halo).min(network.width - 1),
        min_y: (min_y - halo).max(0),
        max_y: (max_y + halo).min(network.height - 1),
    })
}

impl Corridor {
    #[inline]
    fn contains_xy(&self, tx: i32, ty: i32, sinks: &[CorridorSink]) -> bool {
        if tx < self.min_x || tx > self.max_x || ty < self.min_y || ty > self.max_y {
            return false;
        }
        let via_src = manhattan_xy(self.source_x, self.source_y, tx, ty);
        let bound = self.halo as f64;
        for sink in sinks {
            let via = via_src + manhattan_xy(tx, ty, sink.x, sink.y);
            if (via as f64) <= self.stretch * (sink.direct as f64) + bound {
                return true;
            }
        }
        false
    }
}

#[inline]
fn manhattan_xy(ax: i32, ay: i32, bx: i32, by: i32) -> i32 {
    (ax - bx).abs() + (ay - by).abs()
}

pub fn dijkstra_single_source(
    network: &PipeNetwork,
    source_node: usize,
    edge_cost: impl Fn(&Pipe) -> f64,
    dist_out: &mut [f64],
) -> usize {
    dist_out.fill(f64::INFINITY);
    if source_node >= dist_out.len() {
        return 0;
    }
    dist_out[source_node] = 0.0;

    let mut heap = BinaryHeap::new();
    heap.push(HeapEntry {
        dist: 0.0,
        node: source_node,
    });

    let mut heap_pops = 0usize;
    while let Some(HeapEntry {
        dist: cur_dist,
        node,
    }) = heap.pop()
    {
        heap_pops += 1;
        if cur_dist > dist_out[node] {
            continue;
        }
        let adj = &network.flat_adjacency;
        for e in adj.range(node) {
            let next = adj.neighbors[e] as usize;
            let cost = edge_cost(&network.pipes[adj.pipe_idx[e] as usize]);
            if !cost.is_finite() || cost <= 0.0 {
                continue;
            }
            let candidate = cur_dist + cost;
            if candidate < dist_out[next] {
                dist_out[next] = candidate;
                heap.push(HeapEntry {
                    dist: candidate,
                    node: next,
                });
            }
        }
    }
    heap_pops
}

#[inline(never)]
/// Minimum cost of any tile-changing edge. A span pipe crosses several tiles in
/// one edge, so `M * this` lower-bounds a path of `M` tile-changing edges, not a
/// path crossing `M` tiles. Sampled at the first call, where congestion is
/// lowest; costs only grow afterwards. Diagnostic only.
fn min_inter_tile_cost(network: &PipeNetwork) -> u32 {
    static MIN: OnceLock<u32> = OnceLock::new();
    *MIN.get_or_init(|| {
        let adj = &network.flat_adjacency;
        let mut m = u32::MAX;
        for node in 0..network.nodes.len() {
            let here = &network.nodes[node];
            for e in adj.range(node) {
                let nb = &network.nodes[adj.neighbors[e] as usize];
                if nb.tile_x != here.tile_x || nb.tile_y != here.tile_y {
                    m = m.min(adj.cost_int[e]);
                }
            }
        }
        m
    })
}

struct DijkstraOutcome {
    heap_pops: usize,
    cap_armed: bool,
    settle_above_sink: usize,
    heuristic_prunable: usize,
}

/// Fused binary-heap Dijkstra and Dial forward pass: a settled node pulls
/// `path_weight` from upstream-settled neighbours in the same edge loop. A heap,
/// not distance buckets, because BPR pushes integer costs past 10⁷.
fn dijkstra_and_forward(
    network: &PipeNetwork,
    source_node: usize,
    sink_nodes: &[usize],
    ws: &mut PathSolverWorkspace,
    use_corridor: bool,
) -> DijkstraOutcome {
    use super::network::DIST_SCALE;
    let inv_scale = 1.0 / DIST_SCALE;

    let dist_int = &mut ws.dist_int;
    let settle_order = &mut ws.settle_order;
    let path_weight = &mut ws.path_weight;
    let in_corridor = &ws.in_corridor;
    let adj = &network.flat_adjacency;
    let adj_neighbors = adj.neighbors.as_slice();
    let adj_cost_int = adj.cost_int.as_slice();
    let adj_offsets = adj.offsets.as_slice();
    let heap = &mut ws.heap;
    let touched = &mut ws.touched_nodes;
    heap.clear();

    if dist_int[source_node] == u32::MAX {
        touched.push(source_node);
    }
    dist_int[source_node] = 0;
    path_weight[source_node] = 1.0;
    heap.push(HeapEntry {
        dist: 0.0,
        node: source_node,
    });

    // Stop once every sink is settled and the slack past the farthest one is
    // spent; `dist_int[sink] != u32::MAX` doubles as the settled flag.
    let n_sinks = sink_nodes.len();
    let mut sinks_settled = 0usize;
    let mut max_sink_dist: u32 = 0;
    let cache_slack = cache_slack_int();
    let mut max_dist_cap: u32 = u32::MAX;

    let mut pops = 0usize;

    while let Some(HeapEntry { dist: cur_f, node }) = heap.pop() {
        // `cost_int < 2^31` keeps the sum integer-exact in f64.
        let cur = cur_f as u32;
        if cur > max_dist_cap {
            break;
        }
        // Stale entry: a later push shortened this node's dist.
        if dist_int[node] < cur {
            continue;
        }
        pops += 1;
        settle_order.push(node);

        if sinks_settled < n_sinks {
            for &sink in sink_nodes {
                if sink == node {
                    sinks_settled += 1;
                    if cur > max_sink_dist {
                        max_sink_dist = cur;
                    }
                    break;
                }
            }
            if sinks_settled == n_sinks && max_dist_cap == u32::MAX {
                max_dist_cap = max_sink_dist.saturating_add(cache_slack);
            }
        }

        // The source starts at 1.0, every other node at 0.0 from `begin_net`.
        let mut acc_weight = path_weight[node];
        // Beyond the last sink only distance labels are needed for placement.
        // Dial flow follows strictly decreasing labels on the way back.
        let labels_only = sinks_settled == n_sinks && cur > max_sink_dist;

        let edge_start = adj_offsets[node] as usize;
        let edge_end = adj_offsets[node + 1] as usize;
        for e in edge_start..edge_end {
            let neighbour = adj_neighbors[e] as usize;
            if use_corridor && !in_corridor[neighbour] {
                continue;
            }
            let cost_int = adj_cost_int[e];

            let neigh_dist_int = dist_int[neighbour];
            if neigh_dist_int < cur {
                if labels_only {
                    continue;
                }
                // Upstream settled predecessor.
                let neigh_weight = path_weight[neighbour];
                if neigh_weight > 0.0 && neigh_weight.is_finite() {
                    let likelihood = link_likelihood_from_ints(neigh_dist_int, cur, cost_int);
                    if likelihood > 0.0 {
                        acc_weight += neigh_weight * likelihood;
                    }
                }
            } else {
                // Not yet settled, or an equal-distance tie: relax.
                let candidate = cur.saturating_add(cost_int);
                if candidate < neigh_dist_int {
                    if neigh_dist_int == u32::MAX {
                        // First write for this net: remember it so `begin_net`
                        // resets it even if we break before it settles.
                        touched.push(neighbour);
                    }
                    dist_int[neighbour] = candidate;
                    heap.push(HeapEntry {
                        dist: candidate as f64,
                        node: neighbour,
                    });
                }
            }
        }

        path_weight[node] = acc_weight;
    }

    // Unvisited nodes keep INF.
    let mut above_sink = 0usize;
    let h_unit = min_inter_tile_cost(network);
    let mut heuristic_prunable = 0usize;
    for &node in settle_order.iter() {
        let d = dist_int[node];
        ws.dist[node] = d as f64 * inv_scale;
        if d > max_sink_dist {
            above_sink += 1;
        }
        // Could an admissible Manhattan bound have excluded this node?
        let here = &network.nodes[node];
        let mut reachable = false;
        for &sink in sink_nodes.iter() {
            let sd = dist_int[sink];
            if sd == u32::MAX {
                reachable = true;
                break;
            }
            let s_node = &network.nodes[sink];
            let manh = (here.tile_x - s_node.tile_x).unsigned_abs()
                + (here.tile_y - s_node.tile_y).unsigned_abs();
            let f = d.saturating_add(manh.saturating_mul(h_unit));
            if f <= sd.saturating_add(LIKELIHOOD_LUT_SIZE as u32) {
                reachable = true;
                break;
            }
        }
        if !reachable {
            heuristic_prunable += 1;
        }
    }

    DijkstraOutcome {
        heap_pops: pops,
        cap_armed: max_dist_cap != u32::MAX,
        settle_above_sink: above_sink,
        heuristic_prunable,
    }
}

/// `exp(-LOGIT_THETA · slack / DIST_SCALE)` with
/// `slack = dist_from_int + cost_int - dist_to_int`, non-negative by Dijkstra optimality.
#[inline]
pub(crate) fn link_likelihood_from_ints(
    dist_from_int: u32,
    dist_to_int: u32,
    cost_int: u32,
) -> f64 {
    let slack = dist_from_int
        .saturating_add(cost_int)
        .saturating_sub(dist_to_int);
    let idx = slack as usize;
    if idx < LIKELIHOOD_LUT_SIZE {
        LIKELIHOOD_LUT[idx] as f64
    } else {
        0.0
    }
}

/// Reference full Dijkstra for checking FSM equivalence.
#[cfg(test)]
pub(crate) fn dijkstra_single_source_for_test(network: &PipeNetwork, source: usize) -> Vec<u32> {
    let n = network.num_nodes();
    let mut dist = vec![u32::MAX; n];
    dist[source] = 0;
    let mut heap = BinaryHeap::new();
    heap.push(HeapEntry {
        dist: 0.0,
        node: source,
    });
    while let Some(HeapEntry { dist: d_f, node }) = heap.pop() {
        let cur = dist[node];
        let cur_f = cur as f64;
        if d_f > cur_f + 0.5 {
            continue;
        }
        let adj = &network.flat_adjacency;
        for e in adj.range(node) {
            let other = adj.neighbors[e] as usize;
            let cost = network.pipe_cost_int(adj.pipe_idx[e] as usize);
            let cand = cur.saturating_add(cost);
            if cand < dist[other] {
                dist[other] = cand;
                heap.push(HeapEntry {
                    dist: cand as f64,
                    node: other,
                });
            }
        }
    }
    dist
}

pub(crate) fn dial_logit_load(
    network: &PipeNetwork,
    source_node: usize,
    sink_demands: &[(usize, f64)],
    ws: &mut PathSolverWorkspace,
    collect_usage: bool,
) -> DialLogitResult {
    // Bounded corridor only: unreachable sinks surface as `missing_demand` and
    // `failures`, and get no `dist_cache` entry.
    let Some(corridor) = build_corridor(network, source_node, sink_demands, &mut ws.corridor_sinks)
    else {
        return DialLogitResult {
            heap_pops: 0,
            energy: 0.0,
            missing_demand: sink_demands.iter().map(|(_, d)| d.abs()).sum(),
            cap_armed: false,
            settle_above_sink: 0,
            load_nonzero: 0,
            load_material: 0,
            heuristic_prunable: 0,
        };
    };
    ws.mark_corridor(network, &corridor);
    dial_logit_load_inner(
        network,
        source_node,
        sink_demands,
        ws,
        collect_usage,
        true,
        use_union_usage(),
    )
}

fn dial_logit_load_inner(
    network: &PipeNetwork,
    source_node: usize,
    sink_demands: &[(usize, f64)],
    ws: &mut PathSolverWorkspace,
    collect_usage: bool,
    use_corridor: bool,
    union_usage: bool,
) -> DialLogitResult {
    // Sinks are deduped: the cap arms when `sinks_settled` reaches the unique
    // node count, so duplicates would leave Dijkstra unbounded.
    ws.sink_nodes_scratch.clear();
    ws.sink_nodes_scratch.reserve(sink_demands.len());
    for &(node, _) in sink_demands {
        ws.sink_nodes_scratch.push(node);
    }
    ws.sink_nodes_scratch.sort_unstable();
    ws.sink_nodes_scratch.dedup();
    let DijkstraOutcome {
        heap_pops,
        cap_armed,
        settle_above_sink,
        heuristic_prunable,
    } = if use_fsm() {
        // FSM is unbounded and ignores the sink list.
        let pops = super::fsm::fsm_dist_and_forward(network, source_node, ws, use_corridor);
        DijkstraOutcome {
            heap_pops: pops,
            cap_armed: false,
            settle_above_sink: 0,
            heuristic_prunable: 0,
        }
    } else {
        let sinks = std::mem::take(&mut ws.sink_nodes_scratch);
        let outcome = dijkstra_and_forward(network, source_node, &sinks, ws, use_corridor);
        ws.sink_nodes_scratch = sinks;
        outcome
    };

    let adj = &network.flat_adjacency;
    let adj_neighbors = adj.neighbors.as_slice();
    let adj_pipe_idx = adj.pipe_idx.as_slice();
    let adj_cost_int = adj.cost_int.as_slice();
    let adj_offsets = adj.offsets.as_slice();
    let n_settled = ws.settle_order.len();

    // Per-net energy `Σ demand * label`; R_eff labels blend wirelength and congestion.
    let mut energy = 0.0;
    let mut missing_demand = 0.0;
    for &(node, demand) in sink_demands {
        if demand == 0.0 {
            continue;
        }
        let label = ws.dist[node];
        let weight = ws.path_weight[node];
        if !label.is_finite() || weight <= 0.0 || !weight.is_finite() {
            missing_demand += demand.abs();
            continue;
        }
        ws.node_load[node] += demand;
        energy += demand * label;
    }

    if collect_usage && union_usage {
        // Union accounting: walk each sink back along its canonical tight
        // predecessor and book each edge once. Each node has one parent, so
        // meeting a booked edge means the rest of the path is booked.
        let sinks = std::mem::take(&mut ws.sink_nodes_scratch);
        for &sink in &sinks {
            if !ws.dist[sink].is_finite() {
                continue;
            }
            let mut node = sink;
            while node != source_node {
                let node_dist = ws.dist_int[node];
                if node_dist == u32::MAX {
                    break;
                }
                let edge_start = adj_offsets[node] as usize;
                let edge_end = adj_offsets[node + 1] as usize;
                let mut parent = None;
                for e in edge_start..edge_end {
                    let pred = adj_neighbors[e] as usize;
                    if use_corridor && !ws.in_corridor[pred] {
                        continue;
                    }
                    let pred_dist = ws.dist_int[pred];
                    // Tight edge: this predecessor is on a shortest path.
                    if pred_dist != u32::MAX && pred_dist + adj_cost_int[e] == node_dist {
                        parent = Some((pred, adj_pipe_idx[e] as usize));
                        break;
                    }
                }
                let Some((pred, pipe_idx)) = parent else {
                    // Integer labels guarantee a tight predecessor; none means
                    // labels and graph disagree, and breaking would under-count.
                    panic!(
                        "union backtrack: settled node {node} (dist_int {}) has no tight \
                         predecessor while walking from sink {sink}",
                        ws.dist_int[node]
                    );
                };
                if !ws.record_edge_union(pipe_idx) {
                    break;
                }
                node = pred;
            }
        }
        ws.sink_nodes_scratch = sinks;

        return DialLogitResult {
            heap_pops,
            energy,
            missing_demand,
            cap_armed,
            settle_above_sink,
            load_nonzero: 0,
            load_material: 0,
            heuristic_prunable: 0,
        };
    }

    // Backward pass in the integer-slack domain: one LUT hit per edge.
    let material_cut = LOAD_MATERIAL_FRAC * sink_demands.iter().map(|&(_, d)| d.abs()).sum::<f64>();
    let mut load_nonzero = 0usize;
    let mut load_material = 0usize;

    // Labels above the farthest settled sink carry no demand.
    let load_end = if cap_armed {
        n_settled - settle_above_sink
    } else {
        n_settled
    };
    for i in (0..load_end).rev() {
        let node = ws.settle_order[i];
        let load = ws.node_load[node];
        if load != 0.0 {
            load_nonzero += 1;
            if load.abs() >= material_cut {
                load_material += 1;
            }
        }
        let node_weight = ws.path_weight[node];
        if load == 0.0 || node_weight <= 0.0 || !node_weight.is_finite() {
            continue;
        }
        let node_dist = ws.dist_int[node];
        if node_dist == u32::MAX {
            continue;
        }
        let edge_start = adj_offsets[node] as usize;
        let edge_end = adj_offsets[node + 1] as usize;
        for e in edge_start..edge_end {
            let pred = adj_neighbors[e] as usize;
            if use_corridor && !ws.in_corridor[pred] {
                continue;
            }
            let pred_dist = ws.dist_int[pred];
            // Strictly-upstream predecessor only. Unsettled preds carry
            // `u32::MAX` and fail the `<` test naturally.
            if pred_dist >= node_dist {
                continue;
            }
            let cost_int = adj_cost_int[e];
            let likelihood = link_likelihood_from_ints(pred_dist, node_dist, cost_int);
            if likelihood <= 0.0 {
                continue;
            }
            let pred_weight = ws.path_weight[pred];
            let share = pred_weight * likelihood / node_weight;
            if share <= 0.0 || !share.is_finite() {
                continue;
            }
            let flow = load * share;
            ws.node_load[pred] += flow;
            if collect_usage {
                let pipe_idx = adj_pipe_idx[e] as usize;
                ws.record_edge_usage(pipe_idx, flow);
            }
        }
    }

    DialLogitResult {
        heap_pops,
        energy,
        missing_demand,
        cap_armed,
        settle_above_sink,
        load_nonzero,
        load_material,
        heuristic_prunable,
    }
}

/// Uniform (source, sinks) pairs read the displacement table; the rest fall
/// through to `dial_logit_load`. `DisplacementSparse` also sends nets whose
/// L-paths touch a hot pipe down the slow path.
pub(crate) fn dial_logit_load_dispatch(
    network: &PipeNetwork,
    source_node: usize,
    sink_demands: &[(usize, f64)],
    ws: &mut PathSolverWorkspace,
    collect_usage: bool,
    displacement: Option<&super::displacement::DisplacementTable>,
    graph_model: super::config::GraphModel,
) -> DialLogitResult {
    use super::config::GraphModel;
    let fast_enabled = matches!(
        graph_model,
        GraphModel::DisplacementPure | GraphModel::DisplacementSparse
    );
    if fast_enabled {
        if let Some(disp) = displacement {
            if disp.is_uniform_pair(network, source_node, sink_demands) {
                let sparse = graph_model == GraphModel::DisplacementSparse;
                if let Some(result) = dial_logit_displacement(
                    network,
                    source_node,
                    sink_demands,
                    ws,
                    collect_usage,
                    disp,
                    sparse,
                ) {
                    return result;
                }
                // The bailed attempt published nothing: its usage lives only
                // in the workspace, which `begin_net` clears before the retry.
                ws.begin_net();
            }
        }
    }
    dial_logit_load(network, source_node, sink_demands, ws, collect_usage)
}

/// Fills labels within the displacement radius from D_ref and splats sink demand
/// on an east-then-south L-path. `None` means bail to `dial_logit_load`.
fn dial_logit_displacement(
    network: &PipeNetwork,
    source_node: usize,
    sink_demands: &[(usize, f64)],
    ws: &mut PathSolverWorkspace,
    collect_usage: bool,
    disp: &super::displacement::DisplacementTable,
    sparse_correction: bool,
) -> Option<DialLogitResult> {
    let width = network.width;
    let height = network.height;
    let n_nodes = network.nodes.len();
    if (width as usize).checked_mul(height as usize) != Some(n_nodes) {
        return None;
    }
    let src_node = network.nodes.get(source_node)?;
    let src_x = src_node.tile_x;
    let src_y = src_node.tile_y;

    if sparse_correction && any_hot_pipe_on_l_paths(network, src_x, src_y, sink_demands) {
        return None;
    }

    let r = disp.radius;
    let inv_scale = 1.0 / DIST_SCALE;
    for dy in -r..=r {
        let ny = src_y + dy;
        if ny < 0 || ny >= height {
            continue;
        }
        for dx in -r..=r {
            let nx = src_x + dx;
            if nx < 0 || nx >= width {
                continue;
            }
            let Some(d_int) = disp.lookup(dx, dy) else {
                continue;
            };
            let node_idx = (ny * width + nx) as usize;
            if node_idx >= n_nodes {
                continue;
            }
            if ws.dist_int[node_idx] != u32::MAX {
                continue;
            }
            ws.dist_int[node_idx] = d_int;
            ws.dist[node_idx] = (d_int as f64) * inv_scale;
            ws.path_weight[node_idx] = 1.0;
            ws.settle_order.push(node_idx);
        }
    }

    let mut energy = 0.0;
    let mut missing_demand = 0.0;
    for &(node, demand) in sink_demands {
        if demand == 0.0 {
            continue;
        }
        let label = ws.dist[node];
        if !label.is_finite() {
            missing_demand += demand.abs();
            continue;
        }
        energy += demand * label;
    }

    if collect_usage {
        for &(sink_node, demand) in sink_demands {
            if demand == 0.0 {
                continue;
            }
            let Some(sink) = network.nodes.get(sink_node) else {
                continue;
            };
            let dx = sink.tile_x - src_x;
            let dy = sink.tile_y - src_y;
            splat_l_path(network, src_x, src_y, dx, dy, demand, ws);
        }
    }

    Some(DialLogitResult {
        heap_pops: 0,
        energy,
        missing_demand,
        cap_armed: true,
        // Displacement fast path never runs Dijkstra, so there is no tail.
        settle_above_sink: 0,
        load_nonzero: 0,
        load_material: 0,
        heuristic_prunable: 0,
    })
}

/// East-then-south L-path from (src_x, src_y) to (src_x + dx, src_y + dy).
fn splat_l_path(
    network: &PipeNetwork,
    src_x: i32,
    src_y: i32,
    dx: i32,
    dy: i32,
    demand: f64,
    ws: &mut PathSolverWorkspace,
) {
    let width = network.width;
    let tile_grid = &network.tile_grid;
    let step_x = dx.signum();
    let step_y = dy.signum();

    let mut cx = src_x;
    for _ in 0..dx.abs() {
        let tile_x = if step_x > 0 { cx } else { cx - 1 };
        if tile_x >= 0 && tile_x < width - 1 {
            let slot = (src_y * width + tile_x) as usize;
            if slot < tile_grid.pipe_e.len() {
                let pipe_idx = tile_grid.pipe_e[slot];
                if pipe_idx != u32::MAX {
                    ws.record_edge_usage(pipe_idx as usize, demand);
                }
            }
        }
        cx += step_x;
    }
    let mut cy = src_y;
    let fx = src_x + dx;
    for _ in 0..dy.abs() {
        let tile_y = if step_y > 0 { cy } else { cy - 1 };
        if tile_y >= 0 && tile_y < network.height - 1 {
            let slot = (tile_y * width + fx) as usize;
            if slot < tile_grid.pipe_s.len() {
                let pipe_idx = tile_grid.pipe_s[slot];
                if pipe_idx != u32::MAX {
                    ws.record_edge_usage(pipe_idx as usize, demand);
                }
            }
        }
        cy += step_y;
    }
}

const HOT_PIPE_RATIO_NUM: u32 = 6;
const HOT_PIPE_RATIO_DEN: u32 = 5;

/// True if any pipe on the L-paths costs more than 1.2 × its base.
fn any_hot_pipe_on_l_paths(
    network: &PipeNetwork,
    src_x: i32,
    src_y: i32,
    sink_demands: &[(usize, f64)],
) -> bool {
    let width = network.width;
    let tile_grid = &network.tile_grid;
    let pipes = &network.pipes;
    let cost_int = &network.pipe_costs_int;
    let hot = |pipe_idx: u32| -> bool {
        if pipe_idx == u32::MAX {
            return false;
        }
        let idx = pipe_idx as usize;
        let pipe = &pipes[idx];
        let base_int = (pipe.base_resistance * DIST_SCALE).max(1.0) as u32;
        let threshold = base_int.saturating_mul(HOT_PIPE_RATIO_NUM) / HOT_PIPE_RATIO_DEN;
        cost_int.get(idx).copied().unwrap_or(0) > threshold
    };
    for &(sink_node, demand) in sink_demands {
        if demand == 0.0 {
            continue;
        }
        let Some(sink) = network.nodes.get(sink_node) else {
            continue;
        };
        let dx = sink.tile_x - src_x;
        let dy = sink.tile_y - src_y;
        let step_x = dx.signum();
        let step_y = dy.signum();
        let mut cx = src_x;
        for _ in 0..dx.abs() {
            let tx = if step_x > 0 { cx } else { cx - 1 };
            if tx >= 0 && tx < width - 1 {
                let slot = (src_y * width + tx) as usize;
                if slot < tile_grid.pipe_e.len() && hot(tile_grid.pipe_e[slot]) {
                    return true;
                }
            }
            cx += step_x;
        }
        let mut cy = src_y;
        let fx = src_x + dx;
        for _ in 0..dy.abs() {
            let ty = if step_y > 0 { cy } else { cy - 1 };
            if ty >= 0 && ty < network.height - 1 {
                let slot = (ty * width + fx) as usize;
                if slot < tile_grid.pipe_s.len() && hot(tile_grid.pipe_s[slot]) {
                    return true;
                }
            }
            cy += step_y;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placer::opt_trans::network::{Direction, Node, PipeType};

    /// Y-shaped net: driver at 0, trunk 0->1, then branches 1->2 and 1->3.
    /// Pipe indices are the edge order below: 0=trunk, 1=left, 2=right.
    fn y_network() -> PipeNetwork {
        test_network(4, &[(0, 1, 1.0), (1, 2, 1.0), (1, 3, 1.0)])
    }

    fn solve_y(union_usage: bool) -> Vec<f64> {
        let network = y_network();
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        ws.begin_net();
        // Two sinks, conserved injection split 1/K as the flow model requires.
        let sinks = [(2usize, 0.5f64), (3usize, 0.5f64)];
        dial_logit_load_inner(&network, 0, &sinks, &mut ws, true, false, union_usage);
        let mut usage = vec![0.0; network.num_pipes()];
        for &(pipe, load) in ws.edge_flows() {
            usage[pipe as usize] += load;
        }
        usage
    }

    /// The broadcast paradox, made concrete. Under conserved flow the trunk
    /// is right and both branches are under-counted by K=2. The union books
    /// what the router will actually consume: three wires, one each.
    #[test]
    fn union_counts_every_tree_edge_once() {
        let flow = solve_y(false);
        let union = solve_y(true);

        // Conserved flow: trunk carries the whole net, each branch half of it.
        assert!(
            (flow[0] - 1.0).abs() < 1e-9,
            "trunk under flow = {}",
            flow[0]
        );
        assert!(
            (flow[1] - 0.5).abs() < 1e-9,
            "branch under flow = {}",
            flow[1]
        );
        assert!(
            (flow[2] - 0.5).abs() < 1e-9,
            "branch under flow = {}",
            flow[2]
        );

        // Union: every edge of the tree is one physical wire.
        for (pipe, u) in union.iter().enumerate() {
            assert!(
                (u - 1.0).abs() < 1e-9,
                "pipe {} booked {} under union, expected 1.0",
                pipe,
                u
            );
        }
    }

    /// The trunk is on the path of BOTH sinks. Union means once, not twice —
    /// otherwise the shared segment would be over-priced by K, which is the
    /// opposite failure of the same paradox.
    #[test]
    fn shared_trunk_is_not_double_booked() {
        let union = solve_y(true);
        assert!(
            (union[0] - 1.0).abs() < 1e-9,
            "trunk booked {} for a 2-sink net; union must count it once",
            union[0]
        );
    }

    /// Union usage must not depend on how demand was split across sinks:
    /// occupancy is a property of the tree, not of the injection value.
    #[test]
    fn union_usage_is_independent_of_injection_value() {
        let network = y_network();
        let mut out = Vec::new();
        for per_sink in [0.5, 1.0, 7.0] {
            let mut ws = PathSolverWorkspace::new(network.num_nodes());
            ws.begin_net();
            let sinks = [(2usize, per_sink), (3usize, per_sink)];
            dial_logit_load_inner(&network, 0, &sinks, &mut ws, true, false, true);
            let mut usage = vec![0.0; network.num_pipes()];
            for &(pipe, load) in ws.edge_flows() {
                usage[pipe as usize] += load;
            }
            out.push(usage);
        }
        assert_eq!(out[0], out[1], "injection 0.5 vs 1.0 changed union usage");
        assert_eq!(out[1], out[2], "injection 1.0 vs 7.0 changed union usage");
    }

    /// A single-sink net is the K=1 case where flow and union agree exactly.
    #[test]
    fn union_and_flow_agree_at_fanout_one() {
        let network = test_network(3, &[(0, 1, 1.0), (1, 2, 1.0)]);
        let mut results = Vec::new();
        for union_usage in [false, true] {
            let mut ws = PathSolverWorkspace::new(network.num_nodes());
            ws.begin_net();
            dial_logit_load_inner(
                &network,
                0,
                &[(2usize, 1.0f64)],
                &mut ws,
                true,
                false,
                union_usage,
            );
            let mut usage = vec![0.0; network.num_pipes()];
            for &(pipe, load) in ws.edge_flows() {
                usage[pipe as usize] += load;
            }
            results.push(usage);
        }
        for pipe in 0..2 {
            assert!(
                (results[0][pipe] - results[1][pipe]).abs() < 1e-9,
                "pipe {}: flow {} != union {} at fanout 1",
                pipe,
                results[0][pipe],
                results[1][pipe]
            );
        }
    }

    fn test_network(n_nodes: usize, edges: &[(usize, usize, f64)]) -> PipeNetwork {
        let nodes: Vec<Node> = (0..n_nodes)
            .map(|i| Node {
                tile_x: i as i32,
                tile_y: 0,
                pressure: 0.0,
            })
            .collect();
        let mut pipes = Vec::new();
        for &(from, to, cost) in edges {
            pipes.push(Pipe {
                from: from as u32,
                to: to as u32,
                base_resistance: cost,
                capacity: 10.0,
                net_count: 0.0,
                eff_conductance: 1.0 / cost,
                pipe_type: PipeType::InterTile(Direction::East),
            });
        }
        let pipe_costs: Vec<f64> = pipes
            .iter()
            .map(|p| 1.0 / p.eff_conductance.max(1e-12))
            .collect();
        let pipe_costs_int: Vec<u32> = pipe_costs
            .iter()
            .map(|&c| ((c * crate::placer::opt_trans::network::DIST_SCALE).round() as u32).max(1))
            .collect();
        let tile_grid =
            crate::placer::opt_trans::network::TileGrid::build(&pipes, &nodes, n_nodes as i32, 1);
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
            width: n_nodes as i32,
            height: 1,
            x0: 0,
            y0: 0,
            zero_bel_tiles: 0,
            total_bels: n_nodes,
            coarsen: 1,
        };
        net.refresh_flat_edge_costs();
        net
    }

    /// Materialise the workspace's sparse edge usage as a dense per-pipe
    /// array so these tests can keep asserting on pipe indices.
    fn dense_usage(ws: &PathSolverWorkspace, n_pipes: usize) -> Vec<f64> {
        let mut usage = vec![0.0f64; n_pipes];
        for &(pipe, flow) in ws.edge_flows() {
            usage[pipe as usize] += flow;
        }
        usage
    }

    #[test]
    fn dial_single_path_loads_all_demand() {
        let network = test_network(3, &[(0, 1, 1.0), (1, 2, 1.0)]);
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        ws.begin_net();
        let result = dial_logit_load(&network, 0, &[(2, 1.0)], &mut ws, true);
        let usage = dense_usage(&ws, network.num_pipes());

        assert_eq!(result.missing_demand, 0.0);
        assert!((usage[0] - 1.0).abs() < 1e-12);
        assert!((usage[1] - 1.0).abs() < 1e-12);
        assert!((ws.dist[2] - 2.0).abs() < 1e-12);
    }

    #[test]
    fn dial_equal_cost_diamond_splits_evenly() {
        let network = test_network(4, &[(0, 1, 1.0), (1, 3, 1.0), (0, 2, 1.0), (2, 3, 1.0)]);
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        ws.begin_net();
        let result = dial_logit_load(&network, 0, &[(3, 1.0)], &mut ws, true);
        let usage = dense_usage(&ws, network.num_pipes());

        assert_eq!(result.missing_demand, 0.0);
        for u in usage {
            assert!((u - 0.5).abs() < 1e-12);
        }
        // `ws.dist[3]` is the pure Dijkstra shortest-path distance; both arms
        // of the diamond cost 2, so label = 2 regardless of demand split.
        assert!((ws.dist[3] - 2.0).abs() < 1e-12);
        assert!((result.energy - 2.0).abs() < 1e-12);
    }

    #[test]
    fn dial_unequal_cost_diamond_prefers_cheaper_branch() {
        let network = test_network(4, &[(0, 1, 1.0), (1, 3, 1.0), (0, 2, 1.0), (2, 3, 2.0)]);
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        ws.begin_net();
        let result = dial_logit_load(&network, 0, &[(3, 1.0)], &mut ws, true);
        let usage = dense_usage(&ws, network.num_pipes());

        assert_eq!(result.missing_demand, 0.0);
        assert!(usage[0] > usage[2]);
        assert!(usage[1] > usage[3]);
        let total_into_sink = usage[1] + usage[3];
        assert!((total_into_sink - 1.0).abs() < 1e-12);
    }

    #[test]
    fn dial_reports_unreachable_sink_demand() {
        let network = test_network(3, &[(0, 1, 1.0)]);
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        ws.begin_net();
        let result = dial_logit_load(&network, 0, &[(2, 1.5)], &mut ws, true);
        let usage = dense_usage(&ws, network.num_pipes());

        assert_eq!(result.missing_demand, 1.5);
        assert_eq!(usage[0], 0.0);
    }

    /// A workspace is pooled per thread, so anything it sizes by the pipe
    /// count is paid `threads` times over. Solving the same net on a network
    /// with 20 000 more pipes elsewhere must leave it exactly as large.
    #[test]
    fn workspace_does_not_scale_with_pipe_count() {
        let chain = [(0, 1, 1.0), (1, 2, 1.0), (2, 3, 1.0)];
        let mut crowded = chain.to_vec();
        crowded.extend(std::iter::repeat_n((4, 5, 1.0), 20_000));
        let mut bytes = Vec::new();
        for edges in [&chain[..], &crowded[..]] {
            let network = test_network(6, edges);
            let mut ws = PathSolverWorkspace::new(network.num_nodes());
            ws.begin_net();
            dial_logit_load(&network, 0, &[(3, 1.0)], &mut ws, true);
            assert_eq!(dense_usage(&ws, network.num_pipes())[..3], [1.0, 1.0, 1.0]);
            bytes.push(ws.heap_bytes());
        }
        assert_eq!(bytes[0], bytes[1]);
    }
}
