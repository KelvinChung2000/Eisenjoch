//! Continuous line-length estimate for the Beckmann placer.

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::analytic::NetFilter;
use rustc_hash::FxHashMap;

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

use crate::metrics::congestion::bresenham_line_into;

use super::network::PipeNetwork;

/// Pin position in network coords and the index of the cell whose motion drives
/// it; cluster children move rigidly with their root. The index is `None` only
/// for a fixed, already-placed cell.
fn pin_pos(
    ctx: &Context,
    cell_id: CellId,
    cell_to_idx: &FxHashMap<CellId, usize>,
    cell_x: &[f64],
    cell_y: &[f64],
    network: &PipeNetwork,
    coord_scale: f64,
) -> (f64, f64, Option<usize>) {
    if let Some(&idx) = cell_to_idx.get(&cell_id) {
        return (cell_x[idx], cell_y[idx], Some(idx));
    }

    let cell = ctx.design.cell(cell_id);

    if let Some(root_id) = cell.cluster {
        if root_id != cell_id {
            if let Some(&root_idx) = cell_to_idx.get(&root_id) {
                return (
                    cell_x[root_idx] + f64::from(cell.constr_x) / coord_scale,
                    cell_y[root_idx] + f64::from(cell.constr_y) / coord_scale,
                    Some(root_idx),
                );
            }
            let root_cell = ctx.design.cell(root_id);
            if let Some(root_bel) = root_cell.bel {
                let loc = ctx.bel(root_bel).loc();
                return (
                    f64::from(loc.x + cell.constr_x - network.x0) / coord_scale,
                    f64::from(loc.y + cell.constr_y - network.y0) / coord_scale,
                    None,
                );
            }
        }
    }

    if let Some(loc) = ctx.cell_loc(cell_id) {
        return (
            f64::from(loc.x - network.x0) / coord_scale,
            f64::from(loc.y - network.y0) / coord_scale,
            None,
        );
    }

    panic!(
        "demand::pin_pos: cell {} is neither movable, a placed cluster child, nor bound to a BEL",
        ctx.name_of(cell.name),
    );
}

pub(super) fn continuous_line_estimate(
    ctx: &Context,
    cell_to_idx: &FxHashMap<CellId, usize>,
    cell_x: &[f64],
    cell_y: &[f64],
    network: &PipeNetwork,
    net_filter: &NetFilter,
) -> f64 {
    let coord_scale = 1.0;
    let width = ctx.chipdb().width();
    let net_ids: Vec<_> = ctx
        .design
        .iter_alive_nets()
        .map(|(net_id, _)| net_id)
        .collect();

    net_ids
        .par_iter()
        .map(|&net_id| {
            let net = ctx.design.net(net_id);
            if net_filter.skips_name(ctx.name_of(net.name)) {
                return 0.0;
            }
            let Some(dp) = net.driver() else {
                return 0.0;
            };
            if net.num_users() == 0 {
                return 0.0;
            }

            let (dx, dy, _) = pin_pos(
                ctx,
                dp.cell,
                cell_to_idx,
                cell_x,
                cell_y,
                network,
                coord_scale,
            );
            let driver = (dx.round() as i32, dy.round() as i32);
            // Only the count of distinct tile edges matters and a net has few,
            // so sort and dedup instead of hashing.
            let mut edges: Vec<u64> = Vec::with_capacity(8 * net.num_users());
            let mut points: Vec<(i32, i32)> = Vec::new();

            for user in net.users() {
                if !user.is_valid() {
                    continue;
                }
                let (sx, sy, _) = pin_pos(
                    ctx,
                    user.cell,
                    cell_to_idx,
                    cell_x,
                    cell_y,
                    network,
                    coord_scale,
                );
                let sink = (sx.round() as i32, sy.round() as i32);
                bresenham_line_into(&mut points, driver.0, driver.1, sink.0, sink.1);
                for pair in points.windows(2) {
                    let (x1, y1) = pair[0];
                    let (x2, y2) = pair[1];
                    let a = (y1 * width + x1) as u32;
                    let b = (y2 * width + x2) as u32;
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    edges.push((u64::from(lo) << 32) | u64::from(hi));
                }
            }

            edges.sort_unstable();
            edges.dedup();
            edges.len() as f64
        })
        .reduce(|| 0.0, |a, b| a + b)
}
