//! The Bresenham-logit path model: route templates along rasterized lines
//! instead of a network solve.

use super::dist_cache::{cache_radius_tiles, NetInfo};
use super::net_info::{net_path_weight, source_node, SolveAccum};
use super::solve::{merge_chunk_usage, shrink_dist_row, solve_windowed};
use crate::metrics::congestion::bresenham_line;
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::network::PipeNetwork;
use crate::placer::opt_trans::path_solver::{self};
use crate::placer::opt_trans::resistance::ResistanceModel;
use rustc_hash::FxHashMap;

/// Bresenham-template solve over every net. With `dist_rows` it also writes
/// each net's surrogate field; without, it only books usage.
pub(super) fn solve_all_nets_bresenham_logit(
    network: &PipeNetwork,
    net_infos: &[NetInfo],
    cfg: &OptTransPlacerCfg,
    solve_pool: &rayon::ThreadPool,
    dist_rows: &mut [FxHashMap<u32, f32>],
    collect_usage: bool,
) -> SolveAccum {
    assert_eq!(
        dist_rows.len(),
        net_infos.len(),
        "DistCache must hold exactly one row per net being solved"
    );
    bresenham_pass(
        network,
        net_infos,
        cfg,
        solve_pool,
        dist_rows,
        collect_usage,
        |row, info, pin_xy| {
            row.clear();
            if let Some(source) = source_node(info) {
                fill_bresenham_surrogate_field(network, source, info, pin_xy, row);
            }
        },
    )
}

pub(super) fn solve_bresenham_usage_only(
    network: &PipeNetwork,
    net_infos: &[NetInfo],
    cfg: &OptTransPlacerCfg,
    solve_pool: &rayon::ThreadPool,
) -> SolveAccum {
    let mut no_rows = vec![(); net_infos.len()];
    bresenham_pass(
        network,
        net_infos,
        cfg,
        solve_pool,
        &mut no_rows,
        true,
        |_, _, _| {},
    )
}

fn bresenham_pass<T: Send>(
    network: &PipeNetwork,
    net_infos: &[NetInfo],
    cfg: &OptTransPlacerCfg,
    solve_pool: &rayon::ThreadPool,
    slots: &mut [T],
    collect_usage: bool,
    write_slot: impl Fn(&mut T, &NetInfo, &mut Vec<(i32, i32)>) + Sync + Send,
) -> SolveAccum {
    let batch_size =
        path_solver::auto_batch_size(cfg.net_parallel_batch_size, net_infos.len(), solve_pool);
    let mut edge_usage = vec![
        0.0;
        if collect_usage {
            network.num_pipes()
        } else {
            0
        }
    ];
    let (chunks, energy) = solve_windowed(
        net_infos,
        slots,
        batch_size,
        solve_pool,
        &mut edge_usage,
        Vec::new,
        |pin_xy, _, info, slot, failures: &mut usize, flows| {
            write_slot(slot, info, pin_xy);
            let Some(source) = source_node(info) else {
                *failures += 1;
                return 0.0;
            };
            let sinks: Vec<usize> = info
                .pins
                .iter()
                .filter(|pin| !pin.is_driver)
                .map(|pin| pin.node)
                .collect();
            if sinks.is_empty() {
                *failures += 1;
                return 0.0;
            }
            let result =
                solve_net_bresenham_logit(network, source, &sinks, collect_usage.then_some(flows));
            *failures += result.failures;
            net_path_weight(info, cfg) * result.energy
        },
    );
    let mut accum = merge_chunk_usage(Vec::new(), 0);
    accum.edge_usage = edge_usage;
    accum.energy = energy;
    accum.stats.total_solves = net_infos.len();
    accum.stats.failures = chunks.iter().sum();
    accum
}

struct TemplateSolveResult {
    energy: f64,
    failures: usize,
}

