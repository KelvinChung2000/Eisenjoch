mod common;

use std::fmt::Write;

use common::{add_cell, add_net, drive, fixture_context, sink};

use eisenjoch::chipdb::testutil::{make_test_chipdb_with_wire_rc, Neighbours, SyntheticWireRc};
use eisenjoch::chipdb::{BelId, PipId, TimingValue, WireId};
use eisenjoch::common::{ClockEdge, DelayT, PlaceStrength};
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, CellPin, NetId, Property};
use eisenjoch::output::report_json::pnr_report;
use eisenjoch::report::{CheckSummary, ClockPair, PnrReport, Severity};
use eisenjoch::router::net::{bind_net_tree, unroute_net};
use eisenjoch::router::nroute::NRouteCfg;
use eisenjoch::router::{NRoute, Router};
use eisenjoch::sta::{
    apply_sdc, register_clock_nets, routed_back_annotation, ArcTiming, ClasslessPips, ClockId,
    ClockModel, ClockSkewTable, CritNorm, DelayBounds, InterconnectError, InterconnectModel,
    InterconnectStage, IopathDelay, NetSink, NextCyclePoint, PairBudget, PathPoint, PinRef,
    RegisterSide, SinkTiming, StaBuildError, StaSession, StaSessionError, TimingCheck,
    TimingReport, UncheckedEndpoints, Untimed,
};
use rstest::rstest;
use ruststa::engine::incr::SessionNodeKey;

const SLACK_TOLERANCE_NS: f64 = 1e-9;
const LOGIC_TILE: (i32, i32) = (3, 3);
const DETOUR_TILE: (i32, i32) = (2, 4);
const MOVED_LUT_TILE: (i32, i32) = (4, 4);
const CLOCK_PAD_TILE: (i32, i32) = (1, 0);
const OUTPUT_PAD_TILE: (i32, i32) = (9, 3);
const INPUT_PAD_TILE: (i32, i32) = (9, 4);
const CAPTURE_SLICE: usize = 3;

const CLK_TO_Q: DelayBounds = DelayBounds {
    early_ps: 120,
    late_ps: 200,
};
const SETUP_PS: DelayT = 150;
const HOLD_PS: DelayT = 25;
const SWINPUT_PIP_PS: DelayT = 80;
const SWNEIGH_PIP_PS: DelayT = 120;
const NOTIONAL_PIP_PS: DelayT = 100;

const NOTIONAL: ClasslessPips = ClasslessPips::Notional(DelayBounds {
    early_ps: NOTIONAL_PIP_PS,
    late_ps: NOTIONAL_PIP_PS,
});

fn lut_input_to_f(input: usize) -> DelayBounds {
    let input = DelayT::try_from(input).expect("LUT input index is small");
    DelayBounds {
        early_ps: 100 + 10 * input,
        late_ps: 150 + 15 * input,
    }
}

fn bel_at(ctx: &Context, (x, y): (i32, i32), name: &str) -> BelId {
    let tile = ctx.chipdb().tile_by_xy(x, y);
    ctx.chipdb()
        .bels()
        .find(|&bel| bel.tile() == tile && ctx.chipdb().bel_name(bel) == name)
        .unwrap_or_else(|| panic!("tile ({x}, {y}) has BEL {name}"))
}

fn wire_at(ctx: &Context, (x, y): (i32, i32), name: &str) -> WireId {
    let tile = ctx.chipdb().tile_by_xy(x, y);
    ctx.chipdb()
        .tile_wires()
        .find(|&wire| wire.tile() == tile && ctx.chipdb().wire_name(wire) == name)
        .unwrap_or_else(|| panic!("tile ({x}, {y}) has wire {name}"))
}

fn pip_at(ctx: &Context, tile: (i32, i32), src: &str, dst: &str) -> PipId {
    let chipdb = ctx.chipdb();
    let src_wire = wire_at(ctx, tile, src);
    chipdb
        .routing_graph()
        .downhill_of(src_wire)
        .map(|arc| arc.pip)
        .filter(|pip| pip.tile() == src_wire.tile())
        .find(|&pip| {
            let dst_wire = chipdb.pip_dst_wire(pip);
            dst_wire.tile() == src_wire.tile() && chipdb.wire_name(dst_wire) == dst
        })
        .unwrap_or_else(|| panic!("tile {tile:?} has pip {src} -> {dst}"))
}

fn capture_register(ctx: &Context) -> CellId {
    ctx.design
        .cell_by_name(ctx.id("capture"))
        .expect("chain has a capture register")
}

fn place(ctx: &mut Context, cell: CellId, tile: (i32, i32), bel: &str) {
    let bel = bel_at(ctx, tile, bel);
    assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
}

struct Chain {
    clk: NetId,
    q: NetId,
    d: NetId,
    lut: CellId,
    lut_input: usize,
}

impl Chain {
    fn q_sink(&self) -> NetSink {
        NetSink {
            net: self.q,
            user: 0,
        }
    }

    fn d_sink(&self) -> NetSink {
        NetSink {
            net: self.d,
            user: 0,
        }
    }
}

fn placed_chain(ctx: &mut Context, launch_slice: usize, period_ps: DelayT) -> Chain {
    placed_chain_capturing_in(ctx, launch_slice, period_ps, "capture")
}

fn placed_chain_capturing_in(
    ctx: &mut Context,
    launch_slice: usize,
    period_ps: DelayT,
    capture_name: &str,
) -> Chain {
    let lut_input = (2 * launch_slice + 1) % 6;
    let clk = add_net(ctx, "clk");
    ctx.design.net_edit(clk).set_clock_constraint(period_ps);
    let pad = add_cell(ctx, "$io$clk", "IOB");
    drive(ctx, clk, pad, "O");
    place(ctx, pad, CLOCK_PAD_TILE, "IO0");
    let (launch, lut, capture) = (
        add_cell(ctx, "launch", "DFF"),
        add_cell(ctx, "lut", "LUT6"),
        add_cell(ctx, capture_name, "DFF"),
    );
    sink(ctx, clk, launch, "CLK");
    sink(ctx, clk, capture, "CLK");
    let (q, d) = (add_net(ctx, "q"), add_net(ctx, "d"));
    drive(ctx, q, launch, "Q");
    sink(ctx, q, lut, &format!("I[{lut_input}]"));
    drive(ctx, d, lut, "F");
    sink(ctx, d, capture, "D");
    place(ctx, launch, LOGIC_TILE, &format!("L{launch_slice}_FF"));
    place(ctx, lut, LOGIC_TILE, &format!("L{CAPTURE_SLICE}_LUT"));
    place(ctx, capture, LOGIC_TILE, &format!("L{CAPTURE_SLICE}_FF"));
    Chain {
        clk,
        q,
        d,
        lut,
        lut_input,
    }
}

#[derive(Debug, Clone, Copy)]
enum QRoute {
    Direct,
    Detour,
}

impl QRoute {
    fn pips(self, ctx: &Context) -> Vec<PipId> {
        let input = format!("L{CAPTURE_SLICE}_I1");
        match self {
            Self::Direct => vec![
                pip_at(ctx, LOGIC_TILE, "L0_Q", "SWITCH1"),
                pip_at(ctx, LOGIC_TILE, "SWITCH1", &input),
            ],
            Self::Detour => vec![
                pip_at(ctx, LOGIC_TILE, "L0_Q", "SWITCH1"),
                pip_at(ctx, DETOUR_TILE, "NE1", "SWITCH0"),
                pip_at(ctx, LOGIC_TILE, "SW0", "SWITCH67"),
                pip_at(ctx, LOGIC_TILE, "SWITCH67", &input),
            ],
        }
    }

    fn delay_ps(self) -> DelayT {
        match self {
            Self::Direct => 2 * SWINPUT_PIP_PS,
            Self::Detour => 2 * SWINPUT_PIP_PS + 2 * SWNEIGH_PIP_PS,
        }
    }
}

fn route_by_hand(ctx: &mut Context, net: NetId, source: WireId, pips: &[PipId]) {
    bind_net_tree(ctx, net, source, pips.iter().copied()).expect("wires are free");
}

fn route_q(ctx: &mut Context, chain: &Chain, route: QRoute) {
    let pips = route.pips(ctx);
    let source = wire_at(ctx, LOGIC_TILE, "L0_Q");
    route_by_hand(ctx, chain.q, source, &pips);
}

fn routed_chain(ctx: &mut Context, route: QRoute, period_ps: DelayT) -> Chain {
    let chain = placed_chain(ctx, 0, period_ps);
    route_q(ctx, &chain, route);
    let lut_out = format!("L{CAPTURE_SLICE}_O");
    let ff_data = format!("L{CAPTURE_SLICE}_D");
    let d_pip = pip_at(ctx, LOGIC_TILE, &lut_out, &ff_data);
    let source = wire_at(ctx, LOGIC_TILE, &lut_out);
    route_by_hand(ctx, chain.d, source, &[d_pip]);
    NRoute
        .route_net(ctx, &NRouteCfg::default(), chain.clk)
        .expect("router reaches both clock sinks");
    chain
}

fn session(ctx: &Context, stage: InterconnectStage) -> StaSession {
    StaSession::build(ctx, model(ctx, NOTIONAL), stage).expect("session builds the chain")
}

fn assert_ns(actual_ns: f64, expected_ps: DelayT) {
    let expected_ns = f64::from(expected_ps) / 1000.0;
    assert!(
        (actual_ns - expected_ns).abs() < SLACK_TOLERANCE_NS,
        "RustSTA {actual_ns} ns, hand-computed {expected_ns} ns"
    );
}

struct Expected {
    setup_ps: DelayT,
    hold_ps: DelayT,
    criticality: f64,
    fmax_mhz: f64,
}

fn expected(period_ps: DelayT, lut_input: usize, q: DelayBounds, d: DelayBounds) -> Expected {
    let arrival = CLK_TO_Q + q + lut_input_to_f(lut_input) + d;
    let (late_arrival, early_arrival) = (arrival.late_ps, arrival.early_ps);
    let setup_ps = period_ps - (late_arrival + SETUP_PS);
    let required_ps = period_ps - SETUP_PS;
    Expected {
        setup_ps,
        hold_ps: early_arrival - HOLD_PS,
        criticality: (1.0 - f64::from(setup_ps) / f64::from(required_ps)).clamp(0.0, 1.0),
        fmax_mhz: 1e6 / f64::from(late_arrival + SETUP_PS),
    }
}

