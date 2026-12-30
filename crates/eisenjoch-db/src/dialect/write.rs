use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Formatter, Write};

use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use super::netlist::{Bit, Cell, Constant, Direction, Module, NetName, Properties, Property};
use super::syntax::{Attribute, Dictionary, Op};
use super::{ATTRIBUTES, STRENGTH, SYM};
use crate::common::PlaceStrength;
use crate::frontend::parser::top_module;
use crate::frontend::{
    port_bit_name, AttributeFault, RoutedAttribute, REGION_SETTING_PREFIX, SDC_SETTING,
};

#[derive(Debug, PartialEq, Eq, Error)]
pub enum WriteError {
    #[error("The JSON is not a netlist that nextpnr reads: {0}. Write it with `eisenjoch synth`, nextpnr or `write_json` of Yosys.")]
    Netlist(String),
    #[error("The netlist has cells in {count} modules, and the `pnr` dialect holds one. Flatten the design.")]
    Hierarchy { count: usize },
    #[error("Pin {pin} drives a net that already has a driver. Give each net one driver.")]
    TwoDrivers { pin: String },
    #[error("{owner} attribute {attribute} {fault}")]
    Attribute {
        owner: String,
        attribute: String,
        fault: AttributeFault,
    },
}

/// The netlist of `json`, in Yosys's form with nextpnr's attributes, as text of the `pnr` dialect.
pub fn to_mlir(json: &Value) -> Result<String, WriteError> {
    let (name, top) =
        top_module(json).map_err(|error| WriteError::Netlist(format!("{error:#}")))?;
    let modules = json["modules"].as_object().into_iter().flatten();
    let has_cells = |module: &Value| module["cells"].as_object().is_some_and(|c| !c.is_empty());
    let count = modules.filter(|(_, module)| has_cells(module)).count();
    if count > 1 {
        return Err(WriteError::Hierarchy { count });
    }
    let module =
        Module::deserialize(top).map_err(|error| WriteError::Netlist(error.to_string()))?;
    let mut writer = Writer::default();
    writer.design(name, module)?;
    let mut text = String::from("module {\n");
    for op in writer.sources().iter().chain(&writer.ops) {
        writeln!(text, "  {op}").expect("a string takes every write");
    }
    text.push_str("}\n");
    Ok(text)
}

impl Display for Bit {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Net(number) => write!(formatter, "%n{number}"),
            Self::Constant(Constant::Low) => formatter.write_str("%low"),
            Self::Constant(Constant::High) => formatter.write_str("%high"),
            Self::Constant(Constant::Undefined) => formatter.write_str("%undefined"),
        }
    }
}

#[derive(Default)]
struct Writer {
    ops: Vec<Op<Bit>>,
    driven: BTreeSet<Bit>,
    used: BTreeSet<Bit>,
}

impl Writer {
    fn design(&mut self, name: &str, module: Module) -> Result<(), WriteError> {
        let mut settings = module.settings;
        let sdc = settings.remove(SDC_SETTING);
        let is_region = |key: &String, _: &mut Property| key.starts_with(REGION_SETTING_PREFIX);
        let regions: Properties = settings.extract_if(.., is_region).collect();
        self.op(
            "design",
            [
                (SYM, Attribute::Text(name.to_owned())),
                ("settings", dictionary(settings)),
                (ATTRIBUTES, dictionary(module.attributes)),
            ],
        );
        if let Some(sdc) = sdc {
            self.op("sdc", [("text", name_in(&sdc))]);
        }
        for (key, value) in regions {
            let sym = key[REGION_SETTING_PREFIX.len()..].to_owned();
            let rectangles = rectangles(&key, &value)?;
            let sym = (SYM, Attribute::Text(sym));
            self.op("region", [sym, ("rectangles", rectangles)]);
        }
        for (name, port) in module.ports {
            let sym = [(SYM, Attribute::Text(name.clone()))];
            let (op, operands, results) = match port.direction {
                Direction::Input => {
                    for &bit in &port.bits {
                        self.drive(bit, || format!("{name} of the top module"))?;
                    }
                    ("input", Vec::new(), port.bits)
                }
                Direction::Output => ("output", port.bits, Vec::new()),
                Direction::Inout => ("inout", port.bits, Vec::new()),
            };
            self.used.extend(&operands);
            self.op(op, sym).connect(operands, results);
        }
        for (name, cell) in module.cells {
            self.cell(&name, cell)?;
        }
        for (name, net) in module.netnames {
            self.net_name(&name, net)?;
        }
        Ok(())
    }

