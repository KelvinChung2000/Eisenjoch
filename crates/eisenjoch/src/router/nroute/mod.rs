//! nRoute: PathFinder negotiated-congestion router, optionally timing-driven.
//! Every net is replanned each pass until no node is overused, then the plans are bound.

mod better_responses;
pub mod cost_to_go;
pub mod forward_field;
#[cfg(feature = "router-profile")]
pub mod profile;
mod repair;
mod sink_side;
mod trial_routes;
pub mod two_heap;

use crate::chipdb::{PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::live::{LiveProgress, LiveRouting, PlannedNet};
use crate::metrics::{compute_bbox, BoundingBox};
use crate::netlist::NetId;
use crate::sta::{
    ClasslessPips, CritNorm, DelayBounds, InterconnectError, InterconnectModel, InterconnectStage,
    NetSink, PlacedEstimate, SlackSummary, StaSession, StaSessionError, NOTIONAL_CLASSLESS_PIPS,
};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use super::negotiation::{NegotiationCfg, NegotiationState};
use super::net::{
    apply_route_plan, collect_sink_wires, commit_error, constant_roots, net_tree, path_wires,
    resolve_source_wire, source_wire_const_value, RoutePlan, SinkRoute,
};
use super::scope::RouteScope;
use super::search::astar::{
    arc_cost, default_pip_cost, pip_cost, uphill_search_to, PathCost, PathCostModel, UphillGoal,
    VisitBudget,
};
use super::{Congested, RouterError};
use better_responses::{BetterResponses, Reroute};
use cost_to_go::{CostToGo, FloorPenalty};
use forward_field::ForwardField;
pub use repair::TimingRepair;
pub use trial_routes::{
    optimise_with_trial_routes, TrialRouteCfg, TrialRouteOutcome, TrialRouteStats,
};
use two_heap::two_heap_search;

const NROUTE_COST_SCALE: f64 = 100.0;
const EDGE_COST_LIMIT: DelayT = DelayT::MAX;
/// From this criticality on, a connection reroutes every pass and its net grows
/// by [`SinkOrder::Criticality`].
pub const PRIORITY_CRITICALITY: f64 = 0.95;

#[derive(Clone)]
pub struct NRouteCfg {
    pub negotiation: NegotiationCfg,
    /// Negotiation iterations after the initial pass.
    pub max_iterations: usize,
    /// Tiles around each net's bounding box before any growth. A sink with no
    /// path inside its net's box searches the whole device from then on.
    pub bb_margin: i32,
    /// Passes a net ends on an overused wire before its margin grows again.
    pub bb_growth_period: NonZeroU32,
    pub verbose: bool,
    /// Weight each sink's delay by its STA criticality; `None` routes for congestion only.
    pub timing: Option<TimingDrivenCfg>,
    /// Which connections each negotiation pass after the first reroutes.
    pub rip_up: RipUp,
}

/// Which connections a negotiation pass rips up and reroutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RipUp {
    /// Every connection of every net, each net replanned from the wires it held before nRoute.
    EveryConnection,
    /// At each net's turn, the connections of criticality [`PRIORITY_CRITICALITY`]
    /// or more and those whose sink-to-source path then crosses an overused wire,
    /// tested as upstream nextpnr router2 tests arcs. Every other path stays, and
    /// the ripped connections regrow from the wires their net keeps.
    #[default]
    OverusedConnections,
}

enum NetRipUp {
    Keep,
    Reroute { kept: Vec<SinkRoute> },
}

impl RipUp {
    fn net(
        self,
        ctx: &Context,
        state: &NRouteState,
        plan: &RoutePlan,
        weights: &SinkWeights,
    ) -> NetRipUp {
        match self {
            RipUp::EveryConnection => NetRipUp::Reroute { kept: Vec::new() },
            RipUp::OverusedConnections => {
                kept_where(ctx, state, plan, |sink| !weights.is_critical(sink))
            }
        }
    }
}

/// The plan's connections that cross no overused wire.
fn legal_routes(ctx: &Context, state: &NRouteState, plan: &RoutePlan) -> NetRipUp {
    kept_where(ctx, state, plan, |_| true)
}

/// The plan's connections that cross no overused wire and whose sink `keeps`.
fn kept_where(
    ctx: &Context,
    state: &NRouteState,
    plan: &RoutePlan,
    keeps: impl Fn(WireId) -> bool,
) -> NetRipUp {
    let parents = plan_parents(ctx, plan);
    let kept: Vec<WireId> = plan
        .sink_routes
        .iter()
        .map(|route| route.sink_wire)
        .filter(|&sink| keeps(sink) && !walks_overused_wire(ctx, state, &parents, sink))
        .collect();
    match kept.len() == plan.sink_routes.len() {
        true => NetRipUp::Keep,
        false => NetRipUp::Reroute {
            kept: kept_routes(ctx, &parents, &kept),
        },
    }
}

/// The routes to `sinks` along `parents`, each cut back to the pips no
/// earlier one already holds.
fn kept_routes(
    ctx: &Context,
    parents: &FxHashMap<WireId, PipId>,
    sinks: &[WireId],
) -> Vec<SinkRoute> {
    let chipdb = ctx.chipdb();
    let mut kept_pips: FxHashSet<PipId> = FxHashSet::default();
    sinks
        .iter()
        .map(|&sink_wire| {
            let mut pips = Vec::new();
            let mut cursor = sink_wire;
            while let Some(pip) = tree_parent(ctx, parents, cursor) {
                if !kept_pips.insert(pip) {
                    break;
                }
                pips.push(pip);
                cursor = chipdb.pip_src_wire(pip);
            }
            pips.reverse();
            SinkRoute { sink_wire, pips }
        })
        .collect()
}

/// Criticality c = min(max_criticality, crit^criticality_exponent) sets the
/// delay weight 1 / (1 - c) of a sink's A* edge cost.
#[derive(Debug, Clone, Copy)]
pub struct TimingDrivenCfg {
    pub criticality_exponent: f64,
    pub max_criticality: f64,
    pub norm: CritNorm,
    pub classless_pips: ClasslessPips,
    /// Once negotiation has converged, most passes that reroute the nets failing setup,
    /// and as many again that reroute the worst path. A pass that improves neither WNS
    /// nor TNS is undone.
    pub setup_repair_passes: usize,
    /// Then lengthen the routes of paths failing hold, beyond setup slack if needed.
    pub hold_fix: bool,
}

impl Default for TimingDrivenCfg {
    fn default() -> Self {
        Self {
            criticality_exponent: 1.0,
            max_criticality: 0.99,
            norm: CritNorm::default(),
            classless_pips: NOTIONAL_CLASSLESS_PIPS,
            setup_repair_passes: 10,
            hold_fix: true,
        }
    }
}

/// The delay weight of a search stays below this factor times the weight its
/// cost-to-go was settled under.
const MAX_WEIGHT_GAP: f64 = 2.0;

/// The largest weight a cost-to-go is settled under, which keeps path distances
/// within `DelayT`. Heavier searches still read a lower bound.
const MAX_COST_TO_GO_WEIGHT: DelayWeight = DelayWeight(128.0);

/// Factor k = 1 / (1 - c) >= 1 on the delay term of one sink's edge cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayWeight(f64);

impl DelayWeight {
    pub const UNIT: Self = Self(1.0);

    pub fn of_criticality(criticality: f64) -> Self {
        assert!(
            (0.0..1.0).contains(&criticality),
            "criticality {criticality} lies in [0, 1)"
        );
        Self(1.0 / (1.0 - criticality))
    }

    /// Whether a lower bound on path costs under `self` is one under `weight`
    /// too, and no looser than [`MAX_WEIGHT_GAP`] on the delay term up to
    /// [`MAX_COST_TO_GO_WEIGHT`].
    fn bounds(self, weight: Self) -> bool {
        let weight = weight.0.min(MAX_COST_TO_GO_WEIGHT.0);
        self.0 <= weight && weight < self.0 * MAX_WEIGHT_GAP
    }

    /// The largest power of sqrt([`MAX_WEIGHT_GAP`]) that is at most this
    /// weight and [`MAX_COST_TO_GO_WEIGHT`].
    fn rounded_down(self) -> Self {
        let weight = self.0.min(MAX_COST_TO_GO_WEIGHT.0);
        let step = MAX_WEIGHT_GAP.sqrt();
        let rounded = step.powi((weight.ln() / step.ln()).floor() as i32);
        match rounded <= weight {
            true => Self(rounded),
            false => Self((rounded / step).max(1.0)),
        }
    }

