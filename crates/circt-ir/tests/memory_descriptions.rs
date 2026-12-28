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

const BLACK_BOXES: &str = "(* blackbox, area = 1 *) module CELL (input A, output Y); endmodule";

const MEMORY: &str =
    "hw.module @memory(in %clk : !seq.clock, in %a : i4, in %d : i8, in %we : i1, out q : i8) {
    %m = seq.firmem 0, 1, old, port_order : <16 x 8>
    %0 = seq.firmem.read_port %m[%a], clock %clk : <16 x 8>
    seq.firmem.write_port %m[%a] = %d, clock %clk enable %we : <16 x 8>
    hw.output %0 : i8
}";

const CELL: &str = "module \\$cell #(parameter START = 0) (
    input OLD, input [7:0] UNKNOWN,
    input CLK, EN, RST, WE, input [3:0] ADDR, input [7:0] WD, output reg [7:0] RD
);
    reg [7:0] words [0:15], late;
    initial RD = START;
    always @(posedge CLK) if (EN) begin
        if (WE) words[ADDR] <= WD;
        if (RST) RD <= 0;
        else RD <= WE && !OLD ? UNKNOWN : words[ADDR];
    end
endmodule";

const MAP: &str = "module \\$cell #(parameter START = 0, OLD = 0) (
    input CLK, EN, RST, WE, input [3:0] ADDR, input [7:0] WD, output [7:0] RD
);
    CELL _TECHMAP_REPLACE_ (.A(CLK), .Y(RD[0]));
endmodule";

/// Maps a memory to a cell with these files, and returns the error.
fn error_of(manifest: &str, cell: &str, map: &str) -> String {
    let files = CellFiles {
        manifest,
        black_boxes: BLACK_BOXES,
        function: cell,
        map,
    };
    error_of_cell(files, MEMORY, "map-memories")
}

#[rstest]
#[case::usable("", "", "The cell is usable.")]
#[case::no_memory("if (WE) words[ADDR] <= WD;", "", "holds one array of words")]
#[case::contents(
    "initial RD",
    "initial words[0] = 1; initial RD",
    "without `initial` contents"
)]
#[case::depth("words [0:15]", "words [0:11]", "The memory has 12 words")]
#[case::operation("<= WD", "<= WD + 1", "The module uses a `comb.add`")]
#[case::address(
    "words[ADDR] <= WD",
    "words[{ADDR[3:1], ADDR[0] && EN}] <= WD",
    "The address of a write, a read or a register is not an input"
)]
#[case::asynchronous_reset(
    "(posedge CLK) if (EN)",
    "(posedge CLK or posedge RST) if (RST) RD <= 0; else if (EN)",
    "Register `RD` has an asynchronous reset"
)]
#[case::data(
    "words[ADDR] <= WD",
    "words[ADDR] <= {WD[6:0], WD[7]}",
    "A bit that is written at `ADDR` does not come from the same bit"
)]
#[case::write_enable(
    "if (WE) words",
    "words",
    "The write at `ADDR` has no enable of its own"
)]
#[case::output(
    "input CLK",
    "output [7:0] FULL, input CLK",
    "Output `FULL` shows neither the word at one address"
)]
#[case::two_registers(
    "RD <= WE && !OLD ? UNKNOWN : words[ADDR];",
    "begin late <= words[ADDR]; RD <= late; end",
    "Output `RD` shows neither the word at one address"
)]
#[case::idle(
    "UNKNOWN : words[ADDR]",
    "UNKNOWN : OLD ? words[ADDR] : WD",
    "Output `RD` does not show the word at `ADDR` after a clock edge"
)]
#[case::control(
    "if (EN) begin",
    "if (EN || RST) begin",
    "`RST` changes the port at `ADDR` in a way that a memory port cannot have"
)]
#[case::reset_value("RD <= 0", "RD <= 3", "Output `RD` resets to a value")]
#[case::start("RD = START", "RD = 5", "Output `RD` starts with a value")]
#[case::unused("input CLK", "input KEEP, CLK", "No port depends on `KEEP`")]
#[case::unknown_control(
    "&& !OLD",
    "&& !UNKNOWN[0]",
    "The map file lacks `UNKNOWN`, so its value is unknown"
)]
#[case::syntax("<= WD", "<= DATA", "the cells do not elaborate")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_faulty_description_is_an_error(#[case] old: &str, #[case] new: &str, #[case] expected: &str) {
    let error = error_of(
        MANIFEST,
        &CELL.replacen(old, new, 1),
        &MAP.replacen(old, new, 1),
    );
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::no_shape("shapes = []", "The manifest lists no shape")]
#[case::unknown_shape("shapes = [{ DEPTH = 1 }]", "`DEPTH`")]
#[case::uneven(
    "shapes = [{}, { START = 0 }]",
    "The shapes in the manifest set different parameters"
)]
fn a_faulty_entry_of_a_cell_is_an_error(#[case] entry: &str, #[case] expected: &str) {
    let error = error_of(&format!("{MANIFEST}{entry}"), CELL, MAP);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::minimum("minimum = { operand = 2, result = 9 }", CELL)]
#[case::chain("", &CELL.replace("input CLK", "(* chain_in *) input CLK").replace("output", "(* chain_out *) output"))]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_memory_is_no_datapath(#[case] entry: &str, #[case] cell: &str) {
    let files = CellFiles {
        manifest: &format!("{MANIFEST}{entry}"),
        black_boxes: "(* blackbox, area = 1, bel = \"LC\" *) module CELL (
            (* chain_in = \"I\" *) input A, (* chain_out = \"O\" *) output Y); endmodule",
        function: cell,
        map: MAP,
    };
    let error = error_of_cell(files, MEMORY, "map-memories");
    let expected = "The cell has a memory, and it has a `minimum` in the manifest or ports with";
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::input("WE", "Several ports use `WE`")]
#[case::option("OLD", "Option `OLD` changes several ports")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_port_has_inputs_of_its_own(#[case] input: &str, #[case] expected: &str) {
    let with_port = |text: &str| {
        text.replacen(
            "input CLK",
            "input [3:0] NEXT, output reg [7:0] Q, input CLK",
            1,
        )
    };
    let second = format!("always @(posedge CLK) if ({input}) Q <= words[NEXT];\nendmodule");
    let cell = with_port(CELL).replacen("endmodule", &second, 1);
    let error = error_of(MANIFEST, &cell, &with_port(MAP));
    assert!(error.contains(expected), "{error}");
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_start_needs_a_wide_shape() {
    let with_port = |text: &str| {
        let text = text.replace("[7:0]", "[0:0]");
        let text = text.replacen("START = 0", "START = 0, LATE = 0", 1);
        text.replacen(
            "input CLK",
            "input [3:0] NEXT, output reg [0:0] Q, input CLK",
            1,
        )
    };
    let second = "initial Q = LATE;
        always @(posedge CLK) Q <= words[NEXT];
        endmodule";
    let cell = with_port(CELL).replacen("endmodule", second, 1);
    let error = error_of(MANIFEST, &cell, &with_port(MAP));
    assert!(error.contains("is too narrow to show"), "{error}");
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_cell_that_costs_more_than_registers_is_not_read() {
    let files = CellFiles {
        manifest: MANIFEST,
        black_boxes: &BLACK_BOXES.replacen("area = 1", "area = 1000", 1),
        function: &CELL.replacen("RD <= 0", "RD <= 3", 1),
        map: MAP,
    };
    let error = error_of_cell(files, MEMORY, "map-memories");
    assert_eq!(error, "The cell is usable.");
}
