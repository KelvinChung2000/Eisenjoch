//! Per-pin routing nodes, the per-net terminal set, and the cached distance
//! fields a sweep scores moves against, plus the analytic-field knobs.

use crate::netlist::NetId;
use rustc_hash::FxHashMap;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(super) struct PinNode {
    pub(super) node: usize,
    pub(super) cell_idx: Option<usize>,
    pub(super) is_driver: bool,
    pub(super) is_fixed: bool,
}

/// Where a pin's position comes from. It is fixed while the sweep moves cells,
/// so an iteration refreshes `PinNode::node` in place instead of rebuilding
/// every `NetInfo`.
#[derive(Clone, Copy, Debug)]
pub(super) enum PinSource {
    /// Follows movable cell `idx`, offset by the cluster constraint for a child pin.
    Movable { idx: usize, off_x: f64, off_y: f64 },
    /// Bound to a BEL the sweep does not move.
    Fixed { x: f64, y: f64 },
}

impl PinSource {
    pub(super) fn cluster_offset(&self) -> Option<(f64, f64)> {
        match *self {
            Self::Movable { off_x, off_y, .. } if off_x != 0.0 || off_y != 0.0 => {
                Some((off_x, off_y))
            }
            _ => None,
        }
    }

    #[inline]
    pub(super) fn position(&self, cell_x: &[f64], cell_y: &[f64]) -> (f64, f64) {
        match *self {
            PinSource::Movable { idx, off_x, off_y } => (cell_x[idx] + off_x, cell_y[idx] + off_y),
            PinSource::Fixed { x, y } => (x, y),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct NetInfo {
    pub(super) net_id: NetId,
    /// Shared: the name breaks ties in the deterministic net sort, and
    /// re-allocating it every iteration cost more than the sort.
    pub(super) debug_name: Arc<str>,
    pub(super) pins: Vec<PinNode>,
    /// Aligned with `pins`.
    pub(super) pin_src: Vec<PinSource>,
    pub(super) has_fixed_pin: bool,
}

/// Sparse per-net distance labels: `rows[net_idx]` holds only nodes within
/// `cache_radius_tiles` of a pin, and absent nodes read as INFINITY. f32 is
/// ample for argmin selection.
pub(super) struct DistCache {
    /// A shared meeting point supplies the labels for drivers and sinks alike.
    pub(super) hub_labels: bool,
    pub(super) rows: Vec<FxHashMap<u32, f32>>,
    pub(super) n_nets: usize,
    pub(super) n_nodes: usize,
    /// Per-net `net_path_weight`, hoisted out of the candidate loop because it
    /// depends only on the net.
    pub(super) path_weight: Vec<f64>,
    /// 1-Steiner centroids in network grid coords; zeros when `steiner_weight == 0.0`.
    pub(super) steiner_cx: Vec<f64>,
    pub(super) steiner_cy: Vec<f64>,
    /// `mst_neighbors[net_idx][pin_idx]` lists the pins sharing an MST edge with
    /// that pin; empty when `mst_edge_weight == 0.0`.
    pub(super) mst_neighbors: Vec<Vec<Vec<u16>>>,
    /// Per-node Lagrangian multiplier on tile capacity, fed by
    /// `MuxSlotTracker::drain_rejection_pressure`; zero when `tile_pressure_weight == 0.0`.
    pub(super) tile_pressure: Vec<f64>,
    /// Network grid width, to convert node indices without the network. Zero
    /// until `calibrate_analytic` runs.
    width: usize,
    /// Per-net cost per tile of Manhattan distance from the driver, fitted to the
    /// last refresh's labels; `NaN` where nothing could be fitted.
    analytic_k: Vec<f32>,
    /// Per-net driver node, `u32::MAX` where the net has none.
    analytic_driver: Vec<u32>,
}

/// `EISENJOCH_OT_ANALYTIC_DIST=1` serves `DistCache::get` from
/// `k * manhattan(driver, node)` instead of the stored labels. Only meaningful
/// under a bounded `EISENJOCH_OT_BPR_CAP`.
pub(super) fn analytic_dist() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    let forced = *ON.get_or_init(|| crate::env::flag("EISENJOCH_OT_ANALYTIC_DIST"));
    forced || ANALYTIC_PHASE.load(std::sync::atomic::Ordering::Relaxed)
}

/// True inside the leading analytic phase, where no Dijkstra runs.
pub(super) static ANALYTIC_PHASE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// `EISENJOCH_OT_ANALYTIC_UNTIL`: leading outer iterations run on the analytic
/// field with the per-net solve skipped; 0 keeps every iteration exact. The
/// early iterations are the costliest and the ones the analytic field wins.
pub(super) fn analytic_until() -> usize {
    use std::sync::OnceLock;
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| crate::env::var("EISENJOCH_OT_ANALYTIC_UNTIL").unwrap_or(0))
}

/// `EISENJOCH_OT_ANALYTIC_RADIUS`: Manhattan radius beyond which the analytic
/// field reports INFINITY; unset is unbounded. The analytic field is finite
/// everywhere, so without it the sweep loses the pruning stored labels give.
fn analytic_radius() -> i32 {
    use std::sync::OnceLock;
    static R: OnceLock<i32> = OnceLock::new();
    *R.get_or_init(|| crate::env::var("EISENJOCH_OT_ANALYTIC_RADIUS").unwrap_or(i32::MAX))
}

/// `EISENJOCH_OT_ANALYTIC_K`: cost per tile before any solve has labels to fit.
pub(super) fn analytic_k_seed() -> f32 {
    use std::sync::OnceLock;
    static K: OnceLock<f32> = OnceLock::new();
    *K.get_or_init(|| crate::env::var("EISENJOCH_OT_ANALYTIC_K").unwrap_or(0.33))
}

/// Returns true while the analytic phase is active, signalling the caller to skip the solve.
pub(super) fn set_analytic_phase(outer: usize) -> bool {
    let active = outer < analytic_until();
    ANALYTIC_PHASE.store(active, std::sync::atomic::Ordering::Relaxed);
    active
}

impl DistCache {
    pub(super) fn new(n_nets: usize, n_nodes: usize) -> Self {
        Self {
            hub_labels: false,
            rows: (0..n_nets).map(|_| FxHashMap::default()).collect(),
            n_nets,
            n_nodes,
            path_weight: vec![1.0; n_nets],
            steiner_cx: vec![0.0; n_nets],
            steiner_cy: vec![0.0; n_nets],
            mst_neighbors: Vec::new(),
            tile_pressure: vec![0.0; n_nodes],
            width: 0,
            analytic_k: vec![f32::NAN; n_nets],
            analytic_driver: vec![u32::MAX; n_nets],
        }
    }