    /// Factor c / (1 - c) on delay the net's tree already has, which a sink of
    /// no criticality joins for free.
    fn of_shared_delay(self) -> f64 {
        self.0 - 1.0
    }

    fn weighted(self, cost: DelayT) -> f64 {
        (f64::from(cost) * self.0).ceil()
    }

    #[inline]
    fn scale_cost(self, cost: DelayT) -> DelayT {
        if self == Self::UNIT {
            return cost;
        }
        let weighted = self.weighted(cost);
        delay_of(weighted).unwrap_or_else(|| {
            panic!(
                "delay weight {} scales pip cost {cost} to {weighted}, outside DelayT, past the start-up range check",
                self.0
            )
        })
    }
}

fn delay_of(value: f64) -> Option<DelayT> {
    let truncated = value.trunc();
    (f64::from(DelayT::MIN)..=f64::from(DelayT::MAX))
        .contains(&truncated)
        .then_some(truncated as DelayT)
}

enum SinkWeights {
    Uniform,
    Timed(FxHashMap<WireId, DelayWeight>),
}

impl SinkWeights {
    fn of(&self, sink_wire: WireId) -> DelayWeight {
        match self {
            SinkWeights::Uniform => DelayWeight::UNIT,
            SinkWeights::Timed(weights) => weights[&sink_wire],
        }
    }

    fn is_critical(&self, sink_wire: WireId) -> bool {
        self.of(sink_wire).0 >= DelayWeight::of_criticality(PRIORITY_CRITICALITY).0
    }

    /// How a net with these weights grows while it negotiates.
    fn sink_order(&self) -> SinkOrder {
        let critical = match self {
            SinkWeights::Uniform => false,
            SinkWeights::Timed(weights) => weights.keys().any(|&sink| self.is_critical(sink)),
        };
        match critical {
            true => SinkOrder::Criticality,
            false => SinkOrder::Nearest,
        }
    }
}

impl Default for NRouteCfg {
    fn default() -> Self {
        Self {
            negotiation: NegotiationCfg {
                present_cost_multiplier: 1.0,
                history_cost_multiplier: 0.5,
                history_decay: 1.0,
                history_present_share: 0.6,
                initial_present_cost: 0.33,
                ..NegotiationCfg::default()
            },
            max_iterations: 50,
            bb_margin: 3,
            bb_growth_period: NonZeroU32::new(2).expect("2 is non-zero"),
            verbose: false,
            timing: None,
            rip_up: RipUp::default(),
        }
    }
}

pub type NRouteState = NegotiationState;

/// The wire costs one net negotiates against: every usage but its own.
#[derive(Clone, Copy)]
struct RivalCosts<'a> {
    state: &'a NRouteState,
    /// The wires `state` still counts the net on.
    own: Option<&'a FxHashSet<WireId>>,
}

impl<'a> RivalCosts<'a> {
    /// For a net whose usage is withdrawn from `state`.
    fn new(state: &'a NRouteState) -> Self {
        Self { state, own: None }
    }

    /// For a net `state` counts once on each of `own`.
    fn without(state: &'a NRouteState, own: &'a FxHashSet<WireId>) -> Self {
        Self {
            state,
            own: Some(own),
        }
    }

    fn wire_cost(&self, wire: WireId) -> f64 {
        match self.own {
            Some(own) if own.contains(&wire) => self
                .state
                .wire_cost_at(wire, self.state.wire_usage[&wire] - 1),
            Some(_) | None => self.state.wire_cost(wire),
        }
    }
}

fn checked_scaled_wire_cost(wire_cost: f64) -> Option<DelayT> {
    delay_of(wire_cost * NROUTE_COST_SCALE)
}

fn scaled_wire_cost(wire_cost: f64) -> DelayT {
    checked_scaled_wire_cost(wire_cost).unwrap_or_else(|| {
        panic!(
            "wire cost {wire_cost} scaled by {NROUTE_COST_SCALE} is outside DelayT, past the negotiation range checks"
        )
    })
}

/// The largest criticality cap whose delay weight keeps `unweighted_max_pip_cost`
/// within `pip_cost_room`; panics unless the unweighted cost already fits.
fn max_allowed_criticality(unweighted_max_pip_cost: DelayT, pip_cost_room: DelayT) -> f64 {
    assert!(
        (1..=pip_cost_room).contains(&unweighted_max_pip_cost),
        "pip cost {unweighted_max_pip_cost} fits a room of {pip_cost_room} unweighted"
    );
    let fits = |criticality: f64| {
        DelayWeight::of_criticality(criticality).weighted(unweighted_max_pip_cost)
            <= f64::from(pip_cost_room)
    };
    let estimate = 1.0 - f64::from(unweighted_max_pip_cost) / f64::from(pip_cost_room);
    std::iter::successors(Some(estimate), |&criticality| Some(criticality.next_down()))
        .find(|&criticality| fits(criticality))
        .expect("criticality 0 fits whenever the unweighted pip cost does")
}

struct NRouteCostModel<'a> {
    rivals: RivalCosts<'a>,
    net_idx: NetId,
    bbox: &'a BoundingBox,
    weight: DelayWeight,
    growth: &'a TreeGrowth,
}

/// What a search pays to leave the net's tree from a wire it already holds.
enum TreeGrowth {
    /// Nothing, so a new connection joins the nearest wire.
    Free,
    /// The delay cost from the net's source to that wire, so a critical
    /// connection joins where its whole path is fastest.
    DelayFromSource(FxHashMap<WireId, PathCost>),
}

impl TreeGrowth {
    /// The delay from the source that a connection leaving `wire` pays.
    fn delay(&self, wire: WireId) -> PathCost {
        match self {
            TreeGrowth::Free => 0,
            TreeGrowth::DelayFromSource(delays) => delays[&wire],
        }
    }

    fn extend(&mut self, ctx: &Context, pips: &[PipId]) {
        let TreeGrowth::DelayFromSource(delays) = self else {
            return;
        };
        let chipdb = ctx.chipdb();
        for &pip in pips {
            let delay =
                delays[&chipdb.pip_src_wire(pip)] + PathCost::from(default_pip_cost(ctx, pip));
            delays.insert(chipdb.pip_dst_wire(pip), delay);
        }
    }
}

/// How a replanned net grows: which sink routes first and what leaving its tree costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinkOrder {
    /// Sinks by rising distance from the source, joining the nearest wire of the tree.
    Nearest,
    /// Sinks by falling delay weight, joining where the path from the source is fastest.
    Criticality,
}

impl<'a> PathCostModel for NRouteCostModel<'a> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        self.weight.scale_cost(arc_cost(ctx, arc))
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        scaled_wire_cost(self.rivals.wire_cost(wire))
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
        0
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        let in_tree = match self.growth {
            TreeGrowth::Free => false,
            TreeGrowth::DelayFromSource(delays) => delays.contains_key(&wire),
        };
        in_tree
            || ctx
                .wire_binding(wire)
                .is_some_and(|(owner, _)| owner != self.net_idx)
    }
    fn source_cost(&self, wire: WireId) -> PathCost {
        (self.growth.delay(wire) as f64 * self.weight.of_shared_delay()).ceil() as PathCost
    }
    fn bboxes(&self) -> &[BoundingBox] {
        std::slice::from_ref(self.bbox)
    }
}

#[cfg(feature = "router-profile")]
struct SinkSearch<'a> {
    costs: NRouteCostModel<'a>,
    cost_to_go: &'a CostToGo,
}

#[cfg(feature = "router-profile")]
impl<'a> PathCostModel for SinkSearch<'a> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        self.costs.pip_cost(ctx, arc)
    }
    fn wire_penalty(&self, ctx: &Context, wire: WireId) -> DelayT {
        self.costs.wire_penalty(ctx, wire)
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, _dst: WireId) -> PathCost {
        PathCost::from(
            self.cost_to_go
                .lower_bound(ctx, ctx.chipdb().canonical_wire(wire)),
        )
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        self.costs.is_blocked(ctx, wire)
    }
    fn source_cost(&self, wire: WireId) -> PathCost {
        self.costs.source_cost(wire)
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.costs.bboxes()
    }
}

