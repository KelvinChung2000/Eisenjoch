mod common;

use eisenjoch::chipdb::{BelId, PipArc, PipId, WireId};
use eisenjoch::common::{DelayT, PlaceStrength};
use eisenjoch::context::Context;
use eisenjoch::metrics::{compute_bbox, BoundingBox};
use eisenjoch::netlist::NetId;
use eisenjoch::netlist::PortType;
use eisenjoch::router::negotiation::NegotiationCfg;
use eisenjoch::router::nroute::cost_to_go::{CostToGo, Reach, UNREACHABLE};
use eisenjoch::router::nroute::forward_field::ForwardField;
use eisenjoch::router::nroute::two_heap::two_heap_search;
use eisenjoch::router::nroute::{
    astar_route_nroute, floor_penalty, DelayWeight, NRouteCfg, NRouteState, NetMargins,
};
use eisenjoch::router::search::astar::{
    arc_cost, astar_search, default_pip_cost, AStarOptions, PathCost, PathCostModel, VisitBudget,
};
use rstest::rstest;
use rustc_hash::{FxHashMap, FxHashSet};
use std::num::NonZeroU32;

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
        None,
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
    assert!((state.wire_cost(WireId::new(0, 0)) - 1.0).abs() < f64::EPSILON);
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
    state.wire_usage.insert(wire, 1);
    assert!((state.wire_cost(wire) - 3.0).abs() < f64::EPSILON);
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
    assert!((state.wire_cost(wire) - 16.0).abs() < f64::EPSILON);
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
    state.wire_history.insert(wire, 1.0);
    assert!((state.wire_cost(wire) - 6.0).abs() < f64::EPSILON);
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

