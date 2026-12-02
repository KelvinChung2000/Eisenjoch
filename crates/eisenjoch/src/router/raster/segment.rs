//! Searches inside the corridor: bbox-pruned per-sink A* and the segment
//! decomposition with bounded local search.

use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use rustc_hash::FxHashSet;

use super::corridor::CongestionMap;
use crate::router::search::astar::{
    astar_search, default_pip_cost, reconstruct_path_to, AStarExit, AStarOptions, PathCostModel,
    VisitBudget,
};

// ---------------------------------------------------------------------------
// Per-sink A* (bbox-pruned, lookahead heuristic)
// ---------------------------------------------------------------------------

/// Weighted A* cost model: uniform pip cost (g = number of pips) and
/// manhattan heuristic. The lookahead build measures ≈2.789 pips per tile of
/// manhattan distance, so `H_WEIGHT = 2` was still admissible and searched
/// near-optimally. 5 is ~1.79× weighted, the knee of the 2026-08-26 FPGA01
/// sweep over weights 3 to 6: pass-0 unrouted 41560 → 17010 and wall
/// 1005s → 469s, with 6 regressing on both failure classes.
pub(super) const H_WEIGHT: DelayT = 5;

pub(super) struct RasterCostModel<'a> {
    pub(super) net: NetId,
    pub(super) bbox: Option<&'a BoundingBox>,
    pub(super) cong: &'a CongestionMap,
    pub(super) cong_weight: f32,
}

impl<'a> PathCostModel for RasterCostModel<'a> {
    fn pip_cost(&self, _ctx: &Context, _pip: PipId) -> DelayT {
        1
    }

    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        ctx.wire_binding(wire)
            .is_some_and(|(owner, _)| owner != self.net)
    }

    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        (self.cong_weight * self.cong.congestion_at(wire.tile())) as DelayT
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> DelayT {
        let chipdb = ctx.chipdb();
        let (wx, wy) = chipdb.tile_xy(wire.tile());
        let (dx, dy) = chipdb.tile_xy(dst.tile());
        let m = ((wx - dx).abs() + (wy - dy).abs()) as DelayT;
        m.saturating_mul(H_WEIGHT)
    }

    fn bboxes(&self) -> &[BoundingBox] {
        match self.bbox {
            Some(bb) => std::slice::from_ref(bb),
            None => &[],
        }
    }
}

/// Per-sink A* cost, accumulated across a pass. The progress line reports
/// ~320ms per net processed on FPGA01 without saying where it goes; these
/// counters split it by search outcome so a cheap `Reached` is distinguishable
/// from one that grinds to `max_visits`.
pub(super) mod astar_probe {
    use super::AStarExit;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    pub struct Bucket {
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
        pub fn take(&self) -> (usize, usize, usize) {
            (
                self.calls.load(Relaxed),
                self.pops.load(Relaxed),
                self.at_limit.load(Relaxed),
            )
        }
    }

    pub static REACHED: Bucket = Bucket::new();
    pub static DRAINED: Bucket = Bucket::new();
    pub static LIMITED: Bucket = Bucket::new();

    /// `at_limit` counts searches that used at least 90% of the budget in
    /// effect, which catches a `Reached` that only just beat the cap.
    pub fn record(exit: AStarExit, visit_count: usize, max_visits: usize) {
        let b = match exit {
            AStarExit::Reached => &REACHED,
            AStarExit::HeapDrained => &DRAINED,
            AStarExit::VisitLimit => &LIMITED,
        };
        b.calls.fetch_add(1, Relaxed);
        b.pops.fetch_add(visit_count, Relaxed);
        if max_visits > 0 && visit_count * 10 >= max_visits * 9 {
            b.at_limit.fetch_add(1, Relaxed);
        }
    }

    /// One line summarising mean pops per sink by exit reason.
    pub fn summary() -> String {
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
        exhaustive: false,
        retain_trace: false,
        stop_on_first_touch: true,
    };
    let res = astar_search(ctx, model, src_wires, dst_wire, &opts);
    astar_probe::record(res.trace.exit, res.trace.visit_count, res.trace.max_visits);
    (res.path, res.trace.exit, res.trace.min_approach)
}

// ---------------------------------------------------------------------------
// Segment decomposition + bounded local search
// ---------------------------------------------------------------------------

