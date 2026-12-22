//! Timing repair of a converged nRoute run, in the order of a vendor router:
//! setup repair first, then a hold fix that may spend setup slack. A setup pass
//! is kept only when it is legal and improves setup; otherwise its nets get
//! their earlier plans back.

use std::cmp::Reverse;
use std::collections::VecDeque;

use super::*;
use crate::chipdb::{NodeId, NodeMap};
use crate::common::BucketQueue;
use crate::netlist::CellPin;
use crate::sta::{SlackSummary, SLACK_RESOLUTION_NS};

const PS_PER_NS: f64 = 1_000.0;
/// Slack a hold detour aims for, as a sum of ns delays meant to be zero can
/// round below it and fail sign-off.
const HOLD_MARGIN_PS: DelayT = 1;

/// A setup repair stage gives up after this many passes in a row that did not help.
const MAX_UNDONE_IN_A_ROW: usize = 3;

/// Iterations in which the nets a [`SetupStage::WorstPath`] pass replanned keep their wires.
const PROTECTED_ITERATIONS: usize = 8;

/// A detour search that fails widens its radius by a quarter. The wires it
/// reaches grow far faster than the radius, so larger steps cost more.
const RADIUS_GROWTH_DIVISOR: DelayT = 4;

/// Setup and hold slack of the in-router session on either side of the repair, which differs
/// from sign-off only for nets this run did not route, with the passes kept and detours added.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimingRepair {
    pub setup_before: SlackSummary,
    pub setup_after: SlackSummary,
    pub hold_before: SlackSummary,
    pub hold_after: SlackSummary,
    pub setup_passes: usize,
    pub hold_detours: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Legality {
    Legal,
    Overused,
}

/// What a setup repair pass replans first, and who then gives up overused wires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupStage {
    /// Every net failing setup; all nets compete.
    FailingNets,
    /// The nets on the worst path; at first they yield only to one another.
    WorstPath,
}

/// Setup repair stops once ideal routes would recover less than this share of
/// the worst and of the total violation.
const LEAST_RECOVERABLE_SHARE: f64 = 0.01;

struct Repair<'a> {
    ctx: &'a Context,
    cfg: &'a NRouteCfg,
    margins: &'a NetMargins,
    negotiation: &'a mut Negotiation,
    timing: &'a mut TimingDriven,
    costs_to_go: &'a mut FxHashMap<NetId, SinkCostsToGo>,
    /// The plan each net had before the current setup pass first replaced it.
    displaced: FxHashMap<NetId, NetPlan>,
    /// The delay of every arc, indexed by its class.
    arc_delays: Vec<Option<DelayBounds>>,
    searches: DetourSearches,
}

pub(super) fn repair_timing(
    ctx: &Context,
    cfg: &NRouteCfg,
    margins: &NetMargins,
    negotiation: &mut Negotiation,
    timing: &mut TimingDriven,
    costs_to_go: &mut FxHashMap<NetId, SinkCostsToGo>,
) -> Result<Option<TimingRepair>, RouterError> {
    let mut repair = Repair {
        ctx,
        cfg,
        margins,
        negotiation,
        arc_delays: timing.model.arc_delays(ctx.chipdb()),
        timing,
        costs_to_go,
        displaced: FxHashMap::default(),
        searches: DetourSearches::default(),
    };
    let (setup_before, hold_before) = (repair.setup(), repair.hold());
    if setup_before.is_met() && hold_before.is_met() {
        return Ok(None);
    }
    let setup_passes = repair.setup_passes()?;
    let hold_detours = match repair.timing.cfg.hold_fix {
        true => repair.fix_hold()?,
        false => 0,
    };
    let outcome = TimingRepair {
        setup_before,
        setup_after: repair.setup(),
        hold_before,
        hold_after: repair.hold(),
        setup_passes,
        hold_detours,
    };
    if cfg.verbose {
        eprintln!("nRoute timing repair: {outcome:?}");
    }
    Ok(Some(outcome))
}

