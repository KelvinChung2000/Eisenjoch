use eisenjoch_db::common::{IdString, IdStringPool};
use eisenjoch_db::frontend::{
    parse_bit_value, parse_json, parse_port_direction, parse_property, port_bit_name, BitValue,
};
use eisenjoch_db::netlist::{CellId, CellInfo, CellPin, Design, NetInfo, PortType, Property};
use rstest::rstest;
use serde_json::{json, Value};

struct Netlist {
    pool: IdStringPool,
    design: Design,
}

impl Netlist {
    fn parse(json: &Value) -> Self {
        let pool = IdStringPool::new();
        let design = parse_json(&json.to_string(), &pool).expect("the netlist parses");
        Self { pool, design }
    }

    /// A netlist whose one module has the given `ports`, `cells` and `netnames`.
    fn of_module(body: &Value) -> Self {
        let mut module = body.clone();
        module["attributes"] = json!({ "top": "00000000000000000000000000000001" });
        Self::parse(&json!({ "creator": "Yosys", "modules": { "top": module } }))
    }

    fn id(&self, name: &str) -> IdString {
        self.pool.intern(name)
    }

    fn cell_id(&self, name: &str) -> CellId {
        self.design
            .cell_by_name(self.id(name))
            .unwrap_or_else(|| panic!("cell {name} exists"))
    }

    fn cell(&self, name: &str) -> &CellInfo {
        self.design.cell(self.cell_id(name))
    }

    fn net(&self, name: &str) -> &NetInfo {
        let net = self.design.net_by_name(self.id(name));
        self.design
            .net(net.unwrap_or_else(|| panic!("net {name} exists")))
    }

    fn pin(&self, cell: &str, port: &str) -> CellPin {
        CellPin::new(self.cell_id(cell), self.id(port))
    }

    /// The name of the net on a port, or none when the port is open.
    fn net_on(&self, cell: &str, port: &str) -> Option<&str> {
        let net = self.cell(cell).port_net(self.id(port))?;
        self.pool.lookup(self.design.net(net).name)
    }
}

fn blinky() -> Netlist {
    Netlist::of_module(&json!({
        "ports": {
            "clk": { "direction": "input", "bits": [2] },
            "led": { "direction": "output", "bits": [3] }
        },
        "cells": {
            "lut0": {
                "hide_name": 0,
                "type": "LUT6",
                "parameters": { "INIT": "0000000000001111" },
                "attributes": { "src": "blinky.v:5.3-5.20" },
                "port_directions": {
                    "A": "input", "B": "input", "C": "input", "D": "input", "Z": "output"
                },
                "connections": { "A": [2], "B": ["0"], "C": ["0"], "D": ["0"], "Z": [3] }
            }
        },
        "netnames": {
            "clk": { "hide_name": 0, "bits": [2], "attributes": { "src": "blinky.v:1" } },
            "led": { "hide_name": 0, "bits": [3], "attributes": {} }
        }
    }))
}

#[rstest]
#[case(json!(42), Some(BitValue::Signal(42)))]
#[case(json!("0"), Some(BitValue::Zero))]
#[case(json!("1"), Some(BitValue::One))]
#[case(json!("x"), Some(BitValue::Undef))]
#[case(json!("z"), Some(BitValue::Undef))]
#[case(json!("abc"), None)]
#[case(json!(true), None)]
fn a_bit_is_a_signal_or_a_constant(#[case] json: Value, #[case] bit: Option<BitValue>) {
    assert_eq!(parse_bit_value(&json).ok(), bit);
}

#[rstest]
#[case("input", Some(PortType::In))]
#[case("output", Some(PortType::Out))]
#[case("inout", Some(PortType::InOut))]
#[case("unknown", None)]
fn a_port_has_one_of_three_directions(#[case] text: &str, #[case] direction: Option<PortType>) {
    assert_eq!(parse_port_direction(text).ok(), direction);
}