/// The congestion-free part of every nRoute arrival penalty, which needs the
/// base cost and every congestion term of `cfg` to be non-negative.
pub fn floor_penalty(cfg: &NegotiationCfg) -> FloorPenalty {
    for (term, value) in [
        ("base_cost", cfg.base_cost),
        ("present_cost_multiplier", cfg.present_cost_multiplier),
        ("history_cost_multiplier", cfg.history_cost_multiplier),
        ("history_decay", cfg.history_decay),
        ("history_present_share", cfg.history_present_share),
        ("initial_present_cost", cfg.initial_present_cost),
        ("present_cost_growth", cfg.present_cost_growth),
    ] {
        assert!(
            value >= 0.0,
            "{term} {value} is non-negative for the nRoute lookahead"
        );
    }
    FloorPenalty::new(scaled_wire_cost(cfg.base_cost))
}

/// A* from `src_wires` to the sink of `cost_to_go` inside its box, under the
/// negotiation costs in `state`, with the delay term of every edge scaled by
/// `weight`. `cost_to_go` settles only as far as the search needs it, towards
/// `src_wires` when `field` holds them.
///
/// The search has no visit cap, so `None` means no path inside the box.
pub fn astar_route_nroute(
    ctx: &Context,
    src_wires: &FxHashSet<WireId>,
    net_idx: NetId,
    state: &NRouteState,
    cost_to_go: &mut CostToGo,
    weight: DelayWeight,
    field: Option<&mut ForwardField>,
) -> Option<Vec<PipId>> {
    let growth = TreeGrowth::Free;
    astar_from_tree(
        ctx,
        src_wires,
        net_idx,
        RivalCosts::new(state),
        cost_to_go,
        weight,
        &growth,
        None,
        field,
    )
}

#[allow(clippy::too_many_arguments)]
fn astar_from_tree(
    ctx: &Context,
    src_wires: &FxHashSet<WireId>,
    net_idx: NetId,
    rivals: RivalCosts,
    cost_to_go: &mut CostToGo,
    weight: DelayWeight,
    growth: &TreeGrowth,
    search_box: Option<BoundingBox>,
    mut field: Option<&mut ForwardField>,
) -> Option<Vec<PipId>> {
    cost_to_go.fit_weight(ctx, weight);
    if let Some(field) = field.as_deref_mut() {
        let tree = src_wires.iter().map(|&wire| (wire, growth.delay(wire)));
        field.fit_weight(ctx, cost_to_go.weight(), tree);
    }
    let bbox = search_box.unwrap_or(*cost_to_go.bbox());
    let costs = NRouteCostModel {
        rivals,
        net_idx,
        bbox: &bbox,
        weight,
        growth,
    };
    #[cfg(feature = "router-profile")]
    let start = Instant::now();
    let result = two_heap_search(ctx, &costs, src_wires, cost_to_go, field);
    #[cfg(feature = "router-profile")]
    profile::record_forward_search(
        ctx,
        &SinkSearch { costs, cost_to_go },
        src_wires,
        cost_to_go.sink(),
        net_idx,
        &result,
        start.elapsed(),
        cost_to_go.settled_nodes(),
    );
    result.path
}

#[allow(clippy::too_many_arguments)]
fn const_route_nroute(
    ctx: &Context,
    sink_wire: WireId,
    const_val: i32,
    tree_wires: &FxHashSet<WireId>,
    net_idx: NetId,
    rivals: RivalCosts,
    bbox: &BoundingBox,
    weight: DelayWeight,
) -> Option<Vec<PipId>> {
    let model = NRouteCostModel {
        rivals,
        net_idx,
        bbox,
        weight,
        growth: &TreeGrowth::Free,
    };
    let is_goal = |ctx: &Context, wire: WireId| match tree_wires.contains(&wire) {
        true => Some(UphillGoal::Held),
        false => (source_wire_const_value(ctx, wire) == const_val).then_some(UphillGoal::Claimed),
    };
    #[cfg(not(feature = "router-profile"))]
    let path = uphill_search_to(ctx, &model, sink_wire, is_goal, VisitBudget::Unbounded).path;
    #[cfg(feature = "router-profile")]
    let path = profile::profiled_constant_search(net_idx, sink_wire, || {
        uphill_search_to(ctx, &model, sink_wire, is_goal, VisitBudget::Unbounded)
    });
    path
}

/// A sink's cost-to-go and the region its search keeps to: the box of its
/// net, or the whole device once that box holds no path to the sink. A
/// constant sink keeps no cost-to-go and has an entry only once it searches
/// the device.
enum SinkCostToGo {
    NetBox(CostToGo),
    Device(CostToGo),
    ConstantDevice,
}

impl SinkCostToGo {
    #[cfg(feature = "router-profile")]
    fn cost_to_go(&self) -> Option<&CostToGo> {
        match self {
            SinkCostToGo::NetBox(cost_to_go) | SinkCostToGo::Device(cost_to_go) => Some(cost_to_go),
            SinkCostToGo::ConstantDevice => None,
        }
    }
}

/// What a net keeps between its reroutes: the cost-to-go of each sink, and how
/// many nodes its forward field settled last time, which the next one may too.
#[derive(Default)]
struct NetTables {
    sinks: FxHashMap<WireId, SinkCostToGo>,
    field_settles: usize,
}

type InitialPlan = (RoutePlan, NetTables);

fn device_box(ctx: &Context) -> BoundingBox {
    let chipdb = ctx.chipdb();
    BoundingBox {
        x0: 0,
        y0: 0,
        x1: chipdb.width() - 1,
        y1: chipdb.height() - 1,
    }
}

/// The margin of the smallest box a cost-to-go covers, and the factor to the next.
const TABLE_MARGIN: i32 = 10;
const TABLE_MARGIN_STEP: i32 = 8;

/// The box the tables of a net with `margin` cover. It holds the net's search
/// box, so their distances stay lower bounds, and changes only on every third
/// doubling of the margin, so they outlive most of its growth.
fn table_box(ctx: &Context, net: NetId, margin: i32) -> BoundingBox {
    let margins = std::iter::successors(Some(TABLE_MARGIN), |margin| {
        margin.checked_mul(TABLE_MARGIN_STEP)
    });
    let margin = margins.into_iter().find(|&table| table >= margin);
    compute_bbox(ctx, net, margin.expect("a margin stays far below i32::MAX"))
}

/// A* from `src_wires` to `sink_wire` in the region of `sink`. A sink still
/// searching the box of `field` moves to the whole device the first time the
/// box holds no path, so `None` means no path on the device. Only a search in
/// the box is directed by `field`, which is no lower bound outside it.
#[allow(clippy::too_many_arguments)]
fn route_sink(
    ctx: &Context,
    src_wires: &FxHashSet<WireId>,
    net_idx: NetId,
    rivals: RivalCosts,
    field: &mut ForwardField,
    sink_wire: WireId,
    weight: DelayWeight,
    growth: &TreeGrowth,
    search_box: BoundingBox,
    sink: &mut SinkCostToGo,
) -> Option<Vec<PipId>> {
    let in_box = match sink {
        SinkCostToGo::ConstantDevice => {
            panic!("signal net {net_idx:?} has a constant sink entry for {sink_wire:?}")
        }
        SinkCostToGo::Device(cost_to_go) => {
            return astar_from_tree(
                ctx, src_wires, net_idx, rivals, cost_to_go, weight, growth, None, None,
            )
        }
        SinkCostToGo::NetBox(cost_to_go) => {
            assert_eq!(
                cost_to_go.bbox(),
                field.bbox(),
                "the box of net {net_idx:?} is fixed while it routes"
            );
            astar_from_tree(
                ctx,
                src_wires,
                net_idx,
                rivals,
                cost_to_go,
                weight,
                growth,
                Some(search_box),
                Some(field),
            )
        }
    };
    if in_box.is_some() {
        return in_box;
    }
    let mut device = CostToGo::new(
        ctx,
        sink_wire,
        device_box(ctx),
        floor_penalty(&rivals.state.cfg),
    );
    let path = astar_from_tree(
        ctx,
        src_wires,
        net_idx,
        rivals,
        &mut device,
        weight,
        growth,
        None,
        None,
    );
    *sink = SinkCostToGo::Device(device);
    path
}