    /// The ops that define the values without a driver in the netlist.
    fn sources(&self) -> Vec<Op<Bit>> {
        let undriven = self.used.difference(&self.driven);
        let source = |&bit: &Bit| {
            let (name, attributes) = match bit {
                Bit::Net(_) => ("undriven", Dictionary::new()),
                Bit::Constant(Constant::Undefined) => ("undefined", Dictionary::new()),
                Bit::Constant(value) => {
                    let value = Attribute::Flag(value == Constant::High);
                    ("constant", Dictionary::from([("value".to_owned(), value)]))
                }
            };
            Op {
                name: format!("pnr.{name}"),
                operands: Vec::new(),
                results: vec![bit],
                attributes,
                line: 0,
            }
        };
        undriven.map(source).collect()
    }

    fn op<const N: usize>(
        &mut self,
        name: &str,
        attributes: [(&str, Attribute); N],
    ) -> &mut Op<Bit> {
        let attributes = attributes.map(|(key, value)| (key.to_owned(), value));
        self.ops.push_mut(Op {
            name: format!("pnr.{name}"),
            operands: Vec::new(),
            results: Vec::new(),
            attributes: attributes.into(),
            line: 0,
        })
    }

    fn drive(&mut self, bit: Bit, pin: impl FnOnce() -> String) -> Result<(), WriteError> {
        if matches!(bit, Bit::Net(_)) && self.driven.insert(bit) {
            Ok(())
        } else {
            Err(WriteError::TwoDrivers { pin: pin() })
        }
    }

    fn cell(&mut self, name: &str, mut cell: Cell) -> Result<(), WriteError> {
        let mut pins = [Vec::new(), Vec::new(), Vec::new()];
        let mut bits = [Vec::new(), Vec::new(), Vec::new()];
        for (port, connection) in cell.connections {
            let direction = cell.port_directions.get(&port).ok_or_else(|| {
                WriteError::Netlist(format!("port {port} of cell {name} has no direction"))
            })?;
            let group = match direction {
                Direction::Input => 0,
                Direction::Inout => 1,
                Direction::Output => 2,
            };
            for (index, &bit) in connection.iter().enumerate() {
                let pin = port_bit_name(&port, index, connection.len());
                if bit == Bit::Constant(Constant::Undefined) && *direction == Direction::Output {
                    continue;
                }
                if *direction == Direction::Output {
                    self.drive(bit, || format!("{pin} of cell {name}"))?;
                } else {
                    self.used.insert(bit);
                }
                pins[group].push(Attribute::Text(pin));
                bits[group].push(bit);
            }
        }
        let owner = Owner { kind: "cell", name };
        let state = Self::cell_state(&owner, &mut cell.attributes)?;
        let [inputs, inouts, outputs] = pins.map(Attribute::List);
        let [mut operands, inout_bits, results] = bits;
        operands.extend(inout_bits);
        self.op(
            "cell",
            [
                (SYM, Attribute::Text(name.to_owned())),
                ("type", Attribute::Text(cell.cell_type)),
                ("inputs", inputs),
                ("inouts", inouts),
                ("outputs", outputs),
                ("parameters", dictionary(cell.parameters)),
                (ATTRIBUTES, dictionary(cell.attributes)),
            ],
        )
        .connect(operands, results);
        for (op, mut attributes) in state {
            attributes.insert("cell".to_owned(), Attribute::Text(name.to_owned()));
            self.op(op, []).attributes = attributes;
        }
        Ok(())
    }

