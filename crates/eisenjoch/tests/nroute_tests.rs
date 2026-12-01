mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::chipdb::{PipId, WireId};
use eisenjoch::common::DelayT;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::{NetId, PortType};
use eisenjoch::router::common::{
    collect_routable_nets, collect_sink_wires, validate_all_routed, NegotiationCfg,
};
use eisenjoch::router::nroute::{DelaySource, NRouteCfg, NRouteReport, RipUp, TimingDrivenCfg};
use eisenjoch::router::{NRoute, Router, RouterError};
use eisenjoch::sta::{
    CritNorm, InterconnectModel, InterconnectStage, NetSink, PlacedEstimate, StaSession,
    NOTIONAL_CLASSLESS_PIPS,
};
use rstest::rstest;
use rustc_hash::FxHashMap;
use std::num::NonZeroU32;

// =====================================================================
// Config defaults
// =====================================================================

#[test]
fn default_config() {
    let cfg = NRouteCfg::default();
    assert_eq!(cfg.max_iterations, 50);
    assert!((cfg.negotiation.base_cost - 1.0).abs() < f64::EPSILON);
    assert!((cfg.negotiation.present_cost_multiplier - 2.0).abs() < f64::EPSILON);
    assert!((cfg.negotiation.history_cost_multiplier - 1.0).abs() < f64::EPSILON);
    assert!((cfg.negotiation.initial_present_cost - 1.0).abs() < f64::EPSILON);
    assert!((cfg.negotiation.present_cost_growth - 1.5).abs() < f64::EPSILON);
    assert_eq!(cfg.bb_margin, 3);
    assert!(!cfg.verbose);
    assert!(cfg.timing.is_none());
}

// RouterError display tests are in router1_tests.rs (shared enum).

// =====================================================================
// Integration: NRoute.route()
// =====================================================================

#[test]
fn route_nroute_empty_design() {
    let mut ctx = common::make_context();
    let cfg = NRouteCfg::default();
    let result = NRoute.route(&mut ctx, &cfg);
    assert!(result.is_ok());
}

#[test]
fn route_nroute_design_with_no_routable_nets() {
    let mut ctx = common::make_context();
    let net_name = ctx.id("no_driver");
    ctx.design.add_net(net_name);

    let cfg = NRouteCfg::default();
    let result = NRoute.route(&mut ctx, &cfg);
    assert!(result.is_ok());
}

#[test]
fn route_nroute_design_with_no_users() {
    let mut ctx = common::make_context();
    let lut_type = ctx.id("LUT6");
    let port = ctx.id("I0");

    let cell_name = ctx.id("driver");
    let cell_idx = ctx.design.add_cell(cell_name, lut_type);
    ctx.design.cell_edit(cell_idx).add_port(port, PortType::Out);
    ctx.bind_bel(BelId::new(0, 0), cell_idx, PlaceStrength::Placer);

    let net_name = ctx.id("driveronly");
    let net_idx = ctx.design.add_net(net_name);
    ctx.design.net_edit(net_idx).set_driver(cell_idx, port);

    let cfg = NRouteCfg::default();
    let result = NRoute.route(&mut ctx, &cfg);
    assert!(result.is_ok());
}

#[test]
fn route_nroute_same_pin_driver_and_sink() {
    let mut ctx = common::make_context();
    let lut_type = ctx.id("LUT6");
    let port_name = ctx.id("I0");

    let cell_name = ctx.id("cell_a");
    let cell_idx = ctx.design.add_cell(cell_name, lut_type);
    ctx.design
        .cell_edit(cell_idx)
        .add_port(port_name, PortType::Out);
    ctx.bind_bel(BelId::new(0, 0), cell_idx, PlaceStrength::Placer);

    let net_name = ctx.id("net_self");
    let net_idx = ctx.design.add_net(net_name);

    ctx.design.net_edit(net_idx).set_driver(cell_idx, port_name);
    ctx.design.net_edit(net_idx).add_user(cell_idx, port_name);

    let cfg = NRouteCfg::default();
    let result = NRoute.route(&mut ctx, &cfg);
    assert!(result.is_ok());
}

#[test]
fn route_nroute_via_trait() {
    let mut ctx = common::make_context();
    let cfg = NRouteCfg::default();
    NRoute
        .route(&mut ctx, &cfg)
        .expect("trait dispatch should work");
}

// =====================================================================
// Negotiation on a placed design
// =====================================================================

