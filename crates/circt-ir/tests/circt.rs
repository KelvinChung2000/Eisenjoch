mod common;

use std::fs;
use std::path::{Path, PathBuf};

use circt_ir::{
    Aggregate, Circt, ClockLevel, Constant, Context, Direction, Error, HwModule, Memory,
    MemoryRead, MemoryReadWrite, MemoryWrite, Module, OpKind, Port, Predicate, ReadUnderWrite,
    Register, Reset, ResetKind, ResidueCause, Type, Value, VerilogSources, WriteUnderWrite,
    DEFAULT_PIPELINE,
};
use common::{circt, xc7a100t};
use rstest::rstest;

fn design(name: &str, top: &str) -> VerilogSources {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmark/verilog");
    VerilogSources {
        files: vec![
            directory.join(name).with_extension("v"),
            directory.join("ram_primitives.v"),
        ],
        top: top.to_owned(),
    }
}

fn array_registers(hw: &HwModule<'_>) -> usize {
    hw.ops()
        .filter(|op| matches!(op.kind, OpKind::Register(_)))
        .filter(|op| matches!(hw.type_of(op.results[0]), Type::Array { .. }))
        .count()
}

fn residues(result: Result<Module<'_>, Error>) -> Vec<(ResidueCause, String, u32)> {
    let Err(Error::Residue(residues)) = result else {
        panic!("{:?}", result.map(|module| module.to_text()));
    };
    let place = |residue: &circt_ir::Residue| {
        let location = residue.location.clone().unwrap();
        let file = location.file.file_name().unwrap().to_str().unwrap();
        (residue.cause.clone(), file.to_owned(), location.line)
    };
    residues.as_slice().iter().map(place).collect()
}

#[test]
fn missing_prefix_is_an_error() {
    let error = unsafe { Circt::load(Path::new("/nonexistent/circt")) }
        .err()
        .unwrap();
    assert!(
        matches!(&error, Error::Prefix { path, .. } if path == Path::new("/nonexistent/circt"))
    );
}

#[rstest]
#[case("diffeq1", "diffeq_paj_convert")]
#[case("diffeq2", "diffeq_f_systemC")]
#[case("sha", "sha1")]
#[case("stereovision0", "sv_chip0_hierarchy_no_mem")]
#[case("stereovision1", "sv_chip1_hierarchy_no_mem")]
#[case("stereovision2", "sv_chip2_hierarchy_no_mem")]
#[case("blob_merge", "RLE_BlobMerging")]
#[case("mkPktMerge", "mkPktMerge")]
#[case("or1200", "or1200_flat")]
#[case("spree", "system")]
#[ignore = "requires CIRCT_ROOT and EISENJOCH_SV_ELAB"]
fn design_round_trips_to_verilog(#[case] name: &str, #[case] top: &str) {
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.import_verilog(&design(name, top)).unwrap();
    module.run_passes(DEFAULT_PIPELINE).unwrap();
    assert!(module.hw_modules().all(|hw| array_registers(&hw) == 0));

    let text = module.to_text();
    let printed_ops = text.lines().filter(|line| line.starts_with("    ")).count();
    let ops: Vec<_> = module
        .hw_modules()
        .flat_map(|hw| hw.ops().collect::<Vec<_>>())
        .collect();
    assert_eq!(ops.len(), printed_ops);
    assert!(ops
        .iter()
        .filter(|op| matches!(op.kind, OpKind::Register(_)))
        .all(|op| op.location.is_some()));

    let verilog = module.export_verilog().unwrap();
    assert!(verilog.contains(&format!("\nmodule {top}(")), "{verilog}");
}

fn import_top<'c>(context: &'c Context<'_>, ports: &str, body: &str) -> Result<Module<'c>, Error> {
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("top.v");
    fs::write(&file, format!("module top({ports});\n{body}\nendmodule\n")).unwrap();
    context.import_verilog(&VerilogSources {
        files: vec![file],
        top: "top".to_owned(),
    })
}

