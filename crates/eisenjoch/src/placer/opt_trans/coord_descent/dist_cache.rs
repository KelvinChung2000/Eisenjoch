//! The cached distance fields a sweep scores moves against.

use rustc_hash::FxHashMap;

use super::net_info::NetInfo;
use crate::placer::opt_trans::config::AnalyticCfg;
use crate::placer::opt_trans::network::{PipeNetwork, Tile};

/// Distance labels of the nodes within the cache radius of a net's pins. f32 is
/// ample for argmin selection.
pub(super) type DistRow = FxHashMap<u32, f32>;

pub(super) struct DistCache {
    /// Labels start at a shared meeting point instead of the driver, so they
    /// price drivers and sinks alike.
    pub(super) hub_labels: bool,
    /// One per net; absent nodes read as INFINITY.
    pub(super) rows: Vec<DistRow>,
    /// Replaces the stored labels when present.
    analytic: Option<AnalyticField>,
}

/// `rate * manhattan(driver, node)` per net.
struct AnalyticField {
    radius: i32,
    nets: Vec<AnalyticNet>,
}

struct AnalyticNet {
    driver: Tile,
    /// Cost per tile; not finite where no label could be fitted.
    rate: f32,
}

impl AnalyticField {
    fn distance(&self, net_idx: usize, node: Tile) -> f64 {
        let AnalyticNet { driver, rate } = self.nets[net_idx];
        let distance = manhattan(driver, node);
        if !rate.is_finite() || distance > self.radius {
            return f64::INFINITY;
        }
        f64::from(rate) * f64::from(distance)
    }
}

pub(super) fn manhattan(a: Tile, b: Tile) -> i32 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs()
}

impl DistCache {
    pub(super) fn new(n_nets: usize, hub_labels: bool) -> Self {
        Self {
            hub_labels,
            rows: vec![DistRow::default(); n_nets],
            analytic: None,
        }
    }

    pub(super) fn is_analytic(&self) -> bool {
        self.analytic.is_some()
    }

    /// The label of `node`, which lies on `tile`.
    #[inline]
    pub(super) fn get(&self, net_idx: usize, node: usize, tile: Tile) -> f64 {
        if let Some(field) = &self.analytic {
            return field.distance(net_idx, tile);
        }
        self.rows[net_idx]
            .get(&(node as u32))
            .map_or(f64::INFINITY, |&label| f64::from(label))
    }

    /// Switches to or from the analytic field: seeded inside the leading analytic
    /// phase, fitted to the stored labels after it, absent when not configured.
    pub(super) fn update_analytic(
        &mut self,
        net_infos: &[NetInfo],
        network: &PipeNetwork,
        cfg: &AnalyticCfg,
        in_analytic_phase: bool,
    ) {
        self.analytic = (in_analytic_phase || cfg.always).then(|| AnalyticField {
            radius: cfg.radius,
            nets: net_infos
                .iter()
                .zip(&self.rows)
                .map(|(info, row)| AnalyticNet {
                    driver: network.node_xy(info.driver_node()),
                    rate: if in_analytic_phase {
                        cfg.seed_rate
                    } else {
                        fitted_rate(info, row, network)
                    },
                })
                .collect(),
        });
    }

    /// Stored labels, allocated slots and an estimate of the bytes they take.
    pub(super) fn memory_stats(&self) -> (usize, usize, usize) {
        const HASHBROWN_SLOT_BYTES: usize = 9;
        let entries = self.rows.iter().map(DistRow::len).sum();
        let capacity: usize = self.rows.iter().map(DistRow::capacity).sum();
        let bytes = capacity * HASHBROWN_SLOT_BYTES + self.rows.len() * size_of::<DistRow>();
        (entries, capacity, bytes)
    }
}

/// Cost per tile over all labelled sinks of the net.
fn fitted_rate(info: &NetInfo, row: &DistRow, network: &PipeNetwork) -> f32 {
    let driver = network.node_xy(info.driver_node());
    let mut sum_dist = 0.0f64;
    let mut sum_manhattan = 0.0f64;
    for sink in info.sinks() {
        if let Some(&label) = row.get(&(sink.node as u32)) {
            sum_manhattan += f64::from(manhattan(driver, network.node_xy(sink.node)));
            sum_dist += f64::from(label);
        }
    }
    if sum_manhattan > 0.0 {
        (sum_dist / sum_manhattan) as f32
    } else {
        f32::INFINITY
    }
}