fn assert_chain_timing(session: &StaSession, chain: &Chain, expected: &Expected) {
    for sink in [chain.q_sink(), chain.d_sink()] {
        let timing = session.sink_timing(sink).expect("chain sink is timed");
        assert_ns(
            timing.setup_slack_ns().expect("setup reaches the sink"),
            expected.setup_ps,
        );
        assert_ns(
            timing.hold_slack_ns().expect("hold reaches the sink"),
            expected.hold_ps,
        );
        let criticality = session
            .sink_timing(sink)
            .expect("chain sink is timed")
            .criticality()
            .expect("chain sink has setup slack")
            .value();
        assert!(
            (criticality - expected.criticality).abs() < SLACK_TOLERANCE_NS,
            "criticality {criticality}, hand-computed {}",
            expected.criticality
        );
    }
    let [domain] = session.domains() else {
        panic!("one clock gives one domain pair: {:?}", session.domains());
    };
    assert_eq!(domain.launch, domain.capture);
    assert_ns(domain.wns_ns, expected.setup_ps);
    assert_ns(domain.tns_ns, expected.setup_ps.min(0));
    assert_eq!(
        (domain.endpoints, domain.failing_endpoints),
        (1, usize::from(expected.setup_ps < 0))
    );
    let [hold] = session.hold_domains() else {
        panic!(
            "one clock gives one hold pair: {:?}",
            session.hold_domains()
        );
    };
    assert_ns(hold.wns_ns, expected.hold_ps);
    assert_eq!(
        (hold.endpoints, hold.failing_endpoints),
        (1, usize::from(expected.hold_ps < 0))
    );
}

fn uniform(delay_ps: DelayT) -> DelayBounds {
    DelayBounds {
        early_ps: delay_ps,
        late_ps: delay_ps,
    }
}

#[rstest]
#[case::slice0_input1(0, 1000)]
#[case::slice1_input3(1, 1000)]
#[case::slice2_input5_violating(2, 600)]
fn pre_route_slack_is_shortest_pip_path_sum(
    #[case] launch_slice: usize,
    #[case] period_ps: DelayT,
) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, launch_slice, period_ps);
    let session = session(&ctx, InterconnectStage::Placed);

    let (q_delay, d_delay) = (uniform(2 * SWINPUT_PIP_PS), uniform(NOTIONAL_PIP_PS));
    assert_eq!(session.connection_delay(chain.q_sink()).unwrap(), q_delay);
    assert_eq!(session.connection_delay(chain.d_sink()).unwrap(), d_delay);
    let expected = expected(period_ps, chain.lut_input, q_delay, d_delay);
    assert_chain_timing(&session, &chain, &expected);
    assert_chain_report(&ctx, &session, &expected);
}

#[test]
fn a_placed_connection_that_no_check_covers_gets_no_delay_and_moves_no_slack() {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, 1000);
    let pad = add_cell(&mut ctx, "$io$in", "IOB");
    let unlaunched = add_net(&mut ctx, "in");
    drive(&mut ctx, unlaunched, pad, "O");
    sink(&mut ctx, unlaunched, chain.lut, "I[0]");
    place(&mut ctx, pad, INPUT_PAD_TILE, "IO0");
    let unlaunched = NetSink {
        net: unlaunched,
        user: 0,
    };

    let mut session = session(&ctx, InterconnectStage::Placed);
    let slacks = |session: &StaSession| (session.setup_summary(), session.hold_summary());
    let before = slacks(&session);

    assert_eq!(
        session.connection_delay(unlaunched).unwrap(),
        DelayBounds::ZERO
    );
    session
        .set_connection_delays(&[(unlaunched, uniform(NOTIONAL_PIP_PS))])
        .unwrap();
    assert_eq!(slacks(&session), before);
}

#[rstest]
#[case::launch("launch")]
#[case::capture("capture")]
fn aliased_register_times_as_its_bel_bucket(#[case] register: &str) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, 1000);
    ctx.add_cell_type_alias("DFF_ALT", "DFF");
    let (cell, alias) = (
        ctx.design.cell_by_name(ctx.id(register)).unwrap(),
        ctx.id("DFF_ALT"),
    );
    ctx.design.cell_edit(cell).set_type(alias);
    let session = session(&ctx, InterconnectStage::Placed);

    let (q_delay, d_delay) = (uniform(2 * SWINPUT_PIP_PS), uniform(NOTIONAL_PIP_PS));
    assert_chain_timing(
        &session,
        &chain,
        &expected(1000, chain.lut_input, q_delay, d_delay),
    );
}

#[rstest]
#[case::constrained(1000)]
#[case::unconstrained(0)]
fn register_clock_nets_are_the_nets_on_register_clock_pins(#[case] period_ps: DelayT) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, period_ps);

    let nets = register_clock_nets(&ctx).expect("the example chipdb has a speed grade");

    assert_eq!(nets, std::collections::BTreeSet::from([chain.clk]));
}

#[test]
fn nextpnr_report_types_a_net_back_into_its_own_cell_as_routing() {
    let mut ctx = common::make_example_context();
    let clk = add_net(&mut ctx, "clk");
    ctx.design.net_edit(clk).set_clock_constraint(1000);
    let pad = add_cell(&mut ctx, "$io$clk", "IOB");
    drive(&mut ctx, clk, pad, "O");
    place(&mut ctx, pad, CLOCK_PAD_TILE, "IO0");
    let toggle = add_cell(&mut ctx, "toggle", "DFF");
    sink(&mut ctx, clk, toggle, "CLK");
    let q = add_net(&mut ctx, "q");
    drive(&mut ctx, q, toggle, "Q");
    sink(&mut ctx, q, toggle, "D");
    place(&mut ctx, toggle, LOGIC_TILE, "L0_FF");
    let session = session(&ctx, InterconnectStage::Placed);

    let report = report_json(&ctx, &session.report(&ctx, 1).expect("the loop reports"));

    let [path] = report["critical_paths"].as_array().unwrap().as_slice() else {
        panic!("one domain pair gives one critical path: {report}");
    };
    let hops: Vec<(&str, &str, &str)> = path["path"]
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| {
            (
                json_str(&segment["type"]),
                json_str(&segment["from"]["port"]),
                json_str(&segment["to"]["port"]),
            )
        })
        .collect();
    assert_eq!(
        hops,
        vec![
            ("clk-to-q", "CLK", "Q"),
            ("routing", "Q", "D"),
            ("setup", "D", "D")
        ]
    );
}

const LAUNCH_TILE: (i32, i32) = (4, 4);

fn skew_table(ctx: &Context) -> serde_json::Value {
    let tile = |(x, y): (i32, i32), region: usize, delays: [DelayT; 4]| {
        serde_json::json!({
            "x": x,
            "y": y,
            "region": region,
            "launch_setup_ps": delays[0],
            "capture_setup_ps": delays[1],
            "launch_hold_ps": delays[2],
            "capture_hold_ps": delays[3],
        })
    };
    serde_json::json!({
        "part": format!("{}-1", ctx.chipdb().name()),
        "clock_buffer": "IOB",
        "regions": ["west", "east"],
        "credits_ps": {"setup": [[31, 7], [7, 29]], "hold": [[23, 5], [5, 19]]},
        "tiles": [
            tile(LOGIC_TILE, 0, [140, 90, 60, 80]),
            tile(LAUNCH_TILE, 1, [170, 110, 75, 95]),
        ],
    })
}

fn skewed_session(
    ctx: &mut Context,
    table: &serde_json::Value,
) -> Result<StaSession, StaSessionError> {
    let table = ClockSkewTable::from_json(&table.to_string())?;
    ctx.set_clock_skew(table)?;
    session(ctx, InterconnectStage::Placed).with_clock_skew(ctx)
}

#[rstest]
#[case::same_region(LOGIC_TILE, 90 - 140 + 31, 60 - 80 + 23)]
#[case::other_region(LAUNCH_TILE, 90 - 170 + 7, 75 - 80 + 5)]
fn clock_skew_moves_both_slacks_by_the_delays_and_the_credit_of_the_regions(
    #[case] launch_tile: (i32, i32),
    #[case] setup_gain_ps: DelayT,
    #[case] hold_gain_ps: DelayT,
) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, 1000);
    let launch = ctx
        .design
        .cell_by_name(ctx.id("launch"))
        .expect("chain has a launch register");
    ctx.unbind_bel(ctx.design.cell(launch).bel.expect("launch is placed"));
    place(&mut ctx, launch, launch_tile, "L0_FF");
    let slacks = |session: &StaSession| {
        let timing = session.sink_timing(chain.d_sink()).expect("D is timed");
        [timing.setup_slack_ns(), timing.hold_slack_ns()].map(|slack| slack.expect("constrained"))
    };
    let ideal = session(&ctx, InterconnectStage::Placed);
    let table = skew_table(&ctx);
    let skewed = skewed_session(&mut ctx, &table).expect("the table covers the registers");

    let ([ideal_setup, ideal_hold], [setup, hold]) = (slacks(&ideal), slacks(&skewed));
    assert_ns(setup - ideal_setup, setup_gain_ps);
    assert_ns(hold - ideal_hold, hold_gain_ps);

    let report = skewed.report(&ctx, 1).expect("the chain reports");
    let part = format!("{}-1", ctx.chipdb().name());
    assert_eq!(report.clock_model, ClockModel::Skewed { part });
    let path = &report.domains[0].worst_paths[0];
    assert_ns(path.setup_ns, SETUP_PS);
    assert_ns(path.clock_skew_ns, -setup_gain_ps);
    let json = report_json(&ctx, &report);
    let segments = json["critical_paths"][0]["path"].as_array().unwrap();
    let total_ns: f64 = segments.iter().map(|s| s["delay"].as_f64().unwrap()).sum();
    assert!((total_ns + path.slack_ns - 1.0).abs() < SLACK_TOLERANCE_NS);
    assert_eq!(segments[0]["type"], "clk-skew");

    let report = ideal.report(&ctx, 1).expect("the chain reports");
    assert_eq!(report.clock_model, ClockModel::Ideal);
}

#[rstest]
#[case::other_part("/part", "other".into(), "is measured on part 'other'")]
#[case::other_clock_buffer("/clock_buffer", "BUFG".into(), "measured from a BUFG")]
#[case::uncovered_tile("/tiles/0/x", 9.into(), "is clocked in tile (3, 3)")]
#[case::tile_twice("/tiles/1", "/tiles/0".into(), "is twice")]
#[case::unknown_region("/tiles/0/region", 2.into(), "is in region 2")]
#[case::ragged_credits("/credits_ps/hold/1", serde_json::json!([5]), "hold credits")]
#[case::negative_credit("/credits_ps/setup/0/0", (-1).into(), "RustSTA rejects")]
#[case::missing_field("/tiles/0", serde_json::json!({"x": 3}), "missing field")]
fn a_clock_skew_table_that_does_not_fit_fails(
    #[case] field: &str,
    #[case] value: serde_json::Value,
    #[case] message: &str,
) {
    let mut ctx = common::make_example_context();
    placed_chain(&mut ctx, 0, 1000);
    let mut table = skew_table(&ctx);
    let value = match value.as_str().and_then(|from| table.pointer(from)) {
        Some(copied) => copied.clone(),
        None => value,
    };
    *table.pointer_mut(field).expect("the table has the field") = value;
    let error = skewed_session(&mut ctx, &table).expect_err("the table does not fit");
    assert!(error.to_string().contains(message), "{error}");
}

