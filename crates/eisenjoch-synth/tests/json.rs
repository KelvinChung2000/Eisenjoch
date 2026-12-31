mod common;

use std::collections::BTreeSet;

use common::{context_in, technology_in};
use eisenjoch_db::common::IdStringPool;
use eisenjoch_db::frontend::parse_json;
use eisenjoch_db::netlist::{CellInfo, Design, PortType, Property};
use eisenjoch_synth::{Error, NoSingleTop, VerilogSources, MAPPING_PIPELINE};
use rstest::rstest;

const DESIGN: &str = r"
hw.module @counter(in %clk : i1, in %step : i1, in %load : i2, out count : i2, out busy : i1) {
  %clock = seq.to_clock %clk
  %0 = comb.extract %load from 1 : (i2) -> i1
  %next = comb.truth_table %step, %0, %state -> [false, true, true, false, false, false, true, true]
  %state = seq.firreg %next clock %clock preset 1 : i1
  %one = hw.constant 1 : i1
  %1 = comb.concat %one, %state : i1, i1
  hw.output %1, %state : i2, i1
}";

fn netlist(technology: &str, pipeline: &str, text: &str) -> Result<String, Error> {
    let context = context_in(technology);
    let mut module = context.parse(text)?;
    module.run_passes(pipeline)?;
    module.export_json()
}

struct Netlist {
    design: Design,
    pool: IdStringPool,
}

impl Netlist {
    fn cell(&self, name: &str) -> &CellInfo {
        let cell = self.design.cell_by_name(self.pool.intern(name));
        self.design
            .cell(cell.unwrap_or_else(|| panic!("no cell `{name}`")))
    }

    fn cell_type(&self, cell: &str) -> &str {
        let cell_type = self.cell(cell).cell_type;
        self.pool.lookup(cell_type).expect("the pool has the type")
    }

    fn parameter(&self, cell: &str, name: &str) -> &Property {
        &self.cell(cell).params[&self.pool.intern(name)]
    }

