mod common;

use eisenjoch::chipdb::{BelId, PipId, WireId};
use eisenjoch::common::{DelayT, PlaceStrength};
use eisenjoch::context::Context;
use eisenjoch::metrics::{compute_bbox, BoundingBox};
use eisenjoch::netlist::NetId;
use eisenjoch::netlist::PortType;
use eisenjoch::router::astar::{
    astar_search, default_pip_cost, AStarOptions, PathCostModel, VisitBudget,
};
use eisenjoch::router::common::NegotiationCfg;
use eisenjoch::router::cost_to_go::{CostToGo, Reach, UNREACHABLE};
use eisenjoch::router::nroute::{
    astar_route_nroute, floor_penalty, DelayWeight, NRouteCfg, NRouteState, NetMargins,
};
use rstest::rstest;
use rustc_hash::FxHashSet;
use std::num::NonZeroU32;

/// Helper: create an FxHashSet from a slice of WireIds.
fn wire_set(wires: &[WireId]) -> FxHashSet<WireId> {
    wires.iter().copied().collect()
}

fn nroute_state(cfg: &NRouteCfg) -> NRouteState {
    NRouteState::new(cfg.negotiation.clone())
}

fn route_nroute(
    ctx: &Context,
    sources: &[WireId],
    sink: WireId,
    state: &NRouteState,
    bbox: BoundingBox,
) -> Option<Vec<PipId>> {
    let mut cost_to_go = CostToGo::new(ctx, sink, bbox, floor_penalty(&state.cfg));
    astar_route_nroute(
        ctx,
        &wire_set(sources),
        NetId::from_raw(0),
        state,
        &mut cost_to_go,
        DelayWeight::UNIT,
    )
}

#[test]
fn bbox_contains_within() {
    let bb = BoundingBox {
        x0: 0,
        y0: 0,
        x1: 3,
        y1: 3,
    };
    assert!(bb.contains(0, 0));
    assert!(bb.contains(1, 2));
    assert!(bb.contains(3, 3));
}

#[test]
fn bbox_contains_boundary() {
    let bb = BoundingBox {
        x0: 1,
        y0: 1,
        x1: 5,
        y1: 5,
    };
    assert!(bb.contains(1, 1));
    assert!(bb.contains(5, 1));
    assert!(bb.contains(1, 5));
    assert!(bb.contains(5, 5));
}

#[test]
fn bbox_excludes_outside() {
    let bb = BoundingBox {
        x0: 1,
        y0: 1,
        x1: 3,
        y1: 3,
    };
    assert!(!bb.contains(0, 0));
    assert!(!bb.contains(4, 2));
    assert!(!bb.contains(2, 4));
}

#[test]
fn bbox_single_point() {
    let bb = BoundingBox {
        x0: 2,
        y0: 3,
        x1: 2,
        y1: 3,
    };
    assert!(bb.contains(2, 3));
    assert!(!bb.contains(1, 3));
}

#[test]
fn compute_bbox_no_placed_cells() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("unplaced_net"));
    let bb = compute_bbox(&ctx, net_idx, 0);
    assert_eq!(bb.x0, 0);
    assert_eq!(bb.y0, 0);
    assert_eq!(bb.x1, ctx.chipdb().width() - 1);
    assert_eq!(bb.y1, ctx.chipdb().height() - 1);
}

#[test]
fn compute_bbox_single_cell() {
    let mut ctx = common::make_context();
    let lut_type = ctx.id("LUT6");
    let port = ctx.id("I0");
    let cell_idx = ctx.design.add_cell(ctx.id("driver"), lut_type);
    ctx.design.cell_edit(cell_idx).add_port(port, PortType::Out);
    ctx.bind_bel(BelId::new(0, 0), cell_idx, PlaceStrength::Placer);
    let net_idx = ctx.design.add_net(ctx.id("test_net"));
    ctx.design.net_edit(net_idx).set_driver(cell_idx, port);
    let bb = compute_bbox(&ctx, net_idx, 0);
    assert_eq!((bb.x0, bb.y0, bb.x1, bb.y1), (0, 0, 0, 0));
}

