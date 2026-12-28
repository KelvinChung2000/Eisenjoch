mod common;

use common::{error_of_cell, CellFiles};
use rstest::rstest;

const MANIFEST: &str = "
    black_boxes = \"cells.v\"
    luts = [{ area = 1, delays = [1] }, { area = 1, delays = [1, 1] }]
    narrow_arithmetic.sum = { variables = 1, with_constant = 2 }
    narrow_arithmetic.comparison = { variables = 1, with_constant = 2 }
    [cells.cell]
    function = \"cells/cell.v\"
    map = \"cells/cell_map.v\"
";

const BLACK_BOXES: &str =
    "(* blackbox, area = 1, bel = \"CELL\" *) module CELL (input A, output Y); endmodule";

const MINIMUM: &str = "minimum = { operand = 2, result = 4 }\n";

const PRODUCT: &str = "hw.module @product(in %a : i8, in %b : i8, out y : i8) {
    %0 = comb.mul %a, %b : i8
    hw.output %0 : i8
}";

const CELL: &str = "module \\$cell #(parameter START = 0) (
    input HOLD, input CLK, EN, RST, input [7:0] A, B, output [15:0] Y
);
    reg [15:0] held = START;
    always @(posedge CLK) if (RST) held <= 0; else if (EN) held <= A * B;
    assign Y = HOLD ? held : A * B;
endmodule";

const MAP: &str = "module \\$cell #(parameter START = 0, HOLD = 0) (
    input CLK, EN, RST, input [7:0] A, B, output [15:0] Y
);
    CELL _TECHMAP_REPLACE_ (.A(CLK), .Y(Y[0]));
endmodule";

fn usable_manifest() -> String {
    format!("{MANIFEST}{MINIMUM}")
}

/// Reads a cell with these files, and returns the error.
fn error_of(manifest: &str, cell: &str, map: &str) -> String {
    error_in("map-arithmetic", manifest, cell, map)
}

/// Runs the passes on a product with a technology of these files, and returns the error.
fn error_in(pipeline: &str, manifest: &str, cell: &str, map: &str) -> String {
    let files = CellFiles {
        manifest,
        black_boxes: BLACK_BOXES,
        function: cell,
        map,
    };
    error_of_cell(files, PRODUCT, pipeline)
}

