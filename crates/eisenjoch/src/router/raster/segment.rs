//! Searches inside the corridor: bbox-pruned per-sink A* and the segment
//! decomposition with bounded local search.

use std::cmp::Reverse;

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::chipdb::{ChipDb, Direction, EveryArc, PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use crate::router::net::is_taken;
use crate::router::search::astar::{
    arc_cost, astar_flood, astar_search, AStarOptions, AStarResult, PathCost, PathCostModel,
    VisitBudget,
};

use super::census;
use super::corridor::CongestionMap;
use super::{tile_distance, wire_distance};

/// Pips per tile of manhattan distance in the per-sink heuristic. About 2.8
/// pips per tile is the measured average, so up to 2 stays admissible; 5 is
/// deliberately inadmissible, trading optimality for far fewer pops.
const H_WEIGHT: DelayT = 5;

const LOCAL_ROUTE_VISIT_LIMIT: usize = 20_000;
const SEGMENT_CORRIDOR_MARGIN: i32 = 1;
const SEGMENT_VISITS_PER_TILE: usize = 3000;
const SEGMENT_MIN_VISITS: usize = 5000;

pub(super) struct RasterCostModel<'a> {
    pub(super) net: NetId,
    pub(super) bbox: Option<&'a BoundingBox>,
    pub(super) congestion: &'a CongestionMap,
}

impl PathCostModel for RasterCostModel<'_> {
    fn pip_cost(&self, _ctx: &Context, _arc: &PipArc) -> DelayT {
        1
    }

    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        is_taken(ctx, wire, self.net)
    }

    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        self.congestion.penalty(wire.tile()) as DelayT
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        PathCost::from(wire_distance(ctx.chipdb(), wire, dst).saturating_mul(H_WEIGHT))
    }

    fn bboxes(&self) -> &[BoundingBox] {
        self.bbox.map_or(&[], std::slice::from_ref)
    }
}

/// Grow a tree to one sink, stopping at the first path found, and count the search.
pub(super) fn route_sink(
    ctx: &Context,
    model: &impl PathCostModel,
    tree: &FxHashSet<WireId>,
    sink_wire: WireId,
    visit_limit: Option<usize>,
) -> AStarResult {
    let options = AStarOptions {
        visit_limit: VisitBudget::limit_or_scaled(visit_limit),
        stop_on_first_touch: true,
    };
    let result = astar_search(ctx, model, tree, sink_wire, &options);
    census::note_search(&result.trace);
    result
}

/// Split a path of at least two tiles where its direction changes. Adjacent runs share the
/// tile between them.
fn straight_runs(path: &[(i32, i32)]) -> Vec<&[(i32, i32)]> {
    let direction = |i: usize| {
        let ((x0, y0), (x1, y1)) = (path[i - 1], path[i]);
        ((x1 - x0).signum(), (y1 - y0).signum())
    };
    let mut runs = Vec::new();
    let mut start = 0;
    for i in 2..path.len() {
        if direction(i) != direction(i - 1) {
            runs.push(&path[start..i]);
            start = i - 1;
        }
    }
    runs.push(&path[start..]);
    runs
}

struct SegmentCostModel<'a> {
    net: NetId,
    bboxes: Vec<BoundingBox>,
    congestion: &'a CongestionMap,
    goal: (i32, i32),
}

impl PathCostModel for SegmentCostModel<'_> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        arc_cost(ctx, arc)
    }

    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        is_taken(ctx, wire, self.net)
    }

    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        self.congestion.penalty(wire.tile()) as DelayT
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, _dst: WireId) -> PathCost {
        PathCost::from(tile_distance(ctx.chipdb().tile_xy(wire.tile()), self.goal))
    }

    fn bboxes(&self) -> &[BoundingBox] {
        &self.bboxes
    }
}

/// The square of side `2 * SEGMENT_CORRIDOR_MARGIN + 1` around a tile, clamped to the grid.
fn square_around(chipdb: &ChipDb, (x, y): (i32, i32)) -> BoundingBox {
    BoundingBox {
        x0: (x - SEGMENT_CORRIDOR_MARGIN).max(0),
        y0: (y - SEGMENT_CORRIDOR_MARGIN).max(0),
        x1: (x + SEGMENT_CORRIDOR_MARGIN).min(chipdb.width() - 1),
        y1: (y + SEGMENT_CORRIDOR_MARGIN).min(chipdb.height() - 1),
    }
}

