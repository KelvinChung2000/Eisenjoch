//! Net terminals and weights: path weights, Steiner centroids, MST neighbours,
//! the cell-to-net map, and refreshing net info after moves.

use super::dist_cache::{DistCache, NetInfo, PinNode, PinSource};
use crate::context::Context;
use crate::netlist::{CellId, NetId};
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::network::PipeNetwork;
use crate::placer::opt_trans::path_solver::PathStats;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::sync::Arc;

pub(super) fn compute_path_weights(
    dist_cache: &mut DistCache,
    net_infos: &[NetInfo],
    cfg: &OptTransPlacerCfg,
) {
    for (net_idx, info) in net_infos.iter().enumerate() {
        dist_cache.path_weight[net_idx] = net_path_weight(info, cfg);
    }
}

/// Mean pin position per net in network grid coords.
pub(super) fn compute_steiner_centroids(
    dist_cache: &mut DistCache,
    net_infos: &[NetInfo],
    network: &PipeNetwork,
) {
    let width = network.width;
    for (net_idx, info) in net_infos.iter().enumerate() {
        if info.pins.is_empty() {
            dist_cache.steiner_cx[net_idx] = 0.0;
            dist_cache.steiner_cy[net_idx] = 0.0;
            continue;
        }
        let mut sx = 0.0f64;
        let mut sy = 0.0f64;
        for pin in &info.pins {
            let nx = (pin.node % width as usize) as f64;
            let ny = (pin.node / width as usize) as f64;
            sx += nx;
            sy += ny;
        }
        let n = info.pins.len() as f64;
        dist_cache.steiner_cx[net_idx] = sx / n;
        dist_cache.steiner_cy[net_idx] = sy / n;
    }
}

/// Prim's in O(n²) per net. Spreads the pull across MST edges instead of a
/// single centroid attractor.
pub(super) fn compute_mst_neighbors(
    dist_cache: &mut DistCache,
    net_infos: &[NetInfo],
    network: &PipeNetwork,
) {
    let width = network.width as usize;
    dist_cache.mst_neighbors.clear();
    dist_cache.mst_neighbors.resize(net_infos.len(), Vec::new());

    for (net_idx, info) in net_infos.iter().enumerate() {
        let n = info.pins.len();
        let mut neighbors: Vec<Vec<u16>> = vec![Vec::new(); n];
        if n < 2 {
            dist_cache.mst_neighbors[net_idx] = neighbors;
            continue;
        }

        let pos: Vec<(f64, f64)> = info
            .pins
            .iter()
            .map(|p| ((p.node % width) as f64, (p.node / width) as f64))
            .collect();

        let mut in_tree = vec![false; n];
        let mut min_dist = vec![f64::INFINITY; n];
        let mut parent = vec![u16::MAX; n];
        in_tree[0] = true;
        for j in 1..n {
            let dx = (pos[0].0 - pos[j].0).abs();
            let dy = (pos[0].1 - pos[j].1).abs();
            min_dist[j] = dx + dy;
            parent[j] = 0;
        }

        for _ in 1..n {
            let mut best_j = usize::MAX;
            let mut best_d = f64::INFINITY;
            for j in 0..n {
                if !in_tree[j] && min_dist[j] < best_d {
                    best_d = min_dist[j];
                    best_j = j;
                }
            }
            if best_j == usize::MAX {
                break;
            }
            in_tree[best_j] = true;
            let p = parent[best_j] as usize;
            neighbors[best_j].push(p as u16);
            neighbors[p].push(best_j as u16);

            for j in 0..n {
                if !in_tree[j] {
                    let dx = (pos[best_j].0 - pos[j].0).abs();
                    let dy = (pos[best_j].1 - pos[j].1).abs();
                    let d = dx + dy;
                    if d < min_dist[j] {
                        min_dist[j] = d;
                        parent[j] = best_j as u16;
                    }
                }
            }
        }

        dist_cache.mst_neighbors[net_idx] = neighbors;
    }
}

fn cache_netmap() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env::flag("EISENJOCH_OT_CACHE_NETMAP"))
}

/// Only the sequential sweeps read the driver-to-sink order, which is costly to build.
pub(super) fn want_topo_order(cfg: &OptTransPlacerCfg) -> bool {
    matches!(
        cfg.sweep_mode,
        crate::placer::opt_trans::config::SweepMode::SequentialBisection
            | crate::placer::opt_trans::config::SweepMode::JacobiBB
    )
}

#[derive(Clone)]
pub(super) struct CellNetMap {
    /// Per cell, the `(net_idx, pin_idx)` pairs it sits on.
    pub(super) map: Vec<Vec<(usize, usize)>>,
    /// Driver-to-sink order, back edges broken by smallest remaining in-degree.
    /// `None` for the parallel sweeps, which never read it; a consumer finding
    /// `None` is a dispatch bug.
    pub(super) topo_order: Option<Vec<usize>>,
}

