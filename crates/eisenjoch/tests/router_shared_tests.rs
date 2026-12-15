mod common;

use eisenjoch::chipdb::{BelId, PipId, WireId};
use eisenjoch::common::PlaceStrength;
use eisenjoch::netlist::{NetId, PortType};
use eisenjoch::packer::passes::pack_constants;
use eisenjoch::router::net::{
    apply_route_plan, bind_net_tree, collect_routable_nets, unroute_net, BindError, RoutePlan,
    SinkRoute,
};
use eisenjoch::router::search::lookahead::Lookahead;
use eisenjoch::router::search::query::{astar_route, MazeQuery};
use eisenjoch::router::{Congested, RouterError};
use rstest::rstest;
use rustc_hash::{FxHashMap, FxHashSet};

fn wire_set(wires: &[WireId]) -> FxHashSet<WireId> {
    wires.iter().copied().collect()
}

#[test]
fn astar_same_wire_returns_empty_path() {
    let ctx = common::make_context();
    let wire = WireId::new(0, 0);
    let penalty = FxHashMap::default();
    let path = astar_route(
        &ctx,
        &MazeQuery {
            net: NetId::NONE,
            src_wires: &wire_set(&[wire]),
            dst_wire: wire,
            wire_penalty: &penalty,
            bbox: None,
            lookahead: None,
            visit_limit: None,
        },
    );
    assert!(path.is_some());
    assert!(path.unwrap().is_empty());
}

#[test]
fn astar_single_pip_path() {
    let ctx = common::make_context();
    let src = WireId::new(0, 0);
    let dst = WireId::new(0, 1);
    let penalty = FxHashMap::default();
    let path = astar_route(
        &ctx,
        &MazeQuery {
            net: NetId::NONE,
            src_wires: &wire_set(&[src]),
            dst_wire: dst,
            wire_penalty: &penalty,
            bbox: None,
            lookahead: None,
            visit_limit: None,
        },
    )
    .unwrap();
    assert_eq!(path, vec![PipId::new(0, 0)]);
}

#[test]
fn astar_verifies_pip_connectivity() {
    let ctx = common::make_context();
    let src = WireId::new(0, 0);
    let dst = WireId::new(0, 1);
    let penalty = FxHashMap::default();
    let path = astar_route(
        &ctx,
        &MazeQuery {
            net: NetId::NONE,
            src_wires: &wire_set(&[src]),
            dst_wire: dst,
            wire_penalty: &penalty,
            bbox: None,
            lookahead: None,
            visit_limit: None,
        },
    )
    .unwrap();
    let pip = path[0];
    assert_eq!(ctx.pip(pip).src_wire().id(), src);
    assert_eq!(ctx.pip(pip).dst_wire().id(), dst);
}

#[test]
fn astar_no_path_returns_none() {
    let ctx = common::make_context();
    assert!(astar_route(
        &ctx,
        &MazeQuery {
            net: NetId::NONE,
            src_wires: &wire_set(&[WireId::new(0, 1)]),
            dst_wire: WireId::new(0, 0),
            wire_penalty: &FxHashMap::default(),
            bbox: None,
            lookahead: None,
            visit_limit: None,
        },
    )
    .is_none());
}

#[test]
fn astar_cross_tile_no_path() {
    let ctx = common::make_context();
    assert!(astar_route(
        &ctx,
        &MazeQuery {
            net: NetId::NONE,
            src_wires: &wire_set(&[WireId::new(0, 0)]),
            dst_wire: WireId::new(1, 0),
            wire_penalty: &FxHashMap::default(),
            bbox: None,
            lookahead: None,
            visit_limit: None,
        },
    )
    .is_none());
}