    /// Reallocates only on a shape change, so skip-refresh nets keep their
    /// labels across iterations.
    pub(super) fn ensure_shape(&mut self, n_nets: usize, n_nodes: usize) {
        if self.n_nets != n_nets || self.n_nodes != n_nodes {
            *self = Self::new(n_nets, n_nodes);
        }
    }

    #[inline]
    pub(super) fn row(&self, net_idx: usize) -> &FxHashMap<u32, f32> {
        &self.rows[net_idx]
    }

    #[inline]
    pub(super) fn row_mut(&mut self, net_idx: usize) -> &mut FxHashMap<u32, f32> {
        &mut self.rows[net_idx]
    }

    /// Absent nodes read as INFINITY.
    #[inline]
    pub(super) fn get(&self, net_idx: usize, node: usize) -> f64 {
        if analytic_dist() {
            return self.analytic_get(net_idx, node);
        }
        match self.rows[net_idx].get(&(node as u32)) {
            Some(&v) => v as f64,
            None => f64::INFINITY,
        }
    }

    #[inline]
    /// As [`DistCache::get`], for callers that already hold the node's grid
    /// coordinates, saving the divisions that recover them.
    pub(super) fn get_at(&self, net_idx: usize, node: usize, nx: i32, ny: i32) -> f64 {
        if analytic_dist() {
            return self.analytic_get_xy(net_idx, nx, ny);
        }
        match self.rows[net_idx].get(&(node as u32)) {
            Some(&v) => v as f64,
            None => f64::INFINITY,
        }
    }

    fn analytic_get(&self, net_idx: usize, node: usize) -> f64 {
        let w = self.width;
        self.analytic_get_xy(net_idx, (node % w) as i32, (node / w) as i32)
    }