/// Book each sink's template usage as one `(pipe, share)` pair per template
/// pipe, in template order.
fn solve_net_bresenham_logit(
    network: &PipeNetwork,
    source: usize,
    sinks: &[usize],
    mut flows: Option<&mut Vec<(u32, f64)>>,
) -> TemplateSolveResult {
    let mut energy = 0.0;
    let mut failures = 0usize;
    for &sink in sinks {
        let templates = build_route_templates(network, source, sink);
        if templates.is_empty() {
            failures += 1;
            continue;
        }

        let mut min_cost = f64::INFINITY;
        let mut costs = Vec::with_capacity(templates.len());
        for path in &templates {
            let cost = template_path_cost(network, path);
            if cost.is_finite() {
                min_cost = min_cost.min(cost);
            }
            costs.push(cost);
        }
        if !min_cost.is_finite() {
            failures += 1;
            continue;
        }

        let mut z = 0.0f64;
        let mut weights = Vec::with_capacity(costs.len());
        for &cost in &costs {
            let w = if cost.is_finite() {
                (-path_solver::LOGIT_THETA * (cost - min_cost)).exp()
            } else {
                0.0
            };
            z += w;
            weights.push(w);
        }
        if z <= 0.0 || !z.is_finite() {
            failures += 1;
            continue;
        }

        // Canonical per-net energy: shortest template-path cost (demand=1 per
        // sink in the Bresenham surrogate). `z`/`weights` still drive the
        // logit edge-usage spread below, but the scalar we report/minimize is
        // the same physical "routed cost" as the dial-logit path uses.
        energy += min_cost;
        if let Some(flows) = flows.as_deref_mut() {
            for (path, weight) in templates.iter().zip(weights) {
                if weight <= 0.0 {
                    continue;
                }
                let p = weight / z;
                flows.extend(path.iter().map(|&pipe_idx| (pipe_idx as u32, p)));
            }
        }
    }

    TemplateSolveResult { energy, failures }
}

fn template_path_cost(network: &PipeNetwork, path: &[usize]) -> f64 {
    if path.is_empty() {
        return 0.0;
    }
    let mut cost = 0.0;
    for &pipe_idx in path {
        let pipe_cost = network.pipe_cost(pipe_idx);
        if !pipe_cost.is_finite() || pipe_cost <= 0.0 {
            return f64::INFINITY;
        }
        cost += pipe_cost;
    }
    cost
}

/// The analytic surrogate field, written only within `cache_radius_tiles` of
/// one of the net's pins: the same window `write_dist_row` keeps for the
/// Dijkstra labels, and the only one DCD reads.
pub(super) fn fill_bresenham_surrogate_field(
    network: &PipeNetwork,
    source: usize,
    info: &NetInfo,
    pin_xy: &mut Vec<(i32, i32)>,
    dist_out: &mut FxHashMap<u32, f32>,
) {
    let r = cache_radius_tiles();
    let src = &network.nodes[source];
    pin_xy.clear();
    pin_xy.extend(info.pins.iter().map(|pin| {
        let node = &network.nodes[pin.node];
        (node.tile_x, node.tile_y)
    }));
    pin_xy.sort_unstable();
    pin_xy.dedup();
    for &(px, py) in pin_xy.iter() {
        for y in (py - r).max(0)..=(py + r).min(network.height - 1) {
            let reach = r - (y - py).abs();
            for x in (px - reach).max(0)..=(px + reach).min(network.width - 1) {
                let node_idx = network.node_index(x, y);
                if dist_out.contains_key(&(node_idx as u32)) {
                    continue;
                }
                let manhattan = ((x - src.tile_x).abs() + (y - src.tile_y).abs()) as f64;
                // Sparse route templates provide the usage estimate. The DCD
                // field is deliberately a cheap smooth surrogate: route length
                // plus a local BPR-like pressure sample around the node.
                dist_out.insert(
                    node_idx as u32,
                    (manhattan + local_node_pressure(network, node_idx)) as f32,
                );
            }
        }
    }
    shrink_dist_row(dist_out);
}

fn local_node_pressure(network: &PipeNetwork, node: usize) -> f64 {
    let model = ResistanceModel;
    let mut pressure = 0.0;
    let mut n = 0usize;
    let adj = &network.flat_adjacency;
    for e in adj.range(node) {
        let pipe = &network.pipes[adj.pipe_idx[e] as usize];
        if pipe.capacity <= 0.0 || pipe.base_resistance <= 0.0 {
            continue;
        }
        if pipe.net_count > 0.0 {
            let r_ratio = model.effective_resistance(pipe) / pipe.base_resistance;
            pressure += (r_ratio - 1.0).max(0.0);
            n += 1;
        }
    }
    if n == 0 {
        0.0
    } else {
        pressure / n as f64
    }
}

