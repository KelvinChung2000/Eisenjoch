mod common;

use std::collections::BTreeSet;

use common::{add_cell, add_net, context_with_fasm_names};
use eisenjoch::chipdb::fasm_section::{with_fasm_section, FasmSection, Pip};
use eisenjoch::chipdb::{ChipDb, PipId};
use eisenjoch::context::Context;
use eisenjoch::flow::{constrain_clocks, place, route, FlowOptions};
use eisenjoch::frontend::parse_json;
use eisenjoch::output::fasm::{annotated_fasm_text, annotation, fasm_text, FasmError};
use eisenjoch::packer::{pack_default_with, PackOptions};
use eisenjoch::router::net::{bind_net_tree, collect_routable_nets};
use fasm::{to_canonical_text, Annotation, Line};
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

fn same_names(_: &mut FasmSection) {}

fn two_parts(section: &mut FasmSection) {
    section.parts.push("other".to_owned());
}

fn clock_site_without_pins(section: &mut FasmSection) {
    (section.tile_types.iter_mut())
        .flat_map(|tile_type| &mut tile_type.sites)
        .filter(|site| site.site_type == "Global_Clock")
        .for_each(|site| site.pins.clear());
}

fn named(line: &Line) -> Vec<(&str, String)> {
    let annotations = line.annotations.iter();
    annotations.map(|it| (it.name(), it.text())).collect()
}

#[rstest]
#[case::two_flops("fabulous_two_flops")]
#[case::premapped_lc("fabulous_premapped_lc")]
#[case::region_plug("fabulous_plug")]
fn annotated_fasm_names_the_file_then_each_cell_then_each_routed_feature(#[case] design: &str) {
    let ctx = routed(design, same_names);
    let text = annotated_fasm_text(&ctx, None).expect("annotated FASM");
    let lines = fasm::parse(&text).expect("the text is FASM");

    let head = [
        (annotation::PRODUCER, "eisenjoch"),
        (annotation::VERSION, env!("CARGO_PKG_VERSION")),
        (annotation::PART, "eFPGA"),
        (annotation::DESIGN, ctx.name_of(ctx.design.top_module)),
    ];
    assert_eq!(
        named(&lines[0]),
        head.map(|(name, value)| (name, value.to_owned()))
    );

    let cells = ctx.design.iter_alive_cells().map(|(_, cell)| cell);
    let placed: BTreeSet<String> = (cells.filter(|cell| cell.plug().is_none()))
        .map(|cell| ctx.name_of(cell.name).to_owned())
        .collect();
    let (sites, features) = lines[1..].split_at(placed.len());
    let written = sites.iter().map(|line| match named(line).as_slice() {
        [(annotation::CELL, cell), (annotation::SITE, _)] => cell.clone(),
        other => panic!("{other:?} is not a cell with its site"),
    });
    assert!(written.eq(placed));

    let plain = fasm::parse(&fasm_text(&ctx).expect("FASM")).expect("the text is FASM");
    assert_eq!(to_canonical_text(&lines), to_canonical_text(&plain));
    assert!(features.iter().all(|line| line.set_feature.is_some()));
    assert!(features.iter().any(|line| line.annotations.is_empty()));
    assert!(features.iter().any(|line| !line.annotations.is_empty()));
}

#[test]
fn a_feature_that_two_nets_need_has_a_line_for_each() {
    let (first, second) = (PipId::new(1, 0), PipId::new(1, 1));
    let share = |pip: &mut Option<Pip>| {
        let pip = pip.as_mut().expect("the pip has names");
        (pip.feature, pip.needs) = (None, vec![0]);
    };
    let mut ctx = context_with_fasm_names("example.bin", |section| {
        let tile_type = section.tiles[1].tile_type as usize;
        section.tile_types[tile_type].pips[..2]
            .iter_mut()
            .for_each(share);
    });
    for (name, pip) in [("b\"", first), ("a", second)] {
        let source = ctx.chipdb().pip_src_wire(pip);
        let net = add_net(&mut ctx, name);
        bind_net_tree(&mut ctx, net, source, [pip]).expect("wires are free");
    }
    let text = annotated_fasm_text(&ctx, None).expect("annotated FASM");
    let shared = fasm_text(&ctx).expect("FASM");
    let shared = shared.lines().next().expect("a feature");
    let expected = format!("{shared} {{ net = \"a\" }}\n{shared} {{ net = \"b\\\"\" }}\n");
    assert!(text.ends_with(&expected), "{text}");
}

#[rstest]
#[case::only_part(same_names, None, Ok("eFPGA"))]
#[case::named_part(two_parts, Some("other"), Ok("other"))]
#[case::unnamed_part(two_parts, None, Err(FasmError::UnnamedPart { parts: vec!["eFPGA".into(), "other".into()] }))]
#[case::unknown_part(same_names, Some("x"), Err(FasmError::UnknownPart { part: "x".into(), parts: vec!["eFPGA".into()] }))]
#[case::bel_without_site(clock_site_without_pins, None, Err(FasmError::BelWithoutSite { bel: "X0Y0/CLK".into(), cell: "clk_buf".into() }))]
fn annotated_fasm_needs_a_part_and_a_site_for_each_cell(
    #[case] change: fn(&mut FasmSection),
    #[case] part: Option<&str>,
    #[case] expected: Result<&str, FasmError>,
) {
    let ctx = routed("fabulous_two_flops", change);
    let text = annotated_fasm_text(&ctx, part);
    let found = text.map(|text| {
        let lines = fasm::parse(&text).expect("the text is FASM");
        lines[0].annotations[2].clone()
    });
    let expected = expected.map(|part| Annotation::from_text(annotation::PART, part));
    assert_eq!(found, expected);
}

#[test]
fn an_unplaced_cell_has_no_site() {
    let mut ctx = context_with_fasm_names("example.bin", same_names);
    add_cell(&mut ctx, "floating", "LUT6");
    let cell = "floating".to_owned();
    let error = FasmError::UnplacedCell { cell };
    assert_eq!(annotated_fasm_text(&ctx, None), Err(error));
}