#[rstest]
#[case::met(0, 1000)]
#[case::violating(2, 600)]
fn nextpnr_report_segments_sum_to_the_critical_path_delay(
    #[case] launch_slice: usize,
    #[case] period_ps: DelayT,
) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, launch_slice, period_ps);
    let session = session(&ctx, InterconnectStage::Placed);
    let (q_delay, d_delay) = (uniform(2 * SWINPUT_PIP_PS), uniform(NOTIONAL_PIP_PS));
    let expected = expected(period_ps, chain.lut_input, q_delay, d_delay);

    let report = report_json(&ctx, &session.report(&ctx, 1).expect("the chain reports"));

    let fmax = &report["fmax"]["clk"];
    let mhz = |key: &str| fmax[key].as_f64().unwrap();
    assert!((mhz("achieved") - expected.fmax_mhz).abs() < 1e-6 * expected.fmax_mhz);
    assert!((mhz("constraint") - 1e6 / f64::from(period_ps)).abs() < 1e-9);
    let [path] = report["critical_paths"].as_array().unwrap().as_slice() else {
        panic!("one domain pair gives one critical path: {report}");
    };
    assert_eq!(
        (&path["from"], &path["to"]),
        (&"posedge clk".into(), &"posedge clk".into())
    );
    let segments = path["path"].as_array().unwrap();
    let hops: Vec<(&str, &str, &str, &str, &str)> = segments
        .iter()
        .map(|segment| {
            (
                json_str(&segment["type"]),
                json_str(&segment["from"]["cell"]),
                json_str(&segment["from"]["port"]),
                json_str(&segment["to"]["cell"]),
                json_str(&segment["to"]["port"]),
            )
        })
        .collect();
    let lut_input = format!("I[{}]", chain.lut_input);
    assert_eq!(
        hops,
        vec![
            ("clk-to-q", "launch", "CLK", "launch", "Q"),
            ("routing", "launch", "Q", "lut", lut_input.as_str()),
            ("logic", "lut", lut_input.as_str(), "lut", "F"),
            ("routing", "lut", "F", "capture", "D"),
            ("setup", "capture", "D", "capture", "D"),
        ]
    );
    assert_eq!(
        (&segments[1]["net"], &segments[3]["net"]),
        (&"q".into(), &"d".into())
    );
    assert_ns(segments[4]["delay"].as_f64().unwrap(), SETUP_PS);
    let total_ns: f64 = segments
        .iter()
        .map(|segment| segment["delay"].as_f64().unwrap())
        .sum();
    assert_ns(total_ns, period_ps - expected.setup_ps);
}

fn report_json(ctx: &Context, report: &TimingReport) -> serde_json::Value {
    serde_json::to_value(pnr_report(ctx, report)).expect("the report serialises")
}

fn json_str(value: &serde_json::Value) -> &str {
    value.as_str().expect("a JSON string")
}

fn assert_chain_report(ctx: &Context, session: &StaSession, expected: &Expected) {
    let report = session.report(ctx, 1).expect("the chain reports");
    let [domain] = &report.domains[..] else {
        panic!("one clock gives one domain pair: {report}");
    };
    let fmax_mhz = domain.fmax_mhz.expect("a same-clock pair has an Fmax");
    assert!(
        (fmax_mhz - expected.fmax_mhz).abs() < 1e-6 * expected.fmax_mhz,
        "Fmax {fmax_mhz} MHz, hand-computed {} MHz",
        expected.fmax_mhz
    );
    let [path] = &domain.worst_paths[..] else {
        panic!("one endpoint gives one worst path: {report}");
    };
    assert_ns(path.slack_ns, expected.setup_ps);
    let pins: Vec<&str> = path.pins.iter().map(|pin| pin.pin.as_str()).collect();
    assert_eq!(
        (pins.first(), pins.last()),
        (Some(&"launch/Q"), Some(&"capture/D"))
    );
}

#[rstest]
#[case::met(1000)]
#[case::violating(400)]
fn ideal_wires_time_an_unplaced_chain_at_zero_interconnect_delay(#[case] period_ps: DelayT) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, period_ps);
    let bel = ctx.design.cell(chain.lut).bel.expect("lut is placed");
    ctx.unbind_bel(bel);
    let model = InterconnectModel::new(&ctx, NOTIONAL).expect("example chipdb has pip classes");
    let session = StaSession::build_ideal(&ctx, model).expect("ideal wires need no placement");

    for sink in [chain.q_sink(), chain.d_sink()] {
        assert_eq!(session.connection_delay(sink).unwrap(), DelayBounds::ZERO);
    }
    let expected = expected(
        period_ps,
        chain.lut_input,
        DelayBounds::ZERO,
        DelayBounds::ZERO,
    );
    assert_chain_timing(&session, &chain, &expected);
}

#[rstest]
#[case::direct(QRoute::Direct, 1000)]
#[case::detour(QRoute::Detour, 1000)]
#[case::detour_violating(QRoute::Detour, 800)]
fn routed_slack_is_routed_pip_sum(#[case] route: QRoute, #[case] period_ps: DelayT) {
    let mut ctx = common::make_example_context();
    let chain = routed_chain(&mut ctx, route, period_ps);
    let session = session(&ctx, InterconnectStage::Routed);

    let (q_delay, d_delay) = (uniform(route.delay_ps()), uniform(NOTIONAL_PIP_PS));
    assert_eq!(session.connection_delay(chain.q_sink()).unwrap(), q_delay);
    assert_eq!(session.connection_delay(chain.d_sink()).unwrap(), d_delay);
    let expected = expected(period_ps, chain.lut_input, q_delay, d_delay);
    assert_chain_timing(&session, &chain, &expected);
}

fn pin(instance: &str, port: &str) -> PinRef {
    PinRef {
        instance: instance.to_owned(),
        port: port.to_owned(),
    }
}

#[rstest]
#[case::direct(QRoute::Direct)]
#[case::detour(QRoute::Detour)]
fn back_annotation_carries_routed_and_cell_delays(#[case] route: QRoute) {
    let mut ctx = common::make_example_context();
    let chain = routed_chain(&mut ctx, route, 1000);

    let annotation =
        routed_back_annotation(&ctx, &model(&ctx, NOTIONAL)).expect("the routed chain annotates");

    let delay = |source: PinRef, load: PinRef| {
        annotation
            .interconnects
            .iter()
            .find(|net| (&net.source, &net.load) == (&source, &load))
            .unwrap_or_else(|| panic!("no interconnect {source:?} -> {load:?}"))
            .delay
    };
    let lut_input = format!("I[{}]", chain.lut_input);
    assert_eq!(
        delay(pin("launch", "Q"), pin("lut", &lut_input)),
        uniform(route.delay_ps())
    );
    assert_eq!(
        delay(pin("lut", "F"), pin("capture", "D")),
        uniform(NOTIONAL_PIP_PS)
    );
    let launch = annotation
        .cells
        .iter()
        .find(|cell| cell.instance == "launch")
        .expect("the launch register is a timed cell");
    assert!(launch.iopaths.contains(&IopathDelay {
        from: "CLK".to_owned(),
        to: "Q".to_owned(),
        launch_edge: Some(ClockEdge::Rising),
        delay: CLK_TO_Q,
    }));
    assert!(launch.checks.contains(&TimingCheck {
        data: "D".to_owned(),
        clock: "CLK".to_owned(),
        edge: ClockEdge::Rising,
        setup_ps: SETUP_PS,
        hold_ps: HOLD_PS,
    }));
}

#[test]
fn hold_reads_early_bound_and_setup_reads_late_bound() {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, 1000);
    let mut session = session(&ctx, InterconnectStage::Placed);
    let q_delay = DelayBounds {
        early_ps: 50,
        late_ps: 500,
    };

    session
        .set_connection_delays(&[(chain.q_sink(), q_delay)])
        .expect("q is a timed connection");

    let expected = expected(1000, chain.lut_input, q_delay, uniform(NOTIONAL_PIP_PS));
    assert_chain_timing(&session, &chain, &expected);
}

#[rstest]
#[case::generic_gnd("GND")]
#[case::himbaechel_gnd("GND_DRV")]
#[case::generic_vcc("VCC")]
#[case::himbaechel_vcc("VCC_DRV")]
fn constant_input_and_output_pad_leave_chain_slack(#[case] constant_type: &str) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, 1000);
    let tie = add_net(&mut ctx, "tie");
    let constant = add_cell(&mut ctx, "$PACKER_CONST", constant_type);
    drive(&mut ctx, tie, constant, "Y");
    sink(&mut ctx, tie, chain.lut, "I[4]");
    let capture = capture_register(&ctx);
    let dout = add_net(&mut ctx, "dout");
    drive(&mut ctx, dout, capture, "Q");
    let pad = add_cell(&mut ctx, "$io$dout", "IOB");
    sink(&mut ctx, dout, pad, "I");
    place(&mut ctx, pad, OUTPUT_PAD_TILE, "IO0");
    let session = session(&ctx, InterconnectStage::Placed);

    assert_eq!(
        session.sink_timing(NetSink { net: tie, user: 0 }).unwrap(),
        SinkTiming::Untimed(Untimed::ConstantDriver)
    );
    assert!(matches!(
        session.sink_timing(NetSink { net: dout, user: 0 }).unwrap(),
        SinkTiming::Arc(ArcTiming::Propagated { setup: None, .. })
    ));
    let expected = expected(
        1000,
        chain.lut_input,
        uniform(2 * SWINPUT_PIP_PS),
        uniform(NOTIONAL_PIP_PS),
    );
    assert_chain_timing(&session, &chain, &expected);
}

#[derive(Debug, Clone, Copy)]
enum Edit {
    MoveLut,
    MoveCapture,
    RerouteQ,
}

impl Edit {
    fn stage(self) -> InterconnectStage {
        match self {
            Self::MoveLut | Self::MoveCapture => InterconnectStage::Placed,
            Self::RerouteQ => InterconnectStage::Routed,
        }
    }

    fn design(self, ctx: &mut Context) -> Chain {
        match self {
            Self::MoveLut | Self::MoveCapture => placed_chain(ctx, 0, 1000),
            Self::RerouteQ => routed_chain(ctx, QRoute::Direct, 1000),
        }
    }

    fn apply(self, ctx: &mut Context, chain: &Chain) {
        match self {
            Self::MoveLut => {
                let bel = ctx.design.cell(chain.lut).bel.expect("lut is placed");
                ctx.unbind_bel(bel);
                place(
                    ctx,
                    chain.lut,
                    MOVED_LUT_TILE,
                    &format!("L{CAPTURE_SLICE}_LUT"),
                );
            }
            Self::MoveCapture => {
                let capture = capture_register(ctx);
                let bel = ctx.design.cell(capture).bel.expect("capture is placed");
                ctx.unbind_bel(bel);
                place(
                    ctx,
                    capture,
                    MOVED_LUT_TILE,
                    &format!("L{CAPTURE_SLICE}_FF"),
                );
            }
            Self::RerouteQ => {
                unroute_net(ctx, chain.q);
                route_q(ctx, chain, QRoute::Detour);
            }
        }
    }

    fn update(
        self,
        session: &mut StaSession,
        ctx: &Context,
        chain: &Chain,
    ) -> Result<(), StaSessionError> {
        match self {
            Self::MoveLut => session.update_cells(ctx, self.stage(), &[chain.lut]),
            Self::MoveCapture => session.update_cells(ctx, self.stage(), &[capture_register(ctx)]),
            Self::RerouteQ => session.update_nets(ctx, self.stage(), &[chain.q]),
        }
        .map(|_| ())
    }
}

