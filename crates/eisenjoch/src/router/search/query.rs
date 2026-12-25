//! One A* request over the shared kernel: grow a net toward one sink wire under a
//! per-wire penalty, pruned to a bounding box and guided by the driver-class lookahead.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use crate::router::net::{is_taken, net_const_value, source_wire_const_value};
use crate::router::scope::RouteScope;

use super::astar::{
    arc_cost, astar_search, uphill_search_to, AStarExit, AStarOptions, AStarResult, PathCost,
    PathCostModel, UphillGoal, VisitBudget,
};
use super::lookahead::{Lookahead, LookaheadClass, UNKNOWN_CLASS};

/// Weighted-A* multiplier `f = g + weight·h`: the chain lookahead underestimates by about 2x
/// because it ignores entry/exit-wire pairing between tiles. A returned path costs at most this
/// many times the optimum.
const HEURISTIC_WEIGHT: DelayT = 2;

/// [`UNKNOWN_CLASS`], which disables class gating, unless a lookahead knows the type
/// of the net's placed driver BEL.
fn driver_class_for_net(
    ctx: &Context,
    net: NetId,
    lookahead: Option<&Lookahead>,
) -> LookaheadClass {
    let known_class = |lookahead: &Lookahead| {
        let driver = ctx.net(net).driver_cell_port()?;
        let bel = ctx.cell(driver.cell).bel()?;
        lookahead.class_for_bel_type(ctx.chipdb().bel_info(bel.id()).bel_type())
    };
    lookahead.and_then(known_class).unwrap_or(UNKNOWN_CLASS)
}

#[derive(Clone, Copy)]
enum SearchMode<'a> {
    /// Binding-aware search for a path the caller may commit.
    Commit,
    /// Cross the wires the scope can rip up, so the scoped rip-up sees the shortest
    /// corridor and can name the nets blocking it.
    Explore(&'a RouteScope),
}

/// `pip_delay + 1` per PIP plus the query's `wire_penalty`; the lookahead's `per_tile_cost`
/// comes from the same per-PIP cost, so the unweighted heuristic stays admissible. An explore
/// search is a plain Dijkstra at uniform cost, so it never misses a real corridor.
struct MazeCostModel<'a> {
    query: MazeQuery<'a>,
    /// Blocks wires this driver class cannot reach, e.g. the GCLK backbone for data nets. The
    /// gate has false negatives that could hide a corridor, so an explore search skips it.
    driver_class: LookaheadClass,
    mode: SearchMode<'a>,
}

impl PathCostModel for MazeCostModel<'_> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        match (self.mode, self.query.lookahead) {
            (SearchMode::Explore(_), _) => 1,
            (SearchMode::Commit, Some(la)) => la.pip_cost(ctx.chipdb(), arc.pip),
            (SearchMode::Commit, None) => arc_cost(ctx, arc),
        }
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        self.query.wire_penalty.get(&wire).copied().unwrap_or(0)
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        let taken = is_taken(ctx, wire, self.query.net);
        match self.mode {
            SearchMode::Explore(scope) => taken && !scope.can_rip(ctx, wire),
            SearchMode::Commit => {
                taken
                    || self
                        .query
                        .lookahead
                        .is_some_and(|la| !la.is_reachable(ctx.chipdb(), wire, self.driver_class))
            }
        }
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        let estimate = match (self.mode, self.query.lookahead) {
            (SearchMode::Explore(_), _) => return 0,
            (SearchMode::Commit, Some(la)) => {
                la.estimate_delay(ctx.chipdb(), wire, dst, self.driver_class)
            }
            (SearchMode::Commit, None) => ctx.estimate_delay(wire, dst),
        };
        PathCost::from(estimate.saturating_mul(HEURISTIC_WEIGHT))
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.query.bbox.map_or(&[], std::slice::from_ref)
    }
}

/// One A* routing request: grow `net` from `src_wires` to `dst_wire` under
/// `wire_penalty`, pruned to `bbox` and guided by `lookahead` when present.
/// `visit_limit` caps heap pops; `None` applies [`VisitBudget::Scaled`].
#[derive(Clone, Copy)]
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
    fn budget(&self) -> VisitBudget {
        VisitBudget::limit_or_scaled(self.visit_limit)
    }

    fn search_forward(&self, ctx: &Context, mode: SearchMode) -> AStarResult {
        let options = AStarOptions {
            visit_limit: self.budget(),
            ..AStarOptions::default()
        };
        let model = self.cost_model(ctx, mode);
        astar_search(ctx, &model, self.src_wires, self.dst_wire, &options)
    }

    fn cost_model<'q>(&'q self, ctx: &Context, mode: SearchMode<'q>) -> MazeCostModel<'q> {
        MazeCostModel {
            query: *self,
            driver_class: driver_class_for_net(ctx, self.net, self.lookahead),
            mode,
        }
    }

    fn grow(&self, ctx: &Context, mode: SearchMode) -> AStarResult {
        let const_value = net_const_value(ctx, self.net)
            .expect("a net's driver wire resolves before its sinks are searched");
        let Some(const_value) = const_value else {
            return self.search_forward(ctx, mode);
        };
        let start = |ctx: &Context, wire: WireId| {
            if self.src_wires.contains(&wire) {
                Some(UphillGoal::Held)
            } else {
                (source_wire_const_value(ctx, wire) == const_value).then_some(UphillGoal::Claimed)
            }
        };
        let model = self.cost_model(ctx, mode);
        uphill_search_to(ctx, &model, self.dst_wire, start, self.budget())
    }
}

/// Searches from `query.src_wires` over free wires, for a constant net too.
pub fn astar_route(ctx: &Context, query: &MazeQuery) -> AStarResult {
    query.search_forward(ctx, SearchMode::Commit)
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
