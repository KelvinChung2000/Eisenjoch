//! Searches inside the corridor: bbox-pruned per-sink A* and the segment
//! decomposition with bounded local search.

use crate::chipdb::{PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use super::corridor::CongestionMap;
use crate::router::net::is_taken;
use crate::router::search::astar::{
    arc_cost, astar_flood, astar_search, AStarExit, AStarOptions, PathCost, PathCostModel,
    VisitBudget,
};

/// Pips per tile of manhattan distance in the per-sink heuristic. About 2.8
/// pips per tile is the measured average, so up to 2 stays admissible; 5 is
/// deliberately inadmissible, trading optimality for far fewer pops.
pub(super) const H_WEIGHT: DelayT = 5;

const LOCAL_ROUTE_VISIT_LIMIT: usize = 20_000;
const SEGMENT_CORRIDOR_MARGIN: i32 = 1;
const SEGMENT_VISITS_PER_TILE: usize = 3000;
const SEGMENT_MIN_VISITS: usize = 5000;

pub(super) struct RasterCostModel<'a> {
    pub(super) net: NetId,
    pub(super) bbox: Option<&'a BoundingBox>,
    pub(super) cong: &'a CongestionMap,
    pub(super) cong_weight: f32,
}

impl PathCostModel for RasterCostModel<'_> {
    fn pip_cost(&self, _ctx: &Context, _arc: &PipArc) -> DelayT {
        1
    }

    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        is_taken(ctx, wire, self.net)
    }

    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        (self.cong_weight * self.cong.history_at(wire.tile())) as DelayT
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        let chipdb = ctx.chipdb();
        let (wx, wy) = chipdb.tile_xy(wire.tile());
        let (dx, dy) = chipdb.tile_xy(dst.tile());
        let m = ((wx - dx).abs() + (wy - dy).abs()) as DelayT;
        PathCost::from(m.saturating_mul(H_WEIGHT))
    }

    fn bboxes(&self) -> &[BoundingBox] {
        self.bbox.map_or(&[], std::slice::from_ref)
    }
}

/// Per-sink A* pops accumulated across a pass, split by search outcome.
pub(super) mod astar_probe {
    use super::AStarExit;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    pub(crate) struct Bucket {
        pub calls: AtomicUsize,
        pub pops: AtomicUsize,
        pub at_limit: AtomicUsize,
    }

    impl Bucket {
        const fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                pops: AtomicUsize::new(0),
                at_limit: AtomicUsize::new(0),
            }
        }
        pub(crate) fn take(&self) -> (usize, usize, usize) {
            (
                self.calls.load(Relaxed),
                self.pops.load(Relaxed),
                self.at_limit.load(Relaxed),
            )
        }
    }

    pub(crate) static REACHED: Bucket = Bucket::new();
    pub(crate) static DRAINED: Bucket = Bucket::new();
    pub(crate) static LIMITED: Bucket = Bucket::new();

    const AT_LIMIT_NUMERATOR: usize = 9;
    const AT_LIMIT_DENOMINATOR: usize = 10;

    /// `at_limit` counts searches that used at least 90% of the budget in
    /// effect, which catches a `Reached` that only just beat the cap.
    pub(crate) fn record(exit: AStarExit, visit_count: usize, max_visits: usize) {
        let b = match exit {
            AStarExit::Reached => &REACHED,
            AStarExit::HeapDrained => &DRAINED,
            AStarExit::VisitLimit => &LIMITED,
        };
        b.calls.fetch_add(1, Relaxed);
        b.pops.fetch_add(visit_count, Relaxed);
        if max_visits > 0 && visit_count * AT_LIMIT_DENOMINATOR >= max_visits * AT_LIMIT_NUMERATOR {
            b.at_limit.fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn summary() -> String {
        let mut out = String::new();
        for (name, b) in [
            ("reached", &REACHED),
            ("drained", &DRAINED),
            ("limited", &LIMITED),
        ] {
            let (calls, pops, at_limit) = b.take();
            let mean = if calls > 0 {
                pops as f64 / calls as f64
            } else {
                0.0
            };
            out.push_str(&format!(
                " {name}={calls} pops/sink={mean:.0} at_limit={at_limit}"
            ));
        }
        out
    }
}

pub(super) fn route_sink_astar(
    ctx: &Context,
    model: &RasterCostModel,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
    sink_visit_limit: Option<usize>,
) -> (Option<Vec<PipId>>, AStarExit, usize) {
    let opts = AStarOptions {
        visit_limit: VisitBudget::limit_or_scaled(sink_visit_limit),
        stop_on_first_touch: true,
    };
    let res = astar_search(ctx, model, src_wires, dst_wire, &opts);
    astar_probe::record(res.trace.exit, res.trace.visit_count, res.trace.max_visits);
    (res.path, res.trace.exit, res.trace.min_approach)
}

/// Split a tile path at direction changes into inclusive `(start, end)`
/// index ranges; adjacent segments share their boundary tile.
fn decompose_segments(path: &[(i32, i32)]) -> Vec<(usize, usize)> {
    if path.len() < 2 {
        return vec![(0, path.len().saturating_sub(1))];
    }

    let mut segments = Vec::new();
    let mut seg_start = 0;
    let mut prev_dx = path[1].0 - path[0].0;
    let mut prev_dy = path[1].1 - path[0].1;

    for i in 2..path.len() {
        let dx = path[i].0 - path[i - 1].0;
        let dy = path[i].1 - path[i - 1].1;
        if (dx.signum(), dy.signum()) != (prev_dx.signum(), prev_dy.signum()) {
            segments.push((seg_start, i - 1));
            seg_start = i - 1;
            prev_dx = dx;
            prev_dy = dy;
        }
    }
    segments.push((seg_start, path.len() - 1));
    segments
}

struct SegmentCostModel<'a> {
    net: NetId,
    bboxes: &'a [BoundingBox],
    cong: &'a CongestionMap,
    cong_weight: f32,
    target_x: i32,
    target_y: i32,
}