fn snapshot(ctx: &Context, session: &StaSession) -> Vec<String> {
    let mut lines: Vec<String> = ctx
        .design
        .iter_alive_nets()
        .map(|(net, info)| {
            let delays: Vec<_> = (0..info.users().len())
                .map(|user| {
                    let user = u32::try_from(user).expect("few users");
                    session.connection_delay(NetSink { net, user }).ok()
                })
                .collect();
            let sinks = session.net_sinks(net).expect("a net of the design");
            format!("{net:?} {sinks:?} {delays:?}")
        })
        .collect();
    lines.push(format!("{:?}", session.domains()));
    lines
}

#[rstest]
#[case::move_lut(Edit::MoveLut)]
#[case::move_capture_on_clock_net(Edit::MoveCapture)]
#[case::reroute_q(Edit::RerouteQ)]
fn incremental_update_equals_fresh_build(#[case] edit: Edit) {
    let mut ctx = common::make_example_context();
    let chain = edit.design(&mut ctx);
    let mut incremental = session(&ctx, edit.stage());
    let before = snapshot(&ctx, &incremental);

    edit.apply(&mut ctx, &chain);
    edit.update(&mut incremental, &ctx, &chain)
        .expect("the edited design times");

    let after = snapshot(&ctx, &incremental);
    assert_ne!(before, after, "the edit changes the timing");
    assert_eq!(after, snapshot(&ctx, &session(&ctx, edit.stage())));
}

fn routed_direct(ctx: &mut Context) -> Chain {
    routed_chain(ctx, QRoute::Direct, 1000)
}

fn placed(ctx: &mut Context) -> Chain {
    placed_chain(ctx, 0, 1000)
}

fn lut_unplaced(ctx: &mut Context) -> Chain {
    let chain = placed_chain(ctx, 0, 1000);
    let bel = ctx.design.cell(chain.lut).bel.expect("lut is placed");
    ctx.unbind_bel(bel);
    chain
}

#[rstest]
#[case::classless_pip_on_route(
    routed_direct,
    ClasslessPips::Reject,
    InterconnectStage::Routed,
    |err: &StaSessionError| matches!(err, StaSessionError::Interconnect(InterconnectError::ClasslessPip { .. }))
)]
#[case::only_path_has_classless_pip(
    placed,
    ClasslessPips::Reject,
    InterconnectStage::Placed,
    |err: &StaSessionError| matches!(err, StaSessionError::Interconnect(InterconnectError::Unreachable { .. }))
)]
#[case::unplaced_cell(
    lut_unplaced,
    NOTIONAL,
    InterconnectStage::Placed,
    |err: &StaSessionError| matches!(err, StaSessionError::Interconnect(InterconnectError::UnplacedCell { cell }) if cell == "lut")
)]
#[case::unrouted_sink(
    placed,
    NOTIONAL,
    InterconnectStage::Routed,
    |err: &StaSessionError| matches!(err, StaSessionError::Interconnect(InterconnectError::Unrouted { .. }))
)]
fn build_rejects_missing_interconnect_delay(
    #[case] design: fn(&mut Context) -> Chain,
    #[case] classless_pips: ClasslessPips,
    #[case] stage: InterconnectStage,
    #[case] expected: fn(&StaSessionError) -> bool,
) {
    let mut ctx = common::make_example_context();
    design(&mut ctx);
    let err = StaSession::build(&ctx, model(&ctx, classless_pips), stage)
        .expect_err("a connection has no delay");
    assert!(expected(&err), "unexpected error: {err}");
}

fn placed_npnr_baseline(trim_top_ports: bool) -> Context {
    if trim_top_ports {
        common::placed_npnr_baseline()
    } else {
        common::placed_npnr_baseline_with_top_ports()
    }
}

fn constrain_baseline_clock_net(ctx: &mut Context, period_ps: DelayT) {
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

const BASELINE_SDC_CLOCK: &str = "create_clock -name sys -period 4 [get_ports {clk_pad}]\n";

const BASELINE_PERIOD_PS: DelayT = 4000;
const BASELINE_MET_PERIOD_PS: DelayT = 20000;
const BASELINE_VIOLATING_PERIOD_PS: DelayT = 3000;

#[rstest]
#[case::with_top_port_cells(false)]
#[case::top_port_cells_trimmed(true)]
fn io_buffers_time_as_top_level_ports(#[case] trim_top_ports: bool) {
    let mut ctx = placed_npnr_baseline(trim_top_ports);
    constrain_baseline_clock_net(&mut ctx, BASELINE_PERIOD_PS);
    let session = session(&ctx, InterconnectStage::Placed);
    let timing = session.sta().session();
    let top_ports = ["clk_pad", "rst", "din[0]", "din[15]", "dout[0]", "dout[15]"];
    for name in top_ports {
        assert!(
            matches!(timing.key_of_name(name), Some(SessionNodeKey::PortBit(_))),
            "{name} is a top-level port"
        );
    }
    let [domain] = session.domains() else {
        panic!("one clock gives one domain pair: {:?}", session.domains());
    };
    assert!(domain.wns_ns.is_finite());
    let din_buf = ctx
        .design
        .cell_by_name(ctx.id("$iopadmap$top.din_9"))
        .expect("fixture has an input buffer");
    let pad_net = ctx
        .design
        .cell(din_buf)
        .port_net(ctx.id("PAD"))
        .expect("the buffer has a pad net");
    let pad_sinks = session
        .net_sinks(pad_net)
        .expect("the pad net is a design net");
    assert!(pad_sinks
        .iter()
        .all(|sink| *sink == SinkTiming::Untimed(Untimed::OffChip)));
}

#[test]
fn user_sdc_reads_ns_like_the_net_clock_constraint() {
    let mut by_net = placed_npnr_baseline(false);
    constrain_baseline_clock_net(&mut by_net, BASELINE_PERIOD_PS);
    let mut by_sdc = placed_npnr_baseline(false);
    by_sdc.design.sdc = BASELINE_SDC_CLOCK.to_owned();
    let wns = |ctx: &Context| {
        let session = session(ctx, InterconnectStage::Placed);
        let [domain] = session.domains() else {
            panic!("one clock gives one domain pair: {:?}", session.domains());
        };
        domain.wns_ns
    };
    assert_eq!(wns(&by_net), wns(&by_sdc));
}

#[rstest]
#[case::plain("capture_reg", "capture_reg")]
#[case::slash("u_core/capture", r"u_core\\/capture")]
#[case::yosys_flatten(r"$flatten\u_core.capture", r"$flatten\\\\u_core.capture")]
#[case::bus_bit("capture[3]", r"capture\[3\]")]
fn user_sdc_names_a_design_pin_by_its_cell_name(#[case] capture: &str, #[case] pattern: &str) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain_capturing_in(&mut ctx, 0, 1000, capture);
    ctx.design.sdc = format!("set_false_path -to [get_pins {{{pattern}/D}}]\n");
    let session = session(&ctx, InterconnectStage::Placed);

    let timing = session
        .sink_timing(chain.d_sink())
        .expect("chain sink is timed");
    assert_eq!(timing.setup_slack_ns(), None);
}

#[rstest]
#[case::launched_by_the_capture_clock("", "sys")]
#[case::launched_by_a_virtual_clock("create_clock -name vclk -period 4\n", "vclk")]
fn input_delay_from_user_sdc_seeds_the_pad_arrival(
    #[case] launch_clock: &str,
    #[case] launch: &str,
) {
    const INPUT_DELAY_NS: f64 = 10.0;
    let mut ctx = placed_npnr_baseline(false);
    ctx.design.sdc = format!(
        "{BASELINE_SDC_CLOCK}{launch_clock}set_input_delay -clock {launch} {INPUT_DELAY_NS} [get_ports {{din\\[*\\]}}]\n"
    );
    let report = session(&ctx, InterconnectStage::Placed)
        .report(&ctx, usize::MAX)
        .expect("the fixture reports");
    let from_inputs = report
        .domains
        .iter()
        .filter(|domain| domain.launch == launch)
        .flat_map(|domain| &domain.worst_paths)
        .find(|path| path.pins[0].pin.starts_with("$iopadmap$top.din_"))
        .unwrap_or_else(|| panic!("{launch} launches a path from din: {report}"));
    assert!(
        (from_inputs.pins[0].arrival_ns - INPUT_DELAY_NS).abs() < SLACK_TOLERANCE_NS,
        "the input delay is the pad arrival: {report}"
    );
}

const IO_DELAY_NS: f64 = 2.0;

#[rstest]
#[case::min_moves_only_hold("-min", 0.0, IO_DELAY_NS)]
#[case::max_moves_only_setup("-max", -IO_DELAY_NS, 0.0)]
fn input_delay_bound_moves_only_its_own_check(
    #[case] bound: &str,
    #[case] setup_shift_ns: f64,
    #[case] hold_shift_ns: f64,
) {
    let din = r"[get_ports {din\[*\]}]";
    let slacks = |bounded_delay: &str| {
        let mut ctx = placed_npnr_baseline(false);
        ctx.design.sdc =
            format!("{BASELINE_SDC_CLOCK}set_input_delay -clock sys 0 {din}\n{bounded_delay}");
        let net = ctx
            .design
            .net_by_name(ctx.id("$iopadmap$din[9]"))
            .expect("din[9] buffer drives a net");
        let timing = session(&ctx, InterconnectStage::Placed)
            .sink_timing(NetSink { net, user: 0 })
            .expect("din[9] sink is timed");
        (
            timing.setup_slack_ns().expect("setup reaches din[9]"),
            timing.hold_slack_ns().expect("hold reaches din[9]"),
        )
    };
    let (setup, hold) = slacks("");
    let (bounded_setup, bounded_hold) = slacks(&format!(
        "set_input_delay -clock sys {bound} {IO_DELAY_NS} {din}\n"
    ));

    assert!(
        (bounded_setup - setup - setup_shift_ns).abs() < SLACK_TOLERANCE_NS,
        "setup slack {setup} ns -> {bounded_setup} ns"
    );
    assert!(
        (bounded_hold - hold - hold_shift_ns).abs() < SLACK_TOLERANCE_NS,
        "hold slack {hold} ns -> {bounded_hold} ns"
    );
}

const OUTPUT_DELAY: &str = "set_output_delay -clock sys 0 [get_ports {dout\\[*\\]}]\n";
const OUTPUT_FALSE_PATH: &str = "set_output_delay -clock sys 0 [get_ports {dout\\[*\\]}]\nset_false_path -to [get_ports {dout\\[*\\]}]\n";

#[rstest]
#[case::no_clock("", "", 32, 16, 0)]
#[case::no_output_delay(BASELINE_SDC_CLOCK, "", 0, 16, 0)]
#[case::output_delay(BASELINE_SDC_CLOCK, OUTPUT_DELAY, 0, 0, 0)]
#[case::false_path(BASELINE_SDC_CLOCK, OUTPUT_FALSE_PATH, 0, 0, 16)]
fn report_counts_the_endpoints_it_does_not_check(
    #[case] clock: &str,
    #[case] io_constraints: &str,
    #[case] unclocked: usize,
    #[case] no_capture: usize,
    #[case] excluded: usize,
) {
    let mut ctx = placed_npnr_baseline(false);
    ctx.design.sdc = format!("{clock}{io_constraints}");
    let report = session(&ctx, InterconnectStage::Placed)
        .report(&ctx, 0)
        .expect("the fixture reports");
    let expected = UncheckedEndpoints {
        unclocked,
        no_launch: 0,
        no_capture,
        excluded,
    };
    assert_eq!(report.unchecked, expected, "{report}");
}

#[rstest]
#[case::no_io_delay("", 1, 1)]
#[case::input_delay("set_input_delay -clock clk 0 [get_pins {din_buf/O}]\n", 0, 1)]
#[case::output_delay("set_output_delay -clock clk 0 [get_pins {dout_buf/I}]\n", 1, 0)]
fn untimed_io_buffers_leave_their_endpoints_unchecked(
    #[case] io_delay: &str,
    #[case] no_launch: usize,
    #[case] no_capture: usize,
) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, 1000);
    ctx.design.sdc = io_delay.to_owned();
    let (din, dout) = (add_net(&mut ctx, "din"), add_net(&mut ctx, "dout"));
    let input_buffer = add_cell(&mut ctx, "din_buf", "IOB33_INBUF_EN");
    let register = add_cell(&mut ctx, "input_reg", "DFF");
    let output_buffer = add_cell(&mut ctx, "dout_buf", "IOB33_OUTBUF");
    drive(&mut ctx, din, input_buffer, "O");
    sink(&mut ctx, din, register, "D");
    sink(&mut ctx, chain.clk, register, "CLK");
    let capture = capture_register(&ctx);
    drive(&mut ctx, dout, capture, "Q");
    sink(&mut ctx, dout, output_buffer, "I");

    place(&mut ctx, input_buffer, INPUT_PAD_TILE, "IO0");
    place(&mut ctx, register, DETOUR_TILE, "L0_FF");
    place(&mut ctx, output_buffer, OUTPUT_PAD_TILE, "IO0");

    let unchecked = session(&ctx, InterconnectStage::Placed).unchecked_endpoints();
    let expected = UncheckedEndpoints {
        unclocked: 0,
        no_launch,
        no_capture,
        excluded: 0,
    };
    assert_eq!(unchecked, expected);
}

