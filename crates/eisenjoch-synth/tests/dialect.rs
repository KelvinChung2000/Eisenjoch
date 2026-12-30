mod common;

use std::process::Command;

use common::circt_root;
use eisenjoch_db::dialect::{from_mlir, to_mlir, DEFINITION};
use rstest::rstest;
use serde_json::{json, Value};

fn placed_and_routed() -> Value {
    json!({"modules": {"top": {
        "settings": {"EISENJOCH_SDC": "a \"b\"\n", "EISENJOCH_REGION:left": "0,-1,2,3"},
        "attributes": {"top": 1},
        "ports": {
            "d": {"direction": "input", "bits": [2, 3]},
            "q": {"direction": "output", "bits": [4, "1"]},
        },
        "cells": {
            "a\\b é": {
                "type": "LUT2",
                "parameters": {"INIT": "0110", "K": -7},
                "attributes": {
                    "NEXTPNR_BEL": "X1Y1/A",
                    "BEL_STRENGTH": "00000000000000000000000000000010",
                    "EISENJOCH_REGION": "left",
                    "EISENJOCH_CLUSTER": "a\\b é",
                    "EISENJOCH_CONSTR_X": "00000000000000000000000000000000",
                    "EISENJOCH_CONSTR_Y": "11111111111111111111111111111111",
                    "EISENJOCH_CONSTR_Z": "00000000000000000000000000000011",
                    "EISENJOCH_CONSTR_ABS_Z": "00000000000000000000000000000001",
                },
                "port_directions": {"I0": "input", "I1": "input", "IO": "inout", "O": "output"},
                "connections": {"I0": [2], "I1": [4], "IO": [5], "O": [4]},
            },
        },
        "netnames": {
            "q": {"bits": [4], "attributes": {
                "ROUTING": "X1/w;;5",
                "EISENJOCH_CLOCK_PERIOD_PS": "00000000000000000001111101000000",
                "EISENJOCH_REGION": "left",
            }},
        },
    }}})
}

#[rstest]
#[case::custom_form(&[])]
#[case::generic_form(&["--mlir-print-op-generic"])]
#[case::after_a_pass(&["--canonicalize"])]
#[ignore = "requires CIRCT_ROOT with a CIRCT release"]
fn mlir_accepts_the_dialect_and_prints_what_we_read(#[case] flags: &[&str]) {
    let directory = tempfile::tempdir().unwrap();
    let [definition, design] = ["pnr.irdl.mlir", "design.mlir"].map(|n| directory.path().join(n));
    let text = to_mlir(&placed_and_routed()).unwrap();
    std::fs::write(&definition, DEFINITION).unwrap();
    std::fs::write(&design, &text).unwrap();
    let output = Command::new(circt_root().join("bin/mlir-opt"))
        .arg(format!("--irdl-file={}", definition.display()))
        .args(flags)
        .arg(&design)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}\n{text}");
    let printed = String::from_utf8(output.stdout).unwrap();
    assert_eq!(from_mlir(&printed), from_mlir(&text), "{printed}");
}