/// The tile wire most pips drive, as its node's canonical wire
/// (which is what searches reach). Anchors a search whose goal is any wire in
/// the tile.
fn representative_wire_in_tile(chipdb: &ChipDb, tile: i32) -> Option<WireId> {
    let graph = chipdb.routing_graph();
    let drivers = |&wire: &WireId| {
        graph
            .expand(Direction::Uphill, graph.node(wire), &EveryArc)
            .filter(|arc| chipdb.pip_dst_tile_wire(arc.pip) == wire)
            .count()
    };
    (0..chipdb.num_wires_in_tile(tile))
        .map(|index| WireId::new(tile, index as i32))
        .min_by_key(|wire| Reverse(drivers(wire)))
        .map(|wire| chipdb.canonical_wire(wire))
}

fn node_touches_tile(chipdb: &ChipDb, wire: WireId, tile: i32) -> bool {
    let mut hit = false;
    chipdb.node_members_cb(wire, |member| hit |= member.tile() == tile);
    hit
}

/// A* confined to the boxes of `model`. The last segment targets the real sink; earlier
/// ones accept the cheapest visited node touching the goal tile. Returns the
/// pips and the wire reached, which seeds the next segment.
fn segment_astar(
    ctx: &Context,
    model: &SegmentCostModel,
    src_wires: &FxHashSet<WireId>,
    sink: Option<WireId>,
    visit_limit: VisitBudget,
) -> Option<(Vec<PipId>, WireId)> {
    let chipdb = ctx.chipdb();
    let goal_tile = chipdb.tile_by_xy(model.goal.0, model.goal.1);
    let anchor = match sink {
        Some(wire) => wire,
        None => representative_wire_in_tile(chipdb, goal_tile)?,
    };
    if src_wires.contains(&anchor) {
        return Some((Vec::new(), anchor));
    }

    if sink.is_some() {
        let options = AStarOptions {
            visit_limit,
            ..AStarOptions::default()
        };
        let result = astar_search(ctx, model, src_wires, anchor, &options);
        return result.path.map(|pips| (pips, anchor));
    }
    let graph = chipdb.routing_graph();
    let harvest_capacity = src_wires.len().saturating_mul(8).max(16);
    astar_flood(ctx, model, src_wires, anchor, visit_limit, |visits| {
        let mut scores: HarvestScores =
            FxHashMap::with_capacity_and_hasher(harvest_capacity, FxBuildHasher);
        for visit in visits.all() {
            scores.insert(graph.wire(visit.node), visit.score());
        }
        let (&end_wire, _) = scores
            .iter()
            .filter(|&(&wire, _)| node_touches_tile(chipdb, wire, goal_tile))
            .min_by_key(|&(_, &score)| score)?;
        Some((visits.path_to(graph.node(end_wire)), end_wire))
    })
}

/// The score of every wire a flood reached. Equal scores go to the wire this map yields first,
/// so its capacity, growth and insertion order decide the corridor router's results.
type HarvestScores = FxHashMap<WireId, PathCost>;

struct LocalCostModel {
    net: NetId,
}

impl PathCostModel for LocalCostModel {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        arc_cost(ctx, arc)
    }

    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        is_taken(ctx, wire, self.net)
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        PathCost::from(wire_distance(ctx.chipdb(), wire, dst))
    }
}

/// Unpruned A* with a manhattan heuristic and a `LOCAL_ROUTE_VISIT_LIMIT`
/// budget, for same-tile or short routes.
pub(super) fn local_route(
    ctx: &Context,
    net: NetId,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
) -> Option<Vec<PipId>> {
    let options = AStarOptions {
        visit_limit: VisitBudget::Limit(LOCAL_ROUTE_VISIT_LIMIT),
        stop_on_first_touch: false,
    };
    astar_search(ctx, &LocalCostModel { net }, src_wires, dst_wire, &options).path
}