/// Decompose a rasterized tile path into segments at direction changes.
/// Each segment is a run of consecutive same-direction tiles.
/// Returns vec of (start_idx, end_idx) into the path array.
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
            seg_start = i - 1; // overlap: end of prev = start of next
            prev_dx = dx;
            prev_dy = dy;
        }
    }
    segments.push((seg_start, path.len() - 1));
    segments
}

/// Cost model for `segment_astar`. Corridor pruning is expressed as a union
/// of small per-path-point bboxes (see `bboxes`); congestion enters the cost
/// as a per-wire penalty proportional to the arrival tile's usage.
struct SegmentCostModel<'a> {
    bboxes: &'a [BoundingBox],
    cong: &'a CongestionMap,
    cong_weight: f32,
    target_x: i32,
    target_y: i32,
}

impl<'a> PathCostModel for SegmentCostModel<'a> {
    fn pip_cost(&self, ctx: &Context, pip: PipId) -> DelayT {
        default_pip_cost(ctx, pip)
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        (self.cong_weight * self.cong.congestion_at(wire.tile())) as DelayT
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, _dst: WireId) -> DelayT {
        let (wx, wy) = ctx.chipdb().tile_xy(wire.tile());
        (wx - self.target_x).abs() + (wy - self.target_y).abs()
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.bboxes
    }
}

/// Build a union of small bboxes covering a corridor: one
/// `(2*margin+1) × (2*margin+1)` box around each tile on the path, clamped
/// to the grid. Used by `segment_astar` to express corridor-shaped tile
/// pruning via `PathCostModel::bboxes`.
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

/// Pick a representative wire in `target_tile`: the tile wire with the most
/// `pips_uphill`, so it's reachable from many directions. Used as the
/// destination anchor when the actual goal is "any wire in `target_tile`".
/// Returned as its node's canonical wire, which is what searches reach.
fn representative_wire_in_tile(
    chipdb: &crate::chipdb::ChipDb,
    target_tile: i32,
) -> Option<WireId> {
    let tt = chipdb.tile_type(target_tile);
    let n_wires = tt.wires.get().len();
    let mut best: Option<(WireId, usize)> = None;
    for wi in 0..n_wires {
        let w = WireId::new(target_tile, wi as i32);
        let up = chipdb.wire_info(w).pips_uphill.get().len();
        match best {
            Some((_, bu)) if up <= bu => {}
            _ => best = Some((w, up)),
        }
    }
    best.map(|(w, _)| chipdb.canonical_wire(w))
}

/// True iff `wire`'s node has a tile wire in `tile`.
fn node_touches_tile(chipdb: &crate::chipdb::ChipDb, wire: WireId, tile: i32) -> bool {
    let mut hit = false;
    chipdb.node_members_cb(wire, |m| hit |= m.tile() == tile);
    hit
}

struct SegmentGoal {
    tile: i32,
    sink: Option<WireId>,
}

