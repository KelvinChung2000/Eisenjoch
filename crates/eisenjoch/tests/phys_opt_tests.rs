mod common;

use std::collections::BTreeMap;

use eisenjoch::chipdb::{BelId, Loc};
use eisenjoch::common::{DelayT, PlaceStrength};
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, CellInfo, NetId, PortData, PortType};
use eisenjoch::placer::{
    insert_hold_buffers, optimise_setup, HoldBufferCfg, HoldBufferStats, SetupOptCfg, SetupOptStats,
};
use eisenjoch::router::net::collect_routable_nets;
use eisenjoch::router::nroute::{
    optimise_with_trial_routes, NRouteCfg, TimingDrivenCfg, TrialRouteCfg, TrialRouteOutcome,
};
use eisenjoch::router::validate::validate_all_routed;
use eisenjoch::router::NRoute;
use eisenjoch::sta::{
    InterconnectModel, InterconnectStage, PlacedEstimate, SlackSummary, StaSession,
    NOTIONAL_CLASSLESS_PIPS,
};
use rstest::rstest;

const CAPTURE_LATE_PS: DelayT = 2000;

fn skewed_baseline(period_ps: DelayT) -> Context {
    let mut ctx = common::placed_npnr_baseline();
    let clk_buf = ctx.id("clk_buf");
    let clk_buf = ctx.design.cell_by_name(clk_buf).expect("fixture clock");
    let clk = ctx.design.cell(clk_buf).port_net(ctx.id("O"));
    ctx.design
        .net_edit(clk.expect("clk_buf drives the clock"))
        .set_clock_constraint(period_ps);
    let table = common::odd_columns_capture_late(&ctx, CAPTURE_LATE_PS);
    ctx.set_clock_skew(table).expect("the table fits");
    ctx.set_validity_check(std::sync::Arc::new(slice_is_valid));
    ctx
}

/// Upstream's `slice_valid` of the example uarch: a register takes D from its slice's LUT
/// output, or from the wire of that LUT's last input when the LUT leaves it unused.
fn slice_is_valid(ctx: &Context, bel: BelId) -> bool {
    let loc = ctx.chipdb().bel_loc(bel);
    let bound = |z| {
        let bel = ctx.bel_by_location(Loc::new(loc.x, loc.y, z))?;
        let cell = ctx.conflicting_bel_cell(bel)?;
        Some(ctx.design.cell(cell))
    };
    let of_type = |cell: &&CellInfo, name| ctx.name_of(cell.cell_type) == name;
    let lut = bound(loc.z & !1).filter(|cell| of_type(cell, "LUT4"));
    let ff = bound(loc.z | 1).filter(|cell| of_type(cell, "DFF"));
    let (Some(lut), Some(ff)) = (lut, ff) else {
        return true;
    };
    let net = |cell: &CellInfo, port| cell.port_net(ctx.id(port));
    net(ff, "D") == net(lut, "F") || net(lut, "I[3]").is_none()
}

fn buffer(ctx: &mut Context, detour_limit_ps: DelayT) -> HoldBufferStats {
    let cfg = HoldBufferCfg { detour_limit_ps };
    let stats = insert_hold_buffers(ctx, &cfg).expect("the baseline times");
    assert_legal(ctx);
    stats
}

fn assert_legal(ctx: &Context) {
    let mut bels = ctx
        .design
        .iter_alive_cells()
        .filter_map(|(_, cell)| cell.bel);
    assert!(bels.all(|bel| ctx.is_bel_location_valid(bel)));
}

fn session(ctx: &Context, stage: InterconnectStage) -> StaSession {
    let model = InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS, PlacedEstimate::ExactSearch)
        .expect("the fixture has pip classes");
    StaSession::build(ctx, model, stage)
        .and_then(|session| session.with_clock_skew(ctx))
        .expect("the design times")
}

fn setup_wns_ps(ctx: &Context) -> DelayT {
    let wns_ns = session(ctx, InterconnectStage::Placed).domains()[0].wns_ns;
    (wns_ns * 1_000.0).round() as DelayT
}

#[rstest]
#[case::without_buffers(false)]
#[case::with_buffers(true)]
fn buffers_clear_hold_without_the_router_hold_fix(#[case] buffered: bool) {
    let mut ctx = skewed_baseline(20_000);
    if buffered {
        let stats = buffer(&mut ctx, 0);
        assert!(stats.buffers > 0);
        assert_eq!(stats.unfixed_endpoints, 0);
    }
    let cfg = NRouteCfg {
        timing: Some(TimingDrivenCfg {
            hold_fix: false,
            ..TimingDrivenCfg::default()
        }),
        ..NRouteCfg::default()
    };
    let nets = collect_routable_nets(&ctx);
    NRoute
        .route_nets_report(&mut ctx, &cfg, &nets)
        .expect("negotiation converges");
    validate_all_routed(&ctx).expect("every net is routed and no wire is shared");
    let signed_off = session(&ctx, InterconnectStage::Routed);
    assert!(signed_off.sta().black_boxes().is_empty());
    assert_eq!(signed_off.domains()[0].failing_endpoints, 0);
    let failing_hold = signed_off.hold_domains()[0].failing_endpoints;
    assert_eq!(failing_hold == 0, buffered);
}

#[test]
fn violations_within_the_detour_limit_get_no_buffer() {
    let mut ctx = skewed_baseline(20_000);
    let cells = ctx.design.num_cells();
    assert_eq!(
        buffer(&mut ctx, CAPTURE_LATE_PS),
        HoldBufferStats::default()
    );
    assert_eq!(ctx.design.num_cells(), cells);
}

