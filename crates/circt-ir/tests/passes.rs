mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use circt_ir::{Capacity, Context, Dsps, HwModule, OpKind, Sites, Xc7};
use common::{circt, circt_root, xc7a100t};
use rstest::rstest;

fn pipeline(case: &str) -> &str {
    case.lines()
        .next()
        .and_then(|line| line.strip_prefix("// RUN: opt --passes="))
        .and_then(|line| line.strip_suffix(" %s | FileCheck %s"))
        .expect("the first line is `// RUN: opt --passes=<pipeline> %s | FileCheck %s`")
}

fn file_check(case: &Path, output: &str) {
    let mut check = Command::new(circt_root().join("bin/FileCheck"))
        .arg(case)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = check.stdin.take().unwrap();
    input.write_all(output.as_bytes()).unwrap();
    drop(input);
    let result = check.wait_with_output().unwrap();
    let complaint = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{complaint}\n{output}");
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn pass_output_matches_its_checks(#[files("tests/passes/*/*.mlir")] case: PathBuf) {
    let text = fs::read_to_string(&case).unwrap();
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.parse(&text).unwrap();
    module.run_passes(pipeline(&text)).unwrap();
    file_check(&case, &module.to_text());
}

#[rstest]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and Z3_LIBRARY"]
fn combinational_pass_output_is_equivalent(
    #[files("tests/passes/*/*.mlir")]
    #[exclude("recover-memories|-sequential")]
    case: PathBuf,
) {
    let solver = std::env::var("Z3_LIBRARY").expect("set Z3_LIBRARY to the path of libz3.so");
    let text = fs::read_to_string(&case).unwrap();
    let context = Context::new(circt(), xc7a100t());
    let mut module = context.parse(&text).unwrap();
    module.run_passes(pipeline(&text)).unwrap();
    let mut result = tempfile::NamedTempFile::new().unwrap();
    result.write_all(module.to_text().as_bytes()).unwrap();

    for hw in module.hw_modules() {
        let name = hw.name();
        let proof = Command::new(circt_root().join("bin/circt-lec"))
            .args([case.as_path(), result.path()])
            .args([format!("--c1={name}"), format!("--c2={name}")])
            .arg(format!("--shared-libs={solver}"))
            .output()
            .unwrap();
        let verdict = String::from_utf8_lossy(&proof.stdout);
        let complaint = String::from_utf8_lossy(&proof.stderr);
        assert_eq!(verdict.trim(), "c1 == c2", "@{name}\n{complaint}");
    }
}

fn multiplications(sites: u64, dsps: u64, design: &str) -> Vec<(String, usize)> {
    let capacity = Capacity::new(Sites(sites), Dsps(dsps)).unwrap();
    let context = Context::new(circt(), Arc::new(Xc7 { capacity }));
    let mut module = context.parse(design).unwrap();
    module.run_passes("allocate-dsps").unwrap();
    let count = |hw: HwModule| hw.ops().filter(|op| op.kind == OpKind::Mul).count();
    module
        .hw_modules()
        .map(|hw| (hw.name().to_owned(), count(hw)))
        .collect()
}

#[rstest]
#[case::all_fit(1000, 4, 4)]
#[case::shortage_is_shared(800, 2, 1)]
#[case::shortage_with_many_sites(100_000, 2, 0)]
#[case::shortage_of_both(300, 2, 2)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn dsps_go_to_as_many_products_as_the_device_favours(
    #[case] sites: u64,
    #[case] dsps: u64,
    #[case] kept: usize,
) {
    let product = |index| {
        format!(
            "hw.module @m{index}(in %a : i16, in %b : i16, out y : i16) {{
               %0 = comb.mul %a, %b : i16
               hw.output %0 : i16
             }}"
        )
    };
    let design: String = (0..4).map(product).collect();
    let multiplications = multiplications(sites, dsps, &design);
    let total: usize = multiplications.iter().map(|(_, count)| count).sum();
    assert_eq!(total, kept);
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
    let context = Context::new(circt(), xc7a100t());
    let mut module = context
        .parse("hw.module @top() { hw.instance \"u\" @top() -> () }")
        .unwrap();
    let error = module.run_passes("allocate-dsps").unwrap_err().to_string();
    assert!(error.contains("instantiates itself"), "{error}");
}
