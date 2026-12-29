//! The cost of a cell at a candidate tile, against frozen distance fields.

use super::dist_cache::DistCache;
use super::net_info::{CellNets, NetInfo, Pin, DRIVER_PIN};
use super::recorder::PlateauStat;
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::legality::CellValidityMask;
use crate::placer::opt_trans::network::{PipeNetwork, Tile};

/// The cost terms that do not come from the distance fields, refreshed once per
/// outer iteration.
pub(super) struct PullTerms {
    /// 1-Steiner point per net: the mean pin position.
    centroids: Vec<(f64, f64)>,
    /// `mst_neighbors[net][pin]` lists the pins that share an MST edge with that pin.
    mst_neighbors: Vec<Vec<Vec<u16>>>,
    /// Lagrangian multiplier on tile capacity per node, fed by rejected commits:
    /// a cell-density signal that bites full tiles no net passes through, which
    /// BPR misses.
    pub(super) tile_pressure: Vec<f64>,
}

impl PullTerms {
    pub(super) fn new(n_nodes: usize) -> Self {
        Self {
            centroids: Vec::new(),
            mst_neighbors: Vec::new(),
            tile_pressure: vec![0.0; n_nodes],
        }
    }

    /// A net term with weight zero keeps no data.
    pub(super) fn update_nets(
        &mut self,
        net_infos: &[NetInfo],
        network: &PipeNetwork,
        cfg: &OptTransPlacerCfg,
    ) {
        if cfg.steiner_weight > 0.0 {
            self.centroids = net_infos
                .iter()
                .map(|info| centroid(&info.pins, network))
                .collect();
        }
        if cfg.mst_edge_weight > 0.0 {
            self.mst_neighbors = net_infos
                .iter()
                .map(|info| mst_neighbors(&info.pins, network))
                .collect();
        }
    }
}

fn node_position(network: &PipeNetwork, node: usize) -> (f64, f64) {
    let (x, y) = network.node_xy(node);
    (f64::from(x), f64::from(y))
}

fn centroid(pins: &[Pin], network: &PipeNetwork) -> (f64, f64) {
    let (mut sum_x, mut sum_y) = (0.0f64, 0.0f64);
    for pin in pins {
        let (x, y) = node_position(network, pin.node);
        sum_x += x;
        sum_y += y;
    }
    let count = pins.len() as f64;
    (sum_x / count, sum_y / count)
}

/// Prim's algorithm in O(n²) from the driver, ties to the lower pin index.
fn mst_neighbors(pins: &[Pin], network: &PipeNetwork) -> Vec<Vec<u16>> {
    struct Reach {
        distance: f64,
        parent: usize,
    }
    let positions: Vec<(f64, f64)> = pins
        .iter()
        .map(|pin| node_position(network, pin.node))
        .collect();
    let mut neighbors: Vec<Vec<u16>> = vec![Vec::new(); pins.len()];
    let mut outside: Vec<Option<Reach>> = positions
        .iter()
        .map(|&position| {
            Some(Reach {
                distance: manhattan_f64(positions[DRIVER_PIN], position),
                parent: DRIVER_PIN,
            })
        })
        .collect();
    outside[DRIVER_PIN] = None;
    for _ in 1..pins.len() {
        let (joined, &Reach { parent, .. }) = outside
            .iter()
            .enumerate()
            .filter_map(|(pin, reach)| Some((pin, reach.as_ref()?)))
            .min_by(|(_, a), (_, b)| a.distance.total_cmp(&b.distance))
            .expect("a pin is still outside the tree");
        outside[joined] = None;
        neighbors[joined].push(parent as u16);
        neighbors[parent].push(joined as u16);
        for (pin, reach) in outside.iter_mut().enumerate() {
            let Some(reach) = reach else { continue };
            let distance = manhattan_f64(positions[joined], positions[pin]);
            if distance < reach.distance {
                *reach = Reach {
                    distance,
                    parent: joined,
                };
            }
        }
    }
    neighbors
}

fn manhattan_f64(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs()
}

