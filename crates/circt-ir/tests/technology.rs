use std::fs;
use std::path::Path;

use circt_ir::{Technology, TechnologyError};
use rstest::rstest;

const LUTS: &str = "[{ area = 1, delays = [1] }, { area = 1, delays = [1, 1] }]";
const ARITHMETIC: &str = "
    narrow_arithmetic.sum = { variables = 1, with_constant = 2 }
    narrow_arithmetic.comparison = { variables = 1, with_constant = 2 }";

const BLACK_BOXES: &str = "(* blackbox *) module BUF #(parameter DEPTH = 0, MODE = \"FAST\") (output O, input I); endmodule";
const NO_DELAYS: &str = "(DELAYFILE (TIMESCALE 1ps))";

fn load(
    manifest: &str,
    black_boxes: &str,
    map: &str,
    delays: &str,
) -> Result<Technology, TechnologyError> {
    let directory = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(directory.path().join(name), text).unwrap();
    write("technology.toml", manifest);
    write("map.v", map);
    write("cells.v", black_boxes);
    write("timing.sdf", delays);
    Technology::load(directory.path())
}

#[rstest]
#[case::xc7("xc7", 6)]
#[case::fabulous("fabulous", 4)]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn a_shipped_technology_loads(#[case] name: &str, #[case] lut_inputs: usize) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let technology = Technology::load(&root.join("technologies").join(name)).unwrap();
    assert_eq!(technology.luts().max_inputs(), lut_inputs);
}

#[rstest]
#[case::unknown_key("speed = 1", "", "unknown field `speed`")]
#[case::missing_file("maps.a.files = [\"other.v\"]", "", "cannot read")]
#[case::buffer_cell(
    "clock_buffer = { cell = \"BUFX\", input = \"I\", output = \"O\" }",
    "",
    "does not declare `BUFX`"
)]
#[case::buffer_port(
    "clock_buffer = { cell = \"BUF\", input = \"A\", output = \"O\" }",
    "",
    "`BUF` has no port `A`"
)]
#[case::special_name(
    "maps.a.files = [\"map.v\"]",
    "module \\$x (input A); wire [31:0] _TECHMAP_DO_ = \"proc\"; endmodule",
    "uses `_TECHMAP_DO_`"
)]
#[case::special_attribute(
    "maps.a.files = [\"map.v\"]",
    "(* techmap_simplemap *) module \\$x (input A); endmodule",
    "uses `techmap_simplemap`"
)]
#[case::open_condition(
    "maps.a.files = [\"map.v\"]",
    "\n`ifdef A",
    "map.v:2: An `ifdef has no"
)]
#[case::timing_without_routing(
    "timing = \"timing.sdf\"",
    "",
    "only one of `timing` and `[routing]`"
)]
#[case::routing_without_timing("routing.net = 1", "", "only one of `timing` and `[routing]`")]
#[case::missing_net(
    "timing = \"timing.sdf\"\nrouting.dedicated = {}",
    "",
    "missing field `net`"
)]
#[case::missing_delays("timing = \"other.sdf\"\nrouting.net = 1", "", "cannot read")]
#[case::dedicated_cell(
    "timing = \"timing.sdf\"\nrouting = { net = 1, dedicated = { BUFX = [\"I\"] } }",
    "",
    "does not declare `BUFX`"
)]
#[case::dedicated_port(
    "timing = \"timing.sdf\"\nrouting = { net = 1, dedicated = { BUF = [\"A\"] } }",
    "",
    "`BUF` has no port `A`"
)]
#[case::devices("devices.a = { LC = 1 }", "", "unknown field `devices`")]
#[case::include("maps.a.files = [\"map.v\"]", "`include \"b.v\"", "cannot include")]
fn a_faulty_technology_is_an_error(#[case] entry: &str, #[case] map: &str, #[case] expected: &str) {
    let manifest = format!("black_boxes = \"cells.v\"\nluts = {LUTS}\n{ARITHMETIC}\n{entry}");
    let error = load(&manifest, BLACK_BOXES, map, NO_DELAYS)
        .unwrap_err()
        .to_string();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::misspelt(
    "blackbox, aera = 4",
    "",
    "cells.v:1: Module `BUF` has the attribute `aera`"
)]
#[case::of_a_port(
    "blackbox, chain_in = \"I\"",
    "",
    "Module `BUF` has the attribute `chain_in`"
)]
#[case::of_a_module(
    "blackbox",
    "area = 1",
    "Port `I` of module `BUF` has the attribute `area`"
)]
#[case::area(
    "blackbox, area = \"4\"",
    "",
    "Give it a number of LUT areas, 0 or more"
)]
#[case::negative_area("blackbox, area = -1", "", "Give it a number of LUT areas, 0 or more")]
#[case::area_without_value("blackbox, area", "", "Give it a number of LUT areas, 0 or more")]
#[case::bel(
    "blackbox, bel = 1",
    "",
    "Give it the type of a BEL in quotation marks"
)]
#[case::no_bels(
    "blackbox, bel = \"B\", bels = 0",
    "",
    "Give it a number of BELs, 1 or more"
)]
#[case::chain(
    "blackbox, bel = \"B\"",
    "chain_in",
    "Give it the name of a pin of the BEL"
)]
#[case::bels_alone("blackbox, bels = 2", "", "has the attribute `bels` and no `bel`")]
#[case::chain_alone(
    "blackbox",
    "chain_in = \"I\"",
    "has the attribute `chain_in` and no `bel`"
)]
#[case::lut_pin_alone(
    "blackbox, lut_pin = \"WE\"",
    "",
    "has the attribute `lut_pin` and no `area`"
)]
fn a_faulty_attribute_of_a_cell_is_an_error(
    #[case] of_cell: &str,
    #[case] of_input: &str,
    #[case] expected: &str,
) {
    let of_input = match of_input {
        "" => String::new(),
        attribute => format!("(* {attribute} *)"),
    };
    let cells = format!("(* {of_cell} *) module BUF (output O, {of_input} input I); endmodule");
    let manifest = format!("black_boxes = \"cells.v\"\nluts = {LUTS}\n{ARITHMETIC}");
    let error = load(&manifest, &cells, "", NO_DELAYS)
        .unwrap_err()
        .to_string();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::cell("BUFX", "", "The cell file does not declare the cell")]