#[test]
fn compute_bbox_with_margin() {
    let mut ctx = common::make_context();
    let lut_type = ctx.id("LUT6");
    let port = ctx.id("I0");
    let cell_idx = ctx.design.add_cell(ctx.id("driver"), lut_type);
    ctx.design.cell_edit(cell_idx).add_port(port, PortType::Out);
    ctx.bind_bel(BelId::new(0, 0), cell_idx, PlaceStrength::Placer);
    let net_idx = ctx.design.add_net(ctx.id("test_net"));
    ctx.design.net_edit(net_idx).set_driver(cell_idx, port);
    let bb = compute_bbox(&ctx, net_idx, 1);
    assert_eq!((bb.x0, bb.y0, bb.x1, bb.y1), (0, 0, 1, 1));
}

#[test]
fn wire_cost_base_only() {
    let state = nroute_state(&NRouteCfg::default());
    assert!((state.wire_cost(WireId::new(0, 0), NetId::from_raw(0)) - 1.0).abs() < f64::EPSILON);
}

#[test]
fn wire_cost_with_congestion() {
    let cfg = NRouteCfg {
        negotiation: NegotiationCfg {
            base_cost: 1.0,
            present_cost_multiplier: 2.0,
            initial_present_cost: 1.0,
            history_cost_multiplier: 1.0,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    };
    let mut state = nroute_state(&cfg);
    let wire = WireId::new(0, 0);
    let net_a = NetId::from_raw(0);
    let net_b = NetId::from_raw(1);
    state.wire_usage.insert(wire, 1);
    state.wire_owner.insert(wire, net_a);
    assert!((state.wire_cost(wire, net_a) - 1.0).abs() < f64::EPSILON);
    assert!((state.wire_cost(wire, net_b) - 3.0).abs() < f64::EPSILON);
}

#[test]
fn wire_cost_with_history() {
    let cfg = NRouteCfg {
        negotiation: NegotiationCfg {
            base_cost: 1.0,
            present_cost_multiplier: 2.0,
            initial_present_cost: 1.0,
            history_cost_multiplier: 3.0,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    };
    let mut state = nroute_state(&cfg);
    let wire = WireId::new(0, 0);
    state.wire_history.insert(wire, 5.0);
    assert!((state.wire_cost(wire, NetId::from_raw(0)) - 16.0).abs() < f64::EPSILON);
}

#[test]
fn wire_cost_combined() {
    let cfg = NRouteCfg {
        negotiation: NegotiationCfg {
            base_cost: 1.0,
            present_cost_multiplier: 2.0,
            initial_present_cost: 1.0,
            history_cost_multiplier: 1.0,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    };
    let mut state = nroute_state(&cfg);
    let wire = WireId::new(0, 0);
    state.wire_usage.insert(wire, 2);
    state.wire_owner.insert(wire, NetId::from_raw(0));
    state.wire_history.insert(wire, 1.0);
    assert!((state.wire_cost(wire, NetId::from_raw(1)) - 6.0).abs() < f64::EPSILON);
}

#[test]
fn update_history_no_congestion() {
    let mut state = nroute_state(&NRouteCfg::default());
    let wire = WireId::new(0, 0);
    state.wire_usage.insert(wire, 1);
    state.update_history();
    assert!(!state.wire_history.contains_key(&wire));
}

#[test]
fn update_history_with_congestion() {
    let mut state = nroute_state(&NRouteCfg::default());
    let wire = WireId::new(0, 0);
    state.wire_usage.insert(wire, 3);
    state.update_history();
    assert!((state.wire_history[&wire] - 2.0).abs() < f64::EPSILON);
}

#[test]
fn update_history_accumulates() {
    let mut state = nroute_state(&NRouteCfg::default());
    let wire = WireId::new(0, 0);
    state.wire_usage.insert(wire, 2);
    state.update_history();
    let after_one = state.wire_history[&wire];
    state.update_history();
    let after_two = state.wire_history[&wire];

    // `update_history` is PathFinder-style: existing history decays by 0.9
    // before the fresh excess (usage - 1 = 1) is added, so repeated overuse
    // accumulates towards a bounded limit instead of growing without end.
    // Two passes therefore give 0.9 * 1.0 + 1.0, not a plain 2.0.
    assert!((after_one - 1.0).abs() < 1e-12);
    assert!((after_two - 1.9).abs() < 1e-12);
    assert!(after_two > after_one, "repeated overuse must accumulate");
}

#[test]
fn update_usage_empty_design() {
    let ctx = common::make_context();
    let mut state = nroute_state(&NRouteCfg::default());
    state.update_usage(&ctx.design);
    assert!(state.wire_usage.is_empty());
    assert!(state.wire_owner.is_empty());
}

#[test]
fn update_usage_single_net() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("net_a"));
    let wire = WireId::new(0, 0);
    ctx.design
        .net_edit(net_idx)
        .add_wire(wire, None, PlaceStrength::Strong);
    let mut state = nroute_state(&NRouteCfg::default());
    state.update_usage(&ctx.design);
    assert_eq!(state.wire_usage[&wire], 1);
    assert_eq!(state.wire_owner[&wire], net_idx);
}

#[test]
fn update_usage_multiple_nets_same_wire() {
    let mut ctx = common::make_context();
    let wire = WireId::new(0, 0);
    let net_a = ctx.design.add_net(ctx.id("net_a"));
    let net_b = ctx.design.add_net(ctx.id("net_b"));
    ctx.design
        .net_edit(net_a)
        .add_wire(wire, None, PlaceStrength::Strong);
    ctx.design
        .net_edit(net_b)
        .add_wire(wire, None, PlaceStrength::Strong);
    let mut state = nroute_state(&NRouteCfg::default());
    state.update_usage(&ctx.design);
    assert_eq!(state.wire_usage[&wire], 2);
    let owner = state.wire_owner[&wire];
    assert!(owner == net_a || owner == net_b);
}

#[test]
fn find_congested_nets_none() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("net_a"));
    ctx.design
        .net_edit(net_idx)
        .add_wire(WireId::new(0, 0), None, PlaceStrength::Strong);
    let mut state = nroute_state(&NRouteCfg::default());
    state.update_usage(&ctx.design);
    assert!(state.find_congested_nets(&ctx.design).is_empty());
}