#[test]
fn astar_with_penalty_still_finds_path() {
    let ctx = common::make_context();
    let src = WireId::new(0, 0);
    let dst = WireId::new(0, 1);
    let mut penalty = FxHashMap::default();
    penalty.insert(dst, 1000);
    assert_eq!(
        astar_route(
            &ctx,
            &MazeQuery {
                net: NetId::NONE,
                src_wires: &wire_set(&[src]),
                dst_wire: dst,
                wire_penalty: &penalty,
                bbox: None,
                lookahead: None,
                visit_limit: None,
            },
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn astar_multi_source_picks_closest() {
    let ctx = common::make_context();
    let path = astar_route(
        &ctx,
        &MazeQuery {
            net: NetId::NONE,
            src_wires: &wire_set(&[WireId::new(0, 0), WireId::new(1, 0)]),
            dst_wire: WireId::new(0, 1),
            wire_penalty: &FxHashMap::default(),
            bbox: None,
            lookahead: None,
            visit_limit: None,
        },
    )
    .unwrap();
    assert_eq!(path, vec![PipId::new(0, 0)]);
}

#[test]
fn astar_empty_sources_returns_none() {
    let ctx = common::make_context();
    assert!(astar_route(
        &ctx,
        &MazeQuery {
            net: NetId::NONE,
            src_wires: &wire_set(&[]),
            dst_wire: WireId::new(0, 1),
            wire_penalty: &FxHashMap::default(),
            bbox: None,
            lookahead: None,
            visit_limit: None,
        },
    )
    .is_none());
}

#[test]
fn bind_net_tree_records_wires_and_pips() {
    let mut ctx = common::make_context();
    let net_name = ctx.id("net_bind");
    let net_idx = ctx.design.add_net(net_name);
    let pip = PipId::new(0, 0);
    let src_wire = ctx.pip(pip).src_wire().id();
    let dst_wire = ctx.pip(pip).dst_wire().id();
    bind_net_tree(&mut ctx, net_idx, src_wire, [pip]).unwrap();
    assert_eq!(ctx.net(net_idx).wires()[&src_wire].pip, None);
    assert!(!ctx.wire(dst_wire).is_available());
    assert_eq!(
        ctx.wire(dst_wire).bound_net().map(|n| n.name_id()),
        Some(net_name)
    );
    assert!(!ctx.pip(pip).is_available());
    assert!(ctx.net(net_idx).wires().contains_key(&dst_wire));
    assert_eq!(ctx.net(net_idx).wires()[&dst_wire].pip, Some(pip));
}

#[test]
fn bind_net_tree_without_pips_binds_only_the_source() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("net_empty"));
    let src_wire = WireId::new(0, 1);
    bind_net_tree(&mut ctx, net_idx, src_wire, []).unwrap();
    assert_eq!(ctx.net(net_idx).wires().len(), 1);
    assert!(ctx.net(net_idx).wires().contains_key(&src_wire));
}

#[test]
fn unroute_clears_net_wires() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("net_rip"));
    let wire = WireId::new(0, 1);
    let pip = PipId::new(0, 0);
    ctx.bind_wire(wire, net_idx, PlaceStrength::Strong);
    ctx.bind_pip(pip, net_idx, PlaceStrength::Strong);
    ctx.design
        .net_edit(net_idx)
        .add_wire(wire, Some(pip), PlaceStrength::Strong);
    unroute_net(&mut ctx, net_idx);
    assert!(ctx.wire(wire).is_available());
    assert!(ctx.pip(pip).is_available());
    assert!(ctx.net(net_idx).wires().is_empty());
}

#[test]
fn unroute_handles_invalid_pip() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("net_src"));
    let wire = WireId::new(0, 0);
    ctx.bind_wire(wire, net_idx, PlaceStrength::Strong);
    ctx.design
        .net_edit(net_idx)
        .add_wire(wire, None, PlaceStrength::Strong);
    unroute_net(&mut ctx, net_idx);
    assert!(ctx.wire(wire).is_available());
    assert!(ctx.net(net_idx).wires().is_empty());
}

#[test]
fn unroute_multiple_wires() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("net_multi"));
    let wire0 = WireId::new(0, 0);
    let wire1 = WireId::new(0, 1);
    let pip = PipId::new(0, 0);
    ctx.bind_wire(wire0, net_idx, PlaceStrength::Strong);
    ctx.design
        .net_edit(net_idx)
        .add_wire(wire0, None, PlaceStrength::Strong);
    ctx.bind_wire(wire1, net_idx, PlaceStrength::Strong);
    ctx.bind_pip(pip, net_idx, PlaceStrength::Strong);
    ctx.design
        .net_edit(net_idx)
        .add_wire(wire1, Some(pip), PlaceStrength::Strong);
    unroute_net(&mut ctx, net_idx);
    assert!(ctx.wire(wire0).is_available());
    assert!(ctx.wire(wire1).is_available());
    assert!(ctx.pip(pip).is_available());
    assert!(ctx.net(net_idx).wires().is_empty());
}