#[rstest]
#[case::kept(1.0, 2.0)]
#[case::decayed(0.9, 1.9)]
fn update_history_accumulates(#[case] history_decay: f64, #[case] after_two_passes: f64) {
    let mut state = nroute_state(&NRouteCfg {
        negotiation: NegotiationCfg {
            history_decay,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    });
    let wire = WireId::new(0, 0);
    state.wire_usage.insert(wire, 2);
    state.update_history();
    let after_one = state.wire_history[&wire];
    state.update_history();
    let after_two = state.wire_history[&wire];

    assert!((after_one - 1.0).abs() < 1e-12);
    assert!((after_two - after_two_passes).abs() < 1e-12);
    assert!(after_two > after_one, "repeated overuse must accumulate");
}

#[rstest]
#[case::cheap_present_cost(0.5, 1.0, 1.0)]
#[case::dear_present_cost(0.5, 10.0, 5.0)]
#[case::no_share(0.0, 10.0, 1.0)]
fn history_grows_with_the_present_cost(
    #[case] history_present_share: f64,
    #[case] present_cost: f64,
    #[case] history_per_excess: f64,
) {
    let mut state = nroute_state(&NRouteCfg {
        negotiation: NegotiationCfg {
            history_present_share,
            ..NegotiationCfg::default()
        },
        ..NRouteCfg::default()
    });
    state.present_cost = present_cost;
    let wire = WireId::new(0, 0);
    state.wire_usage.insert(wire, 3);
    state.update_history();
    assert!((state.wire_history[&wire] - 2.0 * history_per_excess).abs() < 1e-12);
}

#[test]
fn update_usage_empty_design() {
    let ctx = common::make_context();
    let mut state = nroute_state(&NRouteCfg::default());
    state.update_usage(&ctx.design);
    assert!(state.wire_usage.is_empty());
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
#[case::every_pass(1, vec![vec![0]; 3], vec![vec![0]; 3], [10, 3, 3])]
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
    let graph = chipdb.routing_graph();
    let source = chipdb
        .wires()
        .filter(|&wire| graph.downhill_of(wire).next().is_some())
        .nth(source_rank)
        .expect("the example chipdb has the ranked node");
    let mut seen: FxHashSet<WireId> = wire_set(&[source]);
    let mut level = vec![source];
    for _ in 0..hops {
        let mut next = Vec::new();
        for &wire in &level {
            for arc in graph.downhill_of(wire) {
                let driven = graph.wire(arc.node);
                if seen.insert(driven) {
                    next.push(driven);
                }
            }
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
        None,
    )
    .expect("the sink is reachable from its uphill chain");
    let floor = (state.cfg.base_cost * 100.0) as DelayT;
    let uncongested: DelayT = path
        .iter()
        .map(|&pip| default_pip_cost(&ctx, pip) + floor)
        .sum();
    assert_eq!(cost_to_go.lower_bound(&ctx, source), uncongested);
}

/// Settle `cost_to_go` until `stop` is settled, or exhaust it for `None`.
fn settle_until(ctx: &Context, cost_to_go: &mut CostToGo, stop: Option<WireId>) -> usize {
    let mut reverse = cost_to_go.reverse_search(ctx, None);
    let stop = stop.map(|wire| ctx.chipdb().routing_graph().node(wire));
    let mut settled = 0;
    while stop.is_none_or(|node| !matches!(reverse.reach(node), Reach::Settled(_))) {
        match reverse.settle_next() {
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
        .map(|wire| (exhausted.lower_bound(&ctx, wire), wire))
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
            resumed.lower_bound(&ctx, wire),
            single.lower_bound(&ctx, wire),
            "lower bound of {wire:?}"
        );
    }
}

#[rstest]
fn reverse_search_split_by_a_close_settles_in_one_shot_order(
    #[values(1, 2, 17, 300)] split: usize,
    #[values(10, 1_500)] source_rank: usize,
) {
    let ctx = common::make_example_context();
    let state = nroute_state(&NRouteCfg::default());
    let (_, sink) = source_and_sink(&ctx, source_rank, 3);
    let penalty = floor_penalty(&state.cfg);
    let settle = |cost_to_go: &mut CostToGo, limit: usize| {
        let mut reverse = cost_to_go.reverse_search(&ctx, None);
        let settled: Vec<_> = std::iter::from_fn(|| reverse.settle_next())
            .take(limit)
            .collect();
        reverse.close();
        settled
    };
    let mut one_shot = CostToGo::new(&ctx, sink, full_device(&ctx), penalty);
    let expected = settle(&mut one_shot, usize::MAX);
    assert!(expected.len() > split, "the sink settles past the split");
    assert!(
        expected
            .windows(2)
            .all(|pair| (pair[0].1, pair[0].0) < (pair[1].1, pair[1].0)),
        "settles come in (distance, node) order"
    );

    let mut resumed = CostToGo::new(&ctx, sink, full_device(&ctx), penalty);
    let mut settled = settle(&mut resumed, split);
    settled.extend(settle(&mut resumed, usize::MAX));

    assert_eq!(settled, expected);
}

fn field_of(ctx: &Context, bbox: BoundingBox, tree: &FxHashSet<WireId>) -> ForwardField {
    let mut field = ForwardField::new(
        ctx,
        bbox,
        floor_penalty(&NRouteCfg::default().negotiation),
        0,
    );
    field.grow(ctx, tree.iter().map(|&wire| (wire, 0)));
    field
}

/// The canonical wires exactly `hops` pips uphill of `sink`, in wire order.
fn uphill_of(ctx: &Context, sink: WireId, hops: usize) -> Vec<WireId> {
    let graph = ctx.chipdb().routing_graph();
    let mut seen: FxHashSet<WireId> = wire_set(&[sink]);
    let mut level = vec![sink];
    for _ in 0..hops {
        let mut next = Vec::new();
        for &wire in &level {
            for arc in graph.uphill_of(wire) {
                let driver = graph.wire(arc.node);
                if seen.insert(driver) {
                    next.push(driver);
                }
            }
        }
        level = next;
    }
    level.sort_by_key(|wire| wire.raw());
    level
}

#[rstest]
fn a_directed_reverse_search_keeps_every_settled_distance_exact(
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(4, 6)] hops: usize,
) {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let state = nroute_state(&NRouteCfg::default());
    let (_, sink) = source_and_sink(&ctx, source_rank, 3);
    let bbox = full_device(&ctx);
    let penalty = floor_penalty(&state.cfg);
    let mut exhausted = CostToGo::new(&ctx, sink, bbox, penalty);
    settle_until(&ctx, &mut exhausted, None);
    let far = uphill_of(&ctx, sink, hops);
    let near = uphill_of(&ctx, sink, hops - 2);
    let farther = uphill_of(&ctx, sink, hops + 2);
    let pick = |level: &[WireId], rank: usize| level[rank % level.len()];
    let first = wire_set(&[pick(&far, 0)]);
    let grown = wire_set(&[pick(&far, 0), pick(&near, near.len() / 2)]);
    let changed = wire_set(&[pick(&farther, farther.len() - 1)]);

    let mut directed = CostToGo::new(&ctx, sink, bbox, penalty);
    let mut search = |sources: &FxHashSet<WireId>, field: &mut ForwardField| {
        astar_route_nroute(
            &ctx,
            sources,
            NetId::from_raw(0),
            &state,
            &mut directed,
            DelayWeight::UNIT,
            Some(field),
        )
        .expect("every source lies uphill of the sink");
        let reverse = directed.reverse_search(&ctx, None);
        let settled: Vec<(WireId, DelayT)> = chipdb
            .wires()
            .filter(|&wire| chipdb.canonical_wire(wire) == wire)
            .filter_map(
                |wire| match reverse.reach(chipdb.routing_graph().node(wire)) {
                    Reach::Settled(distance) => Some((wire, distance)),
                    Reach::BeyondRadius | Reach::Unreachable => None,
                },
            )
            .collect();
        reverse.close();
        assert!(!settled.is_empty(), "the search settles the sink");
        for (wire, distance) in settled {
            assert_eq!(
                distance,
                exhausted.lower_bound(&ctx, wire),
                "settled distance of {wire:?}"
            );
        }
    };
    let mut field = field_of(&ctx, bbox, &first);
    search(&first, &mut field);
    field.grow(&ctx, grown.iter().map(|&wire| (wire, 0)));
    search(&grown, &mut field);
    drop(field);
    let mut field = field_of(&ctx, bbox, &changed);
    search(&changed, &mut field);
}

#[rstest]
#[case::example_arch(common::make_example_context)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
#[case::xc7a50t(common::xc7a50t)]
fn an_exhausted_directed_reverse_search_raises_its_cap_and_settles_every_distance(
    #[case] context: fn() -> Context,
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(4, 6)] hops: usize,
) {
    let ctx = context();
    let state = nroute_state(&NRouteCfg::default());
    let (_, sink) = source_and_sink(&ctx, source_rank, 1);
    let bbox = full_device(&ctx);
    let penalty = floor_penalty(&state.cfg);
    let mut undirected = CostToGo::new(&ctx, sink, bbox, penalty);
    settle_until(&ctx, &mut undirected, None);
    let tree = wire_set(&uphill_of(&ctx, sink, hops)[..1]);
    let mut field = field_of(&ctx, bbox, &tree);
    let mut directed = CostToGo::new(&ctx, sink, bbox, penalty);
    let mut reverse = directed.reverse_search(&ctx, Some(&mut field));
    let mut cap = 0;
    while reverse.settle_next().is_some() {
        cap = cap.max(reverse.potential_cap());
    }
    reverse.close();
    assert!(cap > 0, "the cap rises while the search settles");
    for wire in ctx.chipdb().wires() {
        assert_eq!(
            directed.lower_bound(&ctx, wire),
            undirected.lower_bound(&ctx, wire),
            "distance of {wire:?}"
        );
    }
}

