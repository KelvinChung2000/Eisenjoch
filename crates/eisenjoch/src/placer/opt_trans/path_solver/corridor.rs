//! The region around a net's pins that its path solve may enter.

use super::super::config::PathSolverCfg;
use super::super::network::PipeNetwork;
use super::workspace::PathSolverWorkspace;

pub(super) struct CorridorSink {
    xy: (i32, i32),
    direct: i32,
}

fn manhattan((ax, ay): (i32, i32), (bx, by): (i32, i32)) -> i32 {
    (ax - bx).abs() + (ay - by).abs()
}

/// Marks every node whose detour from the source to some sink stays within
/// `stretch * direct + halo`. Returns false when no sink has demand.
pub(in super::super) fn mark_corridor(
    network: &PipeNetwork,
    source_node: usize,
    sink_demands: &[(usize, f64)],
    cfg: &PathSolverCfg,
    ws: &mut PathSolverWorkspace,
) -> bool {
    let source = network.node_xy(source_node);
    let (mut min_x, mut min_y) = source;
    let (mut max_x, mut max_y) = source;
    let mut max_direct = 0i32;
    for &(node, _) in sink_demands.iter().filter(|&&(_, demand)| demand != 0.0) {
        let xy = network.node_xy(node);
        min_x = min_x.min(xy.0);
        max_x = max_x.max(xy.0);
        min_y = min_y.min(xy.1);
        max_y = max_y.max(xy.1);
        let direct = manhattan(source, xy).max(1);
        max_direct = max_direct.max(direct);
        ws.corridor_sinks.push(CorridorSink { xy, direct });
    }
    if ws.corridor_sinks.is_empty() {
        return false;
    }

    let shape = cfg.corridor.shape();
    let halo = shape
        .min_halo
        .max((max_direct + shape.span_per_halo - 1) / shape.span_per_halo)
        .min(cfg.corridor.max_halo);
    for y in (min_y - halo).max(0)..=(max_y + halo).min(network.height - 1) {
        for x in (min_x - halo).max(0)..=(max_x + halo).min(network.width - 1) {
            let from_source = manhattan(source, (x, y));
            let inside = ws.corridor_sinks.iter().any(|sink| {
                let via = from_source + manhattan((x, y), sink.xy);
                f64::from(via) <= shape.stretch * f64::from(sink.direct) + f64::from(halo)
            });
            if inside {
                let node = network.node_index(x, y);
                ws.in_corridor[node] = true;
                ws.corridor_marked.push(node);
            }
        }
    }
    if cfg.fast_sweeping {
        let in_corridor = &ws.in_corridor;
        let long_pipes = network.tile_grid.long_pipes.iter().copied();
        ws.corridor_long_pipes.extend(long_pipes.filter(|&idx| {
            let pipe = &network.pipes[idx as usize];
            in_corridor[pipe.from as usize] && in_corridor[pipe.to as usize]
        }));
    }
    true
}
