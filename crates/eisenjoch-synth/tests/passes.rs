mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use common::fabric::{database, Bels};
use common::{
    circt, circt_root, context_in, copy_with, costs_in, seven_series, technology_in, xc7a100t, XC7,
};
use eisenjoch_synth::{
    Context, HwModule, Module, OpKind, Sites, Technology, TechnologyCosts, MAPPING_PIPELINE,
};
use rstest::rstest;

/// The technology and the pipeline of the first line of a case.
fn command(case: &str) -> (Option<&str>, &str) {
    let line = case.lines().next().unwrap_or_default();
    let options = line
        .strip_prefix("// RUN: opt ")
        .and_then(|line| line.strip_suffix(" %s | FileCheck %s"))
        .expect("the first line is `// RUN: opt <options> %s | FileCheck %s`");
    let option = |name| {
        options
            .split(' ')
            .find_map(|option| option.strip_prefix(name))
    };
    let pipeline = option("--passes=").expect("the first line has `--passes=<pipeline>`");
    (option("--technology="), pipeline)
}

fn context(technology: Option<&str>) -> Context<'static> {
    match technology {
        Some(directory) => context_in(directory),
        None => Context::new(circt(), xc7a100t()),
    }
}

fn file_check(case: &Path, output: &str) {
    let mut check = Command::new(circt_root().join("bin/FileCheck"))
        .arg(case)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("CIRCT_ROOT has FileCheck");
    let mut input = check.stdin.take().expect("the input is a pipe");
    input
        .write_all(output.as_bytes())
        .expect("FileCheck reads its input");
    drop(input);
    let result = check.wait_with_output().expect("FileCheck ends");
    let complaint = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{complaint}\n{output}");
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn pass_output_matches_its_checks(#[files("tests/passes/*/*.mlir")] case: PathBuf) {
    let text = fs::read_to_string(&case).unwrap();
    let (technology, pipeline) = command(&text);
    let context = context(technology);
    let mut module = context.parse(&text).unwrap();
    module.run_passes(pipeline).unwrap();
    file_check(&case, &module.to_text());
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and Z3_LIBRARY"]
fn combinational_pass_output_is_equivalent(
    #[files("tests/passes/*/*.mlir")]
    #[exclude(
        "-sequential|/techmap/|/legalize-registers/|/map-constructions/|/map-truth-tables/|/map-cells/|/insert-"
    )]
    case: PathBuf,
) {
    let text = fs::read_to_string(&case).unwrap();
    let (technology, pipeline) = command(&text);
    let context = context(technology);
    let mut module = context.parse(&text).unwrap();
    module.run_passes(pipeline).unwrap();
    prove(&case, &module);
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and Z3_LIBRARY"]
fn arithmetic_cells_are_equivalent(
    #[files("tests/passes/map-constructions/*.mlir")] case: PathBuf,
) {
    let text = fs::read_to_string(&case).unwrap();
    let (technology, pipeline) = command(&text);
    let mapped = context(technology);
    let mut mapped = mapped.parse(&text).unwrap();
    mapped.run_passes(pipeline).unwrap();

    let context = context(Some("tests/technologies/behavioural"));
    let mut module = context.parse(&mapped.to_text()).unwrap();
    let pipeline = "techmap{map=arithmetic},canonicalize,cse";
    module.run_passes(pipeline).unwrap();
    prove(&case, &module);
}

fn prove(case: &Path, module: &Module) {
    #[expect(
        clippy::disallowed_methods,
        reason = "only this proof reads the variable"
    )]
    let solver = std::env::var("Z3_LIBRARY").expect("set Z3_LIBRARY to the path of libz3.so");
    let mut result = tempfile::NamedTempFile::new().expect("the temporary directory is writable");
    result
        .write_all(module.to_text().as_bytes())
        .expect("the temporary directory is writable");

    for hw in module.hw_modules() {
        let name = hw.name();
        let proof = Command::new(circt_root().join("bin/circt-lec"))
            .args([case, result.path()])
            .args([format!("--c1={name}"), format!("--c2={name}")])
            .arg(format!("--shared-libs={solver}"))
            .output()
            .expect("CIRCT_ROOT has circt-lec");
        let verdict = String::from_utf8_lossy(&proof.stdout);
        let complaint = String::from_utf8_lossy(&proof.stderr);
        assert_eq!(verdict.trim(), "c1 == c2", "@{name}\n{complaint}");
    }
}

fn device(sites: usize, memory_sites: usize, dsps: usize, rams: usize) -> Arc<TechnologyCosts> {
    let database = database(&seven_series(sites, memory_sites, dsps, rams));
    let device = technology_in(XC7)
        .device(&database)
        .expect("the device fits the technology");
    Arc::new(
        costs_in(XC7)
            .with_device(device)
            .expect("the device has the cells of the costs"),
    )
}

