//! The edge costs of an nRoute search: the delay of each pip under the weight of its sink, and
//! the congestion of each wire as the rivals of the net leave it.

use rustc_hash::{FxHashMap, FxHashSet};

use super::config::PRIORITY_CRITICALITY;
use super::cost_to_go::FloorPenalty;
use super::NRouteState;
use crate::chipdb::{PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use crate::router::negotiation::NegotiationCfg;
use crate::router::search::astar::{arc_cost, default_pip_cost, PathCost, PathCostModel};

pub(super) const NROUTE_COST_SCALE: f64 = 100.0;

pub(super) const EDGE_COST_LIMIT: DelayT = DelayT::MAX;

/// The delay weight of a search stays below this factor times the weight its
/// cost-to-go was settled under.
pub(super) const MAX_WEIGHT_GAP: f64 = 2.0;

/// The largest weight a cost-to-go is settled under, which keeps path distances
/// within `DelayT`. Heavier searches still read a lower bound.
pub(super) const MAX_COST_TO_GO_WEIGHT: DelayWeight = DelayWeight(128.0);

/// Factor k = 1 / (1 - c) >= 1 on the delay term of one sink's edge cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayWeight(pub(super) f64);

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
    pub(super) fn bounds(self, weight: Self) -> bool {
        let weight = weight.0.min(MAX_COST_TO_GO_WEIGHT.0);
        self.0 <= weight && weight < self.0 * MAX_WEIGHT_GAP
    }

    /// The largest power of sqrt([`MAX_WEIGHT_GAP`]) that is at most this
    /// weight and [`MAX_COST_TO_GO_WEIGHT`].
    pub(super) fn rounded_down(self) -> Self {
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
    pub(super) fn of_shared_delay(self) -> f64 {
        self.0 - 1.0
    }

    pub(super) fn weighted(self, cost: DelayT) -> f64 {
        (f64::from(cost) * self.0).ceil()
    }

    #[inline]
    pub(super) fn scale_cost(self, cost: DelayT) -> DelayT {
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

pub(super) fn delay_of(value: f64) -> Option<DelayT> {
    let truncated = value.trunc();
    (f64::from(DelayT::MIN)..=f64::from(DelayT::MAX))
        .contains(&truncated)
        .then_some(truncated as DelayT)
}

pub(super) enum SinkWeights {
    Uniform,
    Timed(FxHashMap<WireId, DelayWeight>),
}

impl SinkWeights {
    pub(super) fn of(&self, sink_wire: WireId) -> DelayWeight {
        match self {
            Self::Uniform => DelayWeight::UNIT,
            Self::Timed(weights) => weights[&sink_wire],
        }
    }

    pub(super) fn is_critical(&self, sink_wire: WireId) -> bool {
        self.of(sink_wire).0 >= DelayWeight::of_criticality(PRIORITY_CRITICALITY).0
    }

    /// How a net with these weights grows while it negotiates.
    pub(super) fn sink_order(&self) -> SinkOrder {
        let critical = match self {
            Self::Uniform => false,
            Self::Timed(weights) => weights.keys().any(|&sink| self.is_critical(sink)),
        };
        match critical {
            true => SinkOrder::Criticality,
            false => SinkOrder::Nearest,
        }
    }
}

/// How a replanned net grows: which sink routes first and what leaving its tree costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SinkOrder {
    /// Sinks by rising distance from the source, joining the nearest wire of the tree.
    Nearest,
    /// Sinks by falling delay weight, joining where the path from the source is fastest.
    Criticality,
}

/// The wire costs one net negotiates against: every usage but its own.
#[derive(Clone, Copy)]
pub(super) struct RivalCosts<'a> {
    pub(super) state: &'a NRouteState,
    /// The wires `state` still counts the net on.
    pub(super) own: Option<&'a FxHashSet<WireId>>,
}

impl<'a> RivalCosts<'a> {
    /// For a net whose usage is withdrawn from `state`.
    pub(super) fn new(state: &'a NRouteState) -> Self {
        Self { state, own: None }
    }

    /// For a net `state` counts once on each of `own`.
    pub(super) fn without(state: &'a NRouteState, own: &'a FxHashSet<WireId>) -> Self {
        Self {
            state,
            own: Some(own),
        }
    }

    pub(super) fn wire_cost(&self, wire: WireId) -> f64 {
        match self.own {
            Some(own) if own.contains(&wire) => self
                .state
                .wire_cost_at(wire, self.state.wire_usage[&wire] - 1),
            Some(_) | None => self.state.wire_cost(wire),
        }
    }
}

pub(super) fn checked_scaled_wire_cost(wire_cost: f64) -> Option<DelayT> {
    delay_of(wire_cost * NROUTE_COST_SCALE)
}

pub(super) fn scaled_wire_cost(wire_cost: f64) -> DelayT {
    checked_scaled_wire_cost(wire_cost).unwrap_or_else(|| {
        panic!(
            "wire cost {wire_cost} scaled by {NROUTE_COST_SCALE} is outside DelayT, past the negotiation range checks"
        )
    })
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

/// What a search pays to leave the net's tree from a wire it already holds.
pub(super) enum TreeGrowth {
    /// Nothing, so a new connection joins the nearest wire.
    Free,
    /// The delay cost from the net's source to that wire, so a critical
    /// connection joins where its whole path is fastest.
    DelayFromSource(FxHashMap<WireId, PathCost>),
}

impl TreeGrowth {
    /// The delay from the source that a connection leaving `wire` pays.
    pub(super) fn delay(&self, wire: WireId) -> PathCost {
        match self {
            Self::Free => 0,
            Self::DelayFromSource(delays) => delays[&wire],
        }
    }

    pub(super) fn extend(&mut self, ctx: &Context, pips: &[PipId]) {
        let Self::DelayFromSource(delays) = self else {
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

/// The edge costs of one search of `net`, whose delay term `weight` scales.
#[derive(Clone, Copy)]
pub(super) struct NRouteCostModel<'a> {
    pub(super) rivals: RivalCosts<'a>,
    pub(super) net: NetId,
    pub(super) bbox: BoundingBox,
    pub(super) weight: DelayWeight,
    pub(super) growth: &'a TreeGrowth,
}

impl PathCostModel for NRouteCostModel<'_> {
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
                .is_some_and(|(owner, _)| owner != self.net)
    }
    fn source_cost(&self, wire: WireId) -> PathCost {
        (self.growth.delay(wire) as f64 * self.weight.of_shared_delay()).ceil() as PathCost
    }
    fn bboxes(&self) -> &[BoundingBox] {
        std::slice::from_ref(&self.bbox)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::negotiation::NegotiationState;
    use rstest::rstest;

    #[rstest]
    #[case::weighted_pip_cost_past_delay_t(|| DelayWeight::of_criticality(0.9999999999).scale_cost(1210))]
    #[case::scaled_wire_cost_past_delay_t(|| scaled_wire_cost(1e8))]
    #[case::scaled_wire_cost_of_nan(|| scaled_wire_cost(f64::NAN))]
    #[should_panic(expected = "outside DelayT")]
    fn a_search_cost_outside_delay_t_panics(#[case] cost: fn() -> DelayT) {
        cost();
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
            net: NetId::from_raw(0),
            bbox,
            weight: DelayWeight::of_criticality(criticality),
            growth: &growth,
        };
        assert_eq!(model.source_cost(wire), cost);
    }
}