#[rstest]
#[case::one_cycle("", 615, 200, Some(615.0))]
#[case::three_cycles_with_slack_above_one_period(
    "set_multicycle_path 3 -setup -to [get_pins {capture/D}]\n",
    515,
    200,
    Some(515.0 / 3.0)
)]
#[case::one_cycle_limits_and_three_cycles_have_the_worst_slack(
    "set_multicycle_path 3 -setup -to [get_pins {capture/D}]\n\
     set_output_delay -clock clk 0.15 [get_pins {dout_buf/I}]\n",
    3900,
    1500,
    Some(1500.0)
)]
#[case::three_cycles_limit_and_one_cycle_has_the_worst_slack(
    "set_multicycle_path 3 -setup -to [get_pins {capture/D}]\n\
     set_output_delay -clock clk 0.15 [get_pins {dout_buf/I}]\n",
    1500,
    400,
    Some(500.0)
)]
#[case::opposite_edges(
    "set_output_delay -clock clk -clock_fall 0.15 [get_pins {dout_buf/I}]\n",
    515,
    400,
    Some(800.0)
)]
#[case::two_cycles_between_opposite_edges(
    "set_output_delay -clock clk -clock_fall 0.15 [get_pins {dout_buf/I}]\n\
     set_multicycle_path 2 -setup -from [get_clocks {clk}]\n",
    515,
    1350,
    Some(900.0)
)]
#[case::max_delay_of_one_period("set_max_delay 1 -to [get_pins {capture/D}]\n", 515, 200, None)]
#[case::zero_cycles(
    "set_multicycle_path 0 -setup -to [get_pins {capture/D}]\n",
    515,
    200,
    None
)]
#[case::met_at_any_period(
    "set_false_path -to [get_pins {capture/D}]\n\
     set_output_delay -clock clk -1 [get_pins {dout_buf/I}]\n",
    515,
    200,
    None
)]
fn fmax_is_the_highest_frequency_that_meets_every_setup_path(
    #[case] sdc: &str,
    #[case] register_path_ps: DelayT,
    #[case] output_path_ps: DelayT,
    #[case] min_period_ps: Option<f64>,
    #[values(1, 2)] paths_per_pair: usize,
) {
    const OUTPUT_DELAY_PS: DelayT = 150;
    let (ctx, chain, mut session) = chain_with_an_output(sdc);
    let cells_ps = CLK_TO_Q.late_ps + lut_input_to_f(chain.lut_input).late_ps + SETUP_PS;
    let output_sink = NetSink {
        net: chain.q,
        user: 1,
    };
    session
        .set_connection_delays(&[
            (chain.q_sink(), uniform(register_path_ps - cells_ps)),
            (
                output_sink,
                uniform((output_path_ps - CLK_TO_Q.late_ps - OUTPUT_DELAY_PS).max(0)),
            ),
        ])
        .expect("both users of q are timed");

    let report = session.report(&ctx, paths_per_pair).expect("reports");

    let [domain] = &report.domains[..] else {
        panic!("one clock gives one domain pair: {report}");
    };
    let expected_mhz = min_period_ps.map(|period_ps| 1e6 / period_ps);
    match (domain.fmax_mhz, expected_mhz) {
        (Some(fmax), Some(expected)) => assert!(
            (fmax - expected).abs() < 1e-6 * expected,
            "Fmax {fmax} MHz, hand-computed {expected} MHz: {report}"
        ),
        (fmax, expected) => assert_eq!(fmax, expected, "{report}"),
    }
    assert_eq!(report.fmax_mhz(), domain.fmax_mhz);
    let json = report_json(&ctx, &report);
    assert_eq!(json["fmax"]["clk"]["achieved"].as_f64(), domain.fmax_mhz);
    let text = report.to_string();
    match domain.fmax_mhz {
        Some(fmax) => assert!(text.contains(&format!("Fmax {fmax:.2} MHz")), "{text}"),
        None => assert!(!text.contains("Fmax"), "{text}"),
    }
}

/// The register path `launch/Q` to `capture/D` and the path `launch/Q` to `dout_buf/I`, at a period
/// of 1 ns with ideal wires.
fn chain_with_an_output(sdc: &str) -> (Context, Chain, StaSession) {
    let mut ctx = common::make_example_context();
    let chain = placed_chain(&mut ctx, 0, 1000);
    let output_buffer = add_cell(&mut ctx, "dout_buf", "IOB33_OUTBUF");
    sink(&mut ctx, chain.q, output_buffer, "I");
    sdc.clone_into(&mut ctx.design.sdc);
    let session = StaSession::build_ideal(&ctx, model(&ctx, NOTIONAL)).expect("session builds");
    (ctx, chain, session)
}

type PairSlacks = (
    &'static str,
    &'static str,
    f64,
    Option<DelayT>,
    Option<DelayT>,
);

#[rstest]
#[case::three_cycles(
    "set_multicycle_path 3 -setup -to [get_pins {capture/D}]\n",
    &[("clk", "clk", 1000.0, Some(2485), Some(-1795))]
)]
#[case::two_clocks(
    "create_clock -name vclk -period 2\n\
     set_output_delay -clock vclk 0.15 [get_pins {dout_buf/I}]\n",
    &[
        ("clk", "clk", 1000.0, Some(485), Some(205)),
        ("clk", "vclk", 500.0, Some(650), Some(270)),
    ]
)]
#[case::only_hold(
    "set_false_path -setup -to [get_pins {capture/D}]\n",
    &[("clk", "clk", 1000.0, None, Some(205))]
)]
fn the_written_report_has_the_setup_and_hold_slack_of_every_clock_pair(
    #[case] sdc: &str,
    #[case] expected: &[PairSlacks],
) {
    let (ctx, _, session) = chain_with_an_output(sdc);
    let timing = session.report(&ctx, 1).expect("reports");

    let written = serde_json::to_string(&pnr_report(&ctx, &timing)).expect("serialises");
    let read: PnrReport = serde_json::from_str(&written).expect("reads back");

    assert_eq!(read, pnr_report(&ctx, &timing));
    let pairs = read.clock_pairs.expect("Eisenjoch writes the clock pairs");
    let names = |pair: &ClockPair| (pair.launch.clone(), pair.capture.clone());
    assert_eq!(
        pairs.iter().map(names).collect::<Vec<_>>(),
        expected
            .iter()
            .map(|&(launch, capture, ..)| (launch.to_owned(), capture.to_owned()))
            .collect::<Vec<_>>()
    );
    for (pair, &(.., constraint_mhz, setup_ps, hold_ps)) in pairs.iter().zip(expected) {
        assert!((pair.constraint_mhz - constraint_mhz).abs() < 1e-9);
        assert_check(pair.setup, setup_ps);
        assert_check(pair.hold, hold_ps);
        let domain = timing
            .domains
            .iter()
            .find(|domain| (&domain.launch, &domain.capture) == (&pair.launch, &pair.capture));
        assert_eq!(
            pair.setup.map(|setup| setup.wns_ns),
            domain.map(|domain| domain.summary.wns_ns)
        );
        let hold = timing
            .hold
            .iter()
            .find(|hold| (&hold.launch, &hold.capture) == (&pair.launch, &pair.capture));
        assert_eq!(
            pair.hold.map(|hold| hold.wns_ns),
            hold.map(|hold| hold.summary.wns_ns)
        );
    }
    let written_slacks: Vec<Option<f64>> = read
        .critical_paths
        .iter()
        .map(|path| path.slack_ns)
        .collect();
    let path_slacks: Vec<Option<f64>> = timing
        .domains
        .iter()
        .flat_map(|domain| &domain.worst_paths)
        .map(|path| Some(path.slack_ns))
        .collect();
    assert_eq!(written_slacks, path_slacks);
}

fn assert_check(check: Option<CheckSummary>, slack_ps: Option<DelayT>) {
    assert_eq!(check.is_some(), slack_ps.is_some());
    if let (Some(check), Some(slack_ps)) = (check, slack_ps) {
        assert_ns(check.wns_ns, slack_ps);
        assert_ns(check.tns_ns, slack_ps.min(0));
        assert_eq!(
            (check.endpoints, check.failing_endpoints),
            (1, usize::from(slack_ps < 0))
        );
    }
}