impl PathCostModel for SegmentCostModel<'_> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        arc_cost(ctx, arc)
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        is_taken(ctx, wire, self.net)
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        (self.cong_weight * self.cong.history_at(wire.tile())) as DelayT
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, _dst: WireId) -> PathCost {
        let (wx, wy) = ctx.chipdb().tile_xy(wire.tile());
        PathCost::from((wx - self.target_x).abs() + (wy - self.target_y).abs())
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.bboxes
    }
}

/// One `(2*margin+1)`-square box per path tile, clamped to the grid; their
/// union is the corridor.
fn corridor_bboxes(
    chipdb: &crate::chipdb::ChipDb,
    path: &[(i32, i32)],
    start: usize,
    end: usize,
    margin: i32,
) -> Vec<BoundingBox> {
    let w = chipdb.width();
    let h = chipdb.height();
    let mut out: Vec<BoundingBox> = Vec::with_capacity(end - start + 1);
    for &(x, y) in &path[start..=end] {
        let x0 = (x - margin).max(0);
        let y0 = (y - margin).max(0);
        let x1 = (x + margin).min(w - 1);
        let y1 = (y + margin).min(h - 1);
        out.push(BoundingBox { x0, y0, x1, y1 });
    }
    out
}

/// The tile wire most pips drive, as its node's canonical wire
/// (which is what searches reach). Anchors a search whose goal is any wire in
/// the tile.
fn representative_wire_in_tile(chipdb: &crate::chipdb::ChipDb, target_tile: i32) -> Option<WireId> {
    let tt = chipdb.tile_type(target_tile);
    let n_wires = tt.wires.get().len();
    let graph = chipdb.routing_graph();
    let mut best: Option<(WireId, usize)> = None;
    for wi in 0..n_wires {
        let w = WireId::new(target_tile, wi as i32);
        let up = graph
            .uphill_of(w)
            .filter(|arc| chipdb.pip_dst_tile_wire(arc.pip) == w)
            .count();
        match best {
            Some((_, bu)) if up <= bu => {}
            _ => best = Some((w, up)),
        }
    }
    best.map(|(w, _)| chipdb.canonical_wire(w))
}

fn node_touches_tile(chipdb: &crate::chipdb::ChipDb, wire: WireId, tile: i32) -> bool {
    let mut hit = false;
    chipdb.node_members_cb(wire, |m| hit |= m.tile() == tile);
    hit
}

struct SegmentGoal {
    net: NetId,
    tile: i32,
    sink: Option<WireId>,
}

