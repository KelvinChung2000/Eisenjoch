mod common;

use common::{add_cell, delays_of_the_cell, make_example_context};
use common::{add_net, drive, name_timing_variants, sink};
use eisenjoch::common::TimingPortClass;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, PortType};
use eisenjoch::sta::{register_clock_nets, RustSta, StaBuildError};
use rstest::rstest;

/// A cell with the pins of a LUT6 and those of a DFF.
fn lut_and_register(ctx: &mut Context, cell_type: &str, variants: Option<&str>) -> CellId {
    let cell = add_cell(ctx, "cell", cell_type);
    let outputs = ["F", "Q"].map(|port| (port, PortType::Out));
    let inputs = ["I[0]", "D", "CLK"].map(|port| (port, PortType::In));
    for (port, direction) in outputs.into_iter().chain(inputs) {
        let port = ctx.id(port);
        ctx.design.cell_edit(cell).add_port(port, direction);
    }
    if let Some(variants) = variants {
        name_timing_variants(ctx, cell, variants);
    }
    cell
}

#[rstest]
#[case::its_own_type("DFF", None, &["CLK"], TimingPortClass::RegisterOutput)]
#[case::one_variant("BLOCK", Some("DFF"), &["CLK"], TimingPortClass::RegisterOutput)]
#[case::in_place_of_its_type("DFF", Some("LUT6"), &["I[0]"], TimingPortClass::Ignore)]
#[case::several("BLOCK", Some("LUT6 DFF"), &["CLK", "I[0]"], TimingPortClass::RegisterOutput)]
fn a_cell_has_the_timing_that_it_names(
    #[case] cell_type: &str,
    #[case] variants: Option<&str>,
    #[case] expected_origins: &[&str],
    #[case] class_of_q: TimingPortClass,
) {
    let mut ctx = make_example_context();
    let cell = lut_and_register(&mut ctx, cell_type, variants);

    let delays = delays_of_the_cell(&ctx);

    let mut origins: Vec<&str> = delays.iopaths.iter().map(|path| &path.from[..]).collect();
    origins.sort_unstable();
    assert_eq!(origins, expected_origins);
    assert_eq!(ctx.port_timing_class(cell, ctx.id("Q")), class_of_q);
}

#[test]
fn an_empty_name_leaves_a_visible_black_box() {
    let mut ctx = make_example_context();
    lut_and_register(&mut ctx, "DFF", Some(""));
    let sta = RustSta::build(&ctx).expect("the design builds");
    assert_eq!(sta.black_boxes()["DFF"], 1);
}

#[test]
fn a_variant_that_the_database_lacks_is_an_error() {
    let mut ctx = make_example_context();
    lut_and_register(&mut ctx, "DFF", Some("DFF DFF_FAST"));
    let error = RustSta::build(&ctx).expect_err("the database has no DFF_FAST");
    let StaBuildError::NamedTimingVariant(missing) = &error else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(
        (&missing.cell[..], &missing.variant[..]),
        ("cell", "DFF_FAST")
    );
    assert!(ctx.check_timing_variants().is_err());
}

#[rstest]
#[case::constant("GND", "Y", 0)]
#[case::pad("IOB", "O", 1)]
fn a_net_that_a_constant_drives_is_not_a_clock(
    #[case] driver_type: &str,
    #[case] output: &str,
    #[case] clocks: usize,
) {
    let mut ctx = make_example_context();
    let clock = add_net(&mut ctx, "clock");
    let driver = add_cell(&mut ctx, "$io$driver", driver_type);
    drive(&mut ctx, clock, driver, output);
    let register = add_cell(&mut ctx, "register", "DFF");
    sink(&mut ctx, clock, register, "CLK");
    let data = add_net(&mut ctx, "data");
    drive(&mut ctx, data, register, "Q");
    let nets = register_clock_nets(&ctx).expect("the example chipdb has a speed grade");
    assert_eq!(nets.len(), clocks);
}