fn clocked_baseline(period_ps: Option<DelayT>) -> Context {
    let mut ctx = common::placed_npnr_baseline();
    if let Some(period_ps) = period_ps {
        let clk_buf = ctx
            .design
            .cell_by_name(ctx.id("clk_buf"))
            .expect("fixture has clk_buf");
        let clk = ctx
            .design
            .cell(clk_buf)
            .port_net(ctx.id("O"))
            .expect("clk_buf drives the clock");
        ctx.design.net_edit(clk).set_clock_constraint(period_ps);
    }
    ctx
}

fn route_baseline(ctx: &mut Context, cfg: &NRouteCfg) -> NRouteReport {
    let nets = collect_routable_nets(ctx);
    let report = NRoute
        .route_nets_report(ctx, cfg, &nets)
        .expect("negotiation converges");
    validate_all_routed(ctx).expect("every net is routed and no wire is shared");
    report
}

fn timing_cfg(timing: TimingDrivenCfg) -> NRouteCfg {
    NRouteCfg {
        timing: Some(timing),
        ..NRouteCfg::default()
    }
}

fn session(ctx: &Context, stage: InterconnectStage) -> StaSession {
    let model = InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS, PlacedEstimate::DelayTable)
        .expect("fixture chipdb has pip classes");
    StaSession::build(ctx, model, stage).expect("session builds the fixture")
}

fn routed_trees(ctx: &Context) -> Vec<FxHashMap<WireId, Option<PipId>>> {
    collect_routable_nets(ctx)
        .into_iter()
        .map(|net| {
            ctx.design
                .net(net)
                .wires
                .iter()
                .map(|(&wire, entry)| (wire, entry.pip))
                .collect()
        })
        .collect()
}

fn timed_sinks(ctx: &Context) -> Vec<NetSink> {
    collect_routable_nets(ctx)
        .into_iter()
        .flat_map(|net| {
            (0..ctx.design.net(net).users().len()).map(move |user| NetSink {
                net,
                user: u32::try_from(user).expect("user index fits in u32"),
            })
        })
        .collect()
}

#[rstest]
#[case::default_margin(3, 6, None)]
#[case::tight_margin(1, 6, None)]
#[case::tight_margin_growing_every_pass(1, 1, None)]
#[case::timing_driven_4ns(3, 6, Some(4000))]
fn negotiation_resolves_npnr_baseline_congestion(
    #[case] bb_margin: i32,
    #[case] bb_growth_period: u32,
    #[case] timed_period_ps: Option<DelayT>,
    #[values(RipUp::EveryConnection, RipUp::OverusedConnections)] rip_up: RipUp,
) {
    let mut ctx = clocked_baseline(timed_period_ps);
    let cfg = NRouteCfg {
        bb_margin,
        bb_growth_period: NonZeroU32::new(bb_growth_period).unwrap(),
        timing: timed_period_ps.map(|_| TimingDrivenCfg::default()),
        rip_up,
        ..NRouteCfg::default()
    };
    let report = route_baseline(&mut ctx, &cfg);
    let (first, last) = (report.iterations[0], *report.iterations.last().unwrap());
    assert!(first.overused_wires > 0, "the initial pass overuses wires");
    assert!(report.iterations.len() > 1, "negotiation replans");
    assert_eq!(last.overused_wires, 0);
}

#[rstest]
#[case::every_connection(RipUp::EveryConnection, |all, rerouted| rerouted == all)]
#[case::overused_connections(RipUp::OverusedConnections, |all, rerouted| (1..all).contains(&rerouted))]
fn each_pass_reroutes_the_connections_its_rip_up_names(
    #[case] rip_up: RipUp,
    #[case] expected: fn(usize, usize) -> bool,
) {
    let mut ctx = clocked_baseline(None);
    let cfg = NRouteCfg {
        rip_up,
        ..NRouteCfg::default()
    };
    let report = route_baseline(&mut ctx, &cfg);
    let all = report.iterations[0].rerouted_connections;
    assert!(report.iterations.len() > 1, "negotiation replans");
    for record in &report.iterations[1..] {
        assert!(
            expected(all, record.rerouted_connections),
            "{rip_up:?} rerouted {} of {all} connections",
            record.rerouted_connections
        );
    }
}

