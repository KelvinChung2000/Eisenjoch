//! One negotiation pass that routes nets in parallel and still commits them
//! one by one. The nets of a window route at once against the same usage, and
//! each logs the wires whose cost it read. A net keeps its route unless an
//! earlier net of the window made another path cheaper or this one dearer,
//! else it routes again.

use std::cell::RefCell;

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;

use super::{
    compute_route_nroute, sink_weights, NRouteCfg, NRouteState, Negotiation, NetMargins, NetPlan,
    NetRipUp, RivalCosts, RouterError, SinkCostToGo, SinkCostsToGo, SinkWeights, TimingDriven,
};
use crate::router::net::{RoutePlan, SinkRoute};

/// Windows a pass is cut into. Each takes every `WINDOWS`-th net, as nets next
/// to each other in the netlist tend to want the same wires. A prime keeps the
/// nets of one window from sharing a bit of parallel buses.
const WINDOWS: usize = 31;

/// What a pass rerouted.
#[derive(Default)]
pub(super) struct Swept {
    pub nets: Vec<NetId>,
    pub connections: usize,
}

struct Reroute {
    plan: RoutePlan,
    connections: usize,
}

/// The wires whose usage a window changed, with the usage it started from.
#[derive(Default)]
struct Moves(FxHashMap<WireId, u32>);

impl Moves {
    fn record(&mut self, state: &NRouteState, before: &[WireId], after: &[WireId]) {
        let (before, after): (FxHashSet<WireId>, FxHashSet<WireId>) = (
            before.iter().copied().collect(),
            after.iter().copied().collect(),
        );
        for &wire in before.difference(&after) {
            self.0.entry(wire).or_insert(state.usage(wire) + 1);
        }
        for &wire in after.difference(&before) {
            self.0.entry(wire).or_insert(state.usage(wire) - 1);
        }
    }

    fn touch(&self, wire: WireId) -> bool {
        self.0.contains_key(&wire)
    }

    fn raised(&self, state: &NRouteState, wire: WireId) -> bool {
        self.0
            .get(&wire)
            .is_some_and(|&before| state.usage(wire) > before)
    }

    fn lowered(&self, state: &NRouteState, wire: WireId) -> bool {
        self.0
            .get(&wire)
            .is_some_and(|&before| state.usage(wire) < before)
    }
}

/// A net's outcome under the usage its window started from.
struct Draft {
    net: NetId,
    reroute: Result<Option<Reroute>, RouterError>,
    reads: Vec<WireId>,
    tables: SinkCostsToGo,
}

pub(super) struct Sweep<'a> {
    pub ctx: &'a Context,
    pub cfg: &'a NRouteCfg,
    pub timing: &'a Option<TimingDriven>,
    pub margins: &'a NetMargins,
}