#[rstest]
#[case::cycle("input a, output [1:0] q", "assign q = {~q[0], q[1] & a};",
    ResidueCause::CombinationalCycle { signal: Some("q".into()) })]
#[case::two_drivers("input a, input b, output q", "assign q = a;\nassign q = b;",
    ResidueCause::MultipleDrivers { signal: "q".into() })]
#[case::inout_port("input a, inout b, output q", "assign q = a;", ResidueCause::PortType { port: "b".into() })]
#[case::set_and_reset("input c, input s, input r, input d, output reg q",
    "always @(posedge c or posedge s or posedge r) if (r) q <= 0; else if (s) q <= 1; else q <= d;",
    ResidueCause::SetAndReset { register: "q".into() })]
#[case::two_clocks("input c, input e, input [1:0] a, input [3:0] d, output [3:0] q",
    "reg [3:0] m [0:3]; initial m[0] = 1;
    always @(posedge c) m[a] <= d; always @(posedge e) m[0] <= d; assign q = m[a];",
    ResidueCause::PresetMemoryClocks { memory: "m".into() })]
#[case::power(
    "input [3:0] a, input [3:0] b, output [3:0] q",
    "assign q = a ** b;",
    ResidueCause::Power
)]
#[ignore = "requires CIRCT_ROOT and EISENJOCH_SV_ELAB"]
fn residue_names_its_cause(#[case] ports: &str, #[case] body: &str, #[case] cause: ResidueCause) {
    let context = Context::new(circt(), xc7a100t());
    let found = residues(import_top(&context, ports, body));
    assert_eq!(
        found.iter().map(|(cause, _, _)| cause).collect::<Vec<_>>(),
        [&cause]
    );
}

#[rstest]
#[case::high_impedance(
    "input a, input b, output q",
    "assign q = a ? b : 1'bz;",
    "top.v:2:20: error: high-impedance"
)]
#[case::both_edges(
    "input a, input b, output reg q",
    "always @(edge a) q <= b;",
    "top.v:2:10: error: @(edge)"
)]
#[case::unbounded_loop("input [3:0] a, output reg [3:0] q",
    "integer i;\nalways @(*) begin q = 0; i = a; while (i != 0) begin q = q + 1; i = i >> 1; end end",
    "top.v:3:33: error: unroll limit")]
#[ignore = "requires CIRCT_ROOT and EISENJOCH_SV_ELAB"]
fn rejected_source_returns_the_diagnostic(
    #[case] ports: &str,
    #[case] body: &str,
    #[case] expected: &str,
) {
    let context = Context::new(circt(), xc7a100t());
    let result = import_top(&context, ports, body).map(|module| module.to_text());
    assert!(
        matches!(&result, Err(Error::Import(text)) if text.contains(expected)),
        "{result:?}"
    );
}

#[rstest]
#[case::enable("always @(posedge c) if (e) q <= d;", &["%0 = comb.mux %e, %d, %q : i4", "%q = seq.firreg %0 clock %1 : i4"])]
#[case::synchronous_reset("always @(posedge c) if (e) q <= 5; else q <= d;",
    &["%q = seq.firreg %d clock %0 reset sync %e, %c5_i4 : i4"])]
#[case::asynchronous_reset("always @(posedge c or posedge e) if (e) q <= 5; else q <= d;",
    &["%q = seq.firreg %d clock %0 reset async %e, %c5_i4 : i4"])]
#[case::falling_edge("always @(negedge c) q <= d;",
    &["%0 = seq.to_clock %c", "%1 = seq.clock_inv %0", "%q = seq.firreg %d clock %1 : i4"])]
#[case::initial_value("initial q = 5; always @(posedge c) q <= d;", &["%q = seq.firreg %d clock %0 preset 5 : i4"])]
#[case::undefined_arm("always @(*) if (e) q = d; else q = 4'bx;", &["hw.output %d : i4"])]
#[case::undefined_bits("assign q = {2'bx, d[1:0]};", &["%0 = comb.extract %d from 0 : (i4) -> i2",
    "%1 = comb.concat %c0_i2, %0 : i2, i2"])]