#[rstest]
#[case::met_constraints(
    "set_multicycle_path 3 -setup -to [get_pins {capture/D}]\n",
    &[]
)]
#[case::command_without_effect("\nset_max_area 0\n", &[(Severity::Note, "D0020", 2)])]
#[case::exception_to_an_internal_pin(
    "set_output_delay -clock clk 0.15 [get_pins {dout_buf/I}]\n\
     set_multicycle_path 3 -setup -to [get_pins {dout_buf/I}]\n",
    &[(Severity::Warning, "D0102", 2), (Severity::Warning, "D0110", 2)]
)]
fn the_report_names_each_constraint_that_has_no_effect(
    #[case] sdc: &str,
    #[case] expected: &[(Severity, &str, u32)],
) {
    let (ctx, _, session) = chain_with_an_output(sdc);

    let timing = session.report(&ctx, 1).expect("reports");

    let written = pnr_report(&ctx, &timing)
        .diagnostics
        .expect("Eisenjoch writes the diagnostics");
    let located: Vec<(Severity, &str, u32)> = written
        .iter()
        .filter_map(|diagnostic| {
            let location = diagnostic.location.as_ref()?;
            assert_eq!(location.file, "SDC");
            Some((diagnostic.severity, &diagnostic.code[..], location.line))
        })
        .collect();
    assert_eq!(located, expected);
    let text = timing.to_string();
    for diagnostic in &written {
        assert!(text.contains(&diagnostic.message), "{text}");
    }
}

#[test]
fn a_rejected_sdc_names_every_error_with_its_line() {
    let mut ctx = common::make_example_context();
    placed_chain(&mut ctx, 0, 1000);

    let error = apply_sdc(&mut ctx, "unknown_command 1\n\nset_multicycle_path\n")
        .expect_err("two commands are wrong")
        .to_string();

    for line in ["SDC:1:1: ", "SDC:3:1: "] {
        assert!(error.contains(line), "{error}");
    }
    assert_eq!(ctx.design.sdc, "");
}

const LOGIC_ROWS: [i32; 7] = [1, 2, 3, 4, 5, 6, 8];
const LOGIC_COLUMNS: std::ops::RangeInclusive<i32> = 1..=8;
const FANOUT_STRIDES: [usize; 3] = [1, 7, 29];
const INPUT_PAD_TILES: [(i32, i32); 3] = [(0, 4), (5, 0), (9, 8)];
const OUTPUT_PAD_TILES: [(i32, i32); 2] = [(0, 2), (6, 9)];
const BRAM_TILE: (i32, i32) = (4, 7);

struct Scattered {
    luts: Vec<CellId>,
    ffs: Vec<CellId>,
}

fn scattered(ctx: &mut Context) -> Scattered {
    let clk = add_net(ctx, "clk");
    ctx.design.net_edit(clk).set_clock_constraint(5000);
    let clock_pad = add_cell(ctx, "$io$clk", "IOB");
    drive(ctx, clk, clock_pad, "O");
    place(ctx, clock_pad, CLOCK_PAD_TILE, "IO0");
    let tiles: Vec<(i32, i32)> = LOGIC_ROWS
        .iter()
        .flat_map(|&y| LOGIC_COLUMNS.map(move |x| (x, y)))
        .collect();
    let (mut luts, mut ffs) = (Vec::new(), Vec::new());
    for (k, &tile) in tiles.iter().enumerate() {
        let slice = k % 8;
        let ff = add_cell(ctx, &format!("ff{k}"), "DFF");
        let lut = add_cell(ctx, &format!("lut{k}"), "LUT6");
        place(ctx, ff, tile, &format!("L{slice}_FF"));
        place(ctx, lut, tile, &format!("L{slice}_LUT"));
        sink(ctx, clk, ff, "CLK");
        let d = add_net(ctx, &format!("d{k}"));
        drive(ctx, d, lut, "F");
        sink(ctx, d, ff, "D");
        luts.push(lut);
        ffs.push(ff);
    }
    for (k, &ff) in ffs.iter().enumerate() {
        let q = add_net(ctx, &format!("q{k}"));
        drive(ctx, q, ff, "Q");
        for (input, stride) in FANOUT_STRIDES.iter().enumerate() {
            let lut = luts[(k + stride) % luts.len()];
            sink(ctx, q, lut, &format!("I[{input}]"));
        }
    }
    for (k, &tile) in INPUT_PAD_TILES.iter().enumerate() {
        let pad = add_cell(ctx, &format!("$io$in{k}"), "IOB");
        place(ctx, pad, tile, "IO1");
        let net = add_net(ctx, &format!("in{k}"));
        drive(ctx, net, pad, "O");
        for lut in luts.iter().skip(k).step_by(11) {
            sink(ctx, net, *lut, "I[3]");
        }
    }
    for (k, &tile) in OUTPUT_PAD_TILES.iter().enumerate() {
        let pad = add_cell(ctx, &format!("$io$out{k}"), "IOB");
        place(ctx, pad, tile, "IO0");
        let q = ctx
            .design
            .net_by_name(ctx.id(&format!("q{}", 17 * k)))
            .expect("q nets exist");
        sink(ctx, q, pad, "I");
    }
    Scattered { luts, ffs }
}

fn scattered_with_bram(ctx: &mut Context) -> Scattered {
    let design = scattered(ctx);
    let bram = add_cell(ctx, "bram", "BRAM_512X16");
    place(ctx, bram, BRAM_TILE, "RAM");
    let dout = add_net(ctx, "dout");
    drive(ctx, dout, bram, "DO[0]");
    for lut in design.luts.iter().step_by(5) {
        sink(ctx, dout, *lut, "I[4]");
    }
    let q = ctx
        .design
        .cell(design.ffs[30])
        .port_net(ctx.id("Q"))
        .expect("every register drives a q net");
    sink(ctx, q, bram, "DI[3]");
    design
}

fn model(ctx: &Context, classless_pips: ClasslessPips) -> InterconnectModel {
    InterconnectModel::new(ctx, classless_pips).expect("example chipdb has pip classes")
}

#[rstest]
#[case::one_search_per_sink(15)]
#[case::one_shared_search(16)]
fn exact_search_equals_exhaustive_search_when_sinks_are_added(#[case] first: usize) {
    let mut ctx = common::make_example_context();
    scattered(&mut ctx);
    let pin_wire = |pin| ctx.cell_pin_wire(pin).expect("every pin is placed");
    let net = ctx
        .design
        .net_by_name(ctx.id("clk"))
        .expect("the clock pad drives clk");
    let info = ctx.design.net(net);
    let model = model(&ctx, NOTIONAL);
    let exhaustive = model.exact_delays_from(
        ctx.chipdb(),
        pin_wire(info.driver().expect("clk is driven")),
    );
    let expected: Vec<(u32, DelayBounds)> = (0..)
        .zip(info.users())
        .map(|(user, &pin)| {
            let node = ctx.chipdb().routing_graph().node(pin_wire(pin));
            let delay = exhaustive
                .get(node)
                .expect("every sink of clk is reachable");
            (user, *delay)
        })
        .collect();
    assert!(expected.len() > first, "clk has too few sinks");
    for expected in [&expected[..first], &expected[..]] {
        let users: Vec<u32> = expected.iter().map(|&(user, _)| user).collect();
        let searched = model
            .net_delays(&ctx, InterconnectStage::Placed, net, &users)
            .expect("every sink of clk is reachable");
        assert_eq!(searched, expected);
    }
}

#[rstest]
#[case::luts_ffs_pads(scattered)]
#[case::luts_ffs_pads_bram(scattered_with_bram)]
fn placed_delays_equal_exhaustive_search_on_placed_design(
    #[case] design: fn(&mut Context) -> Scattered,
) {
    let mut ctx = common::make_example_context();
    design(&mut ctx);
    let model = model(&ctx, NOTIONAL);
    let pin_wire = |pin| ctx.cell_pin_wire(pin).expect("every pin is placed");
    let mut connections = 0;
    for (net, info) in ctx.design.iter_alive_nets() {
        if info.clock_constraint > 0 {
            continue;
        }
        let users: Vec<u32> = (0..info.users().len())
            .filter(|&user| info.users()[user].is_valid())
            .map(|user| u32::try_from(user).expect("few users"))
            .collect();
        let searched = model
            .net_delays(&ctx, InterconnectStage::Placed, net, &users)
            .expect("every data connection has a timed path");
        let source = pin_wire(info.driver().expect("every net is driven"));
        let exhaustive = model.exact_delays_from(ctx.chipdb(), source);
        connections += searched.len();
        for (user, delay) in searched {
            let sink = pin_wire(info.users()[user as usize]);
            let node = ctx.chipdb().routing_graph().node(sink);
            let name = ctx.name_of(info.name);
            assert_eq!(
                exhaustive.get(node),
                Some(&delay),
                "net {name}, user {user}"
            );
        }
    }
    assert!(
        connections > 150,
        "the design has {connections} connections"
    );
}

#[derive(Debug, Clone, Copy)]
enum ClockDefinition {
    NetConstraint,
    UserSdcNamedApart,
    Undefined,
}

impl ClockDefinition {
    const USER_SDC_NAME: &str = "sys";

    fn apply(self, ctx: &mut Context, clk: NetId) {
        let period_ps = ctx.design.net(clk).clock_constraint;
        match self {
            Self::NetConstraint => {}
            Self::UserSdcNamedApart => {
                ctx.design.net_edit(clk).set_clock_constraint(0);
                ctx.design.sdc = format!(
                    "create_clock -name {} -period {} [get_ports {{clk}}]\n",
                    Self::USER_SDC_NAME,
                    f64::from(period_ps) / 1000.0
                );
            }
            Self::Undefined => {
                ctx.design.net_edit(clk).set_clock_constraint(0);
            }
        }
    }

    fn rejects_clock_sink(
        self,
        result: Result<impl Sized, StaSessionError>,
        sink: NetSink,
    ) -> bool {
        match (self, result) {
            (
                Self::NetConstraint | Self::UserSdcNamedApart,
                Err(StaSessionError::IdealClockSink(rejected)),
            )
            | (Self::Undefined, Err(StaSessionError::UnclockedClockSink(rejected))) => {
                rejected == sink
            }
            _ => false,
        }
    }

    fn clock_sink_timing(self) -> SinkTiming {
        match self {
            Self::NetConstraint | Self::UserSdcNamedApart => {
                SinkTiming::Arc(ArcTiming::Propagated {
                    setup: None,
                    hold_slack_ns: None,
                })
            }
            Self::Undefined => SinkTiming::Arc(ArcTiming::NoArrival),
        }
    }
}

#[rstest]
#[case::placed(placed, InterconnectStage::Placed)]
#[case::routed(routed_direct, InterconnectStage::Routed)]
fn clock_sinks_carry_no_delay(
    #[case] design: fn(&mut Context) -> Chain,
    #[case] stage: InterconnectStage,
    #[values(
        ClockDefinition::NetConstraint,
        ClockDefinition::UserSdcNamedApart,
        ClockDefinition::Undefined
    )]
    clock: ClockDefinition,
) {
    let mut ctx = common::make_example_context();
    let chain = design(&mut ctx);
    clock.apply(&mut ctx, chain.clk);
    let mut session = session(&ctx, stage);
    for user in 0..2 {
        let clock_sink = NetSink {
            net: chain.clk,
            user,
        };
        assert!(clock.rejects_clock_sink(session.connection_delay(clock_sink), clock_sink));
        assert_eq!(
            session.sink_timing(clock_sink).unwrap(),
            clock.clock_sink_timing()
        );
        assert!(clock.rejects_clock_sink(
            session.set_connection_delays(&[(clock_sink, uniform(1))]),
            clock_sink
        ));
    }
}

