//! One negotiation pass of better responses. The nets of a round route at once
//! against the same usage. Then each in turn moves to its new route if that
//! costs less than the route it holds under the live usage, and otherwise waits
//! for the next pass. No conflict causes a search, and every move lowers the
//! potential of the congestion game, so the nets of a round cannot oscillate.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;
use crate::speculation::{interleaved_rounds, speculate_round};

use super::{
    compute_route_nroute, default_pip_cost, sink_weights, NRouteCfg, Negotiation, NetMargins,
    NetPlan, NetRipUp, NetTables, RivalCosts, RouterError, SinkCostToGo, SinkWeights, TimingDriven,
    NROUTE_COST_SCALE,
};
use crate::router::net::{RoutePlan, SinkRoute};

/// Rounds a pass is cut into. Each takes every `ROUNDS`-th net, as nets next to
/// each other in the netlist tend to want the same wires.
const ROUNDS: usize = 4;

#[derive(Default)]
pub(super) struct Swept {
    /// The nets that moved to a new route.
    pub nets: Vec<NetId>,
    /// The connections routed again, whether or not their net moved.
    pub connections: usize,
}

struct Reroute {
    plan: RoutePlan,
    connections: usize,
    weights: SinkWeights,
}

/// A net's best response to the usage its round started from, `None` when it
/// has no connection to reroute.
struct Draft {
    net: NetId,
    reroute: Result<Option<Reroute>, RouterError>,
    tables: NetTables,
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
        costs_to_go: &mut FxHashMap<NetId, NetTables>,
    ) -> Result<Swept, RouterError> {
        let mut swept = Swept::default();
        let nets = negotiation.planned_nets();
        for round in interleaved_rounds(nets, ROUNDS) {
            let round = round
                .into_iter()
                .map(|net| {
                    let tables = costs_to_go.get_mut(&net);
                    (
                        net,
                        std::mem::take(tables.expect("every net was planned in the first pass")),
                    )
                })
                .collect();
            speculate_round(
                negotiation,
                round,
                |negotiation, (net, tables)| self.draft(negotiation, net, tables),
                |negotiation, draft| {
                    let (net, tables) = self.commit(negotiation, draft, &mut swept)?;
                    costs_to_go.insert(net, tables);
                    Ok::<(), RouterError>(())
                },
            )?;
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

    fn draft(&self, negotiation: &Negotiation, net: NetId, tables: NetTables) -> Draft {
        let planned = &negotiation.plans[&net];
        let (reroute, tables) = match sink_weights(self.timing, net) {
            Err(error) => (Err(error), tables),
            Ok(weights) => match self.rip_up(negotiation, net, &weights) {
                NetRipUp::Keep => (Ok(None), free_idle(tables, None)),
                NetRipUp::Reroute { kept } => {
                    let mut tables = free_idle(tables, Some(&kept));
                    let reroute = self.route(negotiation, planned, kept, weights, &mut tables);
                    (reroute.map(Some), tables)
                }
            },
        };
        Draft {
            net,
            reroute,
            tables,
        }
    }

    fn route(
        &self,
        negotiation: &Negotiation,
        planned: &NetPlan,
        kept: Vec<SinkRoute>,
        weights: SinkWeights,
        tables: &mut NetTables,
    ) -> Result<Reroute, RouterError> {
        let net = planned.plan.net;
        let own: FxHashSet<WireId> = planned.wires.iter().copied().collect();
        let kept_connections = kept.len();
        let plan = compute_route_nroute(
            self.ctx,
            RoutePlan {
                net,
                source_wire: planned.plan.source_wire,
                sink_routes: kept,
            },
            RivalCosts::without(&negotiation.state, &own),
            self.margins.of(net),
            &weights,
            weights.sink_order(),
            tables,
        )?;
        Ok(Reroute {
            connections: plan.sink_routes.len() - kept_connections,
            plan,
            weights,
        })
    }

    /// Move the net to its drafted route if that is cheaper than the held one.
    fn commit(
        &self,
        negotiation: &mut Negotiation,
        draft: Draft,
        swept: &mut Swept,
    ) -> Result<(NetId, NetTables), RouterError> {
        let Draft {
            net,
            reroute,
            tables,
        } = draft;
        if let Some(Reroute {
            plan,
            connections,
            weights,
        }) = reroute?
        {
            swept.connections += connections;
            let held = &negotiation.plans[&net];
            let own: FxHashSet<WireId> = held.wires.iter().copied().collect();
            let rivals = RivalCosts::without(&negotiation.state, &own);
            if self.cost(&plan, rivals, &weights) < self.cost(&held.plan, rivals, &weights) {
                negotiation.withdraw(net);
                negotiation.insert(self.ctx, plan)?;
                swept.nets.push(net);
            }
        }
        Ok((net, tables))
    }

    /// What the searches of `plan` pay in total: the wires, the delay of each
    /// connection and the delay its tree already has where it joins.
    fn cost(&self, plan: &RoutePlan, rivals: RivalCosts, weights: &SinkWeights) -> f64 {
        let chipdb = self.ctx.chipdb();
        let mut tree_delay: FxHashMap<WireId, f64> = FxHashMap::default();
        let mut total = 0.0;
        for route in &plan.sink_routes {
            let Some(&first) = route.pips.first() else {
                continue;
            };
            let weight = weights.of(route.sink_wire);
            let joined = tree_delay.get(&chipdb.pip_src_wire(first));
            let mut delay = joined.copied().unwrap_or(0.0);
            total += delay * weight.of_shared_delay();
            for &pip in &route.pips {
                let wire = chipdb.pip_dst_wire(pip);
                let pip_cost = default_pip_cost(self.ctx, pip);
                total += weight.weighted(pip_cost) + rivals.wire_cost(wire) * NROUTE_COST_SCALE;
                delay += f64::from(pip_cost);
                tree_delay.insert(wire, delay);
            }
        }
        total
    }
}

/// Drop the tables of sinks that keep their route: those in `kept`, or all
/// sinks when the net does not reroute.
fn free_idle(mut tables: NetTables, kept: Option<&[SinkRoute]>) -> NetTables {
    let kept: Option<FxHashSet<WireId>> =
        kept.map(|kept| kept.iter().map(|route| route.sink_wire).collect());
    tables.sinks.retain(|sink, table| match table {
        SinkCostToGo::NetBox(_) => kept.as_ref().is_some_and(|kept| !kept.contains(sink)),
        SinkCostToGo::Device(_) | SinkCostToGo::ConstantDevice => true,
    });
    tables.sinks.shrink_to_fit();
    tables
}
