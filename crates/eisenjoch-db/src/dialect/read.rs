use std::collections::btree_map::Entry;
use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use serde_json::Value;
use thiserror::Error;

use super::netlist::{
    Bit, Cell, Constant, Direction, Module, NetName, Netlist, Port, Properties, Property,
};
use super::syntax::{parse, Attribute, Dictionary, Op, SyntaxError, ValueName};
use super::{ATTRIBUTES, STRENGTH, SYM};
use crate::common::PlaceStrength;
use crate::frontend::{RoutedAttribute, REGION_SETTING_PREFIX, SDC_SETTING};

/// Yosys numbers the nets from here, because `0` and `1` are its constants.
const FIRST_NET: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ReadError {
    #[error(transparent)]
    Syntax(#[from] SyntaxError),
    #[error("The file has no `pnr.design` op. Give it one with the name of the top module.")]
    NoDesign,
    #[error("`{op}` in line {line} {fault}")]
    Op {
        op: String,
        line: usize,
        fault: OpFault,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum OpFault {
    #[error("is no op of the `pnr` dialect. Use the ops of `pnr.irdl.mlir`.")]
    Unknown,
    #[error("has no attribute `{key}` of the right type. `pnr.irdl.mlir` gives the types.")]
    Attribute { key: &'static str },
    #[error("has the attribute `{key}`, which `pnr.irdl.mlir` does not declare. Remove it.")]
    Extra { key: String },
    #[error("has {values} values for {names} names. Give each value one name.")]
    Count { values: usize, names: usize },
    #[error("uses `%{name}`, which no op defines. Define it with `pnr.undriven`.")]
    Undefined { name: String },
    #[error("defines `%{name}` a second time. Give each value a name of its own.")]
    Redefined { name: String },
    #[error("names the {kind} {name}, which no op before it defines. Put the definition first.")]
    NoSuch { kind: &'static str, name: String },
    #[error("repeats {name}. Remove one.")]
    Repeated { name: String },
    #[error(
        "has the strength {value}. Use one of NONE, WEAK, STRONG, PLACER, FIXED, LOCKED, USER."
    )]
    Strength { value: String },
    #[error("has the name {name}, which holds a `;`. nextpnr separates wires with it.")]
    Separator { name: String },
}

/// The netlist in `text`, in Yosys's JSON form with nextpnr's attributes.
pub fn from_mlir(text: &str) -> Result<Value, ReadError> {
    let ops = parse(text)?;
    let bits = values(&ops)?;
    let mut reader = Reader {
        bits,
        top: None,
        module: Module::default(),
        names: FxHashMap::default(),
    };
    for op in ops {
        let (name, line) = (op.name.clone(), op.line);
        reader.op(op).map_err(|fault| ReadError::Op {
            op: name,
            line,
            fault,
        })?;
    }
    let netlist = Netlist {
        modules: BTreeMap::from([(reader.top.ok_or(ReadError::NoDesign)?, reader.module)]),
    };
    Ok(serde_json::to_value(netlist).expect("the netlist has text for its keys"))
}

type Bits<'t> = FxHashMap<ValueName<'t>, Bit>;

/// The bit of each value. Ops use values before their definition, because a netlist has loops.
fn values<'t>(ops: &[Op<ValueName<'t>>]) -> Result<Bits<'t>, ReadError> {
    let mut bits = Bits::default();
    let mut nets = FIRST_NET..;
    for op in ops {
        for &value in &op.results {
            let bit = match (op.name.as_str(), op.attributes.get("value")) {
                ("pnr.constant", Some(Attribute::Flag(false))) => Bit::Constant(Constant::Low),
                ("pnr.constant", Some(Attribute::Flag(true))) => Bit::Constant(Constant::High),
                ("pnr.undefined", _) => Bit::Constant(Constant::Undefined),
                _ => Bit::Net(nets.next().expect("a file has fewer than 2**32 values")),
            };
            if bits.insert(value, bit).is_some() {
                return Err(ReadError::Op {
                    op: op.name.clone(),
                    line: op.line,
                    fault: OpFault::Redefined {
                        name: value.0.to_owned(),
                    },
                });
            }
        }
    }
    Ok(bits)
}

