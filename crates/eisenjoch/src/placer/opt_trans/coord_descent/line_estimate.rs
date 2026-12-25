//! Wirelength of the current positions as distinct tile edges on the Bresenham
//! lines from each driver to its sinks.

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::net_info::NameFilteredNets;
use crate::context::Context;
use crate::metrics::congestion::bresenham_line_into;
use crate::netlist::CellId;
use crate::placer::opt_trans::network::{PipeNetwork, Tile};
use crate::placer::opt_trans::positions::{PinSource, Positions};

pub(super) fn continuous_line_estimate(
    ctx: &Context,
    nets: &NameFilteredNets,
    cell_to_idx: &FxHashMap<CellId, usize>,
    positions: &Positions,
    network: &PipeNetwork,
) -> f64 {
    let tile_of = |cell_id: CellId| -> Tile {
        let (x, y) = PinSource::of(ctx, cell_id, cell_to_idx).position(positions);
        (x.round() as i32, y.round() as i32)
    };
    let node_of = |(x, y): Tile| network.node_index(x, y) as u32;
    let distinct_edges: usize = nets
        .ids()
        .map(|net_id| {
            let net = ctx.design.net(net_id);
            let Some(driver) = net.driver().filter(|_| net.num_users() > 0) else {
                return 0;
            };
            let from = tile_of(driver.cell);
            let mut edges: Vec<(u32, u32)> = Vec::with_capacity(8 * net.num_users());
            let mut points: Vec<Tile> = Vec::new();
            for user in net.users().iter().filter(|user| user.is_valid()) {
                let to = tile_of(user.cell);
                bresenham_line_into(&mut points, from.0, from.1, to.0, to.1);
                edges.extend(points.windows(2).map(|step| {
                    let (a, b) = (node_of(step[0]), node_of(step[1]));
                    (a.min(b), a.max(b))
                }));
            }
            edges.sort_unstable();
            edges.dedup();
            edges.len()
        })
        .sum();
    distinct_edges as f64
}