#[rstest]
#[case::example_arch(common::make_example_context)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
#[case::xc7a50t(common::xc7a50t)]
fn an_exhausted_field_raises_no_cap_for_a_sink_its_tree_cannot_reach(
    #[case] context: fn() -> Context,
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(0, 500)] credit: usize,
) {
    let ctx = context();
    let graph = ctx.chipdb().routing_graph();
    let state = nroute_state(&NRouteCfg::default());
    let (_, sink) = source_and_sink(&ctx, source_rank, 1);
    let bbox = full_device(&ctx);
    let penalty = floor_penalty(&state.cfg);
    let dead_end = ctx
        .chipdb()
        .wires()
        .find(|&wire| wire != sink && graph.downhill_of(wire).next().is_none())
        .expect("the device has a second wire that drives nothing");
    let tree = wire_set(&[dead_end]);
    let mut field = ForwardField::new(&ctx, bbox, penalty, credit);
    field.grow(&ctx, [(dead_end, 0)].into_iter());
    let mut table = CostToGo::new(&ctx, sink, bbox, penalty);
    let mut reverse = table.reverse_search(&ctx, Some(&mut field));
    while reverse.settle_next().is_some() {
        assert_eq!(
            reverse.potential_cap(),
            0,
            "the field reaches no node beyond {dead_end:?} at 0"
        );
    }
    reverse.close();
    let route = astar_route_nroute(
        &ctx,
        &tree,
        NetId::from_raw(0),
        &state,
        &mut table,
        DelayWeight::UNIT,
        Some(&mut field),
    );
    assert!(route.is_none(), "no pip leaves {dead_end:?}");
}