#[case::nested_conditions("always @(*) if (e) q = d; else if (c) q = b; else q = 3;",
    &["%0 = comb.mux %c, %b, %c3_i4 : i4", "%1 = comb.mux %e, %d, %0 : i4"])]
#[case::black_box("ext #(.W(4), .MODE(\"fast\")) u(.a(d), .y(q));",
    &["%u.y = hw.instance \"u\" @ext.extern0<W: i32 = 4, MODE: none = \"fast\">(a: %d: i4) -> (y: i4)",
      "hw.module.extern @ext.extern0<W: i32, MODE: none>(in %a : i4, out y : i4) attributes {verilogName = \"ext\"}"])]
#[case::kept_module("kept u(.a(d), .y(q));", &["%kept$top.u_0.y = hw.instance \"kept$top.u_0\" @kept$top.u(a: %d: i4) -> (y: i4)",
    "hw.module @kept$top.u(in %a : i4, out y : i4) {"])]
#[ignore = "requires CIRCT_ROOT and EISENJOCH_SV_ELAB"]
fn construct_becomes_its_op(#[case] body: &str, #[case] expected: &[&str]) {
    let context = Context::new(circt(), xc7a100t());
    let ports = "input c, input e, input [3:0] d, input [3:0] b, output reg [3:0] q";
    let body = format!(
        "{}\nendmodule\n\
         (* blackbox *) module ext #(parameter W = 1, MODE = \"\") (input [W-1:0] a, output [W-1:0] y);\nendmodule\n\
         (* keep_hierarchy *) module kept(input [3:0] a, output [3:0] y);\nassign y = ~a;",
        body.replacen("assign q", "always @(*) q", usize::from(body.starts_with("assign")))
    );
    let mut module = import_top(&context, ports, &body).unwrap();
    module.run_passes("canonicalize").unwrap();
    let text = module.to_text();
    let missing: Vec<_> = expected.iter().filter(|op| !text.contains(**op)).collect();
    assert!(missing.is_empty(), "{missing:?} in\n{text}");
}

fn nibble(value: u64) -> Constant {
    Constant {
        width: 4,
        words: vec![value],
    }
}

#[rstest]
#[case("%r = hw.constant -1 : i130", OpKind::Constant(Constant { width: 130, words: vec![u64::MAX, u64::MAX, 3] }))]
#[case("%r = hw.aggregate_constant [1 : i4, 2 : i4] : !hw.array<2xi4>",
    OpKind::AggregateConstant(Aggregate::Elements(vec![Aggregate::Integer(nibble(1)), Aggregate::Integer(nibble(2))])))]
