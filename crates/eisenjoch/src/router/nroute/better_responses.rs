//! Negotiation by better responses. The nets of a round route at once against
//! the same usage. Then each in turn moves to its new route if that costs less
//! than the route it holds under the live usage, and otherwise stays. No
//! conflict causes a search, and every move lowers the potential of the
//! congestion game, so the nets of a round cannot oscillate.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;
use crate::speculation::{interleaved_rounds, speculate_round};

use super::{
    compute_route_nroute, default_pip_cost, Negotiation, NetMargins, NetPlan, NetTables,
    RivalCosts, RouterError, SinkCostToGo, SinkOrder, SinkWeights, NROUTE_COST_SCALE,
};
use crate::router::net::{RoutePlan, SinkRoute};

/// Rounds a pass is cut into. Each takes every `ROUNDS`-th net, as nets next to
/// each other in the netlist tend to want the same wires.
const ROUNDS: usize = 4;

/// How a net routes again: from the connections it keeps.
pub(super) struct Reroute {
    pub kept: Vec<SinkRoute>,
    pub weights: SinkWeights,
    pub order: SinkOrder,
}

struct Response {
    plan: RoutePlan,
    connections: usize,
    weights: SinkWeights,
}

struct Draft {
    net: NetId,
    response: Result<Option<Response>, RouterError>,
    tables: NetTables,
}

pub(super) struct BetterResponses<'a> {
    pub ctx: &'a Context,
    pub margins: &'a NetMargins,
    pub iteration: usize,
}

impl BetterResponses<'_> {
    /// Route those of `nets` again that `reroute` names, pass the plan each
    /// moving net gave up to `moved`, and return how many connections were
    /// routed. The result is the same for any thread count.
    pub fn run(
        &self,
        negotiation: &mut Negotiation,
        costs_to_go: &mut FxHashMap<NetId, NetTables>,
        nets: Vec<NetId>,
        reroute: impl Fn(&Negotiation, NetId) -> Result<Option<Reroute>, RouterError> + Sync,
        mut moved: impl FnMut(NetPlan),
    ) -> Result<usize, RouterError> {
        let mut connections = 0;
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
                |negotiation, (net, tables)| {
                    self.draft(negotiation, net, tables, reroute(negotiation, net))
                },
                |negotiation, draft| {
                    costs_to_go.insert(draft.net, draft.tables);
                    let Some(response) = draft.response? else {
                        return Ok(());
                    };
                    connections += response.connections;
                    self.commit(negotiation, response)?
                        .into_iter()
                        .for_each(&mut moved);
                    Ok::<(), RouterError>(())
                },
            )?;
            negotiation.offer_live(self.ctx, self.iteration)?;
        }
        Ok(connections)
    }

    fn draft(
        &self,
        negotiation: &Negotiation,
        net: NetId,
        tables: NetTables,
        reroute: Result<Option<Reroute>, RouterError>,
    ) -> Draft {
        let (response, tables) = match reroute {
            Err(error) => (Err(error), tables),
            Ok(None) => (Ok(None), free_idle(tables, None)),
            Ok(Some(reroute)) => {
                let mut tables = free_idle(tables, Some(&reroute.kept));
                let response = self.respond(negotiation, net, reroute, &mut tables);
                (response.map(Some), tables)
            }
        };
        Draft {
            net,
            response,
            tables,
        }
    }

    fn respond(
        &self,
        negotiation: &Negotiation,
        net: NetId,
        reroute: Reroute,
        tables: &mut NetTables,
    ) -> Result<Response, RouterError> {
        let Reroute {
            kept,
            weights,
            order,
        } = reroute;
        let held = &negotiation.plans[&net];
        let own: FxHashSet<WireId> = held.wires.iter().copied().collect();
        let kept_connections = kept.len();
        let plan = compute_route_nroute(
            self.ctx,
            RoutePlan {
                net,
                source_wire: held.plan.source_wire,
                sink_routes: kept,
            },
            RivalCosts::without(&negotiation.state, &own),
            self.margins.of(net),
            &weights,
            order,
            tables,
        )?;
        Ok(Response {
            connections: plan.sink_routes.len() - kept_connections,
            plan,
            weights,
        })
    }

    /// Move the net to its new route if that is cheaper than the one it holds,
    /// and return the plan it gave up.
    fn commit(
        &self,
        negotiation: &mut Negotiation,
        response: Response,
    ) -> Result<Option<NetPlan>, RouterError> {
        let Response { plan, weights, .. } = response;
        let net = plan.net;
        let held = &negotiation.plans[&net];
        let own: FxHashSet<WireId> = held.wires.iter().copied().collect();
        let rivals = RivalCosts::without(&negotiation.state, &own);
        let cost = |plan| total_cost(self.ctx, plan, rivals, &weights);
        if cost(&plan) >= cost(&held.plan) {
            return Ok(None);
        }
        let held = negotiation.withdraw(net);
        match negotiation.insert(self.ctx, plan) {
            Ok(()) => Ok(Some(held)),
            Err(rejected) => {
                negotiation.reinstate(held);
                Err(rejected)
            }
        }
    }
}