fn multiplications(sites: usize, dsps: usize, design: &str) -> Vec<(String, usize)> {
    let context = Context::new(circt(), device(sites, sites / 4, dsps, 270));
    let context = context.with_technology(technology_in(XC7));
    let mut module = context.parse(design).expect("the design parses");
    module
        .run_passes("allocate-dsps")
        .expect("the pass succeeds");
    let count = |hw: HwModule| hw.ops().filter(|op| op.kind == OpKind::Mul).count();
    module
        .hw_modules()
        .map(|hw| (hw.name().to_owned(), count(hw)))
        .collect()
}

fn four_products() -> String {
    let product = |index| {
        format!(
            "hw.module @m{index}(in %a : i16, in %b : i16, out y : i16) {{
               %0 = comb.mul %a, %b : i16
               hw.output %0 : i16
             }}"
        )
    };
    (0..4).map(product).collect()
}

#[rstest]
#[case::all_fit(1000, 4, 4)]
#[case::shortage_is_shared(800, 2, 1)]
#[case::speed_before_balance(100_000, 4, 4)]
#[case::shortage_with_many_sites(100_000, 2, 0)]
#[case::shortage_of_both(300, 2, 2)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn dsps_go_to_as_many_products_as_the_device_favours(
    #[case] sites: usize,
    #[case] dsps: usize,
    #[case] kept: usize,
) {
    let multiplications = multiplications(sites, dsps, &four_products());
    let total: usize = multiplications.iter().map(|(_, count)| count).sum();
    assert_eq!(total, kept);
}

const MAP_MEMORIES: &str = "map-memories,techmap{map=cells},canonicalize,cse,allocate-dsps";

/// A memory that no pass has mapped counts by an estimate.
#[rstest]
#[case::fits(four_products(), (1000, 4, 270), "allocate-dsps", &[])]
#[case::fits_without_dsps(four_products(), (100_000, 2, 270), "allocate-dsps", &[])]
#[case::too_large(
    four_products(),
    (200, 2, 270),
    "allocate-dsps",
    &["of the 200 LUT sites and 2 of the 2 `DSP48E1_DSP48E1` BELs."]
)]
#[case::estimated_blocks(memories(100, (512, 32), 1), (4000, 2, 100), "allocate-dsps", &[])]
#[case::estimated_lut_rams(
    memories(100, (512, 32), 1),
    (4000, 2, 10),
    "allocate-dsps",
    &["of the 4000 LUT sites and 10 of the 10 `RAMB18E1_RAMB18E1` BELs."]
)]
#[case::mapped_blocks(memories(100, (512, 32), 1), (4000, 2, 100), MAP_MEMORIES, &[])]
#[case::mapped_blocks_and_products(
    memories(100, (512, 32), 1) + &four_products(),
    (200, 2, 100),
    MAP_MEMORIES,
    &["2 of the 2 `DSP48E1_DSP48E1` BELs", "100 of the 100 `RAMB18E1_RAMB18E1` BELs"]
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_design_that_does_not_fit_gives_a_warning(
    #[case] design: String,
    #[case] (sites, dsps, rams): (usize, usize, usize),
    #[case] pipeline: &str,
    #[case] expected: &[&str],
) {
    let context = Context::new(circt(), device(sites, sites / 4, dsps, rams));
    let context = context.with_technology(technology_in(XC7));
    let mut module = context.parse(&design).unwrap();
    let warnings = module.run_passes(pipeline).unwrap();
    assert_eq!(warnings.is_empty(), expected.is_empty(), "{warnings}");
    for expected in expected {
        assert!(warnings.contains(expected), "{warnings}");
    }
}

/// The sum is slower than each product, so the balance between LUT sites and DSPs decides.
#[rstest]
#[case::no_block_ram(0)]
#[case::most_block_rams(260)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn block_rams_do_not_change_the_balance_of_products(#[case] count_of_memories: usize) {
    let context = Context::new(circt(), device(4000, 1000, 20, 270));
    let context = context.with_technology(technology_in(XC7));
    let sum = "hw.module @sum(in %a : i600, in %b : i600, out y : i600) {
        %0 = comb.add %a, %b : i600
        hw.output %0 : i600
    }";
    let design = memories(count_of_memories, (512, 32), 1) + &four_products() + sum;
    let mut module = context.parse(&design).unwrap();
    module.run_passes(MAP_MEMORIES).unwrap();
    let mapped = module.to_text();
    assert_eq!(mapped.matches("comb.mul").count(), 3, "{mapped}");
}

/// The words of 64 x 16 bits take half a LUT site for each flip-flop.
#[rstest]
#[case::estimated_block("canonicalize", (512, 32), (0, 0, 1))]
#[case::mapped_block("map-memories", (512, 32), (0, 0, 1))]
#[case::mapped_lut_ram("map-memories", (64, 3), (4, 4, 0))]
#[case::lut_ram_after_techmap("map-memories,techmap{map=cells}", (64, 3), (4, 4, 0))]
#[case::registers("map-memories-to-registers", (64, 16), (512, 0, 0))]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn the_resources_of_a_design_include_its_memories(
    #[case] pipeline: &str,
    #[case] words: (usize, usize),
    #[case] (sites, memory_sites, blocks): (u64, u64, u64),
) {
    let context = context(Some(XC7));
    let mut module = context.parse(&memories(1, words, 1)).unwrap();
    module.run_passes(pipeline).unwrap();
    let used = module.resources().unwrap();
    assert!(used.sites >= Sites(sites), "{used:?}");
    assert_eq!(
        (used.memory_sites, used.blocks.total()),
        (Sites(memory_sites), blocks)
    );
}