#[case("%r = hw.instance \"u\" @leaf(i: %d: i4) -> (o: i4)", OpKind::Instance { name: "u", module: "leaf" })]
#[case("%r = hw.struct_extract %st[\"y\"] : !hw.struct<x: i4, y: i1>", OpKind::StructExtract { field: 1 })]
#[case("%r = comb.icmp uge %d, %d : i4", OpKind::ICmp(Predicate::Uge))]
#[case("%r = comb.icmp wne %d, %d : i4", OpKind::ICmp(Predicate::WildcardNe))]
#[case("%r = comb.extract %d from 1 : (i4) -> i2", OpKind::Extract { low_bit: 1 })]
#[case("%r = comb.truth_table %en, %en -> [true, false, false, true]", OpKind::TruthTable(vec![true, false, false, true]))]
#[case("%r = seq.clock_div %clk by 3", OpKind::ClockDivider { log2_ratio: 3 })]
#[case("%r = seq.const_clock low", OpKind::ConstantClock(ClockLevel::Low))]
#[case("%r = seq.const_clock high", OpKind::ConstantClock(ClockLevel::High))]
#[case("%r = seq.firmem 1, 2, old, port_order : <4 x 4, mask 2>", OpKind::Memory(Memory {
    name: Some("r"), depth: 4, width: 4, mask_width: Some(2), read_latency: 1, write_latency: 2,
    read_under_write: ReadUnderWrite::Old, write_under_write: WriteUnderWrite::PortOrder,
}))]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn op_attributes_are_typed(#[case] op: &str, #[case] expected: OpKind<'static>) {
    let context = Context::new(circt(), xc7a100t());
    let text = format!(
        "hw.module @leaf(in %i : i4, out o : i4) {{ hw.output %i : i4 }}\n\
         hw.module @top(in %clk : !seq.clock, in %en : i1, in %d : i4, \
         in %st : !hw.struct<x: i4, y: i1>) {{ {op} }}"
    );
    let module = context.parse(&text).unwrap();
    let top = module.hw_modules().last().unwrap();
    assert_eq!(top.ops().next().unwrap().kind, expected);
    module.export_verilog().unwrap();
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn register_and_memory_operands_are_named() {
    let context = Context::new(circt(), xc7a100t());
    let module = context
        .parse(
            "hw.module @top(in %clk : !seq.clock, in %rst : i1, in %en : i1, in %d : i4, in %a : i2) {
               %f = seq.firreg %d clock %clk reset async %rst, %d preset 9 : i4
               %e = seq.compreg.ce %d, %clk, %en reset %rst, %d : i4
               %c = seq.compreg %d, %clk : i4
               %g = seq.clock_gate %clk, %en, %rst
               %m = seq.firmem 1, 1, undefined, undefined : <4 x 4, mask 2>
               %r = seq.firmem.read_port %m[%a], clock %clk enable %en : <4 x 4, mask 2>
               seq.firmem.write_port %m[%a] = %d, clock %clk mask %a : <4 x 4, mask 2>, i2
               %rw = seq.firmem.read_write_port %m[%a] = %d if %en, clock %clk : <4 x 4, mask 2>
             }",
        )
        .unwrap();
    let top = module.hw_modules().next().unwrap();
    let ports = top.ports();
    let port = |name| ports.iter().find(|port| port.name == name).unwrap().value;
    let (clock, rst, en, d, a) = (port("clk"), port("rst"), port("en"), port("d"), port("a"));
    let ops: Vec<_> = top.ops().collect();
    let memory = ops[4].results[0];
    let reset = |kind| {
        Some(Reset {
            kind,
            signal: rst,
            value: d,
        })
    };
    let register = Register {
        name: Some("c"),
        next: d,
        clock,
        enable: None,
        reset: None,
        preset: None,
    };

    let expected = [
        (
            0,
            OpKind::Register(Register {
                name: Some("f"),
                reset: reset(ResetKind::Asynchronous),
                preset: Some(nibble(9)),
                ..register.clone()
            }),
        ),
        (
            1,
            OpKind::Register(Register {
                name: Some("e"),
                enable: Some(en),
                reset: reset(ResetKind::Synchronous),
                ..register.clone()
            }),
        ),
        (2, OpKind::Register(register)),
        (
            3,
            OpKind::ClockGate {
                enable: en,
                test_enable: Some(rst),
            },
        ),
        (
            5,
            OpKind::MemoryRead(MemoryRead {
                memory,
                address: a,
                clock,
                enable: Some(en),
            }),
        ),
        (
            6,
            OpKind::MemoryWrite(MemoryWrite {
                memory,
                address: a,
                clock,
                enable: None,
                data: d,
                mask: Some(a),
            }),
        ),
        (
            7,
            OpKind::MemoryReadWrite(MemoryReadWrite {
                memory,
                address: a,
                clock,
                enable: None,
                data: d,
                write: en,
                mask: None,
            }),
        ),
    ];
    for (index, kind) in expected {
        assert_eq!(ops[index].kind, kind);
    }
    module.export_verilog().unwrap();
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn ports_carry_direction_type_and_value() {
    let context = Context::new(circt(), xc7a100t());
    let module = context
        .parse(
            "hw.module @top(in %a : i4, out o : i5, in %u : !hw.union<raw: i5, lo: i3 offset 4>, \
             in %s : !hw.array<3x!hw.struct<x: i4, c: !seq.clock>>) {
               %w = hw.union_extract %u[\"raw\"] : !hw.union<raw: i5, lo: i3 offset 4>
               hw.output %w : i5
             }",
        )
        .unwrap();
    let top = module.hw_modules().next().unwrap();
    let ports = top.ports();
    let summary: Vec<_> = ports
        .iter()
        .map(|port| (port.name, port.direction, port.ty.width()))
        .collect();
    assert_eq!(
        summary,
        [
            ("a", Direction::Input, 4),
            ("o", Direction::Output, 5),
            ("u", Direction::Input, 7),
            ("s", Direction::Input, 15),
        ]
    );
    assert_eq!(ports[1].value, top.ops().next().unwrap().results[0]);
    assert_eq!(top.type_of(ports[0].value), Type::Integer { width: 4 });
}

fn array_register(body: &str) -> String {
    format!(
        "hw.module @top(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, \
         in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {{
           {body}
           hw.output %q : i8
         }}"
    )
}

