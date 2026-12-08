mod common;

use eisenjoch::chipdb::{BelId, ChipDb, PipId, WireId};
use eisenjoch::context::Context;
use eisenjoch::flow::{place, route, FlowOptions};
use eisenjoch::frontend::parse_json;
use eisenjoch::netlist::{CellId, PortType, Property};
use eisenjoch::output::routed_json::{pip_name, wire_name};
use eisenjoch::packer::pack_default;
use eisenjoch::pcf::{
    apply, parse, ApplyError, Command, Element, Located, ParseFault, PlugArc, PlugPort,
};
use eisenjoch::router::net::collect_routable_nets;
use eisenjoch::router::validate::validate_all_routed;
use rstest::rstest;

const FABULOUS_IO: &str = "IO_1_bidirectional_frame_config_pass";

fn commands(text: &str) -> Vec<Command> {
    parse(text)
        .expect("parses")
        .into_iter()
        .map(|located| located.command)
        .collect()
}

fn pattern(source: &str) -> eisenjoch::pcf::NamePattern {
    match commands(&format!("prohibit_bel {source}")).remove(0) {
        Command::ProhibitBel(pattern) => pattern,
        other => panic!("expected prohibit_bel, got {other:?}"),
    }
}

#[rstest]
#[case::set_io("set_io led[0] X0Y1/A", Command::SetIo { port: "led[0]".into(), pin: "X0Y1/A".into() })]
#[case::set_cell("set_cell lut X1Y1/A # pin it", Command::SetCell { cell: "lut".into(), bel: "X1Y1/A".into() })]
#[case::set_frequency("set_frequency clk 50.5", Command::SetFrequency { net: "clk".into(), mhz: 50.5 })]
#[case::continuation(
    "set_pseudo_plug blk \\\n  --port A:X1Y1/N1BEG0 B:X1Y2/S1BEG0 \\\n  --timing=A:B:0.5:1.0",
    Command::SetPseudoPlug {
        plug: "blk".into(),
        ports: vec![
            PlugPort { port: "A".into(), wire: "X1Y1/N1BEG0".into() },
            PlugPort { port: "B".into(), wire: "X1Y2/S1BEG0".into() },
        ],
        arcs: vec![PlugArc { from: "A".into(), to: "B".into(), min_ns: 0.5, max_ns: 1.0 }],
    }
)]
#[case::prohibit_wire("prohibit_wire X1Y1/.*", Command::ProhibitWire(pattern("X1Y1/.*")))]
#[case::prohibit_pip("prohibit_pip X1Y1/a/b", Command::ProhibitPip(pattern("X1Y1/a/b")))]
fn parses_each_command(#[case] text: &str, #[case] expected: Command) {
    assert_eq!(commands(text), vec![expected]);
}

#[test]
fn command_reports_its_first_line() {
    let located = parse("# header\n\nset_io a \\\n  X0Y1/A\nset_io b X0Y1/B").expect("parses");
    let lines: Vec<usize> = located.iter().map(|Located { line, .. }| *line).collect();
    assert_eq!(lines, vec![3, 5]);
}

#[test]
fn pattern_matches_whole_names_only() {
    let pattern = pattern("X0Y1/[AB]");
    assert!(pattern.matches("X0Y1/A"));
    assert!(!pattern.matches("X0Y12/A"));
    assert!(!pattern.matches("X0Y1/AB"));
}

#[rstest]
#[case::unknown_command("set_loc a b", 1, ParseFault::UnknownCommand("set_loc".into()))]
#[case::too_few("\nset_io a", 2, ParseFault::Arity { command: "set_io", expected: 2, found: 1 })]
#[case::too_many("set_cell a b c", 1, ParseFault::Arity { command: "set_cell", expected: 2, found: 3 })]
#[case::flag_on_set_io(
    "set_io --nowarn a b",
    1,
    ParseFault::UnknownFlag { command: "set_io", flag: "--nowarn".into() }
)]
#[case::zero_frequency("set_frequency clk 0", 1, ParseFault::Frequency("0".into()))]
#[case::text_frequency("set_frequency clk fast", 1, ParseFault::Frequency("fast".into()))]
#[case::port_without_wire("set_pseudo_plug p --port A:", 1, ParseFault::PortMapping("A:".into()))]
#[case::empty_flag(
    "set_pseudo_plug p --port --timing A:B:0:1",
    1,
    ParseFault::MissingFlagValue("port")
)]
#[case::min_above_max("set_pseudo_plug p --timing A:B:2:1", 1, ParseFault::TimingArc("A:B:2:1".into()))]
#[case::no_plug_name(
    "set_pseudo_plug --port A:w",
    1,
    ParseFault::Arity { command: "set_pseudo_plug", expected: 1, found: 0 }
)]
#[case::unterminated("set_io a \\\n  b \\", 1, ParseFault::UnterminatedContinuation)]
fn rejects_malformed_commands(
    #[case] text: &str,
    #[case] line: usize,
    #[case] expected: ParseFault,
) {
    let error = parse(text).expect_err("malformed");
    assert_eq!((error.line, error.fault), (line, expected));
}