    fn pin(&self, cell: &str, port: &str) -> (PortType, &str) {
        let (cell, port) = (self.cell(cell), self.pool.intern(port));
        let net = cell.port_net(port).expect("the port has a net");
        let net = self.design.net(net);
        let direction = cell.port_type(port).expect("the cell has the port");
        let net = self.pool.lookup(net.name).expect("the pool has the net");
        (direction, net)
    }
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn mapped_design_round_trips_through_parse_json() {
    let pipeline = "legalize-registers,map-truth-tables,techmap{map=cells},canonicalize";
    let json = netlist("../../technologies/xc7", pipeline, DESIGN).unwrap();
    let pool = IdStringPool::new();
    let design = parse_json(&json, &pool).unwrap();
    let netlist = Netlist { design, pool };

    let top = netlist.pool.lookup(netlist.design.top_module);
    assert_eq!(top, Some("counter"));
    assert_eq!(netlist.cell_type("lut_0"), "LUT3");
    let table = Property::bit_vector("11000110".to_owned());
    assert_eq!(netlist.parameter("lut_0", "INIT"), &table);
    assert_eq!(netlist.pin("lut_0", "I0"), (PortType::In, "busy"));
    assert_eq!(netlist.pin("lut_0", "I1"), (PortType::In, "load[1]"));
    assert_eq!(netlist.pin("lut_0", "I2"), (PortType::In, "step"));
    assert_eq!(netlist.pin("lut_0", "O"), (PortType::Out, "lut_0.O"));

    assert_eq!(netlist.cell_type("state"), "FDRE");
    let one = Property::bit_vector("1".to_owned());
    assert_eq!(netlist.parameter("state", "INIT"), &one);
    assert_eq!(netlist.pin("state", "C"), (PortType::In, "clk"));
    assert_eq!(netlist.pin("state", "D"), (PortType::In, "lut_0.O"));
    assert_eq!(netlist.pin("state", "Q"), (PortType::Out, "busy"));
    let high = netlist.pin("state", "CE");
    assert_eq!(high, (PortType::In, "$PACKER_VCC_NET"));
    assert_eq!(netlist.pin("$io$count[1]", "I"), high);
}

#[rstest]
#[case::text("BEL = \"X0Y1/A\"", "BEL", Property::string("X0Y1/A"))]
#[case::number("weight = 4'd5", "weight", Property::bit_vector("0101".to_owned()))]
#[case::no_value("keep", "keep", Property::bit_vector("1".to_owned()))]
#[case::joined_text("BEL = {TILE, \".A\"}", "BEL", Property::string("X0Y1.A"))]
#[case::place("src = \"pads.v:7\"", "src", Property::string("pads.v:7"))]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn an_instance_keeps_its_attributes_through_the_mapping(
    #[case] attribute: &str,
    #[case] name: &str,
    #[case] expected: Property,
) {
    let source = format!(
        "(* blackbox *) module pad(input i, output o); endmodule
        module half #(parameter TILE = \"X0Y1\") (input i, output o); (* {attribute} *) pad p(.i(i), .o(o)); endmodule
        module top(input a, output q); wire b; half h(.i(a), .o(b)); assign q = ~b; endmodule"
    );
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("top.v");
    std::fs::write(&file, source).unwrap();
    let context = context_in("../../technologies/xc7");
    let sources = VerilogSources {
        files: vec![file],
        top: "top".to_owned(),
    };
    let mut module = context.import_verilog(&sources).unwrap();
    module.run_passes(MAPPING_PIPELINE).unwrap();

    let pool = IdStringPool::new();
    let design = parse_json(&module.export_json().unwrap(), &pool).unwrap();
    let netlist = Netlist { design, pool };
    let found = &netlist.cell("h.p").attrs[&netlist.pool.intern(name)];
    assert_eq!(found, &expected);
}

const REGISTERED_PRODUCT: &str = "
    DSP48E1_AREG_1 DSP48E1_AREG_1_A_INPUT_DIRECT DSP48E1_ACASCREG_1_AREG_1
    DSP48E1_BREG_0_B_INPUT_DIRECT_MREG_1_USE_MULT_MULTIPLY DSP48E1_BCASCREG_0_B_INPUT_DIRECT
    DSP48E1_CREG_1 DSP48E1_DREG_1 DSP48E1_ADREG_1 DSP48E1_INMODEREG_1 DSP48E1_ALUMODEREG_1
    DSP48E1_OPMODEREG_1 DSP48E1_CARRYINREG_1 DSP48E1_CARRYINSELREG_1 DSP48E1_MREG_1
    DSP48E1_PREG_1 DSP48E1_PREG_1_USE_PATTERN_DETECT_NO_PATDET";

