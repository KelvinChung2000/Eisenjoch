use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The part of Yosys's JSON netlist that nextpnr reads and writes.
#[derive(Deserialize, Serialize)]
pub(super) struct Netlist {
    pub(super) modules: BTreeMap<String, Module>,
}

pub(super) type Properties = BTreeMap<String, Property>;

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Module {
    pub(super) settings: Properties,
    pub(super) attributes: Properties,
    pub(super) ports: BTreeMap<String, Port>,
    pub(super) cells: BTreeMap<String, Cell>,
    pub(super) netnames: BTreeMap<String, NetName>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Port {
    pub(super) direction: Direction,
    pub(super) bits: Vec<Bit>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Cell {
    #[serde(rename = "type")]
    pub(super) cell_type: String,
    #[serde(default)]
    pub(super) parameters: Properties,
    #[serde(default)]
    pub(super) attributes: Properties,
    pub(super) port_directions: BTreeMap<String, Direction>,
    pub(super) connections: BTreeMap<String, Vec<Bit>>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct NetName {
    pub(super) bits: Vec<Bit>,
    #[serde(default)]
    pub(super) attributes: Properties,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Direction {
    Input,
    Output,
    Inout,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum Bit {
    Net(u32),
    Constant(Constant),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
pub(super) enum Constant {
    #[serde(rename = "0")]
    Low,
    #[serde(rename = "1")]
    High,
    #[serde(rename = "x", alias = "z")]
    Undefined,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum Property {
    Integer(i64),
    Text(String),
}