fn describe(hw: &HwModule<'_>, value: Value<'_>) -> String {
    let is_input = |port: &&Port<'_>| port.direction == Direction::Input && port.value == value;
    if let Some(port) = hw.ports().iter().find(is_input) {
        return port.name.to_owned();
    }
    let op = hw.ops().find(|op| op.results.contains(&value)).unwrap();
    let parts: Vec<_> = op.operands.iter().map(|part| describe(hw, *part)).collect();
    format!("{:?}({})", op.kind, parts.join(", "))
}

fn ports_of_the_only_memory(module: &Module<'_>) -> (Vec<String>, Vec<String>) {
    let hw = module.hw_modules().next().unwrap();
    assert_eq!(array_registers(&hw), 0);
    let memories: Vec<_> = hw
        .ops()
        .filter_map(|op| match op.kind {
            OpKind::Memory(memory) => Some((memory, op.results[0])),
            _ => None,
        })
        .collect();
    let [(memory, storage)] = memories.as_slice() else {
        panic!("{memories:?}");
    };
    let expected = Memory {
        name: Some("m"),
        depth: 4,
        width: 8,
        mask_width: None,
        read_latency: 0,
        write_latency: 1,
        read_under_write: ReadUnderWrite::Old,
        write_under_write: WriteUnderWrite::PortOrder,
    };
    assert_eq!(*memory, expected);
    let (mut reads, mut writes) = (Vec::new(), Vec::new());
    for op in hw.ops() {
        match op.kind {
            OpKind::MemoryRead(read) => {
                assert_eq!((read.memory, read.enable), (*storage, None));
                reads.push(describe(&hw, read.address));
            }
            OpKind::MemoryWrite(write) => {
                assert_eq!((write.memory, write.mask), (*storage, None));
                let guard = write
                    .enable
                    .map_or("always".to_owned(), |enable| describe(&hw, enable));
                let (address, data) = (describe(&hw, write.address), describe(&hw, write.data));
                writes.push(format!("{guard}: m[{address}] = {data}"));
            }
            _ => {}
        }
    }
    (reads, writes)
}