/// Confined A* search within a segment's tile region.
///
/// Thin wrapper over [`astar_search`] that expresses the corridor as a union
/// of small bboxes (`PathCostModel::bboxes`). The destination is the final
/// sink when this is the last segment; otherwise a representative wire in
/// `target_tile` (the one with the most `pips_uphill`), which the search
/// will reach after any wire in `target_tile` enters the frontier via
/// intra-tile switch-matrix PIPs.
///
/// Returns `(pips, end_wire)` on success. `end_wire` is the `dst` wire
/// (reached by the path); callers seed the next segment from it plus its
/// node peers.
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
        tile: target_tile,
        sink: final_dst,
    } = goal;
    let chipdb = ctx.chipdb();
    let (target_x, target_y) = chipdb.tile_xy(target_tile);

    // Anchor for the heuristic. For the final segment this is the real
    // sink; for intermediate segments we pick any well-connected wire in
    // `target_tile` so the search has a pole to aim at.
    let anchor = match final_dst {
        Some(w) => w,
        None => representative_wire_in_tile(chipdb, target_tile)?,
    };

    if src_wires.contains(&anchor) {
        return Some((Vec::new(), anchor));
    }

    let model = SegmentCostModel {
        bboxes,
        cong,
        cong_weight,
        target_x,
        target_y,
    };
    let opts = AStarOptions {
        visit_limit: VisitBudget::Limit(max_expansions),
        // Intermediate segments need the search to keep expanding even
        // after the anchor wire pops so we can harvest any other wire in
        // target_tile reached along the way. Final segments stop on the
        // real sink (exhaustive=false) for speed.
        exhaustive: final_dst.is_none(),
        retain_trace: final_dst.is_none(),
        stop_on_first_touch: false,
    };
    let result = astar_search(ctx, &model, src_wires, anchor, &opts);

    match final_dst {
        Some(dst) => result.path.map(|pips| (pips, dst)),
        None => {
            // Scan the visited map for the lowest-cost node that reaches
            // into `target_tile`; reconstruct a path to it. This
            // generalises the old "accept any wire in target_tile" hit
            // condition without adding multi-goal support to the kernel.
            let mut best: Option<(WireId, DelayT)> = None;
            for (&w, &(cost, pen, _, _)) in result.trace.visited.iter() {
                if !node_touches_tile(chipdb, w, target_tile) {
                    continue;
                }
                let score = cost + pen;
                if best.is_none_or(|(_, b)| score < b) {
                    best = Some((w, score));
                }
            }
            let (end_wire, _) = best?;
            let pips = reconstruct_path_to(chipdb, &result.trace.visited, end_wire)?;
            Some((pips, end_wire))
        }
    }
}

/// Unrestricted A* for same-tile (or short-distance) routing: no bbox
/// pruning, manhattan heuristic, 20k-pop budget.
///
/// Wrapper over [`astar_search`]; kept separate from the full router
/// `astar_route` because this path never uses the lookahead and never sees
/// wire-penalty state.
pub(super) fn local_route(
    ctx: &Context,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
) -> Option<Vec<PipId>> {
    struct LocalModel;
    impl PathCostModel for LocalModel {
        fn pip_cost(&self, ctx: &Context, pip: PipId) -> DelayT {
            default_pip_cost(ctx, pip)
        }
        fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> DelayT {
            let chipdb = ctx.chipdb();
            let (wx, wy) = chipdb.tile_xy(wire.tile());
            let (dx, dy) = chipdb.tile_xy(dst.tile());
            (wx - dx).abs() + (wy - dy).abs()
        }
    }
    let opts = AStarOptions {
        visit_limit: VisitBudget::Limit(20_000),
        exhaustive: false,
        retain_trace: false,
        stop_on_first_touch: false,
    };
    astar_search(ctx, &LocalModel, src_wires, dst_wire, &opts).path
}

/// Route using segment decomposition: break the rasterized line into
/// direction-change segments, do confined A* within each segment's tiles.
pub(super) fn segment_route(
    ctx: &Context,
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

    // Same-tile: use local route (no tile confinement, generous budget).
    if path.len() < 2 {
        return local_route(ctx, src_wires, dst_wire);
    }

    let segments = decompose_segments(path);
    let mut all_pips: Vec<PipId> = Vec::new();
    let mut current_wires: FxHashSet<WireId> = src_wires.clone();

    for (seg_idx, &(start, end)) in segments.iter().enumerate() {
        let is_last = seg_idx == segments.len() - 1;
        let seg_len = end - start + 1;

        let margin: i32 = 1;

        // Corridor pruning: one small bbox per path tile, union = corridor.
        let bboxes = corridor_bboxes(chipdb, path, start, end, margin);

        let (tx, ty) = path[end];
        // For the final segment the real sink wire is the goal. For
        // intermediate segments we only need to *reach* the target tile; the
        // wrapper picks a representative wire with the most pips_uphill.
        let goal = SegmentGoal {
            tile: chipdb.tile_by_xy(tx, ty),
            sink: if is_last { Some(dst_wire) } else { None },
        };

        // Confined A* within this segment's tiles.
        let budget = (seg_len * 3000).max(5000);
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

                // Update current wires for next segment.
                current_wires.clear();
                current_wires.insert(end_wire);
                // Also add PIP destination wires.
                for &pip in &pips {
                    current_wires.insert(chipdb.pip_dst_wire(pip));
                }
            }
            None => {
                // Diagnostic: which segment failed?
                let (sx, sy) = path[start];
                let (ex, ey) = path[end];
                let seg_len = end - start + 1;
                eprintln!(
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