impl CellNetMap {
    /// `EISENJOCH_OT_CACHE_NETMAP=1` builds the map once per placement instead of
    /// every iteration, assuming pin `cell_idx` and `is_fixed` never change in
    /// the loop; a cached run must reproduce the uncached HPWL bit for bit.
    pub(super) fn build_cached(
        net_infos: &[NetInfo],
        n_cells: usize,
        want_topo: bool,
        cache: &mut Option<Arc<Self>>,
    ) -> Arc<Self> {
        if !cache_netmap() {
            return Arc::new(Self::build(net_infos, n_cells, want_topo));
        }
        if cache.is_none() {
            *cache = Some(Arc::new(Self::build(net_infos, n_cells, want_topo)));
        }
        Arc::clone(cache.as_ref().expect("just filled"))
    }

    fn build(net_infos: &[NetInfo], n_cells: usize, want_topo: bool) -> Self {
        let mut map = vec![Vec::new(); n_cells];
        for (net_idx, info) in net_infos.iter().enumerate() {
            for (pin_idx, pin) in info.pins.iter().enumerate() {
                if let Some(cell_idx) = pin.cell_idx {
                    if !pin.is_fixed && cell_idx < n_cells {
                        map[cell_idx].push((net_idx, pin_idx));
                    }
                }
            }
        }
        let topo_order = want_topo.then(|| Self::build_topo_order(net_infos, n_cells));
        Self { map, topo_order }
    }

    /// Kahn's sort over driver → sink edges; on a cycle the cell with the
    /// smallest remaining in-degree goes next, deterministically.
    fn build_topo_order(net_infos: &[NetInfo], n_cells: usize) -> Vec<usize> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        let mut out_edges: Vec<Vec<usize>> = vec![Vec::new(); n_cells];
        let mut in_degree: Vec<u32> = vec![0; n_cells];

        for info in net_infos {
            let Some(drv) = info.pins.iter().find(|p| p.is_driver) else {
                continue;
            };
            let Some(drv_ci) = drv.cell_idx else { continue };
            if drv.is_fixed || drv_ci >= n_cells {
                continue;
            }

            for sink in &info.pins {
                if sink.is_driver {
                    continue;
                }
                let Some(sink_ci) = sink.cell_idx else {
                    continue;
                };
                if sink.is_fixed || sink_ci >= n_cells {
                    continue;
                }
                if sink_ci == drv_ci {
                    continue;
                }

                out_edges[drv_ci].push(sink_ci);
                in_degree[sink_ci] += 1;
            }
        }

        let mut order = Vec::with_capacity(n_cells);
        let mut placed = vec![false; n_cells];
        let mut deg = in_degree;

        // Lowest index first among zero in-degree cells. A cell can be pushed
        // more than once, so entries are validated on pop.
        let mut ready: BinaryHeap<Reverse<usize>> = (0..n_cells)
            .filter(|&ci| deg[ci] == 0)
            .map(Reverse)
            .collect();
        let mut remaining = n_cells;

        while remaining > 0 {
            let ci = loop {
                match ready.pop() {
                    Some(Reverse(ci)) if !placed[ci] && deg[ci] == 0 => break ci,
                    Some(_) => continue,
                    // Every remaining cell is on a cycle: take the lowest index
                    // among the smallest in-degrees.
                    None => {
                        let mut best: Option<usize> = None;
                        let mut best_deg = u32::MAX;
                        for ci in 0..n_cells {
                            if !placed[ci] && deg[ci] < best_deg {
                                best_deg = deg[ci];
                                best = Some(ci);
                            }
                        }
                        break best.expect("remaining > 0 implies an unplaced cell");
                    }
                }
            };

            order.push(ci);
            placed[ci] = true;
            remaining -= 1;

            for &next in &out_edges[ci] {
                if !placed[next] && deg[next] > 0 {
                    deg[next] -= 1;
                    if deg[next] == 0 {
                        ready.push(Reverse(next));
                    }
                }
            }
        }

        for (ci, &is_placed) in placed.iter().enumerate() {
            if !is_placed {
                order.push(ci);
            }
        }

        order
    }
}

pub(super) const HIST_BUCKETS: usize = 6;
pub(super) const SETTLE_HIST_LABELS: [&str; HIST_BUCKETS] =
    ["<100", "<1k", "<5k", "<20k", "<60k", ">=60k"];
pub(super) const FANOUT_HIST_LABELS: [&str; HIST_BUCKETS] = [
    "fan1",
    "fan2-4",
    "fan5-16",
    "fan17-64",
    "fan65-256",
    "fan>256",
];

pub(super) fn settle_hist_bucket(settle_len: u64) -> usize {
    match settle_len {
        0..=99 => 0,
        100..=999 => 1,
        1_000..=4_999 => 2,
        5_000..=19_999 => 3,
        20_000..=59_999 => 4,
        _ => 5,
    }
}