/// Half of the DSPs is a large share, so a product takes one only on a slow path. The sum of
/// 256 bits is as slow as a product in LUTs behind a register.
#[rstest]
#[case::register("%q = seq.firreg %d clock %c : i16", 0)]
#[case::lut_ram(
    "%m = seq.firmem 0, 1, undefined, undefined : <64 x 16>
     %q = seq.firmem.read_port %m[%from], clock %c : <64 x 16>
     seq.firmem.write_port %m[%a] = %d, clock %c : <64 x 16>",
    1
)]
#[case::block_ram(
    "%m = seq.firmem 1, 1, undefined, undefined : <512 x 72>
     %word = seq.firmem.read_port %m[%i], clock %c : <512 x 72>
     %q = comb.extract %word from 0 : (i72) -> i16
     %rest = comb.extract %word from 16 : (i72) -> i56
     hw.instance \"rest\" @use(d: %rest: i56) -> ()
     %wide = comb.replicate %i : (i9) -> i72
     seq.firmem.write_port %m[%i] = %wide, clock %c : <512 x 72>",
    1
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_product_counts_the_delay_of_the_memory_in_front(#[case] source: &str, #[case] kept: usize) {
    let context = Context::new(circt(), device(100_000, 25_000, 2, 1000));
    let context = context.with_technology(technology_in(XC7));
    let design = format!(
        "hw.module.extern @use(in %d : i56)
         hw.module @top(in %c : !seq.clock, in %a : i6, in %b : i16, in %d : i16, in %i : i9,
                        in %l : i256, in %r : i256, out y : i16, out s : i256) {{
           %from = seq.firreg %a clock %c : i6
           {source}
           %y = comb.mul %q, %b : i16
           %s = comb.add %l, %r : i256
           hw.output %y, %s : i16, i256
         }}"
    );
    let mut module = context.parse(&design).unwrap();
    module.run_passes(MAP_MEMORIES).unwrap();
    let mapped = module.to_text();
    assert_eq!(mapped.matches("comb.mul").count(), kept, "{mapped}");
}

