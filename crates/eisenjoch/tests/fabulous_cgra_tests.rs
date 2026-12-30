mod common;

use std::num::NonZeroU32;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{Context, ContextLayoutError};
use eisenjoch::netlist::{CellId, NetId, PortType};
use eisenjoch::packer::cgra::index_single_bit_ports;
use eisenjoch::packer::{pack_default, pack_default_with, PackOptions, PackerError};
use eisenjoch::placer::heap::{place_heap, PlacerHeapCfg};
use eisenjoch::router::net::collect_routable_nets;
use eisenjoch::router::nroute::NRouteCfg;
use eisenjoch::router::{NRoute, Router};
use rstest::rstest;

fn cgra_context() -> Context {
    common::fixture_context("fabulous_cgra.bin")
}

/// `(cell name, cell type, port)`.
type Pin<'a> = (&'a str, &'a str, &'a str);

fn cell(ctx: &mut Context, (name, cell_type, _): Pin) -> CellId {
    let id = ctx.id(name);
    ctx.design
        .cell_by_name(id)
        .unwrap_or_else(|| common::add_cell(ctx, name, cell_type))
}

/// One net per driver pin, creating each named cell on first use.
fn wire(ctx: &mut Context, edges: &[(Pin, Pin)]) -> Vec<NetId> {
    edges
        .iter()
        .map(|&(driver, user)| {
            let name = format!("{}.{}", driver.0, driver.2);
            let driver_cell = cell(ctx, driver);
            let net = ctx.design.net_by_name(ctx.id(&name)).unwrap_or_else(|| {
                let net = common::add_net(ctx, &name);
                common::drive(ctx, net, driver_cell, driver.2);
                net
            });
            let user_cell = cell(ctx, user);
            common::sink_as(ctx, net, user_cell, user.2, PortType::In);
            net
        })
        .collect()
}

#[rstest]
#[case::bus_output_into_bus_input(("io", "IO", "to_fabric"), ("alu", "ALU", "data_in1"), ["to_fabric[0]", "data_in1[0]"])]
#[case::alu_into_register(("alu", "ALU", "data_out"), ("reg", "reg_unit", "reg_in"), ["data_out[0]", "reg_in[0]"])]
#[case::single_bit_pin_keeps_its_name(("reg_a", "reg_unit", "reg_out"), ("reg_b", "reg_unit", "en"), ["reg_out[0]", "en"])]
fn a_one_bit_port_takes_bit_zero_of_a_bus_pin(
    #[case] driver: Pin,
    #[case] user: Pin,
    #[case] expected: [&str; 2],
) {
    let mut ctx = cgra_context();
    let nets = wire(&mut ctx, &[(driver, user)]);
    ctx.populate_bel_buckets();
    index_single_bit_ports(&mut ctx);
    let net = ctx.design.net(nets[0]);
    let driver_port = net.driver().expect("driver").port;
    let user_port = net
        .users()
        .iter()
        .find(|user| user.is_connected())
        .expect("user")
        .port;
    assert_eq!([ctx.name_of(driver_port), ctx.name_of(user_port)], expected);
}

const ALU_INTO_REG: (Pin, Pin) = (("alu", "ALU", "data_out"), ("reg", "reg_unit", "reg_in"));
const CONST_INTO_ALU: (Pin, Pin) = (
    ("konst", "const_unit", "const_out"),
    ("alu", "ALU", "data_in1"),
);
const SECOND_CONST_INTO_ALU: (Pin, Pin) = (
    ("konst_b", "const_unit", "const_out"),
    ("alu", "ALU", "data_in2"),
);

#[rstest]
#[case::driver_joins_its_user(&[ALU_INTO_REG], &[("reg", Some(("reg", 0))), ("alu", Some(("reg", 1)))])]
#[case::chain_offsets_add(
    &[ALU_INTO_REG, CONST_INTO_ALU],
    &[("alu", Some(("reg", 1))), ("konst", Some(("reg", 2)))]
)]
#[case::shared_driver_takes_one_user(
    &[CONST_INTO_ALU, (("konst", "const_unit", "const_out"), ("alu_b", "ALU", "data_in1"))],
    &[("konst", Some(("alu", 1))), ("alu_b", None)]
)]
#[case::internal_pin_takes_shared_driver(
    &[ALU_INTO_REG, (("alu", "ALU", "data_out"), ("io", "IO", "from_fabric"))],
    &[("alu", Some(("reg", 1))), ("io", None)]
)]
#[case::internal_pin_goes_first(
    &[(("reg", "reg_unit", "reg_out"), ("alu_b", "ALU", "data_in1")), ALU_INTO_REG],
    &[("alu", Some(("reg", 1))), ("alu_b", None)]
)]
#[case::taken_offset_leaves_driver_out(
    &[CONST_INTO_ALU, SECOND_CONST_INTO_ALU],
    &[("konst", Some(("alu", 1))), ("konst_b", None)]
)]
fn a_driver_takes_the_slot_that_reaches_its_user(
    #[case] edges: &[(Pin<'static>, Pin<'static>)],
    #[case] expected: &[(&str, Option<(&str, i32)>)],
) {
    let mut ctx = cgra_context();
    wire(&mut ctx, edges);
    pack_default(&mut ctx).expect("pack");
    let named = |name: &str| ctx.design.cell_by_name(ctx.id(name)).expect("cell");
    let cluster = |name: &str| ctx.design.cell(named(name)).cluster;
    for &(name, want) in expected {
        let Some((origin, offset)) = want else {
            assert_eq!(cluster(name), None, "cell {name}");
            continue;
        };
        assert!(cluster(name).is_some(), "cell {name}");
        assert_eq!(cluster(name), cluster(origin), "cell {name}");
        let slot = |name: &str| ctx.cluster_offset(named(name)).z;
        assert_eq!(slot(name) - slot(origin), offset, "cell {name}");
    }
}