const READ: &str = "%q = hw.array_get %m[%y] : !hw.array<4xi8>, i2";

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn write_chain_becomes_one_port_per_write() {
    let writes = 64;
    let steps: String = (0..writes)
        .map(|step| {
            let base = if step == 0 {
                "m".to_owned()
            } else {
                format!("s{}", step - 1)
            };
            format!(
                "%c{step} = comb.extract %cs from {step} : (i{writes}) -> i1
                 %w{step} = hw.array_inject %{base}[%x], %d : !hw.array<4xi8>, i2
                 %s{step} = comb.mux %c{step}, %w{step}, %{base} : !hw.array<4xi8>\n"
            )
        })
        .collect();
    let text = format!(
        "hw.module @top(in %clk : !seq.clock, in %cs : i{writes}, in %x : i2, in %d : i8, out q : i8) {{
           {steps}
           %m = seq.firreg %s{} clock %clk : !hw.array<4xi8>
           %q = hw.array_get %m[%x] : !hw.array<4xi8>, i2
           hw.output %q : i8
         }}",
        writes - 1
    );
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.parse(&text).unwrap();
    module.run_passes("recover-memories").unwrap();
    let expected: Vec<_> = (0..writes)
        .map(|low_bit| format!("Extract {{ low_bit: {low_bit} }}(cs): m[x] = d"))
        .collect();
    assert_eq!(ports_of_the_only_memory(&module).1, expected);
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn write_tree_with_exponential_paths_stays() {
    let depth = 64;
    let steps: String = (2..depth)
        .map(|step| {
            format!(
                "%w{step} = hw.array_inject %s{}[%x], %d : !hw.array<4xi8>, i2
                 %s{step} = comb.mux %a, %s{}, %w{step} : !hw.array<4xi8>\n",
                step - 2,
                step - 1
            )
        })
        .collect();
    let body = format!(
        "%s0 = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
         %s1 = hw.array_inject %m[%y], %e : !hw.array<4xi8>, i2
         {steps}
         {READ}
         %m = seq.firreg %s{} clock %clk : !hw.array<4xi8>",
        depth - 1
    );
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.parse(&array_register(&body)).unwrap();
    let before = module.to_text();
    module.run_passes("recover-memories").unwrap();
    assert_eq!(module.to_text(), before);
}

#[derive(Debug, Default, PartialEq)]
struct Storage {
    memories: usize,
    write_ports: usize,
    registers: usize,
}

const REGISTERS: Storage = Storage {
    memories: 0,
    write_ports: 0,
    registers: 4,
};

const fn memory_with(write_ports: usize) -> Storage {
    Storage {
        memories: 1,
        write_ports,
        registers: 0,
    }
}

#[rstest]
#[case::asynchronous_clear(
    "always @(posedge clk or posedge rst)
    if (rst) begin m[0] <= 0; m[1] <= 0; m[2] <= 0; m[3] <= 0; end else if (a) m[x] <= d;",
    REGISTERS
)]
#[case::synchronous_clear(
    "always @(posedge clk)
    if (rst) begin m[0] <= 0; m[1] <= 0; m[2] <= 0; m[3] <= 0; end else if (a) m[x] <= d;",
    REGISTERS
)]
#[case::initial_contents("initial m[0] = 1; always @(posedge clk) if (a) m[x] <= d;", REGISTERS)]
#[case::constant_contents(
    "initial begin m[0] = 1; m[1] = 2; m[2] = 3; m[3] = 4; end",
    Storage::default()
)]
#[case::partial_clear(
    "always @(posedge clk) if (rst) m[0] <= 0; else if (a) m[x] <= d;",
    memory_with(2)
)]
#[case::two_ports(
    "always @(posedge clk) begin if (a) m[x] <= d; if (b) m[y] <= e; end",
    memory_with(2)
)]
#[case::exclusive_writes(
    "always @(posedge clk) if (a) m[x] <= d; else m[y] <= e;",
    memory_with(2)
)]
#[case::part_of_a_word("always @(posedge clk) if (a) m[x][3:0] <= d[3:0];", memory_with(1))]
#[ignore = "requires CIRCT_ROOT and EISENJOCH_SV_ELAB"]
fn array_becomes_a_memory_unless_it_starts_with_contents(
    #[case] body: &str,
    #[case] expected: Storage,
) {
    let context = Context::new(circt(), xc7a100t());
    let ports = "input clk, input rst, input a, input b, input [1:0] x, input [1:0] y, \
                 input [7:0] d, input [7:0] e, output [7:0] q";
    let body = format!("reg [7:0] m [0:3];\n{body}\nassign q = m[y];");
    let module = import_top(&context, ports, &body).unwrap();
    let mut found = Storage::default();
    for op in module.hw_modules().next().unwrap().ops() {
        match op.kind {
            OpKind::Memory(_) => found.memories += 1,
            OpKind::MemoryWrite(_) => found.write_ports += 1,
            OpKind::Register(_) => found.registers += 1,
            _ => {}
        }
    }
    assert_eq!(found, expected);
}