#[rstest]
#[case::one_product(1, 1)]
#[case::long_sum(64, 0)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn a_sum_becomes_a_dsp_cascade_only_without_a_slower_path(
    #[case] products: usize,
    #[case] kept: usize,
) {
    let each = |part: &dyn Fn(usize) -> String, separator| {
        (0..products).map(part).collect::<Vec<_>>().join(separator)
    };
    let design = format!(
        "hw.module @sum(in %clk : !seq.clock, in %start : i16, {inputs}, out y : i16) {{
           {products}
           %sum = comb.add %start, {terms} : i16
           %total = seq.firreg %sum clock %clk : i16
           hw.output %total : i16
         }}",
        inputs = each(&|i| format!("in %a{i} : i16, in %b{i} : i16"), ", "),
        products = each(
            &|i| {
                format!(
                    "%p{i} = comb.mul %a{i}, %b{i} : i16
                     %r{i} = seq.firreg %p{i} clock %clk : i16"
                )
            },
            "\n"
        ),
        terms = each(&|i| format!("%r{i}"), ", "),
    );
    let expected = [("sum".to_owned(), kept)];
    assert_eq!(multiplications(1_000_000, 1000, &design), expected);
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn each_instance_takes_its_own_dsps() {
    let design = "
        hw.module @top(in %a : i16, in %b : i16, out x : i16, out y : i16) {
          %0 = comb.mul %a, %b : i16
          %1 = hw.instance \"u0\" @child(a: %0: i16, b: %b: i16) -> (y: i16)
          %2 = hw.instance \"u1\" @child(a: %1: i16, b: %b: i16) -> (y: i16)
          %3 = hw.instance \"u2\" @child(a: %2: i16, b: %b: i16) -> (y: i16)
          hw.output %0, %3 : i16, i16
        }
        hw.module private @child(in %a : i16, in %b : i16, out y : i16) {
          %0 = comb.mul %a, %b : i16
          hw.output %0 : i16
        }";
    let kept = [("top".to_owned(), 1), ("child".to_owned(), 0)];
    assert_eq!(multiplications(1000, 3, design), kept);
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn recursive_instances_are_an_error() {
    let context = context(Some(XC7));
    let mut module = context
        .parse("hw.module @top() { hw.instance \"u\" @top() -> () }")
        .unwrap();
    let error = module.run_passes("allocate-dsps").unwrap_err().to_string();
    assert!(error.contains("instantiates itself"), "{error}");
}

const FAULTY: Option<&str> = Some("tests/technologies/faulty");

#[rstest]
#[case::no_technology(None, "techmap{map=endless}", "The pass needs a technology.")]
#[case::no_option(FAULTY, "techmap", "The pass needs the option `map`.")]
#[case::unknown_option(FAULTY, "techmap{step=a}", "The pass has no option `step=a`.")]
#[case::unknown_map(
    FAULTY,
    "techmap{map=a}",
    "Use one of these: cells, endless, unknown, variable."
)]
#[case::endless(
    FAULTY,
    "techmap{map=endless}",
    "The templates for `$__CELL` lead to new"
)]
#[case::variable(
    FAULTY,
    "techmap{map=variable}",
    "`_TECHMAP_FAIL_` of template `$__CELL`"
)]
#[case::unknown_cell(FAULTY, "techmap{map=unknown}", "MISSING")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_techmap_that_cannot_finish_is_an_error(
    #[case] technology: Option<&str>,
    #[case] pipeline: &str,
    #[case] expected: &str,
) {
    let context = context(technology);
    let design = "
        hw.module.extern @cell(in %a \"A\" : i1, out \"Y\" : i1) attributes {verilogName = \"$__CELL\"}
        hw.module @top(in %a : i1, out y : i1) {
          %0 = hw.instance \"u\" @cell(A: %a: i1) -> (Y: i1)
          hw.output %0 : i1
        }";
    let mut module = context.parse(design).unwrap();
    let error = module.run_passes(pipeline).unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::no_cell_for_two_write_clocks(
    "map-memories",
    "0, 1",
    "%e",
    "No memory cell of the technology fits `m`"
)]
#[case::two_write_clocks("map-memories-to-registers", "0, 1", "%e", "Registers cannot hold `m`")]
#[case::read_latency("map-memories", "2, 1", "%c", "Memory `m` has a read latency above 1")]
#[case::write_latency("map-memories", "0, 2", "%c", "a write latency other than 1")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn a_memory_that_the_pass_cannot_map_is_an_error(
    #[case] pass: &str,
    #[case] latencies: &str,
    #[case] clock: &str,
    #[case] expected: &str,
) {
    let context = context(Some("../../technologies/fabulous"));
    let design = format!(
        "hw.module @top(in %c : !seq.clock, in %e : !seq.clock, in %a : i5, in %d : i4, out q : i4) {{
           %m = seq.firmem {latencies}, old, port_order : <32 x 4>
           %0 = seq.firmem.read_port %m[%a], clock %c : <32 x 4>
           seq.firmem.write_port %m[%a] = %d, clock %c : <32 x 4>
           seq.firmem.write_port %m[%a] = %d, clock {clock} : <32 x 4>
           hw.output %0 : i4
         }}"
    );
    let mut module = context.parse(&design).unwrap();
    let error = module.run_passes(pass).unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::no_asynchronous_reset(
    "reset async %s, %one",
    "`state` needs a flip-flop with an asynchronous reset to 1, and the technology"
)]
#[case::no_asynchronous_reset_with_preset(
    "reset async %s, %one preset 0",
    "`state` needs a flip-flop with an asynchronous reset to 1 and the initial value 0"
)]
#[case::asynchronous_load("reset async %s, %d", "`state` loads a value that is not constant")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn a_register_that_logic_cannot_emulate_is_an_error(#[case] reset: &str, #[case] expected: &str) {
    let context = context(Some("../../technologies/fabulous"));
    let design = format!(
        "hw.module @top(in %clk : !seq.clock, in %d : i1, in %s : i1, out q : i1) {{
           %one = hw.constant 1 : i1
           %state = seq.firreg %d clock %clk {reset} : i1
           hw.output %state : i1
         }}"
    );
    let mut module = context.parse(&design).unwrap();
    let error = module
        .run_passes("legalize-registers")
        .unwrap_err()
        .to_string();
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn a_name_that_verilog_escapes_survives_the_export() {
    let context = context(Some("../../technologies/fabulous"));
    let design = "
        hw.module @top(in %clk : !seq.clock, in %d : i1, out q : i1) {
          %state = seq.firreg %d clock %clk : i1
          hw.output %state : i1
        }";
    let mut module = context.parse(design).unwrap();
    module.run_passes("legalize-registers").unwrap();
    let verilog = module.export_verilog().unwrap();
    assert!(verilog.contains("\\$flip_flop  #("), "{verilog}");
}

#[rstest]
#[case::logic("comb.xor %a, %0 : i1", true)]
#[case::register("seq.firreg %a_next clock %clk : i1", false)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn only_a_loop_without_a_register_is_an_error(#[case] operation: &str, #[case] fails: bool) {
    let design = format!(
        "hw.module @loop(in %clk : !seq.clock, in %a : i1, out y : i1) {{
           %0 = {operation}
           %a_next = comb.xor %a, %0 : i1
           hw.output %0 : i1
         }}"
    );
    let context = context(Some("../../technologies/xc7"));
    let mut module = context.parse(&design).unwrap();
    let error = module.run_passes("cover-luts").err();
    let is_loop = |error: eisenjoch_synth::Error| error.to_string().contains("closes on itself");
    assert_eq!(error.is_some_and(is_loop), fails);
}