#[test]
fn bel_pin_wire_valid() {
    let ctx = common::make_context();
    assert_eq!(
        ctx.bel(BelId::new(0, 0))
            .pin_wire(ctx.id("I0"))
            .map(|w| w.id()),
        Some(WireId::new(0, 0))
    );
}

#[test]
fn bel_pin_wire_different_tiles() {
    let ctx = common::make_context();
    for tile in 0..4 {
        assert_eq!(
            ctx.bel(BelId::new(tile, 0))
                .pin_wire(ctx.id("I0"))
                .map(|w| w.id()),
            Some(WireId::new(tile, 0))
        );
    }
}

#[test]
fn bel_pin_wire_invalid_port() {
    let ctx = common::make_context();
    assert!(ctx
        .bel(BelId::new(0, 0))
        .pin_wire(ctx.id("NONEXISTENT"))
        .is_none());
}

#[test]
fn collect_routable_nets_empty_design() {
    let ctx = common::make_context();
    assert!(collect_routable_nets(&ctx).is_empty());
}

#[test]
fn collect_routable_nets_skips_no_driver() {
    let mut ctx = common::make_context();
    ctx.design.add_net(ctx.id("no_driver"));
    assert!(collect_routable_nets(&ctx).is_empty());
}

#[test]
fn collect_routable_nets_finds_valid_net() {
    let mut ctx = common::make_context();
    let lut_type = ctx.id("LUT6");
    let port = ctx.id("I0");
    let cell_idx = ctx.design.add_cell(ctx.id("cell"), lut_type);
    ctx.design.cell_edit(cell_idx).add_port(port, PortType::Out);
    let net_idx = ctx.design.add_net(ctx.id("routable"));
    ctx.design.net_edit(net_idx).set_driver(cell_idx, port);
    ctx.design.net_edit(net_idx).add_user(cell_idx, port);
    assert_eq!(collect_routable_nets(&ctx), vec![net_idx]);
}

#[test]
fn failed_plan_preserves_existing_pin_reservation() {
    let mut ctx = common::make_context();
    let net = ctx.design.add_net(ctx.id("first"));
    let blocker = ctx.design.add_net(ctx.id("second"));
    let pip = PipId::new(0, 0);
    let src = ctx.pip(pip).src_wire().id();
    let dst = ctx.pip(pip).dst_wire().id();
    ctx.bind_wire(src, net, PlaceStrength::Fixed);
    ctx.bind_wire(dst, blocker, PlaceStrength::Strong);
    let plan = RoutePlan {
        net,
        source_wire: src,
        sink_routes: vec![SinkRoute {
            sink_wire: dst,
            pips: vec![pip],
        }],
    };
    assert_eq!(
        apply_route_plan(&mut ctx, &plan),
        Err(BindError::Foreign(dst))
    );
    assert_eq!(ctx.wire(src).bound_net().map(|net| net.id()), Some(net));
    assert_eq!(ctx.wire(src).strength(), Some(PlaceStrength::Fixed));
    assert_eq!(ctx.wire(dst).bound_net().map(|net| net.id()), Some(blocker));
    assert!(ctx.net(net).wires().is_empty());
    assert!(ctx.pip(pip).is_available());
}

#[derive(Debug, Clone, Copy)]
enum FirstDriver {
    HeldByTheNet,
    EarlierInTheTree,
}

