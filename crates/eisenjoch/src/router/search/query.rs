//! One A* routing request over the shared kernel: grow a net toward one sink
//! wire under a per-wire penalty, pruned to a bounding box and guided by the
//! driver-class lookahead. Router1, the raster router's cleanup and rip-up
//! passes, and the unroutable-net diagnosis all route through [`MazeQuery`].

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;

use super::astar::{
    astar_search, default_pip_cost, AStarExit, AStarOptions, AStarTrace, PathCostModel, VisitBudget,
};
use super::lookahead::{Lookahead, LookaheadClass, UNKNOWN_CLASS};

/// Numerator and denominator of the weighted-A* multiplier applied to the
/// lookahead-derived heuristic. `f = g + (NUM/DEN)·h`. Set to 2.0 because
/// the chain lookahead consistently underestimates true min-cost by 1.6–2.2×
/// on xc7_large (intra-tile shortest paths ignore the entry/exit-wire
/// pairing constraint between adjacent tiles). Bounded suboptimality:
/// any returned path costs at most NUM/DEN times the true optimum.
const HEURISTIC_WEIGHT_NUM: DelayT = 2;
const HEURISTIC_WEIGHT_DEN: DelayT = 1;

/// Resolve the driver-BEL class for `net`. Returns [`UNKNOWN_CLASS`]
/// when no lookahead is provided, the net has no driver (constants),
/// the driver hasn't been placed, or its BEL type isn't recognized —
/// any of those means we can't safely class-gate the search.
pub(crate) fn driver_class_for_net(
    ctx: &Context,
    net: NetId,
    lookahead: Option<&Lookahead>,
) -> LookaheadClass {
    let Some(la) = lookahead else {
        return UNKNOWN_CLASS;
    };
    let Some(driver_pin) = ctx.net(net).driver_cell_port() else {
        return UNKNOWN_CLASS;
    };
    let Some(bel) = ctx.cell(driver_pin.cell).bel() else {
        return UNKNOWN_CLASS;
    };
    let bel_type_id = ctx.chipdb().bel_info(bel.id()).bel_type();
    la.class_for_bel_type(bel_type_id).unwrap_or(UNKNOWN_CLASS)
}

/// Cost model used by the router1 A*: `pip_delay + 1` per PIP, plus a
/// per-wire congestion penalty looked up in `wire_penalty`.
///
/// `pip_delay + 1` is the same per-pip cost the lookahead's `per_tile_cost`
/// is taken from, so `h = manhattan × per_tile_cost ≤ true_cost(w, dst)`
/// stays admissible and first-pop-optimal break is sound.
struct MazeCostModel<'a> {
    wire_penalty: &'a FxHashMap<WireId, DelayT>,
    bbox: Option<&'a BoundingBox>,
    lookahead: Option<&'a Lookahead>,
    /// Owner of the wires that binding-aware search may reuse.
    net: NetId,
    /// Driver-BEL class of the net being routed. Used together with
    /// `lookahead` to hard-gate A* expansion onto wires not reachable
    /// from this driver class (e.g. fabric data nets are never
    /// candidates for the GCLK backbone).
    driver_class: LookaheadClass,
    /// When true, the `wire_binding` check is skipped. Used by the scoped
    /// rip-up path to find the theoretical shortest corridor regardless of
    /// current occupancy; the caller then inspects the returned PIPs to
    /// decide which foreign nets need to be ripped up.
    ignore_bindings: bool,
}

impl<'a> MazeCostModel<'a> {
    fn new(
        ctx: &Context,
        net: NetId,
        wire_penalty: &'a FxHashMap<WireId, DelayT>,
        bbox: Option<&'a BoundingBox>,
        lookahead: Option<&'a Lookahead>,
        ignore_bindings: bool,
    ) -> Self {
        let driver_class = driver_class_for_net(ctx, net, lookahead);
        Self {
            wire_penalty,
            bbox,
            lookahead,
            net,
            driver_class,
            ignore_bindings,
        }
    }
}

