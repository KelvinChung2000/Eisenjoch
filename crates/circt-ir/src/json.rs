use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Serialize, Serializer};

use crate::cell::{Declarations, Setting};
use crate::operation::{Location, Operation, Value};
use crate::view::{Design, Direction, HwModule, OpKind};
use crate::wiring::Bit;
use crate::Error;

const CREATOR: &str = concat!("circt-ir ", env!("CARGO_PKG_VERSION"));
/// Yosys numbers the nets from here, because `0` and `1` are its constants.
const FIRST_NET: usize = 2;
const SET: &str = "00000000000000000000000000000001";

/// An op that is no cell of a technology.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnmappedOp {
    pub module: String,
    /// The type of a cell, or the name of another op.
    pub op: String,
    pub location: Option<Location>,
    remedy: Remedy,
}

/// The first op of each kind that is no cell of a technology, never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnmappedOps(Vec<UnmappedOp>);

impl UnmappedOps {
    pub fn as_slice(&self) -> &[UnmappedOp] {
        &self.0
    }
}

impl fmt::Display for UnmappedOps {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, unmapped) in self.0.iter().enumerate() {
            if index > 0 {
                writeln!(formatter)?;
            }
            write!(formatter, "{unmapped}")?;
        }
        Ok(())
    }
}

impl fmt::Display for UnmappedOp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            module,
            op,
            location,
            remedy,
        } = self;
        let location = match location {
            Some(location) => location.to_string(),
            None => "an unknown location".to_owned(),
        };
        write!(
            formatter,
            "{module} keeps `{op}` from {location}, which is no cell of a technology. {remedy}"
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Remedy {
    Pass(&'static str),
    Template,
    Clock,
}

impl fmt::Display for Remedy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pass(pass) => write!(formatter, "Map it with `{pass}`."),
            Self::Template => formatter
                .write_str("Add a template for it to the technology, and map it with `techmap`."),
            Self::Clock => formatter.write_str(
                "No pass maps clock logic. Instantiate a clock cell of the technology in the source.",
            ),
        }
    }
}

const REGISTERS: Remedy = Remedy::Pass("techmap{map=registers}");
const LUTS: Remedy = Remedy::Pass("techmap{map=luts}");
const MEMORIES: Remedy = Remedy::Pass("map-memories,map-memories-to-registers");

/// How to map a cell of the internal library of Yosys, or `None` for any other cell.
fn remedy_of_cell(cell: &str) -> Option<Remedy> {
    let generic = cell.strip_prefix('$')?;
    let is_register = ["_DFF", "_SDFF", "_ALDFF", "_DLATCH"]
        .iter()
        .any(|prefix| generic.starts_with(prefix));
    Some(match generic {
        "lut" => LUTS,
        _ if is_register => REGISTERS,
        _ => Remedy::Template,
    })
}

/// How to map an op that is neither an instance nor wiring.
fn remedy_of_op(kind: &OpKind<'_>) -> Remedy {
    match kind {
        OpKind::Register(_) => Remedy::Pass("legalize-registers"),
        OpKind::TruthTable(_) => Remedy::Pass("map-truth-tables"),
        OpKind::Add | OpKind::Sub | OpKind::ICmp(_) => {
            Remedy::Pass("map-arithmetic,techmap{map=arithmetic}")
        }
        OpKind::Mul => Remedy::Pass("map-multipliers,techmap{map=multipliers}"),
        OpKind::Memory(_)
        | OpKind::MemoryRead(_)
        | OpKind::MemoryWrite(_)
        | OpKind::MemoryReadWrite(_) => MEMORIES,
        OpKind::ClockGate { .. }
        | OpKind::ClockMux
        | OpKind::ClockInverter
        | OpKind::ClockDivider { .. } => Remedy::Clock,
        OpKind::AggregateConstant(_)
        | OpKind::ArrayCreate
        | OpKind::ArrayConcat
        | OpKind::ArraySlice
        | OpKind::ArrayGet
        | OpKind::ArrayInject
        | OpKind::StructCreate
        | OpKind::StructExtract { .. }
        | OpKind::StructInject { .. }
        | OpKind::StructExplode
        | OpKind::UnionCreate { .. }
        | OpKind::UnionExtract { .. } => Remedy::Pass("hw.module(hw-aggregate-to-comb)"),
        _ => Remedy::Pass("hw.module(convert-comb-to-synth),cover-luts"),
    }
}