#[rstest]
#[case::fiftyfold(50.0)]
#[case::millionfold(1.0e6)]
#[case::unbounded(f64::MAX)]
fn present_cost_growth_past_the_edge_cost_limit_converges(#[case] present_cost_growth: f64) {
    let mut ctx = clocked_baseline(None);
    let cfg = NRouteCfg {
        negotiation: NegotiationCfg {
            present_cost_growth,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    };
    let report = route_baseline(&mut ctx, &cfg);
    assert!(report.iterations.len() > 1, "negotiation replans");
    assert_eq!(report.iterations.last().unwrap().overused_wires, 0);
}

#[rstest]
#[case::met_20ns(20000)]
#[case::failing_4ns(4000)]
fn zero_criticality_cap_routes_like_timing_off(#[case] period_ps: DelayT) {
    let mut off = clocked_baseline(Some(period_ps));
    route_baseline(&mut off, &NRouteCfg::default());
    let mut capped = clocked_baseline(Some(period_ps));
    let cap = TimingDrivenCfg {
        max_criticality: 0.0,
        ..TimingDrivenCfg::default()
    };
    route_baseline(&mut capped, &timing_cfg(cap));
    assert!(routed_trees(&off) == routed_trees(&capped));
}

#[test]
fn timing_driven_without_a_clock_is_rejected() {
    let mut ctx = clocked_baseline(None);
    let nets = collect_routable_nets(&ctx);
    assert!(matches!(
        NRoute.route_nets_report(&mut ctx, &timing_cfg(TimingDrivenCfg::default()), &nets),
        Err(RouterError::NoClock)
    ));
}

#[rstest]
#[case::failing_4ns(4000)]
#[case::failing_3ns(3000)]
fn criticality_refresh_equals_fresh_routed_build(#[case] period_ps: DelayT) {
    let mut ctx = clocked_baseline(Some(period_ps));
    let report = route_baseline(&mut ctx, &timing_cfg(TimingDrivenCfg::default()));
    let timing = report
        .timing
        .expect("a timing-driven run returns its session");
    let refreshed = timing.session();
    let fresh = session(&ctx, InterconnectStage::Routed);
    assert_eq!(refreshed.domains(), fresh.domains());
    for sink in timed_sinks(&ctx) {
        assert_eq!(
            refreshed.sink_timing(sink).unwrap(),
            fresh.sink_timing(sink).unwrap()
        );
        let bits = |session: &StaSession| {
            session
                .normalised_criticality(sink, CritNorm::RequiredTime)
                .unwrap()
                .map(f64::to_bits)
        };
        assert_eq!(bits(refreshed), bits(&fresh), "{sink:?}");
    }
}

#[test]
fn subset_route_keeps_placed_estimates_on_the_other_nets() {
    let mut ctx = clocked_baseline(Some(4000));
    let nets = collect_routable_nets(&ctx);
    let routed: Vec<NetId> = nets.iter().copied().step_by(2).collect();
    let report = NRoute
        .route_nets_report(&mut ctx, &timing_cfg(TimingDrivenCfg::default()), &routed)
        .expect("negotiation converges on the subset");
    let timing = report
        .timing
        .expect("a timing-driven run returns its session");
    let mut expected = session(&ctx, InterconnectStage::Placed);
    expected
        .update_nets(&ctx, InterconnectStage::Routed, &routed)
        .expect("routed nets have routed delays");
    for &net in &nets {
        let source = match routed.contains(&net) {
            true => DelaySource::Routed,
            false => DelaySource::Estimated,
        };
        assert_eq!(timing.delay_source(net).unwrap(), source);
    }
    for sink in timed_sinks(&ctx) {
        assert_eq!(
            timing.session().connection_delay(sink).ok(),
            expected.connection_delay(sink).ok(),
            "{sink:?}"
        );
    }
}

#[rstest]
#[case::failing_4ns(4000)]
#[case::failing_3ns(3000)]
fn timing_takes_a_detouring_critical_connection_to_its_fastest_route(#[case] period_ps: DelayT) {
    let placed_ctx = clocked_baseline(Some(period_ps));
    let placed = session(&placed_ctx, InterconnectStage::Placed);
    let routed_delays = |cfg: &NRouteCfg| {
        let mut ctx = clocked_baseline(Some(period_ps));
        route_baseline(&mut ctx, cfg);
        let routed = session(&ctx, InterconnectStage::Routed);
        move |sink: NetSink| routed.connection_delay(sink).unwrap().late_ps
    };
    let off = routed_delays(&NRouteCfg::default());
    let on = routed_delays(&timing_cfg(TimingDrivenCfg::default()));
    let critical: Vec<(NetSink, DelayT)> = timed_sinks(&placed_ctx)
        .into_iter()
        .filter(|&sink| placed.connection_delay(sink).is_ok())
        .filter(|&sink| {
            placed
                .normalised_criticality(sink, CritNorm::RequiredTime)
                .unwrap()
                .is_some_and(|crit| crit >= TimingDrivenCfg::default().max_criticality)
        })
        .map(|sink| (sink, placed.connection_delay(sink).unwrap().late_ps))
        .collect();
    assert!(
        critical
            .iter()
            .any(|&(sink, fastest)| off(sink) > fastest && on(sink) == fastest),
        "a critical connection that detours with timing off takes its fastest route with timing on"
    );
}

type Tree = FxHashMap<WireId, Option<PipId>>;

fn free_trees() -> Vec<(NetId, Tree)> {
    let mut ctx = clocked_baseline(None);
    route_baseline(&mut ctx, &NRouteCfg::default());
    let nets = collect_routable_nets(&ctx);
    nets.into_iter().zip(routed_trees(&ctx)).collect()
}

fn lock_at_user(ctx: &mut Context, net: NetId, tree: &Tree) {
    for (&wire, &pip) in tree {
        ctx.bind_wire(wire, net, PlaceStrength::User);
        if let Some(pip) = pip {
            ctx.bind_pip(pip, net, PlaceStrength::User);
        }
        ctx.design
            .net_edit(net)
            .add_wire(wire, pip, PlaceStrength::User);
    }
}

fn assert_user_locked(ctx: &Context, net: NetId, tree: &Tree) {
    let wires = &ctx.design.net(net).wires;
    for (&wire, &pip) in tree {
        let entry = wires
            .get(&wire)
            .unwrap_or_else(|| panic!("net {net:?} lost its User wire {wire:?}"));
        assert_eq!((entry.pip, entry.strength), (pip, PlaceStrength::User));
        assert_eq!(ctx.wire_binding(wire), Some((net, PlaceStrength::User)));
        if let Some(pip) = pip {
            let view = ctx.pip(pip);
            let binding = view.bound_net().map(|bound| bound.id());
            assert_eq!(
                (binding, view.strength()),
                (Some(net), Some(PlaceStrength::User))
            );
        }
    }
}

fn sink_arc(ctx: &Context, net: NetId, tree: &Tree, sink_wire: WireId) -> Tree {
    let chipdb = ctx.chipdb();
    let by_node: FxHashMap<WireId, (WireId, Option<PipId>)> = tree
        .iter()
        .map(|(&wire, &pip)| (chipdb.canonical_wire(wire), (wire, pip)))
        .collect();
    let mut arc = Tree::default();
    let mut node = chipdb.canonical_wire(sink_wire);
    loop {
        let (wire, pip) = by_node
            .get(&node)
            .copied()
            .unwrap_or_else(|| panic!("net {net:?} routes sink {sink_wire:?} to its source"));
        arc.insert(wire, pip);
        match pip {
            Some(pip) => node = chipdb.canonical_wire(chipdb.pip_src_wire(pip)),
            None => return arc,
        }
    }
}

#[rstest]
#[case::every_second_net(2)]
#[case::every_fifth_net(5)]
fn subset_route_keeps_user_locked_nets(#[case] lock_every: usize) {
    let trees = free_trees();
    let mut ctx = clocked_baseline(None);
    let (locked, free): (Vec<_>, Vec<_>) = trees
        .iter()
        .enumerate()
        .partition(|(index, _)| index % lock_every == 0);
    for (_, (net, tree)) in &locked {
        lock_at_user(&mut ctx, *net, tree);
    }
    let routed: Vec<NetId> = free.iter().map(|(_, (net, _))| *net).collect();
    NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &routed)
        .expect("the free nets route around the locked ones");
    for (_, (net, tree)) in &locked {
        assert_user_locked(&ctx, *net, tree);
        assert_eq!(ctx.design.net(*net).wires.len(), tree.len());
    }
    validate_all_routed(&ctx).expect("every net is routed and no wire is shared");
}