/// A module with memories of 64 bits and with rows of 32 registers, which `top` holds
/// `instances` times.
fn memories_and_rows(memories: usize, latency: u32, rows: usize, instances: usize) -> String {
    let memories = (0..memories).map(|at| {
        format!(
            "%m{at} = seq.firmem {latency}, 1, undefined, undefined : <64 x 1>
             %r{at} = seq.firmem.read_port %m{at}[%a], clock %c : <64 x 1>
             seq.firmem.write_port %m{at}[%b] = %d, clock %c enable %e : <64 x 1>
             hw.instance \"o{at}\" @use(d: %r{at}: i1) -> ()\n"
        )
    });
    let rows = (0..rows).map(|row| {
        let stages = (1..32).map(|stage| {
            let before = stage - 1;
            format!("%s{row}_{stage} = seq.firreg %s{row}_{before} clock %c : i1\n")
        });
        let stages: String = stages.collect();
        format!(
            "%d{row} = comb.extract %w from {row} : (i8) -> i1
             %s{row}_0 = seq.firreg %d{row} clock %c : i1
             {stages}hw.instance \"t{row}\" @use(d: %s{row}_31: i1) -> ()\n"
        )
    });
    let inputs = [
        ("c", "!seq.clock"),
        ("e", "i1"),
        ("a", "i6"),
        ("b", "i6"),
        ("d", "i1"),
        ("w", "i8"),
    ];
    let ports = inputs
        .map(|(name, ty)| format!("in %{name} : {ty}"))
        .join(", ");
    let values = inputs
        .map(|(name, ty)| format!("{name}: %{name}: {ty}"))
        .join(", ");
    let copies = (0..instances).map(|at| format!("hw.instance \"u{at}\" @part({values}) -> ()\n"));
    format!(
        "hw.module.extern @use(in %d : i1)
         hw.module @top({ports}) {{ {} }}
         hw.module private @part({ports}) {{ {}{} }}",
        copies.collect::<String>(),
        memories.collect::<String>(),
        rows.collect::<String>(),
    )
}

/// The memories and the cells whose name contains `name`.
fn count(text: &str, name: &str) -> usize {
    let lines = text.lines().map(str::trim_start);
    let lines = lines.filter(|line| line.contains("hw.instance") || line.contains("seq.firmem "));
    lines.filter(|line| line.contains(name)).count()
}

/// A LUT RAM takes two LUT sites, and a shift register takes one.
#[rstest]
#[case::memories_fit((3, 1), 0, 1, 6, [3, 0, 0, 0])]
#[case::block_ram_takes_the_rest((3, 1), 0, 1, 5, [2, 1, 0, 0])]
#[case::each_instance_takes_sites((1, 1), 0, 2, 3, [0, 1, 0, 0])]
#[case::registers_take_the_rest((3, 0), 0, 1, 5, [2, 0, 1, 0])]
#[case::rows_fit((0, 0), 3, 1, 3, [0, 0, 0, 3])]
#[case::flip_flops_take_the_rest((0, 0), 3, 1, 2, [0, 0, 0, 2])]
#[case::rows_take_what_memories_leave((2, 1), 3, 1, 5, [2, 0, 0, 1])]
#[case::rows_in_each_instance((1, 1), 2, 2, 7, [1, 0, 0, 1])]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn memories_and_shift_registers_share_the_lut_sites_with_a_memory(
    #[case] (memories, latency): (usize, u32),
    #[case] rows: usize,
    #[case] instances: usize,
    #[case] memory_sites: usize,
    #[case] expected: [usize; 4],
) {
    let context = Context::new(circt(), device(10_000, memory_sites, 20, 270));
    let context = context.with_technology(technology_in(XC7));
    let design = memories_and_rows(memories, latency, rows, instances);
    let mut module = context.parse(&design).unwrap();
    module.run_passes("map-memories").unwrap();
    let mapped = module.to_text();
    module
        .run_passes("techmap{map=cells},canonicalize,cse,map-shift-registers")
        .unwrap();
    let shifted = module.to_text();
    let counts = [
        count(&mapped, "$lut_ram"),
        count(&mapped, "$block_ram"),
        count(&mapped, "seq.firmem "),
        count(&shifted, "$shift_register"),
    ];
    assert_eq!(counts, expected, "{mapped}\n{shifted}");
}

