mod common;

use common::error_of_cell;
use rstest::rstest;

const MANIFEST: &str = "
    cells = \"cells.v\"
    luts = [{ area = 1, delays = [1] }, { area = 1, delays = [1, 1] }]
    narrow_arithmetic.sum = { variables = 1, with_constant = 2 }
    narrow_arithmetic.comparison = { variables = 1, with_constant = 2 }
    [descriptions.cell]
    minimum = { operand = 2, result = 4 }
";

const ONE_SHAPE: &str = "shapes = [{ area = 1, bel = \"CELL\" }]\n";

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
endmodule";

fn usable_manifest() -> String {
    format!("{MANIFEST}{ONE_SHAPE}")
}

/// Reads a cell with these files, and returns the error.
fn error_of(manifest: &str, cell: &str, map: &str) -> String {
    error_in("map-arithmetic", manifest, cell, map)
}

/// Runs the passes on a product with a technology of these files, and returns the error.
fn error_in(pipeline: &str, manifest: &str, cell: &str, map: &str) -> String {
    error_of_cell(manifest, cell, map, PRODUCT, pipeline)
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
#[case::syntax("held <= A * B", "held <= C", "sv-elab cannot read the description")]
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
#[case::parameter(
    "shapes = [{ area = 1, parameters = { DEPTH = 1 } }]",
    "The manifest lists shapes of `DEPTH`"
)]
#[case::no_shape("shapes = []", "The manifest lists no shape")]
#[case::uneven_shapes(
    "shapes = [{ area = 1 }, { area = 1, parameters = { START = 1 } }]",
    "The shapes in the manifest set different parameters"
)]
#[case::no_area("shapes = [{}]", "missing field `area`")]
#[case::negative_area("shapes = [{ area = -1 }]", "gives a shape the area -1")]
#[case::output(
    "shapes = [{ area = 1 }]
     chain = { output = \"Z\", input = \"A\", length = 2 }",
    "The chain names `Z`"
)]
#[case::input(
    "shapes = [{ area = 1 }]
     chain = { output = \"Y\", input = \"HOLD\", length = 2 }",
    "The chain names `HOLD`"
)]
#[case::unknown("speed = 1", "unknown field `speed`")]
fn a_faulty_entry_of_a_cell_is_an_error(#[case] entry: &str, #[case] expected: &str) {
    let error = error_of(&format!("{MANIFEST}{entry}"), CELL, MAP);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::unlisted(
    ONE_SHAPE,
    "`START`, `WIDTH` changes more than the start of registers, list its values"
)]
#[case::one(
    "shapes = [{ area = 1, bel = \"CELL\", parameters = { WIDTH = 8 } }]",
    "The cell is usable."
)]
#[case::two(
    "shapes = [
        { area = 1, bel = \"CELL\", parameters = { WIDTH = 8 } },
        { area = 2, bel = \"CELL\", parameters = { WIDTH = 9 } },
    ]",
    "The cell is usable."
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn the_manifest_lists_the_shapes_of_a_cell(#[case] entry: &str, #[case] expected: &str) {
    let with_width = |text: &str| {
        let text = text.replacen("START = 0", "START = 0, WIDTH = 8", 1);
        text.replacen("[7:0] A", "[WIDTH - 1:0] A", 1)
    };
    let error = error_of(
        &format!("{MANIFEST}{entry}"),
        &with_width(CELL),
        &with_width(MAP),
    );
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::minimum("minimum = { operand = 2, result = 4 }", "has no `minimum` for it")]
#[case::bel(", bel = \"CELL\"", "a shape in the manifest has no `bel`")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_cell_that_multiplies_needs_these_entries(#[case] entry: &str, #[case] expected: &str) {
    let manifest = usable_manifest().replace(entry, "");
    let error = error_of(&manifest, CELL, MAP);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::flip_flop(
    "#(parameter START = 0) (input RESET, ASYNC, CLK, EN, RST, D, output Q);
         reg s = START, a = START;
         always @(posedge CLK) if (RST) s <= RESET; else if (EN) s <= D;
         always @(posedge CLK or posedge RST) if (RST) a <= RESET; else if (EN) a <= D;
         assign Q = ASYNC ? a : s;",
    "#(parameter START = 0, RESET = 0, ASYNC = 0) (input CLK, EN, RST, D, output Q);",
    "describes no cell that multiplies"
)]
#[case::adder(
    "(input [3:0] A, B, input CI, output [3:0] Y, output CO); assign {CO, Y} = A + B + CI;",
    "(input [3:0] A, B, input CI, output [3:0] Y, output CO);",
    "describes no cell that multiplies"
)]
#[case::memory(
    "(input CLK, WE, input [4:0] WA, RA, input [1:0] WD, output [1:0] QA);
         reg [1:0] m [0:31];
         always @(posedge CLK) if (WE) m[WA] <= WD;
         assign QA = m[RA];",
    "(input CLK, WE, input [4:0] WA, RA, input [1:0] WD, output [1:0] QA);",
    "Output `QA` depends on the memory `m`"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_cell_without_a_product_is_an_error(
    #[case] cell: &str,
    #[case] map: &str,
    #[case] expected: &str,
) {
    let module = |text: &str| format!("module \\$cell {text} endmodule");
    let error = error_in("map-cells", &usable_manifest(), &module(cell), &module(map));
    assert!(error.contains(expected), "{error}");
}