#[test]
fn subset_route_leaves_unlisted_nets_unrouted() {
    let mut ctx = clocked_baseline(None);
    let nets = collect_routable_nets(&ctx);
    let routed: Vec<NetId> = nets.iter().copied().step_by(2).collect();
    NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &routed)
        .expect("negotiation converges on the subset");
    for net in nets.iter().filter(|net| !routed.contains(net)) {
        assert!(ctx.design.net(*net).wires.is_empty(), "{net:?} was routed");
    }
}

#[rstest]
#[case::first_net(0)]
#[case::middle_net(40)]
#[case::late_net(117)]
fn subset_route_avoids_a_wire_bound_to_another_net(#[case] from: usize) {
    let trees = free_trees();
    let mut ctx = clocked_baseline(None);
    let interior_wire = |net: NetId, tree: &Tree| {
        let sinks = collect_sink_wires(&ctx, net);
        tree.iter()
            .filter_map(|(&wire, &pip)| pip.map(|_| wire))
            .filter(|wire| !sinks.contains(wire))
            .min_by_key(|wire| (wire.tile(), wire.index()))
    };
    let (index, target, interior) = trees
        .iter()
        .enumerate()
        .skip(from)
        .find_map(|(index, (net, tree))| interior_wire(*net, tree).map(|wire| (index, net, wire)))
        .expect("a free route from this index on has an interior wire");
    let (owner, _) = trees[(index + 1) % trees.len()];
    ctx.bind_wire(interior, owner, PlaceStrength::User);
    ctx.design
        .net_edit(owner)
        .add_wire(interior, None, PlaceStrength::User);
    NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &[*target])
        .expect("the target routes around the occupied wire");
    let chipdb = ctx.chipdb();
    let blocked = chipdb.canonical_wire(interior);
    assert!(ctx
        .design
        .net(*target)
        .wires
        .keys()
        .all(|&wire| chipdb.canonical_wire(wire) != blocked));
    assert_eq!(
        ctx.wire_binding(interior),
        Some((owner, PlaceStrength::User))
    );
}

