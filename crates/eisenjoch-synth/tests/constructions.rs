mod common;

use std::fs;
use std::sync::Arc;

use common::{circt, lut_entry, xc7a100t, LUT4};
use eisenjoch_synth::{Context, Technology};
use rstest::rstest;

const ENTRY: &str = "[constructions.add]\nfunction = \"add.v\"\nmaps = [\"map.v\"]";

const FUNCTION: &str = "module \\$add #(parameter WIDTH = 1) (
    (* symmetric *) input [WIDTH-1:0] A, B, input CI, output [WIDTH-1:0] Y, output CO
);
    assign {CO, Y} = A + B + CI;
endmodule";

const MAP: &str = "module \\$add #(parameter WIDTH = 1, NEEDS_CO = 1) (
    input [WIDTH-1:0] A, B, input CI, output [WIDTH-1:0] Y, output CO
);
    localparam REFUSED = 0;
    wire _TECHMAP_FAIL_ = REFUSED;
    wire [WIDTH:0] carry;
    assign carry = {(A & B) | (A ^ B) & carry[WIDTH-1:0], CI};
    assign Y = A ^ B ^ carry[WIDTH-1:0];
    assign CO = carry[WIDTH];
endmodule";

const SUM: &str = "%y = comb.add %a, %b : i8";

/// Maps an op with a technology that has only LUTs and these files, and returns the error.
fn error_of(entry: &str, function: &str, map: &str, op: &str) -> String {
    let directory = tempfile::tempdir().expect("the test makes a directory");
    let delays = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/technologies/ice40/timing.sdf"
    );
    let files = "black_boxes = \"cells.v\"\ntiming";
    let manifest = format!("{files} = \"{delays}\"\n{entry}\n{}", lut_entry());
    let files = [
        ("technology.toml", manifest.as_str()),
        ("cells.v", LUT4),
        ("add.v", function),
        ("map.v", map),
    ];
    for (name, text) in files {
        fs::write(directory.path().join(name), text).expect("the test writes its files");
    }
    let technology = match Technology::load(directory.path()) {
        Ok(technology) => Arc::new(technology),
        Err(error) => return error.to_string(),
    };
    let context = Context::new(circt(), xc7a100t()).with_technology(technology);
    let kind = if op.contains("icmp") { "i1" } else { "i8" };
    let source = format!(
        "hw.module @top(in %a : i8, in %b : i8, out y : {kind}) {{
            {op}
            hw.output %y : {kind}
        }}"
    );
    let mut module = context.parse(&source).expect("the design is valid");
    match module.run_passes("map-constructions,convert-comb-to-synth") {
        Ok(_) => String::from("The design is mapped."),
        Err(error) => error.to_string(),
    }
}

#[rstest]
#[case::usable("", "", "The design is mapped.")]
#[case::no_module(
    "module \\$add",
    "module other",
    "map.v\" cannot build the operator `$add`. It has no module `$add`. Add it"
)]
#[case::unknown_port(
    "input CI",
    "input CI, KEEP",
    "map.v\" cannot build the operator `$add`. The function file has no port `KEEP`"
)]
#[case::missing_input("input CI, ", "", "It lacks the input `CI` of the function file")]
#[case::unknown_parameter(
    "NEEDS_CO = 1",
    "NEEDS_X = 1",
    "map.v\" cannot build the operator `$add`. Nothing sets its parameter `NEEDS_X`"
)]
#[case::missing_parameter(
    "parameter WIDTH = 1, NEEDS_CO = 1",
    "",
    "map.v\" cannot build the operator `$add`. It lacks the parameter `WIDTH`"
)]
#[case::other_width(
    "output [WIDTH-1:0] Y",
    "output [WIDTH-2:0] Y",
    "Its port `Y` differs from"
)]
#[case::other_direction("output CO", "input CO", "Its port `CO` differs from")]
#[case::same_port(
    "output [WIDTH-1:0] Y",
    "output reg [WIDTH - 1:0] Y",
    "The design is mapped."
)]
#[case::unknown_name("carry[WIDTH];", "last;", "map.v")]
#[case::refuses(
    "REFUSED = 0",
    "REFUSED = 1",
    "No map file takes the operator `$add` with WIDTH"
)]
#[case::endless(
    "assign Y = A ^ B ^ carry[WIDTH-1:0];",
    "\\$add #(.WIDTH(WIDTH + 1)) next (.A({1'b0, A}), .B({1'b0, B}), .CI(CI), .Y(Y));",
    "from operators without end. Give the recursion in"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_faulty_map_file_is_an_error(#[case] old: &str, #[case] new: &str, #[case] expected: &str) {
    let error = error_of(ENTRY, FUNCTION, &MAP.replacen(old, new, 1), SUM);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::missing_file(ENTRY.replace("map.v", "other.v"), FUNCTION.into(), "other.v\"")]
#[case::two_modules(ENTRY.into(), format!("{FUNCTION} module other; endmodule"), "has 2 modules")]
#[case::no_maps(ENTRY.replace("\"map.v\"", ""), FUNCTION.into(), "No map file takes")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_faulty_entry_is_an_error(
    #[case] entry: String,
    #[case] function: String,
    #[case] expected: &str,
) {
    let error = error_of(&entry, &function, MAP, SUM);
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::wide_sum(SUM, "Module `top` needs the operator `$add`")]
#[case::wide_comparison("%y = comb.icmp slt %a, %b : i8", "The design is mapped.")]
#[case::logic("%y = comb.xor %a, %b : i8", "The design is mapped.")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn only_an_operator_that_a_design_needs_is_missing(#[case] op: &str, #[case] expected: &str) {
    let error = error_of("", "", "", op);
    assert!(error.contains(expected), "{error}");
}
