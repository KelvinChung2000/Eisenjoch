mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::chipdb::{PipArc, PipId, WireId};
use eisenjoch::common::DelayT;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::metrics::{compute_bbox, BoundingBox};
use eisenjoch::netlist::{NetId, PortType};
use eisenjoch::router::negotiation::NegotiationCfg;
use eisenjoch::router::net::{
    collect_routable_nets, collect_sink_wires, resolve_source_wire, unroute_net,
};
use eisenjoch::router::nroute::{
    DelaySource, NRouteCfg, NRouteReport, RipUp, TimingDrivenCfg, PRIORITY_CRITICALITY,
};
use eisenjoch::router::raster::RasterRouterCfg;
use eisenjoch::router::search::astar::{arc_cost, default_pip_cost, PathCost};
use eisenjoch::router::validate::validate_all_routed;
use eisenjoch::router::{Congested, NRoute, RasterRouter, Router, RouterError};
use eisenjoch::sta::{
    CritNorm, InterconnectModel, InterconnectStage, NetSink, PlacedEstimate, StaSession,
    NOTIONAL_CLASSLESS_PIPS,
};
use rstest::rstest;
use rustc_hash::{FxHashMap, FxHashSet};
use std::num::NonZeroU32;

#[test]
fn default_config() {
    let cfg = NRouteCfg::default();
    assert_eq!(cfg.max_iterations, 50);
    assert!((cfg.negotiation.base_cost - 1.0).abs() < f64::EPSILON);
    assert!((cfg.negotiation.present_cost_multiplier - 1.0).abs() < f64::EPSILON);
    assert!((cfg.negotiation.history_cost_multiplier - 0.5).abs() < f64::EPSILON);
    assert!((cfg.negotiation.history_decay - 1.0).abs() < f64::EPSILON);
    assert!((cfg.negotiation.history_present_share - 0.6).abs() < f64::EPSILON);
    assert!((cfg.negotiation.initial_present_cost - 0.33).abs() < f64::EPSILON);
    assert!((cfg.negotiation.present_cost_growth - 1.5).abs() < f64::EPSILON);
    assert_eq!(cfg.rip_up, RipUp::OverusedConnections);
    assert_eq!(cfg.bb_margin, 3);
    assert!(!cfg.verbose);
    assert!(cfg.timing.is_none());
}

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

#[derive(Clone, Copy)]
struct Clocked {
    period_ps: DelayT,
    max_criticality: f64,
}