fn build_route_templates(
    network: &PipeNetwork,
    source: usize,
    sink: usize,
) -> Vec<Vec<usize>> {
    let s = &network.nodes[source];
    let t = &network.nodes[sink];
    let mut templates = Vec::with_capacity(5);

    push_template_from_points(
        network,
        &bresenham_line(s.tile_x, s.tile_y, t.tile_x, t.tile_y),
        &mut templates,
    );
    push_template_from_points(
        network,
        &orthogonal_points(s.tile_x, s.tile_y, t.tile_x, t.tile_y, true),
        &mut templates,
    );
    push_template_from_points(
        network,
        &orthogonal_points(s.tile_x, s.tile_y, t.tile_x, t.tile_y, false),
        &mut templates,
    );

    let span = (t.tile_x - s.tile_x).abs() + (t.tile_y - s.tile_y).abs();
    let offset = (span / 8).clamp(2, 16);
    let (px, py) = perpendicular_step(t.tile_x - s.tile_x, t.tile_y - s.tile_y);
    for sign in [1, -1] {
        let ox = px * offset * sign;
        let oy = py * offset * sign;
        let a = (
            (s.tile_x + ox).clamp(0, network.width - 1),
            (s.tile_y + oy).clamp(0, network.height - 1),
        );
        let b = (
            (t.tile_x + ox).clamp(0, network.width - 1),
            (t.tile_y + oy).clamp(0, network.height - 1),
        );
        let mut points = Vec::new();
        append_points(&mut points, &bresenham_line(s.tile_x, s.tile_y, a.0, a.1));
        append_points(&mut points, &bresenham_line(a.0, a.1, b.0, b.1));
        append_points(&mut points, &bresenham_line(b.0, b.1, t.tile_x, t.tile_y));
        push_template_from_points(network, &points, &mut templates);
    }

    templates.sort();
    templates.dedup();
    templates
}

fn append_points(dst: &mut Vec<(i32, i32)>, src: &[(i32, i32)]) {
    for &p in src {
        if dst.last().copied() != Some(p) {
            dst.push(p);
        }
    }
}

fn perpendicular_step(dx: i32, dy: i32) -> (i32, i32) {
    if dx.abs() >= dy.abs() {
        (0, dy.signum().max(1))
    } else {
        (dx.signum().max(1), 0)
    }
}

fn orthogonal_points(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    x_first: bool,
) -> Vec<(i32, i32)> {
    let mut out = Vec::new();
    out.push((x0, y0));
    if x_first {
        step_axis(&mut out, x1, y0);
        step_axis(&mut out, x1, y1);
    } else {
        step_axis(&mut out, x0, y1);
        step_axis(&mut out, x1, y1);
    }
    out
}

fn step_axis(out: &mut Vec<(i32, i32)>, x1: i32, y1: i32) {
    let Some(&(mut x, mut y)) = out.last() else {
        return;
    };
    while x != x1 {
        x += (x1 - x).signum();
        out.push((x, y));
    }
    while y != y1 {
        y += (y1 - y).signum();
        out.push((x, y));
    }
}

fn push_template_from_points(
    network: &PipeNetwork,
    points: &[(i32, i32)],
    templates: &mut Vec<Vec<usize>>,
) {
    let mut path = Vec::new();
    for pair in points.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        if x0 == x1 && y0 == y1 {
            continue;
        }
        if !append_orthogonal_step(network, x0, y0, x1, y1, &mut path) {
            return;
        }
    }
    templates.push(path);
}

fn append_orthogonal_step(
    network: &PipeNetwork,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    out: &mut Vec<usize>,
) -> bool {
    let dx = x1 - x0;
    let dy = y1 - y0;
    if dx.abs() + dy.abs() == 1 {
        return append_adjacent_pipe(network, x0, y0, x1, y1, out);
    }
    if dx.abs() == 1 && dy.abs() == 1 {
        let x_mid = (x1, y0);
        let y_mid = (x0, y1);
        let mut path_x = Vec::new();
        let mut path_y = Vec::new();
        let ok_x = append_adjacent_pipe(network, x0, y0, x_mid.0, x_mid.1, &mut path_x)
            && append_adjacent_pipe(network, x_mid.0, x_mid.1, x1, y1, &mut path_x);
        let ok_y = append_adjacent_pipe(network, x0, y0, y_mid.0, y_mid.1, &mut path_y)
            && append_adjacent_pipe(network, y_mid.0, y_mid.1, x1, y1, &mut path_y);
        match (ok_x, ok_y) {
            (true, true) => {
                if template_path_cost(network, &path_x) <= template_path_cost(network, &path_y) {
                    out.extend(path_x);
                } else {
                    out.extend(path_y);
                }
                true
            }
            (true, false) => {
                out.extend(path_x);
                true
            }
            (false, true) => {
                out.extend(path_y);
                true
            }
            (false, false) => false,
        }
    } else {
        false
    }
}

fn append_adjacent_pipe(
    network: &PipeNetwork,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    out: &mut Vec<usize>,
) -> bool {
    if x0 < 0 || x0 >= network.width || y0 < 0 || y0 >= network.height {
        return false;
    }
    if x1 < 0 || x1 >= network.width || y1 < 0 || y1 >= network.height {
        return false;
    }
    let a = network.node_index(x0, y0);
    let b = network.node_index(x1, y1);
    let Some(pipe_idx) = network.pipe_between(a, b) else {
        return false;
    };
    out.push(pipe_idx);
    true
}