struct Reader<'t> {
    bits: Bits<'t>,
    top: Option<String>,
    module: Module,
    /// The first name of each net, which carries what belongs to the net.
    names: FxHashMap<Bit, String>,
}

/// The attributes of an op that no one has read yet.
struct Fields(Dictionary);

impl Fields {
    fn take(&mut self, key: &'static str) -> Result<Attribute, OpFault> {
        self.0.remove(key).ok_or(OpFault::Attribute { key })
    }

    fn text(&mut self, key: &'static str) -> Result<String, OpFault> {
        match self.take(key)? {
            Attribute::Text(text) => Ok(text),
            _ => Err(OpFault::Attribute { key }),
        }
    }

    fn texts(&mut self, key: &'static str) -> Result<Vec<String>, OpFault> {
        let Attribute::List(items) = self.take(key)? else {
            return Err(OpFault::Attribute { key });
        };
        let texts = items.into_iter().map(|item| match item {
            Attribute::Text(text) => Ok(text),
            _ => Err(OpFault::Attribute { key }),
        });
        texts.collect()
    }

    fn index(&mut self, key: &'static str) -> Result<Property, OpFault> {
        match self.take(key)? {
            Attribute::Index(value) => Ok(number(value)),
            _ => Err(OpFault::Attribute { key }),
        }
    }

    fn flag(&mut self, key: &'static str) -> Result<bool, OpFault> {
        match self.take(key)? {
            Attribute::Flag(value) => Ok(value),
            _ => Err(OpFault::Attribute { key }),
        }
    }

    fn properties(&mut self, key: &'static str) -> Result<Properties, OpFault> {
        let Attribute::Dictionary(entries) = self.take(key)? else {
            return Err(OpFault::Attribute { key });
        };
        let properties = entries.into_iter().map(|(name, value)| match value {
            Attribute::Integer(value) => Ok((name, Property::Integer(value))),
            Attribute::Bits(text) | Attribute::Text(text) => Ok((name, Property::Text(text))),
            _ => Err(OpFault::Attribute { key }),
        });
        properties.collect()
    }

    fn strength(&mut self) -> Result<PlaceStrength, OpFault> {
        let value = self.text(STRENGTH)?;
        (0..)
            .map_while(|number| PlaceStrength::try_from(number).ok())
            .find(|strength| strength.to_string() == value)
            .ok_or(OpFault::Strength { value })
    }

    fn rectangles(&mut self) -> Result<String, OpFault> {
        let key = "rectangles";
        let Attribute::List(items) = self.take(key)? else {
            return Err(OpFault::Attribute { key });
        };
        let texts = items.into_iter().map(|item| match item {
            Attribute::Rectangle(corners) => Ok(corners
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(",")),
            _ => Err(OpFault::Attribute { key }),
        });
        Ok(texts.collect::<Result<Vec<_>, _>>()?.join(";"))
    }

    fn finish(self) -> Result<(), OpFault> {
        match self.0.into_keys().next() {
            Some(key) => Err(OpFault::Extra { key }),
            None => Ok(()),
        }
    }
}

fn number(value: i32) -> Property {
    Property::Text(format!("{:032b}", value as u32))
}

/// Yosys adds a space behind a text of digits, to tell it from a number.
fn name(text: String) -> Property {
    let digits = text.trim_end_matches(' ');
    let is_digits = digits.bytes().all(|digit| b"01xz".contains(&digit));
    Property::Text(if is_digits { text + " " } else { text })
}

fn same_count(values: usize, names: usize) -> Result<(), OpFault> {
    (values == names)
        .then_some(())
        .ok_or(OpFault::Count { values, names })
}

fn insert<T>(map: &mut BTreeMap<String, T>, key: String, value: T) -> Result<(), OpFault> {
    match map.entry(key) {
        Entry::Vacant(entry) => {
            entry.insert(value);
            Ok(())
        }
        Entry::Occupied(entry) => Err(OpFault::Repeated {
            name: entry.key().clone(),
        }),
    }
}