fn device_sinks(costs_to_go: &FxHashMap<NetId, NetTables>) -> usize {
    costs_to_go
        .values()
        .flat_map(|tables| tables.sinks.values())
        .filter(|sink| matches!(sink, SinkCostToGo::Device(_) | SinkCostToGo::ConstantDevice))
        .count()
}

/// Completes `partial`: every sink it lacks is routed toward the net's tree,
/// which holds the wires the net already binds and the pips `partial` keeps.
fn compute_route_nroute(
    ctx: &Context,
    partial: RoutePlan,
    rivals: RivalCosts,
    bb_margin: i32,
    weights: &SinkWeights,
    order: SinkOrder,
    tables: &mut NetTables,
) -> Result<RoutePlan, RouterError> {
    let RoutePlan {
        net,
        source_wire,
        mut sink_routes,
    } = partial;
    let bbox = compute_bbox(ctx, net, bb_margin);
    let table_box = table_box(ctx, net, bb_margin);
    let mut tree_wires = net_tree(ctx, net, source_wire);
    let const_val = source_wire_const_value(ctx, source_wire);
    let chipdb = ctx.chipdb();
    tree_wires.extend(
        sink_routes
            .iter()
            .flat_map(|route| path_wires(chipdb, &route.pips)),
    );
    let kept_sinks: FxHashSet<WireId> = sink_routes.iter().map(|route| route.sink_wire).collect();

    let mut sinks: Vec<WireId> = collect_sink_wires(ctx, net)?
        .into_iter()
        .filter(|sink_wire| !kept_sinks.contains(sink_wire))
        .collect();
    let mut growth = match order {
        SinkOrder::Criticality if const_val == 0 => {
            sinks.sort_by(|&a, &b| weights.of(b).0.total_cmp(&weights.of(a).0));
            TreeGrowth::DelayFromSource(delays_from_source(ctx, net, &sink_routes, &tree_wires))
        }
        SinkOrder::Criticality => TreeGrowth::Free,
        SinkOrder::Nearest => {
            let (source_x, source_y) = chipdb.tile_xy(source_wire.tile());
            sinks.sort_by_key(|sink| {
                let (x, y) = chipdb.tile_xy(sink.tile());
                (x - source_x).abs() + (y - source_y).abs()
            });
            TreeGrowth::Free
        }
    };
    let mut field = (const_val == 0).then(|| {
        let floor = floor_penalty(&rivals.state.cfg);
        let mut field = ForwardField::new(ctx, table_box, floor, tables.field_settles);
        let tree = tree_wires.iter().map(|&wire| (wire, growth.delay(wire)));
        field.grow(ctx, tree);
        field
    });
    for sink_wire in sinks {
        if tree_wires.contains(&sink_wire)
            || (const_val != 0 && source_wire_const_value(ctx, sink_wire) == const_val)
        {
            sink_routes.push(SinkRoute {
                sink_wire,
                pips: vec![],
            });
            continue;
        }
        let weight = weights.of(sink_wire);
        let pips = match const_val {
            0 => {
                let sink = tables.sinks.entry(sink_wire).or_insert_with(|| {
                    SinkCostToGo::NetBox(CostToGo::new(
                        ctx,
                        sink_wire,
                        table_box,
                        floor_penalty(&rivals.state.cfg),
                    ))
                });
                route_sink(
                    ctx,
                    &tree_wires,
                    net,
                    rivals,
                    field
                        .as_mut()
                        .expect("a signal net routes with a forward field"),
                    sink_wire,
                    weight,
                    &growth,
                    bbox,
                    sink,
                )
            }
            _ => {
                let search = |bbox: &BoundingBox| {
                    const_route_nroute(
                        ctx,
                        sink_wire,
                        const_val,
                        &tree_wires,
                        net,
                        rivals,
                        bbox,
                        weight,
                    )
                };
                match tables.sinks.get(&sink_wire) {
                    Some(SinkCostToGo::ConstantDevice) => search(&device_box(ctx)),
                    Some(SinkCostToGo::NetBox(_) | SinkCostToGo::Device(_)) => {
                        panic!("constant net {net:?} has a signal cost-to-go for {sink_wire:?}")
                    }
                    None => search(&bbox).or_else(|| {
                        tables.sinks.insert(sink_wire, SinkCostToGo::ConstantDevice);
                        search(&device_box(ctx))
                    }),
                }
            }
        }
        .ok_or_else(|| RouterError::NoPath(ctx.name_of(ctx.net(net).name_id()).to_owned()))?;
        tree_wires.extend(path_wires(chipdb, &pips));
        growth.extend(ctx, &pips);
        if let Some(field) = &mut field {
            let path = path_wires(chipdb, &pips).map(|wire| (wire, growth.delay(wire)));
            field.grow(ctx, path);
        }
        sink_routes.push(SinkRoute { sink_wire, pips });
    }
    if let Some(field) = &field {
        tables.field_settles = field.settles();
    }

    Ok(RoutePlan {
        net,
        source_wire,
        sink_routes,
    })
}

/// The pip into each wire the net holds or `routes` adds.
fn tree_parents(ctx: &Context, net: NetId, routes: &[SinkRoute]) -> FxHashMap<WireId, PipId> {
    let held = ctx
        .design
        .net(net)
        .wires
        .iter()
        .filter_map(|(&wire, entry)| entry.pip.map(|pip| (wire, pip)));
    let planned = routes
        .iter()
        .flat_map(|route| &route.pips)
        .map(|&pip| (ctx.chipdb().pip_dst_wire(pip), pip));
    held.chain(planned).collect()
}

/// Delay cost from the net's source to each of `tree_wires`.
fn delays_from_source(
    ctx: &Context,
    net: NetId,
    routes: &[SinkRoute],
    tree_wires: &FxHashSet<WireId>,
) -> FxHashMap<WireId, PathCost> {
    let parents = tree_parents(ctx, net, routes);
    let mut delays: FxHashMap<WireId, PathCost> = FxHashMap::default();
    for &wire in tree_wires {
        let mut unsettled = Vec::new();
        let mut cursor = wire;
        let mut delay = loop {
            if let Some(&delay) = delays.get(&cursor) {
                break delay;
            }
            let Some(pip) = tree_parent(ctx, &parents, cursor) else {
                delays.insert(cursor, 0);
                break 0;
            };
            unsettled.push((cursor, pip));
            cursor = ctx.chipdb().pip_src_wire(pip);
        };
        for (wire, pip) in unsettled.into_iter().rev() {
            delay += PathCost::from(default_pip_cost(ctx, pip));
            delays.insert(wire, delay);
        }
    }
    delays
}

/// The canonical wire of every node the plan's tree holds, one per node.
fn plan_wires(ctx: &Context, plan: &RoutePlan, roots: &[WireId]) -> Vec<WireId> {
    let chipdb = ctx.chipdb();
    let wires: FxHashSet<WireId> = std::iter::once(plan.source_wire)
        .chain(roots.iter().copied())
        .chain(
            plan.sink_routes
                .iter()
                .flat_map(|route| route.pips.iter().map(|&pip| chipdb.pip_dst_wire(pip))),
        )
        .collect();
    for &wire in &wires {
        assert_eq!(
            chipdb.canonical_wire(wire),
            wire,
            "net {:?} plans {wire:?}, which is not the canonical wire of its node",
            plan.net
        );
    }
    wires.into_iter().collect()
}

struct NetPlan {
    plan: RoutePlan,
    constant_roots: Vec<WireId>,
    wires: Vec<WireId>,
}

/// The pass whose searches read the costs: the initial pass searches before
/// any usage exists, every later one under costs fixed by `advance_costs`.
#[derive(Clone, Copy)]
enum Pass {
    Initial,
    Negotiating {
        iteration: usize,
        uncongested_wire_cost: f64,
    },
}

struct Negotiation {
    state: NRouteState,
    plans: FxHashMap<NetId, NetPlan>,
    max_pip_cost: DelayT,
    pass: Pass,
    /// Overused wires when the costs last advanced.
    last_overused: Option<usize>,
}

fn max_uncongested_wire_cost(state: &NegotiationState) -> f64 {
    let history = state.wire_history.values().copied().fold(0.0, f64::max);
    let hint = state
        .external_hints()
        .iter()
        .fold(0.0, |max: f64, (wire, &hint)| {
            assert!(
                hint.is_finite() && hint >= 0.0,
                "external hint {hint} on {wire:?} breaks the edge cost bound; set hints through set_external_hint"
            );
            max.max(hint)
        });
    state.cfg.base_cost + history * state.cfg.history_cost_multiplier + hint
}

