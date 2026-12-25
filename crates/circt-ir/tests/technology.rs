use std::fs;
use std::path::Path;

use circt_ir::{Technology, TechnologyError};
use rstest::rstest;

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
fn a_shipped_technology_loads(#[case] name: &str, #[case] lut_inputs: u32) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let technology = Technology::load(&root.join("technologies").join(name)).unwrap();
    assert_eq!(technology.lut_inputs(), lut_inputs);
}

#[rstest]
#[case::unknown_key("speed = 1", "", "unknown field `speed`")]
#[case::missing_file("maps.a.files = [\"other.v\"]", "", "cannot read")]
#[case::register_pattern("registers.\"$_JK_?_\" = \"0\"", "", "`$_JK_?_` matches no flip-flop")]
#[case::initial_value(
    "registers.\"$_DFF_P_\" = \"x\"",
    "",
    "`x` is not a set of initial values"
)]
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
#[case::include("maps.a.files = [\"map.v\"]", "`include \"b.v\"", "cannot include")]
fn a_faulty_technology_is_an_error(#[case] entry: &str, #[case] map: &str, #[case] expected: &str) {
    let manifest = format!("cells = \"cells.v\"\nlut_inputs = 4\n{entry}");
    let error = load(&manifest, map).unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}
