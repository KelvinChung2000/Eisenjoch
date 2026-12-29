//! The Bresenham-logit path model: route templates along rasterised lines
//! instead of a network solve.

use super::dist_cache::{manhattan, DistRow};
use super::net_info::{NetInfo, Pin};
use super::solve::{shrink_dist_row, solve_windowed, SolveInputs, SolveOutcome, SolvePass};
use crate::metrics::congestion::bresenham_line;
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::network::{PipeNetwork, Tile};
use crate::placer::opt_trans::path_solver::LOGIT_THETA;
use crate::placer::opt_trans::report::mean;
use crate::placer::opt_trans::resistance::ResistanceModel;

/// The label pass writes each net's surrogate field; the usage pass leaves the
/// rows alone.
pub(super) fn solve_all_nets_bresenham_logit(
    inputs: &SolveInputs<'_>,
    rows: &mut [DistRow],
    pass: SolvePass,
) -> SolveOutcome {
    let SolveInputs { network, cfg, .. } = *inputs;
    solve_windowed(
        inputs,
        rows,
        pass,
        || (),
        |(), info, row, out| {
            if pass == SolvePass::Labels {
                fill_surrogate_field(row, info, network, cfg);
            }
            let mut energy = 0.0;
            for sink in info.sinks() {
                let Some(split) = LogitSplit::over_templates(network, info.driver_node(), sink)
                else {
                    out.stats.paths.failures += 1;
                    continue;
                };
                energy += split.min_cost;
                if pass == SolvePass::Usage {
                    for (path, share) in split.shares() {
                        out.flows.extend(path.iter().map(|&pipe| (pipe, share)));
                    }
                }
            }
            out.stats.paths.total_solves += 1;
            info.path_weight * energy
        },
    )
}

type Path = Vec<u32>;

/// Logit weights over the route templates of one sink.
struct LogitSplit {
    /// The energy of the sink: the same routed-cost scalar the Dial-logit path
    /// reports. The weights only spread usage.
    min_cost: f64,
    weights: Vec<(Path, f64)>,
    weight_sum: f64,
}

impl LogitSplit {
    /// `None` when no template has a finite cost.
    fn over_templates(network: &PipeNetwork, source: usize, sink: &Pin) -> Option<Self> {
        let templates = route_templates(network, source, sink.node);
        let costs: Vec<f64> = templates
            .iter()
            .map(|path| path_cost(network, path))
            .collect();
        let min_cost = costs.iter().copied().fold(f64::INFINITY, f64::min);
        if !min_cost.is_finite() {
            return None;
        }
        let weights: Vec<(Path, f64)> = templates
            .into_iter()
            .zip(costs)
            .map(|(path, cost)| (path, (-LOGIT_THETA * (cost - min_cost)).exp()))
            .collect();
        Some(Self {
            min_cost,
            weight_sum: weights.iter().map(|(_, weight)| weight).sum(),
            weights,
        })
    }

    /// Each template with its share of the sink's unit demand.
    fn shares(&self) -> impl Iterator<Item = (&Path, f64)> {
        self.weights
            .iter()
            .filter(|&&(_, weight)| weight > 0.0)
            .map(|(path, weight)| (path, weight / self.weight_sum))
    }
}

/// INFINITY for a path over an unusable pipe.
fn path_cost(network: &PipeNetwork, path: &[u32]) -> f64 {
    let mut total = 0.0;
    for &pipe in path {
        let cost = network.pipe_cost(pipe as usize);
        if !cost.is_finite() || cost <= 0.0 {
            return f64::INFINITY;
        }
        total += cost;
    }
    total
}

