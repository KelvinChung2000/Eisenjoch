use std::fs;
use std::path::Path;

use circt_ir::{Technology, TechnologyError};
use rstest::rstest;

const LUTS: &str = "[{ area = 1, delays = [1] }, { area = 1, delays = [1, 1] }]";
const ARITHMETIC: &str = "
    narrow_arithmetic.sum = { variables = 1, with_constant = 2 }
    narrow_arithmetic.comparison = { variables = 1, with_constant = 2 }";

fn load(manifest: &str, map: &str) -> Result<Technology, TechnologyError> {
    let directory = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| fs::write(directory.path().join(name), text).unwrap();
    write("technology.toml", manifest);
    write("map.v", map);
    write(
        "cells.v",
        "(* blackbox *) module BUF (output O, input I); endmodule",
    );
    Technology::load(directory.path())
}

#[rstest]
#[case::xc7("xc7", 6)]
#[case::fabulous("fabulous", 4)]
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
#[case::pin(
    "timing = { net = 1, cells.BUF = { source = \"\", paths.\"I[a]\".O = [1] } }",
    "",
    "`I[a]` is not a pin"
)]
#[case::timed_cell(
    "timing = { net = 1, cells.BUFX = { source = \"\" } }",
    "",
    "does not declare `BUFX`"
)]
#[case::timed_input(
    "timing = { net = 1, cells.BUF = { source = \"\", setup.D = 1 } }",
    "",
    "`BUF` has no port `D`"
)]
#[case::timed_output(
    "timing = { net = 1, cells.BUF = { source = \"\", paths.I.Q = [1] } }",
    "",
    "`BUF` has no port `Q`"
)]
#[case::timed_pattern(
    "timing = { net = 1, cells.BUF = { source = \"\", paths.\"?\".\"Q*\" = [1] } }",
    "",
    "`BUF` has no port `Q*`"
)]
#[case::timed_parameter(
    "timing = { net = 1, cells.BUF = { source = \"\", cases = [{ when = { DEPTH = [1] } }] } }",
    "",
    "`BUF` has no parameter `DEPTH`"
)]
#[case::delays_without_source(
    "timing = { net = 1, cells.BUF = { paths.I.O = [1] } }",
    "",
    "missing field `source`"
)]
#[case::unknown_bel(
    "lut_sites = { bel = \"LC\", bels_for_each_site = 1 }\ndevices.a = { LC = 1, DSP = 1 }",
    "",
    "Device `a` has a number for BEL `DSP`"
)]
#[case::uncounted_bel(
    "lut_sites = { bel = \"LC\", bels_for_each_site = 1 }\ndevices.a = {}",
    "",
    "Device `a` has no number for BEL `LC`"
)]
#[case::include("maps.a.files = [\"map.v\"]", "`include \"b.v\"", "cannot include")]
fn a_faulty_technology_is_an_error(#[case] entry: &str, #[case] map: &str, #[case] expected: &str) {
    let manifest = format!("black_boxes = \"cells.v\"\nluts = {LUTS}\n{ARITHMETIC}\n{entry}");
    let error = load(&manifest, map).unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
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
    let error = load(&manifest, "").unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}