    /// `k * manhattan(driver, node)`. Uncalibrated nets return INFINITY, like an
    /// unsolved stored row.
    fn analytic_get_xy(&self, net_idx: usize, nx: i32, ny: i32) -> f64 {
        let k = self.analytic_k[net_idx];
        let driver = self.analytic_driver[net_idx];
        if !k.is_finite() || driver == u32::MAX {
            return f64::INFINITY;
        }
        let w = self.width;
        let (dx, dy) = ((driver as usize % w) as i32, (driver as usize / w) as i32);
        let manh = (nx - dx).abs() + (ny - dy).abs();
        if manh > analytic_radius() {
            return f64::INFINITY;
        }
        k as f64 * manh as f64
    }

    /// Gives every net with a driver the same rate `k`, for use before any labels exist.
    pub(super) fn seed_analytic(&mut self, net_infos: &[NetInfo], width: usize, k: f32) {
        self.width = width;
        if self.analytic_k.len() != self.n_nets {
            self.analytic_k = vec![f32::NAN; self.n_nets];
            self.analytic_driver = vec![u32::MAX; self.n_nets];
        }
        for (net_idx, info) in net_infos.iter().enumerate() {
            match info.pins.iter().find(|p| p.is_driver).map(|p| p.node) {
                Some(driver) => {
                    self.analytic_driver[net_idx] = driver as u32;
                    self.analytic_k[net_idx] = k;
                }
                None => {
                    self.analytic_driver[net_idx] = u32::MAX;
                    self.analytic_k[net_idx] = f32::NAN;
                }
            }
        }
    }

    /// Fits one cost-per-tile rate per net to the fresh labels, over all of its sinks.
    pub(super) fn calibrate_analytic(&mut self, net_infos: &[NetInfo], width: usize) {
        self.width = width;
        if self.analytic_k.len() != self.n_nets {
            self.analytic_k = vec![f32::NAN; self.n_nets];
            self.analytic_driver = vec![u32::MAX; self.n_nets];
        }
        for (net_idx, info) in net_infos.iter().enumerate() {
            let Some(driver) = info.pins.iter().find(|p| p.is_driver).map(|p| p.node) else {
                self.analytic_k[net_idx] = f32::NAN;
                self.analytic_driver[net_idx] = u32::MAX;
                continue;
            };
            let (dx, dy) = ((driver % width) as i32, (driver / width) as i32);
            let mut sum_dist = 0.0f64;
            let mut sum_manh = 0.0f64;
            for pin in info.pins.iter().filter(|p| !p.is_driver) {
                let Some(&d) = self.rows[net_idx].get(&(pin.node as u32)) else {
                    continue;
                };
                if !d.is_finite() {
                    continue;
                }
                let (px, py) = ((pin.node % width) as i32, (pin.node / width) as i32);
                sum_manh += ((px - dx).abs() + (py - dy).abs()) as f64;
                sum_dist += d as f64;
            }
            self.analytic_driver[net_idx] = driver as u32;
            self.analytic_k[net_idx] = if sum_manh > 0.0 {
                (sum_dist / sum_manh) as f32
            } else {
                f32::NAN
            };
        }
    }

    /// Returns (entries, capacity, est_bytes); est_bytes assumes ~9 B per
    /// hashbrown slot plus 48 B per map.
    pub(super) fn memory_stats(&self) -> (usize, usize, usize) {
        let mut total_entries = 0usize;
        let mut total_capacity = 0usize;
        for row in &self.rows {
            total_entries += row.len();
            total_capacity += row.capacity();
        }
        let est_bytes = total_capacity * 9 + self.rows.len() * 48;
        (total_entries, total_capacity, est_bytes)
    }
}

/// Manhattan radius around each pin within which DistCache entries are kept;
/// DCD never queries farther nodes. Override via `EISENJOCH_OT_CACHE_RADIUS`.
pub(super) fn cache_radius_tiles() -> i32 {
    use std::sync::OnceLock;
    static RADIUS: OnceLock<i32> = OnceLock::new();
    *RADIUS.get_or_init(|| {
        crate::env::var::<i32>("EISENJOCH_OT_CACHE_RADIUS")
            .map(|v| v.max(0))
            .unwrap_or(12)
    })
}

/// `VmRSS` from `/proc/self/status` in KiB, or 0 if unavailable.
pub(super) fn process_rss_kb() -> usize {
    let Ok(s) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
        }
    }
    0
}
