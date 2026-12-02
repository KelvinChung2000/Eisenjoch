//! Route one net: the greedy and raster per-net strategies.

use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;
use rustc_hash::FxHashSet;

use super::corridor::{raster_corridor, CongestionMap};
use super::segment::{local_route, route_sink_astar, segment_route, RasterCostModel};
use super::RasterRouterCfg;
use crate::router::net::{
    collect_sink_wires, resolve_source_wire, source_wire_const_value, RoutePlan, SinkRoute,
};
use crate::router::search::astar::AStarExit;
use crate::router::RouterError;

// ---------------------------------------------------------------------------
// Net routing
// ---------------------------------------------------------------------------

/// Route a net using pure greedy line-walk (no beam search).
pub(super) fn route_net_greedy(
    ctx: &Context,
    net: NetId,
    cong: &CongestionMap,
    cong_weight: f32,
    cfg: &RasterRouterCfg,
) -> Result<RoutePlan, RouterError> {
    let source_wire = match resolve_source_wire(ctx, net)? {
        Some(w) => w,
        None => {
            return Ok(RoutePlan {
                net,
                source_wire: WireId::INVALID,
                sink_routes: Vec::new(),
            });
        }
    };

    let chipdb = ctx.chipdb();

    let const_val = source_wire_const_value(ctx, source_wire);
    if const_val != 0 {
        return Ok(RoutePlan {
            net,
            source_wire,
            sink_routes: Vec::new(),
        });
    }

    let sink_wires = collect_sink_wires(ctx, net);
    if sink_wires.is_empty() {
        return Ok(RoutePlan {
            net,
            source_wire,
            sink_routes: Vec::new(),
        });
    }

    let (src_x, src_y) = chipdb.tile_xy(source_wire.tile());

    let mut tree_tiles: Vec<(i32, i32)> = vec![(src_x, src_y)];
    let mut tree_wires: FxHashSet<WireId> = FxHashSet::default();
    tree_wires.insert(source_wire);

    let mut remaining_sinks: Vec<(WireId, i32, i32)> = sink_wires
        .iter()
        .map(|&w| {
            let (sx, sy) = chipdb.tile_xy(w.tile());
            (w, sx, sy)
        })
        .collect();

    let mut sink_routes = Vec::new();

    while !remaining_sinks.is_empty() {
        let mut best_sink_idx = 0;
        let mut best_tree_tile = tree_tiles[0];
        let mut best_dist = i32::MAX;
        for (si, &(_, sx, sy)) in remaining_sinks.iter().enumerate() {
            for &(tx, ty) in &tree_tiles {
                let d = (sx - tx).abs() + (sy - ty).abs();
                if d < best_dist {
                    best_dist = d;
                    best_sink_idx = si;
                    best_tree_tile = (tx, ty);
                }
            }
        }

        let (sink_wire, sink_x, sink_y) = remaining_sinks.remove(best_sink_idx);

        if tree_wires.contains(&sink_wire) {
            sink_routes.push(SinkRoute {
                sink_wire,
                pips: vec![],
            });
            continue;
        }

        // For same-tile routing, use unconstrained local_route.
        // For everything else, use segment-based confined A*.
        let same_tile =
            best_dist == 0 || (sink_x == best_tree_tile.0 && sink_y == best_tree_tile.1);
        let use_local = same_tile;

        let route_result = if use_local {
            local_route(ctx, &tree_wires, sink_wire)
        } else {
            // Rasterize the line path.
            let (path, _corridor) = raster_corridor(
                best_tree_tile.0,
                best_tree_tile.1,
                sink_x,
                sink_y,
                cong,
                cong_weight,
                cfg.filter_radius,
            );
            segment_route(ctx, &tree_wires, sink_wire, &path, cong, cong_weight)
        };

        match route_result {
            Some(pips) => {
                for &pip in &pips {
                    let dst = chipdb.pip_dst_wire(pip);
                    // Where the pip sits, not where its node is rooted.
                    let (tx, ty) = chipdb.tile_xy(pip.tile());
                    tree_tiles.push((tx, ty));
                    tree_wires.insert(dst);
                }
                tree_wires.insert(sink_wire);
                sink_routes.push(SinkRoute { sink_wire, pips });
            }
            None => {
                let net_name = ctx.net(net).name_id();
                let (sx, sy) = chipdb.tile_xy(source_wire.tile());
                let est_delay = ctx.estimate_delay_for_net(net);
                let constraint = ctx.net(net).clock_constraint();
                let n_users = ctx.net(net).num_users();
                eprintln!(
                    "  FAIL net={} src=({},{}) sink=({},{}) dist={} delay={} clk={} users={} local={}",
                    ctx.name_of(net_name), sx, sy, sink_x, sink_y,
                    best_dist, est_delay, constraint, n_users, use_local,
                );
                return Err(RouterError::NoPath(ctx.name_of(net_name).to_owned()));
            }
        }
    }

    Ok(RoutePlan {
        net,
        source_wire,
        sink_routes,
    })
}

