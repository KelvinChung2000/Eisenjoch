use std::fs;
use std::path::{Path, PathBuf};

use circt_ir::{Technology, TechnologyError};
use rstest::rstest;

const LUTS: &str = "[{ area = 1, delays = [1] }, { area = 1, delays = [1, 1] }]";
const ARITHMETIC: &str = "
    narrow_arithmetic.sum = { variables = 1, with_constant = 2 }
    narrow_arithmetic.comparison = { variables = 1, with_constant = 2 }
    carry_chain.luts_per_bit = 1";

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
#[case::include("maps.a.files = [\"map.v\"]", "`include \"b.v\"", "cannot include")]
fn a_faulty_technology_is_an_error(#[case] entry: &str, #[case] map: &str, #[case] expected: &str) {
    let manifest = format!("cells = \"cells.v\"\nluts = {LUTS}\n{ARITHMETIC}\n{entry}");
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
    let manifest = format!("cells = \"cells.v\"\nluts = [{luts}]\n{ARITHMETIC}");
    let error = load(&manifest, "").unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}

const MEMORY_COSTS: &str = "[memories.costs]
register_bit = 1.0
mux_bit = 0.5
write_select = 0.5
emulation = 2.0";

fn load_memories(library: &Path) -> Result<Technology, TechnologyError> {
    let manifest = format!(
        "cells = \"cells.v\"\nluts = {LUTS}\n{ARITHMETIC}\n[memories]\nlibraries = [{library:?}]\n{MEMORY_COSTS}"
    );
    load(&manifest, "")
}

#[rstest]
fn a_memory_library_of_yosys_is_accepted(
    #[files("tests/memory_libraries/*.txt")]
    #[files("tests/technologies/ice40/*.txt")]
    library: PathBuf,
) {
    load_memories(&library).unwrap();
}

#[rstest]
#[case::property("color red;", "ram.txt:3: `color` is not a supported ram property")]
#[case::port_property(
    "port ar \"A\" { color; }",
    "ram.txt:3: `color` is not a supported port property"
)]
#[case::value("init random;", "ram.txt:3: `init` does not support `random`")]
#[case::end("cost 3", "ram.txt:4: `cost` does not take `abits` here")]
#[case::number("cost low;", "ram.txt:3: `cost` needs a number")]
#[case::read_port("port ar \"A\" { clock posedge; }", "`clock` needs a clocked port")]
#[case::clock("port sr \"A\" { }", "ram.txt:3: `clock` is missing")]
#[case::size(
    "option \"A\" 1 forbid;",
    "ram.txt:2: No option of `$__RAM_` has a size"
)]
#[case::twice("abits 5;", "ram.txt:4: `abits` is set twice")]
#[case::byte("byte 3;", "ram.txt:3: `byte` 3 does not divide the widths")]
#[case::group(
    "port sw \"A\" { clock posedge; wrtrans \"X\" new; }",
    "names the port \"X\""
)]
#[case::reset_gate(
    "port sr \"A\" { clock posedge; rdsrst zero gated_rden; }",
    "Add `rden`"
)]
fn a_faulty_memory_library_is_an_error(#[case] property: &str, #[case] expected: &str) {
    let directory = tempfile::tempdir().unwrap();
    let library = directory.path().join("ram.txt");
    let text = format!(
        "# A memory\nram block $__RAM_ {{\n{property}\nabits 4;\nwidths 4 8 global;\nport ar \"R\" {{ }}\n}}\n"
    );
    fs::write(&library, text).unwrap();
    let error = load_memories(&library).unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}

const BLOCK: &str = "
    [multiplier]
    cell = \"$__MUL\"
    a = { width = 12, part = 10 }
    b = { width = 9, part = 9 }
    signs = \"signed\"
    minimum = { operand = 2, product = 4 }";

#[rstest]
#[case::order(
    "width = 12, part = 10",
    "width = 8, part = 8",
    "`a` is narrower than `b`"
)]
#[case::part("part = 10", "part = 13", "Operand `a` is split into parts of 13 bits")]
#[case::minimum(
    "operand = 2",
    "operand = 0",
    "smallest operand or product has no bits"
)]
#[case::pre_adder(
    "\n",
    "\n[multiplier.registers]\nstages.d = [{}]\n",
    "The stage `d` needs a `pre_adder`"
)]
#[case::reset_level(
    "\n",
    "\n[multiplier.registers]\nstages.a = [{ reset = \"A\" }]\n",
    "no level after a reset"
)]
#[case::level(
    "\n",
    "\n[multiplier.registers]\nstart = \"x\"\n",
    "`x` is not a level"
)]
#[case::post_adder(
    "\n",
    "\n[multiplier.post_adder]\nwidth = 20\n",
    "The post-adder has 20 bits, and a product has 21"
)]
#[case::accumulator(
    "\n",
    "\n[multiplier.post_adder]\nwidth = 24\naccumulates = true\n",
    "accumulates without a register at the output"
)]
#[case::cascade(
    "\n",
    "\n[multiplier.cascade]\nshifts = [0]\nlength = 4\n",
    "A cascade needs a `post_adder`"
)]
#[case::stage(
    "\n",
    "\n[multiplier.registers]\nstages.middle = [{}]\n",
    "unknown variant `middle`"
)]
fn a_faulty_multiplier_is_an_error(#[case] old: &str, #[case] new: &str, #[case] expected: &str) {
    let block = match old {
        "\n" => format!("{BLOCK}{new}"),
        old => BLOCK.replacen(old, new, 1),
    };
    let manifest = format!("cells = \"cells.v\"\nluts = {LUTS}{ARITHMETIC}{block}");
    let error = load(&manifest, "").unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::minimum(
    "minimum = 3",
    "minimum = 1",
    "The smallest shift register has 1 stages"
)]
#[case::tap("\"fixed\"", "\"middle\"", "unknown variant `middle`")]
#[case::starts("\"01\"", "\"x\"", "unknown variant `x`")]
#[case::unknown_entry(
    "enable = true",
    "enable = true\nreset = true",
    "unknown field `reset`"
)]
fn a_faulty_shift_register_is_an_error(
    #[case] old: &str,
    #[case] new: &str,
    #[case] expected: &str,
) {
    let entry = "
        [shift_register]
        cell = \"$__DELAY\"
        minimum = 3
        enable = true
        starts = \"01\"
        tap = \"fixed\""
        .replacen(old, new, 1);
    let manifest = format!("cells = \"cells.v\"\nluts = {LUTS}\n{ARITHMETIC}\n{entry}");
    let error = load(&manifest, "").unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}
