mod common;

use common::{add_cell, add_net, sink};
use eisenjoch::chipdb::testutil::RawRecords;

use eisenjoch::chipdb::{ChipDb, WireId};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::NetId;
use eisenjoch::output::fasm::fasm_text;
use eisenjoch::packer::passes::pack_constants;
use eisenjoch::router::net::bind_net_tree;
use eisenjoch::router::tie_off::{configure_unused_bel, tie_off, TieOffError};
use eisenjoch::router::validate::validate_nets;
use rstest::rstest;

const RING_MUX: &str = "X3Y14/JS2BEG3";

fn fabulous_ground() -> (Context, NetId) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous.bin");
    let mut ctx = Context::new(ChipDb::load(&path).expect("FABulous chipdb loads"));
    ctx.populate_bel_buckets();
    pack_constants(&mut ctx);
    let gnd = ctx
        .design
        .net_by_name(ctx.id("$PACKER_GND_NET"))
        .expect("pack_constants adds the GND net");
    (ctx, gnd)
}

fn wire(ctx: &Context, name: &str) -> WireId {
    ctx.chipdb().wire_by_name(name).expect("stock fabric wire")
}

fn chain_root(ctx: &Context, net: NetId, mut wire: WireId) -> WireId {
    while let Some(pip) = ctx.net(net).wires()[&wire].pip {
        wire = ctx.chipdb().pip_src_wire(pip);
    }
    wire
}

#[rstest]
#[case::from_its_own_gnd0_input("X1Y1/LA_SR")]
#[case::through_free_wires_from_another_mux(RING_MUX)]
fn tie_off_drives_the_candidate_from_a_ground_wire(#[case] name: &str) {
    let (mut ctx, gnd) = fabulous_ground();
    let target = wire(&ctx, name);

    let tied = tie_off(&mut ctx, gnd, &[target]).expect("a free chain exists");

    assert_eq!(tied, target);
    let root_value = ctx
        .chipdb()
        .wire_info(chain_root(&ctx, gnd, target))
        .const_value;
    let ground_value = ctx.chipdb().wire_info(wire(&ctx, "X0Y0/GND")).const_value;
    assert_eq!(root_value, ground_value);
}

#[test]
fn tie_off_keeps_a_routed_ground_net_valid() {
    let (mut ctx, gnd) = fabulous_ground();
    let lc = add_cell(&mut ctx, "lc", "FABULOUS_LC");
    let bel = ctx.chipdb().bel_by_name("X1Y1/A").expect("stock LC BEL");
    assert!(ctx.bind_bel(bel, lc, PlaceStrength::Placer));
    sink(&mut ctx, gnd, lc, "SR");
    let local = ctx
        .chipdb()
        .pip_by_name("X1Y1/LA_SR/GND0")
        .expect("stock GND0 pip");
    let driver = wire(&ctx, "X0Y0/GND");
    bind_net_tree(&mut ctx, gnd, driver, []).expect("the driver wire is free");
    let root = ctx.chipdb().pip_src_wire(local);
    bind_net_tree(&mut ctx, gnd, root, [local]).expect("the SR wire is free");
    validate_nets(&ctx, &[gnd]).expect("the SR route is valid");

    let target = wire(&ctx, RING_MUX);
    tie_off(&mut ctx, gnd, &[target]).expect("a free chain exists");

    validate_nets(&ctx, &[gnd]).expect("the tie-off leaves the net valid");
}

#[test]
fn tie_off_adds_the_driver_wire_to_a_ground_net_without_users() {
    let (mut ctx, gnd) = fabulous_ground();
    let target = wire(&ctx, RING_MUX);

    tie_off(&mut ctx, gnd, &[target]).expect("a free chain exists");

    assert!(ctx.net(gnd).wires().contains_key(&wire(&ctx, "X0Y0/GND")));
}

#[test]
fn tie_off_of_a_candidate_the_net_holds_binds_nothing() {
    let (mut ctx, gnd) = fabulous_ground();
    let target = wire(&ctx, RING_MUX);
    tie_off(&mut ctx, gnd, &[target]).expect("a free chain exists");
    let bound = ctx.net(gnd).wires().len();

    assert_eq!(tie_off(&mut ctx, gnd, &[target]).expect("held"), target);
    assert_eq!(ctx.net(gnd).wires().len(), bound);
}

#[test]
fn tie_off_rejects_a_candidate_another_net_holds() {
    let (mut ctx, gnd) = fabulous_ground();
    let other = add_net(&mut ctx, "other");
    let target = wire(&ctx, RING_MUX);
    bind_net_tree(&mut ctx, other, target, []).expect("the wire is free");

    let error = tie_off(&mut ctx, gnd, &[target]).expect_err("the wire is taken");

    assert!(matches!(error, TieOffError::NoFreeCandidate), "{error}");
}

#[test]
fn tie_off_rejects_a_net_without_a_constant_driver() {
    let (mut ctx, _) = fabulous_ground();
    let signal = add_net(&mut ctx, "signal");
    let target = wire(&ctx, RING_MUX);

    let error = tie_off(&mut ctx, signal, &[target]).expect_err("no constant driver");

    assert!(matches!(error, TieOffError::NotConstant { .. }), "{error}");
}

#[test]
fn configure_unused_bel_writes_its_features_into_the_fasm() {
    let (mut ctx, _) = fabulous_ground();
    let bel = ctx
        .chipdb()
        .bel_by_name("X3Y14/A")
        .expect("stock RegFile BEL");

    configure_unused_bel(&mut ctx, bel, &["AD_reg", "BD_reg"]).expect("the BEL is free");

    let fasm = fasm_text(&ctx).expect("FASM text");
    let lines: Vec<&str> = fasm
        .lines()
        .filter(|line| line.starts_with("X3Y14.A."))
        .collect();
    assert_eq!(lines, ["X3Y14.A.AD_reg", "X3Y14.A.BD_reg"]);
}

#[test]
fn configure_unused_bel_leaves_a_held_bel_alone() {
    let (mut ctx, _) = fabulous_ground();
    let bel = ctx
        .chipdb()
        .bel_by_name("X3Y14/A")
        .expect("stock RegFile BEL");
    configure_unused_bel(&mut ctx, bel, &["AD_reg"]).expect("the BEL is free");

    assert_eq!(configure_unused_bel(&mut ctx, bel, &["BD_reg"]), None);
}

#[rstest]
#[case::ground("$PACKER_GND")]
#[case::power("$PACKER_VCC")]
#[ignore = "needs XC7A50T_CHIPDB from chip_database.gen_xilinx and XILINX_CONSTIDS"]
fn a_constant_net_starts_outside_the_sites(#[case] driver: &str) {
    let ctx = common::xc7a50t();
    let cell = ctx.design.cell_by_name(ctx.id(driver));
    let cell = ctx.design.cell(cell.expect("the packer adds the driver"));
    let bel = cell.bel.expect("the packer places the driver");
    let [pin] = ctx.chipdb().bel_info(bel).pins.get() else {
        panic!("{driver} sits on a BEL with several pins");
    };
    let wire = ctx.chipdb().wire_name(WireId::new(bel.tile(), pin.wire()));
    assert!(!wire.contains('.'), "{driver} drives the site wire {wire}");
}