/// A JSON object that keeps the order of its entries.
struct Entries<T>(Vec<(String, T)>);

impl<T> Default for Entries<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Serialize> Serialize for Entries<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(name, entry)| (name, entry)))
    }
}

#[derive(Serialize)]
struct Netlist {
    creator: &'static str,
    modules: Entries<ModuleEntry>,
}

#[derive(Default, Serialize)]
struct ModuleEntry {
    attributes: Entries<String>,
    ports: Entries<PortEntry>,
    cells: Entries<CellEntry>,
    netnames: Entries<NetEntry>,
}

#[derive(Serialize)]
struct PortEntry {
    direction: PortDirection,
    bits: Vec<NetBit>,
}

#[derive(Serialize)]
struct CellEntry {
    hide_name: u8,
    #[serde(rename = "type")]
    cell_type: String,
    parameters: Entries<String>,
    attributes: Entries<String>,
    port_directions: Entries<PortDirection>,
    connections: Entries<Vec<NetBit>>,
}

impl CellEntry {
    fn outputs(&self) -> impl Iterator<Item = (&str, &[NetBit])> {
        let directions = self.port_directions.0.iter();
        let ports = directions.zip(&self.connections.0);
        ports
            .filter(|((_, direction), _)| matches!(direction, PortDirection::Output))
            .map(|(_, (name, bits))| (name.as_str(), bits.as_slice()))
    }
}

#[derive(Serialize)]
struct NetEntry {
    hide_name: u8,
    bits: Vec<NetBit>,
    attributes: Entries<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum PortDirection {
    Input,
    Output,
}

impl From<Direction> for PortDirection {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Input => Self::Input,
            Direction::Output => Self::Output,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
enum NetBit {
    Net(usize),
    Constant(&'static str),
}

pub(crate) fn netlist(design: &Design<'_>) -> Result<String, Error> {
    let top = design.top()?.name();
    let declarations = Declarations::of(design);
    let mut unmapped = Vec::new();
    let modules = design.modules().map(|module| {
        let mut writer = Writer::new(module, &declarations);
        if module.name() == top {
            let entry = ("top".to_owned(), SET.to_owned());
            writer.entry.attributes.0.push(entry);
        }
        unmapped.extend(writer.write());
        (module.name().to_owned(), writer.entry)
    });
    let netlist = Netlist {
        creator: CREATOR,
        modules: Entries(modules.collect()),
    };
    if !unmapped.is_empty() {
        return Err(Error::Unmapped(UnmappedOps(unmapped)));
    }
    Ok(serde_json::to_string_pretty(&netlist).expect("a netlist has text keys only"))
}

struct Writer<'d, 'm> {
    module: HwModule<'m>,
    declarations: &'d Declarations<'m>,
    nets: HashMap<Bit<'m>, usize>,
    /// The values of the nets before the first clock edge.
    initial: HashMap<NetBit, bool>,
    /// The names of ports, cells and nets, which RTLIL keeps in one table.
    names: UniqueNames,
    entry: ModuleEntry,
}

impl<'d, 'm> Writer<'d, 'm> {
    fn new(module: HwModule<'m>, declarations: &'d Declarations<'m>) -> Self {
        Self {
            module,
            declarations,
            nets: HashMap::new(),
            initial: HashMap::new(),
            names: UniqueNames::default(),
            entry: ModuleEntry::default(),
        }
    }

