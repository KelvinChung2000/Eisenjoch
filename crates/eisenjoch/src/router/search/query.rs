//! One A* request over the shared kernel: grow a net toward one sink wire under a
//! per-wire penalty, pruned to a bounding box and guided by the driver-class lookahead.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use crate::router::net::{is_taken, net_const_value};
use crate::router::scope::RouteScope;

use super::astar::{
    astar_search, default_pip_cost, uphill_search_to, AStarExit, AStarOptions, AStarResult,
    AStarTrace, PathCost, PathCostModel, UphillGoal, VisitBudget,
};
use super::lookahead::{Lookahead, LookaheadClass, UNKNOWN_CLASS};

/// Weighted-A* multiplier `f = g + (NUM/DEN)·h`: the chain lookahead underestimates
/// by about 2x because it ignores entry/exit-wire pairing between tiles. A returned
/// path costs at most NUM/DEN times the optimum.
const HEURISTIC_WEIGHT_NUM: DelayT = 2;
const HEURISTIC_WEIGHT_DEN: DelayT = 1;

/// [`UNKNOWN_CLASS`], which disables class gating, unless a lookahead knows the type
/// of the net's placed driver BEL.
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

#[derive(Clone, Copy)]
enum SearchMode<'a> {
    /// Binding-aware search for a path the caller may commit.
    Commit,
    /// Cross the wires the scope can rip up, so the scoped rip-up sees the shortest
    /// corridor and can name the nets blocking it.
    Explore(&'a RouteScope),
}

/// `pip_delay + 1` per PIP plus `wire_penalty`; the lookahead's `per_tile_cost` comes
/// from the same per-PIP cost, so the unweighted heuristic stays admissible.
struct MazeCostModel<'a> {
    wire_penalty: &'a FxHashMap<WireId, DelayT>,
    bbox: Option<&'a BoundingBox>,
    lookahead: Option<&'a Lookahead>,
    /// Owner of the wires that binding-aware search may reuse.
    net: NetId,
    /// Blocks wires this driver class cannot reach, e.g. the GCLK backbone for data nets.
    driver_class: LookaheadClass,
    mode: SearchMode<'a>,
}

impl<'a> MazeCostModel<'a> {
    fn new(
        ctx: &Context,
        net: NetId,
        wire_penalty: &'a FxHashMap<WireId, DelayT>,
        bbox: Option<&'a BoundingBox>,
        lookahead: Option<&'a Lookahead>,
        mode: SearchMode<'a>,
    ) -> Self {
        let driver_class = driver_class_for_net(ctx, net, lookahead);
        Self {
            wire_penalty,
            bbox,
            lookahead,
            net,
            driver_class,
            mode,
        }
    }
}

impl<'a> PathCostModel for MazeCostModel<'a> {
    fn pip_cost(&self, ctx: &Context, pip: PipId) -> DelayT {
        // Explore mode uses uniform cost: non-uniform costs inflate visits through
        // stale re-pops, and the caller recomputes delay on the found path anyway.
        if matches!(self.mode, SearchMode::Explore(_)) {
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
        let taken = is_taken(ctx, wire, self.net);
        match self.mode {
            // The class gate has false negatives that could hide a corridor, and explore
            // paths are never committed.
            SearchMode::Explore(scope) => taken && !scope.can_rip(ctx, wire),
            SearchMode::Commit => {
                taken
                    || self
                        .lookahead
                        .is_some_and(|la| !la.is_reachable(ctx.chipdb(), wire, self.driver_class))
            }
        }
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        // Explore mode is plain Dijkstra so the corridor probe never misses a real path.
        if matches!(self.mode, SearchMode::Explore(_)) {
            return 0;
        }
        let h = match self.lookahead {
            Some(la) => la.estimate_delay(ctx.chipdb(), wire, dst, self.driver_class),
            None => ctx.estimate_delay(wire, dst),
        };
        PathCost::from(h.saturating_mul(HEURISTIC_WEIGHT_NUM) / HEURISTIC_WEIGHT_DEN)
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

    fn cost_model<'q>(&'q self, ctx: &Context, mode: SearchMode<'q>) -> MazeCostModel<'q> {
        MazeCostModel::new(
            ctx,
            self.net,
            self.wire_penalty,
            self.bbox,
            self.lookahead,
            mode,
        )
    }

    fn grow(&self, ctx: &Context, mode: SearchMode) -> AStarResult {
        let model = self.cost_model(ctx, mode);
        let const_value = net_const_value(ctx, self.net)
            .expect("a net's driver wire resolves before its sinks are searched");
        let Some(const_value) = const_value else {
            return astar_search(
                ctx,
                &model,
                self.src_wires,
                self.dst_wire,
                &self.options(false),
            );
        };
        let start = |ctx: &Context, wire: WireId| {
            if self.src_wires.contains(&wire) {
                Some(UphillGoal::Held)
            } else {
                (ctx.chipdb().wire_info(wire).const_value == const_value)
                    .then_some(UphillGoal::Claimed)
            }
        };
        let budget = VisitBudget::limit_or_scaled(self.visit_limit);
        uphill_search_to(ctx, &model, self.dst_wire, start, budget)
    }
}

pub fn astar_route(ctx: &Context, query: &MazeQuery) -> Option<Vec<PipId>> {
    let model = query.cost_model(ctx, SearchMode::Commit);
    astar_search(
        ctx,
        &model,
        query.src_wires,
        query.dst_wire,
        &query.options(false),
    )
    .path
}

/// [`astar_route`], except that a constant net may also start at any free wire tied to its
/// value.
pub fn astar_grow_net(ctx: &Context, query: &MazeQuery) -> Option<Vec<PipId>> {
    query.grow(ctx, SearchMode::Commit).path
}

/// [`astar_grow_net`] through every wire `scope` can rip up, so the path shows the shortest
/// corridor and the nets that block it. `HeapDrained` proves the bbox infeasible for the rest
/// of the run and may be cached; `VisitLimit` may be retried.
pub fn astar_explore_net(
    ctx: &Context,
    query: &MazeQuery,
    scope: &RouteScope,
) -> (Option<Vec<PipId>>, AStarExit) {
    let result = query.grow(ctx, SearchMode::Explore(scope));
    (result.path, result.trace.exit)
}

/// [`astar_route`] plus the [`AStarTrace`], for diagnostics.
pub fn astar_route_with_trace(
    ctx: &Context,
    query: &MazeQuery,
) -> (Option<Vec<PipId>>, AStarTrace) {
    let model = query.cost_model(ctx, SearchMode::Commit);
    let result = astar_search(
        ctx,
        &model,
        query.src_wires,
        query.dst_wire,
        &query.options(true),
    );
    (result.path, result.trace)
}