/// A* confined to `bboxes`. The last segment targets the real sink; earlier
/// ones accept the cheapest visited node touching the goal tile. Returns the
/// pips and the wire reached, which seeds the next segment.
fn segment_astar(
    ctx: &Context,
    src_wires: &FxHashSet<WireId>,
    goal: &SegmentGoal,
    bboxes: &[BoundingBox],
    cong: &CongestionMap,
    cong_weight: f32,
    max_expansions: usize,
) -> Option<(Vec<PipId>, WireId)> {
    let &SegmentGoal {
        net,
        tile: target_tile,
        sink: final_dst,
    } = goal;
    let chipdb = ctx.chipdb();
    let (target_x, target_y) = chipdb.tile_xy(target_tile);

    let anchor = match final_dst {
        Some(w) => w,
        None => representative_wire_in_tile(chipdb, target_tile)?,
    };

    if src_wires.contains(&anchor) {
        return Some((Vec::new(), anchor));
    }

    let model = SegmentCostModel {
        net,
        bboxes,
        cong,
        cong_weight,
        target_x,
        target_y,
    };
    let visit_limit = VisitBudget::Limit(max_expansions);
    if let Some(dst) = final_dst {
        let opts = AStarOptions {
            visit_limit,
            ..AStarOptions::default()
        };
        let result = astar_search(ctx, &model, src_wires, dst, &opts);
        return result.path.map(|pips| (pips, dst));
    }
    let graph = chipdb.routing_graph();
    let harvest_capacity = src_wires.len().saturating_mul(8).max(16);
    astar_flood(ctx, &model, src_wires, anchor, visit_limit, |visits| {
        let mut scores: HarvestScores =
            FxHashMap::with_capacity_and_hasher(harvest_capacity, FxBuildHasher);
        for visit in visits.iter() {
            scores.insert(graph.wire(visit.node), visit.score());
        }
        let (&end_wire, _) = scores
            .iter()
            .filter(|&(&wire, _)| node_touches_tile(chipdb, wire, target_tile))
            .min_by_key(|&(_, &score)| score)?;
        Some((visits.path_to(graph.node(end_wire)), end_wire))
    })
}

/// The score of every wire a flood reached. Equal scores go to the wire this map yields first,
/// so its capacity, growth and insertion order decide the corridor router's results.
type HarvestScores = FxHashMap<WireId, PathCost>;

/// Unpruned A* with a manhattan heuristic and a `LOCAL_ROUTE_VISIT_LIMIT`
/// budget, for same-tile or short routes.
pub(super) fn local_route(
    ctx: &Context,
    net: NetId,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
) -> Option<Vec<PipId>> {
    struct LocalModel {
        net: NetId,
    }
    impl PathCostModel for LocalModel {
        fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
            arc_cost(ctx, arc)
        }
        fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
            is_taken(ctx, wire, self.net)
        }
        fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
            let chipdb = ctx.chipdb();
            let (wx, wy) = chipdb.tile_xy(wire.tile());
            let (dx, dy) = chipdb.tile_xy(dst.tile());
            PathCost::from((wx - dx).abs() + (wy - dy).abs())
        }
    }
    let opts = AStarOptions {
        visit_limit: VisitBudget::Limit(LOCAL_ROUTE_VISIT_LIMIT),
        stop_on_first_touch: false,
    };
    astar_search(ctx, &LocalModel { net }, src_wires, dst_wire, &opts).path
}

pub(super) fn segment_route(
    ctx: &Context,
    net: NetId,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
    path: &[(i32, i32)],
    cong: &CongestionMap,
    cong_weight: f32,
) -> Option<Vec<PipId>> {
    let chipdb = ctx.chipdb();

    if src_wires.contains(&dst_wire) {
        return Some(Vec::new());
    }

    if path.len() < 2 {
        return local_route(ctx, net, src_wires, dst_wire);
    }

    let segments = decompose_segments(path);
    let mut all_pips: Vec<PipId> = Vec::new();
    let mut current_wires: FxHashSet<WireId> = src_wires.clone();

    for (seg_idx, &(start, end)) in segments.iter().enumerate() {
        let is_last = seg_idx == segments.len() - 1;
        let seg_len = end - start + 1;

        let bboxes = corridor_bboxes(chipdb, path, start, end, SEGMENT_CORRIDOR_MARGIN);

        let (tx, ty) = path[end];
        let goal = SegmentGoal {
            net,
            tile: chipdb.tile_by_xy(tx, ty),
            sink: if is_last { Some(dst_wire) } else { None },
        };

        let budget = (seg_len * SEGMENT_VISITS_PER_TILE).max(SEGMENT_MIN_VISITS);
        match segment_astar(
            ctx,
            &current_wires,
            &goal,
            &bboxes,
            cong,
            cong_weight,
            budget,
        ) {
            Some((pips, end_wire)) => {
                all_pips.extend_from_slice(&pips);

                current_wires.clear();
                current_wires.insert(end_wire);
                for &pip in &pips {
                    current_wires.insert(chipdb.pip_dst_wire(pip));
                }
            }
            None => {
                let (sx, sy) = path[start];
                let (ex, ey) = path[end];
                log::info!(
                    "  seg_fail: seg {}/{} ({},{})→({},{}) len={} tiles={} is_last={}",
                    seg_idx,
                    segments.len(),
                    sx,
                    sy,
                    ex,
                    ey,
                    seg_len,
                    bboxes.len(),
                    is_last,
                );
                return None;
            }
        }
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
        let cong = CongestionMap::new(ctx.chipdb().width(), ctx.chipdb().height());
        let mut src = FxHashSet::default();
        src.insert(W0);
        let model = RasterCostModel {
            net,
            bbox: None,
            cong: &cong,
            cong_weight: 0.0,
        };
        route_sink_astar(ctx, &model, &src, W1, Some(10_000)).0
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
