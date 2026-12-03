//! Himbächel xilinx LUT permutation fixup. A LUT computes the same function before and after the
//! fixup when its physical inputs and `X_ORIG_PORT` map are read as upstream `fasm.cc`
//! `get_lut_init` reads them, except that an input without the attribute carries its own name,
//! where upstream reads it as feeding no logical pin. The xc7a50t cases read the chipdb and the
//! constids that `XC7A50T_CHIPDB` and `XILINX_CONSTIDS` name.

mod common;

use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, NetId, Property};
use eisenjoch::output::routed_json::routed_json;
use eisenjoch::router::lut_permutation::{
    fixup_lut_permutations, permute, LutInputs, LutPermutationError, LutPermutationFixup, LutPin,
    Permutation, PermuteError,
};
use eisenjoch::router::net::collect_routable_nets;
use eisenjoch::router::nroute::NRouteCfg;
use eisenjoch::router::router1::Router1Cfg;
use eisenjoch::router::validate::validate_all_routed;
use eisenjoch::router::{route, NRoute, Router, Router1};
use rstest::rstest;
use rustc_hash::FxHashMap;

const INIT: u64 = 0x8F3A_19C4_6D2B_E057;

fn net(index: u32) -> NetId {
    NetId::from_raw(index)
}

fn pin(port: u8) -> LutPin {
    LutPin::new(port - 1)
}

fn lut(inputs: &[(u8, u32)], orig_ports: &[(u8, &str)]) -> LutInputs {
    let mut lut = LutInputs::default();
    for &(port, index) in inputs {
        lut.nets[pin(port).index()] = Some(net(index));
    }
    for &(port, orig) in orig_ports {
        lut.orig_ports[pin(port).index()] = Some(orig.to_owned());
    }
    lut
}

fn perms(routed: &[(u8, u8, u32)]) -> Vec<Permutation> {
    routed
        .iter()
        .map(|&(from, to, index)| Permutation {
            from: pin(from),
            to: pin(to),
            net: net(index),
        })
        .collect()
}

fn logical_bit(orig_port: &str) -> usize {
    let index: usize = orig_port
        .strip_prefix('A')
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("{orig_port} is not a logical input A1..A6"));
    index - 1
}

fn physical_output(init: u64, lut: &LutInputs, values: &FxHashMap<NetId, bool>) -> bool {
    let mut index = 0;
    for (k, pin) in LutPin::ALL.into_iter().enumerate() {
        let Some(net) = lut.nets[k] else {
            continue;
        };
        if !values[&net] {
            continue;
        }
        let orig_ports = lut.orig_ports[k].clone().unwrap_or_else(|| pin.port());
        for orig_port in orig_ports.split(' ') {
            index |= 1 << logical_bit(orig_port);
        }
    }
    init >> index & 1 == 1
}

fn assert_same_function(init: u64, before: &LutInputs, after: &LutInputs) {
    let mut nets: Vec<NetId> = before.nets.iter().flatten().copied().collect();
    nets.sort();
    nets.dedup();
    for assignment in 0..1u32 << nets.len() {
        let values: FxHashMap<NetId, bool> = nets
            .iter()
            .enumerate()
            .map(|(i, &n)| (n, assignment >> i & 1 == 1))
            .collect();
        assert_eq!(
            physical_output(init, after, &values),
            physical_output(init, before, &values),
            "net values {values:?}"
        );
    }
}

fn second_pass(after: &LutInputs, permutations: &[Permutation]) -> Vec<Permutation> {
    let mut froms: Vec<LutPin> = permutations.iter().map(|p| p.from).collect();
    froms.sort();
    froms.dedup();
    froms
        .into_iter()
        .filter_map(|from| {
            after.nets[from.index()].map(|net| Permutation {
                from,
                to: from,
                net,
            })
        })
        .collect()
}