fn cost_range(iteration: usize, max_pip_cost: f64, uncongested_wire_cost: f64) -> RouterError {
    RouterError::CostRange {
        iteration,
        max_pip_cost,
        wire_cost_scale: NROUTE_COST_SCALE,
        uncongested_wire_cost,
        edge_cost_limit: EDGE_COST_LIMIT,
    }
}

/// The largest [`arc_cost`] on the device, 0 if it has no pips.
fn unweighted_max_pip_cost(ctx: &Context) -> DelayT {
    let delays = ctx.class_max_delays().iter();
    delays.max().map_or(0, |&delay| pip_cost(delay))
}

/// The weighted largest pip cost, or the error that rejects a run whose
/// initial pass would price an edge above `EDGE_COST_LIMIT`, naming the
/// criticality cap that would fit.
fn checked_max_pip_cost(
    state: &NegotiationState,
    unweighted_max_pip_cost: DelayT,
    timing: &Option<TimingDriven>,
) -> Result<DelayT, RouterError> {
    let uncongested_wire_cost = max_uncongested_wire_cost(state);
    let weighted = max_delay_weight(timing).weighted(unweighted_max_pip_cost);
    let Some(scaled_wire_cost) = checked_scaled_wire_cost(uncongested_wire_cost) else {
        return Err(cost_range(0, weighted, uncongested_wire_cost));
    };
    let pip_cost_room = EDGE_COST_LIMIT.saturating_sub(scaled_wire_cost);
    if let Some(max_pip_cost) = delay_of(weighted).filter(|&cost| cost <= pip_cost_room) {
        return Ok(max_pip_cost);
    }
    match timing {
        Some(timing) if unweighted_max_pip_cost <= pip_cost_room => {
            Err(RouterError::CriticalityRange {
                max_criticality: timing.cfg.max_criticality,
                weighted_max_pip_cost: weighted,
                pip_cost_room,
                max_allowed: max_allowed_criticality(unweighted_max_pip_cost, pip_cost_room),
            })
        }
        _ => Err(cost_range(0, weighted, uncongested_wire_cost)),
    }
}

impl Negotiation {
    /// Counts `plan`'s usage. In a negotiating pass, fails without counting it
    /// once a node's new usage prices an edge above `EDGE_COST_LIMIT` for the
    /// searches after it.
    fn insert(&mut self, ctx: &Context, plan: RoutePlan) -> Result<(), RouterError> {
        let constant_roots = constant_roots(ctx, &plan);
        let wires = plan_wires(ctx, &plan, &constant_roots);
        self.state.add_wire_usage(&wires);
        if let Pass::Negotiating {
            iteration,
            uncongested_wire_cost,
        } = self.pass
        {
            let usage = wires
                .iter()
                .map(|wire| self.state.wire_usage[wire])
                .max()
                .unwrap_or(0);
            if !self.edge_cost_fits(usage, uncongested_wire_cost) {
                self.state.remove_wire_usage(&wires);
                return Err(RouterError::UsageRange {
                    iteration,
                    net: ctx.name_of(ctx.net(plan.net).name_id()).to_owned(),
                    usage,
                    present_cost: self.state.present_cost,
                    edge_cost_limit: EDGE_COST_LIMIT,
                });
            }
        }
        self.plans.insert(
            plan.net,
            NetPlan {
                plan,
                constant_roots,
                wires,
            },
        );
        Ok(())
    }

    fn withdraw(&mut self, net: NetId) -> NetPlan {
        let planned = self
            .plans
            .remove(&net)
            .expect("only planned nets are withdrawn");
        self.state.remove_wire_usage(&planned.wires);
        planned
    }

    fn reinstate(&mut self, planned: NetPlan) {
        self.state.add_wire_usage(&planned.wires);
        self.plans.insert(planned.plan.net, planned);
    }

    fn offer_live(&self, ctx: &Context, iteration: usize) -> Result<(), RouterError> {
        ctx.live_cancelled()?;
        if !ctx.live_wanted() {
            return Ok(());
        }
        let chipdb = ctx.chipdb();
        let nets: Vec<PlannedNet> = self
            .planned_nets()
            .into_iter()
            .map(|net| {
                let planned = &self.plans[&net];
                let pips = planned.plan.sink_routes.iter().flat_map(|route| {
                    route
                        .pips
                        .iter()
                        .map(|&pip| (chipdb.pip_dst_wire(pip), Some(pip)))
                });
                let wires: FxHashMap<WireId, Option<PipId>> =
                    std::iter::once((planned.plan.source_wire, None))
                        .chain(planned.constant_roots.iter().map(|&root| (root, None)))
                        .chain(pips)
                        .collect();
                (net, wires.into_iter().collect())
            })
            .collect();
        ctx.publish_live(LiveProgress {
            phase: "route",
            iteration: Some(iteration),
            overused: Some(self.overused_wires()),
            routing: LiveRouting::Planned(&nets),
        });
        Ok(())
    }

    fn overused_wires(&self) -> usize {
        self.state.count_congested_wires()
    }

    fn overused_nets(&self) -> Vec<NetId> {
        let mut nets: Vec<NetId> = self
            .plans
            .iter()
            .filter(|(_, planned)| {
                planned
                    .wires
                    .iter()
                    .any(|wire| self.state.wire_usage[wire] > 1)
            })
            .map(|(&net, _)| net)
            .collect();
        nets.sort_unstable();
        nets
    }

    /// Of `overused`, the nets that give up their overused wires: all but the `protected` ones
    /// that share such a wire with no other protected net.
    fn yielding(&self, overused: Vec<NetId>, protected: &FxHashSet<NetId>) -> Vec<NetId> {
        let usage = &self.state.wire_usage;
        let overused_wires = |net: &NetId| {
            let wires = self.plans[net].wires.iter().copied();
            wires.filter(|wire| usage[wire] > 1)
        };
        let mut protected_users: FxHashMap<WireId, u32> = FxHashMap::default();
        for wire in overused
            .iter()
            .filter(|net| protected.contains(net))
            .flat_map(overused_wires)
        {
            *protected_users.entry(wire).or_default() += 1;
        }
        overused
            .into_iter()
            .filter(|net| {
                !protected.contains(net)
                    || overused_wires(net).any(|wire| protected_users[&wire] > 1)
            })
            .collect()
    }

    fn planned_nets(&self) -> Vec<NetId> {
        let mut nets: Vec<NetId> = self.plans.keys().copied().collect();
        nets.sort_unstable();
        nets
    }

    fn max_usage(&self) -> u32 {
        self.state.wire_usage.values().copied().max().unwrap_or(0)
    }

    /// Whether the largest A* edge cost onto a node of `usage`, in the
    /// arithmetic of `NRouteCostModel`, stays within `EDGE_COST_LIMIT`.
    fn edge_cost_fits(&self, usage: u32, uncongested_wire_cost: f64) -> bool {
        let state = &self.state;
        let wire_cost = uncongested_wire_cost
            + f64::from(usage) * state.present_cost * state.cfg.present_cost_multiplier;
        checked_scaled_wire_cost(wire_cost).is_some_and(|scaled| {
            i64::from(self.max_pip_cost) + i64::from(scaled) <= i64::from(EDGE_COST_LIMIT)
        })
    }

    fn present_cost_ceiling(&self, uncongested_wire_cost: f64) -> f64 {
        let wire_cost_limit =
            (f64::from(EDGE_COST_LIMIT) - f64::from(self.max_pip_cost)) / NROUTE_COST_SCALE;
        (wire_cost_limit - uncongested_wire_cost)
            / (f64::from(self.max_usage() + 1) * self.state.cfg.present_cost_multiplier)
    }

    /// Negotiate afresh, with the history that earlier passes left.
    fn restart_costs(&mut self) {
        self.state.present_cost = self.state.cfg.initial_present_cost;
        self.last_overused = None;
    }