pub(super) fn fanout_hist_bucket(n_sinks: usize) -> usize {
    match n_sinks {
        0..=1 => 0,
        2..=4 => 1,
        5..=16 => 2,
        17..=64 => 3,
        65..=256 => 4,
        _ => 5,
    }
}

pub(super) struct SolveAccum {
    pub(super) edge_usage: Vec<f64>,
    pub(super) energy: f64,
    pub(super) stats: PathStats,
    /// Nets whose sink-bounded cap armed; the rest pay the full corridor settle cost.
    pub(super) diag_cap_armed: u64,
    pub(super) diag_solves: u64,
    pub(super) diag_settle_sum: u64,
    pub(super) diag_settle_max: u32,
    /// Settled nodes above `max_sink_dist`: zero-load tail kept only for
    /// `dist_cache`. See `DialLogitResult::settle_above_sink`.
    pub(super) diag_above_sum: u64,
    pub(super) diag_load_nz_sum: u64,
    pub(super) diag_heur_prune_sum: u64,
    pub(super) diag_load_mat_sum: u64,
    /// Nets and their settles bucketed by [`settle_hist_bucket`].
    pub(super) diag_hist_nets: [u64; HIST_BUCKETS],
    pub(super) diag_hist_settles: [u64; HIST_BUCKETS],
    /// The same split by [`fanout_hist_bucket`].
    pub(super) diag_fan_nets: [u64; HIST_BUCKETS],
    pub(super) diag_fan_settles: [u64; HIST_BUCKETS],
    /// Pooled workspace checkouts by the rayon map-init closure.
    pub(super) diag_init_count: u32,
}

#[inline]
pub(super) fn coord_to_node(network: &PipeNetwork, x: i32, y: i32) -> usize {
    let gx = x.clamp(0, network.width - 1);
    let gy = y.clamp(0, network.height - 1);
    network.node_index(gx, gy)
}

#[inline]
pub(super) fn position_to_node(network: &PipeNetwork, x: f64, y: f64) -> usize {
    let gx = network.tile_to_net(x).round() as i32;
    let gy = network.tile_to_net(y).round() as i32;
    coord_to_node(network, gx, gy)
}

/// Pin position in tile coords, the driving cell index, and its [`PinSource`].
/// A cluster child sits at `root_pos + (constr_x, constr_y)` and its gradient
/// goes to the root, so wirelength on its nets moves the root.
fn pin_pos_src(
    ctx: &Context,
    cell_id: CellId,
    cell_to_idx: &FxHashMap<CellId, usize>,
    cell_x: &[f64],
    cell_y: &[f64],
    network: &PipeNetwork,
) -> (f64, f64, Option<usize>, PinSource) {
    if let Some(&idx) = cell_to_idx.get(&cell_id) {
        return (
            cell_x[idx],
            cell_y[idx],
            Some(idx),
            PinSource::Movable {
                idx,
                off_x: 0.0,
                off_y: 0.0,
            },
        );
    }

    let cell = ctx.design.cell(cell_id);

    if let Some(root_id) = cell.cluster {
        if root_id != cell_id {
            if let Some(&root_idx) = cell_to_idx.get(&root_id) {
                return (
                    cell_x[root_idx] + f64::from(cell.constr_x),
                    cell_y[root_idx] + f64::from(cell.constr_y),
                    Some(root_idx),
                    PinSource::Movable {
                        idx: root_idx,
                        off_x: f64::from(cell.constr_x),
                        off_y: f64::from(cell.constr_y),
                    },
                );
            }
            // Root not movable: use the BEL location of the child if bound, else the root.
            let root_cell = ctx.design.cell(root_id);
            if let Some(root_bel) = root_cell.bel {
                let loc = ctx.bel(root_bel).loc();
                let x = f64::from(loc.x + cell.constr_x - network.x0);
                let y = f64::from(loc.y + cell.constr_y - network.y0);
                return (x, y, None, PinSource::Fixed { x, y });
            }
        }
    }

    if let Some(loc) = ctx.cell_loc(cell_id) {
        let x = f64::from(loc.x - network.x0);
        let y = f64::from(loc.y - network.y0);
        return (x, y, None, PinSource::Fixed { x, y });
    }

    panic!(
        "pin_pos: cell {} is neither movable, a placed cluster child, nor bound to a BEL",
        ctx.name_of(cell.name),
    );
}

/// Nets that pass the constant and clock name tests of [`OptTransPlacerCfg`],
/// filtered once because names do not change. The type keeps callers from
/// passing the unfiltered list.
pub(super) struct NameFilteredNets {
    nets: Vec<(NetId, Arc<str>)>,
}