#[rstest]
fn a_sink_outside_the_field_box_routes_undirected_on_the_device(
    #[values(10, 300, 1_500)] source_rank: usize,
) {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let state = nroute_state(&NRouteCfg::default());
    let (source, sink) = source_and_sink(&ctx, source_rank, 6);
    let sources = wire_set(&[source]);
    let (x, y) = chipdb.tile_xy(source.tile());
    let source_tile = BoundingBox {
        x0: x,
        y0: y,
        x1: x,
        y1: y,
    };
    let penalty = floor_penalty(&state.cfg);
    let mut field = field_of(&ctx, source_tile, &sources);
    let route = |cost_to_go: &mut CostToGo, field: Option<&mut ForwardField>| {
        astar_route_nroute(
            &ctx,
            &sources,
            NetId::from_raw(0),
            &state,
            cost_to_go,
            DelayWeight::UNIT,
            field,
        )
    };
    let in_box = route(
        &mut CostToGo::new(&ctx, sink, source_tile, penalty),
        Some(&mut field),
    );
    assert_eq!(in_box, None, "the source tile holds no path to the sink");

    let device = full_device(&ctx);
    let path = route(&mut CostToGo::new(&ctx, sink, device, penalty), None)
        .expect("the device holds a path to the sink");
    let model = Dijkstra {
        state: &state,
        delay_weight: 1.0,
        bbox: device,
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
    let cost: PathCost = path
        .iter()
        .map(|&pip| {
            PathCost::from(default_pip_cost(&ctx, pip))
                + PathCost::from(model.wire_penalty(&ctx, chipdb.pip_dst_wire(pip)))
        })
        .sum();
    assert_eq!(cost, dijkstra.trace.best_score);
}

#[test]
#[should_panic(expected = "a forward field directs only a reverse search in its own box")]
fn a_field_directs_no_reverse_search_in_another_box() {
    let ctx = common::make_example_context();
    let (source, sink) = source_and_sink(&ctx, 10, 3);
    let device = full_device(&ctx);
    let inner = BoundingBox {
        x1: device.x1 - 1,
        ..device
    };
    let mut field = field_of(&ctx, inner, &wire_set(&[source]));
    let penalty = floor_penalty(&NRouteCfg::default().negotiation);
    let mut cost_to_go = CostToGo::new(&ctx, sink, device, penalty);
    let _ = cost_to_go.reverse_search(&ctx, Some(&mut field));
}

struct Dijkstra<'a> {
    state: &'a NRouteState,
    delay_weight: f64,
    bbox: BoundingBox,
}

/// [`Dijkstra`] from a tree whose wires lie `delays` behind the net's source.
struct FromTree<'a> {
    edges: Dijkstra<'a>,
    delays: &'a FxHashMap<WireId, PathCost>,
}

impl PathCostModel for FromTree<'_> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        self.edges.pip_cost(ctx, arc)
    }
    fn wire_penalty(&self, ctx: &Context, wire: WireId) -> DelayT {
        self.edges.wire_penalty(ctx, wire)
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
        0
    }
    fn is_blocked(&self, _ctx: &Context, wire: WireId) -> bool {
        self.delays.contains_key(&wire)
    }
    fn source_cost(&self, wire: WireId) -> PathCost {
        (self.delays[&wire] as f64 * (self.edges.delay_weight - 1.0)).ceil() as PathCost
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.edges.bboxes()
    }
}