    /// Raise the costs for the next pass. After a pass that left as many wires
    /// overused, the present cost holds for one pass, so that history alone
    /// makes a contested wire dearer than a detour over held ones. Usage from before
    /// the first pass was not negotiated, so that pass cannot stall.
    fn advance_costs(&mut self, iteration: usize) -> Result<(), RouterError> {
        self.state.update_history();
        let uncongested_wire_cost = max_uncongested_wire_cost(&self.state);
        let overused = self.overused_wires();
        let stalled = self.last_overused.is_some_and(|last| overused >= last);
        self.last_overused = (iteration > 1 && !stalled).then_some(overused);
        let growth = match stalled {
            true => 1.0,
            false => self.state.cfg.present_cost_growth,
        };
        self.state.present_cost = (self.state.present_cost * growth)
            .min(self.present_cost_ceiling(uncongested_wire_cost));
        self.pass = Pass::Negotiating {
            iteration,
            uncongested_wire_cost,
        };
        match self.state.present_cost >= 0.0
            && self.edge_cost_fits(self.max_usage(), uncongested_wire_cost)
        {
            true => Ok(()),
            false => Err(cost_range(
                iteration,
                f64::from(self.max_pip_cost),
                uncongested_wire_cost,
            )),
        }
    }

    fn commit(self, ctx: &mut Context) -> Result<(), RouterError> {
        let mut plans: Vec<NetPlan> = self.plans.into_values().collect();
        plans.sort_unstable_by_key(|planned| planned.plan.net);
        for NetPlan { plan, .. } in plans {
            apply_route_plan(ctx, &plan).map_err(|error| commit_error(ctx, plan.net, error))?;
        }
        Ok(())
    }
}

/// Doublings after which a margin covers any device.
const MAX_MARGIN_DOUBLINGS: u32 = 20;

/// Bounding-box margin of each net. A net's margin grows by 1, 2, 4 and so on
/// tiles, once on every `period`-th pass that ends with the net on an overused wire.
pub struct NetMargins {
    base: i32,
    period: NonZeroU32,
    overused_passes: FxHashMap<NetId, u32>,
}

impl NetMargins {
    pub fn new(base: i32, period: NonZeroU32) -> Self {
        Self {
            base,
            period,
            overused_passes: FxHashMap::default(),
        }
    }

    pub fn of(&self, net: NetId) -> i32 {
        let passes = self.overused_passes.get(&net).copied().unwrap_or(0);
        let doublings = (passes / self.period).min(MAX_MARGIN_DOUBLINGS);
        self.base + (1 << doublings) - 1
    }

