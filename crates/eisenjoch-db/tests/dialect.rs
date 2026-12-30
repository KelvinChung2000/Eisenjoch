use eisenjoch_db::dialect::{from_mlir, to_mlir, OpFault, ReadError, WriteError};
use rstest::rstest;
use serde_json::{json, Value};

fn netlist() -> Value {
    json!({"modules": {"top": {
        "settings": {"EISENJOCH_SDC": "create_clock \"c\"\n", "EISENJOCH_REGION:left": "0,-1,2,3;4,4,5,5"},
        "attributes": {"top": "00000000000000000000000000000001"},
        "ports": {
            "d": {"direction": "input", "bits": [2, 3]},
            "q": {"direction": "output", "bits": [4, "1"]},
            "io": {"direction": "inout", "bits": [5]},
        },
        "cells": {
            "a\\b é": {
                "type": "LUT4",
                "parameters": {"INIT": "0110", "K": 7, "MODE": "0110 ", "NAME": "x y"},
                "attributes": {
                    "keep": "1",
                    "NEXTPNR_BEL": "X1Y1/A",
                    "BEL_STRENGTH": "00000000000000000000000000000010",
                    "EISENJOCH_REGION": "left",
                    "EISENJOCH_CLUSTER": "a\\b é",
                    "EISENJOCH_CONSTR_X": "00000000000000000000000000000000",
                    "EISENJOCH_CONSTR_Y": "11111111111111111111111111111111",
                    "EISENJOCH_CONSTR_Z": "00000000000000000000000000000011",
                    "EISENJOCH_CONSTR_ABS_Z": "00000000000000000000000000000001",
                },
                "port_directions": {
                    "I[0]": "input", "I[1]": "input", "I[2]": "input", "I[3]": "input",
                    "IO": "inout", "O": "output",
                },
                "connections": {
                    "I[0]": [2], "I[1]": ["0"], "I[2]": ["x"], "I[3]": [4], "IO": [5], "O": [4],
                },
            },
        },
        "netnames": {
            "q": {"bits": [4], "attributes": {
                "ROUTING": "X1/w;;5;X1/v;X1/v/w;2",
                "EISENJOCH_CLOCK_PERIOD_PS": "00000000000000000001111101000000",
                "EISENJOCH_REGION": "left",
            }},
            "alias": {"bits": [3, 4], "attributes": {}},
        },
    }}})
}

fn renumbered(json: &Value) -> anyhow::Result<Value> {
    Ok(from_mlir(&to_mlir(json)?)?)
}

fn routes_in_order(mut json: Value) -> Value {
    let net = json.pointer_mut("/modules/top/netnames/q/attributes/ROUTING");
    if let Some(Value::String(routing)) = net {
        let fields: Vec<&str> = routing.split(';').collect();
        let mut wires: Vec<_> = fields.chunks(3).map(|wire| wire.join(";")).collect();
        wires.sort();
        *routing = wires.join(";");
    }
    json
}

#[test]
fn a_netlist_survives_the_dialect() {
    let read = renumbered(&netlist()).unwrap();
    let shape = |json: &Value, path: &str| json.pointer(path).unwrap().clone();
    for path in [
        "/modules/top/settings",
        "/modules/top/attributes",
        "/modules/top/cells/a\\b é/parameters",
        "/modules/top/cells/a\\b é/attributes",
        "/modules/top/cells/a\\b é/port_directions",
        "/modules/top/netnames/q/attributes",
    ] {
        let (read, written) = (routes_in_order(read.clone()), routes_in_order(netlist()));
        assert_eq!(shape(&read, path), shape(&written, path), "{path}");
    }
    assert_eq!(
        renumbered(&read).unwrap(),
        read,
        "the second pass changes nothing"
    );
}