#[rstest]
fn a_tree_with_delay_behind_it_costs_what_dijkstra_costs(
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(3, 6)] hops: usize,
    #[values(2, 20)] tree_size: usize,
    #[values(0, 40, 4_000)] delay_step: PathCost,
    #[values(0, 500)] credit: usize,
    #[values(0.0, 0.5, 0.97, 0.99)] criticality: f64,
) {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let mut state = nroute_state(&NRouteCfg::default());
    let (source, sink) = source_and_sink(&ctx, source_rank, hops);
    let mut tree = vec![source];
    tree.extend(uphill_of(&ctx, sink, hops - 1));
    tree.extend(
        chipdb
            .wires()
            .filter(|&wire| chipdb.canonical_wire(wire) == wire)
            .step_by(97),
    );
    tree.retain(|&wire| wire != sink);
    let delays: FxHashMap<WireId, PathCost> = tree
        .into_iter()
        .take(tree_size)
        .enumerate()
        .map(|(rank, wire)| (wire, delay_step * (1 + rank as PathCost % 7)))
        .collect();
    let sources: FxHashSet<WireId> = delays.keys().copied().collect();
    let bbox = full_device(&ctx);
    let penalty = floor_penalty(&state.cfg);
    let weight = DelayWeight::of_criticality(criticality);
    let mut cost_to_go = CostToGo::new(&ctx, sink, bbox, penalty);
    let mut field = ForwardField::new(&ctx, bbox, penalty, credit);

    for _ in 0..2 {
        cost_to_go.fit_weight(&ctx, weight);
        let seeds = || delays.iter().map(|(&wire, &delay)| (wire, delay));
        field.fit_weight(&ctx, cost_to_go.weight(), seeds());
        field.grow(&ctx, seeds());
        let model = FromTree {
            edges: Dijkstra {
                state: &state,
                delay_weight: 1.0 / (1.0 - criticality),
                bbox,
            },
            delays: &delays,
        };
        let found = two_heap_search(&ctx, &model, &sources, &mut cost_to_go, Some(&mut field));
        let cheapest = sources
            .iter()
            .filter_map(|&source| {
                let options = AStarOptions {
                    visit_limit: VisitBudget::Unbounded,
                    ..AStarOptions::default()
                };
                let from = astar_search(&ctx, &model, &wire_set(&[source]), sink, &options);
                from.path?;
                Some(model.source_cost(source) + from.trace.best_score)
            })
            .min();
        assert_eq!(Some(found.best_score), cheapest);
        for pip in found.path.expect("the tree reaches the sink") {
            let wire = chipdb.pip_dst_wire(pip);
            state.wire_usage.insert(wire, 1);
            state.wire_history.insert(wire, 4.0);
        }
    }
}

impl PathCostModel for Dijkstra<'_> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        (f64::from(arc_cost(ctx, arc)) * self.delay_weight).ceil() as DelayT
    }
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        (self.state.wire_cost(wire) * 100.0) as DelayT
    }
    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
        0
    }
    fn bboxes(&self) -> &[BoundingBox] {
        std::slice::from_ref(&self.bbox)
    }
}

#[rstest]
fn a_price_every_path_pays_at_the_sink_widens_no_search(
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(1.0e3, 1.0e5)] history: f64,
) {
    let ctx = common::make_example_context();
    let (source, sink) = source_and_sink(&ctx, source_rank, 6);
    let bbox = full_device(&ctx);
    let search = |sink_history: f64| {
        let mut state = nroute_state(&NRouteCfg::default());
        state.wire_history.insert(sink, sink_history);
        let model = Dijkstra {
            state: &state,
            delay_weight: 1.0,
            bbox,
        };
        let mut cost_to_go = CostToGo::new(&ctx, sink, bbox, floor_penalty(&state.cfg));
        two_heap_search(&ctx, &model, &wire_set(&[source]), &mut cost_to_go, None)
    };
    let (free, priced) = (search(0.0), search(history));
    assert!(free.path.is_some());
    assert_eq!(priced.path, free.path);
    assert!(
        priced.pops <= 2 * free.pops,
        "a price of {history} on the sink took {} pops, not {}",
        priced.pops,
        free.pops
    );
}