impl<'a> PathCostModel for MazeCostModel<'a> {
    fn pip_cost(&self, ctx: &Context, pip: PipId) -> DelayT {
        // Explore mode = pure Dijkstra with uniform pip cost. Non-uniform
        // lookahead costs inflate Dijkstra visit count via stale-entry
        // re-pops; uniform cost keeps visit count tight and bounded by the
        // reachable wire set, not by cost-shell granularity. The caller
        // re-computes path delay using the lookahead pip_cost after a
        // path is found, so the timing-driven decision is unaffected.
        if self.ignore_bindings {
            return 1;
        }
        match self.lookahead {
            Some(la) => la.pip_cost(ctx.chipdb(), pip),
            None => default_pip_cost(ctx, pip),
        }
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        self.wire_penalty.get(&wire).copied().unwrap_or(0)
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        // Class-gate: a fabric net cannot legally land on clock-only
        // wires regardless of cost. Drop them from A*'s candidate set
        // so the search never visits them. Skipped in explore mode
        // because the lookahead reachability bitmap can have false
        // negatives that would hide otherwise-legitimate corridors;
        // exploration only needs to find ANY path, and the resulting
        // PIP list is used solely to identify blocker nets, not to
        // commit a route.
        if self.ignore_bindings {
            return false;
        }
        if let Some(la) = self.lookahead {
            if !la.is_reachable(ctx.chipdb(), wire, self.driver_class) {
                return true;
            }
        }
        ctx.wire_binding(wire)
            .is_some_and(|(owner, _)| owner != self.net)
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> DelayT {
        // Explore mode = pure Dijkstra: complete and provably finds any
        // existing path. The scoped rip-up corridor probe must not miss
        // a real path due to bounded-suboptimal weighted-A* incompleteness.
        if self.ignore_bindings {
            return 0;
        }
        let h = match self.lookahead {
            Some(la) => la.estimate_delay(ctx.chipdb(), wire, dst, self.driver_class),
            None => ctx.estimate_delay(wire, dst),
        };
        // Weighted A*: multiply the admissible-but-loose chain estimate
        // by `HEURISTIC_WEIGHT_NUM / HEURISTIC_WEIGHT_DEN` so f = g + w·h
        // becomes more discriminating between candidates and the search
        // prunes harder. Bounded suboptimal: any path returned costs at
        // most `w × optimal`. Weight matches the empirically measured
        // ratio of true_cost / h_lookahead on long IO routes (≈1.6–2.2).
        h.saturating_mul(HEURISTIC_WEIGHT_NUM) / HEURISTIC_WEIGHT_DEN
    }
    fn bboxes(&self) -> &[BoundingBox] {
        match self.bbox {
            Some(bb) => std::slice::from_ref(bb),
            None => &[],
        }
    }
}

/// One A* routing request: grow `net` from `src_wires` to `dst_wire` under
/// `wire_penalty`, pruned to `bbox` and guided by `lookahead` when present.
/// `visit_limit` caps heap pops; `None` applies [`VisitBudget::Scaled`].
pub struct MazeQuery<'a> {
    pub net: NetId,
    pub src_wires: &'a FxHashSet<WireId>,
    pub dst_wire: WireId,
    pub wire_penalty: &'a FxHashMap<WireId, DelayT>,
    pub bbox: Option<&'a BoundingBox>,
    pub lookahead: Option<&'a Lookahead>,
    pub visit_limit: Option<usize>,
}

impl MazeQuery<'_> {
    fn options(&self, retain_trace: bool) -> AStarOptions {
        AStarOptions {
            visit_limit: VisitBudget::limit_or_scaled(self.visit_limit),
            exhaustive: false,
            retain_trace,
            stop_on_first_touch: false,
        }
    }

    fn cost_model<'q>(&'q self, ctx: &Context, ignore_bindings: bool) -> MazeCostModel<'q> {
        MazeCostModel::new(
            ctx,
            self.net,
            self.wire_penalty,
            self.bbox,
            self.lookahead,
            ignore_bindings,
        )
    }
}

pub fn astar_route(ctx: &Context, query: &MazeQuery) -> Option<Vec<PipId>> {
    let model = query.cost_model(ctx, false);
    astar_search(
        ctx,
        &model,
        query.src_wires,
        query.dst_wire,
        &query.options(false),
    )
    .path
}

/// Exploration A*: same as [`astar_route`] but ignores `wire_binding`, so the
/// returned path follows the theoretical shortest corridor regardless of which
/// wires are currently claimed by other nets. Used exclusively by the scoped
/// rip-up logic to identify the minimal set of blocker nets.
pub fn astar_route_explore(ctx: &Context, query: &MazeQuery) -> Option<Vec<PipId>> {
    astar_route_explore_exit(ctx, query).0
}

/// [`astar_route_explore`] with the search's exit reason. A `HeapDrained`
/// failure is an unbound-graph infeasibility proof for this bbox — it stays
/// true for the rest of the run — while `VisitLimit` only says the budget ran
/// out, so callers cache the former and may retry the latter.
pub fn astar_route_explore_exit(
    ctx: &Context,
    query: &MazeQuery,
) -> (Option<Vec<PipId>>, AStarExit) {
    let model = query.cost_model(ctx, true);
    let result = astar_search(
        ctx,
        &model,
        query.src_wires,
        query.dst_wire,
        &query.options(false),
    );
    (result.path, result.trace.exit)
}

/// Like [`astar_route`] but always returns an [`AStarTrace`] alongside the
/// (optional) path. Used by router diagnostics to answer questions like
/// "how far did A* get before giving up?". Delegates to the shared
/// [`astar_search`] kernel.
pub fn astar_route_with_trace(
    ctx: &Context,
    query: &MazeQuery,
) -> (Option<Vec<PipId>>, AStarTrace) {
    let model = query.cost_model(ctx, false);
    let result = astar_search(
        ctx,
        &model,
        query.src_wires,
        query.dst_wire,
        &query.options(true),
    );
    (result.path, result.trace)
}