    /// The placement, the cluster and the region of a cell, each as the op that holds it.
    fn cell_state(
        owner: &Owner<'_>,
        attributes: &mut Properties,
    ) -> Result<Vec<(&'static str, Dictionary)>, WriteError> {
        let mut state = Vec::new();
        let mut take = |key: RoutedAttribute| attributes.remove(key.key());
        let missing = |key| owner.fault(key, AttributeFault::Missing);
        if let Some(bel) = take(RoutedAttribute::NextpnrBel) {
            let key = RoutedAttribute::BelStrength;
            let strength = take(key).ok_or_else(|| missing(key))?;
            let strength = owner.strength(key, owner.integer(key, &strength)?.into())?;
            let entries = [("bel", Attribute::Text(text(&bel))), (STRENGTH, strength)];
            state.push(("place", owned(entries)));
        }
        if let Some(root) = take(RoutedAttribute::Cluster) {
            let mut offset = |key| {
                let value = take(key).ok_or_else(|| missing(key))?;
                owner.integer(key, &value)
            };
            let key = RoutedAttribute::ConstrAbsZ;
            let absolute = match offset(key)? {
                0 => false,
                1 => true,
                value => return Err(owner.fault(key, AttributeFault::Flag { value })),
            };
            let entries = [
                ("root", name_in(&root)),
                ("x", Attribute::Index(offset(RoutedAttribute::ConstrX)?)),
                ("y", Attribute::Index(offset(RoutedAttribute::ConstrY)?)),
                ("z", Attribute::Index(offset(RoutedAttribute::ConstrZ)?)),
                ("absolute_z", Attribute::Flag(absolute)),
            ];
            state.push(("cluster", owned(entries)));
        }
        if let Some(region) = take(RoutedAttribute::Region) {
            state.push(("confine_cell", owned([("region", name_in(&region))])));
        }
        Ok(state)
    }

    fn net_name(&mut self, name: &str, mut net: NetName) -> Result<(), WriteError> {
        let owner = Owner { kind: "net", name };
        let mut take = |key: RoutedAttribute| net.attributes.remove(key.key());
        let period = take(RoutedAttribute::ClockPeriod);
        let region = take(RoutedAttribute::Region);
        let routing = take(RoutedAttribute::Routing);
        self.used.extend(&net.bits);
        let entries = [
            (SYM, Attribute::Text(name.to_owned())),
            (ATTRIBUTES, dictionary(net.attributes)),
        ];
        let first = net.bits.first().copied();
        self.op("net_name", entries).connect(net.bits, Vec::new());
        let Some(first) = first else { return Ok(()) };
        if let Some(period) = period {
            let period = owner.integer(RoutedAttribute::ClockPeriod, &period)?;
            self.op("clock", [("period_ps", Attribute::Index(period))])
                .connect(vec![first], Vec::new());
        }
        if let Some(region) = region {
            self.op("confine_net", [("region", name_in(&region))])
                .connect(vec![first], Vec::new());
        }
        for (strength, branches) in routing.map_or_else(|| Ok(Vec::new()), |r| owner.routes(&r))? {
            let (wires, pips) = branches.into_iter().unzip();
            let entries = [
                (STRENGTH, strength),
                ("wires", Attribute::List(wires)),
                ("pips", Attribute::List(pips)),
            ];
            self.op("route", entries).connect(vec![first], Vec::new());
        }
        Ok(())
    }
}

impl Op<Bit> {
    fn connect(&mut self, operands: Vec<Bit>, results: Vec<Bit>) {
        self.operands = operands;
        self.results = results;
    }
}

fn owned<const N: usize>(entries: [(&str, Attribute); N]) -> Dictionary {
    entries.map(|(key, value)| (key.to_owned(), value)).into()
}