#[test]
fn find_congested_nets_shared_wire() {
    let mut ctx = common::make_context();
    let wire = WireId::new(0, 0);
    let net_a = ctx.design.add_net(ctx.id("net_a"));
    let net_b = ctx.design.add_net(ctx.id("net_b"));
    ctx.design
        .net_edit(net_a)
        .add_wire(wire, None, PlaceStrength::Strong);
    ctx.design
        .net_edit(net_b)
        .add_wire(wire, None, PlaceStrength::Strong);
    let mut state = nroute_state(&NRouteCfg::default());
    state.update_usage(&ctx.design);
    let set: FxHashSet<NetId> = state.find_congested_nets(&ctx.design).into_iter().collect();
    assert!(set.contains(&net_a));
    assert!(set.contains(&net_b));
}

// nRoute's private priority queue was retired when the A* search moved to
// the shared `router::astar` kernel. Heap ordering is now covered by that
// module's unit test.

#[test]
fn astar_nroute_same_wire_returns_empty_path() {
    let ctx = common::make_context();
    let state = nroute_state(&NRouteCfg::default());
    let wire = WireId::new(0, 0);
    let bbox = BoundingBox {
        x0: 0,
        y0: 0,
        x1: 1,
        y1: 1,
    };
    assert!(route_nroute(&ctx, &[wire], wire, &state, bbox)
        .unwrap()
        .is_empty());
}