#[rstest]
#[case::identity(lut(&[(1, 1), (2, 2)], &[]), perms(&[(1, 1, 1), (2, 2, 2)]), lut(&[(1, 1), (2, 2)], &[(1, "A1"), (2, "A2")]))]
#[case::swap(lut(&[(1, 1), (2, 2)], &[]), perms(&[(2, 1, 1), (1, 2, 2)]), lut(&[(2, 1), (1, 2)], &[(2, "A1"), (1, "A2")]))]
#[case::rotation(lut(&[(1, 1), (2, 2), (3, 3)], &[]), perms(&[(2, 1, 1), (3, 2, 2), (1, 3, 3)]), lut(&[(2, 1), (3, 2), (1, 3)], &[(2, "A1"), (3, "A2"), (1, "A3")]))]
#[case::tile_input_feeds_two_inputs(lut(&[(2, 7), (4, 7)], &[]), perms(&[(1, 2, 7), (1, 4, 7)]), lut(&[(1, 7)], &[(1, "A2 A4")]))]
#[case::untouched_input_kept(lut(&[(1, 1), (6, 6)], &[]), perms(&[(3, 1, 1)]), lut(&[(3, 1), (6, 6)], &[(3, "A1")]))]
#[case::recorded_orig_port_moves(lut(&[(1, 1), (2, 2)], &[(1, "A2"), (2, "A1")]), perms(&[(5, 1, 1), (2, 2, 2)]), lut(&[(5, 1), (2, 2)], &[(5, "A2"), (2, "A1")]))]
#[case::lut6_of_pair(lut(&[(1, 1), (2, 2)], &[]), perms(&[(3, 1, 1), (1, 2, 2), (5, 4, 4)]), lut(&[(3, 1), (1, 2)], &[(3, "A1"), (1, "A2")]))]
#[case::lut5_of_pair(lut(&[(2, 2), (4, 4)], &[]), perms(&[(3, 1, 1), (1, 2, 2), (5, 4, 4)]), lut(&[(1, 2), (5, 4)], &[(1, "A2"), (5, "A4")]))]
fn permute_keeps_the_lut_function(
    #[case] before: LutInputs,
    #[case] permutations: Vec<Permutation>,
    #[case] expected: LutInputs,
) {
    let after = permute(&before, &permutations).expect("one net per tile input");
    assert_eq!(after, expected);
    assert_same_function(INIT, &before, &after);
    let again = permute(&after, &second_pass(&after, &permutations)).expect("identity pass");
    assert_eq!(again, after);
}

#[rstest]
#[case::tile_input_on_two_nets(lut(&[(1, 1), (2, 2)], &[]), perms(&[(1, 1, 1), (1, 2, 2)]), PermuteError::SplitTileInput { from: pin(1), first: net(1), second: net(2) })]
#[case::tile_input_of_an_unrouted_net(lut(&[(1, 1), (2, 2)], &[]), perms(&[(2, 1, 1)]), PermuteError::InputOnAnotherNet { pin: pin(2), held: net(2), routed: net(1) })]
#[case::lut_input_of_an_unrouted_net(lut(&[(1, 2)], &[]), perms(&[(3, 1, 1)]), PermuteError::InputOnAnotherNet { pin: pin(1), held: net(2), routed: net(1) })]
fn permute_rejects_an_input_its_routing_cannot_carry(
    #[case] before: LutInputs,
    #[case] permutations: Vec<Permutation>,
    #[case] expected: PermuteError,
) {
    assert_eq!(permute(&before, &permutations), Err(expected));
}

const SINK_LUT6: &str = "X10Y3/SLICE_X0Y0.A6LUT";
const SINK_LUT5: &str = "X10Y3/SLICE_X0Y0.A5LUT";
const BLOCKED_TILE_INPUTS: [u8; 3] = [1, 2, 4];

fn place(ctx: &mut Context, name: &str, bel: &str) -> CellId {
    let bel = ctx.chipdb().bel_by_name(bel).expect("BEL exists");
    let cell = common::add_cell(ctx, name, "SLICE_LUTX");
    assert!(ctx.bind_bel(bel, cell, PlaceStrength::Fixed));
    cell
}