#[rstest]
#[case::rising_edge("FDRE", "INIT=0", "SLICE_FFX")]
#[case::falling_edge("FDRE_1", "INIT=0", "SLICE_FFX_NEGEDGE")]
#[case::shift_register("SRL16E", "IS_CLK_INVERTED=0", "LUT_OR_MEM6SHFREG")]
#[case::product("DSP48E1", "BREG=0, BCASCREG=0", REGISTERED_PRODUCT)]
#[case::two_ports(
    "RAMB18E1",
    "READ_WIDTH_A=18, WRITE_WIDTH_B=18, DOA_REG=1",
    "RAMB18E1_CONTROL RAMB18E1_WRITE_A_WRITE_FIRST RAMB18E1_WRITE_B_WRITE_FIRST
    RAMB18E1_READ_A_DOA_REG_1 RAMB18E1_READ_B_DOB_REG_0"
)]
#[case::one_wide_port(
    "RAMB36E1",
    "READ_WIDTH_A=72, WRITE_WIDTH_B=72",
    "RAMB36E1_CONTROL RAMB36E1_WRITE_SDP_WRITE_FIRST RAMB36E1_READ_A_DOA_REG_0
    RAMB36E1_READ_SDP_B_DOB_REG_0"
)]
#[case::untimed_edge("RAMB18E1", "IS_CLKARDCLK_INVERTED=1", "")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_bel_names_the_timing_of_its_mode(
    #[case] cell_type: &str,
    #[case] parameters: &str,
    #[case] expected: &str,
) {
    let settings = parameters.split(", ").map(|setting| {
        let (name, value) = setting.split_once('=').expect("a parameter has a value");
        format!(".{name}({value})")
    });
    let settings = settings.collect::<Vec<_>>().join(", ");
    let source = format!(
        "(* blackbox *) module {cell_type} #(parameter {parameters}) (); endmodule
        module top(); {cell_type} #({settings}) cell_(); endmodule"
    );
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("top.v");
    std::fs::write(&file, source).unwrap();
    let context = context_in("../../technologies/xc7");
    let sources = VerilogSources {
        files: vec![file],
        top: "top".to_owned(),
    };
    let mut module = context.import_verilog(&sources).unwrap();
    module.run_passes("techmap{map=bels}").unwrap();

    let pool = IdStringPool::new();
    let design = parse_json(&module.export_json().unwrap(), &pool).unwrap();
    let name = pool.intern("TIMING_VARIANTS");
    let timed = design
        .iter_alive_cells()
        .filter_map(|(_, cell)| cell.attrs.get(&name));
    let [variants] = &timed.map(Property::as_str).collect::<Vec<_>>()[..] else {
        panic!("one BEL names its timing");
    };
    let names =
        |text: &str| -> BTreeSet<String> { text.split_whitespace().map(str::to_owned).collect() };
    assert_eq!(names(variants), names(expected));
}

#[rstest]
#[case::xc7("../../technologies/xc7", &["CARRY4", "FDRE", "IBUF", "OBUF", "BUFG", "RAM32M", "DSP48E1"])]
#[case::fabulous("../../technologies/fabulous", &["LUT4_HA", "LUTFF_SR", "RegFile_32x4", "MULADD"])]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn the_mapping_pipeline_ends_in_cells(#[case] technology: &str, #[case] expected: &[&str]) {
    let types = types_after(technology, MAPPING_PIPELINE);
    for &cell in expected {
        assert!(types.contains(cell), "no {cell} in {types:?}");
    }
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn the_placeable_pipeline_ends_in_bels() {
    let technology = "../../technologies/xc7";
    let pipeline = technology_in(technology).placeable_pipeline();
    let bels = [
        "BUFGCTRL",
        "CARRY4_BEL",
        "DSP48E1_DSP48E1",
        "INBUF",
        "OUTBUF",
        "PAD",
        "SLICE_FFX",
        "SLICE_LUTX",
    ];
    assert_eq!(
        types_after(technology, &pipeline),
        bels.map(str::to_owned).into()
    );
}

/// The types of the cells of a design with a memory, a sum, a product and registers.
fn types_after(technology: &str, pipeline: &str) -> BTreeSet<String> {
    let text = "hw.module @top(in %clk : i1, in %reset : i1, in %write : i1, in %a : i5, in %step : i24, in %x : i8, in %y : i8, out total : i24, out full : i1, out area : i16) {
        %clock = seq.to_clock %clk
        %memory = seq.firmem 0, 1, old, port_order : <32 x 24>
        seq.firmem.write_port %memory[%a] = %step, clock %clock enable %write : <32 x 24>
        %term = seq.firmem.read_port %memory[%a], clock %clock : <32 x 24>
        %next = comb.add %total, %term : i24
        %zero = hw.constant 0 : i24
        %total = seq.firreg %next clock %clock reset sync %reset, %zero : i24
        %full = comb.icmp uge %total, %step : i24
        %high = hw.constant 0 : i8
        %wide_x = comb.concat %high, %x : i8, i8
        %wide_y = comb.concat %high, %y : i8, i8
        %area = comb.mul %wide_x, %wide_y : i16
        hw.output %total, %full, %area : i24, i1, i16
    }";
    let json = netlist(technology, pipeline, text).expect("the design maps to cells");
    let json: serde_json::Value = serde_json::from_str(&json).expect("the export is JSON");
    let cells = json["modules"]["top"]["cells"].as_object();
    let cells = cells.expect("the module has cells").values();
    let types = cells.map(|cell| cell["type"].as_str().expect("a cell has a type"));
    types.map(str::to_owned).collect()
}