/// Beam-search raster routing. This path deliberately takes no lookahead: it
/// is a bbox-pruned raster expansion, not an A* with a cost-to-go heuristic.
/// (The lookahead built in `route_raster` is for the A* cleanup path, which
/// does consume it.) The parameter used to be threaded in here and ignored.
/// Population census of why a finisher net ends part-built. The `raster_fail`
/// print is capped at the first 100 ever and covers only the A* failure arm,
/// so it cannot see the per-net deadline break: that path leaves the tail of
/// `remaining_sinks` unattempted and prints nothing. Counted over every net
/// and printed once per pass beside `failmode`, so the two halves of the
/// unrouted count can be attributed rather than inferred.
pub(super) mod partial_census {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub static NETS: AtomicU64 = AtomicU64::new(0);
    pub static NETS_PART: AtomicU64 = AtomicU64::new(0);
    pub static NETS_DEADLINE: AtomicU64 = AtomicU64::new(0);
    pub static LOST_ONE: AtomicU64 = AtomicU64::new(0);
    pub static LOST_FEW: AtomicU64 = AtomicU64::new(0);
    pub static LOST_MANY: AtomicU64 = AtomicU64::new(0);
    pub static LOST_ALL: AtomicU64 = AtomicU64::new(0);
    pub static SINKS_ASTAR: AtomicU64 = AtomicU64::new(0);
    pub static SINKS_DEADLINE: AtomicU64 = AtomicU64::new(0);
    static D_0_15: AtomicU64 = AtomicU64::new(0);
    static D_16_63: AtomicU64 = AtomicU64::new(0);
    static D_64_255: AtomicU64 = AtomicU64::new(0);
    static D_256UP: AtomicU64 = AtomicU64::new(0);
    static T_0: AtomicU64 = AtomicU64::new(0);
    static T_1_31: AtomicU64 = AtomicU64::new(0);
    static T_32_255: AtomicU64 = AtomicU64::new(0);
    static T_256UP: AtomicU64 = AtomicU64::new(0);
    static X_LIMIT: AtomicU64 = AtomicU64::new(0);
    static X_DRAIN: AtomicU64 = AtomicU64::new(0);
    static X_REACHED: AtomicU64 = AtomicU64::new(0);
    static TD_0_3: AtomicU64 = AtomicU64::new(0);
    static TD_4_15: AtomicU64 = AtomicU64::new(0);
    static TD_16_63: AtomicU64 = AtomicU64::new(0);
    static TD_64UP: AtomicU64 = AtomicU64::new(0);
    static AP_0_3: AtomicU64 = AtomicU64::new(0);
    static AP_4_15: AtomicU64 = AtomicU64::new(0);
    static AP_16_63: AtomicU64 = AtomicU64::new(0);
    static AP_64UP: AtomicU64 = AtomicU64::new(0);

    /// One A*-failed sink, bucketed by remaining Manhattan distance and by the
    /// size of the tree already built for the net.
    pub fn note_astar_fail(
        dist: i32,
        tree: usize,
        tree_dist: i32,
        exit: super::AStarExit,
        approach: usize,
    ) {
        SINKS_ASTAR.fetch_add(1, Relaxed);
        match exit {
            super::AStarExit::VisitLimit => &X_LIMIT,
            super::AStarExit::HeapDrained => &X_DRAIN,
            super::AStarExit::Reached => &X_REACHED,
        }
        .fetch_add(1, Relaxed);
        match approach {
            0..=3 => &AP_0_3,
            4..=15 => &AP_4_15,
            16..=63 => &AP_16_63,
            _ => &AP_64UP,
        }
        .fetch_add(1, Relaxed);
        match tree_dist {
            i32::MIN..=3 => &TD_0_3,
            4..=15 => &TD_4_15,
            16..=63 => &TD_16_63,
            _ => &TD_64UP,
        }
        .fetch_add(1, Relaxed);
        match dist {
            i32::MIN..=15 => &D_0_15,
            16..=63 => &D_16_63,
            64..=255 => &D_64_255,
            _ => &D_256UP,
        }
        .fetch_add(1, Relaxed);
        match tree {
            0 => &T_0,
            1..=31 => &T_1_31,
            32..=255 => &T_32_255,
            _ => &T_256UP,
        }
        .fetch_add(1, Relaxed);
    }

