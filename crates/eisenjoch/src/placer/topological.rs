//! Sugiyama-style start layout: longest-path layers on driver-to-user edges set X,
//! barycenter sweeps order Y within a layer.

use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::VecDeque;

use super::analytic::clamp_positions;

/// Nets above this are skipped so clocks and resets don't dominate.
const FANOUT_CAP: usize = 32;
const SWEEPS: usize = 6;

#[derive(Clone, Copy)]
enum Endpoint {
    Movable(usize),
    Fixed { x: f64, y: f64 },
}

struct Edge {
    driver: usize,
    user: usize,
    weight: f64,
}

/// Weighted sum of the fixed neighbours' positions of one cell.
#[derive(Clone, Copy, Default)]
struct Anchor {
    sum_x: f64,
    sum_y: f64,
    weight: f64,
}

struct ConnectivityGraph {
    edges: Vec<Edge>,
    anchors: Vec<Anchor>,
}

impl ConnectivityGraph {
    fn build(ctx: &Context, cells: &[CellId]) -> Self {
        let index_of: FxHashMap<CellId, usize> =
            cells.iter().enumerate().map(|(i, &c)| (c, i)).collect();
        let resolve = |cell: CellId| -> Option<Endpoint> {
            let root = ctx.design.cell(cell).cluster.unwrap_or(cell);
            if let Some(&i) = index_of.get(&root) {
                return Some(Endpoint::Movable(i));
            }
            let loc = ctx.cell_loc(root).or_else(|| ctx.cell_loc(cell))?;
            Some(Endpoint::Fixed {
                x: f64::from(loc.x),
                y: f64::from(loc.y),
            })
        };

        let mut graph = Self {
            edges: Vec::new(),
            anchors: vec![Anchor::default(); cells.len()],
        };
        for (_, net) in ctx.design.iter_alive_nets() {
            let fanout = net.users().len();
            if fanout == 0 || fanout > FANOUT_CAP {
                continue;
            }
            let weight = 1.0 / fanout as f64;
            let Some(driver) = net.driver().and_then(|pin| resolve(pin.cell)) else {
                continue;
            };
            let users = net.users().iter().filter(|user| user.is_valid());
            for user in users.filter_map(|user| resolve(user.cell)) {
                graph.connect(driver, user, weight);
            }
        }
        graph
    }

    fn connect(&mut self, driver: Endpoint, user: Endpoint, weight: f64) {
        match (driver, user) {
            (Endpoint::Movable(driver), Endpoint::Movable(user)) => {
                if driver != user {
                    self.edges.push(Edge {
                        driver,
                        user,
                        weight,
                    });
                }
            }
            (Endpoint::Movable(cell), Endpoint::Fixed { x, y })
            | (Endpoint::Fixed { x, y }, Endpoint::Movable(cell)) => {
                let anchor = &mut self.anchors[cell];
                anchor.sum_x += weight * x;
                anchor.sum_y += weight * y;
                anchor.weight += weight;
            }
            (Endpoint::Fixed { .. }, Endpoint::Fixed { .. }) => {}
        }
    }

    /// Per edge, whether a depth-first walk finds it closing a cycle.
    fn back_edges(&self) -> Vec<bool> {
        let n = self.anchors.len();
        let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (index, edge) in self.edges.iter().enumerate() {
            outgoing[edge.driver].push(index);
        }
        let mut visited = vec![false; n];
        let mut on_stack = vec![false; n];
        let mut is_back = vec![false; self.edges.len()];
        for start in 0..n {
            if visited[start] {
                continue;
            }
            visited[start] = true;
            on_stack[start] = true;
            let mut stack = vec![(start, 0)];
            while let Some((cell, next)) = stack.last_mut() {
                let Some(&edge) = outgoing[*cell].get(*next) else {
                    on_stack[*cell] = false;
                    stack.pop();
                    continue;
                };
                *next += 1;
                let user = self.edges[edge].user;
                if on_stack[user] {
                    is_back[edge] = true;
                } else if !visited[user] {
                    visited[user] = true;
                    on_stack[user] = true;
                    stack.push((user, 0));
                }
            }
        }
        is_back
    }
}

/// The acyclic part of the graph. Each list holds `(neighbour, weight)`.
struct ForwardEdges {
    drivers: Vec<Vec<(usize, f64)>>,
    users: Vec<Vec<(usize, f64)>>,
}

impl ForwardEdges {
    fn of(graph: &ConnectivityGraph, is_back: &[bool]) -> Self {
        let n = graph.anchors.len();
        let mut forward = Self {
            drivers: vec![Vec::new(); n],
            users: vec![Vec::new(); n],
        };
        for (edge, _) in graph.edges.iter().zip(is_back).filter(|(_, &back)| !back) {
            forward.users[edge.driver].push((edge.user, edge.weight));
            forward.drivers[edge.user].push((edge.driver, edge.weight));
        }
        forward
    }

    /// The cells of each layer, where a cell's layer is its longest path from a source.
    fn longest_path_layers(&self) -> Vec<Vec<usize>> {
        let n = self.drivers.len();
        let mut pending_drivers: Vec<usize> = self.drivers.iter().map(Vec::len).collect();
        let mut ready: VecDeque<usize> = (0..n).filter(|&v| pending_drivers[v] == 0).collect();
        let mut layer_of = vec![0usize; n];
        while let Some(cell) = ready.pop_front() {
            for &(user, _) in &self.users[cell] {
                layer_of[user] = layer_of[user].max(layer_of[cell] + 1);
                pending_drivers[user] -= 1;
                if pending_drivers[user] == 0 {
                    ready.push_back(user);
                }
            }
        }

        let n_layers = layer_of.iter().max().map_or(1, |&last| last + 1);
        let mut layers = vec![Vec::new(); n_layers];
        for (cell, &layer) in layer_of.iter().enumerate() {
            layers[layer].push(cell);
        }
        layers
    }
}