#[test]
fn astar_nroute_single_pip_path() {
    let ctx = common::make_context();
    let state = nroute_state(&NRouteCfg::default());
    let bbox = BoundingBox {
        x0: 0,
        y0: 0,
        x1: 1,
        y1: 1,
    };
    assert_eq!(
        route_nroute(&ctx, &[WireId::new(0, 0)], WireId::new(0, 1), &state, bbox).unwrap(),
        vec![PipId::new(0, 0)]
    );
}

#[test]
fn astar_nroute_no_path_returns_none() {
    let ctx = common::make_context();
    let state = nroute_state(&NRouteCfg::default());
    let bbox = BoundingBox {
        x0: 0,
        y0: 0,
        x1: 1,
        y1: 1,
    };
    assert!(route_nroute(&ctx, &[WireId::new(0, 1)], WireId::new(0, 0), &state, bbox).is_none());
}

#[test]
fn astar_nroute_bbox_prunes_out_of_range() {
    let ctx = common::make_context();
    let state = nroute_state(&NRouteCfg::default());
    let bbox = BoundingBox {
        x0: 0,
        y0: 0,
        x1: 0,
        y1: 0,
    };
    assert!(route_nroute(&ctx, &[WireId::new(0, 0)], WireId::new(1, 0), &state, bbox).is_none());
}

#[test]
fn astar_nroute_empty_sources_returns_none() {
    let ctx = common::make_context();
    let state = nroute_state(&NRouteCfg::default());
    let bbox = BoundingBox {
        x0: 0,
        y0: 0,
        x1: 1,
        y1: 1,
    };
    assert!(route_nroute(&ctx, &[], WireId::new(0, 1), &state, bbox).is_none());
}

#[test]
fn present_cost_initialized_from_config() {
    let cfg = NRouteCfg {
        negotiation: NegotiationCfg {
            initial_present_cost: 2.5,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    };
    let state = nroute_state(&cfg);
    assert!((state.present_cost - 2.5).abs() < f64::EPSILON);
}

#[test]
fn present_cost_grows() {
    let cfg = NRouteCfg {
        negotiation: NegotiationCfg {
            initial_present_cost: 1.0,
            present_cost_growth: 2.0,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    };
    let mut state = nroute_state(&cfg);
    state.present_cost *= state.cfg.present_cost_growth;
    state.present_cost *= state.cfg.present_cost_growth;
    assert!((state.present_cost - 4.0).abs() < f64::EPSILON);
}

fn nets(raw: &[u32]) -> Vec<NetId> {
    raw.iter().copied().map(NetId::from_raw).collect()
}

#[rstest]
#[case::every_pass(1, vec![vec![0], vec![0]], vec![vec![0], vec![0]], [5, 3, 3])]
#[case::every_third_pass(
    3,
    vec![vec![0, 1], vec![0], vec![0], vec![0]],
    vec![vec![], vec![], vec![0], vec![]],
    [4, 3, 3]
)]
#[case::interleaved(
    2,
    vec![vec![1], vec![0, 1], vec![0]],
    vec![vec![], vec![1], vec![0]],
    [4, 4, 3]
)]
fn margin_grows_only_for_nets_on_an_overused_wire(
    #[case] period: u32,
    #[case] overused_by_pass: Vec<Vec<u32>>,
    #[case] widened_by_pass: Vec<Vec<u32>>,
    #[case] margins: [i32; 3],
) {
    let mut net_margins = NetMargins::new(3, NonZeroU32::new(period).unwrap());
    for (overused, widened) in overused_by_pass.iter().zip(&widened_by_pass) {
        assert_eq!(net_margins.record_overused(&nets(overused)), nets(widened));
    }
    let grown: Vec<i32> = nets(&[0, 1, 2])
        .into_iter()
        .map(|net| net_margins.of(net))
        .collect();
    assert_eq!(grown, margins);
}