#[rstest]
#[case::placed(placed, InterconnectStage::Placed)]
#[case::routed(routed_direct, InterconnectStage::Routed)]
fn unclocked_register_is_unconstrained(
    #[case] design: fn(&mut Context) -> Chain,
    #[case] stage: InterconnectStage,
) {
    let mut ctx = common::make_example_context();
    let chain = design(&mut ctx);
    ClockDefinition::Undefined.apply(&mut ctx, chain.clk);
    let session = session(&ctx, stage);
    for sink in [chain.q_sink(), chain.d_sink()] {
        assert_eq!(
            session.sink_timing(sink).unwrap(),
            SinkTiming::Arc(ArcTiming::NoArrival)
        );
    }
    assert_eq!(session.domains(), []);
}

fn clock_also_drives_lut(ctx: &mut Context) -> (Chain, NetSink) {
    let chain = placed(ctx);
    let user = u32::try_from(ctx.design.net(chain.clk).users().len()).expect("few users");
    sink(ctx, chain.clk, chain.lut, "I[4]");
    let data_sink = NetSink {
        net: chain.clk,
        user,
    };
    (chain, data_sink)
}

#[rstest]
fn clock_net_data_sink_is_no_clock_pin(
    #[values(
        ClockDefinition::NetConstraint,
        ClockDefinition::UserSdcNamedApart,
        ClockDefinition::Undefined
    )]
    clock: ClockDefinition,
) {
    let mut ctx = common::make_example_context();
    let (chain, data_sink) = clock_also_drives_lut(&mut ctx);
    clock.apply(&mut ctx, chain.clk);
    let session = session(&ctx, InterconnectStage::Placed);
    for user in 0..data_sink.user {
        let clock_sink = NetSink {
            net: chain.clk,
            user,
        };
        assert!(clock.rejects_clock_sink(session.connection_delay(clock_sink), clock_sink));
    }
    let pin_wire = |pin| ctx.cell_pin_wire(pin).expect("every pin is placed");
    let info = ctx.design.net(chain.clk);
    let source = pin_wire(info.driver().expect("the clock is driven"));
    let sink = pin_wire(info.users()[data_sink.user as usize]);
    let fastest = model(&ctx, NOTIONAL)
        .exact_delays_from(ctx.chipdb(), source)
        .get(ctx.chipdb().routing_graph().node(sink))
        .copied()
        .expect("the clock reaches the LUT");
    assert!(fastest.late_ps > 0);
    let expected = match clock {
        ClockDefinition::Undefined => DelayBounds::ZERO,
        ClockDefinition::NetConstraint | ClockDefinition::UserSdcNamedApart => fastest,
    };
    assert_eq!(session.connection_delay(data_sink).unwrap(), expected);
}

#[rstest]
#[case::net_constraint(ClockDefinition::NetConstraint, "clk")]
#[case::user_sdc_named_apart(ClockDefinition::UserSdcNamedApart, ClockDefinition::USER_SDC_NAME)]
fn propagated_clock_is_rejected(#[case] clock: ClockDefinition, #[case] name: &str) {
    let mut ctx = common::make_example_context();
    let chain = placed(&mut ctx);
    clock.apply(&mut ctx, chain.clk);
    writeln!(
        ctx.design.sdc,
        "set_propagated_clock [get_clocks {{{name}}}]"
    )
    .unwrap();
    let built = StaSession::build(&ctx, model(&ctx, NOTIONAL), InterconnectStage::Placed);
    assert!(matches!(
        built,
        Err(StaSessionError::PropagatedClock { clock }) if clock == name
    ));
}

#[rstest]
#[case::met_required_time(CritNorm::RequiredTime, 1.0, 4.0, 0.5, 0.75)]
#[case::met_wns_relaxed(CritNorm::WnsRelaxed, 1.0, 4.0, 0.5, 0.75)]
#[case::failing_required_time_saturates(CritNorm::RequiredTime, -0.5, 4.0, -1.0, 1.0)]
#[case::failing_wns_relaxed_is_marquardt_eq6(CritNorm::WnsRelaxed, -0.5, 4.0, -1.0, 0.9)]
#[case::worst_wns_relaxed(CritNorm::WnsRelaxed, -1.0, 4.0, -1.0, 1.0)]
#[case::slack_above_budget(CritNorm::WnsRelaxed, 6.0, 4.0, -1.0, 0.0)]
#[case::no_budget(CritNorm::RequiredTime, 0.0, 0.0, 0.0, 1.0)]
fn pair_criticality_normalises_slack(
    #[case] norm: CritNorm,
    #[case] slack_ns: f64,
    #[case] d_req_ns: f64,
    #[case] wns_ns: f64,
    #[case] expected: f64,
) {
    let budget = PairBudget {
        launch: ClockId(0),
        capture: ClockId(0),
        d_req_ns,
        wns_ns,
    };
    let actual = norm.pair_criticality(slack_ns, budget);
    assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
}

fn baseline_timed_sinks(ctx: &Context) -> Vec<NetSink> {
    ctx.design
        .iter_alive_nets()
        .flat_map(|(net, info)| {
            (0..info.users().len()).map(move |user| NetSink {
                net,
                user: u32::try_from(user).expect("net user index fits in u32"),
            })
        })
        .collect()
}

fn baseline_session_at(period_ps: DelayT) -> (Context, StaSession) {
    let mut ctx = placed_npnr_baseline(true);
    constrain_baseline_clock_net(&mut ctx, period_ps);
    let session = session(&ctx, InterconnectStage::Placed);
    (ctx, session)
}

#[rstest]
#[case::met("create_clock -name sys -period 20 [get_ports {clk_pad}]\n", 1)]
#[case::violating("create_clock -name sys -period 3 [get_ports {clk_pad}]\n", 1)]
#[case::two_pairs(
    "create_clock -name sys -period 3 [get_ports {clk_pad}]\n\
     create_clock -name vclk -period 3\n\
     set_input_delay -clock vclk 1 [get_ports {din\\[*\\]}]\n",
    2
)]
fn required_time_norm_is_the_ruststa_criticality(#[case] sdc: &str, #[case] pairs: usize) {
    let mut ctx = placed_npnr_baseline(false);
    ctx.design.sdc = sdc.to_owned();
    let session = session(&ctx, InterconnectStage::Placed);
    assert_eq!(session.pair_budgets().len(), pairs);
    for sink in baseline_timed_sinks(&ctx) {
        let ruststa = session
            .sink_timing(sink)
            .expect("a live user is a sink")
            .criticality()
            .map(eisenjoch::sta::Criticality::value);
        let normalised = session
            .normalised_criticality(sink, CritNorm::RequiredTime)
            .expect("a live user is a sink");
        assert_eq!(normalised, ruststa, "{sink:?}");
    }
}

#[rstest]
#[case::met(BASELINE_MET_PERIOD_PS, true)]
#[case::violating(BASELINE_VIOLATING_PERIOD_PS, false)]
fn wns_relaxed_norm_desaturates_only_a_failing_pair(#[case] period_ps: DelayT, #[case] met: bool) {
    const SATURATED: f64 = 1.0 - 1e-9;
    let (ctx, session) = baseline_session_at(period_ps);
    let [budget] = session.pair_budgets() else {
        panic!(
            "one clock gives one domain pair: {:?}",
            session.pair_budgets()
        );
    };
    let crits = |norm| -> Vec<f64> {
        baseline_timed_sinks(&ctx)
            .into_iter()
            .filter_map(|sink| {
                session
                    .normalised_criticality(sink, norm)
                    .expect("a live user is a sink")
            })
            .collect()
    };
    let (required, relaxed) = (crits(CritNorm::RequiredTime), crits(CritNorm::WnsRelaxed));
    let saturated = |crits: &[f64]| crits.iter().filter(|&&crit| crit >= SATURATED).count();
    assert_eq!(budget.wns_ns >= 0.0, met, "pair WNS {}", budget.wns_ns);
    if met {
        assert_eq!(relaxed, required);
        return;
    }
    let worst = relaxed.iter().copied().fold(0.0, f64::max);
    assert!(
        worst >= SATURATED,
        "the worst connection is critical: {worst}"
    );
    assert!(
        saturated(&relaxed) < saturated(&required),
        "{} relaxed against {} saturated",
        saturated(&relaxed),
        saturated(&required)
    );
}

fn fabulous_lc_context(features: &[(&str, &str)]) -> Context {
    let mut ctx = fixture_context("fabulous.bin");
    let lc = add_cell(&mut ctx, "lc", "FABULOUS_LC");
    for &(feature, value) in features {
        let key = ctx.id(feature);
        ctx.design
            .cell_edit(lc)
            .set_param(key, Property::bit_vector(value));
    }
    ctx
}

#[rstest]
#[case::combinational(&[], false)]
#[case::cleared_ff(&[("FF", "0")], false)]
#[case::registered(&[("FF", "1")], true)]
#[case::i0mux(&[("I0mux", "1")], false)]
#[case::registered_i0mux(&[("I0mux", "1"), ("FF", "1")], true)]
fn fabulous_lc_clocks_its_clk_net_only_in_a_registered_timing_variant(
    #[case] features: &[(&str, &str)],
    #[case] clocked: bool,
) {
    let mut ctx = fabulous_lc_context(features);
    let lc = ctx.design.cell_by_name(ctx.id("lc")).expect("LC cell");
    let clk = add_net(&mut ctx, "clk");
    sink(&mut ctx, clk, lc, "CLK");
    let out = add_net(&mut ctx, "out");
    drive(&mut ctx, out, lc, "O");

    let clocks = register_clock_nets(&ctx).expect("the chipdb has every FABULOUS_LC variant");

    assert_eq!(clocks.contains(&clk), clocked);
}

#[rstest]
#[case::not_a_bit("x")]
#[case::wider_than_a_bit("10")]
fn fabulous_lc_timing_feature_is_a_single_bit(#[case] value: &str) {
    let ctx = fabulous_lc_context(&[("FF", value)]);
    match register_clock_nets(&ctx) {
        Err(StaBuildError::InvalidFeature {
            feature,
            value: got,
            ..
        }) => {
            assert_eq!((feature.as_str(), got.as_str()), ("FF", value));
        }
        other => panic!("expected an invalid FF value, got {other:?}"),
    }
}