#[case::input("BUF", "(DELAY (ABSOLUTE (IOPATH A O (1))))", "no port `A`")]
#[case::output("BUF", "(DELAY (ABSOLUTE (IOPATH I Q (1))))", "no port `Q`")]
#[case::clock("BUF", "(TIMINGCHECK (SETUP I (posedge C) (1)))", "no port `C`")]
#[case::pin("BUF", "(DELAY (ABSOLUTE (IOPATH I[a] O (1))))", "`I[a]` is not a pin")]
#[case::setup_of_a_bit(
    "BUF",
    "(TIMINGCHECK (SETUP I[0] (posedge I) (1)))",
    "The setup time of `I[0]` belongs to one bit"
)]
#[case::missing_delay(
    "BUF",
    "(DELAY (ABSOLUTE (IOPATH I O ())))",
    "`ABSOLUTE IOPATH I O` has no single delay"
)]
#[case::missing_setup("BUF", "(TIMINGCHECK (SETUP I (posedge I) ()))", "has no single delay")]
#[case::rise_and_fall(
    "BUF",
    "(DELAY (ABSOLUTE (IOPATH I O (1) (2))))",
    "has no single delay"
)]
#[case::corners(
    "BUF",
    "(DELAY (ABSOLUTE (IOPATH I O (1:2:3))))",
    "has no single delay"
)]
#[case::fraction("BUF", "(DELAY (ABSOLUTE (IOPATH I O (1.5))))", "has no single delay")]
#[case::negative("BUF", "(DELAY (ABSOLUTE (IOPATH I O (-1))))", "has no single delay")]
#[case::increment("BUF", "(DELAY (INCREMENT (IOPATH I O (1))))", "is not supported")]
#[case::else_condition(
    "BUF",
    "(DELAY (ABSOLUTE (CONDELSE (IOPATH I O (1)))))",
    "is not supported"
)]
#[case::hold("BUF", "(TIMINGCHECK (HOLD I (posedge I) (1)))", "is not supported")]
#[case::parameter(
    "BUF",
    "(DELAY (ABSOLUTE (COND WIDTH == 1 (IOPATH I O (1)))))",
    "no parameter `WIDTH`, which the condition `WIDTH == 1` names"
)]
#[case::two_parameters(
    "BUF",
    "(DELAY (ABSOLUTE (COND DEPTH == MODE (IOPATH I O (1)))))",
    "`DEPTH == MODE` compares with the parameter `MODE`"
)]
#[case::other_operator(
    "BUF",
    "(DELAY (ABSOLUTE (COND DEPTH > 1 (IOPATH I O (1)))))",
    "The condition `DEPTH > 1` is not supported"
)]
#[case::condition_of_a_setup(
    "BUF",
    "(TIMINGCHECK (SETUP (COND !DEPTH I) (posedge I) (1)))",
    "is not supported"
)]
fn a_faulty_delay_is_an_error(#[case] cell: &str, #[case] entries: &str, #[case] expected: &str) {
    let delays =
        format!("(DELAYFILE (TIMESCALE 1ps) (CELL (CELLTYPE \"{cell}\") (INSTANCE *) {entries}))");
    assert_faulty_delays(&delays, &[&format!("cell `{cell}`"), expected]);
}