impl Reader<'_> {
    fn op(&mut self, op: Op<ValueName<'_>>) -> Result<(), OpFault> {
        let mut fields = Fields(op.attributes);
        let operands = self.connected(&op.operands)?;
        let results = self.connected(&op.results)?;
        let shape = (operands.len(), results.len());
        let expect = |operands, results| {
            same_count(shape.0, operands)?;
            same_count(shape.1, results)
        };
        match op.name.as_str() {
            "pnr.design" => {
                expect(0, 0)?;
                let sym = fields.text(SYM)?;
                if let Some(first) = self.top.replace(sym) {
                    return Err(OpFault::Repeated { name: first });
                }
                self.module
                    .settings
                    .append(&mut fields.properties("settings")?);
                self.module.attributes = fields.properties(ATTRIBUTES)?;
            }
            "pnr.sdc" => {
                expect(0, 0)?;
                let text = name(fields.text("text")?);
                insert(&mut self.module.settings, SDC_SETTING.to_owned(), text)?;
            }
            "pnr.region" => {
                expect(0, 0)?;
                let key = format!("{REGION_SETTING_PREFIX}{}", fields.text(SYM)?);
                let rectangles = name(fields.rectangles()?);
                insert(&mut self.module.settings, key, rectangles)?;
            }
            "pnr.constant" => {
                expect(0, 1)?;
                fields.flag("value")?;
            }
            "pnr.undefined" | "pnr.undriven" => expect(0, 1)?,
            "pnr.input" | "pnr.output" | "pnr.inout" => {
                let (direction, bits) = match op.name.as_str() {
                    "pnr.input" => (Direction::Input, results),
                    "pnr.output" => (Direction::Output, operands),
                    _ => (Direction::Inout, operands),
                };
                same_count(shape.0 + shape.1, bits.len())?;
                let port = Port { direction, bits };
                insert(&mut self.module.ports, fields.text(SYM)?, port)?;
            }
            "pnr.cell" => self.cell(&mut fields, &operands, &results)?,
            "pnr.net_name" => {
                same_count(shape.1, 0)?;
                let sym = fields.text(SYM)?;
                if let Some(&first) = operands.first() {
                    self.names.entry(first).or_insert_with(|| sym.clone());
                }
                let net = NetName {
                    bits: operands,
                    attributes: fields.properties(ATTRIBUTES)?,
                };
                insert(&mut self.module.netnames, sym, net)?;
            }
            "pnr.place" => {
                expect(0, 0)?;
                let bel = Property::Text(fields.text("bel")?);
                let strength = number(fields.strength()? as i32);
                let entries = [
                    (RoutedAttribute::NextpnrBel, bel),
                    (RoutedAttribute::BelStrength, strength),
                ];
                self.set_on_cell(&mut fields, entries)?;
            }
            "pnr.cluster" => {
                expect(0, 0)?;
                let absolute = i32::from(fields.flag("absolute_z")?);
                let entries = [
                    (RoutedAttribute::Cluster, name(fields.text("root")?)),
                    (RoutedAttribute::ConstrX, fields.index("x")?),
                    (RoutedAttribute::ConstrY, fields.index("y")?),
                    (RoutedAttribute::ConstrZ, fields.index("z")?),
                    (RoutedAttribute::ConstrAbsZ, number(absolute)),
                ];
                self.set_on_cell(&mut fields, entries)?;
            }
            "pnr.confine_cell" => {
                expect(0, 0)?;
                let region = name(fields.text("region")?);
                self.set_on_cell(&mut fields, [(RoutedAttribute::Region, region)])?;
            }
            "pnr.confine_net" => {
                expect(1, 0)?;
                let region = name(fields.text("region")?);
                let attributes = self.net_attributes(operands[0], op.operands[0].0)?;
                insert(attributes, RoutedAttribute::Region.key().to_owned(), region)?;
            }
            "pnr.clock" => {
                expect(1, 0)?;
                let period = fields.index("period_ps")?;
                let attributes = self.net_attributes(operands[0], op.operands[0].0)?;
                let key = RoutedAttribute::ClockPeriod.key().to_owned();
                insert(attributes, key, period)?;
            }
            "pnr.route" => {
                expect(1, 0)?;
                let branches = branches(&mut fields)?;
                let attributes = self.net_attributes(operands[0], op.operands[0].0)?;
                let key = RoutedAttribute::Routing.key().to_owned();
                match attributes.entry(key) {
                    Entry::Vacant(routing) => {
                        routing.insert(Property::Text(branches));
                    }
                    Entry::Occupied(mut routing) => {
                        if let Property::Text(routing) = routing.get_mut() {
                            routing.push(';');
                            routing.push_str(&branches);
                        }
                    }
                }
            }
            _ => return Err(OpFault::Unknown),
        }
        fields.finish()
    }

    fn connected(&self, values: &[ValueName<'_>]) -> Result<Vec<Bit>, OpFault> {
        let bit = |value: &ValueName<'_>| {
            let undefined = || OpFault::Undefined {
                name: value.0.to_owned(),
            };
            self.bits.get(value).copied().ok_or_else(undefined)
        };
        values.iter().map(bit).collect()
    }

    fn cell(
        &mut self,
        fields: &mut Fields,
        operands: &[Bit],
        results: &[Bit],
    ) -> Result<(), OpFault> {
        let inputs = fields.texts("inputs")?;
        let inouts = fields.texts("inouts")?;
        let outputs = fields.texts("outputs")?;
        same_count(operands.len(), inputs.len() + inouts.len())?;
        same_count(results.len(), outputs.len())?;
        let directions = [
            (inputs, Direction::Input),
            (inouts, Direction::Inout),
            (outputs, Direction::Output),
        ];
        let pins = directions
            .into_iter()
            .flat_map(|(pins, direction)| pins.into_iter().map(move |pin| (pin, direction)));
        let mut cell = Cell {
            cell_type: fields.text("type")?,
            parameters: fields.properties("parameters")?,
            attributes: fields.properties(ATTRIBUTES)?,
            port_directions: BTreeMap::new(),
            connections: BTreeMap::new(),
        };
        for ((pin, direction), &bit) in pins.zip(operands.iter().chain(results)) {
            insert(&mut cell.connections, pin.clone(), vec![bit])?;
            cell.port_directions.insert(pin, direction);
        }
        insert(&mut self.module.cells, fields.text(SYM)?, cell)
    }

    fn set_on_cell<const N: usize>(
        &mut self,
        fields: &mut Fields,
        entries: [(RoutedAttribute, Property); N],
    ) -> Result<(), OpFault> {
        let name = fields.text("cell")?;
        let Some(cell) = self.module.cells.get_mut(&name) else {
            let kind = "cell";
            return Err(OpFault::NoSuch { kind, name });
        };
        for (key, value) in entries {
            insert(&mut cell.attributes, key.key().to_owned(), value)?;
        }
        Ok(())
    }

    fn net_attributes(&mut self, net: Bit, value: &str) -> Result<&mut Properties, OpFault> {
        let name = self.names.get(&net).ok_or_else(|| OpFault::NoSuch {
            kind: "net name of",
            name: format!("%{value}"),
        })?;
        let net = self.module.netnames.get_mut(name);
        Ok(&mut net.expect("each name has its entry").attributes)
    }
}

/// The wires and pips of a route in nextpnr's `wire;pip;strength` form.
fn branches(fields: &mut Fields) -> Result<String, OpFault> {
    let strength = fields.strength()? as i32;
    let (wires, pips) = (fields.texts("wires")?, fields.texts("pips")?);
    same_count(pips.len(), wires.len())?;
    if let Some(name) = wires.iter().chain(&pips).find(|name| name.contains(';')) {
        return Err(OpFault::Separator { name: name.clone() });
    }
    let branches = wires.iter().zip(&pips);
    let branches = branches.map(|(wire, pip)| format!("{wire};{pip};{strength}"));
    Ok(branches.collect::<Vec<_>>().join(";"))
}