fn rectangles(key: &str, value: &Property) -> Result<Attribute, WriteError> {
    let value = unpadded(value);
    let rectangle = |text: &str| {
        let corners = text.split(',').map(|corner| corner.parse().ok());
        let corners: Vec<i32> = corners.collect::<Option<_>>()?;
        (corners.len() == 4).then_some(Attribute::Rectangle(corners))
    };
    let list = value.split_terminator(';').map(rectangle);
    let list: Option<Vec<_>> = list.collect();
    list.map(Attribute::List)
        .ok_or_else(|| WriteError::Attribute {
            owner: "module".to_owned(),
            attribute: key.to_owned(),
            fault: AttributeFault::Rects { value },
        })
}

/// The wires of one strength, each with the pip that drives it, or `""` at the source.
type Routes = Vec<(Attribute, Vec<(Attribute, Attribute)>)>;

struct Owner<'n> {
    kind: &'static str,
    name: &'n str,
}

impl Owner<'_> {
    fn fault(&self, attribute: RoutedAttribute, fault: AttributeFault) -> WriteError {
        WriteError::Attribute {
            owner: format!("{} {}", self.kind, self.name),
            attribute: attribute.key().to_owned(),
            fault,
        }
    }

    fn integer(&self, key: RoutedAttribute, value: &Property) -> Result<i32, WriteError> {
        let integer = match value {
            Property::Integer(value) => i32::try_from(*value).ok(),
            Property::Text(digits) => u32::from_str_radix(digits, 2).ok().map(|bits| bits as i32),
        };
        integer.ok_or_else(|| {
            let value = text(value);
            self.fault(key, AttributeFault::Integer { value })
        })
    }

    fn strength(&self, key: RoutedAttribute, value: i64) -> Result<Attribute, WriteError> {
        let strength = PlaceStrength::try_from(value).map_err(|_unknown| {
            let value = value.to_string();
            self.fault(key, AttributeFault::Strength { value })
        })?;
        Ok(Attribute::Text(strength.to_string()))
    }

    fn routes(&self, routing: &Property) -> Result<Routes, WriteError> {
        let key = RoutedAttribute::Routing;
        let routing = unpadded(routing);
        let fields: Vec<&str> = routing.split_terminator(';').collect();
        let (entries, []) = fields.as_chunks::<3>() else {
            let pieces = fields.len();
            return Err(self.fault(key, AttributeFault::EntryCount { pieces }));
        };
        let mut routes = BTreeMap::<i64, Vec<_>>::new();
        for &[wire, pip, strength] in entries {
            let value = strength.parse().map_err(|_error| {
                let value = strength.to_owned();
                self.fault(key, AttributeFault::Strength { value })
            })?;
            let branch = [wire, pip].map(|name| Attribute::Text(name.to_owned()));
            routes.entry(value).or_default().push(branch.into());
        }
        let routes = routes.into_iter();
        routes
            .map(|(value, branches)| Ok((self.strength(key, value)?, branches)))
            .collect()
    }
}

fn text(value: &Property) -> String {
    match value {
        Property::Integer(value) => value.to_string(),
        Property::Text(text) => text.clone(),
    }
}

/// The text without the space that Yosys adds behind digits, to tell it from a number.
fn unpadded(value: &Property) -> String {
    let text = text(value);
    let digits = text.trim_end_matches(' ');
    let is_padded = digits.len() < text.len() && digits.bytes().all(|c| b"01xz".contains(&c));
    match is_padded {
        true => text[..text.len() - 1].to_owned(),
        false => text,
    }
}

fn name_in(value: &Property) -> Attribute {
    Attribute::Text(unpadded(value))
}

fn dictionary(properties: Properties) -> Attribute {
    let entries = properties.into_iter().map(|(key, value)| {
        let value = match value {
            Property::Integer(value) => Attribute::Integer(value),
            Property::Text(text) if is_bits(&text) => Attribute::Bits(text),
            Property::Text(text) => Attribute::Text(text),
        };
        (key, value)
    });
    Attribute::Dictionary(entries.collect())
}

fn is_bits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|digit| matches!(digit, b'0' | b'1'))
}