/// The centre of slot `rank` when `count` slots share `[0, extent]`.
fn slot_centre(rank: usize, count: usize, extent: f64) -> f64 {
    (rank as f64 + 0.5) * extent / count as f64
}

/// Orders one layer by the barycenter of each cell's `neighbours` and anchor.
fn sweep_layer(
    layer: &[usize],
    neighbours: &[Vec<(usize, f64)>],
    anchors: &[Anchor],
    cell_y: &mut [f64],
    max_y: f64,
) {
    let mut barycenters: Vec<(usize, f64)> = layer
        .iter()
        .map(|&cell| {
            let anchor = &anchors[cell];
            let (sum, weight) = neighbours[cell].iter().fold(
                (anchor.sum_y, anchor.weight),
                |(sum, total), &(other, weight)| (sum + weight * cell_y[other], total + weight),
            );
            let y = if weight > 0.0 {
                sum / weight
            } else {
                cell_y[cell]
            };
            (cell, y)
        })
        .collect();
    barycenters.sort_by(|a, b| a.1.total_cmp(&b.1));
    for (rank, &(cell, _)) in barycenters.iter().enumerate() {
        cell_y[cell] = slot_centre(rank, layer.len(), max_y);
    }
}

/// Scales the layout about its centroid until it fills `density` of the per-tile
/// capacity. Unscaled, it spans the whole chip far too sparsely. An overly dense
/// start forces long legalization moves, so this expands as well as shrinks.
fn scale_to_density(cell_x: &mut [f64], cell_y: &mut [f64], density: f64) {
    const CAP_PER_TILE: f64 = 8.0;
    const MAX_STEPS: usize = 120;
    const RATIO_TOLERANCE: std::ops::RangeInclusive<f64> = 0.95..=1.05;
    const SHRINK_FACTOR: f64 = 0.92;
    const GROW_FACTOR: f64 = 1.08;

    let n = cell_x.len() as f64;
    let target_tiles = (n / (density * CAP_PER_TILE)).max(1.0);
    let cx = cell_x.iter().sum::<f64>() / n;
    let cy = cell_y.iter().sum::<f64>() / n;
    let mut scale = 1.0_f64;
    let mut occupied_tiles = 0usize;
    for _ in 0..MAX_STEPS {
        let occupied: FxHashSet<(i32, i32)> = cell_x
            .iter()
            .zip(&*cell_y)
            .map(|(x, y)| (cx + (x - cx) * scale, cy + (y - cy) * scale))
            .map(|(x, y)| (x.round() as i32, y.round() as i32))
            .collect();
        occupied_tiles = occupied.len();
        let ratio = occupied_tiles as f64 / target_tiles;
        if RATIO_TOLERANCE.contains(&ratio) {
            break;
        }
        scale *= if ratio > 1.0 {
            SHRINK_FACTOR
        } else {
            GROW_FACTOR
        };
    }
    for x in cell_x {
        *x = cx + (*x - cx) * scale;
    }
    for y in cell_y {
        *y = cy + (*y - cy) * scale;
    }
    log::info!(
        "  topological compress: density={density:.2} target_tiles={target_tiles:.0} final_tiles={occupied_tiles} scale={scale:.3} center=({cx:.1},{cy:.1})"
    );
}

/// Deterministic layered positions, blind to the chipdb's tile types.
/// `EISENJOCH_OT_TOPO_DENSITY` (default 0.6) is the fraction of per-tile capacity the
/// layout is scaled to fill; a value outside `(0, 1)` disables the scaling.
pub fn init_positions_topological(
    ctx: &Context,
    cells: &[CellId],
    cell_x: &mut [f64],
    cell_y: &mut [f64],
) {
    if cells.is_empty() {
        return;
    }
    let max_x = f64::from(ctx.chipdb().width() - 1);
    let max_y = f64::from(ctx.chipdb().height() - 1);

    let graph = ConnectivityGraph::build(ctx, cells);
    let is_back = graph.back_edges();
    let forward = ForwardEdges::of(&graph, &is_back);
    let layers = forward.longest_path_layers();
    for (index, layer) in layers.iter().enumerate() {
        for (rank, &cell) in layer.iter().enumerate() {
            cell_x[cell] = slot_centre(index, layers.len(), max_x);
            cell_y[cell] = slot_centre(rank, layer.len(), max_y);
        }
    }

    let anchors = &graph.anchors;
    for _ in 0..SWEEPS {
        for layer in &layers[1..] {
            sweep_layer(layer, &forward.drivers, anchors, cell_y, max_y);
        }
        for layer in layers.iter().rev().skip(1) {
            sweep_layer(layer, &forward.users, anchors, cell_y, max_y);
        }
    }
    for (x, anchor) in cell_x.iter_mut().zip(anchors) {
        if anchor.weight > 0.0 {
            *x = (*x + anchor.sum_x) / (1.0 + anchor.weight);
        }
    }

    let density = crate::env::var::<f64>("EISENJOCH_OT_TOPO_DENSITY").unwrap_or(0.6);
    if density > 0.0 && density < 1.0 && cells.len() >= 2 {
        scale_to_density(cell_x, cell_y, density);
    }
    clamp_positions(cell_x, cell_y, max_x, max_y);

    log::info!(
        "  topological init: n_movable={}, n_edges={}, n_layers={}, back_edges={}, n_anchored={}",
        cells.len(),
        graph.edges.len(),
        layers.len(),
        is_back.iter().filter(|&&back| back).count(),
        anchors.iter().filter(|a| a.weight > 0.0).count(),
    );
}