    /// Returns the first op of each kind that is no cell.
    fn write(&mut self) -> Vec<UnmappedOp> {
        for port in self.module.ports() {
            let entry = PortEntry {
                direction: port.direction.into(),
                bits: self.bits(port.value),
            };
            let name = self.names.reserve(port.name);
            self.entry.ports.0.push((name, entry));
        }
        self.reserve_port_bits();
        let cells = self.module.operation().body();
        self.names.wanted = cells.filter_map(cell_name).map(str::to_owned).collect();
        let mut unmapped: Vec<UnmappedOp> = Vec::new();
        for operation in self.module.operation().body() {
            if let Err((op, remedy)) = self.operation(operation) {
                if unmapped.iter().all(|known| known.op != op) {
                    unmapped.push(UnmappedOp {
                        module: self.module.name().to_owned(),
                        op,
                        location: operation.location(),
                        remedy,
                    });
                }
            }
        }
        self.net_names();
        unmapped
    }

    /// Place and route makes a cell for each bit of a port, with the name `port[bit]`.
    fn reserve_port_bits(&mut self) {
        for (name, port) in &self.entry.ports.0 {
            for bit in 0..port.bits.len() {
                self.names.take(&format!("{name}[{bit}]"));
            }
        }
    }

    fn operation(&mut self, operation: Operation<'m>) -> Result<(), (String, Remedy)> {
        if let Some(value) = operation.initial_value() {
            let bits = self.bits(operation.results()[0]);
            self.initial
                .extend(bits.into_iter().map(|bit| (bit, value)));
        }
        if Bit::is_wiring(operation) {
            return Ok(());
        }
        match OpKind::read(operation).expect("a checked module has typed ops only") {
            OpKind::Output => Ok(()),
            OpKind::Instance { name, module } => {
                let entry = self.instance(operation, module)?;
                self.entry.cells.0.push((self.names.reserve(name), entry));
                Ok(())
            }
            kind => Err((operation.name().to_owned(), remedy_of_op(&kind))),
        }
    }

    fn instance(
        &mut self,
        operation: Operation<'m>,
        module: &'m str,
    ) -> Result<CellEntry, (String, Remedy)> {
        let cell = self.declarations.cell(operation);
        let (cell_type, parameters) = match cell {
            Some(cell) => (cell.module, cell.parameters),
            None => (module.to_owned(), Vec::new()),
        };
        if module.starts_with(HwModule::LATCH) {
            return Err((module.to_owned(), Remedy::Pass("legalize-registers")));
        }
        if let Some(remedy) = remedy_of_cell(&cell_type) {
            return Err((cell_type, remedy));
        }
        let parameters = parameters.into_iter();
        let mut entry = CellEntry {
            hide_name: 0,
            cell_type,
            parameters: Entries(
                parameters
                    .map(|(name, setting)| (name, property(&setting)))
                    .collect(),
            ),
            attributes: source(operation),
            port_directions: Entries::default(),
            connections: Entries::default(),
        };
        let inputs = operation.strings("argNames").zip(operation.operands());
        let inputs = inputs.map(|(name, value)| (PortDirection::Input, name, value));
        let outputs = operation.strings("resultNames").zip(operation.results());
        let outputs = outputs.map(|(name, value)| (PortDirection::Output, name, value));
        for (direction, name, value) in inputs.chain(outputs) {
            let bits = self.bits(value);
            entry.port_directions.0.push((name.to_owned(), direction));
            entry.connections.0.push((name.to_owned(), bits));
        }
        Ok(entry)
    }