impl Repair<'_> {
    fn setup(&self) -> SlackSummary {
        self.timing.session.setup_summary()
    }

    /// Whether routes at their least delay would recover a worthwhile share of
    /// the violation in `setup`.
    fn setup_is_recoverable(&self, setup: SlackSummary) -> bool {
        let bound = self.timing.setup_bound;
        bound.wns_ns - setup.wns_ns > -LEAST_RECOVERABLE_SHARE * setup.wns_ns
            || bound.tns_ns - setup.tns_ns > -LEAST_RECOVERABLE_SHARE * setup.tns_ns
    }

    fn hold(&self) -> SlackSummary {
        self.timing.session.hold_summary()
    }

    /// Repair setup in stages and return how many passes were kept.
    fn setup_passes(&mut self) -> Result<usize, RouterError> {
        let mut kept = 0;
        for stage in [SetupStage::FailingNets, SetupStage::WorstPath] {
            kept += self.passes_of(stage)?;
        }
        Ok(kept)
    }

    /// A pass that outruns the negotiation's cost range is undone like one that stays
    /// overused. Congestion history survives, so the next pass routes differently.
    fn passes_of(&mut self, stage: SetupStage) -> Result<usize, RouterError> {
        let mut kept = 0;
        let mut undone_in_a_row = 0;
        for _ in 0..self.timing.cfg.setup_repair_passes {
            let before = self.setup();
            if before.is_met()
                || !self.setup_is_recoverable(before)
                || undone_in_a_row == MAX_UNDONE_IN_A_ROW
            {
                break;
            }
            let legality = match self.reroute_for_setup(stage) {
                Err(RouterError::UsageRange { .. } | RouterError::CostRange { .. }) => {
                    Legality::Overused
                }
                outcome => outcome?,
            };
            if legality == Legality::Legal && self.setup().improves_on(before) {
                self.displaced.clear();
                kept += 1;
                undone_in_a_row = 0;
            } else {
                self.restore()?;
                undone_in_a_row += 1;
            }
        }
        Ok(kept)
    }

    /// Lengthen routes until no endpoint fails hold or none can be lengthened,
    /// first within setup slack and then, for what still fails, beyond it.
    fn fix_hold(&mut self) -> Result<usize, RouterError> {
        let mut detours = 0;
        for budget in [SetupBudget::Slack, SetupBudget::Unlimited] {
            let mut tried = FxHashSet::default();
            for endpoint in self.endpoints_failing_hold() {
                self.negotiation.offer_live(self.ctx, detours)?;
                detours += self.lengthen_paths_into(endpoint, budget, &mut tried)?;
            }
        }
        Ok(detours)
    }

    /// Extend in parallel the tables the replans of `nets` are about to read,
    /// where each net keeps the routes `kept` gives, or stays when it gives `None`.
    fn settle_ahead(
        &mut self,
        nets: &[NetId],
        kept: impl Fn(&Negotiation, NetId) -> Option<Vec<SinkRoute>> + Sync,
    ) -> Result<(), RouterError> {
        let nets: FxHashSet<NetId> = nets.iter().copied().collect();
        let (negotiation, timing) = (&*self.negotiation, &*self.timing);
        settle_ahead(
            self.ctx,
            negotiation,
            self.margins,
            self.costs_to_go,
            IdleTables::Kept,
            |net| {
                if !nets.contains(&net) {
                    return Ok(None);
                }
                let Some(kept) = kept(negotiation, net) else {
                    return Ok(None);
                };
                Ok(Some(Reroute {
                    kept,
                    weights: timing.weights(net, CritNorm::WnsRelaxed)?,
                    order: SinkOrder::Criticality,
                }))
            },
        )
    }

    fn withdraw(&mut self, net: NetId) {
        let planned = self.negotiation.withdraw(net);
        self.displaced.entry(net).or_insert(planned);
    }

    fn restore(&mut self) -> Result<(), RouterError> {
        let mut nets = Vec::with_capacity(self.displaced.len());
        for (net, planned) in std::mem::take(&mut self.displaced) {
            if self.negotiation.plans.contains_key(&net) {
                self.negotiation.withdraw(net);
            }
            self.negotiation.reinstate(planned);
            nets.push(net);
        }
        nets.sort_unstable();
        self.refresh(&nets)
    }

    fn refresh(&mut self, nets: &[NetId]) -> Result<(), RouterError> {
        self.timing
            .refresh(self.ctx, &self.negotiation.plans, nets)
            .map(|_| ())
    }

    /// The nets `stage` replans first, worst first.
    fn nets_to_replan(&self, stage: SetupStage) -> Result<Vec<NetId>, RouterError> {
        let below_ns = match stage {
            SetupStage::FailingNets => 0.0,
            SetupStage::WorstPath => self.setup().wns_ns + SLACK_RESOLUTION_NS,
        };
        let mut failing = Vec::new();
        for net in self.negotiation.planned_nets() {
            let mut worst = f64::INFINITY;
            for pin in self.timing.pins[&net].iter().filter(|pin| pin.timed) {
                let sink = NetSink {
                    net,
                    user: pin.user,
                };
                let slack = self.timing.session.sink_timing(sink)?.setup_slack_ns();
                worst = slack.into_iter().fold(worst, f64::min);
            }
            if worst < below_ns {
                failing.push((worst, net));
            }
        }
        failing.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        Ok(failing.into_iter().map(|(_, net)| net).collect())
    }

    /// Replan the nets of `stage` from their sources, then reroute only the connections on
    /// overused wires until none is left. Present cost restarts, so delay outweighs
    /// congestion again on the critical connections.
    fn reroute_for_setup(&mut self, stage: SetupStage) -> Result<Legality, RouterError> {
        let first = self.nets_to_replan(stage)?;
        self.negotiation.state.present_cost = self.cfg.negotiation.initial_present_cost;
        self.negotiation.advance_costs(1)?;
        self.settle_ahead(&first, |_, _| Some(Vec::new()))?;
        for &net in &first {
            self.replan(net, Vec::new())?;
        }
        self.refresh(&first)?;
        let protected: FxHashSet<NetId> = match stage {
            SetupStage::FailingNets => FxHashSet::default(),
            SetupStage::WorstPath => first.into_iter().collect(),
        };
        for iteration in 2..=self.cfg.max_iterations {
            let overused = self.negotiation.overused_nets();
            if overused.is_empty() {
                return Ok(Legality::Legal);
            }
            self.negotiation.offer_live(self.ctx, iteration)?;
            let yielding = match iteration <= PROTECTED_ITERATIONS {
                true => self.negotiation.yielding(overused, &protected),
                false => overused,
            };
            self.negotiation.advance_costs(iteration)?;
            let ctx = self.ctx;
            self.settle_ahead(&yielding, |negotiation, net| {
                let plan = &negotiation.plans[&net].plan;
                match legal_routes(ctx, &negotiation.state, plan) {
                    NetRipUp::Keep => None,
                    NetRipUp::Reroute { kept } => Some(kept),
                }
            })?;
            let mut replanned = Vec::new();
            for net in yielding {
                let plan = &self.negotiation.plans[&net].plan;
                let NetRipUp::Reroute { kept } =
                    legal_routes(self.ctx, &self.negotiation.state, plan)
                else {
                    continue;
                };
                self.replan(net, kept)?;
                replanned.push(net);
            }
            self.refresh(&replanned)?;
        }
        Ok(match self.negotiation.overused_wires() {
            0 => Legality::Legal,
            _ => Legality::Overused,
        })
    }

    fn replan(&mut self, net: NetId, kept: Vec<SinkRoute>) -> Result<(), RouterError> {
        let source_wire = self.negotiation.plans[&net].plan.source_wire;
        self.withdraw(net);
        let weights = self.timing.weights(net, CritNorm::WnsRelaxed)?;
        let plan = compute_route_nroute(
            self.ctx,
            RoutePlan {
                net,
                source_wire,
                sink_routes: kept,
            },
            RivalCosts::new(&self.negotiation.state),
            self.margins.of(net),
            &weights,
            SinkOrder::Criticality,
            self.costs_to_go
                .get_mut(&net)
                .expect("every planned net was planned in the first pass"),
        )?;
        self.negotiation.insert(self.ctx, plan)
    }

    /// Lengthen the connection into `endpoint` and, while it still fails hold,
    /// the failing connections ahead of it. Slack is re-timed after each
    /// detour, so a later one adds only the delay still missing.
    fn lengthen_paths_into(
        &mut self,
        endpoint: NetSink,
        budget: SetupBudget,
        tried: &mut FxHashSet<NetSink>,
    ) -> Result<usize, RouterError> {
        let mut detours = 0;
        let mut pending = VecDeque::from([endpoint]);
        while let Some(sink) = pending.pop_front() {
            if !tried.insert(sink) {
                continue;
            }
            let Some(target) = self.detour_target(sink, budget)? else {
                continue;
            };
            if self.detour(sink, budget, target)? {
                detours += 1;
                self.refresh(&[sink.net])?;
            }
            if self.detour_target(sink, budget)?.is_some() {
                pending.extend(self.connections_ahead_of(sink));
            }
        }
        Ok(detours)
    }

    /// What clears the hold violation of the worst path through `sink`, or
    /// `None` when no path through it fails hold.
    fn detour_target(
        &self,
        sink: NetSink,
        budget: SetupBudget,
    ) -> Result<Option<DetourTarget>, RouterError> {
        let timing = self.timing.session.sink_timing(sink)?;
        let Some(hold_slack_ns) = timing.hold_slack_ns().filter(|&slack| slack < 0.0) else {
            return Ok(None);
        };
        let current = self.timing.session.connection_delay(sink)?;
        let missing_ps = (-hold_slack_ns * PS_PER_NS).round() as DelayT + HOLD_MARGIN_PS;
        let late_budget_ps = match (budget, timing.setup_slack_ns()) {
            (SetupBudget::Slack, Some(slack_ns)) => {
                current.late_ps + (slack_ns.max(0.0) * PS_PER_NS).floor() as DelayT
            }
            (SetupBudget::Slack, None) | (SetupBudget::Unlimited, _) => DelayT::MAX,
        };
        Ok(Some(DetourTarget {
            current,
            early_ps: current.early_ps + missing_ps,
            late_budget_ps,
        }))
    }

    /// The timed connections of this run into the cell that drives `sink`,
    /// without those that end at a register.
    fn connections_ahead_of(&self, sink: NetSink) -> Vec<NetSink> {
        let design = &self.ctx.design;
        let driver = design
            .net(sink.net)
            .driver()
            .expect("a timed connection has a driver");
        let mut ahead: Vec<NetSink> = design
            .cell(driver.cell)
            .ports()
            .iter()
            .filter_map(|(&port, data)| Some((CellPin::new(driver.cell, port), data.net()?)))
            .filter(|&(pin, _)| self.timing.session.sta().endpoint_slack(pin).is_none())
            .filter_map(|(cell_pin, net)| {
                let users = design.net(net).users();
                self.timing
                    .pins
                    .get(&net)?
                    .iter()
                    .find(|pin| pin.timed && users[pin.user as usize] == cell_pin)
                    .map(|pin| NetSink {
                        net,
                        user: pin.user,
                    })
            })
            .collect();
        ahead.sort_unstable();
        ahead
    }

    /// The endpoints failing hold, worst first.
    fn endpoints_failing_hold(&self) -> Vec<NetSink> {
        let sta = self.timing.session.sta();
        let mut failing: Vec<(f64, NetSink)> = Vec::new();
        for net in self.negotiation.planned_nets() {
            let users = self.ctx.design.net(net).users();
            for pin in self.timing.pins[&net].iter().filter(|pin| pin.timed) {
                let slack = sta
                    .endpoint_slack(users[pin.user as usize])
                    .and_then(|endpoint| endpoint.hold_ns)
                    .filter(|&slack| slack < 0.0);
                failing.extend(slack.map(|slack| {
                    let user = pin.user;
                    (slack, NetSink { net, user })
                }));
            }
        }
        failing.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        failing.into_iter().map(|(_, sink)| sink).collect()
    }

    /// Replace the route to `sink` by a longer one through wires no net uses,
    /// searched within a growing delay radius of the sink, up to the setup
    /// budget. Returns false, with the plan unchanged, when none helps.
    fn detour(
        &mut self,
        sink: NetSink,
        budget: SetupBudget,
        target: DetourTarget,
    ) -> Result<bool, RouterError> {
        let net = sink.net;
        let sink_wire = self.timing.pins[&net]
            .iter()
            .find(|pin| pin.user == sink.user)
            .expect("a timed connection of this run has a sink pin")
            .wire;
        let plan = &self.negotiation.plans[&net].plan;
        let source_wire = plan.source_wire;
        let others: Vec<WireId> = plan
            .sink_routes
            .iter()
            .map(|route| route.sink_wire)
            .filter(|&other| other != sink_wire)
            .collect();
        let mut sink_routes = kept_routes(self.ctx, &plan_parents(self.ctx, plan), &others);
        let tree = self.tree_bounds(net, source_wire, &sink_routes)?;
        if tree.contains_key(&sink_wire) {
            return Ok(false);
        }
        let current = self.negotiation.withdraw(net);
        let space = FreeSpace {
            ctx: self.ctx,
            arc_delays: &self.arc_delays,
            state: &self.negotiation.state,
            net,
            tree: &tree,
        };
        let DetourSearches { ahead, behind } = &mut self.searches;
        let sink_node = self.ctx.chipdb().routing_graph().node(sink_wire);
        space.start(behind, &[(sink_node, DelayBounds::ZERO)]);
        let added_ps = target.early_ps - target.current.early_ps;
        let mut radius_ps = added_ps.max(target.current.late_ps / 2);
        let mut partial = None;
        let pips = loop {
            let more_beyond = space.grow(behind, Toward::Source, radius_ps, |_| true);
            match space.detour(ahead, behind, radius_ps, target) {
                Some(Detour::Clears(pips)) => break Some(pips),
                Some(Detour::Shortens(pips)) if budget == SetupBudget::Slack => {
                    partial = Some(pips)
                }
                Some(Detour::Shortens(_)) | None => {}
            }
            if !more_beyond || radius_ps >= target.late_budget_ps {
                break partial;
            }
            radius_ps = radius_ps.saturating_add(radius_ps / RADIUS_GROWTH_DIVISOR + 1);
        };
        let Some(pips) = pips else {
            self.negotiation.reinstate(current);
            return Ok(false);
        };
        sink_routes.push(SinkRoute { sink_wire, pips });
        self.negotiation.insert(
            self.ctx,
            RoutePlan {
                net,
                source_wire,
                sink_routes,
            },
        )?;
        Ok(true)
    }

    /// Routed delay from the source to every wire the net holds or `kept` adds.
    fn tree_bounds(
        &self,
        net: NetId,
        source_wire: WireId,
        kept: &[SinkRoute],
    ) -> Result<FxHashMap<WireId, DelayBounds>, RouterError> {
        let parents = tree_parents(self.ctx, net, kept);
        let plan = RoutePlan {
            net,
            source_wire,
            sink_routes: Vec::new(),
        };
        std::iter::once(source_wire)
            .chain(parents.keys().copied())
            .map(|wire| {
                let delay = plan_delay(self.ctx, &self.timing.model, &plan, &parents, wire)
                    .map_err(StaSessionError::from)?;
                Ok((wire, delay))
            })
            .collect()
    }
}

