mod common;

use std::fmt::Write;
use std::fs;

use common::{technology_in, FABULOUS, XC7};
use eisenjoch_synth::{LutCost, LutLibrary, Picoseconds, Technology};
use rstest::rstest;

/// LUTs of one site, where a LUT with fewer inputs takes the last ones of `delays`.
fn of_one_site(delays: &[u64]) -> Vec<(u32, Vec<u64>)> {
    let sizes = 1..=delays.len();
    let sizes = sizes.map(|inputs| (1, delays[delays.len() - inputs..].to_vec()));
    sizes.collect()
}

fn with_muxes() -> Vec<(u32, Vec<u64>)> {
    let mut luts = of_one_site(&[480; 6]);
    luts.extend([
        (2, [vec![697; 6], vec![641]].concat()),
        (4, [vec![801; 6], vec![745; 2]].concat()),
    ]);
    luts
}

fn library(costs: Vec<(u32, Vec<u64>)>) -> LutLibrary {
    let costs = costs.into_iter().map(|(area, delays)| LutCost {
        area,
        delays: delays.into_iter().map(Picoseconds).collect(),
    });
    LutLibrary::try_from(costs.collect::<Vec<_>>()).expect("the costs rise with the inputs")
}

#[rstest]
#[case::xc7(XC7, of_one_site(&[942, 931, 772, 707, 538, 427]))]
#[case::fabulous(FABULOUS, of_one_site(&[6000; 4]))]
#[case::behavioural("tests/technologies/behavioural", of_one_site(&[480; 4]))]
#[case::faulty("tests/technologies/faulty", of_one_site(&[480; 4]))]
#[case::fixed_shift_register(
    "tests/technologies/fixed-shift-register",
    of_one_site(&[480; 4])
)]
#[case::ice40("tests/technologies/ice40", of_one_site(&[480; 4]))]
#[case::logic_only("tests/technologies/logic-only", of_one_site(&[480; 4]))]
#[case::one_of_each("tests/technologies/one-of-each", of_one_site(&[500, 400, 300, 200]))]
#[case::plain_flip_flop("tests/technologies/plain-flip-flop", of_one_site(&[480; 4]))]
#[case::several_multipliers("tests/technologies/several-multipliers", of_one_site(&[480; 4]))]
#[case::small_multiplier("tests/technologies/small-multiplier", of_one_site(&[480; 4]))]
#[case::two_products("tests/technologies/two-products", of_one_site(&[480; 4]))]
#[case::wide_luts("tests/technologies/wide-luts", with_muxes())]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn the_cells_give_the_costs_of_the_luts(
    #[case] technology: &str,
    #[case] expected: Vec<(u32, Vec<u64>)>,
) {
    assert_eq!(*technology_in(technology).luts(), library(expected));
}

#[rstest]
#[case::xc7(XC7, of_one_site(&[1074; 6]))]
#[case::fabulous(FABULOUS, of_one_site(&[6000; 4]))]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn the_cover_has_its_own_costs_of_the_luts(
    #[case] technology: &str,
    #[case] expected: Vec<(u32, Vec<u64>)>,
) {
    assert_eq!(*technology_in(technology).cover_luts(), library(expected));
}

/// The files of a technology that has LUTs alone.
struct Luts {
    /// The attributes of each cell, from 1 input on, and the delays of its inputs.
    cells: Vec<(String, Vec<u64>)>,
    function: String,
    map: String,
    widths: Vec<u32>,
}

impl Default for Luts {
    fn default() -> Self {
        let largest = "area = 1, bel = \"LUT\", net_delay = 0";
        Self {
            cells: vec![
                ("area = 1".into(), vec![10]),
                (largest.into(), vec![20, 10]),
            ],
            function:
                "module \\$lut #(parameter WIDTH = 1, LUT = 0) (input [WIDTH-1:0] A, output Y);
                assign Y = LUT >> A; endmodule"
                    .into(),
            map: "module \\$lut #(parameter WIDTH = 0, LUT = 0) (input [WIDTH-1:0] A, output Y);
                generate
                    if (WIDTH == 1) LUT1 #(LUT) _TECHMAP_REPLACE_ (.O(Y), .I0(A[0]));
                    else LUT2 #(LUT) _TECHMAP_REPLACE_ (.O(Y), .I0(A[0]), .I1(A[1]));
                endgenerate endmodule"
                .into(),
            widths: vec![1, 2],
        }
    }
}