impl Sweep<'_> {
    /// Reroute the nets that must give way, in net order.
    pub fn run(
        &self,
        iteration: usize,
        negotiation: &mut Negotiation,
        costs_to_go: &mut FxHashMap<NetId, SinkCostsToGo>,
    ) -> Result<Swept, RouterError> {
        let mut swept = Swept::default();
        let nets = negotiation.planned_nets();
        for first in 0..WINDOWS.min(nets.len()) {
            let window: Vec<(NetId, SinkCostsToGo)> = nets[first..]
                .iter()
                .step_by(WINDOWS)
                .map(|&net| {
                    let tables = costs_to_go.get_mut(&net);
                    (
                        net,
                        std::mem::take(tables.expect("every net was planned in the first pass")),
                    )
                })
                .collect();
            let drafts: Vec<Draft> = window
                .into_par_iter()
                .with_max_len(1)
                .map(|(net, tables)| self.draft(negotiation, net, tables))
                .collect();
            let mut moves = Moves::default();
            for draft in drafts {
                let (net, tables) = self.commit(negotiation, draft, &mut moves, &mut swept)?;
                costs_to_go.insert(net, tables);
            }
            negotiation.offer_live(self.ctx, iteration)?;
        }
        Ok(swept)
    }

    fn rip_up(&self, negotiation: &Negotiation, net: NetId, weights: &SinkWeights) -> NetRipUp {
        let plan = &negotiation.plans[&net].plan;
        self.cfg
            .rip_up
            .net(self.ctx, &negotiation.state, plan, weights)
    }

    fn draft(&self, negotiation: &Negotiation, net: NetId, mut tables: SinkCostsToGo) -> Draft {
        let reads = RefCell::default();
        let planned = &negotiation.plans[&net];
        let reroute = sink_weights(self.timing, net).and_then(|weights| {
            let NetRipUp::Reroute { kept } = self.rip_up(negotiation, net, &weights) else {
                tables = free_idle(std::mem::take(&mut tables), None);
                return Ok(None);
            };
            tables = free_idle(std::mem::take(&mut tables), Some(&kept));
            let own: FxHashSet<WireId> = planned.wires.iter().copied().collect();
            let rivals = RivalCosts::without(&negotiation.state, &own).logging(&reads);
            self.route(planned, kept, rivals, &weights, &mut tables)
                .map(Some)
        });
        Draft {
            net,
            reroute,
            reads: reads.into_inner(),
            tables,
        }
    }

    fn route(
        &self,
        planned: &NetPlan,
        kept: Vec<SinkRoute>,
        rivals: RivalCosts,
        weights: &SinkWeights,
        tables: &mut SinkCostsToGo,
    ) -> Result<Reroute, RouterError> {
        let net = planned.plan.net;
        let kept_connections = kept.len();
        let plan = compute_route_nroute(
            self.ctx,
            RoutePlan {
                net,
                source_wire: planned.plan.source_wire,
                sink_routes: kept,
            },
            rivals,
            self.margins.of(net),
            weights,
            weights.sink_order(),
            tables,
        )?;
        Ok(Reroute {
            connections: plan.sink_routes.len() - kept_connections,
            plan,
        })
    }

    /// Whether the net may decide otherwise after `moves`. A dearer wire off
    /// the drafted route changes nothing, as the route is still the cheapest.
    fn is_stale(&self, negotiation: &Negotiation, draft: &Draft, moves: &Moves) -> bool {
        let state = &negotiation.state;
        let held = &negotiation.plans[&draft.net].wires;
        if held.iter().any(|&wire| moves.touch(wire)) {
            return true;
        }
        let Ok(Some(Reroute { plan, .. })) = &draft.reroute else {
            return draft.reads.iter().any(|&wire| moves.touch(wire));
        };
        let pips = plan.sink_routes.iter().flat_map(|route| &route.pips);
        let mut route = pips.map(|&pip| self.ctx.chipdb().pip_dst_wire(pip));
        route.any(|wire| moves.raised(state, wire))
            || draft.reads.iter().any(|&wire| moves.lowered(state, wire))
    }

    /// Apply `draft`, or what the net does under the live usage once `moves`
    /// makes the draft stale. Adds the wires whose usage this changes.
    fn commit(
        &self,
        negotiation: &mut Negotiation,
        draft: Draft,
        moves: &mut Moves,
        swept: &mut Swept,
    ) -> Result<(NetId, SinkCostsToGo), RouterError> {
        let stale = self.is_stale(negotiation, &draft, moves);
        let Draft {
            net,
            reroute,
            mut tables,
            ..
        } = draft;
        let (reroute, earlier) = match stale {
            false => (reroute?, None),
            true => {
                let weights = sink_weights(self.timing, net)?;
                match self.rip_up(negotiation, net, &weights) {
                    NetRipUp::Keep => (None, None),
                    NetRipUp::Reroute { kept } => {
                        let earlier = negotiation.withdraw(net);
                        let rivals = RivalCosts::new(&negotiation.state);
                        let reroute = self.route(&earlier, kept, rivals, &weights, &mut tables)?;
                        (Some(reroute), Some(earlier))
                    }
                }
            }
        };
        if let Some(Reroute { plan, connections }) = reroute {
            let earlier = earlier.unwrap_or_else(|| negotiation.withdraw(net));
            negotiation.insert(self.ctx, plan)?;
            moves.record(
                &negotiation.state,
                &earlier.wires,
                &negotiation.plans[&net].wires,
            );
            swept.nets.push(net);
            swept.connections += connections;
        }
        Ok((net, tables))
    }
}

/// Drop the tables of sinks that keep their route: those in `kept`, or all
/// sinks when the net does not reroute.
fn free_idle(mut tables: SinkCostsToGo, kept: Option<&[SinkRoute]>) -> SinkCostsToGo {
    let kept: Option<FxHashSet<WireId>> =
        kept.map(|kept| kept.iter().map(|route| route.sink_wire).collect());
    tables.retain(|sink, table| match table {
        SinkCostToGo::NetBox(_) => kept.as_ref().is_some_and(|kept| !kept.contains(sink)),
        SinkCostToGo::Device(_) | SinkCostToGo::ConstantDevice => true,
    });
    tables.shrink_to_fit();
    tables
}