#[rstest]
#[case::held_by_the_net(FirstDriver::HeldByTheNet)]
#[case::earlier_in_the_tree(FirstDriver::EarlierInTheTree)]
fn a_second_pip_into_a_wire_the_net_drives_is_rejected(#[case] first: FirstDriver) {
    let mut ctx = common::make_example_context();
    let net = ctx.design.add_net(ctx.id("net"));
    let chipdb = ctx.chipdb();
    let (held, pip) = chipdb
        .wires()
        .filter(|&wire| chipdb.canonical_wire(wire) == wire)
        .find_map(|wire| {
            let mut uphill = Vec::new();
            chipdb.pips_uphill_cb(wire, |pip| uphill.push(pip));
            (uphill.len() >= 2).then(|| (uphill[0], uphill[1]))
        })
        .expect("some wire has two uphill pips");
    let wire = chipdb.pip_dst_wire(held);
    let source = chipdb.pip_src_wire(held);
    let tree = match first {
        FirstDriver::HeldByTheNet => {
            bind_net_tree(&mut ctx, net, source, [held]).expect("the first driver binds");
            vec![pip]
        }
        FirstDriver::EarlierInTheTree => vec![held, pip],
    };
    let wires_before = ctx.net(net).wires().len();
    assert_eq!(
        bind_net_tree(&mut ctx, net, source, tree),
        Err(BindError::SecondDriver { wire, held, pip })
    );
    assert_eq!(ctx.net(net).wires().len(), wires_before);
    assert!(ctx.pip(pip).is_available());
}

#[test]
fn apply_route_plan_binds_wires() {
    let mut ctx = common::make_context();
    let net_idx = ctx.design.add_net(ctx.id("net_plan"));
    let src_wire = WireId::new(0, 0);
    let pip = PipId::new(0, 0);
    let dst_wire = ctx.pip(pip).dst_wire().id();

    let plan = RoutePlan {
        net: net_idx,
        source_wire: src_wire,
        sink_routes: vec![SinkRoute {
            sink_wire: dst_wire,
            pips: vec![pip],
        }],
    };

    apply_route_plan(&mut ctx, &plan).unwrap();

    assert!(!ctx.wire(src_wire).is_available());
    assert!(!ctx.wire(dst_wire).is_available());
    assert!(!ctx.pip(pip).is_available());
    assert!(ctx.net(net_idx).wires().contains_key(&src_wire));
    assert!(ctx.net(net_idx).wires().contains_key(&dst_wire));
}

#[rstest]
#[case::no_path(RouterError::NoPath("my_net".to_owned()), "Failed to route net my_net: no path found")]
#[case::nroute(
    RouterError::Congestion(100, Congested::OverusedNodes(5)),
    "Routing failed after 100 iterations, 5 routing nodes still overused"
)]
#[case::raster(
    RouterError::Congestion(100, Congested::Tiles(5)),
    "Routing failed after 100 iterations, 5 tiles still congested"
)]
#[case::generic(RouterError::Generic("oops".to_owned()), "Router error: oops")]
fn a_router_error_names_its_cause(#[case] error: RouterError, #[case] text: &str) {
    assert_eq!(error.to_string(), text);
}

#[rstest]
#[case::ground("$PACKER_GND_NET", "X1Y1/GND")]
#[case::power("$PACKER_VCC_NET", "X1Y1/VCC")]
fn a_constant_net_searches_from_a_tied_wire_outside_its_driver_tile(
    #[case] net: &str,
    #[case] tied: &str,
) {
    let mut ctx = common::make_example_context();
    ctx.populate_bel_buckets();
    pack_constants(&mut ctx).expect("the example chipdb has constant driver BELs");
    let net = ctx
        .design
        .net_by_name(ctx.id(net))
        .expect("pack_constants adds the net");
    let wire = |name: &str| ctx.chipdb().wire_by_name(name).expect("example wire");

    let path = astar_route(
        &ctx,
        &MazeQuery {
            net,
            src_wires: &wire_set(&[wire(tied)]),
            dst_wire: wire("X1Y1/L0_I2"),
            wire_penalty: &FxHashMap::default(),
            bbox: None,
            lookahead: Some(&Lookahead::build(&ctx)),
            visit_limit: None,
        },
    )
    .expect("the tied wire reaches the LUT input");

    assert_eq!(ctx.chipdb().pip_src_wire(path[0]), wire(tied));
}