impl NameFilteredNets {
    pub(super) fn new(ctx: &Context, alive_net_ids: &[NetId], cfg: &OptTransPlacerCfg) -> Self {
        let nets = alive_net_ids
            .iter()
            .copied()
            .filter_map(|net_id| {
                let net_name = ctx.name_of(ctx.design.net(net_id).name);
                (!cfg.net_filter.skips_name(net_name)).then(|| (net_id, Arc::from(net_name)))
            })
            .collect();
        Self { nets }
    }
}

fn cache_netinfo() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::env::flag("EISENJOCH_OT_CACHE_NETINFO"))
}

/// Net membership, pins and pin sources are fixed by the netlist, so an
/// iteration only refreshes pin positions.
#[allow(clippy::too_many_arguments)]
pub(super) fn refresh_net_infos(
    buf: &mut Vec<NetInfo>,
    ctx: &Context,
    net_ids: &NameFilteredNets,
    cell_to_idx: &FxHashMap<CellId, usize>,
    cell_x: &[f64],
    cell_y: &[f64],
    network: &PipeNetwork,
) {
    if !cache_netinfo() || buf.is_empty() {
        *buf = collect_net_infos_simple(ctx, net_ids, cell_to_idx, cell_x, cell_y, network);
        return;
    }
    buf.par_iter_mut().for_each(|info| {
        for (pin, src) in info.pins.iter_mut().zip(info.pin_src.iter()) {
            let (x, y) = src.position(cell_x, cell_y);
            pin.node = position_to_node(network, x, y);
        }
    });
}

fn collect_net_infos_simple(
    ctx: &Context,
    net_ids: &NameFilteredNets,
    cell_to_idx: &FxHashMap<CellId, usize>,
    cell_x: &[f64],
    cell_y: &[f64],
    network: &PipeNetwork,
) -> Vec<NetInfo> {
    let mut nets: Vec<_> = net_ids
        .nets
        .par_iter()
        .filter_map(|(net_id, net_name)| {
            let net_id = *net_id;
            let net = ctx.design.net(net_id);
            let driver = net.driver()?;
            if net.num_users() == 0 {
                return None;
            }

            let mut pins = Vec::with_capacity(net.num_users() + 1);
            let mut pin_src = Vec::with_capacity(net.num_users() + 1);
            let mut has_fixed_pin = false;
            let mut has_movable = false;

            let driver_cell = ctx.design.cell(driver.cell);
            let (dx, dy, driver_idx, driver_src) =
                pin_pos_src(ctx, driver.cell, cell_to_idx, cell_x, cell_y, network);
            let driver_fixed = driver_cell.bel_strength.is_locked();
            has_fixed_pin |= driver_fixed || driver_idx.is_none();
            has_movable |= driver_idx.is_some() && !driver_fixed;
            pins.push(PinNode {
                node: position_to_node(network, dx, dy),
                cell_idx: driver_idx,
                is_driver: true,
                is_fixed: driver_fixed,
            });
            pin_src.push(driver_src);

            for user in net.users() {
                if !user.is_valid() {
                    continue;
                }
                let user_cell = ctx.design.cell(user.cell);
                let (ux, uy, user_idx, user_src) =
                    pin_pos_src(ctx, user.cell, cell_to_idx, cell_x, cell_y, network);
                let user_fixed = user_cell.bel_strength.is_locked();
                has_fixed_pin |= user_fixed || user_idx.is_none();
                has_movable |= user_idx.is_some() && !user_fixed;
                pins.push(PinNode {
                    node: position_to_node(network, ux, uy),
                    cell_idx: user_idx,
                    is_driver: false,
                    is_fixed: user_fixed,
                });
                pin_src.push(user_src);
            }

            if has_movable && pins.len() >= 2 {
                Some(NetInfo {
                    net_id,
                    debug_name: Arc::clone(net_name),
                    pins,
                    pin_src,
                    has_fixed_pin,
                })
            } else {
                None
            }
        })
        .collect();

    nets.sort_by(|a, b| {
        b.pins
            .len()
            .cmp(&a.pins.len())
            .then_with(|| a.debug_name.cmp(&b.debug_name))
    });
    nets
}

pub(super) fn net_path_weight(info: &NetInfo, cfg: &OptTransPlacerCfg) -> f64 {
    let crit = f64::from(
        cfg.timing_criticality
            .get(&info.net_id)
            .copied()
            .unwrap_or(0.0),
    );
    let timing = 1.0 + cfg.timing_weight.max(0.0) * crit.clamp(0.0, 1.0);
    let locked = if info.has_fixed_pin {
        cfg.locked_pin_weight.max(0.0)
    } else {
        1.0
    };
    timing * locked
}

pub(super) fn source_node(info: &NetInfo) -> Option<usize> {
    info.pins
        .iter()
        .find(|pin| pin.is_driver)
        .map(|pin| pin.node)
}