#[rstest]
#[case::one_sink_locked(1, None)]
#[case::one_sink_locked_timing_driven(1, Some(4000))]
#[case::every_sink_locked(usize::MAX, None)]
fn route_keeps_user_arcs_of_partly_routed_nets(
    #[case] locked_sinks: usize,
    #[case] timed_period_ps: Option<DelayT>,
    #[values(RipUp::EveryConnection, RipUp::OverusedConnections)] rip_up: RipUp,
) {
    let trees = free_trees();
    let mut ctx = clocked_baseline(timed_period_ps);
    let arcs: Vec<(NetId, Tree)> = trees
        .iter()
        .filter_map(|(net, tree)| {
            let sinks = collect_sink_wires(&ctx, *net);
            (sinks.len() >= 2).then(|| {
                let arc = sinks
                    .iter()
                    .take(locked_sinks)
                    .flat_map(|&sink| sink_arc(&ctx, *net, tree, sink))
                    .collect();
                (*net, arc)
            })
        })
        .collect();
    assert!(!arcs.is_empty(), "the fixture has multi-sink nets");
    for (net, arc) in &arcs {
        lock_at_user(&mut ctx, *net, arc);
    }
    let cfg = NRouteCfg {
        timing: timed_period_ps.map(|_| TimingDrivenCfg::default()),
        rip_up,
        ..NRouteCfg::default()
    };
    NRoute
        .route(&mut ctx, &cfg)
        .expect("the router completes the partly routed nets");
    for (net, arc) in &arcs {
        assert_user_locked(&ctx, *net, arc);
    }
    validate_all_routed(&ctx).expect("every net is routed and no wire is shared");
}

// =====================================================================
// Constant nets: uphill search to the nearest matching constant wire
// =====================================================================

struct ConstModel;

impl eisenjoch::router::astar::PathCostModel for ConstModel {
    fn pip_cost(&self, ctx: &Context, pip: PipId) -> DelayT {
        eisenjoch::router::astar::default_pip_cost(ctx, pip)
    }
    fn wire_penalty(&self, _ctx: &Context, _wire: WireId) -> DelayT {
        100
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> DelayT {
        0
    }
}

#[rstest]
#[case("GND")]
#[case("VCC")]
fn a_constant_sink_routes_from_the_constant_wire_in_its_own_tile(#[case] const_wire: &str) {
    let ctx = common::make_example_context();
    let db = ctx.chipdb();
    let source = db
        .wires()
        .find(|&w| db.wire_name(w) == const_wire)
        .expect("the example fabric carries a constant wire in every tile");
    let const_value = { db.wire_info(source).const_value };
    let sink = db
        .wires()
        .find(|&w| db.wire_name(w) == "L0_I2" && w.tile() != source.tile())
        .expect("a LUT input in another tile");

    let is_goal = |ctx: &Context, wire: WireId| {
        eisenjoch::router::common::source_wire_const_value(ctx, wire) == const_value
    };
    let res = eisenjoch::router::astar::uphill_search_to(
        &ctx,
        &ConstModel,
        sink,
        is_goal,
        eisenjoch::router::astar::VisitBudget::Scaled,
    );

    let pips = res
        .path
        .expect("a constant sink is reachable from its own tile");
    assert!(!pips.is_empty());
    let reached = db.pip_src_wire(pips[0]);
    assert_eq!(
        db.wire_name(reached),
        const_wire,
        "the search stopped at a wire that is not the constant source"
    );
    assert_eq!(
        reached.tile(),
        sink.tile(),
        "the search left the sink's tile although it holds a constant wire"
    );
    assert!(
        res.trace.visit_count < 1_000,
        "the uphill search explored {} wires for a route inside one tile",
        res.trace.visit_count
    );
}