#[test]
fn rejects_an_invalid_regex() {
    let error = parse("prohibit_bel X0Y1/(").expect_err("malformed");
    assert!(matches!(error.fault, ParseFault::Pattern { .. }), "{error}");
}

fn fabulous_context() -> Context {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous.bin");
    Context::new(ChipDb::load(&path).expect("FABulous chipdb loads"))
}

fn bel_named(ctx: &Context, name: &str) -> BelId {
    let chipdb = ctx.chipdb();
    chipdb
        .bels()
        .find(|&bel| format!("{}/{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel)) == name)
        .unwrap_or_else(|| panic!("BEL {name} exists"))
}

/// Top-level input `port` through `$io$<port>` into the PAD of IO cell `<port>_pad`.
fn top_input(ctx: &mut Context, port: &str) -> CellId {
    let buffer = common::add_cell(ctx, &format!("$io${port}"), "$nextpnr_IBUF");
    let net = common::add_net(ctx, port);
    common::drive(ctx, net, buffer, "O");
    let pad = common::add_cell(ctx, &format!("{port}_pad"), FABULOUS_IO);
    common::sink_as(ctx, net, pad, "PAD", PortType::InOut);
    pad
}

fn applied(ctx: &mut Context, text: &str) -> Result<(), ApplyError> {
    apply(ctx, &parse(text).expect("parses")).map(|_| ())
}

#[test]
fn set_io_binds_the_pad_io_cell_after_packing() {
    let mut ctx = fabulous_context();
    let pad = top_input(&mut ctx, "din");
    applied(&mut ctx, "set_io din X0Y2/A").expect("applies");
    pack_default(&mut ctx).expect("pack");
    assert_eq!(ctx.design.cell(pad).bel, Some(bel_named(&ctx, "X0Y2/A")));
}

#[test]
fn set_frequency_constrains_the_net() {
    let mut ctx = fabulous_context();
    top_input(&mut ctx, "clk");
    applied(&mut ctx, "set_frequency clk 100").expect("applies");
    let net = ctx.design.net_by_name(ctx.id("clk")).expect("net");
    assert_eq!(ctx.design.net(net).clock_constraint, 10_000);
}

fn names_of_type(ctx: &Context, bel_type: &str) -> Vec<String> {
    let chipdb = ctx.chipdb();
    chipdb
        .bels()
        .filter(|&bel| chipdb.bel_type(bel) == bel_type)
        .map(|bel| format!("{}/{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel)))
        .collect()
}

fn placed(ctx: &mut Context) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous.bin");
    let mut options = FlowOptions::new(path, "unused.json");
    options.timing_driven = false;
    place(ctx, &options).expect("places");
}

#[test]
fn prohibit_bel_leaves_the_placer_only_the_free_io_bel() {
    let mut ctx = fabulous_context();
    let pad = top_input(&mut ctx, "din");
    let mut io_bels = names_of_type(&ctx, FABULOUS_IO);
    let free = io_bels.pop().expect("an IO BEL");
    applied(&mut ctx, &format!("prohibit_bel {}", io_bels.join("|"))).expect("applies");
    pack_default(&mut ctx).expect("pack");
    placed(&mut ctx);
    assert_eq!(ctx.design.cell(pad).bel, Some(bel_named(&ctx, &free)));
}

#[test]
fn set_cell_binds_a_lut_to_its_lc_after_packing() {
    let mut ctx = fabulous_context();
    let pad = top_input(&mut ctx, "din");
    let d = common::add_net(&mut ctx, "d");
    common::drive(&mut ctx, d, pad, "O");
    let lut = common::add_cell(&mut ctx, "lut", "LUT1");
    let init = ctx.id("INIT");
    ctx.design
        .cell_edit(lut)
        .set_param(init, Property::bit_vector("10"));
    common::sink(&mut ctx, d, lut, "I0");
    let y = common::add_net(&mut ctx, "y");
    common::drive(&mut ctx, y, lut, "O");
    let target = names_of_type(&ctx, "FABULOUS_LC").pop().expect("an LC BEL");
    applied(&mut ctx, &format!("set_cell lut {target}")).expect("applies");
    pack_default(&mut ctx).expect("pack");
    assert_eq!(ctx.design.cell(lut).bel, Some(bel_named(&ctx, &target)));
}

fn plug(cell: &str, input: &str, output: &str) -> String {
    format!("set_pseudo_plug {cell} --port I:{input} O:{output}")
}

/// A cell with input `I` and output `O`, for `set_pseudo_plug`.
fn plug_cell(ctx: &mut Context, name: &str) -> CellId {
    let cell = common::add_cell(ctx, name, "REGION_PLUG");
    let (input, output) = (ctx.id("I"), ctx.id("O"));
    ctx.design
        .cell_edit(cell)
        .add_port(input, PortType::In)
        .add_port(output, PortType::Out);
    cell
}

#[rstest]
#[case::unknown_port("set_io dout X0Y1/A", 1, "UnknownPort")]
#[case::unknown_bel("set_io din X99Y99/A", 1, "UnknownBel")]
#[case::unknown_cell("set_cell nothing X0Y1/A", 1, "UnknownCell")]
#[case::unknown_net("set_frequency nothing 10", 1, "UnknownNet")]
#[case::bel_type("set_io din X0Y0/GND_DRV", 1, "BelType")]
#[case::constrained_twice("set_io din X0Y1/A\nset_cell din_pad X0Y1/B", 2, "AlreadyConstrained")]
#[case::bel_taken("set_io din X0Y1/A\nset_cell other_pad X0Y1/A", 2, "Taken { kind: Bel")]
#[case::prohibits_constrained("set_io din X0Y1/A\nprohibit_bel X0Y1/A", 2, "Taken { kind: Bel")]
#[case::prohibited_target("prohibit_bel X0Y1/A\nset_io din X0Y1/A", 2, "Prohibited")]
#[case::no_bel_match("prohibit_bel X99Y.*", 1, "NoMatch { kind: Bel")]
#[case::no_wire_match("prohibit_wire X99Y.*", 1, "NoMatch { kind: Wire")]
#[case::no_pip_match("prohibit_pip X99Y.*", 1, "NoMatch { kind: Pip")]
#[case::plug_unknown_wire(&plug("blk", "X99Y99/E1BEG0", "X1Y1/S1BEG0"), 1, "UnknownWire")]
#[case::plug_unknown_port("set_pseudo_plug blk --port Q:X1Y1/E1BEG0", 1, "UnknownCellPort")]
#[case::plug_port_twice(
    "set_pseudo_plug blk --port I:X1Y1/E1BEG0 I:X1Y1/S1BEG0",
    1,
    "PlugPortTwice"
)]
#[case::plug_ports_share_a_wire(&plug("blk", "X1Y1/E1BEG0", "X1Y1/E1BEG0"), 1, "Taken { kind: Wire")]
#[case::plug_unmapped("set_pseudo_plug blk --port I:X1Y1/E1BEG0", 1, "PlugUnmapped")]
#[case::plug_arc_backwards(&format!("{} --timing O:I:1:2", plug("blk", "X1Y1/E1BEG0", "X1Y1/S1BEG0")), 1, "ArcDirection")]
#[case::plug_wire_taken(
    &format!("{}\n{}", plug("blk", "X1Y1/E1BEG0", "X1Y1/S1BEG0"), plug("blk2", "X1Y1/E1BEG0", "X1Y1/S1BEG1")),
    2,
    "Taken { kind: Wire"
)]
#[case::prohibits_plug_wire(
    &format!("{}\nprohibit_wire X1Y1/E1BEG0", plug("blk", "X1Y1/E1BEG0", "X1Y1/S1BEG0")),
    2,
    "Taken { kind: Wire"
)]
#[case::plug_on_prohibited_wire(
    &format!("prohibit_wire X1Y1/E1BEG0\n{}", plug("blk", "X1Y1/E1BEG0", "X1Y1/S1BEG0")),
    2,
    "Prohibited { kind: Wire"
)]
#[case::plug_already_placed(
    &format!("set_cell blk X1Y1/A\n{}", plug("blk", "X1Y1/E1BEG0", "X1Y1/S1BEG0")),
    2,
    "AlreadyConstrained"
)]
fn rejects_commands_the_design_cannot_take(
    #[case] text: &str,
    #[case] line: usize,
    #[case] fault: &str,
) {
    let mut ctx = fabulous_context();
    top_input(&mut ctx, "din");
    common::add_cell(&mut ctx, "other_pad", FABULOUS_IO);
    plug_cell(&mut ctx, "blk");
    plug_cell(&mut ctx, "blk2");
    match applied(&mut ctx, text) {
        Err(ApplyError::Command {
            line: got,
            fault: got_fault,
        }) => {
            let variant = format!("{got_fault:?}");
            assert_eq!(got, line, "{got_fault}");
            assert!(
                variant.starts_with(fault),
                "expected {fault}, got {variant}"
            );
        }
        other => panic!("expected a command fault, got {other:?}"),
    }
}