/// How much late delay the hold fix may add to a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupBudget {
    /// The connection's setup slack.
    Slack,
    /// Any amount that clears the violation, as hold outranks setup.
    Unlimited,
}

/// What a hold detour has to reach, from the delay the connection has now.
#[derive(Debug, Clone, Copy)]
struct DetourTarget {
    current: DelayBounds,
    /// The early delay that clears the hold violation.
    early_ps: DelayT,
    /// The late delay it may not exceed.
    late_budget_ps: DelayT,
}

enum Detour {
    /// Clears the violation at the least late delay.
    Clears(Vec<PipId>),
    /// Only shrinks the violation, as far as it can.
    Shortens(Vec<PipId>),
}

#[derive(Clone, Copy)]
enum Toward {
    Sink,
    Source,
}

/// The fastest route found from the origins of a search to one node, and the
/// pip that ends it.
#[derive(Clone, Copy)]
struct Reached {
    node: NodeId,
    delay: DelayBounds,
    pip: Option<PipId>,
}

/// A Dijkstra search in (late, early) order that can stop at one radius and
/// later grow to a larger one.
#[derive(Default)]
struct FastestRoutes {
    index: NodeMap<u32>,
    reached: Vec<Reached>,
    frontier: BucketQueue<(DelayT, NodeId)>,
}