#[rstest]
#[case::default_margin(3, 6, None)]
#[case::tight_margin(1, 6, None)]
#[case::tight_margin_growing_every_pass(1, 1, None)]
#[case::single_tile_margin_growing_every_pass(0, 1, None)]
#[case::timing_driven_4ns(3, 6, Some(Clocked { period_ps: 4000, max_criticality: 0.99 }))]
#[case::timing_driven_4ns_criticality_0_999(3, 6, Some(Clocked { period_ps: 4000, max_criticality: 0.999 }))]
#[case::timing_driven_2ns_criticality_0_999(3, 6, Some(Clocked { period_ps: 2000, max_criticality: 0.999 }))]
fn negotiation_resolves_npnr_baseline_congestion(
    #[case] bb_margin: i32,
    #[case] bb_growth_period: u32,
    #[case] clocked: Option<Clocked>,
    #[values(RipUp::EveryConnection, RipUp::OverusedConnections)] rip_up: RipUp,
) {
    let mut ctx = clocked_baseline(clocked.map(|clocked| clocked.period_ps));
    let cfg = NRouteCfg {
        bb_margin,
        bb_growth_period: NonZeroU32::new(bb_growth_period).unwrap(),
        timing: clocked.map(|clocked| TimingDrivenCfg {
            max_criticality: clocked.max_criticality,
            ..TimingDrivenCfg::default()
        }),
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
#[case::tight_margin(1)]
#[case::default_margin(3)]
fn the_initial_pass_counts_each_overused_node_once(#[case] bb_margin: i32) {
    let mut ctx = clocked_baseline(None);
    let cfg = NRouteCfg {
        bb_margin,
        max_iterations: 0,
        ..NRouteCfg::default()
    };
    let nets = collect_routable_nets(&ctx);
    let mut holders: FxHashMap<WireId, usize> = FxHashMap::default();
    for &net in &nets {
        NRoute
            .route_nets_report(&mut ctx, &cfg, &[net])
            .expect("a net routed alone overuses nothing");
        for &wire in ctx.design.net(net).wires.keys() {
            *holders.entry(wire).or_default() += 1;
        }
        unroute_net(&mut ctx, net);
    }
    let overused_nodes = holders.values().filter(|&&nets| nets > 1).count();
    assert!(overused_nodes > 0, "the initial pass overuses nodes");
    let error = NRoute
        .route_nets_report(&mut ctx, &cfg, &nets)
        .expect_err("no negotiation pass follows the initial one");
    assert!(
        matches!(error, RouterError::Congestion(0, Congested::OverusedNodes(overused)) if overused == overused_nodes),
        "{error:?} against {overused_nodes} nodes that two nets hold alone"
    );
}

#[rstest]
fn a_sink_that_leaves_its_net_box_searches_the_device_in_every_later_pass(
    #[values(RipUp::EveryConnection, RipUp::OverusedConnections)] rip_up: RipUp,
) {
    let mut ctx = clocked_baseline(None);
    let cfg = NRouteCfg {
        bb_growth_period: NonZeroU32::MIN,
        rip_up,
        ..single_tile_cfg()
    };
    let report = route_baseline(&mut ctx, &cfg);
    let device_sinks: Vec<usize> = report.iterations.iter().map(|r| r.device_sinks).collect();
    assert!(device_sinks[0] > 0, "some sink leaves its box in pass 0");
    assert!(report.iterations.len() > 1, "negotiation replans");
    assert!(
        device_sinks.is_sorted(),
        "device sinks per pass {device_sinks:?}"
    );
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
        setup_repair_passes: 0,
        ..TimingDrivenCfg::default()
    };
    route_baseline(&mut capped, &timing_cfg(cap));
    assert!(routed_trees(&off) == routed_trees(&capped));
}

#[rstest]
#[case::untimed(NRouteCfg::default())]
#[case::timing_driven(timing_cfg(TimingDrivenCfg::default()))]
fn the_route_does_not_depend_on_the_thread_count(#[case] cfg: NRouteCfg) {
    let trees = [1, 2, 7].map(|threads| {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let mut ctx = clocked_baseline(Some(4000));
        let report = pool.install(|| route_baseline(&mut ctx, &cfg));
        assert!(report.iterations.len() > 1, "negotiation replans");
        routed_trees(&ctx)
    });
    assert!(trees[0] == trees[1] && trees[0] == trees[2]);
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

fn route_capped(max_criticality: f64) -> Result<NRouteReport, RouterError> {
    let mut ctx = clocked_baseline(Some(4000));
    let nets = collect_routable_nets(&ctx);
    let cfg = timing_cfg(TimingDrivenCfg {
        max_criticality,
        ..TimingDrivenCfg::default()
    });
    NRoute.route_nets_report(&mut ctx, &cfg, &nets)
}

fn criticality_range_cap(max_criticality: f64) -> f64 {
    let ctx = clocked_baseline(Some(4000));
    let unweighted_max_pip_cost = ctx
        .chipdb()
        .pips()
        .map(|pip| default_pip_cost(&ctx, pip))
        .max()
        .expect("the baseline chipdb has a pip");
    let delay_weight = 1.0 / (1.0 - max_criticality);
    match route_capped(max_criticality) {
        Err(RouterError::CriticalityRange {
            max_criticality: reported,
            weighted_max_pip_cost,
            max_allowed,
            ..
        }) => {
            assert_eq!(reported, max_criticality);
            assert_eq!(
                weighted_max_pip_cost,
                (f64::from(unweighted_max_pip_cost) * delay_weight).ceil()
            );
            max_allowed
        }
        other => panic!("max_criticality {max_criticality} gave {other:?}"),
    }
}

#[rstest]
#[case::two_nines(0.99, true)]
#[case::three_nines(0.999, true)]
#[case::six_nines(0.999999, true)]
#[case::eight_nines(0.99999999, false)]
#[case::ten_nines(0.9999999999, false)]
fn a_criticality_cap_that_weights_a_pip_past_the_edge_cost_limit_is_rejected_before_routing(
    #[case] max_criticality: f64,
    #[case] converges: bool,
) {
    match converges {
        true => assert_eq!(
            route_capped(max_criticality)
                .expect("negotiation converges")
                .iterations
                .last()
                .unwrap()
                .overused_wires,
            0
        ),
        false => {
            assert!((0.999999..max_criticality).contains(&criticality_range_cap(max_criticality)))
        }
    }
}

#[rstest]
#[case::at_the_cap(|cap: f64| cap, false)]
#[case::one_step_above_the_cap(f64::next_up, true)]
fn the_criticality_cap_a_rejection_names_is_the_largest_one_accepted(
    #[case] offset: fn(f64) -> f64,
    #[case] rejected: bool,
) {
    let max_criticality = offset(criticality_range_cap(0.99999999));
    let result = route_capped(max_criticality);
    assert_eq!(
        matches!(result, Err(RouterError::CriticalityRange { .. })),
        rejected,
        "max_criticality {max_criticality} gave {result:?}"
    );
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

const SHORTEST_CRITICAL_PATH_NS: f64 = 6.8;

fn signed_off_critical_path_ns(
    period_ps: DelayT,
    rip_up: RipUp,
    max_criticality: f64,
    setup_repair_passes: usize,
) -> f64 {
    let mut ctx = clocked_baseline(Some(period_ps));
    let cfg = NRouteCfg {
        rip_up,
        ..timing_cfg(TimingDrivenCfg {
            max_criticality,
            setup_repair_passes,
            ..TimingDrivenCfg::default()
        })
    };
    route_baseline(&mut ctx, &cfg);
    let wns_ns = session(&ctx, InterconnectStage::Routed).domains()[0].wns_ns;
    f64::from(period_ps) / 1000.0 - wns_ns
}

#[rstest]
#[case::failing_6ns(6000)]
#[case::failing_4ns(4000)]
#[case::failing_2ns(2000)]
fn negotiation_alone_reaches_the_shortest_critical_path(
    #[case] period_ps: DelayT,
    #[values(RipUp::EveryConnection, RipUp::OverusedConnections)] rip_up: RipUp,
) {
    let cap = TimingDrivenCfg::default().max_criticality;
    assert!(cap >= PRIORITY_CRITICALITY);
    let path_ns = signed_off_critical_path_ns(period_ps, rip_up, cap, 0);
    assert!(
        (path_ns - SHORTEST_CRITICAL_PATH_NS).abs() < 1e-9,
        "negotiation leaves a critical path of {path_ns} ns"
    );
}

#[rstest]
#[case::failing_6ns(6000)]
#[case::failing_4ns(4000)]
#[case::failing_2ns(2000)]
fn setup_repair_shortens_the_critical_path_of_a_route_without_priority(
    #[case] period_ps: DelayT,
    #[values(RipUp::EveryConnection, RipUp::OverusedConnections)] rip_up: RipUp,
) {
    let cap = 0.9;
    assert!(cap < PRIORITY_CRITICALITY);
    let path_ns = |passes| signed_off_critical_path_ns(period_ps, rip_up, cap, passes);
    let (off, on) = (path_ns(0), path_ns(10));
    assert!(on < off, "a critical path of {off} ns becomes {on} ns");
}

#[test]
fn a_design_that_meets_timing_is_not_repaired() {
    let mut ctx = clocked_baseline(Some(20_000));
    let report = route_baseline(&mut ctx, &timing_cfg(TimingDrivenCfg::default()));
    assert_eq!(report.repair, None);
}

#[rstest]
#[case::off(false)]
#[case::on(true)]
fn the_hold_fix_clears_hold_that_clock_skew_breaks(#[case] hold_fix: bool) {
    let mut ctx = clocked_baseline(Some(20_000));
    let table = common::odd_columns_capture_late(&ctx, 2000);
    ctx.set_clock_skew(table)
        .expect("the table fits the chipdb");
    let cfg = timing_cfg(TimingDrivenCfg {
        hold_fix,
        ..TimingDrivenCfg::default()
    });
    route_baseline(&mut ctx, &cfg);
    let ideal = session(&ctx, InterconnectStage::Routed);
    assert_eq!(ideal.hold_domains()[0].failing_endpoints, 0);
    let signed_off = ideal.with_clock_skew(&ctx).expect("the table covers it");
    assert_eq!(
        signed_off.hold_domains()[0].failing_endpoints == 0,
        hold_fix
    );
}

#[rstest]
#[case::off(false)]
#[case::on(true)]
fn the_hold_fix_clears_hold_within_setup_slack(#[case] hold_fix: bool) {
    let mut ctx = clocked_baseline(Some(20_000));
    ctx.design.sdc = "set_clock_uncertainty -hold 1 [all_clocks]\n".to_owned();
    let cfg = timing_cfg(TimingDrivenCfg {
        hold_fix,
        ..TimingDrivenCfg::default()
    });
    route_baseline(&mut ctx, &cfg);
    let signed_off = session(&ctx, InterconnectStage::Routed);
    assert_eq!(
        signed_off.hold_domains()[0].failing_endpoints == 0,
        hold_fix
    );
    assert_eq!(signed_off.domains()[0].failing_endpoints, 0);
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
        let sinks = collect_sink_wires(&ctx, net).expect("every sink has a wire");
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
            let sinks = collect_sink_wires(&ctx, *net).expect("every sink has a wire");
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

struct DetourModel {
    avoid: WireId,
}

impl eisenjoch::router::search::astar::PathCostModel for DetourModel {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        arc_cost(ctx, arc)
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
        0
    }
    fn is_blocked(&self, _ctx: &Context, wire: WireId) -> bool {
        wire == self.avoid
    }
}

fn constant_detour_nearest_the_sink(ctx: &Context, arc: &Tree, sink_wire: WireId) -> Tree {
    let chipdb = ctx.chipdb();
    let const_value = eisenjoch::router::net::source_wire_const_value(
        ctx,
        arc.iter()
            .find_map(|(&wire, pip)| pip.is_none().then_some(wire))
            .expect("an arc starts at its constant wire"),
    );
    let mut steps: Vec<(WireId, PipId)> = Vec::new();
    let mut wire = sink_wire;
    while let Some(pip) = arc[&wire] {
        steps.push((wire, pip));
        wire = chipdb.pip_src_wire(pip);
    }
    let is_constant = |ctx: &Context, wire: WireId| {
        eisenjoch::router::net::source_wire_const_value(ctx, wire) == const_value
    };
    let constant_goal = |ctx: &Context, wire: WireId| {
        is_constant(ctx, wire).then_some(eisenjoch::router::search::astar::UphillGoal::Claimed)
    };
    steps
        .into_iter()
        .filter(|&(wire, _)| wire != sink_wire)
        .find_map(|(wire, arc_pip)| {
            let graph = chipdb.routing_graph();
            graph
                .uphill_of(wire)
                .map(|arc| arc.pip)
                .filter(|&pip| pip != arc_pip)
                .find_map(|pip| {
                    let feeder = chipdb.pip_src_wire(pip);
                    let feed = match is_constant(ctx, feeder) {
                        true => Vec::new(),
                        false => {
                            eisenjoch::router::search::astar::uphill_search_to(
                                ctx,
                                &DetourModel { avoid: wire },
                                feeder,
                                constant_goal,
                                eisenjoch::router::search::astar::VisitBudget::Unbounded,
                            )
                            .path?
                        }
                    };
                    let root = feed
                        .first()
                        .map_or(feeder, |&first| chipdb.pip_src_wire(first));
                    Some(
                        std::iter::once((root, None))
                            .chain(
                                feed.iter()
                                    .map(|&step| (chipdb.pip_dst_wire(step), Some(step))),
                            )
                            .chain(std::iter::once((wire, Some(pip))))
                            .collect(),
                    )
                })
        })
        .expect("some wire of the arc has a second feeder reachable from a constant wire")
}

fn assert_one_driver_per_wire(ctx: &Context, net: NetId) {
    let chipdb = ctx.chipdb();
    let recorded: FxHashMap<WireId, PipId> = ctx
        .design
        .net(net)
        .wires
        .iter()
        .filter_map(|(&wire, entry)| entry.pip.map(|pip| (wire, pip)))
        .collect();
    let bound: Vec<PipId> = ctx
        .pips()
        .filter(|pip| pip.bound_net().is_some_and(|owner| owner.id() == net))
        .map(|pip| pip.id())
        .collect();
    for &pip in &bound {
        assert_eq!(
            recorded.get(&chipdb.pip_dst_wire(pip)),
            Some(&pip),
            "net {net:?} binds pip {pip:?} but records another driver of its wire"
        );
    }
    assert_eq!(bound.len(), recorded.len());
}

#[rstest]
fn a_constant_sink_joins_the_tree_its_net_already_holds(
    #[values(RipUp::EveryConnection, RipUp::OverusedConnections)] rip_up: RipUp,
) {
    let mut free = clocked_baseline(None);
    let net = free
        .design
        .net_by_name(free.id("$PACKER_GND"))
        .expect("the fixture has a GND net");
    NRoute
        .route_nets_report(&mut free, &NRouteCfg::default(), &[net])
        .expect("the GND net routes alone");
    let tree: Tree = free
        .design
        .net(net)
        .wires
        .iter()
        .map(|(&wire, entry)| (wire, entry.pip))
        .collect();
    let sink_wire = collect_sink_wires(&free, net).expect("every sink has a wire")[0];
    let arc = sink_arc(&free, net, &tree, sink_wire);
    let detour = constant_detour_nearest_the_sink(&free, &arc, sink_wire);

    let mut ctx = clocked_baseline(None);
    lock_at_user(&mut ctx, net, &detour);
    NRoute
        .route_nets_report(
            &mut ctx,
            &NRouteCfg {
                rip_up,
                ..NRouteCfg::default()
            },
            &[net],
        )
        .expect("the GND net routes around its locked tree");
    assert_user_locked(&ctx, net, &detour);
    assert_one_driver_per_wire(&ctx, net);
}

struct ConstModel;

impl eisenjoch::router::search::astar::PathCostModel for ConstModel {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        arc_cost(ctx, arc)
    }
    fn wire_penalty(&self, _ctx: &Context, _wire: WireId) -> DelayT {
        100
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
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
        (eisenjoch::router::net::source_wire_const_value(ctx, wire) == const_value)
            .then_some(eisenjoch::router::search::astar::UphillGoal::Claimed)
    };
    let res = eisenjoch::router::search::astar::uphill_search_to(
        &ctx,
        &ConstModel,
        sink,
        is_goal,
        eisenjoch::router::search::astar::VisitBudget::Scaled,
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

struct CongestedFeeder {
    congested: WireId,
}

impl eisenjoch::router::search::astar::PathCostModel for CongestedFeeder {
    fn pip_cost(&self, _ctx: &Context, _arc: &PipArc) -> DelayT {
        1
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        match wire == self.congested {
            true => 1_000,
            false => 10,
        }
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
        0
    }
}

#[rstest]
fn an_uphill_search_reuses_a_held_goal_before_claiming_a_root(#[values(0, 1)] held_feeder: usize) {
    let ctx = common::make_example_context();
    let db = ctx.chipdb();
    let sink = db
        .wires()
        .find(|&w| db.wire_name(w) == "L0_I2")
        .expect("the example fabric has a LUT input");
    let mut feeders: Vec<WireId> = Vec::new();
    let graph = db.routing_graph();
    for arc in graph.uphill_of(sink) {
        let feeder = graph.wire(arc.node);
        if ctx.check_pip_avail(arc.pip) && !feeders.contains(&feeder) {
            feeders.push(feeder);
        }
    }
    assert!(feeders.len() >= 2, "the LUT input has two feeders");
    let held = feeders[held_feeder];
    let claimed = feeders[1 - held_feeder];

    let is_goal = |_ctx: &Context, wire: WireId| match wire {
        w if w == held => Some(eisenjoch::router::search::astar::UphillGoal::Held),
        w if w == claimed => Some(eisenjoch::router::search::astar::UphillGoal::Claimed),
        _ => None,
    };
    let res = eisenjoch::router::search::astar::uphill_search_to(
        &ctx,
        &CongestedFeeder { congested: held },
        sink,
        is_goal,
        eisenjoch::router::search::astar::VisitBudget::Unbounded,
    );

    let pips = res.path.expect("both feeders reach the sink in one pip");
    assert_eq!(
        db.pip_src_wire(pips[0]),
        held,
        "the search claimed a new root although the net already holds a feeder"
    );
}

const LOGIC_TILE: (i32, i32) = (4, 4);

fn logic_bel(ctx: &Context, name: &str) -> BelId {
    let chipdb = ctx.chipdb();
    let tile = chipdb.tile_by_xy(LOGIC_TILE.0, LOGIC_TILE.1);
    chipdb
        .bels()
        .find(|&bel| bel.tile() == tile && chipdb.bel_name(bel) == name)
        .unwrap_or_else(|| panic!("logic tile has BEL {name}"))
}

/// Two LUT6s in one tile, the first's `F` driving the second's `I[input]`.
/// `F` reaches only the inputs whose switch wire it drives without leaving
/// the tile, so every other input needs a pip in a neighbouring tile.
fn same_tile_lut_pair(input: usize) -> (Context, NetId) {
    let mut ctx = common::make_example_context();
    let driver = common::add_cell(&mut ctx, "driver", "LUT6");
    let reader = common::add_cell(&mut ctx, "reader", "LUT6");
    for (cell, bel) in [(driver, "L0_LUT"), (reader, "L1_LUT")] {
        let bel = logic_bel(&ctx, bel);
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
    }
    let net = common::add_net(&mut ctx, "f");
    common::drive(&mut ctx, net, driver, "F");
    common::sink(&mut ctx, net, reader, &format!("I[{input}]"));
    (ctx, net)
}

fn single_tile_cfg() -> NRouteCfg {
    NRouteCfg {
        bb_margin: 0,
        ..NRouteCfg::default()
    }
}

#[rstest]
#[case::input_on_the_driver_switch(0, false)]
#[case::input_off_the_driver_switch(1, true)]
#[case::last_input_off_the_driver_switch(5, true)]
fn a_sink_with_no_path_in_its_net_box_routes_outside_it(
    #[case] input: usize,
    #[case] leaves_box: bool,
) {
    let (mut ctx, net) = same_tile_lut_pair(input);
    let cfg = single_tile_cfg();
    let report = NRoute
        .route_nets_report(&mut ctx, &cfg, &[net])
        .expect("the sink has a path on the device");
    validate_all_routed(&ctx).expect("the net is routed");
    let chipdb = ctx.chipdb();
    let net_box = compute_bbox(&ctx, net, cfg.bb_margin);
    let outside = ctx
        .design
        .net(net)
        .wires
        .values()
        .filter_map(|entry| entry.pip)
        .any(|pip| {
            let (x, y) = chipdb.tile_xy(pip.tile());
            !net_box.contains(x, y)
        });
    assert_eq!(outside, leaves_box);
    assert_eq!(report.iterations[0].device_sinks, usize::from(leaves_box));
}

fn corner_gnd_to_logic_tile() -> (Context, NetId) {
    let mut ctx = common::make_example_context();
    let driver = common::add_cell(&mut ctx, "gnd", "GND_DRV");
    let reader = common::add_cell(&mut ctx, "reader", "LUT6");
    let corner = ctx.chipdb().tile_by_xy(0, 0);
    let gnd_drv = ctx
        .chipdb()
        .bels()
        .find(|&bel| bel.tile() == corner && ctx.chipdb().bel_name(bel) == "GND_DRV")
        .expect("the corner tile has a GND_DRV BEL");
    assert!(ctx.bind_bel(gnd_drv, driver, PlaceStrength::Placer));
    let lut = logic_bel(&ctx, "L0_LUT");
    assert!(ctx.bind_bel(lut, reader, PlaceStrength::Placer));
    let net = common::add_net(&mut ctx, "tie");
    common::drive(&mut ctx, net, driver, "GND");
    common::sink(&mut ctx, net, reader, "I[0]");
    (ctx, net)
}

fn block_constant_wires_in_box(ctx: &mut Context, net: NetId, net_box: BoundingBox) {
    let chipdb = ctx.chipdb();
    let source = resolve_source_wire(ctx, net)
        .expect("the driver is placed")
        .expect("the net has a driver");
    let const_value = chipdb.wire_info(source).const_value;
    let blocked: Vec<WireId> = chipdb
        .wires()
        .map(|wire| chipdb.canonical_wire(wire))
        .filter(|&wire| wire != source && chipdb.wire_info(wire).const_value == const_value)
        .filter(|&wire| {
            let (x, y) = chipdb.tile_xy(wire.tile());
            net_box.contains(x, y)
        })
        .collect();
    assert!(!blocked.is_empty(), "the box holds constant wires to block");
    let blocker = common::add_net(ctx, "blocker");
    for wire in blocked {
        ctx.bind_wire(wire, blocker, PlaceStrength::User);
        ctx.design
            .net_edit(blocker)
            .add_wire(wire, None, PlaceStrength::User);
    }
}

#[rstest]
#[case::constant_wire_in_the_box(false)]
#[case::constant_wires_in_the_box_bound_elsewhere(true)]
fn a_constant_sink_with_no_path_in_its_net_box_routes_outside_it(#[case] leaves_box: bool) {
    let (mut ctx, net) = corner_gnd_to_logic_tile();
    let cfg = single_tile_cfg();
    let net_box = compute_bbox(&ctx, net, cfg.bb_margin);
    if leaves_box {
        block_constant_wires_in_box(&mut ctx, net, net_box);
    }
    let report = NRoute
        .route_nets_report(&mut ctx, &cfg, &[net])
        .expect("the sink has a path from a constant wire on the device");
    let chipdb = ctx.chipdb();
    let outside = ctx
        .design
        .net(net)
        .wires
        .values()
        .filter_map(|entry| entry.pip)
        .any(|pip| {
            let (x, y) = chipdb.tile_xy(pip.tile());
            !net_box.contains(x, y)
        });
    assert_eq!(outside, leaves_box);
    assert_eq!(report.iterations[0].device_sinks, usize::from(leaves_box));
}

fn block_sink_feeders(ctx: &mut Context, nets: &[NetId]) {
    let graph = ctx.chipdb().routing_graph();
    let mut feeders = FxHashSet::default();
    for &net in nets {
        for sink in collect_sink_wires(ctx, net).expect("every sink has a wire") {
            feeders.extend(graph.uphill_of(sink).map(|arc| graph.wire(arc.node)));
        }
    }
    assert!(!feeders.is_empty(), "the sinks have feeders to block");
    let blocker = common::add_net(ctx, "blocker");
    for wire in feeders {
        ctx.bind_wire(wire, blocker, PlaceStrength::User);
        ctx.design
            .net_edit(blocker)
            .add_wire(wire, None, PlaceStrength::User);
    }
}

#[rstest]
#[case::single_tile_box(0)]
#[case::default_margin(3)]
fn a_sink_with_no_path_on_the_device_fails_with_no_path(#[case] bb_margin: i32) {
    let (mut ctx, net) = same_tile_lut_pair(1);
    block_sink_feeders(&mut ctx, &[net]);
    let cfg = NRouteCfg {
        bb_margin,
        ..NRouteCfg::default()
    };
    let error = NRoute
        .route_nets_report(&mut ctx, &cfg, &[net])
        .expect_err("every feeder of the sink is bound to another net");
    assert!(matches!(error, RouterError::NoPath(_)), "{error:?}");
}

#[rstest]
#[case::lowest_net_first(false)]
#[case::lowest_net_last(true)]
fn the_initial_pass_names_the_lowest_net_with_no_path(#[case] reversed: bool) {
    let (mut ctx, first) = same_tile_lut_pair(1);
    let driver = common::add_cell(&mut ctx, "driver2", "LUT6");
    let reader = common::add_cell(&mut ctx, "reader2", "LUT6");
    for (cell, bel) in [(driver, "L2_LUT"), (reader, "L3_LUT")] {
        let bel = logic_bel(&ctx, bel);
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
    }
    let second = common::add_net(&mut ctx, "g");
    common::drive(&mut ctx, second, driver, "F");
    common::sink(&mut ctx, second, reader, "I[1]");
    block_sink_feeders(&mut ctx, &[first, second]);
    let mut nets = [first, second];
    if reversed {
        nets.reverse();
    }
    let error = NRoute
        .route_nets_report(&mut ctx, &NRouteCfg::default(), &nets)
        .expect_err("every feeder of both sinks is bound to another net");
    let lowest = ctx.name_of(ctx.net(first.min(second)).name_id()).to_owned();
    assert!(
        matches!(&error, RouterError::NoPath(net) if *net == lowest),
        "{error:?} against the lowest net {lowest}"
    );
}

#[derive(Clone, Copy, Debug)]
enum RouterKind {
    NRoute,
    Raster,
}

#[rstest]
fn a_user_pin_with_no_bel_wire_fails_the_route(
    #[values(RouterKind::NRoute, RouterKind::Raster)] router: RouterKind,
) {
    let mut ctx = common::placed_npnr_baseline();
    let net = collect_routable_nets(&ctx)
        .into_iter()
        .find(|&net| !ctx.name_of(ctx.design.net(net).name).starts_with("$PACKER"))
        .expect("the fixture has a logic net");
    let cell = ctx.net(net).users()[0].cell;
    common::sink(&mut ctx, net, cell, "NO_SUCH_PIN");
    let error = match router {
        RouterKind::NRoute => NRoute.route_nets(&mut ctx, &NRouteCfg::default(), &[net]),
        RouterKind::Raster => {
            RasterRouter.route_nets(&mut ctx, &RasterRouterCfg::default(), &[net])
        }
    }
    .expect_err("a sink with no wire cannot be routed");
    let message = error.to_string();
    for name in [
        ctx.name_of(ctx.design.net(net).name),
        ctx.name_of(ctx.design.cell(cell).name),
        "NO_SUCH_PIN",
    ] {
        assert!(message.contains(name), "{name} not in: {message}");
    }
}

#[derive(Clone, Copy, Debug)]
enum Corruption {
    SecondPipIntoARoutedWire,
    ListedPipDrivesAnotherWire,
}

fn is_free(ctx: &Context, pip: PipId) -> bool {
    ctx.pip(pip).bound_net().is_none() && ctx.check_pip_avail(pip)
}

fn corrupt(ctx: &mut Context, corruption: Corruption) {
    let chipdb = ctx.chipdb();
    let free_sibling = |wire: WireId, held: PipId| {
        let graph = chipdb.routing_graph();
        match corruption {
            Corruption::SecondPipIntoARoutedWire => graph
                .uphill_of(wire)
                .map(|arc| arc.pip)
                .find(|&pip| pip != held && is_free(ctx, pip)),
            Corruption::ListedPipDrivesAnotherWire => graph
                .downhill_of(chipdb.pip_src_wire(held))
                .find(|arc| {
                    let dst = graph.wire(arc.node);
                    dst != wire && ctx.wire_binding(dst).is_none() && is_free(ctx, arc.pip)
                })
                .map(|arc| arc.pip),
        }
    };
    let (net, wire, held, sibling) = collect_routable_nets(ctx)
        .into_iter()
        .find_map(|net| {
            ctx.design.net(net).wires.iter().find_map(|(&wire, entry)| {
                let held = entry.pip?;
                free_sibling(wire, held).map(|sibling| (net, wire, held, sibling))
            })
        })
        .expect("some routed pip has a free sibling");
    ctx.bind_pip(sibling, net, PlaceStrength::Strong);
    if let Corruption::ListedPipDrivesAnotherWire = corruption {
        ctx.unbind_pip(held);
        ctx.design
            .net_edit(net)
            .add_wire(wire, Some(sibling), PlaceStrength::Strong);
    }
}

#[rstest]
#[case::second_pip_into_a_routed_wire(Corruption::SecondPipIntoARoutedWire, "drive wire")]
#[case::listed_pip_drives_another_wire(Corruption::ListedPipDrivesAnotherWire, "drives wire")]
fn the_validator_rejects_a_pip_that_drives_no_listed_wire(
    #[case] corruption: Corruption,
    #[case] expected: &str,
) {
    let mut ctx = clocked_baseline(None);
    NRoute
        .route(&mut ctx, &NRouteCfg::default())
        .expect("the baseline routes");
    validate_all_routed(&ctx).expect("a routed tree is valid");
    corrupt(&mut ctx, corruption);
    let error = validate_all_routed(&ctx).expect_err("the corrupt tree is rejected");
    assert!(error.to_string().contains(expected), "{error}");
}

#[test]
fn a_source_wire_another_net_holds_fails_before_any_net_binds() {
    let mut ctx = clocked_baseline(None);
    let nets = collect_routable_nets(&ctx);
    let (owner, victim) = (nets[0], *nets.last().expect("the fixture has nets"));
    let source = resolve_source_wire(&ctx, victim)
        .expect("the victim's driver is placed")
        .expect("the victim has a driver");
    ctx.bind_wire(source, owner, PlaceStrength::User);
    ctx.design
        .net_edit(owner)
        .add_wire(source, None, PlaceStrength::User);

    let error = NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &nets)
        .expect_err("the victim's source wire belongs to another net");
    let message = error.to_string();
    for net in [owner, victim] {
        let name = ctx.name_of(ctx.design.net(net).name);
        assert!(message.contains(name), "{name} not in: {message}");
    }
    let bound: Vec<NetId> = nets
        .iter()
        .copied()
        .filter(|&net| ctx.design.net(net).wires.len() > usize::from(net == owner))
        .collect();
    assert_eq!(bound, Vec::<NetId>::new(), "no net binds a route");
}

#[test]
fn a_repeated_net_fails_the_route() {
    let mut ctx = clocked_baseline(None);
    let net = collect_routable_nets(&ctx)
        .into_iter()
        .find(|&net| ctx.design.net(net).users().len() >= 2)
        .expect("the fixture has a net with two users");
    let error = NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &[net, net])
        .expect_err("a net is routed once");
    let name = ctx.name_of(ctx.design.net(net).name);
    assert!(error.to_string().contains(name), "{name} not in: {error}");
    assert!(ctx.design.net(net).wires.is_empty());
}