/// Route along `path` one straight run at a time.
pub(super) fn segment_route(
    ctx: &Context,
    net: NetId,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
    path: &[(i32, i32)],
    congestion: &CongestionMap,
) -> Option<Vec<PipId>> {
    if path.len() < 2 {
        return local_route(ctx, net, src_wires, dst_wire);
    }

    let chipdb = ctx.chipdb();
    let runs = straight_runs(path);
    let mut all_pips: Vec<PipId> = Vec::new();
    let mut current_wires: FxHashSet<WireId> = src_wires.clone();
    for (index, run) in runs.iter().enumerate() {
        let is_last = index + 1 == runs.len();
        let (first, goal) = (run[0], run[run.len() - 1]);
        let model = SegmentCostModel {
            net,
            bboxes: run
                .iter()
                .map(|&tile| square_around(chipdb, tile))
                .collect(),
            congestion,
            goal,
        };
        let visits = (run.len() * SEGMENT_VISITS_PER_TILE).max(SEGMENT_MIN_VISITS);
        let Some((pips, end_wire)) = segment_astar(
            ctx,
            &model,
            &current_wires,
            is_last.then_some(dst_wire),
            VisitBudget::Limit(visits),
        ) else {
            log::info!(
                "  seg_fail: seg {index}/{} ({},{})→({},{}) len={len} tiles={len} is_last={is_last}",
                runs.len(),
                first.0,
                first.1,
                goal.0,
                goal.1,
                len = run.len(),
            );
            return None;
        };

        current_wires.clear();
        current_wires.insert(end_wire);
        for &pip in &pips {
            current_wires.insert(chipdb.pip_dst_wire(pip));
        }
        all_pips.extend(pips);
    }
    Some(all_pips)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chipdb::testutil::make_test_chipdb;
    use crate::common::PlaceStrength;

    /// The synthetic chipdb gives each tile one pip, W0 -> W1, and no
    /// inter-tile nodes, so tile 0's W1 is reachable from its W0 by exactly
    /// one hop and by no other route.
    const W0: WireId = WireId::new(0, 0);
    const W1: WireId = WireId::new(0, 1);

    fn ctx_with_two_nets() -> (Context, NetId, NetId) {
        let mut ctx = Context::new(make_test_chipdb());
        let owner_name = ctx.id("owner");
        let intruder_name = ctx.id("intruder");
        let owner = ctx.design.add_net(owner_name);
        let intruder = ctx.design.add_net(intruder_name);
        (ctx, owner, intruder)
    }

    fn route_w0_to_w1(ctx: &Context, net: NetId) -> Option<Vec<PipId>> {
        let model = RasterCostModel {
            net,
            bbox: None,
            congestion: &CongestionMap::new(ctx.chipdb().width(), ctx.chipdb().height(), 0.0),
        };
        route_sink(ctx, &model, &FxHashSet::from_iter([W0]), W1, Some(10_000)).path
    }

    #[test]
    fn routes_to_a_free_sink_wire() {
        let (ctx, _owner, intruder) = ctx_with_two_nets();
        let pips = route_w0_to_w1(&ctx, intruder).expect("W0 -> W1 is one pip");
        assert_eq!(pips.len(), 1);
    }

    #[test]
    fn exclusive_search_skips_a_foreign_bound_wire() {
        let (mut ctx, owner, intruder) = ctx_with_two_nets();
        ctx.try_bind_wire_node(W1, owner, PlaceStrength::Strong)
            .expect("W1 is free before the test binds it");
        assert!(route_w0_to_w1(&ctx, intruder).is_none());
    }

    /// The net's own wires stay usable: a partial tree is extended through
    /// the wires it already holds.
    #[test]
    fn plans_through_its_own_bound_wire() {
        let (mut ctx, _owner, intruder) = ctx_with_two_nets();
        ctx.try_bind_wire_node(W1, intruder, PlaceStrength::Strong)
            .expect("W1 is free before the test binds it");
        assert!(route_w0_to_w1(&ctx, intruder).is_some());
    }
}