#[test]
fn rejects_a_chipdb_that_is_not_fabulous() {
    let mut ctx = common::make_example_context();
    assert!(matches!(
        applied(&mut ctx, "set_frequency clk 10"),
        Err(ApplyError::Uarch(_))
    ));
}

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The two-flop design under its fixture PCF plus `extra`, packed, placed and routed.
fn routed_two_flops(extra: &str) -> Context {
    routed("fabulous_two_flops", extra)
}

/// The `<design>.json` netlist under `<design>.pcf` plus `extra`, packed, placed and routed.
fn routed(design: &str, extra: &str) -> Context {
    let mut ctx = fabulous_context();
    let json = std::fs::read_to_string(fixture(&format!("{design}.json"))).expect("netlist");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parses");
    let pcf = std::fs::read_to_string(fixture(&format!("{design}.pcf"))).expect("PCF");
    applied(&mut ctx, &format!("{pcf}\n{extra}")).expect("applies");
    pack_default(&mut ctx).expect("pack");
    let mut options = FlowOptions::new(fixture("fabulous.bin"), "unused.json");
    options.timing_driven = false;
    place(&mut ctx, &options).expect("places");
    let nets = collect_routable_nets(&ctx);
    route(&mut ctx, &options, &nets).expect("routes");
    ctx
}

