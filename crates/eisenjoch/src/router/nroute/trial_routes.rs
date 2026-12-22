use super::*;
use crate::chipdb::{BelId, Loc};
use crate::context::LUT_CELL_TYPE;
use crate::netlist::{CellId, CellPin};
use crate::placer::phys_opt::setup::{is_movable, timed, Move, Replicable, SetupOpt, SetupOptCfg};
use crate::placer::PlacerError;
use crate::router::net::collect_routable_nets;
use crate::sta::{SlackSummary, SLACK_RESOLUTION_NS};
use std::fmt;

const PROTECTED_ITERATIONS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrialRouteCfg {
    /// Connections with no more placed setup slack than this keep trial routes; on a failing
    /// placement, than this above its WNS.
    pub critical_slack_ns: f64,
    /// Setup slack of the trial routes at which the search stops.
    pub target_slack_ns: f64,
    pub bb_margin: i32,
    pub trials_per_cell: usize,
    pub max_trials: usize,
}

impl Default for TrialRouteCfg {
    fn default() -> Self {
        Self {
            critical_slack_ns: 0.5,
            target_slack_ns: 0.5,
            bb_margin: 3,
            trials_per_cell: 6,
            max_trials: 400,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrialRouteStats {
    pub before: SlackSummary,
    pub after: SlackSummary,
    pub critical_nets: usize,
    pub moves: usize,
    pub reroutes: usize,
    pub trials: usize,
}

/// What [`optimise_with_trial_routes`] did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrialRouteOutcome {
    /// The design has no clock, or the fabric has NextCycle wires.
    NotApplicable,
    /// The critical nets do not route without sharing wires, so no move was tried.
    Congested {
        critical_nets: usize,
    },
    Optimised(TrialRouteStats),
}

impl fmt::Display for TrialRouteOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotApplicable => write!(f, "no trial routes"),
            Self::Congested { critical_nets } => write!(
                f,
                "trial routes of {critical_nets} critical nets share wires, so no cell moved"
            ),
            Self::Optimised(stats) => write!(
                f,
                "trial routes of {} critical nets went from {:.3} to {:.3} ns setup WNS with {} moves and {} reroutes in {} trials",
                stats.critical_nets,
                stats.before.wns_ns,
                stats.after.wns_ns,
                stats.moves,
                stats.reroutes,
                stats.trials
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Negotiated {
    Legal,
    /// Still overused, or already no better than the slack to beat.
    Rejected,
}

/// What routing a net depends on that changes when a cell on it moves.
struct PinnedNet {
    net: NetId,
    pins: Vec<SinkPin>,
    costs_to_go: SinkCostsToGo,
}

struct TrialRoutes<'a> {
    opt: SetupOpt<'a>,
    timing: TimingDriven,
    cfg: TrialRouteCfg,
    critical_below_ns: f64,
    nroute: NRouteCfg,
    negotiation: Negotiation,
    costs_to_go: FxHashMap<NetId, SinkCostsToGo>,
    displaced: FxHashMap<NetId, NetPlan>,
    trials: usize,
}

/// Raise the setup slack of a placement with fixed LUT pairs, judging each cell move by trial
/// routes of the critical nets that share no wire. No route is bound.
pub fn optimise_with_trial_routes(
    ctx: &mut Context,
    cfg: &TrialRouteCfg,
) -> Result<TrialRouteOutcome, PlacerError> {
    if ctx.chipdb().has_next_cycle_wires() {
        return Ok(TrialRouteOutcome::NotApplicable);
    }
    ctx.ensure_bel_buckets();
    let nets = collect_routable_nets(ctx);
    let sources = net_sources(ctx, &nets)?;
    let routed: Vec<NetId> = sources.iter().map(|&(net, _)| net).collect();
    let timing_cfg = TimingDrivenCfg {
        hold_fix: false,
        ..TimingDrivenCfg::default()
    };
    let timing = match TimingDriven::build(ctx, timing_cfg, &routed) {
        Err(RouterError::NoClock) => return Ok(TrialRouteOutcome::NotApplicable),
        built => Some(built?),
    };
    ctx.chipdb().routing_graph();
    let nroute = NRouteCfg::default();
    let state = NegotiationState::new(nroute.negotiation.clone());
    let max_pip_cost = checked_max_pip_cost(&state, unweighted_max_pip_cost(ctx), &timing)?;
    let timing = timing.expect("built above");
    let model = timing.model.clone();
    let session = timed(ctx, &model)?;
    let critical_below_ns = session.setup_summary().wns_ns.min(0.0) + cfg.critical_slack_ns;
    let mut trial = TrialRoutes {
        opt: SetupOpt {
            replicable: Replicable::of(ctx),
            ctx,
            cfg: SetupOptCfg::default(),
            model,
            session,
        },
        timing,
        cfg: *cfg,
        critical_below_ns,
        nroute,
        negotiation: Negotiation {
            state,
            plans: FxHashMap::default(),
            max_pip_cost,
            pass: Pass::Initial,
        },
        costs_to_go: FxHashMap::default(),
        displaced: FxHashMap::default(),
        trials: 0,
    };
    trial.run(&sources)
}

impl TrialRoutes<'_> {
    fn run(&mut self, sources: &[(NetId, WireId)]) -> Result<TrialRouteOutcome, PlacerError> {
        let mut critical = Vec::new();
        for &(net, source) in sources {
            let pins = self.critical_pins(net)?;
            if !pins.is_empty() {
                self.timing.pins.insert(net, pins);
                critical.push((net, source));
            }
        }
        let critical_nets = critical.len();
        self.route_afresh(&critical)?;
        if self.negotiate(&FxHashSet::default(), None)? == Negotiated::Rejected {
            return Ok(TrialRouteOutcome::Congested { critical_nets });
        }
        self.displaced.clear();
        let before = self.setup();
        let (mut moves, mut reroutes) = (0, 0);
        while self.setup().wns_ns < self.cfg.target_slack_ns {
            if self.reroute_worst()? {
                reroutes += 1;
            } else if self.move_worst()? {
                moves += 1;
            } else {
                break;
            }
            self.opt
                .ctx
                .offer_live(LiveProgress::bound("trial routes", Some(moves + reroutes)))?;
        }
        Ok(TrialRouteOutcome::Optimised(TrialRouteStats {
            before,
            after: self.setup(),
            critical_nets,
            moves,
            reroutes,
            trials: self.trials,
        }))
    }

    fn setup(&self) -> SlackSummary {
        self.opt.session.setup_summary()
    }

    /// Runs `work` with the session of the setup pass inside the router's timing.
    fn routing<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> T {
        std::mem::swap(&mut self.opt.session, &mut self.timing.session);
        let done = work(self);
        std::mem::swap(&mut self.opt.session, &mut self.timing.session);
        done
    }

    fn critical_pins(&self, net: NetId) -> Result<Vec<SinkPin>, PlacerError> {
        let mut critical = Vec::new();
        for pin in sink_pins(self.opt.ctx, &self.opt.session, net)? {
            let sink = NetSink {
                net,
                user: pin.user,
            };
            if pin.timed
                && self
                    .opt
                    .session
                    .sink_timing(sink)?
                    .setup_slack_ns()
                    .is_some_and(|slack| slack <= self.critical_below_ns)
            {
                critical.push(pin);
            }
        }
        Ok(critical)
    }

    /// The sinks of `net` outside its critical pins, marked as routed so that no search runs.
    fn untried_sinks(&self, net: NetId) -> Result<Vec<SinkRoute>, RouterError> {
        let critical = &self.timing.pins[&net];
        let mut sinks = collect_sink_wires(self.opt.ctx, net)?;
        sinks.retain(|&wire| critical.iter().all(|pin| pin.wire != wire));
        let untried = |sink_wire| SinkRoute {
            sink_wire,
            pips: Vec::new(),
        };
        Ok(sinks.into_iter().map(untried).collect())
    }

    fn worst_slack_ns(&self, net: NetId) -> Result<f64, PlacerError> {
        let mut worst = f64::INFINITY;
        for user in self.opt.session.timed_users(net)? {
            let timing = self.opt.session.sink_timing(NetSink { net, user })?;
            worst = timing.setup_slack_ns().into_iter().fold(worst, f64::min);
        }
        Ok(worst)
    }

    fn refresh(&mut self, nets: &[NetId]) -> Result<(), RouterError> {
        self.routing(|this| {
            this.timing
                .refresh(this.opt.ctx, &this.negotiation.plans, nets)
                .map(|_| ())
        })
    }

    /// Routes `nets` from their sources in parallel, so none avoids another of them.
    fn route_afresh(&mut self, nets: &[(NetId, WireId)]) -> Result<(), RouterError> {
        let mut unrouted = Vec::with_capacity(nets.len());
        for &(net, source_wire) in nets {
            let costs_to_go = self.costs_to_go.remove(&net).unwrap_or_default();
            let unrouted_net = RoutePlan {
                net,
                source_wire,
                sink_routes: self.untried_sinks(net)?,
            };
            unrouted.push((unrouted_net, costs_to_go));
        }
        let plans = self.routing(|this| {
            let (ctx, timing, state) = (&*this.opt.ctx, &this.timing, &this.negotiation.state);
            let bb_margin = this.cfg.bb_margin;
            unrouted
                .into_par_iter()
                .map(|(unrouted, mut costs_to_go)| {
                    let weights = timing.weights(unrouted.net, CritNorm::WnsRelaxed)?;
                    let plan = compute_route_nroute(
                        ctx,
                        unrouted,
                        RivalCosts::new(state),
                        bb_margin,
                        &weights,
                        SinkOrder::Criticality,
                        &mut costs_to_go,
                    )?;
                    Ok((plan, costs_to_go))
                })
                .collect::<Result<Vec<InitialPlan>, RouterError>>()
        })?;
        for (plan, costs_to_go) in plans {
            self.costs_to_go.insert(plan.net, costs_to_go);
            self.negotiation.insert(self.opt.ctx, plan)?;
        }
        let nets: Vec<NetId> = nets.iter().map(|&(net, _)| net).collect();
        self.refresh(&nets)
    }

    fn route(
        &mut self,
        net: NetId,
        source_wire: WireId,
        kept: Vec<SinkRoute>,
    ) -> Result<(), RouterError> {
        let plan = self.routing(|this| {
            let weights = this.timing.weights(net, CritNorm::WnsRelaxed)?;
            compute_route_nroute(
                this.opt.ctx,
                RoutePlan {
                    net,
                    source_wire,
                    sink_routes: kept,
                },
                RivalCosts::new(&this.negotiation.state),
                this.cfg.bb_margin,
                &weights,
                SinkOrder::Criticality,
                this.costs_to_go.entry(net).or_default(),
            )
        })?;
        self.negotiation.insert(self.opt.ctx, plan)?;
        self.refresh(&[net])
    }

    fn withdraw(&mut self, net: NetId) {
        let planned = self.negotiation.withdraw(net);
        self.displaced.entry(net).or_insert(planned);
    }

    fn beats(&self, floor: Option<SlackSummary>) -> bool {
        floor.is_none_or(|floor| self.setup().improves_on(floor))
    }

    /// Reroute shared wires until none is left or setup no longer beats `floor`. At first the
    /// `protected` nets yield only to one another.
    fn negotiate(
        &mut self,
        protected: &FxHashSet<NetId>,
        floor: Option<SlackSummary>,
    ) -> Result<Negotiated, RouterError> {
        match self.reroute_shared(protected, floor) {
            Err(RouterError::UsageRange { .. } | RouterError::CostRange { .. }) => {
                Ok(Negotiated::Rejected)
            }
            outcome => outcome,
        }
    }

    fn reroute_shared(
        &mut self,
        protected: &FxHashSet<NetId>,
        floor: Option<SlackSummary>,
    ) -> Result<Negotiated, RouterError> {
        self.negotiation.state.present_cost = self.nroute.negotiation.initial_present_cost;
        for iteration in 1..=self.nroute.max_iterations {
            if !self.beats(floor) {
                return Ok(Negotiated::Rejected);
            }
            let overused = self.negotiation.overused_nets();
            if overused.is_empty() {
                return Ok(Negotiated::Legal);
            }
            self.opt.ctx.live_cancelled()?;
            self.negotiation.advance_costs(iteration)?;
            let yielding = match iteration <= PROTECTED_ITERATIONS {
                true => self.negotiation.yielding(overused, protected),
                false => overused,
            };
            for net in yielding {
                let plan = &self.negotiation.plans[&net].plan;
                let source_wire = plan.source_wire;
                let NetRipUp::Reroute { kept } =
                    legal_routes(self.opt.ctx, &self.negotiation.state, plan)
                else {
                    continue;
                };
                self.withdraw(net);
                self.route(net, source_wire, kept)?;
            }
        }
        Ok(Negotiated::Rejected)
    }

    /// Returns to the routes `displaced` holds and to the congestion history before the trial.
    fn restore(&mut self, history: FxHashMap<WireId, f64>) -> Result<(), RouterError> {
        let displaced = std::mem::take(&mut self.displaced);
        let nets: Vec<NetId> = displaced.keys().copied().collect();
        for (net, planned) in displaced {
            if self.negotiation.plans.contains_key(&net) {
                self.negotiation.withdraw(net);
            }
            self.negotiation.reinstate(planned);
        }
        self.negotiation.state.wire_history = history;
        self.refresh(&nets)
    }

    /// Replan `nets` from their sources and settle what they then share.
    fn replan(&mut self, nets: &[NetId], floor: SlackSummary) -> Result<Negotiated, RouterError> {
        self.negotiation.state.present_cost = self.nroute.negotiation.initial_present_cost;
        let mut sources = Vec::with_capacity(nets.len());
        for &net in nets {
            let source = resolve_source_wire(self.opt.ctx, net)?;
            sources.push((net, source.expect("a planned net has a driver")));
            self.withdraw(net);
        }
        let rerouted = self
            .negotiation
            .advance_costs(1)
            .and_then(|()| self.route_afresh(&sources));
        match rerouted {
            Err(RouterError::UsageRange { .. } | RouterError::CostRange { .. }) => {
                return Ok(Negotiated::Rejected)
            }
            routed => routed?,
        }
        self.negotiate(&nets.iter().copied().collect(), Some(floor))
    }

    fn reroute_worst(&mut self) -> Result<bool, PlacerError> {
        let before = self.setup();
        let history = self.negotiation.state.wire_history.clone();
        let mut worst = Vec::new();
        for net in self.negotiation.planned_nets() {
            if self.worst_slack_ns(net)? <= before.wns_ns + SLACK_RESOLUTION_NS {
                worst.push(net);
            }
        }
        match self.replan(&worst, before)? {
            Negotiated::Legal => {
                self.displaced.clear();
                Ok(true)
            }
            Negotiated::Rejected => {
                self.restore(history)?;
                Ok(false)
            }
        }
    }

    fn move_worst(&mut self) -> Result<bool, PlacerError> {
        let worst = self.opt.worst_sinks()?;
        let mut seen = FxHashSet::default();
        for &sink in &worst {
            for cell in [self.opt.driver(sink).cell, sink.cell] {
                if self.trials >= self.cfg.max_trials {
                    return Ok(false);
                }
                if seen.insert(cell)
                    && is_movable(self.opt.ctx, cell)
                    && self.improve(cell, &worst)?
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Tries the moves of `cell` that would help if its nets were alone, best estimate first.
    fn improve(&mut self, cell: CellId, worst: &[CellPin]) -> Result<bool, PlacerError> {
        let around = self.opt.surroundings(cell)?;
        let centres = self.opt.centres(cell, worst);
        let now = around.slack_ps();
        let movable = |to| self.keeps_lut_pairs(cell, to);
        let candidates = self.opt.candidates(cell, &centres, movable);
        let mut ranked = Vec::new();
        for to in candidates {
            let Some(change) = Move::new(self.opt.ctx, cell, to) else {
                continue;
            };
            if !change.apply_if_legal(self.opt.ctx) {
                continue;
            }
            let estimate = around.estimated_slack_ps(self.opt.ctx, &self.opt.model, cell);
            change.undo(self.opt.ctx);
            ranked.extend(
                estimate?
                    .filter(|&slack| slack > now)
                    .map(|slack| (slack, change)),
            );
        }
        ranked.sort_by_key(|&(slack, _)| std::cmp::Reverse(slack));
        for (_, change) in ranked.into_iter().take(self.cfg.trials_per_cell) {
            if self.try_move(change)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a LUT stays among 6LUTs that share no eighth, whose pins the pair fixup set.
    fn keeps_lut_pairs(&self, cell: CellId, to: BelId) -> bool {
        let ctx = &*self.opt.ctx;
        let lut = ctx.id(LUT_CELL_TYPE);
        let info = ctx.design.cell(cell);
        if info.cell_type != lut {
            return true;
        }
        let from = info.bel.expect("a movable cell is placed");
        [from, to].into_iter().all(|bel| {
            let loc = ctx.bel(bel).loc();
            let other_half = ctx.bucket_bel_at(lut, Loc::new(loc.x, loc.y, loc.z + 1));
            loc.z & 0xF == 0 && other_half.is_none_or(|bel| ctx.bel(bel).is_available())
        })
    }

    fn planned_nets_of(&self, change: Move) -> Vec<NetId> {
        let mut nets: Vec<NetId> = std::iter::once(change.cell)
            .chain(change.displaced)
            .flat_map(|cell| self.opt.ctx.design.cell(cell).ports().values())
            .filter_map(|port| port.net())
            .filter(|net| self.negotiation.plans.contains_key(net))
            .collect();
        nets.sort_unstable();
        nets.dedup();
        nets
    }

    /// Looks the sink wires of `nets` up after a cell of theirs moved; returns what they had.
    fn repin(&mut self, nets: &[NetId]) -> Result<Vec<PinnedNet>, PlacerError> {
        let mut had = Vec::with_capacity(nets.len());
        for &net in nets {
            let pins = self.critical_pins(net)?;
            let pins = self.timing.pins.insert(net, pins);
            had.push(PinnedNet {
                net,
                pins: pins.expect("a planned net has its pins"),
                costs_to_go: self.costs_to_go.remove(&net).unwrap_or_default(),
            });
        }
        Ok(had)
    }

    fn try_move(&mut self, change: Move) -> Result<bool, PlacerError> {
        self.trials += 1;
        let before = self.setup();
        let history = self.negotiation.state.wire_history.clone();
        let nets = self.planned_nets_of(change);
        change.apply(self.opt.ctx);
        self.opt.retime(change)?;
        let mut had = Vec::new();
        if self.beats(Some(before)) {
            had = self.repin(&nets)?;
            if self.replan(&nets, before)? == Negotiated::Legal {
                self.displaced.clear();
                return Ok(true);
            }
        }
        change.undo(self.opt.ctx);
        self.opt.retime(change)?;
        for pinned in had {
            self.timing.pins.insert(pinned.net, pinned.pins);
            self.costs_to_go.insert(pinned.net, pinned.costs_to_go);
        }
        self.restore(history)?;
        self.refresh(&nets)?;
        Ok(false)
    }
}