#[test]
fn a_driver_beside_one_user_still_reaches_the_other() {
    let mut ctx = cgra_context();
    let second = (
        ("konst", "const_unit", "const_out"),
        ("alu_b", "ALU", "data_in1"),
    );
    wire(&mut ctx, &[CONST_INTO_ALU, second]);
    pack_with_min_ii(&mut ctx, 2).expect("pack");
    place_heap(&mut ctx, &PlacerHeapCfg::default()).expect("place");
    let nets = collect_routable_nets(&ctx);
    assert_eq!(nets.len(), 1);
    NRoute
        .route_nets(&mut ctx, &NRouteCfg::default(), &nets)
        .expect("route");
}

fn bel_named(ctx: &Context, name: &str) -> BelId {
    let chipdb = ctx.chipdb();
    chipdb
        .bels()
        .find(|&bel| format!("{}.{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel)) == name)
        .unwrap_or_else(|| panic!("no BEL {name}"))
}

fn pack_with_min_ii(ctx: &mut Context, min_ii: u32) -> Result<(), PackerError> {
    let options = PackOptions {
        min_ii: Some(NonZeroU32::new(min_ii).expect("positive minII")),
    };
    pack_default_with(ctx, &options)
}

/// Bind each `(cell, BEL name)` and report whether the last BEL is valid.
fn last_binding_valid(ctx: &mut Context, bindings: &[(&str, &str)]) -> bool {
    let mut last = None;
    for &(cell, bel) in bindings {
        let (id, bel) = (
            ctx.design.cell_by_name(ctx.id(cell)).expect("cell"),
            bel_named(ctx, bel),
        );
        assert!(ctx.bind_bel(bel, id, PlaceStrength::Placer), "bind {cell}");
        last = Some(bel);
    }
    ctx.is_bel_location_valid(last.expect("a binding"))
}

#[test]
fn a_min_ii_above_the_context_count_is_rejected() {
    let mut ctx = cgra_context();
    assert!(matches!(
        pack_with_min_ii(&mut ctx, 3),
        Err(PackerError::ContextLayout(
            ContextLayoutError::MinIiTooLarge {
                min_ii: 3,
                contexts: 2
            }
        ))
    ));
}

#[rstest]
#[case::ii_one_shares_every_context(1, false)]
#[case::ii_two_frees_the_second_context(2, true)]
fn context_copies_share_hardware_under_the_min_ii(#[case] min_ii: u32, #[case] valid: bool) {
    let mut ctx = cgra_context();
    common::add_cell(&mut ctx, "alu_a", "ALU");
    common::add_cell(&mut ctx, "alu_b", "ALU");
    pack_with_min_ii(&mut ctx, min_ii).expect("pack");
    let bindings = [("alu_a", "X1Y1.c0.ALU"), ("alu_b", "X1Y1.c1.ALU")];
    assert_eq!(last_binding_valid(&mut ctx, &bindings), valid);
}

#[rstest]
#[case::same_context(("io", "X1Y0.c1.S_IO"), ("alu", "X1Y1.c1.ALU"), true)]
#[case::no_path_back_to_an_earlier_context(("io", "X1Y0.c1.S_IO"), ("alu", "X1Y1.c0.ALU"), false)]
fn a_cell_must_reach_its_placed_driver(
    #[case] driver: (&str, &str),
    #[case] user: (&str, &str),
    #[case] valid: bool,
) {
    let mut ctx = cgra_context();
    wire(
        &mut ctx,
        &[(("io", "IO", "to_fabric"), ("alu", "ALU", "data_in1"))],
    );
    pack_with_min_ii(&mut ctx, 2).expect("pack");
    assert_eq!(last_binding_valid(&mut ctx, &[driver, user]), valid);
}

#[test]
fn an_internal_pin_takes_the_driver_in_its_tile() {
    let mut ctx = cgra_context();
    wire(&mut ctx, &[ALU_INTO_REG]);
    pack_with_min_ii(&mut ctx, 2).expect("pack");
    let bindings = [("alu", "X1Y1.c0.ALU"), ("reg", "X1Y1.c0.RES_reg_unit")];
    assert!(last_binding_valid(&mut ctx, &bindings));
}

#[test]
fn an_internal_pin_refuses_a_driver_that_no_wire_brings_to_it() {
    let mut ctx = cgra_context();
    wire(
        &mut ctx,
        &[(("io", "IO", "to_fabric"), ("reg", "reg_unit", "reg_in"))],
    );
    let refused = pack_default(&mut ctx);
    assert!(matches!(refused, Err(PackerError::DedicatedPin { cell, .. }) if cell == "reg"));
}