#[rstest]
#[case::syntax("(DELAYFILE (CELL))", "is not an SDF file")]
#[case::time_unit("(DELAYFILE)", "has no time unit")]
#[case::instance(
    "(DELAYFILE (TIMESCALE 1ps) (CELL (CELLTYPE \"BUF\") (INSTANCE a)))",
    "belong to the instance `a`"
)]
fn a_faulty_delay_file_is_an_error(#[case] delays: &str, #[case] expected: &str) {
    assert_faulty_delays(delays, &[expected]);
}

fn assert_faulty_delays(delays: &str, expected: &[&str]) {
    let manifest = format!(
        "black_boxes = \"cells.v\"\ntiming = \"timing.sdf\"\nluts = {LUTS}\n{ARITHMETIC}\nrouting.net = 1"
    );
    let error = load(&manifest, BLACK_BOXES, "", delays)
        .unwrap_err()
        .to_string();
    for expected in expected.iter().chain(&["timing.sdf"]) {
        assert!(error.contains(expected), "{error}");
    }
}

#[rstest]
#[case::none(&[], "has LUTs of 0 sizes")]
#[case::only_inverters(&[(1, 10)], "has LUTs of 1 sizes")]
#[case::too_many_sizes(&[(1, 10); 9], "has LUTs of 9 sizes")]
#[case::free(&[(0, 10); 4], "LUT with 1 inputs has no area")]
#[case::larger_is_cheaper(&[(1, 10), (2, 10), (1, 10)], "LUT with 3 inputs is smaller or faster")]
#[case::larger_is_faster(&[(1, 10), (1, 5)], "LUT with 2 inputs is smaller or faster")]
fn a_lut_library_without_sense_is_an_error(#[case] costs: &[(u32, u32)], #[case] expected: &str) {
    let entry = |(inputs, (area, delay)): (usize, &(u32, u32))| {
        let delays = vec![delay; inputs];
        format!("{{ area = {area}, delays = {delays:?} }}")
    };
    let luts: Vec<_> = (1..).zip(costs).map(entry).collect();
    assert_faulty_luts(&luts.join(", "), expected);
}

#[rstest]
#[case::too_few("[10]", "LUT with 2 inputs has 1 delays")]
#[case::fast_input_first("[10, 20]", "input of the LUT with 2 inputs is slower")]
fn the_delays_of_a_lut_follow_its_inputs(#[case] delays: &str, #[case] expected: &str) {
    let luts = format!("{{ area = 1, delays = [10] }}, {{ area = 1, delays = {delays} }}");
    assert_faulty_luts(&luts, expected);
}

fn assert_faulty_luts(luts: &str, expected: &str) {
    let manifest = format!("black_boxes = \"cells.v\"\nluts = [{luts}]\n{ARITHMETIC}");
    let error = load(&manifest, BLACK_BOXES, "", NO_DELAYS)
        .unwrap_err()
        .to_string();
    assert!(error.contains(expected), "{error}");
}