    /// Count one more overused pass for each of `nets` and return those whose margin grew.
    pub fn record_overused(&mut self, nets: &[NetId]) -> Vec<NetId> {
        nets.iter()
            .copied()
            .filter(|&net| {
                let passes = self.overused_passes.entry(net).or_default();
                *passes += 1;
                passes.is_multiple_of(self.period.get())
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
struct SinkPin {
    user: u32,
    wire: WireId,
    timed: bool,
}

fn sink_pins(
    ctx: &Context,
    session: &StaSession,
    net: NetId,
) -> Result<Vec<SinkPin>, StaSessionError> {
    let mut pins = Vec::new();
    for (user, pin) in ctx.design.net(net).users().iter().enumerate() {
        if !pin.is_valid() {
            continue;
        }
        let Ok(wire) = ctx.cell_pin_wire(*pin) else {
            continue;
        };
        let user = u32::try_from(user).expect("net user index fits in u32");
        let timed = match session.connection_delay(NetSink { net, user }) {
            Ok(_) => true,
            Err(
                StaSessionError::IdealClockSink(_)
                | StaSessionError::UnclockedClockSink(_)
                | StaSessionError::UntimedSink { .. },
            ) => false,
            Err(error) => return Err(error),
        };
        pins.push(SinkPin { user, wire, timed });
    }
    Ok(pins)
}

pub(super) fn plan_parents(ctx: &Context, plan: &RoutePlan) -> FxHashMap<WireId, PipId> {
    let chipdb = ctx.chipdb();
    plan.sink_routes
        .iter()
        .flat_map(|route| &route.pips)
        .map(|&pip| (chipdb.pip_dst_wire(pip), pip))
        .collect()
}

/// Whether the path from `sink` up through `parents` crosses a wire that
/// more than one net uses: the arcs upstream nextpnr router2 rips up.
pub(super) fn walks_overused_wire(
    ctx: &Context,
    state: &NegotiationState,
    parents: &FxHashMap<WireId, PipId>,
    sink: WireId,
) -> bool {
    let overused = |wire: WireId| state.wire_usage.get(&wire).is_some_and(|&usage| usage > 1);
    let mut cursor = sink;
    for _ in 0..=parents.len() {
        if overused(cursor) {
            return true;
        }
        match tree_parent(ctx, parents, cursor) {
            Some(pip) => cursor = ctx.chipdb().pip_src_wire(pip),
            None => return false,
        }
    }
    panic!("the route tree toward {sink:?} holds a cycle")
}

pub(super) fn tree_parent(
    ctx: &Context,
    parents: &FxHashMap<WireId, PipId>,
    wire: WireId,
) -> Option<PipId> {
    if let Some(&pip) = parents.get(&wire) {
        return Some(pip);
    }
    let mut found = None;
    ctx.chipdb().node_wires_cb(wire, |peer| {
        if found.is_none() {
            found = parents.get(&peer).copied();
        }
    });
    found
}

fn plan_delay(
    ctx: &Context,
    model: &InterconnectModel,
    plan: &RoutePlan,
    parents: &FxHashMap<WireId, PipId>,
    sink_wire: WireId,
) -> Result<DelayBounds, InterconnectError> {
    let chipdb = ctx.chipdb();
    let source_node = chipdb.node_id(plan.source_wire);
    let at_source = |wire: WireId| {
        wire == plan.source_wire || (source_node.is_some() && chipdb.node_id(wire) == source_node)
    };
    let mut delay = DelayBounds::ZERO;
    let mut wire = sink_wire;
    for _ in 0..=parents.len() {
        if at_source(wire) {
            return Ok(delay);
        }
        let pip = tree_parent(ctx, parents, wire).expect("a plan leads every sink to its source");
        delay = delay
            + model
                .pip_delay(chipdb, pip)
                .ok_or(InterconnectError::ClasslessPip { pip })?;
        wire = chipdb.pip_src_wire(pip);
    }
    panic!("the parent chain of a plan has no cycle");
}

struct TimingDriven {
    cfg: TimingDrivenCfg,
    model: InterconnectModel,
    session: StaSession,
    /// Setup with every connection at the least delay its placement allows.
    setup_bound: SlackSummary,
    pins: FxHashMap<NetId, Vec<SinkPin>>,
    routed: FxHashSet<NetId>,
}

impl TimingDriven {
    fn build(ctx: &Context, cfg: TimingDrivenCfg, nets: &[NetId]) -> Result<Self, RouterError> {
        if !(0.0..1.0).contains(&cfg.max_criticality) {
            return Err(RouterError::CriticalityCap(cfg.max_criticality));
        }
        if !(cfg.criticality_exponent > 0.0 && cfg.criticality_exponent.is_finite()) {
            return Err(RouterError::CriticalityExponent(cfg.criticality_exponent));
        }
        let model = InterconnectModel::new(ctx, cfg.classless_pips, PlacedEstimate::ExactSearch)
            .map_err(StaSessionError::from)?;
        let session = StaSession::build(ctx, model.clone(), InterconnectStage::Placed)?
            .with_clock_skew(ctx)?;
        let clocks = &session.sta().session().state().constraints.clocks;
        if clocks.is_empty() {
            return Err(RouterError::NoClock);
        }
        let pins = nets
            .iter()
            .map(|&net| Ok((net, sink_pins(ctx, &session, net)?)))
            .collect::<Result<_, StaSessionError>>()?;
        Ok(Self {
            cfg,
            model,
            setup_bound: session.setup_summary(),
            session,
            pins,
            routed: FxHashSet::default(),
        })
    }

    fn weights(&self, net: NetId, norm: CritNorm) -> Result<SinkWeights, RouterError> {
        let mut weights = FxHashMap::default();
        for pin in &self.pins[&net] {
            let criticality = self.session.normalised_criticality(
                NetSink {
                    net,
                    user: pin.user,
                },
                norm,
            )?;
            let weight = match criticality {
                None => DelayWeight::UNIT,
                Some(crit) => DelayWeight::of_criticality(
                    crit.powf(self.cfg.criticality_exponent)
                        .min(self.cfg.max_criticality),
                ),
            };
            weights.insert(pin.wire, weight);
        }
        Ok(SinkWeights::Timed(weights))
    }

    fn refresh(
        &mut self,
        ctx: &Context,
        plans: &FxHashMap<NetId, NetPlan>,
        nets: &[NetId],
    ) -> Result<Duration, RouterError> {
        let start = Instant::now();
        let mut delays = Vec::new();
        for &net in nets {
            let plan = &plans[&net].plan;
            let parents = tree_parents(ctx, net, &plan.sink_routes);
            for pin in self.pins[&net].iter().filter(|pin| pin.timed) {
                let delay = plan_delay(ctx, &self.model, plan, &parents, pin.wire)
                    .map_err(StaSessionError::from)?;
                delays.push((
                    NetSink {
                        net,
                        user: pin.user,
                    },
                    delay,
                ));
            }
        }
        self.session.set_connection_delays(&delays)?;
        self.routed.extend(nets);
        Ok(start.elapsed())
    }
}

fn max_delay_weight(timing: &Option<TimingDriven>) -> DelayWeight {
    match timing {
        None => DelayWeight::UNIT,
        Some(timing) => DelayWeight::of_criticality(timing.cfg.max_criticality),
    }
}

fn sink_weights(timing: &Option<TimingDriven>, net: NetId) -> Result<SinkWeights, RouterError> {
    match timing {
        None => Ok(SinkWeights::Uniform),
        Some(timing) => timing.weights(net, timing.cfg.norm),
    }
}

/// One negotiation pass: how many nets it replanned and how many of their
/// connections it routed anew, how many nets had their box margin grown
/// first, how many sinks search the whole device once it ends, how many
/// routing nodes stayed overused, and how long pushing its routed delays into the
/// STA took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IterationRecord {
    pub replanned_nets: usize,
    pub rerouted_connections: usize,
    pub widened_nets: usize,
    pub device_sinks: usize,
    pub overused_wires: usize,
    pub timing_refresh: Option<Duration>,
}

/// Where the connection delays of a net in a [`RoutedTiming`] session come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelaySource {
    Estimated,
    Routed,
}

/// The STA session of a timing-driven run: nets this run routed carry their
/// routed delays, every other net keeps its placed estimate.
#[derive(Debug)]
pub struct RoutedTiming {
    session: StaSession,
    routed: FxHashSet<NetId>,
}

impl RoutedTiming {
    pub fn session(&self) -> &StaSession {
        &self.session
    }

    pub fn delay_source(&self, net: NetId) -> Result<DelaySource, StaSessionError> {
        self.session.net_sinks(net)?;
        Ok(match self.routed.contains(&net) {
            true => DelaySource::Routed,
            false => DelaySource::Estimated,
        })
    }
}

/// What a converged nRoute run did, pass by pass; the first record is the
/// initial pass. A timing-driven run also returns its STA session.
#[derive(Debug)]
pub struct NRouteReport {
    pub iterations: Vec<IterationRecord>,
    pub timing: Option<RoutedTiming>,
    /// The repair after convergence; `None` when timing is off, when the
    /// negotiated routing already met setup and hold, or on a fabric with
    /// NextCycle wires, whose registers this session does not cut.
    pub repair: Option<TimingRepair>,
}

/// The source wire of each of `nets` with a driver. Fails before any search when another net
/// holds a source wire, since that net's plan could never commit.
fn net_sources(ctx: &Context, nets: &[NetId]) -> Result<Vec<(NetId, WireId)>, RouterError> {
    let mut sources = Vec::with_capacity(nets.len());
    for &net in nets {
        let Some(source) = resolve_source_wire(ctx, net)? else {
            continue;
        };
        if let Some((owner, _)) = ctx.wire_binding(source).filter(|&(owner, _)| owner != net) {
            let name = |net: NetId| ctx.name_of(ctx.net(net).name_id()).to_owned();
            return Err(RouterError::SourceWireTaken {
                net: name(net),
                wire: ctx.chipdb().wire_name(source).to_owned(),
                owner: name(owner),
            });
        }
        sources.push((net, source));
    }
    Ok(sources)
}

pub struct NRoute;

impl NRoute {
    /// [`Router::route_nets`](super::Router::route_nets) that reports each pass.
    pub fn route_nets_report(
        &self,
        ctx: &mut Context,
        cfg: &NRouteCfg,
        nets: &[NetId],
    ) -> Result<NRouteReport, RouterError> {
        RouteScope::new(ctx, nets)?
            .attempt(ctx, |ctx, scope| self.negotiate(ctx, cfg, scope.nets()))
    }

    /// Route the unrouted sinks of `nets` to convergence, growing each net
    /// from the wires it already holds, bind them, and report each pass.
    fn negotiate(
        &self,
        ctx: &mut Context,
        cfg: &NRouteCfg,
        nets: &[NetId],
    ) -> Result<NRouteReport, RouterError> {
        let sources = net_sources(ctx, nets)?;
        let routed: Vec<NetId> = sources.iter().map(|&(net, _)| net).collect();
        let mut timing = cfg
            .timing
            .map(|timing_cfg| TimingDriven::build(ctx, timing_cfg, &routed))
            .transpose()?;
        ctx.chipdb().routing_graph();
        ctx.searched_delays().release_arenas();
        let state = NegotiationState::new(cfg.negotiation.clone());
        let max_pip_cost = checked_max_pip_cost(&state, unweighted_max_pip_cost(ctx), &timing)?;
        let mut negotiation = Negotiation {
            state,
            plans: FxHashMap::default(),
            max_pip_cost,
            pass: Pass::Initial,
            last_overused: None,
        };

        let weights = routed
            .iter()
            .map(|&net| sink_weights(&timing, net))
            .collect::<Result<Vec<_>, _>>()?;
        #[cfg(feature = "router-profile")]
        profile::begin_iteration(0, &negotiation.state);
        let attempts: Vec<(NetId, Result<InitialPlan, RouterError>)> = sources
            .par_iter()
            .zip(&weights)
            .map(|(&(net, source), weights)| {
                let mut costs_to_go = NetTables::default();
                let plan = compute_route_nroute(
                    ctx,
                    RoutePlan {
                        net,
                        source_wire: source,
                        sink_routes: Vec::new(),
                    },
                    RivalCosts::new(&negotiation.state),
                    cfg.bb_margin,
                    weights,
                    SinkOrder::Nearest,
                    &mut costs_to_go,
                );
                (net, plan.map(|plan| (plan, costs_to_go)))
            })
            .collect();
        let lowest_failed = attempts
            .iter()
            .filter(|(_, attempt)| attempt.is_err())
            .map(|&(net, _)| net)
            .min();
        let initial: Vec<InitialPlan> = attempts
            .into_iter()
            .filter(|&(net, ref attempt)| attempt.is_ok() || Some(net) == lowest_failed)
            .map(|(_, attempt)| attempt)
            .collect::<Result<_, RouterError>>()?;
        let mut costs_to_go: FxHashMap<NetId, NetTables> = FxHashMap::default();
        for (plan, net_costs_to_go) in initial {
            costs_to_go.insert(plan.net, net_costs_to_go);
            negotiation.insert(ctx, plan)?;
        }
        negotiation.offer_live(ctx, 0)?;
        #[cfg(feature = "router-profile")]
        profile::end_pass_footprint(ctx, 0, &costs_to_go);
        let timing_refresh = timing
            .as_mut()
            .map(|timing| timing.refresh(ctx, &negotiation.plans, &routed))
            .transpose()?;
        let mut iterations = vec![IterationRecord {
            replanned_nets: sources.len(),
            rerouted_connections: negotiation
                .plans
                .values()
                .map(|planned| planned.plan.sink_routes.len())
                .sum(),
            widened_nets: 0,
            device_sinks: device_sinks(&costs_to_go),
            overused_wires: negotiation.overused_wires(),
            timing_refresh,
        }];

        let mut margins = NetMargins::new(cfg.bb_margin, cfg.bb_growth_period);
        for iteration in 1..=cfg.max_iterations {
            if negotiation.overused_wires() == 0 {
                break;
            }
            negotiation.advance_costs(iteration)?;
            let widened = margins.record_overused(&negotiation.overused_nets());
            for &net in &widened {
                let table_box = table_box(ctx, net, margins.of(net));
                costs_to_go
                    .get_mut(&net)
                    .expect("every overused net was planned in the first pass")
                    .sinks
                    .retain(|_, sink| match sink {
                        SinkCostToGo::NetBox(cost_to_go) => *cost_to_go.bbox() == table_box,
                        SinkCostToGo::Device(_) | SinkCostToGo::ConstantDevice => true,
                    });
            }
            #[cfg(feature = "router-profile")]
            profile::scan_overused_connections(
                ctx,
                iteration,
                &negotiation.state,
                negotiation.plans.values().map(|planned| &planned.plan),
            );
            #[cfg(feature = "router-profile")]
            profile::begin_iteration(iteration, &negotiation.state);
            let responses = BetterResponses {
                ctx,
                margins: &margins,
                iteration,
            };
            let mut replanned = Vec::new();
            let nets = negotiation.planned_nets();
            let rerouted_connections = responses.run(
                &mut negotiation,
                &mut costs_to_go,
                nets,
                |negotiation, net| {
                    let weights = sink_weights(&timing, net)?;
                    let plan = &negotiation.plans[&net].plan;
                    Ok(
                        match cfg.rip_up.net(ctx, &negotiation.state, plan, &weights) {
                            NetRipUp::Keep => None,
                            NetRipUp::Reroute { kept } => Some(Reroute {
                                kept,
                                order: weights.sink_order(),
                                weights,
                            }),
                        },
                    )
                },
                |held| replanned.push(held.plan.net),
            )?;
            let timing_refresh = timing
                .as_mut()
                .map(|timing| timing.refresh(ctx, &negotiation.plans, &replanned))
                .transpose()?;
            #[cfg(feature = "router-profile")]
            profile::end_pass_footprint(ctx, iteration, &costs_to_go);
            let record = IterationRecord {
                replanned_nets: replanned.len(),
                rerouted_connections,
                widened_nets: widened.len(),
                device_sinks: device_sinks(&costs_to_go),
                overused_wires: negotiation.overused_wires(),
                timing_refresh,
            };
            if cfg.verbose {
                eprintln!(
                    "nRoute iteration {iteration}: {record:?} present_cost={:.3}",
                    negotiation.state.present_cost
                );
            }
            iterations.push(record);
        }

        #[cfg(feature = "router-profile")]
        profile::end_routing();
        let overused = negotiation.overused_wires();
        if overused != 0 {
            return Err(RouterError::Congestion(
                cfg.max_iterations,
                Congested::OverusedNodes(overused),
            ));
        }
        let repair = match &mut timing {
            Some(timing) if !ctx.chipdb().has_next_cycle_wires() => repair::repair_timing(
                ctx,
                cfg,
                &margins,
                &mut negotiation,
                timing,
                &mut costs_to_go,
            )?,
            _ => None,
        };
        negotiation.commit(ctx)?;
        Ok(NRouteReport {
            iterations,
            repair,
            timing: timing.map(|timing| RoutedTiming {
                session: timing.session,
                routed: timing.routed,
            }),
        })
    }
}

impl super::Router for NRoute {
    type Config = NRouteCfg;

    fn route_scope(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        scope: &RouteScope,
    ) -> Result<(), RouterError> {
        self.negotiate(ctx, cfg, scope.nets()).map(|_| ())
    }
}

#[cfg(all(test, feature = "test-utils"))]
mod tests {
    use super::*;
    use crate::chipdb::testutil::make_test_chipdb;
    use rstest::rstest;

    const LIMIT_USAGE: u32 = 10;
    const UNCONGESTED_WIRE_COST: f64 = 1.0;
    const NEGOTIATING: Pass = Pass::Negotiating {
        iteration: 1,
        uncongested_wire_cost: UNCONGESTED_WIRE_COST,
    };

    #[rstest]
    #[case::weighted_pip_cost_past_delay_t(|| DelayWeight::of_criticality(0.9999999999).scale_cost(1210))]
    #[case::scaled_wire_cost_past_delay_t(|| scaled_wire_cost(1e8))]
    #[case::scaled_wire_cost_of_nan(|| scaled_wire_cost(f64::NAN))]
    #[should_panic(expected = "outside DelayT")]
    fn a_search_cost_outside_delay_t_panics(#[case] cost: fn() -> DelayT) {
        cost();
    }

    #[rstest]
    #[case::initial_pass_past_the_limit(Pass::Initial, LIMIT_USAGE, true)]
    #[case::negotiating_up_to_the_limit(NEGOTIATING, LIMIT_USAGE - 1, true)]
    #[case::negotiating_past_the_limit(NEGOTIATING, LIMIT_USAGE, false)]
    fn insert_rejects_a_usage_that_prices_an_edge_past_the_limit(
        #[case] pass: Pass,
        #[case] prior_usage: u32,
        #[case] accepted: bool,
    ) {
        let mut ctx = Context::new(make_test_chipdb());
        let name = ctx.id("net");
        let net = ctx.design.add_net(name);
        let chipdb = ctx.chipdb();
        let pip = chipdb.pips().next().expect("the test chipdb has a pip");
        let (source_wire, sink_wire) = (chipdb.pip_src_wire(pip), chipdb.pip_dst_wire(pip));
        let mut state = NegotiationState::new(NegotiationCfg::default());
        state.wire_usage.insert(sink_wire, prior_usage);
        let limit_wire_cost = UNCONGESTED_WIRE_COST
            + f64::from(LIMIT_USAGE) * state.present_cost * state.cfg.present_cost_multiplier;
        let mut negotiation = Negotiation {
            state,
            plans: FxHashMap::default(),
            max_pip_cost: EDGE_COST_LIMIT - scaled_wire_cost(limit_wire_cost),
            pass,
            last_overused: None,
        };
        let plan = RoutePlan {
            net,
            source_wire,
            sink_routes: vec![SinkRoute {
                sink_wire,
                pips: vec![pip],
            }],
        };
        match negotiation.insert(&ctx, plan) {
            Ok(()) => assert!(accepted, "prior usage {prior_usage} was accepted"),
            Err(RouterError::UsageRange { usage, .. }) => {
                assert!(!accepted, "prior usage {prior_usage} was rejected");
                assert_eq!(usage, LIMIT_USAGE + 1);
            }
            Err(other) => panic!("prior usage {prior_usage} gave {other:?}"),
        }
    }

    #[rstest]
    #[case::every_pass_gains(&[5, 4, 3], &[true, true, true])]
    #[case::the_first_pass_cannot_stall(&[5, 6, 5], &[true, true, true])]
    #[case::one_stalled_pass(&[5, 5, 5, 4], &[true, true, false, true])]
    #[case::a_lasting_stall_grows_every_second_pass(&[5, 5, 5, 5, 6, 7], &[true, true, false, true, false, true])]
    fn the_present_cost_holds_for_one_pass_after_a_stall(
        #[case] overused: &[u32],
        #[case] grows: &[bool],
    ) {
        let cfg = NegotiationCfg::default();
        let growth = cfg.present_cost_growth;
        let mut negotiation = Negotiation {
            state: NegotiationState::new(cfg),
            plans: FxHashMap::default(),
            max_pip_cost: 0,
            pass: Pass::Initial,
            last_overused: None,
        };
        let grown: Vec<bool> = overused
            .iter()
            .enumerate()
            .map(|(iteration, &wires)| {
                negotiation.state.wire_usage = (0..wires)
                    .map(|wire| (WireId::new(0, i32::try_from(wire).unwrap()), 2))
                    .collect();
                let before = negotiation.state.present_cost;
                negotiation.advance_costs(iteration + 1).unwrap();
                let after = negotiation.state.present_cost;
                assert!(after == before || after == before * growth);
                after > before
            })
            .collect();
        assert_eq!(grown, grows);
    }

    #[rstest]
    #[case::uncritical(0.0, 0)]
    #[case::half(0.5, 1_000)]
    #[case::three_quarters(0.75, 3_000)]
    fn joining_the_tree_costs_its_delay_by_criticality(
        #[case] criticality: f64,
        #[case] cost: PathCost,
    ) {
        let wire = WireId::new(0, 0);
        let state = NegotiationState::new(NegotiationCfg::default());
        let growth = TreeGrowth::DelayFromSource(FxHashMap::from_iter([(wire, 1_000)]));
        let bbox = BoundingBox {
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
        };
        let model = NRouteCostModel {
            rivals: RivalCosts::new(&state),
            net_idx: NetId::from_raw(0),
            bbox: &bbox,
            weight: DelayWeight::of_criticality(criticality),
            growth: &growth,
        };
        assert_eq!(model.source_cost(wire), cost);
    }
}
