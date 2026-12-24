mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use circt_ir::Context;
use common::{circt, circt_root};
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
    let context = Context::new(circt());
    let mut module = context.parse(&text).unwrap();
    module.run_passes(pipeline(&text)).unwrap();
    file_check(&case, &module.to_text());
}
