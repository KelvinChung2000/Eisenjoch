//! Congestion estimated from Bresenham driver-to-sink lines. Each tile owns its
//! east and south edges; west and north are its neighbours' east and south.

use crate::context::Context;
use crate::netlist::NetId;
use rayon::prelude::*;

const WIRES_PER_EDGE_TRACK: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Crosses an east edge.
    Horizontal,
    /// Crosses a south edge.
    Vertical,
}

/// One value per tile, indexed `[y][x]`.
pub type TileGrid = Vec<Vec<f64>>;

/// One value for the east edge and one for the south edge of each tile.
pub type EdgeGrids = (TileGrid, TileGrid);

#[derive(Debug, Clone)]
pub struct CongestionReport {
    pub h_congestion: TileGrid,
    pub v_congestion: TileGrid,
    pub max_congestion: f64,
    pub avg_congestion: f64,
    pub hotspot: (i32, i32),
    pub hotspot_axis: Axis,
    /// Edges above the threshold, as `(x, y, axis, congestion)`.
    pub hot_edges: Vec<(i32, i32, Axis, f64)>,
}

/// Grid points from (x0, y0) to (x1, y1), both endpoints included.
pub fn bresenham_line(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    let mut points = Vec::new();
    bresenham_line_into(&mut points, x0, y0, x1, y1);
    points
}

/// As [`bresenham_line`], into a reusable buffer.
pub fn bresenham_line_into(points: &mut Vec<(i32, i32)>, x0: i32, y0: i32, x1: i32, y1: i32) {
    points.clear();

    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };

    let mut x = x0;
    let mut y = y0;

    if dx >= dy {
        let mut err = dx / 2;
        for _ in 0..=dx {
            points.push((x, y));
            err -= dy;
            if err < 0 {
                y += sy;
                err += dx;
            }
            x += sx;
        }
    } else {
        let mut err = dy / 2;
        for _ in 0..=dy {
            points.push((x, y));
            err -= dx;
            if err < 0 {
                x += sx;
                err += dy;
            }
            y += sy;
        }
    }
}

/// `max(nwires / WIRES_PER_EDGE_TRACK, 1)` for both edges of a tile: the generic
/// chipdb has no per-direction wire types.
pub fn compute_tile_capacities(ctx: &Context) -> EdgeGrids {
    let chipdb = ctx.chipdb();
    let width = chipdb.width();
    let capacity = |tile| {
        let wires = chipdb.tile_type(tile).wires.get().len() as f64;
        (wires / WIRES_PER_EDGE_TRACK).max(1.0)
    };
    let capacities: TileGrid = (0..chipdb.height())
        .map(|y| (0..width).map(|x| capacity(y * width + x)).collect())
        .collect();
    (capacities.clone(), capacities)
}

/// Demand from [`compute_net_demand`] against [`compute_tile_capacities`].
pub fn estimate_congestion(ctx: &Context, threshold: f64) -> CongestionReport {
    congestion_report(
        &compute_net_demand(ctx),
        &compute_tile_capacities(ctx),
        threshold,
    )
}

/// The demand to capacity ratio of each edge inside the grid.
pub fn congestion_report(
    demand: &EdgeGrids,
    capacity: &EdgeGrids,
    threshold: f64,
) -> CongestionReport {
    let height = demand.0.len();
    let width = demand.0.first().map_or(0, Vec::len);

    let mut report = CongestionReport {
        h_congestion: vec![vec![0.0; width]; height],
        v_congestion: vec![vec![0.0; width]; height],
        max_congestion: 0.0,
        avg_congestion: 0.0,
        hotspot: (0, 0),
        hotspot_axis: Axis::Horizontal,
        hot_edges: Vec::new(),
    };
    let mut sum = 0.0;
    let mut edges = 0u64;

    for y in 0..height {
        for x in 0..width {
            for axis in [Axis::Horizontal, Axis::Vertical] {
                let (inside, demand, capacity, congestion) = match axis {
                    Axis::Horizontal => (
                        x + 1 < width,
                        &demand.0,
                        &capacity.0,
                        &mut report.h_congestion,
                    ),
                    Axis::Vertical => (
                        y + 1 < height,
                        &demand.1,
                        &capacity.1,
                        &mut report.v_congestion,
                    ),
                };
                if !inside {
                    continue;
                }
                let ratio = demand[y][x] / capacity[y][x];
                congestion[y][x] = ratio;
                sum += ratio;
                edges += 1;
                if ratio > report.max_congestion {
                    report.max_congestion = ratio;
                    report.hotspot = (x as i32, y as i32);
                    report.hotspot_axis = axis;
                }
                if ratio > threshold {
                    report.hot_edges.push((x as i32, y as i32, axis, ratio));
                }
            }
        }
    }

    if edges > 0 {
        report.avg_congestion = sum / edges as f64;
    }
    report
}

/// The number of driver-to-sink lines that cross each tile edge.
pub fn compute_net_demand(ctx: &Context) -> EdgeGrids {
    let chipdb = ctx.chipdb();
    let zero = || {
        let grid = vec![vec![0.0; chipdb.width() as usize]; chipdb.height() as usize];
        (grid.clone(), grid)
    };
    let nets: Vec<NetId> = ctx.design.iter_alive_nets().map(|(net, _)| net).collect();
    nets.par_iter()
        .fold(zero, |mut demand, &net| {
            add_net_demand(ctx, net, &mut demand);
            demand
        })
        .reduce(zero, |mut total, part| {
            add_grid(&mut total.0, &part.0);
            add_grid(&mut total.1, &part.1);
            total
        })
}

fn add_grid(total: &mut TileGrid, part: &TileGrid) {
    for (total, part) in total.iter_mut().flatten().zip(part.iter().flatten()) {
        *total += part;
    }
}

fn add_net_demand(ctx: &Context, net: NetId, demand: &mut EdgeGrids) {
    let net = ctx.net(net);
    let Some(driver) = net.driver().and_then(|pin| ctx.cell_loc(pin.cell)) else {
        return;
    };
    for sink in net.connected_users() {
        if let Some(sink) = ctx.cell_loc(sink.cell) {
            let line = bresenham_line(driver.x, driver.y, sink.x, sink.y);
            add_edge_crossings(&line, demand);
        }
    }
}

/// Add one to each edge that a line inside the grid crosses.
pub fn add_edge_crossings(line: &[(i32, i32)], (east, south): &mut EdgeGrids) {
    for step in line.windows(2) {
        let ((x1, y1), (x2, y2)) = (step[0], step[1]);
        if x1 != x2 {
            let (x, y) = if x1 < x2 { (x1, y1) } else { (x2, y2) };
            east[y as usize][x as usize] += 1.0;
        }
        if y1 != y2 {
            let (x, y) = if y1 < y2 { (x1, y1) } else { (x2, y2) };
            south[y as usize][x as usize] += 1.0;
        }
    }
}
