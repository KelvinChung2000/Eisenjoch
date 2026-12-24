//! Negotiation by better responses. The nets of a round route at once against
//! the same usage. Then each in turn moves the branches whose new route costs
//! less than the held one under the live usage, and stays if none does. No
//! conflict causes a search, and every move lowers the potential of the
//! congestion game, so the nets of a round cannot oscillate.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{PipId, WireId};
use crate::context::Context;
use crate::netlist::NetId;
use crate::speculation::{interleaved_rounds, speculate_round};

use super::{
    compute_route_nroute, default_pip_cost, plan_parents, tree_parent, Negotiation, NetMargins,
    NetPlan, NetTables, RivalCosts, RouterError, SinkCostToGo, SinkOrder, SinkWeights,
    NROUTE_COST_SCALE,
};
use crate::router::net::{net_tree, source_wire_const_value, RoutePlan, SinkRoute};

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
    pub(super) fn run(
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

    /// Move the branches of the net to their new routes where those are cheaper,
    /// if that makes the net cheaper, and return the plan it gave up.
    fn commit(
        &self,
        negotiation: &mut Negotiation,
        response: Response,
    ) -> Result<Option<NetPlan>, RouterError> {
        let Response {
            plan: new,
            connections,
            weights,
        } = response;
        let net = new.net;
        let held = &negotiation.plans[&net];
        let own: FxHashSet<WireId> = held.wires.iter().copied().collect();
        let prices = Prices {
            ctx: self.ctx,
            rivals: RivalCosts::without(&negotiation.state, &own),
            weights: &weights,
        };
        let plan = match source_wire_const_value(self.ctx, new.source_wire) {
            0 => prices.cheaper_branches(&held.plan, new, connections),
            _ => new,
        };
        if prices.total_cost(&plan) >= prices.total_cost(&held.plan) {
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

/// The delay from the source to each wire of a route tree.
type TreeDelays = FxHashMap<WireId, f64>;

/// What a net pays for its wires and delays while its rivals stand still.
struct Prices<'a> {
    ctx: &'a Context,
    rivals: RivalCosts<'a>,
    weights: &'a SinkWeights,
}

impl Prices<'_> {
    /// What the searches of `plan` pay in total: the wires, the delay of each
    /// connection and the delay its tree already has where it joins.
    fn total_cost(&self, plan: &RoutePlan) -> f64 {
        let mut tree = TreeDelays::default();
        plan.sink_routes
            .iter()
            .map(|branch| {
                let cost = self.branch_cost(&tree, branch);
                self.grow(&mut tree, branch);
                cost
            })
            .sum()
    }

    /// `new`, where each of its last `rerouted` branches follows its route in
    /// `held` instead unless the new one is cheaper on the tree grown so far.
    fn cheaper_branches(&self, held: &RoutePlan, mut new: RoutePlan, rerouted: usize) -> RoutePlan {
        let held_parents = plan_parents(self.ctx, held);
        let new_parents = plan_parents(self.ctx, &new);
        let mut tree: TreeDelays = net_tree(self.ctx, new.net, new.source_wire)
            .into_iter()
            .map(|wire| (wire, 0.0))
            .collect();
        let kept = new.sink_routes.len() - rerouted;
        for branch in &new.sink_routes[..kept] {
            self.grow(&mut tree, branch);
        }
        for branch in &mut new.sink_routes[kept..] {
            let held = self.branch_to(&tree, &held_parents, branch.sink_wire);
            let new = self.branch_to(&tree, &new_parents, branch.sink_wire);
            *branch = match self.branch_cost(&tree, &new) < self.branch_cost(&tree, &held) {
                true => new,
                false => held,
            };
            self.grow(&mut tree, branch);
        }
        new
    }

    /// The route along `parents` from the first wire `tree` holds to `sink_wire`.
    fn branch_to(
        &self,
        tree: &TreeDelays,
        parents: &FxHashMap<WireId, PipId>,
        sink_wire: WireId,
    ) -> SinkRoute {
        let mut pips = Vec::new();
        let mut cursor = sink_wire;
        while !tree.contains_key(&cursor) {
            let Some(pip) = tree_parent(self.ctx, parents, cursor) else {
                break;
            };
            pips.push(pip);
            cursor = self.ctx.chipdb().pip_src_wire(pip);
        }
        pips.reverse();
        SinkRoute { sink_wire, pips }
    }

    fn joining_delay(&self, tree: &TreeDelays, branch: &SinkRoute) -> f64 {
        let joined = branch
            .pips
            .first()
            .and_then(|&pip| tree.get(&self.ctx.chipdb().pip_src_wire(pip)));
        joined.copied().unwrap_or(0.0)
    }

    fn branch_cost(&self, tree: &TreeDelays, branch: &SinkRoute) -> f64 {
        let weight = self.weights.of(branch.sink_wire);
        let joining = self.joining_delay(tree, branch) * weight.of_shared_delay();
        branch.pips.iter().fold(joining, |cost, &pip| {
            let wire = self.ctx.chipdb().pip_dst_wire(pip);
            cost + weight.weighted(default_pip_cost(self.ctx, pip))
                + self.rivals.wire_cost(wire) * NROUTE_COST_SCALE
        })
    }

    fn grow(&self, tree: &mut TreeDelays, branch: &SinkRoute) {
        let mut delay = self.joining_delay(tree, branch);
        for &pip in &branch.pips {
            delay += f64::from(default_pip_cost(self.ctx, pip));
            tree.insert(self.ctx.chipdb().pip_dst_wire(pip), delay);
        }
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

#[cfg(test)]
mod tests {
    use super::super::{scaled_wire_cost, NegotiationCfg, NegotiationState, Pass, EDGE_COST_LIMIT};
    use super::*;
    use crate::chipdb::{testutil::make_test_chipdb, ChipDb};
    use rstest::rstest;
    use std::num::NonZeroU32;

    const CROWDED: u32 = 50;

    fn example_context() -> Context {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/example.bin");
        Context::new(ChipDb::load(&path).expect("the example chipdb loads"))
    }

    /// `count` sinks with two routes of two pips each, no wire shared by any two routes.
    fn sinks_with_two_routes(chipdb: &ChipDb, count: usize) -> Vec<[SinkRoute; 2]> {
        let graph = chipdb.routing_graph();
        let mut used: FxHashSet<WireId> = FxHashSet::default();
        let mut sinks = Vec::new();
        for pip in chipdb.pips() {
            let sink_wire = graph.wire(graph.node(chipdb.pip_dst_wire(pip)));
            let mut wires = vec![sink_wire];
            let mut routes = Vec::new();
            for last in graph.uphill_of(sink_wire) {
                let middle = graph.wire(last.node);
                let first = graph.uphill_of(middle).find(|first| {
                    let root = graph.wire(first.node);
                    !wires.contains(&root) && !used.contains(&root) && root != middle
                });
                let Some(first) = first else { continue };
                if wires.contains(&middle) || used.contains(&middle) {
                    continue;
                }
                wires.extend([middle, graph.wire(first.node)]);
                routes.push(SinkRoute {
                    sink_wire,
                    pips: vec![first.pip, last.pip],
                });
            }
            routes.truncate(2);
            if let (false, Ok(pair)) = (used.contains(&sink_wire), routes.try_into()) {
                used.extend(wires);
                sinks.push(pair);
            }
            if sinks.len() == count {
                return sinks;
            }
        }
        panic!("the example chipdb has {count} sinks with two routes");
    }

    #[rstest]
    #[case::both_move([true, true])]
    #[case::one_moves([true, false])]
    #[case::the_other_moves([false, true])]
    #[case::neither_moves([false, false])]
    fn each_branch_moves_only_where_its_new_route_is_cheaper(#[case] moves: [bool; 2]) {
        let mut ctx = example_context();
        let name = ctx.id("net");
        let net = ctx.design.add_net(name);
        let chipdb = ctx.chipdb();
        let mut state = NegotiationState::new(NegotiationCfg::default());
        let (mut held, mut new, mut expected) = (Vec::new(), Vec::new(), Vec::new());
        for ([held_route, new_route], moves) in sinks_with_two_routes(chipdb, moves.len())
            .into_iter()
            .zip(moves)
        {
            let (cheap, dear) = match moves {
                true => (&new_route, &held_route),
                false => (&held_route, &new_route),
            };
            state
                .wire_usage
                .insert(chipdb.pip_dst_wire(dear.pips[0]), CROWDED);
            expected.push(cheap.pips.clone());
            held.push(held_route);
            new.push(new_route);
        }
        let source_wire = chipdb.pip_src_wire(held[0].pips[0]);
        let plan = |sink_routes| RoutePlan {
            net,
            source_wire,
            sink_routes,
        };
        let prices = Prices {
            ctx: &ctx,
            rivals: RivalCosts::new(&state),
            weights: &SinkWeights::Uniform,
        };

        let merged = prices.cheaper_branches(&plan(held), plan(new), moves.len());

        let routes: Vec<_> = merged.sink_routes.into_iter().map(|r| r.pips).collect();
        assert_eq!(routes, expected);
    }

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
