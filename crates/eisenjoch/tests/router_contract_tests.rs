mod common;

use std::collections::BTreeMap;
use std::path::Path;

use eisenjoch::chipdb::{PipId, WireId};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::frontend::parse_json;
use eisenjoch::netlist::NetId;
use eisenjoch::placer::heap::PlacerHeapCfg;
use eisenjoch::placer::{Placer, PlacerHeap};
use eisenjoch::router::native::NativeRouter2Cfg;
use eisenjoch::router::net::{collect_routable_nets, collect_sink_wires};
use eisenjoch::router::nroute::NRouteCfg;
use eisenjoch::router::raster::RasterRouterCfg;
use eisenjoch::router::validate::{validate_all_routed, validate_nets};
use eisenjoch::router::{NRoute, NativeRouter2, RasterRouter, Router, RouterError};
use rstest::rstest;
use rstest_reuse::{apply, template};

#[derive(Clone, Copy, Debug)]
enum Method {
    NRoute,
    Raster,
    RasterInloopRipup,
    RasterOveruse,
    Corridor,
    NativeRouter2,
}

impl Method {
    fn route_nets(self, ctx: &mut Context, nets: &[NetId]) -> Result<(), RouterError> {
        let raster = RasterRouterCfg::default();
        match self {
            Self::NRoute => NRoute.route_nets(ctx, &NRouteCfg::default(), nets),
            Self::Raster => RasterRouter.route_nets(ctx, &raster, nets),
            Self::RasterInloopRipup => RasterRouter.route_nets(
                ctx,
                &RasterRouterCfg {
                    inloop_ripup: true,
                    ..raster
                },
                nets,
            ),
            Self::RasterOveruse => RasterRouter.route_nets(
                ctx,
                &RasterRouterCfg {
                    overuse: true,
                    ..raster
                },
                nets,
            ),
            Self::Corridor => RasterRouter.route_nets(
                ctx,
                &RasterRouterCfg {
                    use_corridor: true,
                    ..raster
                },
                nets,
            ),
            Self::NativeRouter2 => NativeRouter2.route_nets(
                ctx,
                &NativeRouter2Cfg {
                    binary: common::env_path("EISENJOCH_NATIVE_ROUTER2"),
                    seed: 42,
                },
                nets,
            ),
        }
    }
}

#[template]
#[rstest]
#[case::nroute(Method::NRoute)]
#[case::raster(Method::Raster)]
#[case::raster_inloop_ripup(Method::RasterInloopRipup)]
#[case::raster_overuse(Method::RasterOveruse)]
#[case::corridor(Method::Corridor)]
#[ignore = "needs EISENJOCH_NATIVE_ROUTER2, a nextpnr-generic with Python"]
#[case::native_router2(Method::NativeRouter2)]
fn every_router(#[case] method: Method) {}

type Tree = BTreeMap<(i32, i32), (WireId, Option<PipId>, PlaceStrength)>;

fn placed_blinky() -> Context {
    let mut ctx = common::make_example_context();
    let json = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo/blinky.json"),
    )
    .expect("the demo netlist exists");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("the demo netlist parses");
    eisenjoch::packer::pack_default(&mut ctx).expect("the demo packs");
    let clock_pad = ctx
        .design
        .cell_by_name(ctx.id("$io$clk"))
        .expect("the demo has a clock pad");
    let clock_bel = ctx
        .chipdb()
        .bel_by_name("X1Y0/IO0")
        .expect("the BEL beside the clock spine");
    assert!(ctx.bind_bel(clock_bel, clock_pad, PlaceStrength::Fixed));
    PlacerHeap
        .place(&mut ctx, &PlacerHeapCfg::default())
        .expect("the demo places");
    ctx
}

fn tree(ctx: &Context, net: NetId) -> Tree {
    ctx.net(net)
        .wires()
        .iter()
        .map(|(&wire, entry)| {
            assert_eq!(
                ctx.wire_binding(wire),
                Some((net, entry.strength)),
                "{wire:?} is bound as its net records it"
            );
            (
                (wire.tile(), wire.index()),
                (wire, entry.pip, entry.strength),
            )
        })
        .collect()
}

fn trees(ctx: &Context) -> BTreeMap<NetId, Tree> {
    collect_routable_nets(ctx)
        .into_iter()
        .map(|net| (net, tree(ctx, net)))
        .collect()
}

fn routed_trees() -> BTreeMap<NetId, Tree> {
    let mut ctx = placed_blinky();
    let nets = collect_routable_nets(&ctx);
    NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &nets)
        .expect("the demo routes");
    trees(&ctx)
}

fn hold(ctx: &mut Context, net: NetId, tree: &Tree) {
    for &(wire, pip, _) in tree.values() {
        ctx.bind_wire(wire, net, PlaceStrength::User);
        if let Some(pip) = pip {
            ctx.bind_pip(pip, net, PlaceStrength::User);
        }
        ctx.design
            .net_edit(net)
            .add_wire(wire, pip, PlaceStrength::User);
    }
}