    /// One net's outcome. `lost` counts sinks with no route, whatever the
    /// cause; `hit_deadline` records that the sink loop broke early, so the
    /// unattempted tail is separable from sinks A* genuinely could not reach.
    pub fn note_net(total: usize, lost: usize, hit_deadline: bool) {
        NETS.fetch_add(1, Relaxed);
        if hit_deadline {
            NETS_DEADLINE.fetch_add(1, Relaxed);
        }
        if lost == 0 {
            return;
        }
        NETS_PART.fetch_add(1, Relaxed);
        if lost == total {
            LOST_ALL.fetch_add(1, Relaxed);
        } else if lost == 1 {
            LOST_ONE.fetch_add(1, Relaxed);
        } else if lost <= 3 {
            LOST_FEW.fetch_add(1, Relaxed);
        } else {
            LOST_MANY.fetch_add(1, Relaxed);
        }
    }

    pub fn summary() -> String {
        format!(
            "nets={} part={} [lost 1={} 2-3={} 4+={} all={}] \
sinks[astar={} deadline={}] nets_hit_deadline={} \
dist[0-15={} 16-63={} 64-255={} 256+={}] tree[0={} 1-31={} 32-255={} 256+={}] \
exit[limit={} drain={} reached={}] treedist[0-3={} 4-15={} 16-63={} 64+={}] \
approach[0-3={} 4-15={} 16-63={} 64+={}]",
            NETS.load(Relaxed),
            NETS_PART.load(Relaxed),
            LOST_ONE.load(Relaxed),
            LOST_FEW.load(Relaxed),
            LOST_MANY.load(Relaxed),
            LOST_ALL.load(Relaxed),
            SINKS_ASTAR.load(Relaxed),
            SINKS_DEADLINE.load(Relaxed),
            NETS_DEADLINE.load(Relaxed),
            D_0_15.load(Relaxed),
            D_16_63.load(Relaxed),
            D_64_255.load(Relaxed),
            D_256UP.load(Relaxed),
            T_0.load(Relaxed),
            T_1_31.load(Relaxed),
            T_32_255.load(Relaxed),
            T_256UP.load(Relaxed),
            X_LIMIT.load(Relaxed),
            X_DRAIN.load(Relaxed),
            X_REACHED.load(Relaxed),
            TD_0_3.load(Relaxed),
            TD_4_15.load(Relaxed),
            TD_16_63.load(Relaxed),
            TD_64UP.load(Relaxed),
            AP_0_3.load(Relaxed),
            AP_4_15.load(Relaxed),
            AP_16_63.load(Relaxed),
            AP_64UP.load(Relaxed),
        )
    }
}

