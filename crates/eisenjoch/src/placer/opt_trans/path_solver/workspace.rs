//! Reusable per-thread state of the per-net path solves.

use std::collections::BinaryHeap;
use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

use rustc_hash::FxHashMap;

use super::corridor::CorridorSink;
use super::HeapEntry;

pub(in super::super) struct PathSolverWorkspace {
    /// Real-valued copy of `dist_int` for the settled nodes.
    pub(in super::super) dist: Vec<f64>,
    /// `u32::MAX` means unreached.
    pub(in super::super) dist_int: Vec<u32>,
    /// Dial forward weight at each reached node.
    pub(in super::super) path_weight: Vec<f64>,
    /// Dial backward demand loaded through each reached node.
    pub(super) node_load: Vec<f64>,
    /// This net's `(pipe, flow)` in first-touch order, sized by what the net
    /// reached rather than the chip, since a workspace exists per thread.
    edge_flow: Vec<(u32, f64)>,
    /// Index into `edge_flow` by pipe, for nets that touch a pipe more than once.
    edge_slot: FxHashMap<u32, u32>,
    /// Settle order, hence ascending distance.
    pub(in super::super) settle_order: Vec<usize>,
    /// Every node whose `dist_int` this net wrote, settled or not. Sink-bounded
    /// termination leaves relaxed nodes in the heap, so resetting only
    /// `settle_order` would leak their labels into the next net.
    pub(super) touched_nodes: Vec<usize>,
    /// Reset sparsely through `corridor_marked`.
    pub(in super::super) in_corridor: Vec<bool>,
    /// The corridor nodes in ascending order.
    pub(in super::super) corridor_marked: Vec<usize>,
    /// Long pipes with both ends in the corridor, listed for fast sweeping only.
    pub(in super::super) corridor_long_pipes: Vec<u32>,
    pub(super) corridor_sinks: Vec<CorridorSink>,
    /// The net's distinct sink nodes.
    pub(super) sink_nodes: Vec<usize>,
    /// Pin tiles for the radius filter on the stored labels.
    pub(in super::super) pin_xy_scratch: Vec<(i32, i32)>,
    pub(super) heap: BinaryHeap<HeapEntry>,
}

impl PathSolverWorkspace {
    pub(in super::super) fn new(n_nodes: usize) -> Self {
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
            corridor_long_pipes: Vec::with_capacity(64),
            corridor_sinks: Vec::with_capacity(16),
            sink_nodes: Vec::with_capacity(16),
            pin_xy_scratch: Vec::with_capacity(16),
            heap: BinaryHeap::with_capacity(4096),
        }
    }

    /// Sparse reset of the previous solve's state.
    pub(super) fn begin_net(&mut self) {
        let settled_without_relaxing = self.settle_order.iter();
        for &node in self.touched_nodes.iter().chain(settled_without_relaxing) {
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
        self.corridor_long_pipes.clear();
        self.corridor_sinks.clear();
        self.heap.clear();
    }

    /// Books one unit on `pipe_idx` unless this net has already used it, and
    /// returns whether it booked.
    pub(super) fn record_edge_union(&mut self, pipe_idx: usize) -> bool {
        let slot = self.edge_flow.len() as u32;
        let is_new = self.edge_slot.insert(pipe_idx as u32, slot).is_none();
        if is_new {
            self.edge_flow.push((pipe_idx as u32, 1.0));
        }
        is_new
    }

    pub(in super::super) fn record_edge_usage(&mut self, pipe_idx: usize, flow: f64) {
        let next_slot = self.edge_flow.len() as u32;
        let slot = *self.edge_slot.entry(pipe_idx as u32).or_insert(next_slot);
        if slot == next_slot {
            self.edge_flow.push((pipe_idx as u32, flow));
        } else {
            self.edge_flow[slot as usize].1 += flow;
        }
    }

    /// The current net's usage as `(pipe, flow)`, each pipe once, in the
    /// order the net first touched them.
    pub(in super::super) fn edge_flows(&self) -> &[(u32, f64)] {
        &self.edge_flow
    }

    /// Bytes held on the heap. Grows with the node count and with the largest
    /// net solved, never with the pipe count.
    pub(in super::super) fn heap_bytes(&self) -> usize {
        fn bytes<T>(buffer: &Vec<T>) -> usize {
            buffer.capacity() * size_of::<T>()
        }
        bytes(&self.dist)
            + bytes(&self.dist_int)
            + bytes(&self.path_weight)
            + bytes(&self.node_load)
            + bytes(&self.edge_flow)
            + self.edge_slot.capacity() * (size_of::<(u32, u32)>() + 1)
            + bytes(&self.settle_order)
            + bytes(&self.touched_nodes)
            + bytes(&self.in_corridor)
            + bytes(&self.corridor_marked)
            + bytes(&self.corridor_long_pipes)
            + bytes(&self.corridor_sinks)
            + bytes(&self.sink_nodes)
            + bytes(&self.pin_xy_scratch)
            + self.heap.capacity() * size_of::<HeapEntry>()
    }
}

/// Workspaces own per-node arrays, so they are reused rather than rebuilt per
/// task; only about one per thread is ever live.
pub(in super::super) struct WorkspacePool {
    free: Mutex<Vec<PathSolverWorkspace>>,
    n_nodes: usize,
}

impl WorkspacePool {
    pub(in super::super) fn new(n_nodes: usize) -> Self {
        Self {
            free: Mutex::new(Vec::new()),
            n_nodes,
        }
    }

    /// Pooled workspaces and the heap bytes they hold.
    pub(in super::super) fn pool_stats(&self) -> (usize, usize) {
        let free = self.free.lock().expect("workspace pool mutex poisoned");
        (
            free.len(),
            free.iter().map(PathSolverWorkspace::heap_bytes).sum(),
        )
    }

    /// Takes a workspace out of the pool, growing it if every one is in use.
    /// The guard puts it back when dropped.
    pub(in super::super) fn checkout(&self) -> WorkspaceGuard<'_> {
        let pooled = self
            .free
            .lock()
            .expect("workspace pool mutex poisoned")
            .pop();
        WorkspaceGuard {
            pool: self,
            ws: Some(pooled.unwrap_or_else(|| PathSolverWorkspace::new(self.n_nodes))),
        }
    }
}

pub(in super::super) struct WorkspaceGuard<'a> {
    pool: &'a WorkspacePool,
    ws: Option<PathSolverWorkspace>,
}

impl Deref for WorkspaceGuard<'_> {
    type Target = PathSolverWorkspace;
    fn deref(&self) -> &PathSolverWorkspace {
        self.ws.as_ref().expect("workspace taken")
    }
}

impl DerefMut for WorkspaceGuard<'_> {
    fn deref_mut(&mut self) -> &mut PathSolverWorkspace {
        self.ws.as_mut().expect("workspace taken")
    }
}

impl Drop for WorkspaceGuard<'_> {
    fn drop(&mut self) {
        let mut free = self
            .pool
            .free
            .lock()
            .expect("workspace pool mutex poisoned");
        free.extend(self.ws.take());
    }
}