/// A module with memories of `depth` words of `width` bits, which `top` holds `instances`
/// times.
fn memories(count: usize, (depth, width): (usize, usize), instances: usize) -> String {
    let address = depth.ilog2();
    let ports = [
        ("c", "!seq.clock".to_owned()),
        ("e", "i1".to_owned()),
        ("a", format!("i{address}")),
        ("b", format!("i{address}")),
        ("d", format!("i{width}")),
    ];
    let inputs = ports.each_ref();
    let inputs = inputs.map(|(name, ty)| format!("in %{name} : {ty}"));
    let values = ports.map(|(name, ty)| format!("{name}: %{name}: {ty}"));
    let (inputs, values) = (inputs.join(", "), values.join(", "));
    let memories = (0..count).map(|at| {
        format!(
            "%m{at} = seq.firmem 1, 1, undefined, undefined : <{depth} x {width}>
             %r{at} = seq.firmem.read_port %m{at}[%a], clock %c : <{depth} x {width}>
             seq.firmem.write_port %m{at}[%b] = %d, clock %c enable %e : <{depth} x {width}>
             hw.instance \"o{at}\" @use(d: %r{at}: i{width}) -> ()\n"
        )
    });
    let copies = (0..instances).map(|at| format!("hw.instance \"u{at}\" @part({values}) -> ()\n"));
    format!(
        "hw.module.extern @use(in %d : i{width})
         hw.module @top({inputs}) {{ {} }}
         hw.module private @part({inputs}) {{ {} }}",
        copies.collect::<String>(),
        memories.collect::<String>(),
    )
}

const BIT: (usize, usize) = (64, 1);
/// Words that one cell with two blocks holds.
const WIDE: (usize, usize) = (512, 72);

#[rstest]
#[case::blocks_fit((3, BIT, 1), (100, 1, 3), [0, 3, 0])]
#[case::registers_take_the_rest((3, BIT, 1), (100, 1, 2), [0, 2, 1])]
#[case::lut_rams_take_the_rest((5, BIT, 1), (4, 4, 4), [1, 4, 0])]
#[case::each_instance_takes_blocks((2, BIT, 2), (100, 1, 3), [0, 1, 1])]
#[case::no_block_for_each_instance((1, BIT, 2), (100, 1, 1), [0, 0, 1])]
#[case::a_shape_of_two_blocks((2, WIDE, 1), (900, 900, 3), [192, 1, 0])]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn memories_take_no_more_blocks_than_the_device_has(
    #[case] (count_of_memories, words, instances): (usize, (usize, usize), usize),
    #[case] (sites, memory_sites, rams): (usize, usize, usize),
    #[case] expected: [usize; 3],
) {
    let context = Context::new(circt(), device(sites, memory_sites, 20, rams));
    let context = context.with_technology(technology_in(XC7));
    let design = memories(count_of_memories, words, instances);
    let mut module = context.parse(&design).unwrap();
    module.run_passes("map-memories").unwrap();
    let mapped = module.to_text();
    let counts = ["$lut_ram", "$block_ram", "seq.firmem "].map(|name| count(&mapped, name));
    assert_eq!(counts, expected, "{mapped}");
}

/// Modules with one memory for each of their sizes, which is a depth and a width.
fn modules_with_memories(modules: &[Vec<(usize, usize)>]) -> String {
    let module = |(at, sizes): (usize, &Vec<(usize, usize)>)| {
        let ports = (0..).zip(sizes).map(|(at, (depth, width))| {
            let address = depth.ilog2();
            format!(
                "in %a{at} : i{address}, in %b{at} : i{address}, in %d{at} : i{width}, out q{at} : i{width}, "
            )
        });
        let memories = (0..).zip(sizes).map(|(at, (depth, width))| {
            format!(
                "%m{at} = seq.firmem 1, 1, undefined, undefined : <{depth} x {width}>
                 %r{at} = seq.firmem.read_port %m{at}[%a{at}], clock %c : <{depth} x {width}>
                 seq.firmem.write_port %m{at}[%b{at}] = %d{at}, clock %c enable %e : <{depth} x {width}>\n"
            )
        });
        let names: Vec<_> = (0..sizes.len()).map(|at| format!("%r{at}")).collect();
        let types: Vec<_> = sizes.iter().map(|(_, width)| format!("i{width}")).collect();
        format!(
            "hw.module @m{at}({}in %c : !seq.clock, in %e : i1) {{ {} hw.output {} : {} }}\n",
            ports.collect::<String>(),
            memories.collect::<String>(),
            names.join(", "),
            types.join(", "),
        )
    };
    modules.iter().enumerate().map(module).collect()
}

/// The last two blocks can hold `WIDE`, which fits nowhere else, or `BIT`, which also fits
/// in registers.
#[rstest]
#[case::in_one_module(vec![vec![BIT, WIDE]])]
#[case::in_one_module_and_first(vec![vec![WIDE, BIT]])]
#[case::in_a_later_module(vec![vec![BIT], vec![WIDE]])]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn the_largest_memory_is_the_first_to_take_blocks(#[case] modules: Vec<Vec<(usize, usize)>>) {
    let context = Context::new(circt(), device(900, 1, 20, 2));
    let context = context.with_technology(technology_in(XC7));
    let mut module = context.parse(&modules_with_memories(&modules)).unwrap();
    let estimated = module.resources().unwrap().blocks;
    module.run_passes("map-memories").unwrap();
    let mapped = module.to_text();
    let counts = ["$lut_ram", "$block_ram", "seq.firmem "].map(|name| count(&mapped, name));
    assert_eq!(counts, [0, 1, 1], "{mapped}");
    assert_eq!(estimated, module.resources().unwrap().blocks);
}