#[rstest]
#[case::integer(json!(42), Some(Property::int(42)))]
#[case::binary_text(json!("0000000000001111"), Some(Property::bit_vector("0000000000001111")))]
#[case::other_text(json!("blinky.v:5.3-5.20"), Some(Property::string("blinky.v:5.3-5.20")))]
#[case::empty_text(json!(""), Some(Property::string("")))]
#[case::unsupported(json!(true), None)]
fn a_property_takes_its_kind_from_the_json(
    #[case] json: Value,
    #[case] property: Option<Property>,
) {
    assert_eq!(parse_property(&json).ok(), property);
}

#[rstest]
#[case("clk", 0, 1, "clk")]
#[case("data", 0, 4, "data[0]")]
#[case("data", 3, 4, "data[3]")]
fn only_a_bus_bit_carries_its_index(
    #[case] base: &str,
    #[case] bit: usize,
    #[case] bits: usize,
    #[case] name: &str,
) {
    assert_eq!(port_bit_name(base, bit, bits), name);
}

#[test]
fn a_cell_keeps_its_type_ports_parameters_and_attributes() {
    let netlist = blinky();
    let lut = netlist.cell("lut0");

    assert_eq!(netlist.pool.lookup(netlist.design.top_module), Some("top"));
    assert_eq!(lut.cell_type, netlist.id("LUT6"));
    assert_eq!(lut.port_type(netlist.id("A")), Some(PortType::In));
    assert_eq!(lut.port_type(netlist.id("Z")), Some(PortType::Out));
    assert_eq!(lut.params[&netlist.id("INIT")].as_int(), Some(0b1111));
    let src = &lut.attrs[&netlist.id("src")];
    assert_eq!(src.as_str(), "blinky.v:5.3-5.20");
}

#[test]
fn a_net_takes_the_name_and_attributes_of_its_label() {
    let netlist = blinky();

    assert_eq!(netlist.net("clk").name, netlist.id("clk"));
    assert_eq!(netlist.net("led").name, netlist.id("led"));
    let src = &netlist.net("clk").attrs[&netlist.id("src")];
    assert_eq!(src.as_str(), "blinky.v:1");
}

#[test]
fn a_net_joins_the_cells_on_its_signal_bit() {
    let netlist = blinky();
    let clk = netlist.net("clk");

    assert_eq!(clk.driver(), Some(netlist.pin("$io$clk", "O")));
    assert_eq!(clk.users(), [netlist.pin("lut0", "A")]);
    assert_eq!(netlist.net_on("lut0", "A"), Some("clk"));
    assert_eq!(netlist.net_on("lut0", "Z"), Some("led"));
    let led = netlist.net("led");
    assert_eq!(led.driver(), Some(netlist.pin("lut0", "Z")));
    assert_eq!(led.users(), [netlist.pin("$io$led", "I")]);
}

#[test]
fn a_constant_bit_joins_the_net_of_its_driver_cell() {
    let netlist = blinky();
    for port in ["B", "C", "D"] {
        assert_eq!(netlist.net_on("lut0", port), Some("$PACKER_GND_NET"));
    }
    let gnd = netlist.net("$PACKER_GND_NET");
    assert_eq!(gnd.num_users(), 3);
    assert_eq!(gnd.driver(), Some(netlist.pin("$PACKER_GND", "Y")));
    let vcc = netlist.net("$PACKER_VCC_NET");
    assert_eq!(vcc.driver(), Some(netlist.pin("$PACKER_VCC", "Y")));

    let netlist = Netlist::of_module(&json!({
        "cells": {
            "high": { "type": "BUF", "connections": { "I": ["1"] } },
            "open": { "type": "BUF", "connections": { "I": ["x"] } }
        }
    }));
    assert_eq!(netlist.net_on("high", "I"), Some("$PACKER_VCC_NET"));
    assert_eq!(netlist.net_on("open", "I"), None);
}