/// A node one routed net passes through, with the pip that enters it: neither a pin wire nor a source.
fn through_hop(ctx: &Context) -> (WireId, PipId) {
    let chipdb = ctx.chipdb();
    ctx.nets()
        .flat_map(|net| {
            let routes = net.wires();
            routes.iter().filter_map(move |(&wire, pm)| {
                let pip = pm.pip?;
                routes
                    .values()
                    .any(|next| next.pip.is_some_and(|out| chipdb.pip_src_wire(out) == wire))
                    .then_some((wire, pip))
            })
        })
        .next()
        .expect("a routed net with a hop")
}

fn bound_wires_and_pips(ctx: &Context) -> (Vec<WireId>, Vec<PipId>) {
    let wires = ctx
        .nets()
        .flat_map(|net| net.wires().keys().copied())
        .collect();
    let pips = ctx
        .nets()
        .flat_map(|net| net.wires().values().filter_map(|pm| pm.pip))
        .collect();
    (wires, pips)
}

#[rstest]
#[case::wire(Element::Wire)]
#[case::pip(Element::Pip)]
fn the_router_detours_around_a_prohibited_hop(#[case] kind: Element) {
    let (wire, pip) = through_hop(&routed_two_flops(""));
    let ctx = fabulous_context();
    let command = match kind {
        Element::Wire => format!("prohibit_wire {}", regex::escape(&wire_name(&ctx, wire))),
        Element::Pip => format!("prohibit_pip {}", regex::escape(&pip_name(&ctx, pip))),
        Element::Bel => unreachable!("BEL prohibition has its own test"),
    };
    let detoured = routed_two_flops(&command);
    validate_all_routed(&detoured).expect("valid routing");
    let (wires, pips) = bound_wires_and_pips(&detoured);
    assert!(
        !pips.contains(&pip),
        "{command} still routes through the pip"
    );
    if kind == Element::Wire {
        assert!(!wires.contains(&wire), "{command} still binds the wire");
    }
}

#[test]
fn validation_rejects_a_route_through_a_prohibited_wire() {
    let mut ctx = routed_two_flops("");
    let (wire, _) = through_hop(&ctx);
    ctx.prohibit_wire(wire);
    let error = validate_all_routed(&ctx)
        .expect_err("prohibited wire is bound")
        .to_string();
    assert!(error.contains("wires a PCF prohibits"), "{error}");
}

#[rstest]
#[case::sink("mid", "X1Y1/E1BEG0")]
#[case::source("plug_out", "X1Y1/S1BEG0")]
fn a_net_routes_to_its_region_plug_port_wire(#[case] net: &str, #[case] wire: &str) {
    let ctx = routed("fabulous_plug", "");
    validate_all_routed(&ctx).expect("valid routing");
    let node = ctx.chipdb().wire_by_name(wire).expect("plug wire exists");
    let net = ctx.design.net_by_name(ctx.id(net)).expect("net");
    assert!(
        ctx.net(net).wires().contains_key(&node),
        "{wire} is not in the route"
    );
}