impl Luts {
    /// What a read of the files returns as the error.
    fn error(&self) -> String {
        let directory = tempfile::tempdir().expect("the temporary directory is writable");
        let mut black_boxes = String::new();
        let mut delays = String::from("(DELAYFILE (TIMESCALE 1ps)");
        for (inputs, (attributes, pins)) in (1..).zip(&self.cells) {
            let ports: Vec<_> = (0..inputs).map(|input| format!("I{input}")).collect();
            writeln!(
                black_boxes,
                "(* blackbox, {attributes} *) module LUT{inputs} #(parameter INIT = 0)
                 (output O, input {}); endmodule",
                ports.join(", ")
            )
            .expect("a String takes any text");
            let paths = ports.iter().zip(pins);
            let paths = paths.map(|(port, delay)| format!("(IOPATH {port} O ({delay}))"));
            let paths = paths.collect::<Vec<_>>().concat();
            if !paths.is_empty() {
                write!(
                    delays,
                    "(CELL (CELLTYPE \"LUT{inputs}\") (INSTANCE *) (DELAY (ABSOLUTE {paths})))"
                )
                .expect("a String takes any text");
            }
        }
        let shapes = self.widths.iter();
        let shapes: Vec<_> = shapes
            .map(|width| format!("{{ WIDTH = {width} }}"))
            .collect();
        let manifest = format!(
            "black_boxes = \"cells.v\"
             timing = \"timing.sdf\"
             cells.lut = {{ function = \"lut.v\", map = \"lut_map.v\", shapes = [{}] }}",
            shapes.join(", ")
        );
        for (name, text) in [
            ("technology.toml", &manifest),
            ("cells.v", &black_boxes),
            ("timing.sdf", &(delays + ")")),
            ("lut.v", &self.function),
            ("lut_map.v", &self.map),
        ] {
            fs::write(directory.path().join(name), text)
                .expect("the temporary directory is writable");
        }
        match Technology::load(directory.path()) {
            Ok(_) => String::from("The LUTs are usable."),
            Err(error) => error.to_string(),
        }
    }
}

#[rstest]
#[case::usable(["area = 1", "area = 1"], &[10], &[20, 10], "The LUTs are usable.")]
#[case::free(["area = 0", "area = 1"], &[10], &[20, 10], "LUT with 1 inputs has no area")]
#[case::larger_is_cheaper(
    ["area = 2", "area = 1"],
    &[10],
    &[20, 10],
    "LUT with 2 inputs is smaller or faster"
)]
#[case::larger_is_faster(
    ["area = 1", "area = 1"],
    &[10],
    &[10, 5],
    "LUT with 2 inputs is smaller or faster"
)]
#[case::fast_input_first(
    ["area = 1", "area = 1"],
    &[10],
    &[10, 20],
    "input of the LUT with 2 inputs is slower"
)]
#[case::part_of_a_site(
    ["area = 0.5", "area = 1"],
    &[10],
    &[20, 10],
    "LUT with 1 inputs has the area 0.5"
)]
#[case::input_without_delay(
    ["area = 1", "area = 1"],
    &[10],
    &[20],
    "no path from `A[1]` to `Y`"
)]
#[case::cell_without_delays(
    ["area = 1", "area = 1"],
    &[],
    &[20, 10],
    "the cell `LUT1`, which has no delays"
)]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn a_lut_library_without_sense_is_an_error(
    #[case] areas: [&str; 2],
    #[case] of_small: &[u64],
    #[case] of_large: &[u64],
    #[case] expected: &str,
) {
    let [small, large] = areas;
    let large = format!("{large}, bel = \"LUT\", net_delay = 0");
    let luts = Luts {
        cells: vec![
            (small.into(), of_small.to_vec()),
            (large, of_large.to_vec()),
        ],
        ..Luts::default()
    };
    let error = luts.error();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::none(&[])]
#[case::only_inverters(&[1])]
#[case::too_many_sizes(&[1, 2, 3, 4, 5, 6, 7, 8, 9])]
#[case::gap(&[1, 3])]
#[case::other_order(&[2, 1])]
fn the_luts_have_a_shape_for_each_number_of_inputs(#[case] widths: &[u32]) {
    let luts = Luts {
        widths: widths.to_vec(),
        ..Luts::default()
    };
    let error = luts.error();
    let expected = match widths {
        [] => "The manifest lists no shape",
        _ => "List `WIDTH = 1`, `WIDTH = 2` and so on, up to between 2 and 8",
    };
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::logic("assign Y = A[0] ^ A[1];", "builds the LUT with 2 inputs with logic")]
#[case::no_smaller(
    "\\$lut #(.WIDTH(2), .LUT(LUT)) a (.A(A), .Y(Y));",
    "with a `$lut` that is no smaller"
)]
#[case::circle(
    "wire b; LUT2 a (.O(b), .I0(Y), .I1(A[0])); LUT2 c (.O(Y), .I0(b), .I1(A[1]));",
    "or in a loop"
)]
#[case::two_cells(
    "wire b; LUT1 a (.O(b), .I0(A[0])); LUT2 c (.O(Y), .I0(b), .I1(A[1]));",
    "`LUT1` is the largest cell that is a LUT alone, and it has no `net_delay`"
)]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn the_map_builds_a_lut_from_cells(#[case] body: &str, #[case] expected: &str) {
    let luts = Luts {
        map: format!(
            "module \\$lut #(parameter WIDTH = 0, LUT = 0) (input [WIDTH-1:0] A, output Y);
             generate
                 if (WIDTH == 1) begin LUT1 a (.O(Y), .I0(A[0])); end
                 else begin {body} end
             endgenerate endmodule"
        ),
        ..Luts::default()
    };
    let error = luts.error();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::input("[WIDTH-1:0] A", "[WIDTH-1:0] I")]
#[case::parameter("LUT = 0", "INIT = 0")]
#[case::additional_port("output Y", "input B, output Y")]
fn a_lut_with_other_names_is_an_error(#[case] old: &str, #[case] new: &str) {
    let mut luts = Luts::default();
    for text in [&mut luts.function, &mut luts.map] {
        *text = text.replacen(old, new, 1);
    }
    let error = luts.error();
    assert!(error.contains("lut.v\" declares another one"), "{error}");
    let expected =
        "Declare it as `module \\$lut #(parameter WIDTH, LUT) (input [WIDTH-1:0] A, output Y)`";
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::width("[WIDTH-1:0] A", "A")]
#[case::direction("input [WIDTH-1:0] A, output Y", "output [WIDTH-1:0] A, input Y")]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn a_lut_with_other_ports_is_an_error(#[case] old: &str, #[case] new: &str) {
    let map = "module \\$lut #(parameter WIDTH = 0, LUT = 0) (input [WIDTH-1:0] A, output Y);
        LUT1 a (); endmodule";
    let luts = Luts {
        map: map.replacen(old, new, 1),
        ..Luts::default()
    };
    let error = luts.error();
    assert!(
        error.contains("lut_map.v\" declares another one"),
        "{error}"
    );
}