/// The sum and the carry of one place of a CARRY4 share the way out of the slice.
#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn no_carry4_shows_the_sum_and_the_carry_of_one_place(#[values(9, 10, 11, 12)] width: usize) {
    let sum = width + 1;
    let text = format!(
        "hw.module @top(in %a : i{width}, in %b : i{width}, in %m : i{sum}, out y : i{sum}) {{
        %zero = hw.constant 0 : i1
        %wide_a = comb.concat %zero, %a : i1, i{width}
        %wide_b = comb.concat %zero, %b : i1, i{width}
        %sum = comb.add %wide_a, %wide_b : i{sum}
        %y = comb.and %sum, %m : i{sum}
        hw.output %y : i{sum}
    }}"
    );
    let json = netlist("../../technologies/xc7", MAPPING_PIPELINE, &text).unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let cells = json["modules"]["top"]["cells"].as_object().unwrap();
    let (carries, logic): (Vec<_>, Vec<_>) =
        cells.values().partition(|cell| cell["type"] == "CARRY4");
    assert!(!carries.is_empty(), "the sum has no CARRY4");
    let bits = |pin: &serde_json::Value| pin.as_array().unwrap().clone();
    let read: Vec<_> = logic
        .iter()
        .flat_map(|cell| cell["connections"].as_object().unwrap())
        .filter(|(pin, _)| *pin != "O")
        .flat_map(|(_, nets)| bits(nets))
        .collect();
    for carry in carries {
        let pins = &carry["connections"];
        for (sum, carry) in bits(&pins["O"]).iter().zip(&bits(&pins["CO"])) {
            assert!(!(read.contains(sum) && read.contains(carry)), "{pins}");
        }
    }
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn a_register_bit_that_a_mapped_sum_never_sets_needs_no_cell() {
    let text = "hw.module @top(in %clk : i1, in %load : i1, in %a : i8, in %b : i8, in %x : i8, in %y : i8, out q : i18) {
        %clock = seq.to_clock %clk
        %zero = hw.constant 0 : i10
        %wide_a = comb.concat %zero, %a : i10, i8
        %wide_b = comb.concat %zero, %b : i10, i8
        %wide_x = comb.concat %zero, %x : i10, i8
        %wide_y = comb.concat %zero, %y : i10, i8
        %left = comb.mul %wide_a, %wide_b : i18
        %right = comb.mul %wide_x, %wide_y : i18
        %sum = comb.add %left, %right : i18
        %next = comb.mux %load, %sum, %held : i18
        %held = seq.firreg %next clock %clock : i18
        %q = seq.firreg %held clock %clock : i18
        hw.output %q : i18
    }";
    let json = netlist("../../technologies/xc7", MAPPING_PIPELINE, text).unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let cells = json["modules"]["top"]["cells"].as_object().unwrap();
    let flip_flops = cells.values().filter(|cell| cell["type"] == "FDRE");
    assert_eq!(flip_flops.count(), 17);
}