/// A cheap smooth surrogate of the distance labels: Manhattan distance to the
/// driver plus a local sample of the pipe pressure, within the cache radius of
/// each pin.
pub(super) fn fill_surrogate_field(
    row: &mut DistRow,
    info: &NetInfo,
    network: &PipeNetwork,
    cfg: &OptTransPlacerCfg,
) {
    let radius = cfg.cache_radius;
    let driver = network.node_xy(info.driver_node());
    let mut pin_nodes: Vec<usize> = info.pins.iter().map(|pin| pin.node).collect();
    pin_nodes.sort_unstable();
    pin_nodes.dedup();
    row.clear();
    for (pin_x, pin_y) in pin_nodes.into_iter().map(|node| network.node_xy(node)) {
        for y in (pin_y - radius).max(0)..=(pin_y + radius).min(network.height - 1) {
            let reach = radius - (y - pin_y).abs();
            for x in (pin_x - reach).max(0)..=(pin_x + reach).min(network.width - 1) {
                let node = network.node_index(x, y);
                row.entry(node as u32).or_insert_with(|| {
                    let distance = f64::from(manhattan((x, y), driver));
                    (distance + local_pressure(network, node, &cfg.resistance)) as f32
                });
            }
        }
    }
    shrink_dist_row(row);
}

/// Mean congestion markup over the used pipes at `node`.
fn local_pressure(network: &PipeNetwork, node: usize, model: &ResistanceModel) -> f64 {
    let adj = &network.flat_adjacency;
    let mut pressure = 0.0;
    let mut used_pipes = 0usize;
    for e in adj.range(node) {
        let pipe = &network.pipes[adj.pipe_idx[e] as usize];
        if pipe.capacity > 0.0 && pipe.base_resistance > 0.0 && pipe.net_count > 0.0 {
            let markup = model.effective_resistance(pipe) / pipe.base_resistance - 1.0;
            pressure += markup.max(0.0);
            used_pipes += 1;
        }
    }
    mean(pressure, used_pipes)
}

/// The distinct routable templates between two nodes: the straight line, both
/// L-shapes and a dogleg on either side.
fn route_templates(network: &PipeNetwork, source: usize, sink: usize) -> Vec<Path> {
    let from = network.node_xy(source);
    let to = network.node_xy(sink);
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let sidestep = ((dx.abs() + dy.abs()) / 8).clamp(2, 16);
    let dogleg = |sign: i32| {
        let shifted = |(x, y): Tile| {
            let (x, y) = if dx.abs() >= dy.abs() {
                (x, y + sign * sidestep)
            } else {
                (x + sign * sidestep, y)
            };
            (
                x.clamp(0, network.width - 1),
                y.clamp(0, network.height - 1),
            )
        };
        [from, shifted(from), shifted(to), to]
    };
    let mut templates: Vec<Path> = [
        &[from, to][..],
        &[from, (to.0, from.1), to],
        &[from, (from.0, to.1), to],
        &dogleg(1),
        &dogleg(-1),
    ]
    .into_iter()
    .filter_map(|corners| path_through(network, corners))
    .collect();
    templates.sort();
    templates.dedup();
    templates
}

/// The pipes along the straight lines between `corners`, or `None` where the
/// network has a gap.
fn path_through(network: &PipeNetwork, corners: &[Tile]) -> Option<Path> {
    let mut path = Path::new();
    for leg in corners.windows(2) {
        let points = bresenham_line(leg[0].0, leg[0].1, leg[1].0, leg[1].1);
        for step in points.windows(2) {
            path.extend(step_pipes(network, step[0], step[1])?);
        }
    }
    Some(path)
}

/// The cheapest one or two unit pipes between neighbouring tiles; x first on a tie.
fn step_pipes(network: &PipeNetwork, from: Tile, to: Tile) -> Option<Path> {
    let pipe = |a: Tile, b: Tile| {
        let nodes = (network.node_index(a.0, a.1), network.node_index(b.0, b.1));
        Some(network.pipe_between(nodes.0, nodes.1)? as u32)
    };
    if from.0 == to.0 || from.1 == to.1 {
        return Some(vec![pipe(from, to)?]);
    }
    let via = |corner: Tile| Some(vec![pipe(from, corner)?, pipe(corner, to)?]);
    match (via((to.0, from.1)), via((from.0, to.1))) {
        (Some(x_first), Some(y_first)) => {
            let x_is_cheaper = path_cost(network, &x_first) <= path_cost(network, &y_first);
            Some(if x_is_cheaper { x_first } else { y_first })
        }
        (x_first, y_first) => x_first.or(y_first),
    }
}
