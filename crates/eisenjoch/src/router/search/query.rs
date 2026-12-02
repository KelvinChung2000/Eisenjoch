//! One A* request over the shared kernel: grow a net toward one sink wire under a
//! per-wire penalty, pruned to a bounding box and guided by the driver-class lookahead.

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
    /// Explore mode: ignore bindings so the scoped rip-up sees the shortest
    /// corridor and can name the nets blocking it.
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
        // Explore mode uses uniform cost: non-uniform costs inflate visits through
        // stale re-pops, and the caller recomputes delay on the found path anyway.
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
        // Explore mode skips the class gate: the reachability bitmap has false
        // negatives that could hide a corridor, and explore paths are never committed.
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
        // Explore mode is plain Dijkstra so the corridor probe never misses a real path.
        if self.ignore_bindings {
            return 0;
        }
        let h = match self.lookahead {
            Some(la) => la.estimate_delay(ctx.chipdb(), wire, dst, self.driver_class),
            None => ctx.estimate_delay(wire, dst),
        };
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

/// [`astar_route`] ignoring bindings, so the path shows the shortest corridor and
/// the nets that block it.
pub fn astar_route_explore(ctx: &Context, query: &MazeQuery) -> Option<Vec<PipId>> {
    astar_route_explore_exit(ctx, query).0
}

/// [`astar_route_explore`] with the exit reason. `HeapDrained` proves the bbox
/// infeasible for the rest of the run and may be cached; `VisitLimit` may be retried.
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

/// [`astar_route`] plus the [`AStarTrace`], for diagnostics.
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
