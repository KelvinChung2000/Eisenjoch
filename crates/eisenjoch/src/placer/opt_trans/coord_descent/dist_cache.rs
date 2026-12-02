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

/// Where a pin's position comes from, which `pin_pos` resolves from cluster
/// structure and BEL binding, neither of which changes while the sweep moves
/// cells. Keeping it lets an iteration refresh `PinNode::node` in place
/// instead of rebuilding every `NetInfo` from the netlist.
#[derive(Clone, Copy, Debug)]
pub(super) enum PinSource {
    /// Follows movable cell `idx`, offset by a cluster constraint if the pin
    /// belongs to a child rather than the root.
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
    /// Shared rather than owned: the name breaks ties in the deterministic net
    /// sort, and re-resolving and re-allocating it for 105 000 nets twice an
    /// iteration cost more than the sort it feeds.
    pub(super) debug_name: Arc<str>,
    pub(super) pins: Vec<PinNode>,
    /// Aligned with `pins`. Only read when refreshing positions.
    pub(super) pin_src: Vec<PinSource>,
    pub(super) has_fixed_pin: bool,
}

/// Sparse per-net Dijkstra distance labels. `rows[net_idx]` holds only the
/// nodes that the per-net solve actually settled — absent nodes implicitly
/// have distance `INFINITY`. On a 105k-cell / 69k-node design, typical
/// per-net settle counts are 50–500, so the sparse representation is roughly
/// 100× smaller than the prior flat `n_nets × n_nodes` `Vec<f32>` (≈170 MB
/// vs ≈29 GB on FPGA01).
///
/// Sparse storage matches the access pattern: writers (Dijkstra fold) write
/// exactly the settled nodes via `ws.settle_order`; the dominant reader
/// (`get`) is a single-node lookup that maps absent → INFINITY.
///
/// `f32` storage gives 7 digits of precision — plenty for argmin selection
/// in the cost path; values are bounded by `chip_diameter × max_pipe_cost`.
///
/// Every writer keeps only nodes within `cache_radius_tiles` of a pin (see
/// `write_dist_row`), so a row is bounded by the net's search window and never
/// by the chip.
pub(super) struct DistCache {
    /// A shared meeting point supplies the labels for drivers and sinks alike.
    pub(super) hub_labels: bool,
    pub(super) rows: Vec<FxHashMap<u32, f32>>,
    pub(super) n_nets: usize,
    pub(super) n_nodes: usize,
    /// 1-Steiner pseudo-node centroids in network grid coords. One entry per
    /// net. Zeros when `steiner_weight == 0.0` in config (term disabled).
    /// Refreshed by `compute_steiner_centroids` at the top of each outer iter.
    /// `net_path_weight` per net, which depends on the net id and whether the
    /// net has a fixed pin, never on where the candidate cell sits. Evaluating
    /// it inside the candidate loop meant a `timing_criticality` hash lookup
    /// for every net of every candidate position of every cell.
    pub(super) path_weight: Vec<f64>,
    pub(super) steiner_cx: Vec<f64>,
    pub(super) steiner_cy: Vec<f64>,
    /// Per-net rectilinear MST adjacency. `mst_neighbors[net_idx][pin_idx]` is
    /// the list of pin indices that pin_idx shares an MST edge with on its
    /// net. Net-level cost is `Σ |p_i - p_j|` over MST edges; per-pin
    /// gradient pulls toward each MST neighbor (no central attractor).
    /// Empty when `mst_edge_weight == 0.0`. Refreshed per outer iter.
    pub(super) mst_neighbors: Vec<Vec<Vec<u16>>>,
    /// Per-node Lagrangian multiplier for the per-tile capacity constraint.
    /// Updated between outer iters by `MuxSlotTracker::drain_rejection_pressure`
    /// — each rejected commit pushes pressure on the destination tile up by
    /// `cfg.tile_pressure_step`, decaying multiplicatively by
    /// `cfg.tile_pressure_decay` each iter. Read in `evaluate_cell_at` as an
    /// additive cost term scaled by `cfg.tile_pressure_weight`. Zero everywhere
    /// when the term is disabled (`tile_pressure_weight == 0.0`).
    pub(super) tile_pressure: Vec<f64>,
    /// Network grid width, so a node index converts to tile coords without the
    /// network. Zero until `calibrate_analytic` runs.
    width: usize,
    /// Per-net cost per tile of Manhattan distance from the driver, fitted to
    /// the labels the last refresh produced. `NaN` where the net has no driver,
    /// no sinks, or no finite label. Read only under `EISENJOCH_OT_ANALYTIC_DIST=1`.
    analytic_k: Vec<f32>,
    /// Per-net driver node, `u32::MAX` where the net has none.
    analytic_driver: Vec<u32>,
}

/// Serve `DistCache::get` from `k * manhattan(driver, node)` rather than the
/// stored labels, via `EISENJOCH_OT_ANALYTIC_DIST=1`.
///
/// Measured on FPGA01 at `EISENJOCH_OT_BPR_CAP=1.2`: `star/manh` sits at 0.325-0.343
/// across eight iterations and only 38-67 nets of 105 117 deviate more than
/// 25 % from the fit. Uncapped the same count is 57 837, so this is a knob that
/// only means anything under a bounded congestion price.
pub(super) fn analytic_dist() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    let forced = *ON.get_or_init(|| crate::env::flag("EISENJOCH_OT_ANALYTIC_DIST"));
    forced || ANALYTIC_PHASE.load(std::sync::atomic::Ordering::Relaxed)
}