fn arc(ctx: &Context, tree: &Tree, sink: WireId) -> Tree {
    let chipdb = ctx.chipdb();
    let mut arc = Tree::new();
    let mut wire = chipdb.canonical_wire(sink);
    loop {
        let key = (wire.tile(), wire.index());
        let entry = tree[&key];
        arc.insert(key, entry);
        match entry.1 {
            Some(pip) => wire = chipdb.canonical_wire(chipdb.pip_src_wire(pip)),
            None => return arc,
        }
    }
}

#[apply(every_router)]
fn a_routed_design_connects_every_sink(#[case] method: Method) {
    let mut ctx = placed_blinky();
    let nets = collect_routable_nets(&ctx);

    method.route_nets(&mut ctx, &nets).expect("the demo routes");

    validate_all_routed(&ctx).expect("every sink is connected");
    let recorded: usize = trees(&ctx).values().map(BTreeMap::len).sum();
    assert_eq!(ctx.bound_wire_count(), recorded, "no binding is left over");
}

#[apply(every_router)]
fn nets_outside_the_request_keep_their_routes(
    #[case] method: Method,
    #[values(0, 1)] first_held: usize,
) {
    let mut ctx = placed_blinky();
    let routed = routed_trees();
    let (held, requested): (Vec<_>, Vec<_>) = routed
        .iter()
        .enumerate()
        .partition(|(index, _)| index % 2 == first_held);
    for (_, (&net, tree)) in &held {
        hold(&mut ctx, net, tree);
    }
    let before: Vec<(NetId, Tree)> = held
        .iter()
        .map(|&(_, (&net, _))| (net, tree(&ctx, net)))
        .collect();
    let requested: Vec<NetId> = requested.iter().map(|&(_, (&net, _))| net).collect();

    method
        .route_nets(&mut ctx, &requested)
        .expect("the requested nets route around the held ones");

    for (net, held) in before {
        assert_eq!(tree(&ctx, net), held);
    }
    validate_all_routed(&ctx).expect("every net is routed and no wire is shared");
}

#[apply(every_router)]
fn an_unrouted_net_outside_the_request_stays_unrouted(#[case] method: Method) {
    let mut ctx = placed_blinky();
    let nets = collect_routable_nets(&ctx);
    let (requested, others): (Vec<NetId>, Vec<NetId>) =
        nets.iter().partition(|net| net.raw() % 2 == 0);

    method
        .route_nets(&mut ctx, &requested)
        .expect("only the requested nets have to route");

    validate_nets(&ctx, &requested).expect("every requested sink is connected");
    for net in others {
        assert!(ctx.net(net).wires().is_empty(), "{net:?} was routed");
    }
}

#[apply(every_router)]
fn a_partly_routed_net_grows_from_the_wires_it_holds(#[case] method: Method) {
    let mut ctx = placed_blinky();
    let mut held = Vec::new();
    for (net, tree) in routed_trees() {
        let sinks = collect_sink_wires(&ctx, net).expect("every sink has a wire");
        if sinks.len() >= 2 {
            let arc = arc(&ctx, &tree, sinks[0]);
            hold(&mut ctx, net, &arc);
            held.push(net);
        }
    }
    assert!(!held.is_empty(), "the demo has multi-sink nets");
    let before: Vec<(NetId, Tree)> = held.iter().map(|&net| (net, tree(&ctx, net))).collect();
    let nets = collect_routable_nets(&ctx);

    method
        .route_nets(&mut ctx, &nets)
        .expect("the missing arcs route");

    validate_all_routed(&ctx).expect("every sink is connected");
    for (net, held) in before {
        let after = tree(&ctx, net);
        for (key, entry) in held {
            assert_eq!(after.get(&key), Some(&entry), "{net:?} moved a held wire");
        }
    }
}

#[apply(every_router)]
fn a_failed_route_leaves_every_route_as_it_was(#[case] method: Method) {
    let mut ctx = placed_blinky();
    let routed = routed_trees();
    let nets: Vec<NetId> = routed.keys().copied().collect();
    let (&stuck, _) = routed
        .iter()
        .find(|(&net, _)| {
            collect_sink_wires(&ctx, net).is_ok_and(|sinks| sinks.len() >= 2)
                && !ctx.name_of(ctx.net(net).name_id()).starts_with("$PACKER")
        })
        .expect("the demo has a multi-sink signal net");
    let sinks = collect_sink_wires(&ctx, stuck).expect("every sink has a wire");
    let first_arc = arc(&ctx, &routed[&stuck], sinks[0]);
    hold(&mut ctx, stuck, &first_arc);
    let blocker = common::add_net(&mut ctx, "blocker");
    let blocked = *sinks
        .iter()
        .find(|&&sink| ctx.wire_binding(sink).is_none())
        .expect("one sink is still unrouted");
    ctx.bind_wire(blocked, blocker, PlaceStrength::User);
    let before = trees(&ctx);
    let bound = ctx.bound_wire_count();

    method
        .route_nets(&mut ctx, &nets)
        .expect_err("another net holds a sink wire");

    assert_eq!(trees(&ctx), before);
    assert_eq!(ctx.bound_wire_count(), bound);
}