/// What the searches of `plan` pay in total: the wires, the delay of each
/// connection and the delay its tree already has where it joins.
fn total_cost(ctx: &Context, plan: &RoutePlan, rivals: RivalCosts, weights: &SinkWeights) -> f64 {
    let chipdb = ctx.chipdb();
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
            let pip_cost = default_pip_cost(ctx, pip);
            total += weight.weighted(pip_cost) + rivals.wire_cost(wire) * NROUTE_COST_SCALE;
            delay += f64::from(pip_cost);
            tree_delay.insert(wire, delay);
        }
    }
    total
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

#[cfg(test)]
mod tests {
    use super::super::{scaled_wire_cost, NegotiationCfg, NegotiationState, Pass, EDGE_COST_LIMIT};
    use super::*;
    use crate::chipdb::testutil::make_test_chipdb;
    use std::num::NonZeroU32;

    #[test]
    fn a_net_whose_move_is_rejected_keeps_the_plan_it_held() {
        let uncongested_wire_cost = 1.0;
        let mut ctx = Context::new(make_test_chipdb());
        let name = ctx.id("net");
        let net = ctx.design.add_net(name);
        let chipdb = ctx.chipdb();
        let pip = chipdb.pips().next().expect("the test chipdb has a pip");
        let (source_wire, sink_wire) = (chipdb.pip_src_wire(pip), chipdb.pip_dst_wire(pip));
        let route = || SinkRoute {
            sink_wire,
            pips: vec![pip],
        };
        let plan = |sink_routes| RoutePlan {
            net,
            source_wire,
            sink_routes,
        };
        let mut negotiation = Negotiation {
            state: NegotiationState::new(NegotiationCfg::default()),
            plans: FxHashMap::default(),
            max_pip_cost: EDGE_COST_LIMIT - scaled_wire_cost(uncongested_wire_cost),
            pass: Pass::Negotiating {
                iteration: 1,
                uncongested_wire_cost,
            },
            last_overused: None,
        };
        let wires = vec![source_wire, sink_wire];
        negotiation.reinstate(NetPlan {
            plan: plan(vec![route(), route()]),
            constant_roots: Vec::new(),
            wires: wires.clone(),
        });
        let responses = BetterResponses {
            ctx: &ctx,
            margins: &NetMargins::new(0, NonZeroU32::MIN),
            iteration: 1,
        };
        let response = Response {
            plan: plan(vec![route()]),
            connections: 1,
            weights: SinkWeights::Uniform,
        };

        let outcome = responses.commit(&mut negotiation, response);

        assert!(matches!(outcome, Err(RouterError::UsageRange { .. })));
        assert_eq!(negotiation.plans[&net].plan.sink_routes.len(), 2);
        assert!(wires
            .iter()
            .all(|wire| negotiation.state.wire_usage[wire] == 1));
    }
}