#[test]
fn every_bit_of_a_bus_is_a_port_and_an_io_cell() {
    let netlist = Netlist::of_module(&json!({
        "ports": {
            "data_in": { "direction": "input", "bits": [10, 11, 12, 13] },
            "data_out": { "direction": "output", "bits": [20, 21, 22, 23] }
        },
        "cells": {
            "buf0": {
                "type": "BUF4",
                "port_directions": { "I": "input", "O": "output" },
                "connections": { "I": [10, 11, 12, 13], "O": [20, 21, 22, 23] }
            }
        }
    }));

    for bit in 0..4 {
        for (port, direction, io_bus, io_type) in [
            ("I", PortType::In, "data_in", "$nextpnr_IBUF"),
            ("O", PortType::Out, "data_out", "$nextpnr_OBUF"),
        ] {
            let port = format!("{port}[{bit}]");
            let port_type = netlist.cell("buf0").port_type(netlist.id(&port));
            assert_eq!(port_type, Some(direction), "port {port}");
            assert!(netlist.net_on("buf0", &port).is_some(), "net on {port}");
            let io_cell = netlist.cell(&format!("$io${io_bus}[{bit}]"));
            assert_eq!(io_cell.cell_type, netlist.id(io_type));
        }
    }
}

#[rstest]
#[case("input", "$nextpnr_IBUF")]
#[case("output", "$nextpnr_OBUF")]
#[case("inout", "$nextpnr_IOBUF")]
fn a_top_port_becomes_an_io_cell_of_its_direction(#[case] direction: &str, #[case] cell: &str) {
    let netlist = Netlist::of_module(&json!({
        "ports": { "pad": { "direction": direction, "bits": [2] } }
    }));
    assert_eq!(netlist.cell("$io$pad").cell_type, netlist.id(cell));
}

#[test]
fn an_empty_module_holds_only_the_constant_drivers() {
    let netlist = Netlist::parse(&json!({
        "modules": { "empty": { "attributes": {}, "ports": {}, "cells": {}, "netnames": {} } }
    }));
    assert_eq!(netlist.design.num_cells(), 2);
    assert_eq!(netlist.design.num_nets(), 2);
}

#[rstest]
#[case::no_modules_key(r#"{ "creator": "Yosys" }"#)]
#[case::no_modules(r#"{ "modules": {} }"#)]
#[case::not_json("not json at all")]
fn a_netlist_without_a_module_fails(#[case] json: &str) {
    assert!(parse_json(json, &IdStringPool::new()).is_err());
}

#[test]
fn the_top_attribute_selects_the_module() {
    let netlist = Netlist::parse(&json!({
        "modules": {
            "aux": { "attributes": {} },
            "main": { "attributes": { "top": "00000000000000000000000000000001" } }
        }
    }));
    assert_eq!(netlist.pool.lookup(netlist.design.top_module), Some("main"));
}

#[test]
fn a_cell_keeps_each_parameter() {
    let netlist = Netlist::of_module(&json!({
        "cells": {
            "dff0": {
                "type": "FDRE",
                "parameters": { "INIT": "0", "IS_C_INVERTED": "1", "SLICE": "SLICE_X0Y0" }
            }
        }
    }));
    let params = &netlist.cell("dff0").params;
    assert_eq!(params.len(), 3);
    for (name, value) in [
        ("INIT", Property::bit_vector("0")),
        ("IS_C_INVERTED", Property::bit_vector("1")),
        ("SLICE", Property::string("SLICE_X0Y0")),
    ] {
        assert_eq!(params[&netlist.id(name)], value);
    }
}

/// The primary name of an aliased net follows nextpnr's `prefer_netlabel`.
#[rstest]
#[case::a_hidden_label_is_a_name(&["$internal_wire"], "$internal_wire")]
#[case::fewest_dollars_then_dots(&["$abc$1$xyz", "clean_label", "dotted.label"], "clean_label")]
#[case::a_top_port_outranks_the_rest(&["a", "aaaa"], "a")]
fn a_net_takes_its_best_label(#[case] labels: &[&str], #[case] best: &str) {
    let mut netnames = json!({});
    for label in labels {
        let hide_name = i32::from(label.starts_with('$'));
        netnames[label] = json!({ "hide_name": hide_name, "bits": [2], "attributes": {} });
    }
    let netlist = Netlist::of_module(&json!({
        "ports": { "a": { "direction": "input", "bits": [2] } },
        "netnames": netnames
    }));

    for label in labels {
        let net = netlist.design.net_by_name(netlist.id(label));
        assert_eq!(net.is_some(), *label == best, "label {label}");
    }
}