/// Registers can hold the larger memory, but only a block has two write clocks.
#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_memory_that_only_a_block_can_hold_comes_before_a_larger_one() {
    let context = Context::new(circt(), device(900, 1, 20, 1));
    let context = context.with_technology(technology_in(XC7));
    let two_clocks = "hw.module @two_clocks(in %c : !seq.clock, in %k : !seq.clock, in %e : i1,
                                            in %a : i6, in %b : i6, in %d : i1, out q : i1) {
        %m = seq.firmem 1, 1, undefined, undefined : <64 x 1>
        %r = seq.firmem.read_port %m[%a], clock %c : <64 x 1>
        seq.firmem.write_port %m[%a] = %d, clock %c enable %e : <64 x 1>
        seq.firmem.write_port %m[%b] = %d, clock %k enable %e : <64 x 1>
        hw.output %r : i1
    }";
    let design = modules_with_memories(&[vec![(64, 2)]]) + two_clocks;
    let mut module = context.parse(&design).unwrap();
    module.run_passes("map-memories").unwrap();
    let mapped = module.to_text();
    let counts = ["$lut_ram", "$block_ram", "seq.firmem "].map(|name| count(&mapped, name));
    assert_eq!(counts, [0, 1, 1], "{mapped}");
}

/// A technology whose multipliers and memories are the same blocks.
#[rstest]
#[case::enough(3, [2, 1])]
#[case::memories_come_first(2, [2, 0])]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn products_take_the_blocks_that_memories_leave(
    #[case] blocks: usize,
    #[case] expected: [usize; 2],
) {
    let directory = copy_with("tests/technologies/one-of-each", |file, text| match file {
        "cells.v" => text.replace("bel = \"MUL16\"", "bel = \"RAM1K16\""),
        _ => text,
    });
    let technology = Arc::new(Technology::load(directory.path()).unwrap());
    let bels = [
        Bels::new("LUT4", 24_000).linked("CO", "CI", 64),
        Bels::new("RAM1K16", blocks),
    ];
    let device = technology.device(&database(&bels)).unwrap();
    let costs = TechnologyCosts::measure(circt(), &technology, device).unwrap();
    let context = Context::new(circt(), Arc::new(costs)).with_technology(technology);
    let product = "hw.module @product(in %a : i16, in %b : i16, out y : i16) {
        %y = comb.mul %a, %b : i16
        hw.output %y : i16
    }";
    let design = memories(2, (1024, 16), 1) + product;
    let mut module = context.parse(&design).unwrap();
    module.run_passes(MAP_MEMORIES).unwrap();
    let mapped = module.to_text();
    let taken = [
        count(&mapped, "@RAM1K16"),
        mapped.matches("comb.mul").count(),
    ];
    assert_eq!(taken, expected, "{mapped}");
}

#[rstest]
#[case::lut_sites(memories_and_rows(2, 0, 0, 1), (20, 3, 270), "finds 1 of the 3 LUT sites")]
#[case::blocks(memories(2, BIT, 1), (20, 1, 1), "0 of the 1 `RAMB18E1_RAMB18E1` BELs free")]
#[case::each_instance(memories(1, BIT, 2), (20, 1, 1), "0 of the 1 `RAMB18E1_RAMB18E1` BELs free")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_memory_that_nothing_can_hold_is_an_error(
    #[case] design: String,
    #[case] (sites, memory_sites, rams): (usize, usize, usize),
    #[case] expected: &str,
) {
    let context = Context::new(circt(), device(sites, memory_sites, 20, rams));
    let context = context.with_technology(technology_in(XC7));
    let mut module = context.parse(&design).unwrap();
    let error = module.run_passes("map-memories").unwrap_err().to_string();
    assert!(error.contains("does not fit the device"), "{error}");
    assert!(error.contains(expected), "{error}");
}

const PRODUCT: &str = "MUL16";
const RAM: &str = "RAM1K16";