impl FastestRoutes {
    fn get(&self, node: NodeId) -> Option<&Reached> {
        self.index
            .get(node)
            .map(|&index| &self.reached[index as usize])
    }

    fn within(&self, node: NodeId, radius_ps: DelayT) -> Option<&Reached> {
        self.get(node)
            .filter(|reached| reached.delay.late_ps <= radius_ps)
    }

    fn is_improved_by(&self, node: NodeId, delay: DelayBounds) -> bool {
        self.get(node)
            .is_none_or(|reached| delay.order() < reached.delay.order())
    }

    fn reach(&mut self, reached: Reached) {
        let Reached { node, delay, .. } = reached;
        match self.index.get(node) {
            Some(&index) => self.reached[index as usize] = reached,
            None => {
                let index = u32::try_from(self.reached.len()).expect("a node id fits u32");
                self.index.insert(node, index);
                self.reached.push(reached);
            }
        }
        self.frontier.push(delay.late_ps, (delay.early_ps, node));
    }

    fn nearest(&mut self) -> Option<Reached> {
        let Self {
            index,
            reached,
            frontier,
        } = self;
        let label = |node| reached[*index.get(node).expect("a queued node is reached") as usize];
        let (_, (_, node)) = frontier.peek(|late_ps, (early_ps, node)| {
            label(node).delay == DelayBounds { early_ps, late_ps }
        })?;
        Some(label(node))
    }
}

