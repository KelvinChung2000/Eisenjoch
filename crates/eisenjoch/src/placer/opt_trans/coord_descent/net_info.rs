//! Net terminals and weights, and how they follow the moving cells.

use std::sync::Arc;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::{CellId, NetId};
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::network::{PipeNetwork, Tile};
use crate::placer::opt_trans::positions::{bounding_extent, PinSource, Positions};

#[derive(Clone, Debug)]
pub(super) struct Pin {
    pub(super) node: usize,
    pub(super) source: PinSource,
    pub(super) is_fixed: bool,
}

impl Pin {
    fn new(
        ctx: &Context,
        cell_id: CellId,
        cell_to_idx: &FxHashMap<CellId, usize>,
        positions: &Positions,
        network: &PipeNetwork,
    ) -> Self {
        let source = PinSource::of(ctx, cell_id, cell_to_idx);
        Self {
            node: network.nearest_node(source.position(positions)),
            source,
            is_fixed: ctx.design.cell(cell_id).bel_strength.is_locked(),
        }
    }

    /// The cell a sweep may move to move this pin.
    pub(super) fn movable_cell(&self) -> Option<usize> {
        self.source.cell().filter(|_| !self.is_fixed)
    }
}

/// A net with at least two pins, one of them movable.
#[derive(Clone, Debug)]
pub(super) struct NetInfo {
    /// Breaks ties in the deterministic net sort. Shared, because re-allocating
    /// it every iteration cost more than the sort.
    pub(super) name: Arc<str>,
    /// The driver, then the sinks.
    pub(super) pins: Vec<Pin>,
    /// Timing weight times locked-pin weight.
    pub(super) path_weight: f64,
    pub(super) has_fixed_pin: bool,
}

pub(super) const DRIVER_PIN: usize = 0;

impl NetInfo {
    pub(super) fn driver_node(&self) -> usize {
        self.pins[DRIVER_PIN].node
    }

    pub(super) fn sinks(&self) -> &[Pin] {
        &self.pins[DRIVER_PIN + 1..]
    }

    pub(super) fn hpwl(&self, network: &PipeNetwork) -> f64 {
        let (width, height) = bounding_extent(self.pins.iter().map(|pin| {
            let (x, y) = network.node_xy(pin.node);
            (f64::from(x), f64::from(y))
        }));
        width + height
    }

    /// A rectilinear 1-median minimises the unweighted sum of terminal-to-hub
    /// distances in a uniform fabric. For an even pin count, the midpoint of the
    /// median interval lets a two-pin connection move coherently at both ends.
    pub(super) fn terminal_hub(&self, network: &PipeNetwork) -> usize {
        fn middle(mut axis: Vec<i32>) -> i32 {
            let mid = axis.len() / 2;
            let is_even = axis.len().is_multiple_of(2);
            let (lower, &mut high, _) = axis.select_nth_unstable(mid);
            match lower.iter().max() {
                Some(&low) if is_even => low + (high - low) / 2,
                _ => high,
            }
        }
        let axis = |coordinate: fn(Tile) -> i32| {
            let pins = self.pins.iter();
            pins.map(|pin| coordinate(network.node_xy(pin.node)))
                .collect()
        };
        network.node_index(middle(axis(|(x, _)| x)), middle(axis(|(_, y)| y)))
    }
}

/// Nets that pass the constant and clock name tests of [`OptTransPlacerCfg`],
/// filtered once because names do not change.
pub(super) struct NameFilteredNets(Vec<(NetId, Arc<str>)>);

impl NameFilteredNets {
    pub(super) fn new(ctx: &Context, cfg: &OptTransPlacerCfg) -> Self {
        let nets = ctx.design.iter_alive_nets().filter_map(|(net_id, net)| {
            let name = ctx.name_of(net.name);
            (!cfg.net_filter.skips_name(name)).then(|| (net_id, Arc::from(name)))
        });
        Self(nets.collect())
    }

    pub(super) fn ids(&self) -> impl IndexedParallelIterator<Item = NetId> + '_ {
        self.0.par_iter().map(|&(net_id, _)| net_id)
    }

    /// The nets with a movable pin, largest first.
    pub(super) fn collect_net_infos(
        &self,
        ctx: &Context,
        cell_to_idx: &FxHashMap<CellId, usize>,
        positions: &Positions,
        network: &PipeNetwork,
        cfg: &OptTransPlacerCfg,
    ) -> Vec<NetInfo> {
        let mut infos: Vec<NetInfo> = self
            .0
            .par_iter()
            .filter_map(|(net_id, name)| {
                let net = ctx.design.net(*net_id);
                let driver = net.driver().filter(|_| net.num_users() > 0)?;
                let sinks = net.users().iter().filter(|user| user.is_valid());
                let pins: Vec<Pin> = std::iter::once(driver.cell)
                    .chain(sinks.map(|user| user.cell))
                    .map(|cell_id| Pin::new(ctx, cell_id, cell_to_idx, positions, network))
                    .collect();
                let is_movable = |pin: &Pin| pin.movable_cell().is_some();
                if pins.len() < 2 || !pins.iter().any(is_movable) {
                    return None;
                }
                let has_fixed_pin = !pins.iter().all(is_movable);
                Some(NetInfo {
                    name: Arc::clone(name),
                    pins,
                    path_weight: path_weight(*net_id, has_fixed_pin, cfg),
                    has_fixed_pin,
                })
            })
            .collect();
        infos.sort_by(|a, b| {
            let larger_first = b.pins.len().cmp(&a.pins.len());
            larger_first.then_with(|| a.name.cmp(&b.name))
        });
        infos
    }
}

fn path_weight(net_id: NetId, has_fixed_pin: bool, cfg: &OptTransPlacerCfg) -> f64 {
    let criticality = cfg.timing_criticality.get(&net_id).copied().unwrap_or(0.0);
    let timing = 1.0 + cfg.timing_weight.max(0.0) * f64::from(criticality).clamp(0.0, 1.0);
    if has_fixed_pin {
        timing * cfg.locked_pin_weight.max(0.0)
    } else {
        timing
    }
}

/// Moves every pin to the node of its cell. Pins, their sources and the net
/// order are fixed by the netlist, so nothing else changes between iterations.
pub(super) fn update_pin_nodes(
    net_infos: &mut [NetInfo],
    positions: &Positions,
    network: &PipeNetwork,
) {
    net_infos.par_iter_mut().for_each(|info| {
        for pin in &mut info.pins {
            pin.node = network.nearest_node(pin.source.position(positions));
        }
    });
}

/// Per cell, the `(net, pin)` index pairs that move with it.
pub(super) type CellNets = Vec<Vec<(usize, usize)>>;

pub(super) fn nets_by_cell(net_infos: &[NetInfo], n_cells: usize) -> CellNets {
    let mut cell_nets = vec![Vec::new(); n_cells];
    for (net_idx, info) in net_infos.iter().enumerate() {
        for (pin_idx, pin) in info.pins.iter().enumerate() {
            if let Some(cell_idx) = pin.movable_cell() {
                cell_nets[cell_idx].push((net_idx, pin_idx));
            }
        }
    }
    cell_nets
}