#[test]
fn connections_keep_their_nets() {
    let read = renumbered(&netlist()).unwrap();
    let bit = |path: &str| read.pointer(&format!("/modules/top/{path}")).unwrap();
    let pins = "cells/a\\b é/connections";
    let same = [
        ("ports/d/bits/0".to_owned(), format!("{pins}/I[0]/0")),
        ("ports/q/bits/0".to_owned(), format!("{pins}/O/0")),
        ("ports/io/bits/0".to_owned(), format!("{pins}/IO/0")),
        ("netnames/alias/bits/1".to_owned(), format!("{pins}/I[3]/0")),
        (
            "netnames/alias/bits/0".to_owned(),
            "ports/d/bits/1".to_owned(),
        ),
    ];
    for (one, other) in same {
        assert_eq!(bit(&one), bit(&other), "{one} and {other}");
    }
    assert_eq!(bit(&format!("{pins}/I[1]/0")), "0");
    assert_eq!(bit(&format!("{pins}/I[2]/0")), "x");
    assert_eq!(bit("ports/q/bits/1"), "1");
}

const DESIGN: &str = r#""pnr.design"() {sym = "top", settings = {}, attributes = {}} : () -> ()"#;

#[rstest]
#[case::generic_module(r#""builtin.module"() ({ "#, "}) : () -> ()")]
#[case::custom_module("// a comment\nbuiltin.module {\n", "}")]
#[case::no_module("", "")]
fn the_module_around_the_ops_has_every_form_of_mlir(#[case] head: &str, #[case] tail: &str) {
    let ops = r#"%0:2 = "pnr.input"() <{sym = "d"}> : () -> (!pnr.net, !pnr.net)
        "pnr.output"(%0#1) {sym = "q"} : (!pnr.net) -> ()"#;
    let read = from_mlir(&format!("{head}{DESIGN}\n{ops}\n{tail}")).unwrap();
    let ports = &read["modules"]["top"]["ports"];
    assert_eq!(ports["q"]["bits"][0], ports["d"]["bits"][1]);
}

#[rstest]
#[case::unknown("\"pnr.fuse\"() {} : () -> ()", OpFault::Unknown)]
#[case::undefined(
    "\"pnr.output\"(%1) {sym = \"q\"} : (!pnr.net) -> ()",
    OpFault::Undefined { name: "1".to_owned() }
)]
#[case::missing(
    "\"pnr.region\"() {sym = \"r\"} : () -> ()",
    OpFault::Attribute { key: "rectangles" }
)]
#[case::extra(
    "%1 = \"pnr.undriven\"() {a = 1 : i64} : () -> !pnr.net",
    OpFault::Extra { key: "a".to_owned() }
)]
#[case::no_cell(
    "\"pnr.place\"() {cell = \"c\", bel = \"b\", strength = \"STRONG\"} : () -> ()",
    OpFault::NoSuch { kind: "cell", name: "c".to_owned() }
)]
#[case::strength(
    "\"pnr.place\"() {cell = \"c\", bel = \"b\", strength = \"IRON\"} : () -> ()",
    OpFault::Strength { value: "IRON".to_owned() }
)]
fn a_wrong_op_is_an_error_with_its_line(#[case] op: &str, #[case] expected: OpFault) {
    match from_mlir(&format!("module {{\n{DESIGN}\n{op}\n}}")) {
        Err(ReadError::Op { line, fault, .. }) => assert_eq!((line, fault), (3, expected)),
        other => panic!("{other:?}"),
    }
}

#[rstest]
#[case::type_count(
    "\"pnr.sdc\"() {text = \"\"} : (!pnr.net) -> ()",
    "line 2, column 27 is not the generic form of a `pnr` op: expected one type for each operand"
)]
#[case::other_dialect(
    "\"hw.output\"() : () -> ()",
    "line 2, column 1 is not the generic form of a `pnr` op: expected `}`"
)]
#[case::wide_index("\"pnr.clock\"() {period_ps = 9999999999 : i32} : () -> ()", "line 2")]
fn text_that_is_no_op_is_an_error_with_its_place(#[case] op: &str, #[case] place: &str) {
    let error = from_mlir(&format!("module {{\n{op}\n}}")).unwrap_err();
    assert!(error.to_string().starts_with(place), "{error}");
}

#[rstest]
#[case::two_drivers(
    "/modules/top/ports/d/bits",
    json!([2, 4]),
    WriteError::TwoDrivers { pin: "O of cell a\\b é".to_owned() }
)]
fn a_netlist_that_the_dialect_cannot_hold_is_an_error(
    #[case] path: &str,
    #[case] value: Value,
    #[case] expected: WriteError,
) {
    let mut json = netlist();
    *json.pointer_mut(path).unwrap() = value;
    assert_eq!(to_mlir(&json), Err(expected));
}
