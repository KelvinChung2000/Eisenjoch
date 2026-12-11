mod common;

use eisenjoch::chipdb::ChipDb;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, NetId, PortType};
use eisenjoch::packer::pack_default;
use rstest::rstest;

fn cgra_context() -> Context {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous_cgra.bin");
    Context::new(ChipDb::load(&path).expect("FABulous CGRA chipdb loads"))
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
    pack_default(&mut ctx).expect("pack");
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
#[case::shared_driver_stays_out(
    &[CONST_INTO_ALU, (("konst", "const_unit", "const_out"), ("alu_b", "ALU", "data_in1"))],
    &[("konst", None), ("alu_b", None)]
)]
#[case::internal_pin_takes_shared_driver(
    &[ALU_INTO_REG, (("alu", "ALU", "data_out"), ("io", "IO", "from_fabric"))],
    &[("alu", Some(("reg", 1))), ("io", None)]
)]
#[case::taken_offset_leaves_driver_out(
    &[CONST_INTO_ALU, SECOND_CONST_INTO_ALU],
    &[("konst", Some(("alu", 1))), ("konst_b", None)]
)]
fn a_packing_rule_places_the_driver_at_its_offset_from_the_user(
    #[case] edges: &[(Pin<'static>, Pin<'static>)],
    #[case] expected: &[(&str, Option<(&str, i32)>)],
) {
    let mut ctx = cgra_context();
    wire(&mut ctx, edges);
    pack_default(&mut ctx).expect("pack");
    for &(name, want) in expected {
        let id = ctx.design.cell_by_name(ctx.id(name)).expect("cell");
        let got = ctx.design.cell(id).cluster.map(|root| {
            let root_name = ctx.name_of(ctx.design.cell(root).name);
            (root_name, ctx.cluster_offset(id).z)
        });
        assert_eq!(got, want, "cell {name}");
    }
}