#[rstest]
#[case::register_first(["1", "0"])]
#[case::logic_first(["0", "1"])]
fn each_fabulous_lc_is_timed_by_its_own_variant(#[case] ff: [&str; 2]) {
    let mut ctx = fabulous_lc_context(&[]);
    ctx.populate_bel_buckets();
    let clk = add_net(&mut ctx, "clk");
    for (name, value) in ["first", "second"].into_iter().zip(ff) {
        let lc = add_cell(&mut ctx, name, "FABULOUS_LC");
        let key = ctx.id("FF");
        ctx.design
            .cell_edit(lc)
            .set_param(key, Property::bit_vector(value));
        let [input, output] = ["i", "o"].map(|end| add_net(&mut ctx, &format!("{name}_{end}")));
        sink(&mut ctx, clk, lc, "CLK");
        sink(&mut ctx, input, lc, "I0");
        drive(&mut ctx, output, lc, "O");
        let bel = ctx
            .bels_valid_for_cell_type(ctx.id("FABULOUS_LC"))
            .iter()
            .copied()
            .find(|&bel| ctx.bel(bel).is_available())
            .expect("the fabric has a free LC BEL");
        assert!(ctx.bind_bel(bel, lc, PlaceStrength::Placer));
    }

    let annotation =
        routed_back_annotation(&ctx, &model(&ctx, NOTIONAL)).expect("the design annotates");

    for (name, value) in ["first", "second"].into_iter().zip(ff) {
        let cell = annotation
            .cells
            .iter()
            .find(|cell| cell.instance == name)
            .expect("the LC is annotated");
        let launches = cell.iopaths.iter().any(|path| path.launch_edge.is_some());
        let through = cell.iopaths.iter().any(|path| path.from == "I0");
        assert_eq!((launches, through), (value == "1", value == "0"), "{name}");
    }
}

#[rstest]
#[case::logic_cell(fixture_context("fabulous.bin"), "FABULOUS_LC", ["I0", "I1"], "O", "EN")]
#[case::lut(Context::new(common::npnr_baseline_chipdb_with_lut()), "LUT4", ["I[0]", "I[1]"], "F", "MISSING")]
fn only_an_unconnected_input_that_is_no_table_input_gets_a_warning(
    #[case] mut ctx: Context,
    #[case] cell_type: &str,
    #[case] table_inputs: [&str; 2],
    #[case] output: &str,
    #[case] other_input: &str,
    #[values(false, true)] leaves_other_open: bool,
) {
    let net = add_net(&mut ctx, "net");
    let full = add_cell(&mut ctx, "full", cell_type);
    let narrow = add_cell(&mut ctx, "narrow", cell_type);
    for input in table_inputs {
        sink(&mut ctx, net, full, input);
    }
    sink(&mut ctx, net, narrow, table_inputs[0]);
    sink(&mut ctx, net, full, other_input);
    if !leaves_other_open {
        sink(&mut ctx, net, narrow, other_input);
    }
    for (name, cell) in [("full_o", full), ("narrow_o", narrow)] {
        let net = add_net(&mut ctx, name);
        drive(&mut ctx, net, cell, output);
    }

    let session = StaSession::build_ideal(&ctx, model(&ctx, NOTIONAL)).expect("session builds");
    let report = session.report(&ctx, 1).expect("reports");

    let unconnected: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "T0010")
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    let warning =
        format!("1 unconnected instance input pin(s): narrow/{other_input} (STA-REQ-0002)");
    let expected: &[&str] = if leaves_other_open { &[&warning] } else { &[] };
    assert_eq!(unconnected, expected);
}

fn corners(fast: i32, slow: i32) -> TimingValue {
    TimingValue {
        fast_min: fast,
        fast_max: fast,
        slow_min: slow,
        slow_max: slow,
    }
}

#[rstest]
#[case::wire_without_node_class(-1, DelayBounds { early_ps: 100, late_ps: 150 })]
#[case::wire_rc_truncated_per_corner(0, DelayBounds { early_ps: 112, late_ps: 205 })]
fn pip_delay_adds_the_driven_node_wire_rc(
    #[case] driven_node_class: i32,
    #[case] expected: DelayBounds,
) {
    let ctx = Context::new(make_test_chipdb_with_wire_rc(SyntheticWireRc {
        pip_out_res: corners(200_000, 400_000),
        driven_node_class,
        node_res: corners(100_000, 300_000),
        node_cap: corners(50, 100),
    }));
    let model = InterconnectModel::new(&ctx, ClasslessPips::Reject)
        .expect("every pip and wire class is in range");
    assert_eq!(
        model.pip_delay(ctx.chipdb(), PipId::new(0, 0)),
        Some(expected)
    );
}

const CGRA_IO_TILE: (i32, i32) = (1, 0);
const CGRA_PE_TILE: (i32, i32) = (1, 1);
const CGRA_PERIOD_PS: i32 = 10_000;
const BEFORE_NEXT_CYCLE: [((i32, i32), &str, &str); 1] =
    [(CGRA_IO_TILE, "c0.S_to_fabric[0]", "c0.out0[0]_internal")];
const NEXT_CYCLE: [((i32, i32), &str, &str); 2] = [
    (
        CGRA_IO_TILE,
        "c0.out0[0]_internal",
        "out0_0_to_1_NextCycle[0]",
    ),
    (CGRA_IO_TILE, "out0_0_to_1_NextCycle[0]", "c1.out0[0]"),
];
const AFTER_NEXT_CYCLE: [((i32, i32), &str, &str); 3] = [
    (CGRA_PE_TILE, "c1.in2[0]", "c1.out2[0]_internal"),
    (CGRA_PE_TILE, "c1.out2[0]_internal", "c1.out2[0]"),
    (CGRA_IO_TILE, "c1.in0[0]", "c1.S_from_fabric[0]"),
];

fn cgra_pip(ctx: &Context, ((x, y), src, dst): ((i32, i32), &str, &str)) -> PipId {
    let chipdb = ctx.chipdb();
    let tile = chipdb.tile_by_xy(x, y);
    chipdb
        .pips()
        .find(|&pip| {
            pip.tile() == tile
                && chipdb.wire_name(chipdb.pip_src_tile_wire(pip)) == src
                && chipdb.wire_name(chipdb.pip_dst_tile_wire(pip)) == dst
        })
        .unwrap_or_else(|| panic!("X{x}Y{y} has pip {src} -> {dst}"))
}

/// Pad `a` in context 0 drives pad `b` in context 1 through one NextCycle register, with each
/// clock in `clocks` driven by its own unplaced pad and the pads timed against the first clock.
fn cgra_next_cycle_net(clocks: &[&str]) -> (Context, NetId) {
    let mut ctx = fixture_context("fabulous_cgra.bin");
    for &clock in clocks {
        let pad = add_cell(&mut ctx, &format!("$io${clock}"), "$nextpnr_IBUF");
        let net = add_net(&mut ctx, clock);
        drive(&mut ctx, net, pad, "O");
        ctx.design
            .net_edit(net)
            .set_clock_constraint(CGRA_PERIOD_PS);
    }
    if let Some(clock) = clocks.first() {
        ctx.design.sdc = format!(
            "set_input_delay -clock {clock} 0 [get_ports a]\nset_output_delay -clock {clock} 0 [get_ports b]\n"
        );
    }
    let a = add_cell(&mut ctx, "$io$a", "$nextpnr_IBUF");
    let b = add_cell(&mut ctx, "$io$b", "$nextpnr_OBUF");
    let net = add_net(&mut ctx, "ab");
    drive(&mut ctx, net, a, "to_fabric[0]");
    sink(&mut ctx, net, b, "from_fabric[0]");
    place(&mut ctx, a, CGRA_IO_TILE, "c0.S_IO");
    place(&mut ctx, b, CGRA_IO_TILE, "c1.S_IO");
    let pips: Vec<PipId> = BEFORE_NEXT_CYCLE
        .into_iter()
        .chain(NEXT_CYCLE)
        .chain(AFTER_NEXT_CYCLE)
        .map(|pip| cgra_pip(&ctx, pip))
        .collect();
    let source = ctx.chipdb().pip_src_wire(pips[0]);
    bind_net_tree(&mut ctx, net, source, pips).expect("wires are free");
    (ctx, net)
}

fn cgra_pad(ctx: &Context, name: &str, port: &str) -> PathPoint {
    let cell = ctx.design.cell_by_name(ctx.id(name)).expect("pad exists");
    PathPoint::Pin(CellPin::new(cell, ctx.id(port)))
}

#[rstest]
#[case::capture_ends_the_path(RegisterSide::Capture, &BEFORE_NEXT_CYCLE[..])]
#[case::launch_starts_the_path(RegisterSide::Launch, &AFTER_NEXT_CYCLE[..])]
fn next_cycle_crossing_is_a_register_on_the_clock(
    #[case] side: RegisterSide,
    #[case] segment: &[((i32, i32), &str, &str)],
) {
    let (ctx, net) = cgra_next_cycle_net(&["clk"]);
    let model = InterconnectModel::new(&ctx, NOTIONAL).expect("model");
    let segment_ps: DelayT = segment
        .iter()
        .map(|&pip| {
            model
                .pip_delay(ctx.chipdb(), cgra_pip(&ctx, pip))
                .expect("CGRA pips are timed")
                .late_ps
        })
        .sum();
    let register = PathPoint::NextCycle(NextCyclePoint {
        sink: NetSink { net, user: 0 },
        register: 0,
        side,
    });
    let (start, end) = match side {
        RegisterSide::Capture => (cgra_pad(&ctx, "$io$a", "to_fabric[0]"), register),
        RegisterSide::Launch => (register, cgra_pad(&ctx, "$io$b", "from_fabric[0]")),
    };
    let session = StaSession::build(&ctx, model, InterconnectStage::Routed).expect("session");
    let report = session.report(&ctx, 2).expect("the crossing reports");
    let [domain] = &report.domains[..] else {
        panic!("one clock gives one domain: {report}");
    };
    let path = domain
        .worst_paths
        .iter()
        .find(|path| path.pins.last().map(|pin| pin.point) == Some(end))
        .unwrap_or_else(|| panic!("a path ends at {end:?}: {report}"));
    let last = path.pins.last().expect("a path has pins");
    assert_eq!(path.pins[0].point, start);
    assert!((last.arrival_ns - f64::from(segment_ps) / 1000.0).abs() < SLACK_TOLERANCE_NS);
    assert!(
        (path.slack_ns - f64::from(CGRA_PERIOD_PS - segment_ps) / 1000.0).abs()
            < SLACK_TOLERANCE_NS
    );
}

#[rstest]
#[case::no_clock(&[])]
#[case::two_clocks(&["clk", "clk2"])]
fn next_cycle_crossing_needs_exactly_one_clock(#[case] clocks: &[&str]) {
    let (ctx, _) = cgra_next_cycle_net(clocks);
    let model = InterconnectModel::new(&ctx, NOTIONAL).expect("model");
    let err = StaSession::build(&ctx, model, InterconnectStage::Routed)
        .expect_err("the cut needs one clock");
    assert!(
        matches!(err, StaSessionError::Build(StaBuildError::NextCycleClock { clocks: count }) if count == clocks.len()),
        "{err}"
    );
}

#[test]
fn next_cycle_sink_rejects_a_single_connection_delay() {
    let (ctx, net) = cgra_next_cycle_net(&["clk"]);
    let model = InterconnectModel::new(&ctx, NOTIONAL).expect("model");
    let mut session = StaSession::build(&ctx, model, InterconnectStage::Routed).expect("session");
    let sink = NetSink { net, user: 0 };
    let err = session
        .set_connection_delays(&[(sink, DelayBounds::ZERO)])
        .expect_err("a cut sink has one delay per segment");
    assert!(
        matches!(err, StaSessionError::NextCycleSink(rejected) if rejected == sink),
        "{err}"
    );
}