fn read_inputs(ctx: &Context, cell: CellId) -> LutInputs {
    let info = ctx.design.cell(cell);
    let mut inputs = LutInputs::default();
    for (k, pin) in LutPin::ALL.into_iter().enumerate() {
        inputs.nets[k] = info.port_net(ctx.id(pin.port().as_str()));
        inputs.orig_ports[k] = info
            .attrs
            .get(&ctx.id(pin.orig_port_attr().as_str()))
            .map(|orig| match orig {
                Property::String(orig) => orig.clone(),
                other => panic!("X_ORIG_PORT is a string, got {other:?}"),
            });
    }
    inputs
}

fn tile_input(ctx: &Context, port: u8) -> eisenjoch::chipdb::WireId {
    let chipdb = ctx.chipdb();
    let lut_input = chipdb
        .wire_by_name(&format!("X10Y3/SLICE_X0Y0.A{port}"))
        .expect("LUT input wire exists");
    let mut tile_input = None;
    chipdb.pips_uphill_cb(lut_input, |pip| {
        let src = chipdb.pip_src_wire(pip);
        if chipdb.wire_name(src).ends_with(&format!("_A{port}")) {
            tile_input = Some(src);
        }
    });
    tile_input.expect("the identity permutation pip exists")
}

fn assert_pair_is_legal(ctx: &Context, pair: [CellId; 2]) {
    for cell in pair {
        let bel = ctx.design.cell(cell).bel.expect("the LUT is placed");
        assert!(
            ctx.is_bel_location_valid(bel),
            "the LUT pair disagrees on a shared input wire at {}",
            ctx.chipdb().bel_name(bel)
        );
    }
}

/// A LUT6 and LUT5 pair whose A1, A2 and A4 tile inputs are held by another net: its two nets
/// must enter on A3 and A5, so one tile input feeds A2 and A4 of both LUTs. The pair shares its
/// A1 to A5 wires, so both LUTs connect the same net on each of them.
#[test]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn routed_permutations_move_onto_their_tile_inputs() {
    let mut ctx = common::xc7a50t();
    let sink = place(&mut ctx, "sink", SINK_LUT6);
    let sink5 = place(&mut ctx, "sink5", SINK_LUT5);
    let shared = common::add_net(&mut ctx, "shared");
    let single = common::add_net(&mut ctx, "single");
    for (driver, bel, net) in [
        ("drive_single", "X10Y4/SLICE_X0Y0.A6LUT", single),
        ("drive_shared", "X10Y5/SLICE_X0Y0.A6LUT", shared),
    ] {
        let driver = place(&mut ctx, driver, bel);
        common::drive(&mut ctx, net, driver, "O6");
    }
    for lut in [sink, sink5] {
        common::sink(&mut ctx, single, lut, "A1");
        common::sink(&mut ctx, shared, lut, "A2");
        common::sink(&mut ctx, shared, lut, "A4");
    }
    assert_pair_is_legal(&ctx, [sink, sink5]);
    let blocker = common::add_net(&mut ctx, "blocker");
    let blocked: Vec<_> = BLOCKED_TILE_INPUTS
        .map(|port| tile_input(&ctx, port))
        .to_vec();
    for &wire in &blocked {
        ctx.bind_wire(wire, blocker, PlaceStrength::Fixed);
    }
    NRoute
        .route(&mut ctx, &NRouteCfg::default())
        .expect("route around the blocked tile inputs");
    for &wire in &blocked {
        ctx.unbind_wire(wire);
    }

    let before = read_inputs(&ctx, sink);
    let before5 = read_inputs(&ctx, sink5);
    let fixup = fixup_lut_permutations(&mut ctx).expect("fixup");
    assert_eq!(
        fixup,
        LutPermutationFixup {
            luts: 2,
            replaced_pips: 3,
        }
    );
    let after = read_inputs(&ctx, sink);
    assert_same_function(INIT, &before, &after);
    let after5 = read_inputs(&ctx, sink5);
    assert_same_function(INIT, &before5, &after5);
    assert_pair_is_legal(&ctx, [sink, sink5]);
    let fan_out = after
        .orig_ports
        .iter()
        .flatten()
        .find(|orig| orig.contains(' '))
        .expect("one tile input feeds two LUT inputs");
    assert_eq!(fan_out, "A2 A4");
    validate_all_routed(&ctx).expect("the routing tree ends on the rewired inputs");

    let json = routed_json(&ctx).expect("routed JSON");
    let modules = json["modules"].as_object().expect("modules");
    let [module] = modules.values().collect::<Vec<_>>()[..] else {
        panic!("one module, got {}", modules.len());
    };
    let attributes = &module["cells"]["sink"]["attributes"];
    let orig_ports: Vec<_> = LutPin::ALL
        .iter()
        .filter_map(|pin| attributes[pin.orig_port_attr()].as_str())
        .collect();
    assert_eq!(orig_ports.len(), 2, "attributes {attributes}");

    let again = fixup_lut_permutations(&mut ctx).expect("second fixup");
    assert_eq!(
        again,
        LutPermutationFixup {
            luts: 2,
            replaced_pips: 0,
        }
    );
    assert_eq!(routed_json(&ctx).expect("routed JSON"), json);
}

