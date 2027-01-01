//! nRoute: PathFinder negotiated-congestion router, optionally timing-driven.
//! Every net is replanned each pass until no node is overused, then the plans are bound.

mod better_responses;
mod config;
pub mod cost_to_go;
mod costs;
pub mod forward_field;
mod frontier;
mod lent;
mod net_route;
mod node_distances;
mod plans;
#[cfg(feature = "router-profile")]
pub mod profile;
mod repair;
mod route_tree;
mod sink_side;
mod timing;
mod trial_routes;
pub mod two_heap;

use std::time::Duration;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::negotiation::NegotiationState;
use super::net::{resolve_source_wire, RoutePlan};
use super::scope::RouteScope;
use super::{Congested, RouterError};
use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;
use better_responses::{BetterResponses, Reroute};
use costs::{RivalCosts, SinkOrder};
use net_route::{compute_route_nroute, table_box, NetTables};
use plans::{Negotiation, NetPlan};
use repair::repair_timing;
use timing::{sink_weights, TimingDriven};

pub use config::{NRouteCfg, RipUp, TimingDrivenCfg, PRIORITY_CRITICALITY};
pub use costs::{floor_penalty, DelayWeight};
pub use net_route::astar_route_nroute;
pub use plans::NetMargins;
pub use repair::TimingRepair;
pub use timing::{DelaySource, RoutedTiming};
pub use trial_routes::{
    optimise_with_trial_routes, TrialRouteCfg, TrialRouteOutcome, TrialRouteStats,
};

pub type NRouteState = NegotiationState;

type InitialPlan = (RoutePlan, NetTables);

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
            let name = |net: NetId| ctx.net(net).name().to_owned();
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

/// The first pass: plan every net against no usage, in parallel, and count what they use.
fn initial_pass(
    ctx: &Context,
    cfg: &NRouteCfg,
    negotiation: &mut Negotiation,
    timing: Option<&TimingDriven>,
    sources: &[(NetId, WireId)],
) -> Result<FxHashMap<NetId, NetTables>, RouterError> {
    let weights = sources
        .iter()
        .map(|&(net, _)| sink_weights(timing, net))
        .collect::<Result<Vec<_>, _>>()?;
    #[cfg(feature = "router-profile")]
    profile::begin_iteration(0, &negotiation.state);
    let attempts: Vec<(NetId, Result<InitialPlan, RouterError>)> = sources
        .par_iter()
        .zip(&weights)
        .map(|(&(net, source_wire), weights)| {
            let mut tables = NetTables::default();
            let unrouted = RoutePlan {
                net,
                source_wire,
                sink_routes: Vec::new(),
            };
            let plan = compute_route_nroute(
                ctx,
                unrouted,
                RivalCosts::new(&negotiation.state),
                cfg.bb_margin,
                weights,
                SinkOrder::Nearest,
                &mut tables,
            );
            (net, plan.map(|plan| (plan, tables)))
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
    let mut costs_to_go: FxHashMap<NetId, _> = FxHashMap::default();
    for (plan, tables) in initial {
        costs_to_go.insert(plan.net, tables);
        negotiation.insert(ctx, plan)?;
    }
    negotiation.offer_live(ctx, 0)?;
    #[cfg(feature = "router-profile")]
    profile::end_pass_footprint(ctx, 0, &costs_to_go);
    Ok(costs_to_go)
}

/// Count one more overused pass for each net on an overused wire, drop the tables that a grown
/// margin outgrows and return how many margins grew.
fn widen_overused(
    ctx: &Context,
    negotiation: &Negotiation,
    margins: &mut NetMargins,
    costs_to_go: &mut FxHashMap<NetId, NetTables>,
) -> usize {
    let widened = margins.record_overused(&negotiation.overused_nets());
    for net in &widened {
        let table_box = table_box(ctx, *net, margins.of(*net));
        let tables = costs_to_go
            .get_mut(net)
            .expect("every overused net was planned in the first pass");
        tables
            .sinks
            .retain(|_, table| table.spans_device || *table.cost_to_go.bbox() == table_box);
    }
    widened.len()
}

/// Route the unrouted sinks of `nets` to convergence, growing each net
/// from the wires it already holds, bind them, and report each pass.
fn negotiate(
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
    let max_criticality = cfg.timing.map(|timing_cfg| timing_cfg.max_criticality);
    let mut negotiation = Negotiation::start(ctx, &cfg.negotiation, max_criticality)?;
    let mut costs_to_go = initial_pass(ctx, cfg, &mut negotiation, timing.as_ref(), &sources)?;
    let timing_refresh = timing
        .as_mut()
        .map(|timing| timing.refresh(ctx, &negotiation.plans, &routed))
        .transpose()?;
    let connections = |planned: &NetPlan| planned.plan.sink_routes.len();
    let mut iterations = vec![IterationRecord {
        replanned_nets: sources.len(),
        rerouted_connections: negotiation.plans.values().map(connections).sum(),
        widened_nets: 0,
        device_sinks: costs_to_go.values().map(NetTables::device_sinks).sum(),
        overused_wires: negotiation.overused_wires(),
        timing_refresh,
    }];

    let mut margins = NetMargins::new(cfg.bb_margin, cfg.bb_growth_period);
    for iteration in 1..=cfg.max_iterations {
        if negotiation.overused_wires() == 0 {
            break;
        }
        negotiation.advance_costs(iteration)?;
        let widened_nets = widen_overused(ctx, &negotiation, &mut margins, &mut costs_to_go);
        #[cfg(feature = "router-profile")]
        {
            let plans = negotiation.plans.values().map(|planned| &planned.plan);
            profile::scan_overused_connections(ctx, iteration, &negotiation.state, plans);
            profile::begin_iteration(iteration, &negotiation.state);
        }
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
                let weights = sink_weights(timing.as_ref(), net)?;
                let plan = &negotiation.plans[&net].plan;
                let kept = cfg.rip_up.kept(ctx, &negotiation.state, plan, &weights);
                Ok(kept.map(|kept| Reroute {
                    kept,
                    order: weights.sink_order(),
                    weights,
                }))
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
            widened_nets,
            device_sinks: costs_to_go.values().map(NetTables::device_sinks).sum(),
            overused_wires: negotiation.overused_wires(),
            timing_refresh,
        };
        if cfg.verbose {
            log::info!(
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
        let congested = Congested::OverusedNodes(overused);
        return Err(RouterError::Congestion(cfg.max_iterations, congested));
    }
    let repair = match &mut timing {
        Some(timing) if !ctx.has_context_crossings() => repair_timing(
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
        timing: timing.map(TimingDriven::into_routed),
    })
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
        RouteScope::new(ctx, nets)?.attempt(ctx, |ctx, scope| negotiate(ctx, cfg, scope.nets()))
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
        negotiate(ctx, cfg, scope.nets()).map(|_| ())
    }
}