/// Everything a move is priced against. Frozen while cells are probed.
#[derive(Clone, Copy)]
pub(super) struct NetCostModel<'a> {
    pub(super) net_infos: &'a [NetInfo],
    pub(super) cell_nets: &'a CellNets,
    pub(super) dist_cache: &'a DistCache,
    pub(super) pulls: &'a PullTerms,
    pub(super) network: &'a PipeNetwork,
    pub(super) cfg: &'a OptTransPlacerCfg,
    pub(super) validity: &'a CellValidityMask,
}

impl NetCostModel<'_> {
    /// Cost of `cell` with its root on `tile`; INFINITY where the cell is not
    /// valid or a net has no label.
    pub(super) fn cost(&self, cell: usize, tile: Tile) -> f64 {
        let Self {
            net_infos,
            dist_cache,
            pulls,
            network,
            cfg,
            ..
        } = *self;
        if !self.validity.is_valid(cell, tile) {
            return f64::INFINITY;
        }
        let nets = &self.cell_nets[cell];
        let Some(&(first_net, first_pin)) = nets.first() else {
            return 0.0;
        };
        let node = network.node_index(tile.0, tile.1);
        let candidate = (f64::from(tile.0), f64::from(tile.1));

        let mut cost = 0.0;
        for &(net_idx, pin_idx) in nets {
            let info = &net_infos[net_idx];
            let weight = info.path_weight;
            if self.is_priced_by_labels(pin_idx) {
                let distance = match self.label_offset(&info.pins[pin_idx]) {
                    Some((dx, dy)) => {
                        let terminal = network.nearest_node((candidate.0 + dx, candidate.1 + dy));
                        dist_cache.get(net_idx, terminal, network.node_xy(terminal))
                    }
                    None => dist_cache.get(net_idx, node, tile),
                };
                if !distance.is_finite() {
                    return f64::INFINITY;
                }
                cost += weight * distance;
            }
            if cfg.steiner_weight > 0.0 {
                cost += cfg.steiner_weight
                    * weight
                    * manhattan_f64(candidate, pulls.centroids[net_idx]);
            }
            if cfg.mst_edge_weight > 0.0 {
                for &neighbor in &pulls.mst_neighbors[net_idx][pin_idx] {
                    let other = node_position(network, info.pins[neighbor as usize].node);
                    cost += cfg.mst_edge_weight * weight * manhattan_f64(candidate, other);
                }
            }
        }
        if cfg.tile_pressure.weight > 0.0 {
            cost += cfg.tile_pressure.weight * pulls.tile_pressure[node];
        }
        if cfg.proximal_weight > 0.0 {
            let current = node_position(network, net_infos[first_net].pins[first_pin].node);
            cost += cfg.proximal_weight * manhattan_f64(candidate, current);
        }
        cost
    }

    /// Labels rooted at the driver say nothing about moving the driver itself.
    pub(super) fn is_priced_by_labels(&self, pin_idx: usize) -> bool {
        self.dist_cache.hub_labels || pin_idx != DRIVER_PIN
    }

    /// How far a constrained child sits from the candidate root tile, which puts
    /// it on another part of the field. Driver-rooted labels ignore it.
    pub(super) fn label_offset(&self, pin: &Pin) -> Option<(f64, f64)> {
        pin.source
            .cluster_offset()
            .filter(|_| self.dist_cache.hub_labels)
    }

    /// Scans the whole grid. Ties go to the node of the cell's first pin, then
    /// to the first tile in row-major order.
    pub(super) fn fullscan_argmin(&self, cell: usize) -> Tile {
        let (first_net, first_pin) = self.cell_nets[cell][0];
        let mut best = self
            .network
            .node_xy(self.net_infos[first_net].pins[first_pin].node);
        let mut best_cost = self.cost(cell, best);
        for y in 0..self.network.height {
            for x in 0..self.network.width {
                let cost = self.cost(cell, (x, y));
                if cost < best_cost {
                    best_cost = cost;
                    best = (x, y);
                }
            }
        }
        best
    }

    /// Statistics of the finite costs that `accepts` lets through.
    pub(super) fn plateau(&self, cell: usize, accepts: impl Fn(Tile) -> bool) -> PlateauStat {
        let mut costs = Vec::new();
        for y in 0..self.network.height {
            for x in 0..self.network.width {
                if accepts((x, y)) {
                    costs.push(self.cost(cell, (x, y)));
                }
            }
        }
        costs.retain(|cost| cost.is_finite());
        PlateauStat::of_costs(&costs)
    }
}