#[rstest]
#[case::usable("", "", "The cell is usable.")]
#[case::module(
    "module \\$cell",
    "module other",
    "cell.v: The file defines no module `$cell`"
)]
#[case::unknown_port(
    "input HOLD",
    "input HOLD, KEEP",
    "cell.v: Port `KEEP` is neither a port"
)]
#[case::unknown_parameter(
    "START = 0",
    "START = 0, DEPTH = 1",
    "Parameter `DEPTH` is not a parameter"
)]
#[case::wide_option("input HOLD", "input [15:0] HOLD", "Option `HOLD` has 16 bits")]
#[case::option_as_data("held : A * B", "held : A * B + HOLD", "Option `HOLD` drives a `")]
#[case::operation(
    "held <= A * B",
    "held <= A / B",
    "Output `Y` depends on a `comb.divu`"
)]
#[case::enable(
    "if (EN)",
    "if (A > B)",
    "The enable of register `held` is not a bit of one port"
)]
#[case::roles(
    "held <= A * B",
    "held <= A * B + EN",
    "Port `EN` drives registers in two ways"
)]
#[case::reset_value(
    "(posedge CLK) if (RST) held <= 0",
    "(posedge CLK or posedge RST) if (RST) held <= A",
    "Register `held` resets to a value that is not constant"
)]
#[case::hidden_shape(
    "HOLD ? held",
    "HOLD && START == 0 ? held",
    "Parameter `START` changes more than"
)]
#[case::syntax("held <= A * B", "held <= C", "the cells do not elaborate")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_faulty_description_is_an_error(#[case] old: &str, #[case] new: &str, #[case] expected: &str) {
    let error = error_of(&usable_manifest(), &CELL.replacen(old, new, 1), MAP);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::input(
    "input CLK",
    "input KEEP, CLK",
    "has `KEEP`, which the description lacks"
)]
#[case::parameter(
    "HOLD = 0",
    "HOLD = 0, KEEP = 0",
    "has `KEEP`, which the description lacks"
)]
fn a_faulty_map_of_a_cell_is_an_error(
    #[case] old: &str,
    #[case] new: &str,
    #[case] expected: &str,
) {
    let error = error_of(&usable_manifest(), CELL, &MAP.replacen(old, new, 1));
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::parameter("shapes = [{ DEPTH = 1 }]", "The manifest lists shapes of `DEPTH`")]
#[case::no_shape("shapes = []", "The manifest lists no shape")]
#[case::uneven_shapes(
    "shapes = [{}, { START = 1 }]",
    "The shapes in the manifest set different parameters"
)]
#[case::area("area = 1", "unknown field `area`")]
#[case::same_file_with_other_defines(
    "defines = { A = \"1\" }
     [cells.other]
     function = \"cells/cell.v\"
     map = \"cells/cell_map.v\"",
    "cell.v\" with different `defines`"
)]
fn a_faulty_entry_of_a_cell_is_an_error(#[case] entry: &str, #[case] expected: &str) {
    let with_other = |text: &str| format!("{text}\n{}", text.replace("$cell", "$other"));
    let manifest = format!("{MANIFEST}{MINIMUM}{entry}");
    let error = error_of(&manifest, &with_other(CELL), &with_other(MAP));
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::function("function = \"cells/cell.v\"", "missing field `function`")]
#[case::map("map = \"cells/cell_map.v\"", "missing field `map`")]
fn a_cell_names_its_files(#[case] entry: &str, #[case] expected: &str) {
    let error = error_of(&usable_manifest().replace(entry, ""), CELL, MAP);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::module(
    "module",
    "(* area = 1 *) module",
    "Module `$cell` has the attribute `area`"
)]
#[case::port(
    "input CLK",
    "(* clkbuf_sink *) input CLK",
    "Port `CLK` of module `$cell` has the attribute `clkbuf_sink`"
)]
#[case::pin(
    "input CLK",
    "(* chain_in = \"CIN\" *) input CLK",
    "Give it no value, because the cell file names the pin"
)]
#[case::one_end(
    "output",
    "(* chain_out *) output",
    "marks 0 ports with `chain_in` and 1 with `chain_out`"
)]
#[case::option(
    "input HOLD, input CLK",
    "(* chain_in *) input HOLD, (* chain_out *) input CLK",
    "Chain port `HOLD` is no port of the module with the same name"
)]
fn a_faulty_attribute_of_a_description_is_an_error(
    #[case] old: &str,
    #[case] new: &str,
    #[case] expected: &str,
) {
    let error = error_of(&usable_manifest(), &CELL.replacen(old, new, 1), MAP);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::known("(* force_downto *) input CLK", "The cell is usable.")]
#[case::unknown(
    "(* chain_in *) input CLK",
    "Port `CLK` of module `$cell` has the attribute `chain_in`"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_map_file_knows_other_attributes(#[case] port: &str, #[case] expected: &str) {
    let map = MAP.replacen("input CLK", port, 1);
    let error = error_of(&usable_manifest(), CELL, &map);
    assert!(error.contains(expected), "{error}");
}