/// The two halves of a detour search, kept to reuse their memory.
#[derive(Default)]
struct DetourSearches {
    ahead: FastestRoutes,
    behind: FastestRoutes,
}

/// The wires one connection may detour through: free and off the net's own tree.
struct FreeSpace<'a> {
    ctx: &'a Context,
    arc_delays: &'a [Option<DelayBounds>],
    state: &'a NRouteState,
    net: NetId,
    tree: &'a FxHashMap<WireId, DelayBounds>,
}

impl FreeSpace<'_> {
    fn is_free(&self, wire: WireId) -> bool {
        !self.tree.contains_key(&wire)
            && !self.state.wire_usage.contains_key(&wire)
            && self
                .ctx
                .wire_binding(wire)
                .is_none_or(|(owner, _)| owner == self.net)
    }

    fn start(&self, routes: &mut FastestRoutes, origins: &[(NodeId, DelayBounds)]) {
        let arcs = self.arc_delays.iter().flatten();
        let starts = origins.iter().map(|(_, delay)| delay);
        let latest_ps = arcs.chain(starts).map(|delay| delay.late_ps).max();
        let span = usize::try_from(latest_ps.unwrap_or(0)).expect("a delay is non-negative") + 1;
        routes
            .index
            .reset(self.ctx.chipdb().routing_graph().nodes());
        routes.reached.clear();
        routes.frontier.reset(span, 0);
        for &(node, delay) in origins {
            routes.reach(Reached {
                node,
                delay,
                pip: None,
            });
        }
    }

    /// Grow `routes` over the free wires `within` accepts, downhill or uphill,
    /// to every one at most `radius_ps` away. True if some lie beyond.
    fn grow(
        &self,
        routes: &mut FastestRoutes,
        toward: Toward,
        radius_ps: DelayT,
        within: impl Fn(NodeId) -> bool,
    ) -> bool {
        let graph = self.ctx.chipdb().routing_graph();
        while let Some(Reached { node, delay, .. }) = routes.nearest() {
            if delay.late_ps > radius_ps {
                return true;
            }
            routes.frontier.pop();
            let mut relax = |arc: PipArc| {
                let Some(arc_delay) = self.arc_delays[arc.class.index()] else {
                    return;
                };
                let next = Reached {
                    node: arc.node,
                    delay: delay + arc_delay,
                    pip: Some(arc.pip),
                };
                if routes.is_improved_by(next.node, next.delay)
                    && within(next.node)
                    && self.is_free(graph.wire(next.node))
                    && self.ctx.check_pip_avail(arc.pip)
                {
                    routes.reach(next);
                }
            };
            match toward {
                Toward::Sink => graph
                    .downhill(node)
                    .for_each(|arcs| arcs.iter().for_each(&mut relax)),
                Toward::Source => graph
                    .uphill(node)
                    .for_each(|arcs| arcs.iter().for_each(&mut relax)),
            }
        }
        false
    }

    /// The best route from the tree to the origin of `behind` through one
    /// waypoint, each half of it the fastest, over every waypoint both halves
    /// reach. The first half keeps to the wires `behind` has within its radius.
    fn detour(
        &self,
        ahead: &mut FastestRoutes,
        behind: &FastestRoutes,
        radius_ps: DelayT,
        target: DetourTarget,
    ) -> Option<Detour> {
        let graph = self.ctx.chipdb().routing_graph();
        let tree: Vec<(NodeId, DelayBounds)> = self
            .tree
            .iter()
            .map(|(&wire, &delay)| (graph.node(wire), delay))
            .collect();
        self.start(ahead, &tree);
        self.grow(ahead, Toward::Sink, DelayT::MAX, |node| {
            behind.within(node, radius_ps).is_some()
        });
        let through: Vec<(DelayBounds, NodeId)> = ahead
            .reached
            .iter()
            .filter_map(|reached| {
                let rest = behind.within(reached.node, radius_ps)?;
                Some((reached.delay + rest.delay, reached.node))
            })
            .filter(|(delay, _)| delay.late_ps <= target.late_budget_ps)
            .collect();
        let path =
            |&(_, waypoint): &(DelayBounds, NodeId)| self.simple_path(ahead, behind, waypoint);
        let mut clearing: Vec<(DelayBounds, NodeId)> = through
            .iter()
            .copied()
            .filter(|(delay, _)| delay.early_ps >= target.early_ps)
            .collect();
        clearing.sort_unstable_by_key(|&(delay, node)| (delay.order(), node));
        if let Some(pips) = clearing.iter().find_map(path) {
            return Some(Detour::Clears(pips));
        }
        let mut shortening: Vec<(DelayBounds, NodeId)> = through
            .into_iter()
            .filter(|(delay, _)| delay.early_ps > target.current.early_ps)
            .collect();
        shortening
            .sort_unstable_by_key(|&(delay, node)| (Reverse(delay.early_ps), delay.late_ps, node));
        shortening.iter().find_map(path).map(Detour::Shortens)
    }

    /// The pips through `waypoint`, unless its two halves share another node.
    fn simple_path(
        &self,
        ahead: &FastestRoutes,
        behind: &FastestRoutes,
        waypoint: NodeId,
    ) -> Option<Vec<PipId>> {
        let chipdb = self.ctx.chipdb();
        let graph = chipdb.routing_graph();
        let pip_into = |routes: &FastestRoutes, node| {
            let reached = routes.get(node);
            reached
                .expect("both halves reach every node of a detour")
                .pip
        };
        let mut pips = Vec::new();
        let mut nodes: FxHashSet<NodeId> = std::iter::once(waypoint).collect();
        let mut cursor = waypoint;
        while let Some(pip) = pip_into(ahead, cursor) {
            pips.push(pip);
            cursor = graph.node(chipdb.pip_src_wire(pip));
            nodes.insert(cursor);
        }
        pips.reverse();
        cursor = waypoint;
        while let Some(pip) = pip_into(behind, cursor) {
            pips.push(pip);
            cursor = graph.node(chipdb.pip_dst_wire(pip));
            if !nodes.insert(cursor) {
                return None;
            }
        }
        Some(pips)
    }
}
