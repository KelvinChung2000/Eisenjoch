//! The plans of an nRoute run and the usage, costs and box margins they negotiate with.

use std::num::NonZeroU32;

use rustc_hash::{FxHashMap, FxHashSet};

use super::costs::{
    checked_scaled_wire_cost, delay_of, DelayWeight, EDGE_COST_LIMIT, NROUTE_COST_SCALE,
};
use super::route_tree::plan_wires;
use super::NRouteState;
use crate::chipdb::{DeviceMap, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::live::{LiveProgress, LiveRouting, PlannedNet};
use crate::netlist::NetId;
use crate::router::negotiation::{NegotiationCfg, NegotiationState};
use crate::router::net::{apply_route_plan, commit_error, constant_roots, RoutePlan};
use crate::router::search::astar::pip_cost;
use crate::router::RouterError;

pub(super) struct NetPlan {
    pub(super) plan: RoutePlan,
    pub(super) constant_roots: Vec<WireId>,
    pub(super) wires: Vec<WireId>,
}

/// The pass whose searches read the costs: the initial pass searches before
/// any usage exists, every later one under costs fixed by `advance_costs`.
#[derive(Clone, Copy)]
pub(super) enum Pass {
    Initial,
    Negotiating {
        iteration: usize,
        uncongested_wire_cost: f64,
    },
}

/// Iterations in which the nets a repair pass or a trial replanned keep their wires.
pub(super) const PROTECTED_ITERATIONS: usize = 8;

/// How a negotiation that may be undone ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Negotiated {
    Legal,
    Rejected,
}

impl Negotiated {
    /// Reject a negotiation that outran its cost range like one that stays overused.
    pub(super) fn rejecting_range_errors(
        outcome: Result<Self, RouterError>,
    ) -> Result<Self, RouterError> {
        match outcome {
            Err(RouterError::UsageRange { .. } | RouterError::CostRange { .. }) => {
                Ok(Self::Rejected)
            }
            settled => settled,
        }
    }
}

