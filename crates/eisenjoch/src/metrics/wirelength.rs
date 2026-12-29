use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashSet};

use super::bbox::{pin_cells, BoundingBox};
use super::congestion::{bresenham_line, estimate_congestion};
use crate::context::Context;
use crate::netlist::{CellId, NetId};

/// 0.0 for dead nets and nets with no driver or no users.
pub fn net_hpwl(ctx: &Context, net: NetId) -> f64 {
    hpwl_of(ctx, net, |_| true)
}

pub fn total_hpwl(ctx: &Context) -> f64 {
    total(ctx, net_hpwl)
}

/// HPWL over the locked cells only: a lower bound on [`total_hpwl`] wherever the
/// movable cells go.
pub fn total_hpwl_locked_only(ctx: &Context) -> f64 {
    total(ctx, |ctx, net| {
        hpwl_of(ctx, net, |cell| ctx.cell(cell).bel_strength().is_locked())
    })
}

fn total(ctx: &Context, of_net: impl Fn(&Context, NetId) -> f64 + Sync) -> f64 {
    let nets: Vec<NetId> = ctx.design.iter_alive_nets().map(|(net, _)| net).collect();
    nets.par_iter().map(|&net| of_net(ctx, net)).sum()
}

#[inline]
fn hpwl_of(ctx: &Context, net: NetId, counts: impl Fn(CellId) -> bool) -> f64 {
    let net = ctx.net(net);
    if !net.is_alive() || !net.has_driver() {
        return 0.0;
    }
    BoundingBox::around(ctx, pin_cells(&net).filter(|&cell| counts(cell))).map_or(0.0, |cells| {
        f64::from((cells.x1 - cells.x0) + (cells.y1 - cells.y0))
    })
}

/// Unique tile-edge crossings over all driver-to-sink Bresenham lines, a cheap
/// Steiner-tree estimate.
pub fn net_line_estimate(ctx: &Context, net: NetId) -> f64 {
    const EDGES_PER_SINK: usize = 16;

    let net = ctx.net(net);
    if !net.is_alive() {
        return 0.0;
    }
    let Some(driver) = net.driver().and_then(|pin| ctx.cell_loc(pin.cell)) else {
        return 0.0;
    };
    let width = ctx.chipdb().width();
    let tile = |(x, y): (i32, i32)| (y * width + x) as u32;

    let mut edges: FxHashSet<(u32, u32)> =
        FxHashSet::with_capacity_and_hasher(net.fanout() * EDGES_PER_SINK, FxBuildHasher);
    for sink in net.connected_users() {
        if let Some(sink) = ctx.cell_loc(sink.cell) {
            let line = bresenham_line(driver.x, driver.y, sink.x, sink.y);
            edges.extend(line.windows(2).map(|step| {
                let (from, to) = (tile(step[0]), tile(step[1]));
                (from.min(to), from.max(to))
            }));
        }
    }
    edges.len() as f64
}

pub fn total_line_estimate(ctx: &Context) -> f64 {
    total(ctx, net_line_estimate)
}

/// Σ_edge (demand / capacity)² over all tile edges, so unlike
/// [`total_line_estimate`] it measures contention between nets.
pub fn total_congestion_cost(ctx: &Context) -> f64 {
    let report = estimate_congestion(ctx, 0.0);
    let ratios = report.h_congestion.iter().chain(&report.v_congestion);
    ratios.flatten().map(|ratio| ratio * ratio).sum()
}

/// Bound wire count over all nets.
pub fn total_routed_wirelength(ctx: &Context) -> usize {
    ctx.design
        .iter_alive_nets()
        .map(|(_, net)| net.wires.len())
        .sum()
}