#[rstest]
#[case::table("LUT4", 1)]
#[case::flip_flop("DFFE", 1)]
#[case::carry_chain("CARRY", 16)]
#[case::multiplier("MUL16", 1)]
#[case::block_ram("RAM1K16", 1)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_technology_needs_one_cell_of_each_kind(#[case] kind: &str, #[case] count: usize) {
    let text = "hw.module @top(in %clk : !seq.clock, in %x : i16, in %y : i16, in %a : i10, in %b : i10, in %en : i1, out p : i32, out q : i16, out s : i16, out f : i1) {
        %zero = hw.constant 0 : i16
        %left = comb.concat %zero, %x : i16, i16
        %right = comb.concat %zero, %y : i16, i16
        %product = comb.mul %left, %right : i32
        %next = comb.mux %en, %product, %p : i32
        %p = seq.firreg %next clock %clk : i32
        %m = seq.firmem 0, 1, undefined, undefined : <1024 x 16>
        seq.firmem.write_port %m[%a] = %x, clock %clk enable %en : <1024 x 16>
        %word = seq.firmem.read_port %m[%b], clock %clk : <1024 x 16>
        %q = seq.firreg %word clock %clk : i16
        %s = comb.add %x, %y : i16
        %both = comb.and %en, %first : i1
        %first = comb.extract %a from 0 : (i10) -> i1
        %f = seq.firreg %both clock %clk : i1
        hw.output %p, %q, %s, %f : i32, i16, i16, i1
    }";
    let directory = "tests/technologies/one-of-each";
    let json = netlist(directory, MAPPING_PIPELINE, text).unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let cells = json["modules"]["top"]["cells"].as_object().unwrap();
    let cells = cells.values().filter(|cell| cell["type"] == kind);
    assert_eq!(cells.count(), count);
}

#[rstest]
#[case::sum("%r = comb.add %a, %b : i8", None)]
#[case::row_of_registers(
    "%s = seq.firreg %a clock %c : i8
    %t = seq.firreg %s clock %c : i8
    %r = seq.firreg %t clock %c : i8",
    None
)]
#[case::product_for_luts("%r = comb.mul %a, %b : i8", None)]
#[case::product_too_wide_for_a_lut(
    "%x = comb.concat %a, %b : i8, i8
    %y = comb.concat %b, %a : i8, i8
    %product = comb.mul %x, %y : i16
    %r = comb.extract %product from 8 : (i16) -> i8",
    None
)]
#[case::memory(
    "%m = seq.firmem 0, 1, undefined, undefined : <256 x 8>
    seq.firmem.write_port %m[%a] = %b, clock %c : <256 x 8>
    %r = seq.firmem.read_port %m[%b], clock %c : <256 x 8>",
    Some(
        "Module `top` has the memory `m`, and the technology has no memory cells. Add one to `[cells]`"
    )
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn a_technology_with_logic_only_refuses_what_logic_cannot_hold(
    #[case] body: &str,
    #[case] expected: Option<&str>,
) {
    let text = format!(
        "hw.module @top(in %c : !seq.clock, in %a : i8, in %b : i8, out r : i8) {{
            {body}
            hw.output %r : i8
        }}"
    );
    let result = netlist("tests/technologies/logic-only", MAPPING_PIPELINE, &text);
    match (result, expected) {
        (Ok(_), None) => {}
        (Err(error), Some(expected)) => {
            let message = error.to_string();
            assert!(message.contains(expected), "{message}");
        }
        (result, expected) => panic!("{result:?} instead of {expected:?}"),
    }
}