#[rstest]
fn two_heap_search_costs_what_dijkstra_costs_on_a_congested_path(
    #[values(10, 300, 1_500)] source_rank: usize,
    #[values(1, 3, 6)] hops: usize,
    #[values((1, 1), (60, 60), (1, 60), (60, 1))] (earlier_tree, tree): (usize, usize),
    #[values(false, true)] resumed: bool,
    #[values(false, true)] directed: bool,
    #[values(0.0, 0.99)] earlier_criticality: f64,
    #[values(0.0, 0.5, 0.99, 0.9999)] criticality: f64,
) {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let mut state = nroute_state(&NRouteCfg::default());
    let (source, sink) = source_and_sink(&ctx, source_rank, hops);
    let sources_of = |tree_size: usize| -> FxHashSet<WireId> {
        let others = chipdb
            .wires()
            .filter(|&wire| chipdb.canonical_wire(wire) == wire && wire != sink)
            .step_by(97);
        std::iter::once(source)
            .chain(others)
            .take(tree_size)
            .collect()
    };
    let (earlier_sources, sources) = (sources_of(earlier_tree), sources_of(tree));
    let bbox = full_device(&ctx);
    let penalty = floor_penalty(&state.cfg);
    let mut field = directed.then(|| field_of(&ctx, bbox, &earlier_sources));
    let mut cost_to_go = CostToGo::new(&ctx, sink, bbox, penalty);
    let uncongested = astar_route_nroute(
        &ctx,
        &earlier_sources,
        NetId::from_raw(0),
        &state,
        &mut cost_to_go,
        DelayWeight::of_criticality(earlier_criticality),
        field.as_mut(),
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
    drop(field);
    let mut field = directed.then(|| field_of(&ctx, bbox, &sources));

    let path = astar_route_nroute(
        &ctx,
        &sources,
        NetId::from_raw(0),
        &state,
        &mut cost_to_go,
        DelayWeight::of_criticality(criticality),
        field.as_mut(),
    );
    let model = Dijkstra {
        state: &state,
        delay_weight: 1.0 / (1.0 - criticality),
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
    let path_cost = |path: Vec<PipId>| -> PathCost {
        path.iter()
            .map(|&pip| {
                let arc = chipdb
                    .routing_graph()
                    .downhill_of(chipdb.pip_src_wire(pip))
                    .find(|arc| arc.pip == pip)
                    .expect("the graph holds every pip of a path");
                PathCost::from(model.pip_cost(&ctx, &arc))
                    + PathCost::from(model.wire_penalty(&ctx, chipdb.pip_dst_wire(pip)))
            })
            .sum()
    };
    assert_eq!(
        path.map(path_cost),
        dijkstra.path.map(|_| dijkstra.trace.best_score)
    );
}

#[rstest]
#[case::negative(-1.0)]
#[case::not_a_number(f64::NAN)]
#[case::infinite(f64::INFINITY)]
#[should_panic(expected = "is finite and non-negative")]
fn an_external_hint_must_be_finite_and_non_negative(#[case] hint: f64) {
    let mut state = nroute_state(&NRouteCfg::default());
    state.set_external_hint(WireId::new(0, 0), hint);
}

#[rstest]
#[case::base_cost(NegotiationCfg { base_cost: -1.0, ..NegotiationCfg::default() })]
#[case::history_decay(NegotiationCfg { history_decay: -1.0, ..NegotiationCfg::default() })]
#[case::history_present_share(NegotiationCfg {
    history_present_share: -1.0,
    ..NegotiationCfg::default()
})]
#[case::history_cost_multiplier(NegotiationCfg {
    history_cost_multiplier: -1.0,
    ..NegotiationCfg::default()
})]
#[should_panic(expected = "is non-negative for the nRoute lookahead")]
fn the_floor_penalty_rejects_a_negative_cost_term(#[case] cfg: NegotiationCfg) {
    let _ = floor_penalty(&cfg);
}

#[rstest]
#[case::test_chipdb(common::make_context)]
#[case::example_arch(common::make_example_context)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
#[case::xc7a50t(common::xc7a50t)]
fn the_downhill_arcs_are_the_uphill_arcs_reversed(#[case] context: fn() -> Context) {
    let ctx = context();
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let mut uphill = Vec::new();
    let mut downhill = Vec::new();
    for wire in chipdb
        .wires()
        .filter(|&wire| chipdb.canonical_wire(wire) == wire)
    {
        let node = graph.node(wire);
        uphill.extend(
            graph
                .uphill_of(wire)
                .map(|arc| (arc.pip.raw(), arc.node, node, arc_cost(&ctx, &arc))),
        );
        downhill.extend(
            graph
                .downhill_of(wire)
                .map(|arc| (arc.pip.raw(), node, arc.node, arc_cost(&ctx, &arc))),
        );
    }
    uphill.sort_unstable();
    downhill.sort_unstable();
    assert!(!uphill.is_empty(), "the graph holds arcs");
    assert!(uphill == downhill, "every arc appears once on each side");
}