#[derive(Clone, Copy, Debug)]
enum RouterKind {
    NRoute,
    Router1,
}

#[rstest]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn the_route_entry_moves_lut_inputs_onto_their_routed_pins(
    #[values(RouterKind::NRoute, RouterKind::Router1)] router: RouterKind,
) {
    let mut ctx = common::xc7a50t();
    let sink = place(&mut ctx, "sink", SINK_LUT6);
    let single = common::add_net(&mut ctx, "single");
    let driver = place(&mut ctx, "drive_single", "X10Y4/SLICE_X0Y0.A6LUT");
    common::drive(&mut ctx, single, driver, "O6");
    common::sink(&mut ctx, single, sink, "A1");
    let blocker = common::add_net(&mut ctx, "blocker");
    let blocked = tile_input(&ctx, 1);
    ctx.bind_wire(blocked, blocker, PlaceStrength::Fixed);
    let nets = collect_routable_nets(&ctx);
    match router {
        RouterKind::NRoute => route(&mut ctx, &NRoute, &NRouteCfg::default(), &nets),
        RouterKind::Router1 => route(&mut ctx, &Router1, &Router1Cfg::default(), &nets),
    }
    .expect("route around the blocked tile input");

    let after = read_inputs(&ctx, sink);
    assert_eq!(after.nets[pin(1).index()], None, "{after:?}");
    assert_eq!(
        after.orig_ports.iter().flatten().collect::<Vec<_>>(),
        ["A1"],
        "{after:?}"
    );
    ctx.unbind_wire(blocked);
    assert_eq!(
        fixup_lut_permutations(&mut ctx).expect("second fixup"),
        LutPermutationFixup {
            luts: 1,
            replaced_pips: 0,
        }
    );
}

#[test]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn the_fixup_rejects_an_input_whose_net_is_not_routed() {
    let mut ctx = common::xc7a50t();
    let sink = place(&mut ctx, "sink", SINK_LUT6);
    let routed = common::add_net(&mut ctx, "routed");
    let other = common::add_net(&mut ctx, "other");
    let driver = place(&mut ctx, "drive_routed", "X10Y4/SLICE_X0Y0.A6LUT");
    common::drive(&mut ctx, routed, driver, "O6");
    common::sink(&mut ctx, routed, sink, "A1");
    common::sink(&mut ctx, other, sink, "A2");
    let blocker = common::add_net(&mut ctx, "blocker");
    let blocked: Vec<_> = [1, 3, 4, 5, 6].map(|port| tile_input(&ctx, port)).to_vec();
    for &wire in &blocked {
        ctx.bind_wire(wire, blocker, PlaceStrength::Fixed);
    }
    NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &[routed])
        .expect("route through tile input A2");

    let error = fixup_lut_permutations(&mut ctx).expect_err("A2 holds a net the routing drops");
    assert!(
        matches!(
            &error,
            LutPermutationError::InputOnAnotherNet { cell, pin: held_pin, held, routed }
                if cell == "sink" && *held_pin == pin(2) && held == "other" && routed == "routed"
        ),
        "{error}"
    );
    assert_eq!(ctx.design.cell(sink).port_net(ctx.id("A2")), Some(other));
}