/// True while the outer loop is inside the leading analytic phase, where no
/// Dijkstra runs at all.
pub(super) static ANALYTIC_PHASE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Outer iterations to run on the analytic field with the per-net solve skipped
/// entirely, via `EISENJOCH_OT_ANALYTIC_UNTIL`. Zero, the default, keeps every
/// iteration exact.
///
/// Measured at `EISENJOCH_OT_BPR_CAP=1.2`: the analytic field's `line` leads the
/// exact one through outer=9 (-14.7 % at outer=0, -3.3 % at outer=9) and only
/// falls behind from outer=10, while outer=0 alone costs 118 s of refresh
/// against 55 s later. So the iterations it wins are also the dear ones.
pub(super) fn analytic_until() -> usize {
    use std::sync::OnceLock;
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| crate::env::var("EISENJOCH_OT_ANALYTIC_UNTIL").unwrap_or(0))
}

/// Manhattan radius beyond which the analytic field reports INFINITY, via
/// `EISENJOCH_OT_ANALYTIC_RADIUS`. Unset means unbounded.
///
/// The stored labels only exist within `cache_radius_tiles` of a pin, so the
/// sweep used to prune distant candidates on an INFINITY it got for free. The
/// analytic field is finite everywhere, which is why it descends faster and
/// also why the sweep grew from 131 s to 504 s. This bounds the search without
/// going back to the radius-12 field that pruning implied.
fn analytic_radius() -> i32 {
    use std::sync::OnceLock;
    static R: OnceLock<i32> = OnceLock::new();
    *R.get_or_init(|| crate::env::var("EISENJOCH_OT_ANALYTIC_RADIUS").unwrap_or(i32::MAX))
}

/// Cost per tile used during the analytic phase, before any solve has produced
/// labels to fit. Default 0.33, the measured `star/manh` at cap 1.2.
pub(super) fn analytic_k_seed() -> f32 {
    use std::sync::OnceLock;
    static K: OnceLock<f32> = OnceLock::new();
    *K.get_or_init(|| crate::env::var("EISENJOCH_OT_ANALYTIC_K").unwrap_or(0.33))
}

/// Enter or leave the leading analytic phase for `outer`. Returns true while
/// the phase is active, which is the caller's signal to skip the solve.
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

    /// Reallocates if shape changed; otherwise leaves stored rows intact
    /// so the skip-refresh path can reuse per-net labels across iterations.
    /// Callers that drop the skip-mask path explicitly clear rows before
    /// re-writing them (sparse rows don't need a global INF fill).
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

    /// Read a single dist label. Returned as `f64` so callers in the cost
    /// path don't have to track the storage precision; absent → INFINITY.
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

    /// `k * manhattan(driver, node)`. Uncalibrated nets return INFINITY, which
    /// is what the stored row returns for an unsolved net, so callers need no
    /// new case.
    #[inline]
    /// As [`DistCache::get`], for callers that already hold the node's grid
    /// coordinates. The analytic field is a function of those coordinates, so
    /// going through the node index divides them back out for nothing; four
    /// integer divisions per call showed up as 9.5 % of the placement profile.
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

    /// Fit one cost-per-tile rate per net to the labels the refresh just wrote,
    /// summing over sinks so a multi-sink net is fitted to all of them rather
    /// than to whichever one is read first. Costs one hash lookup per sink,
    /// against a Dijkstra per net, so it is free at this scale.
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

    /// Diagnostic: total live entries and total reserved capacity across all
    /// rows. Returned `est_bytes` estimates hashbrown overhead (~9 B/slot:
    /// 8 B for `(K, V)` + 1 ctrl byte) plus 48 B per FxHashMap header.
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

/// Read `VmRSS` (resident set size) from `/proc/self/status` in KiB. Returns
/// 0 if unavailable. Used in DCD diagnostics so we can compare reported
/// hashmap memory against actual process RSS each iter.
/// Manhattan radius (in tiles) around each pin within which DistCache
/// entries are kept. Distances to nodes farther than this radius from every
/// pin are computed by Dijkstra (Dial back-pass needs them) but never
/// queried by DCD, so we drop them at cache-write time. Default 12, tuned
/// to comfortably cover the bisection step (avg ~14, max ~356 manhattan
/// in FPGA01 iter 0 — outliers will pay an `INFINITY` cost and be skipped,
/// which is acceptable for placement-cost surrogate use). Override via
/// `EISENJOCH_OT_CACHE_RADIUS`.
pub(super) fn cache_radius_tiles() -> i32 {
    use std::sync::OnceLock;
    static RADIUS: OnceLock<i32> = OnceLock::new();
    *RADIUS.get_or_init(|| {
        crate::env::var::<i32>("EISENJOCH_OT_CACHE_RADIUS")
            .map(|v| v.max(0))
            .unwrap_or(12)
    })
}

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
