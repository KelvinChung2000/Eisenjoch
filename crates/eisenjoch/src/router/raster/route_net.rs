//! Route one net: the corridor and raster per-net strategies.

use std::time::Instant;

use rustc_hash::FxHashSet;

use super::census::{note_failed_sink, note_net, FailedSink};
use super::corridor::{raster_corridor, CongestionMap};
use super::segment::{local_route, route_sink, segment_route, RasterCostModel};
use super::{
    add_path, net_deadline, sink_wires, sort_by_distance, tile_distance, wire_distance,
    RasterRouterCfg,
};
use crate::chipdb::WireId;
use crate::context::Context;
use crate::metrics::compute_bbox;
use crate::netlist::NetId;
use crate::router::net::{
    net_tree, resolve_source_wire, source_wire_const_value, RoutePlan, SinkRoute,
};
use crate::router::search::astar::AStarTrace;

const MAX_FAIL_PRINTS: usize = 100;

/// Plan `net` by the strategy `cfg` selects. A constant net, a net with nothing to route and a
/// net that no search could extend have no plan.
pub(super) fn plan_net(
    ctx: &Context,
    net: NetId,
    congestion: &CongestionMap,
    cfg: &RasterRouterCfg,
) -> Option<RoutePlan> {
    let source_wire = resolve_source_wire(ctx, net).ok()??;
    let sinks = sink_wires(ctx, net);
    if source_wire_const_value(ctx, source_wire) != 0 || sinks.is_empty() {
        return None;
    }
    let sink_routes = if cfg.use_corridor {
        route_corridors(ctx, net, source_wire, &sinks, congestion, cfg.filter_radius)?
    } else {
        route_nearest_first(ctx, net, source_wire, sinks, congestion, cfg)
    };
    (!sink_routes.is_empty()).then_some(RoutePlan {
        net,
        source_wire,
        sink_routes,
    })
}

/// Grows the tree toward the nearest sink, routing each hop along a
/// rasterized corridor. `None` when a hop fails.
fn route_corridors(
    ctx: &Context,
    net: NetId,
    source_wire: WireId,
    sinks: &[WireId],
    congestion: &CongestionMap,
    filter_radius: f32,
) -> Option<Vec<SinkRoute>> {
    let chipdb = ctx.chipdb();
    let mut tree = net_tree(ctx, net, source_wire);
    let mut tree_tiles: Vec<(i32, i32)> = tree
        .iter()
        .map(|wire| chipdb.tile_xy(wire.tile()))
        .collect();
    tree_tiles.sort_unstable();

    let mut remaining: Vec<(WireId, (i32, i32))> = sinks
        .iter()
        .map(|&wire| (wire, chipdb.tile_xy(wire.tile())))
        .collect();
    let mut sink_routes = Vec::new();
    while let Some((distance, nearest, start)) = remaining
        .iter()
        .enumerate()
        .flat_map(|(index, &(_, sink))| {
            tree_tiles
                .iter()
                .map(move |&tile| (tile_distance(sink, tile), index, tile))
        })
        .min_by_key(|&(distance, ..)| distance)
    {
        let (sink_wire, sink) = remaining.remove(nearest);
        if tree.contains(&sink_wire) {
            sink_routes.push(SinkRoute::held(sink_wire));
            continue;
        }
        let is_local = sink == start;
        let found = if is_local {
            local_route(ctx, net, &tree, sink_wire)
        } else {
            let (path, _) = raster_corridor(start, sink, congestion, filter_radius);
            segment_route(ctx, net, &tree, sink_wire, &path, congestion)
        };
        let Some(pips) = found else {
            let (sx, sy) = chipdb.tile_xy(source_wire.tile());
            let info = ctx.net(net);
            log::info!(
                "  FAIL net={} src=({sx},{sy}) sink=({},{}) dist={distance} delay={} clk={} users={} local={is_local}",
                info.name(),
                sink.0,
                sink.1,
                ctx.estimate_delay_for_net(net),
                info.clock_constraint(),
                info.num_users(),
            );
            return None;
        };
        tree_tiles.extend(pips.iter().map(|pip| chipdb.tile_xy(pip.tile())));
        add_path(chipdb, &mut tree, &pips, sink_wire);
        sink_routes.push(SinkRoute { sink_wire, pips });
    }
    Some(sink_routes)
}

/// Routes the nearest sink first, each from anywhere on the tree. Leaves out a sink that no
/// search reaches, as the cleanup pass extends the partial tree to it.
fn route_nearest_first(
    ctx: &Context,
    net: NetId,
    source_wire: WireId,
    mut sinks: Vec<WireId>,
    congestion: &CongestionMap,
    cfg: &RasterRouterCfg,
) -> Vec<SinkRoute> {
    let bbox = (cfg.bbox_margin > 0).then(|| compute_bbox(ctx, net, cfg.bbox_margin));
    let model = RasterCostModel {
        net,
        bbox: bbox.as_ref(),
        congestion,
    };
    let mut tree = net_tree(ctx, net, source_wire);
    sort_by_distance(ctx.chipdb(), source_wire, &mut sinks);
    let deadline = cfg
        .finish_net_deadline
        .map(|base| net_deadline(base, sinks.len()));

    let mut sink_routes = Vec::new();
    let mut skipped = 0;
    for (tried, &sink_wire) in sinks.iter().enumerate() {
        if deadline.is_some_and(|deadline| Instant::now() > deadline) {
            skipped = sinks.len() - tried;
            break;
        }
        if tree.contains(&sink_wire) {
            sink_routes.push(SinkRoute::held(sink_wire));
            continue;
        }
        let result = route_sink(ctx, &model, &tree, sink_wire, cfg.finish_visit_limit);
        if let Some(pips) = result.path {
            add_path(ctx.chipdb(), &mut tree, &pips, sink_wire);
            sink_routes.push(SinkRoute { sink_wire, pips });
        } else {
            report_failed_sink(ctx, net, source_wire, sink_wire, &tree, &result.trace);
        }
    }
    note_net(sinks.len(), sink_routes.len(), skipped);
    sink_routes
}

fn report_failed_sink(
    ctx: &Context,
    net: NetId,
    source_wire: WireId,
    sink_wire: WireId,
    tree: &FxHashSet<WireId>,
    trace: &AStarTrace,
) {
    let chipdb = ctx.chipdb();
    let distance = wire_distance(chipdb, source_wire, sink_wire);
    let tree_distance = tree
        .iter()
        .map(|&wire| wire_distance(chipdb, wire, sink_wire))
        .min()
        .expect("a tree holds its source wire");
    let index = note_failed_sink(&FailedSink {
        distance,
        tree: tree.len(),
        tree_distance,
        exit: trace.exit,
        approach: trace.min_approach,
    });
    if index < MAX_FAIL_PRINTS {
        let (sx, sy) = chipdb.tile_xy(source_wire.tile());
        let (tx, ty) = chipdb.tile_xy(sink_wire.tile());
        log::info!(
            "  raster_fail #{index}: net='{}' src=({sx},{sy}) sink=({tx},{ty}) dist={distance} tree={}",
            ctx.net(net).name(),
            tree.len(),
        );
    }
}
