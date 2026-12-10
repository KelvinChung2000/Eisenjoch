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

fn connect(
    ctx: &mut Context,
    net: &str,
    (driver_type, driver_port): (&str, &str),
    (user_type, user_port): (&str, &str),
) -> (NetId, CellId, CellId) {
    let net = common::add_net(ctx, net);
    let driver = common::add_cell(ctx, &format!("{driver_type}_drv"), driver_type);
    let user = common::add_cell(ctx, &format!("{user_type}_usr"), user_type);
    common::drive(ctx, net, driver, driver_port);
    common::sink_as(ctx, net, user, user_port, PortType::In);
    (net, driver, user)
}

#[rstest]
#[case::bus_output_into_bus_input(("IO", "to_fabric"), ("ALU", "data_in1"), ["to_fabric[0]", "data_in1[0]"])]
#[case::alu_into_register(("ALU", "data_out"), ("reg_unit", "reg_in"), ["data_out[0]", "reg_in[0]"])]
#[case::single_bit_pin_keeps_its_name(("reg_unit", "reg_out"), ("reg_unit", "en"), ["reg_out[0]", "en"])]
fn a_one_bit_port_takes_bit_zero_of_a_bus_pin(
    #[case] driver: (&str, &str),
    #[case] user: (&str, &str),
    #[case] expected: [&str; 2],
) {
    let mut ctx = cgra_context();
    let (net, _, _) = connect(&mut ctx, "n", driver, user);
    pack_default(&mut ctx).expect("pack");
    let net = ctx.design.net(net);
    let driver_port = net.driver().expect("driver").port;
    let user_port = net
        .users()
        .iter()
        .find(|user| user.is_connected())
        .expect("user")
        .port;
    assert_eq!([ctx.name_of(driver_port), ctx.name_of(user_port)], expected);
}
