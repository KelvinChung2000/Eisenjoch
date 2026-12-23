mod common;

use common::{add_net, context_with_fasm_names};

use eisenjoch::chipdb::fasm_section::{with_fasm_section, FasmSection, Site};
use eisenjoch::chipdb::{ChipDb, PseudoPip};
use eisenjoch::context::Context;
use eisenjoch::flow::{constrain_clocks, place, route, FlowOptions};
use eisenjoch::frontend::parse_json;
use eisenjoch::output::fasm::{fasm_features, fasm_text};
use eisenjoch::output::fasmpp::{fasmpp_text, FasmppError};
use eisenjoch::packer::{pack_default_with, PackOptions};
use eisenjoch::router::net::{bind_net_tree, collect_routable_nets};
use fasm::language::parse_program;
use fasm::{to_canonical_text, FileId};
use rstest::rstest;

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn text(name: &str) -> String {
    std::fs::read_to_string(fixture(name)).expect("the fixture reads")
}

/// The netlist and the PCF `design`, placed and routed on the FABulous fixture. `change` edits
/// its FASM names.
fn routed(design: &str, change: impl FnOnce(&mut FasmSection)) -> Context {
    let (chipdb, netlist) = (fixture("fabulous.bin"), fixture(&format!("{design}.json")));
    let file = ChipDb::load(&chipdb).expect("the fixture loads");
    let mut section = file.fasm().expect("the fixture has FASM names").clone();
    change(&mut section);
    let named = with_fasm_section(file.bytes(), &section).expect("the names fit");
    let mut ctx = Context::new(ChipDb::from_bytes(&named).expect("the named fixture loads"));
    ctx.design = parse_json(&text(&format!("{design}.json")), &ctx.id_pool).expect("a netlist");
    let commands = eisenjoch::pcf::parse(&text(&format!("{design}.pcf"))).expect("a PCF");
    eisenjoch::pcf::apply(&mut ctx, &commands).expect("the PCF applies");
    pack_default_with(&mut ctx, &PackOptions { min_ii: None }).expect("packs");
    let mut options = FlowOptions::new(chipdb, netlist);
    options.timing_driven = false;
    constrain_clocks(&mut ctx, 12.0).expect("clocks");
    place(&mut ctx, &options).expect("places");
    let nets = collect_routable_nets(&ctx);
    route(&mut ctx, &options, &nets).expect("routes");
    ctx
}

#[rstest]
#[case::two_flops("fabulous_two_flops", same_names)]
#[case::premapped_lc("fabulous_premapped_lc", same_names)]
#[case::no_settings("fabulous_two_flops", sites_without_settings)]
fn compiled_fasmpp_gives_the_features_of_the_fasm(
    #[case] design: &str,
    #[case] change: fn(&mut FasmSection),
) {
    let ctx = routed(design, change);
    let fasmpp = fasmpp_text(&ctx, None).expect("FASM++");
    let device = fasm_device::Device::from_bytes(ctx.chipdb().bytes()).expect("a device");
    let program = parse_program(&fasmpp, FileId::MAIN).expect("the text parses");
    let tree = fasm_device::evaluate(&program.into(), &device).expect("the program evaluates");
    let compiled = fasm_device::compile(&tree, &device).expect("the design compiles");
    let features = fasm_text(&fasm_features(&ctx).expect("features")).expect("FASM");
    let written = fasm::parse(&features).expect("the FASM parses");
    assert_eq!(
        to_canonical_text(&compiled),
        to_canonical_text(&written),
        "{fasmpp}"
    );
}

fn sites(section: &mut FasmSection) -> impl Iterator<Item = &mut Site> {
    (section.tile_types.iter_mut()).flat_map(|tile_type| &mut tile_type.sites)
}

fn same_names(_: &mut FasmSection) {}

fn two_parts(section: &mut FasmSection) {
    section.parts.push("other".to_owned());
}

fn sites_without_settings(section: &mut FasmSection) {
    sites(section).for_each(|site| site.settings.clear());
}

fn clock_site_without_pins(section: &mut FasmSection) {
    sites(section)
        .filter(|site| site.site_type == "Global_Clock")
        .for_each(|site| site.pins.clear());
}

fn two_sites_with_one_prefix(section: &mut FasmSection) {
    sites_without_settings(section);
    sites(section)
        .filter(|site| site.prefix.as_deref() == Some("A"))
        .for_each(|site| site.prefix = Some("B".to_owned()));
}

#[rstest]
#[case::region_plug("fabulous_plug", same_names, "Cell blk is a region plug")]
#[case::two_parts(
    "fabulous_two_flops",
    two_parts,
    "The chip database serves the parts eFPGA, other"
)]
#[case::no_site(
    "fabulous_two_flops",
    clock_site_without_pins,
    "BEL X0Y0/CLK of cell clk_buf is not one site of the FASM section"
)]
#[case::feature_of_two_sites(
    "fabulous_two_flops",
    two_sites_with_one_prefix,
    "Feature X1Y1.B.FF of cell ff$lc belongs to another site than X1Y1.B"
)]
fn a_design_that_fasmpp_cannot_hold_is_rejected(
    #[case] design: &str,
    #[case] change: fn(&mut FasmSection),
    #[case] expected: &str,
) {
    let error = fasmpp_text(&routed(design, change), None).expect_err("FASM++ cannot hold it");
    assert!(error.to_string().starts_with(expected), "{error}");
}

#[test]
fn a_pseudo_pip_chain_is_rejected() {
    let ctx = context_with_fasm_names("fabulous_cgra.bin", |_| {});
    let error = fasmpp_text(&with_route(ctx, PseudoPip::Start), None).expect_err("a chain");
    assert!(
        matches!(&error, FasmppError::PseudoPipChain { net, .. } if net == "o"),
        "{error}"
    );
}

#[test]
fn a_route_without_a_driver_is_rejected() {
    let ctx = Context::new(ChipDb::load(&fixture("fabulous.bin")).expect("the fixture loads"));
    let error = fasmpp_text(&with_route(ctx, PseudoPip::Normal), None).expect_err("no driver");
    assert!(
        matches!(&error, FasmppError::UndrivenNet { net } if net == "o"),
        "{error}"
    );
}

/// `ctx` with the first pip of `kind` on the net `o`, which has no driver.
fn with_route(mut ctx: Context, kind: PseudoPip) -> Context {
    let chipdb = ctx.chipdb();
    let pip = (chipdb.pips())
        .find(|&pip| chipdb.pseudo_pip(pip) == Ok(kind))
        .expect("the fixture has a pip of each kind");
    let source = chipdb.pip_src_wire(pip);
    let net = add_net(&mut ctx, "o");
    bind_net_tree(&mut ctx, net, source, [pip]).expect("wires are free");
    ctx
}
