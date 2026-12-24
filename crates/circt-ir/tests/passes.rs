mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use circt_ir::{Capacity, Context, Dsps, OpKind, Sites, Xc7};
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

#[rstest]
#[case::few_dsps(Dsps(1), 0)]
#[case::more_dsps_than_sites(Dsps(1000), 1)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn cheap_multiplier_stays(#[case] dsps: Dsps, #[case] multipliers: usize) {
    let capacity = Capacity::new(Sites(100), dsps).unwrap();
    let context = Context::new(circt(), Arc::new(Xc7 { capacity }));
    let mut module = context
        .parse(
            "hw.module @top(in %a : i8, out y : i8) {
               %c = hw.constant 7 : i8
               %0 = comb.mul %a, %c : i8
               hw.output %0 : i8
             }",
        )
        .unwrap();
    module.run_passes("strength-reduce").unwrap();
    let top = module.hw_modules().next().unwrap();
    let kept = top.ops().filter(|op| op.kind == OpKind::Mul).count();
    assert_eq!(kept, multipliers);
}