#[test]
fn count_congested_wires_none() {
    let mut state = nroute_state(&NRouteCfg::default());
    state.wire_usage.insert(WireId::new(0, 0), 1);
    state.wire_usage.insert(WireId::new(0, 1), 1);
    assert_eq!(state.count_congested_wires(), 0);
}

#[test]
fn count_congested_wires_some() {
    let mut state = nroute_state(&NRouteCfg::default());
    state.wire_usage.insert(WireId::new(0, 0), 2);
    state.wire_usage.insert(WireId::new(0, 1), 1);
    state.wire_usage.insert(WireId::new(1, 0), 3);
    assert_eq!(state.count_congested_wires(), 2);
}

fn source_and_sink(ctx: &Context, source_rank: usize, hops: usize) -> (WireId, WireId) {
    let chipdb = ctx.chipdb();
    let source = chipdb
        .wires()
        .filter(|&wire| {
            let mut drives = false;
            chipdb.pips_downhill_cb(wire, |_| drives = true);
            drives
        })
        .nth(source_rank)
        .expect("the example chipdb has the ranked node");
    let mut seen: FxHashSet<WireId> = wire_set(&[source]);
    let mut level = vec![source];
    for _ in 0..hops {
        let mut next = Vec::new();
        for &wire in &level {
            chipdb.pips_downhill_cb(wire, |pip| {
                let driven = chipdb.pip_dst_wire(pip);
                if seen.insert(driven) {
                    next.push(driven);
                }
            });
        }
        level = next;
    }
    let sink = level
        .into_iter()
        .min_by_key(|wire| wire.raw())
        .expect("a node lies exactly `hops` pips downhill of the source");
    (source, sink)
}

fn full_device(ctx: &Context) -> BoundingBox {
    let chipdb = ctx.chipdb();
    BoundingBox {
        x0: 0,
        y0: 0,
        x1: chipdb.width() - 1,
        y1: chipdb.height() - 1,
    }
}

#[rstest]
fn cost_to_go_of_the_source_is_the_uncongested_path_cost(
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(1, 3, 6)] hops: usize,
) {
    let ctx = common::make_example_context();
    let state = nroute_state(&NRouteCfg::default());
    let (source, sink) = source_and_sink(&ctx, source_rank, hops);
    let mut cost_to_go = CostToGo::new(&ctx, sink, full_device(&ctx), floor_penalty(&state.cfg));
    let path = astar_route_nroute(
        &ctx,
        &wire_set(&[source]),
        NetId::from_raw(0),
        &state,
        &mut cost_to_go,
        DelayWeight::UNIT,
    )
    .expect("the sink is reachable from its uphill chain");
    let floor = (state.cfg.base_cost * 100.0) as DelayT;
    let uncongested: DelayT = path
        .iter()
        .map(|&pip| default_pip_cost(&ctx, pip) + floor)
        .sum();
    assert_eq!(cost_to_go.lower_bound(source), uncongested);
}

/// Settle `cost_to_go` until `stop` is settled, or exhaust it for `None`.
fn settle_until(ctx: &Context, cost_to_go: &mut CostToGo, stop: Option<WireId>) -> usize {
    let mut reverse = cost_to_go.reverse_search();
    let stop = stop.map(|wire| reverse.node(wire));
    let mut settled = 0;
    while stop.is_none_or(|node| !matches!(reverse.reach(node), Reach::Settled(_))) {
        match reverse.settle_next(ctx) {
            Some(_) => settled += 1,
            None => break,
        }
    }
    reverse.close();
    settled
}