#[rstest]
#[case::port_bit_first(["q[0]", "q[0]_1"], "q[0]_2", "q[0]_1")]
#[case::port_bit_last(["q[0]_1", "q[0]"], "q[0]_1", "q[0]_2")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn cell_with_the_name_of_a_port_bit_gets_a_free_name(
    #[case] names: [&str; 2],
    #[case] buffer: &str,
    #[case] inverter: &str,
) {
    let [first, second] = names;
    let text = format!(
        "hw.module.extern @IBUF(in %i \"I\" : i1, out \"O\" : i1)
        hw.module.extern @INV(in %i \"I\" : i1, out \"O\" : i1)
        hw.module @top(in %a : i1, out q : i2) {{
            %0 = hw.instance \"{first}\" @IBUF(I: %a: i1) -> (O: i1)
            %1 = hw.instance \"{second}\" @INV(I: %0: i1) -> (O: i1)
            %2 = comb.concat %1, %0 : i1, i1
            hw.output %2 : i2
        }}"
    );
    let json = netlist("../../technologies/xc7", "canonicalize", &text).unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let cells = &json["modules"]["top"]["cells"];
    assert_eq!(cells[buffer]["type"], "IBUF");
    assert_eq!(cells[inverter]["type"], "INV");
}

#[rstest]
#[case::register(
    "canonicalize",
    "%r = seq.firreg %d clock %c : i1",
    "seq.firreg",
    "`legalize-registers`"
)]
#[case::generic_register(
    "legalize-registers",
    "%r = seq.firreg %d clock %c : i1",
    "$flip_flop",
    "Add a template for it to the technology"
)]
#[case::truth_table(
    "canonicalize",
    "%r = comb.truth_table %d, %e -> [false, true, true, false]",
    "comb.truth_table",
    "`map-truth-tables`"
)]
#[case::lookup_table(
    "map-truth-tables",
    "%r = comb.truth_table %d, %e -> [false, true, true, false]",
    "$lut",
    "`techmap{map=cells}`"
)]
#[case::logic(
    "canonicalize",
    "%r = comb.and %d, %e : i1",
    "comb.and",
    "`hw.module(convert-comb-to-synth),cover-luts`"
)]
#[case::sum(
    "canonicalize",
    "%r = comb.add %d, %e : i1",
    "comb.add",
    "`map-constructions,techmap{map=cells}`"
)]
#[case::product(
    "canonicalize",
    "%r = comb.mul %d, %e : i1",
    "comb.mul",
    "`map-cells,techmap{map=cells}`"
)]
#[case::unknown_generic_cell(
    "canonicalize",
    "%r = hw.instance \"u\" @macc(A: %d: i1) -> (Y: i1)",
    "$macc",
    "Add a template"
)]
#[case::memory("canonicalize", "%m = seq.firmem 0, 1, undefined, undefined : <2 x 1>\nseq.firmem.write_port %m[%d] = %e, clock %c : <2 x 1>\n%r = seq.firmem.read_port %m[%d], clock %c : <2 x 1>", "seq.firmem", "`map-memories,map-memories-to-registers`")]
#[case::clock_gate(
    "canonicalize",
    "%g = seq.clock_gate %c, %d\n%r = seq.from_clock %g",
    "seq.clock_gate",
    "No pass maps clock logic"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn unmapped_op_is_named_with_its_remedy(
    #[case] pipeline: &str,
    #[case] body: &str,
    #[case] op: &str,
    #[case] remedy: &str,
) {
    let text = format!(
        "hw.module.extern @macc(in %a \"A\" : i1, out \"Y\" : i1) attributes {{verilogName = \"$macc\"}}
        hw.module @top(in %c : !seq.clock, in %d : i1, in %e : i1, out q : i1) {{
            {body}
            hw.output %r : i1
        }}"
    );
    let error = netlist("../../technologies/xc7", pipeline, &text).unwrap_err();
    let message = error.to_string();
    let Error::Unmapped(unmapped) = error else {
        panic!("{message}");
    };
    assert_eq!(unmapped.as_slice()[0].module, "top");
    assert_eq!(unmapped.as_slice()[0].op, op);
    assert!(message.contains(remedy), "{message}");
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn design_with_two_tops_is_an_error() {
    let text = "hw.module @a() {}\nhw.module @b() {}";
    let error = netlist("../../technologies/xc7", "canonicalize", text).unwrap_err();
    assert!(matches!(
        error,
        Error::NoSingleTop(NoSingleTop { roots: 2 })
    ));
}