const CHAIN_CELLS: &str = "
    (* blackbox, area = 1 *) module LOGIC (input A, output Y); endmodule
    (* blackbox, area = 1, bel = \"LC\" *) module CARRY (
        (* chain_in = \"CI\" *) input A, (* chain_out = \"CO\" *) output Y); endmodule
    (* blackbox, area = 1, bel = \"LC\" *) module OTHER_CARRY (
        (* chain_in = \"C\" *) input A, (* chain_out = \"CO\" *) output Y); endmodule";

/// The map file passes the carry of a place on through these cells.
#[rstest]
#[case::usable("CARRY a (.A(CI), .Y(CO));", "The cell is usable.")]
#[case::no_real_cell(
    "assign CO = CI;",
    "instantiates no cell of the cell file for the shape `KIND = 0`"
)]
#[case::generic_cell(
    "\\$_NOT_ a (.A(CI), .Y(CO));",
    "instantiates no cell of the cell file for the shape `KIND = 0`"
)]
#[case::no_pins(
    "LOGIC a (.A(CI), .Y(CO));",
    "does not connect the chain ports `CI` and `CO` to pins of one cell"
)]
#[case::two_cells(
    "wire c; CARRY a (.A(CI), .Y(c)); CARRY b (.A(c), .Y(CO));",
    "does not connect the chain ports `CI` and `CO` to pins of one cell"
)]
#[case::other_pins(
    "if (KIND) OTHER_CARRY a (.A(CI), .Y(CO)); else CARRY a (.A(CI), .Y(CO));",
    "connects the chain ports to other BEL pins in some shapes"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_map_file_connects_a_chain_to_one_cell(#[case] map: &str, #[case] expected: &str) {
    let files = CellFiles {
        manifest: &format!("{MANIFEST}shapes = [{{ KIND = 0 }}, {{ KIND = 1 }}]"),
        black_boxes: CHAIN_CELLS,
        function: "module \\$cell #(parameter KIND = 0) (
                input A, B, (* chain_in *) input CI, output Y, (* chain_out *) output CO);
            assign {CO, Y} = A + B + CI;
        endmodule",
        map: &format!(
            "module \\$cell #(parameter KIND = 0) (input A, B, CI, output Y, CO); {map} endmodule"
        ),
    };
    let sum = "hw.module @sum(in %a : i1, out y : i1) { hw.output %a : i1 }";
    let error = error_of_cell(files, sum, "map-cells");
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::unlisted(
    "",
    "`START`, `WIDTH` changes more than the start of registers, list its values"
)]
#[case::one("shapes = [{ WIDTH = 8 }]", "The cell is usable.")]
#[case::two("shapes = [{ WIDTH = 8 }, { WIDTH = 9 }]", "The cell is usable.")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn the_manifest_lists_the_shapes_of_a_cell(#[case] entry: &str, #[case] expected: &str) {
    let with_width = |text: &str| {
        let text = text.replacen("START = 0", "START = 0, WIDTH = 8", 1);
        text.replacen("[7:0] A", "[WIDTH - 1:0] A", 1)
    };
    let error = error_of(
        &format!("{MANIFEST}{MINIMUM}{entry}"),
        &with_width(CELL),
        &with_width(MAP),
    );
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::minimum("minimum = { operand = 2, result = 4 }", "has no `minimum` for it")]
#[case::bel(", bel = \"CELL\"", "builds the cell from cells without a `bel`")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_cell_that_multiplies_needs_these_entries(#[case] entry: &str, #[case] expected: &str) {
    let files = CellFiles {
        manifest: &usable_manifest().replace(entry, ""),
        black_boxes: &BLACK_BOXES.replace(entry, ""),
        function: CELL,
        map: MAP,
    };
    let error = error_of_cell(files, PRODUCT, "map-arithmetic");
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::flip_flop(
    "#(parameter START = 0) (input RESET, ASYNC, CLK, EN, RST, D, output Q);
         reg s = START, a = START;
         always @(posedge CLK) if (RST) s <= RESET; else if (EN) s <= D;
         always @(posedge CLK or posedge RST) if (RST) a <= RESET; else if (EN) a <= D;
         assign Q = ASYNC ? a : s;",
    "#(parameter START = 0, RESET = 0, ASYNC = 0) (input CLK, EN, RST, D, output Q);"
)]
#[case::adder(
    "(input [3:0] A, B, input CI, output [3:0] Y, output CO); assign {CO, Y} = A + B + CI;",
    "(input [3:0] A, B, input CI, output [3:0] Y, output CO);"
)]
#[case::memory(
    "(input CLK, WE, input [4:0] WA, RA, input [1:0] WD, output [1:0] QA);
         reg [1:0] m [0:31];
         always @(posedge CLK) if (WE) m[WA] <= WD;
         assign QA = m[RA];",
    "(input CLK, WE, input [4:0] WA, RA, input [1:0] WD, output [1:0] QA);"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_product_needs_a_cell_that_multiplies(#[case] cell: &str, #[case] map: &str) {
    let cell = format!("module \\$cell {cell} endmodule");
    let map = format!("module \\$cell {map} CELL _TECHMAP_REPLACE_ (); endmodule");
    let error = error_in("map-cells", MANIFEST, &cell, &map);
    assert!(
        error.contains("describes no cell that multiplies"),
        "{error}"
    );
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_cell_of_logic_has_no_minimum() {
    let ports = "module \\$cell (input A, B, output Y);";
    let cell = format!("{ports} assign Y = A + B; endmodule");
    let map = format!("{ports} CELL _TECHMAP_REPLACE_ (.A(A), .Y(Y)); endmodule");
    let error = error_of(&usable_manifest(), &cell, &map);
    assert!(error.contains("has a `minimum` for it"), "{error}");
}