pub(super) fn max_uncongested_wire_cost(state: &NegotiationState) -> f64 {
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

/// The largest [`pip_cost`] on the device, 0 if it has no pips.
pub(super) fn unweighted_max_pip_cost(ctx: &Context) -> DelayT {
    let delays = ctx.class_max_delays().iter();
    delays.max().map_or(0, |&delay| pip_cost(delay))
}

/// The largest criticality cap whose delay weight keeps `unweighted_max_pip_cost`
/// within `pip_cost_room`; panics unless the unweighted cost already fits.
pub(super) fn max_allowed_criticality(
    unweighted_max_pip_cost: DelayT,
    pip_cost_room: DelayT,
) -> f64 {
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

pub(super) fn cost_range(
    iteration: usize,
    max_pip_cost: f64,
    uncongested_wire_cost: f64,
) -> RouterError {
    RouterError::CostRange {
        iteration,
        max_pip_cost,
        wire_cost_scale: NROUTE_COST_SCALE,
        uncongested_wire_cost,
        edge_cost_limit: EDGE_COST_LIMIT,
    }
}

pub(super) struct Negotiation {
    pub(super) state: NRouteState,
    pub(super) plans: FxHashMap<NetId, NetPlan>,
    pub(super) max_pip_cost: DelayT,
    pub(super) pass: Pass,
    /// Overused wires when the costs last advanced.
    pub(super) last_overused: Option<usize>,
}

impl Negotiation {
    pub(super) fn new(cfg: NegotiationCfg, max_pip_cost: DelayT) -> Self {
        Self {
            state: NegotiationState::new(cfg),
            plans: FxHashMap::default(),
            max_pip_cost,
            pass: Pass::Initial,
            last_overused: None,
        }
    }

    /// A negotiation for the fabric of `ctx` with criticalities up to `max_criticality`. Fails
    /// when its initial pass would price an edge above `EDGE_COST_LIMIT`, and names the cap
    /// that would fit when there is one.
    pub(super) fn start(
        ctx: &Context,
        cfg: &NegotiationCfg,
        max_criticality: Option<f64>,
    ) -> Result<Self, RouterError> {
        let mut negotiation = Self::new(cfg.clone(), 0);
        let wire_cost = max_uncongested_wire_cost(&negotiation.state);
        let max_weight = max_criticality.map_or(DelayWeight::UNIT, DelayWeight::of_criticality);
        let unweighted = unweighted_max_pip_cost(ctx);
        let weighted = max_weight.weighted(unweighted);
        let out_of_range = || cost_range(0, weighted, wire_cost);
        let scaled_wire_cost = checked_scaled_wire_cost(wire_cost).ok_or_else(out_of_range)?;
        let pip_cost_room = EDGE_COST_LIMIT.saturating_sub(scaled_wire_cost);
        negotiation.max_pip_cost = match (delay_of(weighted), max_criticality) {
            (Some(max_pip_cost), _) if max_pip_cost <= pip_cost_room => max_pip_cost,
            (_, Some(max_criticality)) if unweighted <= pip_cost_room => {
                return Err(RouterError::CriticalityRange {
                    max_criticality,
                    weighted_max_pip_cost: weighted,
                    pip_cost_room,
                    max_allowed: max_allowed_criticality(unweighted, pip_cost_room),
                });
            }
            _ => return Err(out_of_range()),
        };
        Ok(negotiation)
    }

    /// Counts `plan`'s usage. In a negotiating pass, fails without counting it
    /// once a node's new usage prices an edge above `EDGE_COST_LIMIT` for the
    /// searches after it.
    pub(super) fn insert(&mut self, ctx: &Context, plan: RoutePlan) -> Result<(), RouterError> {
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
                    net: ctx.net(plan.net).name().to_owned(),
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

    pub(super) fn withdraw(&mut self, net: NetId) -> NetPlan {
        let planned = self
            .plans
            .remove(&net)
            .expect("only planned nets are withdrawn");
        self.state.remove_wire_usage(&planned.wires);
        planned
    }

    pub(super) fn reinstate(&mut self, planned: NetPlan) {
        self.state.add_wire_usage(&planned.wires);
        self.plans.insert(planned.plan.net, planned);
    }

    /// Return to the plans `displaced` holds and name their nets.
    pub(super) fn restore(&mut self, displaced: &mut FxHashMap<NetId, NetPlan>) -> Vec<NetId> {
        let restore = |(net, planned): (NetId, NetPlan)| {
            if self.plans.contains_key(&net) {
                self.withdraw(net);
            }
            self.reinstate(planned);
            net
        };
        std::mem::take(displaced).into_iter().map(restore).collect()
    }

    pub(super) fn offer_live(&self, ctx: &Context, iteration: usize) -> Result<(), RouterError> {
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
                let wires: DeviceMap<WireId, Option<PipId>> =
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

    pub(super) fn overused_wires(&self) -> usize {
        self.state.count_congested_wires()
    }

    pub(super) fn overused_nets(&self) -> Vec<NetId> {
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

    /// Of `overused`, the nets that give up their overused wires in `iteration`. At first
    /// `protected` nets yield only to one another.
    pub(super) fn yielding(
        &self,
        overused: Vec<NetId>,
        iteration: usize,
        protected: &FxHashSet<NetId>,
    ) -> Vec<NetId> {
        if iteration > PROTECTED_ITERATIONS {
            return overused;
        }
        let usage = &self.state.wire_usage;
        let overused_wires = |net: &NetId| {
            let wires = self.plans[net].wires.iter().copied();
            wires.filter(|wire| usage[wire] > 1)
        };
        let mut protected_users: DeviceMap<WireId, u32> = DeviceMap::default();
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

    pub(super) fn planned_nets(&self) -> Vec<NetId> {
        let mut nets: Vec<NetId> = self.plans.keys().copied().collect();
        nets.sort_unstable();
        nets
    }

    pub(super) fn max_usage(&self) -> u32 {
        self.state.wire_usage.values().copied().max().unwrap_or(0)
    }

    /// Whether the largest A* edge cost onto a node of `usage`, in the
    /// arithmetic of `NRouteCostModel`, stays within `EDGE_COST_LIMIT`.
    pub(super) fn edge_cost_fits(&self, usage: u32, uncongested_wire_cost: f64) -> bool {
        let state = &self.state;
        let wire_cost = uncongested_wire_cost
            + f64::from(usage) * state.present_cost * state.cfg.present_cost_multiplier;
        checked_scaled_wire_cost(wire_cost).is_some_and(|scaled| {
            i64::from(self.max_pip_cost) + i64::from(scaled) <= i64::from(EDGE_COST_LIMIT)
        })
    }

    pub(super) fn present_cost_ceiling(&self, uncongested_wire_cost: f64) -> f64 {
        let wire_cost_limit =
            (f64::from(EDGE_COST_LIMIT) - f64::from(self.max_pip_cost)) / NROUTE_COST_SCALE;
        (wire_cost_limit - uncongested_wire_cost)
            / (f64::from(self.max_usage() + 1) * self.state.cfg.present_cost_multiplier)
    }

    /// Negotiate afresh, with the history that earlier passes left.
    pub(super) fn restart_costs(&mut self) {
        self.state.present_cost = self.state.cfg.initial_present_cost;
        self.last_overused = None;
    }

    /// Raise the costs for the next pass. After a pass that left as many wires
    /// overused, the present cost holds for one pass, so that history alone
    /// makes a contested wire dearer than a detour over held ones. Usage from before
    /// the first pass was not negotiated, so that pass cannot stall.
    pub(super) fn advance_costs(&mut self, iteration: usize) -> Result<(), RouterError> {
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

    pub(super) fn commit(self, ctx: &mut Context) -> Result<(), RouterError> {
        let mut plans: Vec<NetPlan> = self.plans.into_values().collect();
        plans.sort_unstable_by_key(|planned| planned.plan.net);
        for NetPlan { plan, .. } in plans {
            apply_route_plan(ctx, &plan).map_err(|error| commit_error(ctx, plan.net, error))?;
        }
        Ok(())
    }
}

/// Doublings after which a margin covers any device.
pub(super) const MAX_MARGIN_DOUBLINGS: u32 = 20;

/// Bounding-box margin of each net. A net's margin grows by 1, 2, 4 and so on
/// tiles, once on every `period`-th pass that ends with the net on an overused wire.
pub struct NetMargins {
    pub(super) base: i32,
    pub(super) period: NonZeroU32,
    pub(super) overused_passes: FxHashMap<NetId, u32>,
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

#[cfg(test)]
mod tests {
    use super::super::costs::scaled_wire_cost;
    use super::*;
    use crate::chipdb::testutil::make_test_chipdb;
    use crate::router::net::SinkRoute;
    use rstest::rstest;

    const LIMIT_USAGE: u32 = 10;
    const UNCONGESTED_WIRE_COST: f64 = 1.0;
    const NEGOTIATING: Pass = Pass::Negotiating {
        iteration: 1,
        uncongested_wire_cost: UNCONGESTED_WIRE_COST,
    };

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
        let mut negotiation = Negotiation::new(NegotiationCfg::default(), 0);
        let state = &mut negotiation.state;
        state.wire_usage.insert(sink_wire, prior_usage);
        let limit_wire_cost = UNCONGESTED_WIRE_COST
            + f64::from(LIMIT_USAGE) * state.present_cost * state.cfg.present_cost_multiplier;
        negotiation.max_pip_cost = EDGE_COST_LIMIT - scaled_wire_cost(limit_wire_cost);
        negotiation.pass = pass;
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
        #[case] overused: &[i32],
        #[case] grows: &[bool],
    ) {
        let cfg = NegotiationCfg::default();
        let growth = cfg.present_cost_growth;
        let mut negotiation = Negotiation::new(cfg, 0);
        for (pass, (&wires, &grows)) in overused.iter().zip(grows).enumerate() {
            negotiation.state.wire_usage =
                (0..wires).map(|wire| (WireId::new(0, wire), 2)).collect();
            let before = negotiation.state.present_cost;
            negotiation.advance_costs(pass + 1).unwrap();
            let expected = match grows {
                true => before * growth,
                false => before,
            };
            assert_eq!(
                negotiation.state.present_cost.to_bits(),
                expected.to_bits(),
                "present cost after pass {}",
                pass + 1
            );
        }
    }
}