#[derive(Debug, Clone, Copy)]
enum Period {
    JustMet,
    OutOfReach,
}

#[rstest]
#[case::period_just_met(Period::JustMet, true)]
#[case::no_path_has_slack(Period::OutOfReach, false)]
fn buffers_spend_only_setup_slack(#[case] period: Period, #[case] fixed: bool) {
    let just_met_ps = 20_000 - setup_wns_ps(&skewed_baseline(20_000));
    let mut ctx = skewed_baseline(match period {
        Period::JustMet => just_met_ps,
        Period::OutOfReach => 100,
    });
    let before = setup_wns_ps(&ctx);
    let stats = buffer(&mut ctx, 0);
    assert_eq!(
        (stats.buffers > 0, stats.unfixed_endpoints == 0),
        (fixed, fixed)
    );
    assert_eq!(setup_wns_ps(&ctx), before);
}

fn optimise(ctx: &mut Context) -> SetupOptStats {
    let before = setup_wns_ps(ctx);
    let stats = optimise_setup(ctx, &SetupOptCfg::default()).expect("the baseline times");
    assert_legal(ctx);
    let in_ps = |slack: SlackSummary| (slack.wns_ns * 1_000.0).round() as DelayT;
    assert_eq!(
        (in_ps(stats.before), in_ps(stats.after)),
        (before, setup_wns_ps(ctx)),
        "the incremental session agrees with a fresh one"
    );
    stats
}

#[rstest]
#[case::just_missed(100, true)]
#[case::out_of_reach(6_000, false)]
fn replicas_raise_the_worst_setup_slack(#[case] missed_by_ps: DelayT, #[case] met: bool) {
    let just_met_ps = 20_000 - setup_wns_ps(&skewed_baseline(20_000));
    let mut ctx = skewed_baseline(just_met_ps - missed_by_ps);
    let stats = optimise(&mut ctx);
    assert!(stats.replicas > 0);
    assert!(stats.after.wns_ns > stats.before.wns_ns);
    assert_eq!(stats.after.is_met(), met);

    let design = &ctx.design;
    for (_, replica) in design.iter_alive_cells() {
        let Some(stem) = ctx.name_of(replica.name).strip_prefix("$replica$") else {
            continue;
        };
        let (original, _) = stem.rsplit_once('$').expect("a replica is numbered");
        let original = design.cell_by_name(ctx.id(original));
        let original = design.cell(original.expect("a replica names its original"));
        let inputs = |cell: &CellInfo| -> BTreeMap<String, Option<NetId>> {
            let is_input = |(_, data): &(_, &PortData)| data.port_type() == PortType::In;
            let inputs = cell.ports().iter().filter(is_input);
            inputs
                .map(|(&port, data)| (ctx.name_of(port).to_owned(), data.net()))
                .collect()
        };
        assert_eq!(inputs(replica), inputs(original));
        assert_eq!(replica.params, original.params);
    }
}

fn moves_by_placed_delay(ctx: &mut Context) -> usize {
    optimise(ctx).moves
}

fn moves_by_trial_routes(ctx: &mut Context) -> usize {
    let cfg = TrialRouteCfg {
        target_slack_ns: 0.0,
        ..TrialRouteCfg::default()
    };
    let outcome = optimise_with_trial_routes(ctx, &cfg).expect("the baseline times");
    let TrialRouteOutcome::Optimised(stats) = outcome else {
        panic!("the critical nets of the baseline route together");
    };
    assert_legal(ctx);
    assert!(stats.after.wns_ns > stats.before.wns_ns);
    let placed_wns_ps = setup_wns_ps(ctx);
    let trial_wns_ps = (stats.after.wns_ns * 1_000.0).round() as DelayT;
    assert!(trial_wns_ps <= placed_wns_ps, "a route beats the fastest");
    stats.moves
}

#[rstest]
#[case::lut("LUT4")]
#[case::register("DFF")]
fn a_badly_placed_cell_moves_back(
    #[case] cell_type: &str,
    #[values(moves_by_placed_delay, moves_by_trial_routes)] moves: fn(&mut Context) -> usize,
) {
    let just_met_ps = 20_000 - setup_wns_ps(&skewed_baseline(20_000));
    let mut ctx = skewed_baseline(just_met_ps);
    ctx.ensure_bel_buckets();
    let ty = ctx.id(cell_type);
    let bels = ctx.bels_valid_for_cell_type(ty);
    let cells: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| cell.cell_type == ty)
        .map(|(id, _)| id)
        .collect();
    let mut free: Vec<BelId> = bels
        .iter()
        .copied()
        .filter(|&bel| ctx.bel(bel).is_available())
        .collect();
    free.reverse();
    free.truncate(4);
    for cell in cells {
        let home = ctx.design.cell(cell).bel.expect("the baseline is placed");
        for &bel in &free {
            ctx.unbind_bel(home);
            assert!(ctx.bind_bel(bel, cell, PlaceStrength::Weak));
            if slice_is_valid(&ctx, bel) && setup_wns_ps(&ctx) < 0 {
                assert!(moves(&mut ctx) > 0);
                return;
            }
            ctx.unbind_bel(bel);
            assert!(ctx.bind_bel(home, cell, PlaceStrength::Weak));
        }
    }
    panic!("no {cell_type} of the baseline fails setup when it moves");
}