pub(super) fn route_net_raster(
    ctx: &Context,
    net: NetId,
    cong: &CongestionMap,
    cong_weight: f32,
    cfg: &RasterRouterCfg,
) -> Result<RoutePlan, RouterError> {
    let source_wire = match resolve_source_wire(ctx, net)? {
        Some(w) => w,
        None => {
            return Ok(RoutePlan {
                net,
                source_wire: WireId::INVALID,
                sink_routes: Vec::new(),
            });
        }
    };

    let chipdb = ctx.chipdb();

    // Skip constant nets.
    let const_val = source_wire_const_value(ctx, source_wire);
    if const_val != 0 {
        return Ok(RoutePlan {
            net,
            source_wire,
            sink_routes: Vec::new(),
        });
    }

    let sink_wires = collect_sink_wires(ctx, net);
    if sink_wires.is_empty() {
        return Ok(RoutePlan {
            net,
            source_wire,
            sink_routes: Vec::new(),
        });
    }

    let bbox = if cfg.bbox_margin > 0 {
        Some(crate::metrics::compute_bbox(ctx, net, cfg.bbox_margin))
    } else {
        None
    };

    let mut tree_wires: FxHashSet<WireId> = FxHashSet::default();
    tree_wires.insert(source_wire);

    // Nearest-unrouted-sink Steiner heuristic: route the sink with smallest
    // manhattan to source first; subsequent sinks attach via tree_wires.
    let (src_x, src_y) = chipdb.tile_xy(source_wire.tile());
    let mut remaining_sinks: Vec<(WireId, i32, i32)> = sink_wires
        .iter()
        .map(|&w| {
            let (sx, sy) = chipdb.tile_xy(w.tile());
            (w, sx, sy)
        })
        .collect();
    remaining_sinks.sort_by_key(|&(_, sx, sy)| (sx - src_x).abs() + (sy - src_y).abs());

    // Per-net time budget: a base plus 10ms per sink, stopping high-fanout nets
    // from monopolizing routing time across rip-up-reroute passes. Wall-clock,
    // so it makes a net's outcome depend on machine load; `None` drops it and
    // leaves the per-sink pop budget as the only bound.
    let net_deadline = cfg.finish_net_deadline.map(|base| {
        std::time::Instant::now()
            + base
            + std::time::Duration::from_millis(remaining_sinks.len() as u64 * 10)
    });

    let mut sink_routes = Vec::new();
    let n_sinks = remaining_sinks.len();
    let mut hit_deadline = false;

    for (si, (sink_wire, sink_x, sink_y)) in remaining_sinks.into_iter().enumerate() {
        if net_deadline.is_some_and(|d| std::time::Instant::now() > d) {
            hit_deadline = true;
            partial_census::SINKS_DEADLINE
                .fetch_add((n_sinks - si) as u64, std::sync::atomic::Ordering::Relaxed);
            break;
        }
        if tree_wires.contains(&sink_wire) {
            sink_routes.push(SinkRoute {
                sink_wire,
                pips: vec![],
            });
            continue;
        }

        let model = RasterCostModel {
            net,
            bbox: bbox.as_ref(),
            cong,
            cong_weight,
        };
        let (sink_path, sink_exit, sink_approach) =
            route_sink_astar(ctx, &model, &tree_wires, sink_wire, cfg.finish_visit_limit);
        match sink_path {
            Some(pips) => {
                for &pip in &pips {
                    let dst = chipdb.pip_dst_wire(pip);
                    tree_wires.insert(dst);
                }
                tree_wires.insert(sink_wire);

                sink_routes.push(SinkRoute { sink_wire, pips });
            }
            None => {
                static FAIL_COUNT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                let n = FAIL_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let (sxw, syw) = chipdb.tile_xy(source_wire.tile());
                let dist = (sink_x - sxw).abs() + (sink_y - syw).abs();
                // The search starts from `tree_wires`, so source-to-sink
                // distance describes only the first sink of a net. A sink 200
                // tiles from the source can sit 5 tiles from a branch, and
                // long-search and locally-blocked want opposite fixes.
                let tree_dist = tree_wires
                    .iter()
                    .map(|&w| {
                        let (tx, ty) = chipdb.tile_xy(w.tile());
                        (sink_x - tx).abs() + (sink_y - ty).abs()
                    })
                    .min()
                    .unwrap_or(dist);
                partial_census::note_astar_fail(
                    dist,
                    tree_wires.len(),
                    tree_dist,
                    sink_exit,
                    sink_approach,
                );
                if n < 100 {
                    let net_name = ctx.net(net).name_id();
                    eprintln!(
                        "  raster_fail #{}: net='{}' src=({},{}) sink=({},{}) dist={} tree={}",
                        n,
                        ctx.name_of(net_name),
                        sxw,
                        syw,
                        sink_x,
                        sink_y,
                        dist,
                        tree_wires.len(),
                    );
                }
                // Preserve partial progress: keep sinks routed so far, skip
                // this sink, and let the A* cleanup pass attempt it later.
                continue;
            }
        }
    }

    partial_census::note_net(n_sinks, n_sinks - sink_routes.len(), hit_deadline);

    Ok(RoutePlan {
        net,
        source_wire,
        sink_routes,
    })
}
