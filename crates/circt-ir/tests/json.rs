mod common;

use circt_ir::{Context, Error, NoSingleTop};
use common::{circt, technology_in, xc7a100t};
use himbaechel_db::common::IdStringPool;
use himbaechel_db::frontend::parse_json;
use himbaechel_db::netlist::{CellInfo, Design, PortType, Property};
use rstest::rstest;

const DESIGN: &str = r#"
hw.module @counter(in %clk : i1, in %step : i1, in %load : i2, out count : i2, out busy : i1) {
  %clock = seq.to_clock %clk
  %0 = comb.extract %load from 1 : (i2) -> i1
  %next = comb.truth_table %step, %0, %state -> [false, true, true, false, false, false, true, true]
  %state = seq.firreg %next clock %clock preset 1 : i1
  %one = hw.constant 1 : i1
  %1 = comb.concat %one, %state : i1, i1
  hw.output %1, %state : i2, i1
}"#;

fn netlist(technology: &str, pipeline: &str, text: &str) -> Result<String, Error> {
    let context = Context::new(circt(), xc7a100t()).with_technology(technology_in(technology));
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
        self.pool.lookup(self.cell(cell).cell_type).unwrap()
    }

    fn parameter(&self, cell: &str, name: &str) -> &Property {
        &self.cell(cell).params[&self.pool.intern(name)]
    }

    fn pin(&self, cell: &str, port: &str) -> (PortType, &str) {
        let (cell, port) = (self.cell(cell), self.pool.intern(port));
        let net = self.design.net(cell.port_net(port).unwrap());
        let direction = cell.port_type(port).unwrap();
        (direction, self.pool.lookup(net.name).unwrap())
    }
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn mapped_design_round_trips_through_parse_json() {
    let pipeline = "legalize-registers,map-truth-tables,techmap{map=registers},\
        techmap{map=luts},canonicalize";
    let json = netlist("technologies/xc7", pipeline, DESIGN).unwrap();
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

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn initial_value_that_no_cell_takes_stays_on_the_net() {
    let text = "hw.module @top(in %clk : !seq.clock, in %d : i1, out q : i1) {
        %r = seq.firreg %d clock %clk preset 0 : i1
        hw.output %r : i1
    }";
    let pipeline = "legalize-registers,techmap{map=registers}";
    let json = netlist("technologies/fabulous", pipeline, text).unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let nets = &json["modules"]["top"]["netnames"];
    assert_eq!(nets["q"]["attributes"]["init"], "0");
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
    "$_SDFFE_PP0P_",
    "`techmap{map=registers}`"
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
    "`techmap{map=luts}`"
)]
#[case::logic(
    "canonicalize",
    "%r = comb.and %d, %e : i1",
    "comb.and",
    "`hw.module(convert-comb-to-synth),cover-luts`"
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
    let error = netlist("technologies/xc7", pipeline, &text).unwrap_err();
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
    let error = netlist("technologies/xc7", "canonicalize", text).unwrap_err();
    assert!(matches!(
        error,
        Error::NoSingleTop(NoSingleTop { roots: 2 })
    ));
}
