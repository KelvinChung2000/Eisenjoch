mod common;

use std::fs;
use std::path::Path;

use common::{lut_entry, LUT4};
use eisenjoch_synth::{Technology, TechnologyError, MAPPING_PIPELINE};
use rstest::rstest;

const FILES: &str = "black_boxes = \"cells.v\"\ntiming = \"timing.sdf\"";

const BLACK_BOXES: &str = "(* blackbox *) module BUF #(parameter DEPTH = 0, MODE = \"FAST\") (output O, input I); endmodule";
const NO_DELAYS: &str = "(DELAYFILE (TIMESCALE 1ps))";

fn load(
    manifest: &str,
    black_boxes: &str,
    map: &str,
    delays: &str,
) -> Result<Technology, TechnologyError> {
    let directory = tempfile::tempdir().expect("the temporary directory is writable");
    let write = |name: &str, text: &str| {
        fs::write(directory.path().join(name), text).expect("the temporary directory is writable");
    };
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
    let technology = Technology::load(&root.join("../../technologies").join(name)).unwrap();
    assert_eq!(technology.luts().max_inputs(), lut_inputs);
}

#[rstest]
#[case::unknown_key("speed = 1", "", "unknown field `speed`")]
#[case::missing_file("maps.a.files = [\"other.v\"]", "", "cannot read")]
#[case::one_pad(
    "cells.input_pad = { function = \"pad.v\", map = \"map.v\" }",
    "",
    "only one of the cells `[cells.input_pad]` and `[cells.output_pad]`"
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
#[case::devices("devices.a = { LC = 1 }", "", "unknown field `devices`")]
#[case::include("maps.a.files = [\"map.v\"]", "`include \"b.v\"", "cannot include")]
fn a_faulty_technology_is_an_error(#[case] entry: &str, #[case] map: &str, #[case] expected: &str) {
    let manifest = format!("{FILES}\n{entry}\n{}", lut_entry());
    let black_boxes = format!("{BLACK_BOXES}\n{LUT4}");
    let error = load(&manifest, &black_boxes, map, NO_DELAYS)
        .unwrap_err()
        .to_string();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::no_delays("black_boxes = \"cells.v\"", "missing field `timing`")]
#[case::missing_delays("black_boxes = \"cells.v\"\ntiming = \"other.sdf\"", "cannot read")]
fn a_technology_has_delays(#[case] files: &str, #[case] expected: &str) {
    let manifest = format!("{files}\n{}", lut_entry());
    let error = load(&manifest, LUT4, "", NO_DELAYS)
        .unwrap_err()
        .to_string();
    assert!(error.contains(expected), "{error}");
}

#[test]
fn a_technology_without_luts_is_an_error() {
    let error = load(FILES, LUT4, "", NO_DELAYS).unwrap_err().to_string();
    assert!(error.contains("Add `[cells.lut]`"), "{error}");
}

#[rstest]
#[case::port("input A, output O")]
#[case::additional_port("input I, OE, output O")]
#[case::parameter("input I, output O, parameter DRIVE = 0")]
fn a_pad_with_another_interface_is_an_error(#[case] header: &str) {
    let map = match header.split_once(", parameter ") {
        Some((ports, parameter)) => {
            format!("module \\$input_pad #(parameter {parameter}) ({ports}); endmodule")
        }
        None => format!("module \\$input_pad ({header}); endmodule"),
    };
    let pad = "{ function = \"map.v\", map = \"map.v\" }";
    let manifest = format!(
        "{FILES}\ncells.input_pad = {pad}\ncells.output_pad = {pad}\n{}",
        lut_entry()
    );
    let error = load(&manifest, LUT4, &map, NO_DELAYS)
        .unwrap_err()
        .to_string();
    let expected = "Declare it as `module \\$input_pad (input I, output O)`";
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::none("", 0)]
#[case::two(
    "(* blackbox, bel = \"B\", net_delay = 1 *) module BUF (input I); endmodule",
    2
)]
fn one_cell_has_the_net_delay(#[case] black_box: &str, #[case] count: usize) {
    let black_boxes = match count {
        0 => BLACK_BOXES.to_owned(),
        _ => format!("{LUT4}\n{black_box}"),
    };
    let manifest = format!("{FILES}\n{}", lut_entry());
    let error = load(&manifest, &black_boxes, "", NO_DELAYS)
        .unwrap_err()
        .to_string();
    let expected = format!("`net_delay` on {count} cells");
    assert!(error.contains(&expected), "{error}");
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
#[case::dedicated(
    "blackbox",
    "dedicated = 1",
    "Give it no value, because it only marks the port"
)]
#[case::no_lut_inputs("blackbox", "lut_inputs = 0", "Give it a number of inputs, 1 or more")]
#[case::bels_alone("blackbox, bels = 2", "", "has the attribute `bels` and no `bel`")]
#[case::net_delay(
    "blackbox, bel = \"B\", net_delay = 1.5",
    "",
    "Give it a delay in whole ps, 0 or more"
)]
#[case::net_delay_alone(
    "blackbox, net_delay = 1",
    "",
    "has the attribute `net_delay` and no `bel`"
)]
#[case::cover_net_delay_alone(
    "blackbox, bel = \"B\", cover_net_delay = 1",
    "",
    "has the attribute `cover_net_delay` and no `net_delay`"
)]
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
    let manifest = format!("{FILES}\n{}", lut_entry());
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
    let manifest = format!("{FILES}\n{}", lut_entry());
    let black_boxes = format!("{BLACK_BOXES}\n{LUT4}");
    let error = load(&manifest, &black_boxes, "", delays)
        .expect_err("the delay file has a fault")
        .to_string();
    for expected in expected.iter().chain(&["timing.sdf"]) {
        assert!(error.contains(expected), "{error}");
    }
}

#[rstest]
#[case::with_a_bel_map("xc7", "techmap{map=bels},canonicalize")]
#[case::cells_are_bels("fabulous", MAPPING_PIPELINE)]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn the_bel_map_is_the_last_step_to_a_placeable_netlist(#[case] name: &str, #[case] end: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let technology = Technology::load(&root.join("../../technologies").join(name)).unwrap();
    let pipeline = technology.placeable_pipeline();
    assert!(pipeline.starts_with(MAPPING_PIPELINE));
    assert!(pipeline.ends_with(end), "{pipeline}");
}