    /// Names the nets after the ports, the wires of the source and the registers. A net
    /// without such a name gets the name of the pin that drives it.
    fn net_names(&mut self) {
        let ports = self.entry.ports.0.iter();
        let ports = ports.map(|(name, port)| (name.clone(), port.bits.clone()));
        let mut entries: Vec<_> = ports.collect();
        for operation in self.module.operation().body() {
            let name = net_name(operation).filter(|name| self.names.take(name));
            if let (Some(name), &[value]) = (name, operation.results().as_slice()) {
                entries.push((name.to_owned(), self.bits(value)));
            }
        }
        let mut named: HashSet<_> = entries.iter().flat_map(|(_, bits)| bits.clone()).collect();
        for (name, cell) in &self.entry.cells.0 {
            for (port, bits) in cell.outputs() {
                if !bits.iter().all(|bit| named.contains(bit)) {
                    named.extend(bits);
                    let name = self.names.reserve(&format!("{name}.{port}"));
                    entries.push((name, bits.to_vec()));
                }
            }
        }
        let entries = entries.into_iter().map(|(name, bits)| {
            let entry = NetEntry {
                hide_name: 0,
                attributes: self.initial_values(&bits),
                bits,
            };
            (name, entry)
        });
        self.entry.netnames = Entries(entries.collect());
    }

    fn initial_values(&self, bits: &[NetBit]) -> Entries<String> {
        let values = bits.iter().rev().map(|bit| self.initial.get(bit));
        let digits = values.map(|value| match value {
            Some(true) => '1',
            Some(false) => '0',
            None => 'x',
        });
        let digits: String = digits.collect();
        match digits.contains(['0', '1']) {
            true => Entries(vec![("init".to_owned(), digits)]),
            false => Entries::default(),
        }
    }

    /// The bits of `value`, the least significant one first, as in Yosys.
    fn bits(&mut self, value: Value<'m>) -> Vec<NetBit> {
        let bits = Bit::all(self.module.operation().api, value);
        bits.map(|bit| match bit.constant() {
            Some(true) => NetBit::Constant("1"),
            Some(false) => NetBit::Constant("0"),
            None => {
                let next = FIRST_NET + self.nets.len();
                NetBit::Net(*self.nets.entry(bit).or_insert(next))
            }
        })
        .collect()
    }
}

fn cell_name(operation: Operation<'_>) -> Option<&str> {
    match OpKind::read(operation) {
        Some(OpKind::Instance { name, .. }) => Some(name),
        _ => None,
    }
}

/// The name that the source or a pass gives to the result of an op.
fn net_name(operation: Operation<'_>) -> Option<&str> {
    let named = match OpKind::read(operation) {
        Some(OpKind::Wire { name }) => name.filter(|name| !name.is_empty()),
        _ => None,
    };
    named.or_else(|| operation.name_hint())
}

fn source(operation: Operation<'_>) -> Entries<String> {
    let location = operation.location().into_iter();
    let sources = location.map(|Location { file, line, column }| {
        let place = format!("{}:{line}.{column}", file.display());
        ("src".to_owned(), place)
    });
    Entries(sources.collect())
}

/// Yosys writes numbers as digits of base two. A space at the end keeps a text of such
/// digits apart from a number.
fn property(setting: &Setting) -> String {
    match setting {
        Setting::Integer(constant) => {
            let width = constant.width as usize;
            format!("{:0>width$}", constant.value().to_str_radix(2))
        }
        Setting::Text(text) if text.chars().all(|digit| "01xz".contains(digit)) => {
            format!("{text} ")
        }
        Setting::Text(text) => text.clone(),
    }
}

#[derive(Default)]
struct UniqueNames {
    taken: HashSet<String>,
    /// The names that cells have in the design. No other cell gets one of them.
    wanted: HashSet<String>,
}

impl UniqueNames {
    /// Whether the name was free.
    fn take(&mut self, name: &str) -> bool {
        self.taken.insert(name.to_owned())
    }

    /// The name, with a number if something else has it.
    fn reserve(&mut self, name: &str) -> String {
        if self.take(name) {
            return name.to_owned();
        }
        let numbered = (1..).map(|number| format!("{name}_{number}"));
        let mut candidates = numbered.filter(|candidate| !self.wanted.contains(candidate));
        let free = candidates.find(|candidate| self.taken.insert(candidate.clone()));
        free.expect("there is a number for every name")
    }
}