#[rstest]
#[case::parsed(
    "%m = seq.firmem 0, 1, old, port_order : <4 x 8>
    %q = seq.firmem.read_port %m[%x], clock %clk : <4 x 8>
    %r = seq.firmem.read_port %m[%y], clock %clk : <4 x 8>
    seq.firmem.write_port %m[%x] = %d, clock %clk enable %a : <4 x 8>
    seq.firmem.write_port %m[%y] = %e, clock %clk enable %b : <4 x 8>"
)]
#[case::recovered(
    "%w1 = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
    %s1 = comb.mux %a, %w1, %m : !hw.array<4xi8>
    %w2 = hw.array_inject %s1[%y], %e : !hw.array<4xi8>, i2
    %n = comb.mux %b, %w2, %s1 : !hw.array<4xi8>
    %m = seq.firreg %n clock %clk : !hw.array<4xi8>
    %q = hw.array_get %m[%x] : !hw.array<4xi8>, i2
    %r = hw.array_get %m[%y] : !hw.array<4xi8>, i2"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn export_numbers_memory_ports_in_block_order(#[case] body: &str) {
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.parse(&array_register(body)).unwrap();
    module.run_passes("recover-memories").unwrap();
    let verilog = module.export_verilog().unwrap();
    let connections: Vec<_> = verilog
        .split_once("m_ext (")
        .unwrap()
        .1
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix('.')?.split_once('('))
        .map(|(port, value)| (port.trim_end(), value.split(')').next().unwrap()))
        .filter(|(port, _)| port.ends_with("_addr") || port.ends_with("_data"))
        .filter(|(_, value)| *value != "q" && *value != "/* unused */")
        .collect();
    assert_eq!(
        connections,
        [
            ("R0_addr", "x"),
            ("R1_addr", "y"),
            ("W0_addr", "x"),
            ("W0_data", "d"),
            ("W1_addr", "y"),
            ("W1_data", "e"),
        ]
    );
}

const ADDER: &str = "hw.module @top(in %d : i4, in %clk : !seq.clock, out q : i4) {
    %zero = hw.constant 0 : i4
    %sum = comb.add %d, %zero : i4
    %q = seq.firreg %sum clock %clk : i4
    hw.output %q : i4
}";

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn passes_change_the_module() {
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.parse(ADDER).unwrap();
    module.run_passes("canonicalize,cse").unwrap();
    let kinds: Vec<_> = module
        .hw_modules()
        .next()
        .unwrap()
        .ops()
        .map(|op| op.kind)
        .collect();
    assert!(
        matches!(kinds.as_slice(), [OpKind::Register(_), OpKind::Output]),
        "{kinds:?}"
    );
}

#[rstest]
#[case::unknown_pass("no-such-pass", |error: &Error| matches!(error, Error::Passes { diagnostics, .. } if diagnostics.contains("no-such-pass")))]
#[case::leaves_sv_ops("lower-seq-to-sv", |error: &Error| matches!(error, Error::Residue(_)))]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn failed_passes_leave_the_module_unchanged(
    #[case] pipeline: &str,
    #[case] expected: fn(&Error) -> bool,
) {
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.parse(ADDER).unwrap();
    let before = module.to_text();
    let error = module.run_passes(pipeline).unwrap_err();
    assert!(expected(&error), "{error}");
    assert_eq!(module.to_text(), before);
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn rejected_text_returns_the_diagnostic() {
    let context = Context::new(circt(), xc7a100t());
    let error = context
        .parse("hw.module @top() { hw.output %q : i4 }")
        .err()
        .unwrap();
    assert!(
        matches!(&error, Error::Parse(text) if text.contains("undeclared SSA value")),
        "{error}"
    );
}