/// A design with a product, a sum and a memory goes to the cells that the device has. A
/// name that the cell file gets wrong looks like an absent BEL.
#[rstest]
#[case::all_blocks(&[PRODUCT, RAM], &[], [1, 1], &[])]
#[case::no_multiplier(&[RAM], &[], [0, 1], &["no `MUL16` BEL for the cell `$multiplier`"])]
#[case::no_block_ram(&[PRODUCT], &[], [1, 0], &["no `RAM1K16` BEL for the cell `$block_ram`"])]
#[case::no_blocks(&[], &[], [0, 0], &["`$block_ram`", "`$multiplier`"])]
#[case::wrong_name(
    &[PRODUCT, RAM],
    &[("cells.v", "bel = \"MUL16\"", "bel = \"MUL_16\"")],
    [0, 1],
    &["no `MUL_16` BEL"]
)]
#[case::one_shape(
    &[PRODUCT, RAM],
    &[
        ("technology.toml", "_ram_map.v\"\n", "_ram_map.v\"\nshapes = [{ LARGE = 0 }, { LARGE = 1 }]\n"),
        ("cells/block_ram.v", "$block_ram", "$block_ram #(parameter LARGE = 0)"),
        ("cells/block_ram_map.v", "$block_ram", "$block_ram #(parameter LARGE = 0)"),
        ("cells/block_ram_map.v", "RAM1K16", "if (LARGE) RAM2K16 other (.C(CLK)); else RAM1K16"),
        ("cells.v", "(* blackbox *)\nmodule DFFE", "(* blackbox, bel = \"RAM2K16\" *)
          module RAM2K16 (input C); endmodule (* blackbox *) module DFFE"),
    ],
    [1, 1],
    &["no `RAM2K16` BEL for some shapes of the cell `$block_ram`"]
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_cell_whose_bel_the_device_lacks_is_not_used(
    #[case] blocks: &[&'static str],
    #[case] changes: &[(&str, &str, &str)],
    #[case] expected: [usize; 2],
    #[case] expected_warnings: &[&str],
) {
    let directory = copy_with("tests/technologies/one-of-each", |file, text| {
        let changes = changes.iter().filter(|(changed, ..)| *changed == file);
        changes.fold(text, |text, (_, old, new)| {
            assert!(text.contains(old), "{file} lacks {old}");
            text.replace(old, new)
        })
    });
    let technology = Arc::new(Technology::load(directory.path()).unwrap());
    let mut bels = vec![Bels::new("LUT4", 10_000).linked("CO", "CI", 64)];
    bels.extend(blocks.iter().map(|bel| Bels::new(bel, 1000)));
    let device = technology.device(&database(&bels)).unwrap();
    let costs = TechnologyCosts::measure(circt(), &technology, device).unwrap();
    let context = Context::new(circt(), Arc::new(costs)).with_technology(technology);
    let design = "
        hw.module @top(in %c : !seq.clock, in %e : i1, in %a : i16, in %b : i16, out y : i16) {
          %from = comb.extract %a from 0 : (i16) -> i9
          %to = comb.extract %b from 0 : (i16) -> i9
          %m = seq.firmem 1, 1, undefined, undefined : <512 x 16>
          %word = seq.firmem.read_port %m[%from], clock %c : <512 x 16>
          seq.firmem.write_port %m[%to] = %a, clock %c enable %e : <512 x 16>
          %product = comb.mul %word, %b : i16
          %y = comb.add %product, %a : i16
          hw.output %y : i16
        }";
    let mut module = context.parse(design).unwrap();
    let warnings = module.run_passes(MAPPING_PIPELINE).unwrap();
    let warnings: Vec<_> = warnings.lines().collect();
    assert_eq!(warnings.len(), expected_warnings.len(), "{warnings:?}");
    for (warning, expected) in warnings.iter().zip(expected_warnings) {
        assert!(warning.contains(expected), "{warning}");
    }
    let netlist = module.to_text();
    assert_eq!(
        [PRODUCT, RAM].map(|cell| count(&netlist, &format!("@{cell}"))),
        expected,
        "{netlist}"
    );
    module.export_json().unwrap();
}

/// The passes also work alone, without `allocate-dsps` in front.
#[rstest]
#[case::product("map-cells", "%y = comb.mul %a, %b : i16", "comb.mul")]
#[case::memory(
    "map-memories,map-memories-to-registers",
    "%m = seq.firmem 0, 1, undefined, undefined : <16 x 16>
     %s = comb.extract %b from 0 : (i16) -> i4
     %y = seq.firmem.read_port %m[%s], clock %c : <16 x 16>
     seq.firmem.write_port %m[%s] = %a, clock %c : <16 x 16>",
    "seq.firmem"
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_pass_builds_logic_where_the_device_has_no_block(
    #[case] pipeline: &str,
    #[case] body: &str,
    #[case] replaced: &str,
) {
    let technology = technology_in("tests/technologies/one-of-each");
    let bels = Bels::new("LUT4", 10_000).linked("CO", "CI", 64);
    let device = technology.device(&database(&[bels])).unwrap();
    let costs = TechnologyCosts::measure(circt(), &technology, device).unwrap();
    let context = Context::new(circt(), Arc::new(costs)).with_technology(technology);
    let design = format!(
        "hw.module @top(in %c : !seq.clock, in %a : i16, in %b : i16, out y : i16) {{
           {body}
           hw.output %y : i16
         }}"
    );
    let mut module = context.parse(&design).unwrap();
    module.run_passes(pipeline).unwrap();
    let mapped = module.to_text();
    assert!(!mapped.contains(replaced), "{mapped}");
}