#[rstest]
fn resumed_cost_to_go_matches_one_settled_in_a_single_call(
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(1, 3, 6)] hops: usize,
) {
    let ctx = common::make_example_context();
    let state = nroute_state(&NRouteCfg::default());
    let (source, sink) = source_and_sink(&ctx, source_rank, hops);
    let penalty = floor_penalty(&state.cfg);
    let mut exhausted = CostToGo::new(&ctx, sink, full_device(&ctx), penalty);
    settle_until(&ctx, &mut exhausted, None);
    let mut settle_order: Vec<(DelayT, WireId)> = ctx
        .chipdb()
        .wires()
        .map(|wire| (exhausted.lower_bound(wire), wire))
        .filter(|&(distance, _)| distance < UNREACHABLE)
        .collect();
    settle_order.sort_by_key(|&(distance, wire)| (distance, wire.raw()));
    let source_position = settle_order
        .iter()
        .position(|&(_, wire)| wire == source)
        .expect("the source reaches the sink");
    let stride = source_position.div_ceil(10).max(1);

    let mut single = CostToGo::new(&ctx, sink, full_device(&ctx), penalty);
    let single_settled = settle_until(&ctx, &mut single, Some(source));
    let mut resumed = CostToGo::new(&ctx, sink, full_device(&ctx), penalty);
    let mut resumed_settled = 0;
    for &(_, stop) in settle_order[..source_position].iter().step_by(stride) {
        resumed_settled += settle_until(&ctx, &mut resumed, Some(stop));
    }
    resumed_settled += settle_until(&ctx, &mut resumed, Some(source));

    assert_eq!(resumed_settled, single_settled);
    for wire in ctx.chipdb().wires() {
        assert_eq!(
            resumed.lower_bound(wire),
            single.lower_bound(wire),
            "lower bound of {wire:?}"
        );
    }
}

struct Dijkstra<'a> {
    state: &'a NRouteState,
    bbox: BoundingBox,
}

impl PathCostModel for Dijkstra<'_> {
    fn pip_cost(&self, ctx: &Context, pip: PipId) -> DelayT {
        default_pip_cost(ctx, pip)
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        (self.state.wire_cost(wire, NetId::from_raw(0)) * 100.0) as DelayT
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> DelayT {
        0
    }
    fn bboxes(&self) -> &[BoundingBox] {
        std::slice::from_ref(&self.bbox)
    }
}

#[rstest]
fn two_heap_search_costs_what_dijkstra_costs_on_a_congested_path(
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(1, 3, 6)] hops: usize,
    #[values(false, true)] resumed: bool,
) {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let mut state = nroute_state(&NRouteCfg::default());
    let (source, sink) = source_and_sink(&ctx, source_rank, hops);
    let sources = wire_set(&[source]);
    let bbox = full_device(&ctx);
    let penalty = floor_penalty(&state.cfg);
    let mut cost_to_go = CostToGo::new(&ctx, sink, bbox, penalty);
    let uncongested = astar_route_nroute(
        &ctx,
        &sources,
        NetId::from_raw(0),
        &state,
        &mut cost_to_go,
        DelayWeight::UNIT,
    )
    .expect("the sink is reachable from its uphill chain");
    for &pip in &uncongested {
        let wire = chipdb.pip_dst_wire(pip);
        state.wire_usage.insert(wire, 1);
        state.wire_history.insert(wire, 4.0);
    }
    if !resumed {
        cost_to_go = CostToGo::new(&ctx, sink, bbox, penalty);
    }

    let path = astar_route_nroute(
        &ctx,
        &sources,
        NetId::from_raw(0),
        &state,
        &mut cost_to_go,
        DelayWeight::UNIT,
    );
    let model = Dijkstra {
        state: &state,
        bbox,
    };
    let dijkstra = astar_search(
        &ctx,
        &model,
        &sources,
        sink,
        &AStarOptions {
            visit_limit: VisitBudget::Unbounded,
            ..AStarOptions::default()
        },
    );
    let path_cost = |path: Vec<PipId>| -> DelayT {
        path.iter()
            .map(|&pip| {
                model.pip_cost(&ctx, pip) + model.wire_penalty(&ctx, chipdb.pip_dst_wire(pip))
            })
            .sum()
    };
    assert_eq!(
        path.map(path_cost),
        dijkstra.path.map(|_| dijkstra.trace.best_score)
    );
}
