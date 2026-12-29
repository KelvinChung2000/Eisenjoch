use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::operation::Location;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Trit {
    Low,
    High,
    Undefined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Signal(pub(crate) u32);

/// One bit: a constant or the output of whatever drives the signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Net {
    Constant(Trit),
    Signal(Signal),
}

impl Net {
    pub(crate) const LOW: Self = Self::Constant(Trit::Low);
    pub(crate) const HIGH: Self = Self::Constant(Trit::High);
    pub(crate) const UNDEFINED: Self = Self::Constant(Trit::Undefined);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Position {
    pub(crate) file: usize,
    pub(crate) line: u32,
    pub(crate) column: u32,
}

/// Nets with the least significant bit first.
pub(crate) type Bits = Vec<Net>;

pub(crate) fn extended(bits: &[Net], width: usize, signed: bool) -> Bits {
    let fill = match bits.last() {
        Some(sign) if signed => *sign,
        _ => Net::LOW,
    };
    let mut result = bits.to_vec();
    result.resize(width, fill);
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reduction {
    And,
    Or,
    Xor,
}

/// Operators whose operands and result have one width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WordOperator {
    Add,
    Subtract,
    Multiply,
    And,
    Or,
    Xor,
    Xnor,
}

impl WordOperator {
    pub(crate) fn is_bitwise(self) -> bool {
        matches!(self, Self::And | Self::Or | Self::Xor | Self::Xnor)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DivisionOperator {
    Divide,
    Remainder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Comparison {
    Equal,
    NotEqual,
    Less { signed: bool },
    LessEqual { signed: bool },
    Greater { signed: bool },
    GreaterEqual { signed: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Connective {
    And,
    Or,
    Implies,
    Equivalent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShiftOperator {
    Left,
    Right,
    ArithmeticRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Control {
    pub(crate) net: Net,
    pub(crate) active_high: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Clock {
    pub(crate) net: Net,
    pub(crate) rising: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct AsyncLoad {
    pub(crate) control: Control,
    pub(crate) value: Bits,
}

#[derive(Clone, Debug)]
pub(crate) struct FlipFlop {
    pub(crate) name: String,
    pub(crate) clock: Clock,
    pub(crate) enable: Option<Control>,
    pub(crate) load: Option<AsyncLoad>,
    pub(crate) next: Bits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemoryId(pub(crate) usize);

#[derive(Clone, Debug)]
pub(crate) struct WritePort {
    pub(crate) memory: MemoryId,
    pub(crate) clock: Clock,
    pub(crate) enable: Bits,
    pub(crate) address: Bits,
    pub(crate) data: Bits,
}

#[derive(Clone, Debug)]
pub(crate) struct Parameter {
    pub(crate) name: String,
    pub(crate) value: ParameterValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ParameterValue {
    Integer(Vec<bool>),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Definition {
    Module,
    BlackBox,
}

#[derive(Clone, Debug)]
pub(crate) struct Instance {
    pub(crate) definition: Definition,
    pub(crate) module: String,
    pub(crate) name: String,
    pub(crate) parameters: Vec<Parameter>,
    pub(crate) attributes: Vec<Parameter>,
    pub(crate) inputs: Vec<(String, Bits)>,
    pub(crate) outputs: Vec<(String, Bits)>,
}

#[derive(Clone, Debug)]
pub(crate) enum Cell {
    Not {
        a: Bits,
    },
    Negate {
        a: Bits,
    },
    Reduce {
        operator: Reduction,
        inverted: bool,
        a: Bits,
    },
    Word {
        operator: WordOperator,
        a: Bits,
        b: Bits,
    },
    Division {
        operator: DivisionOperator,
        signed: bool,
        a: Bits,
        b: Bits,
    },
    Compare {
        operator: Comparison,
        a: Bits,
        b: Bits,
    },
    Connect {
        operator: Connective,
        a: Bits,
        b: Bits,
    },
    Shift {
        operator: ShiftOperator,
        a: Bits,
        amount: Bits,
    },
    /// Output bit `i` is bit `i + amount` of `a`, or low outside `a`.
    ShiftDown {
        a: Bits,
        amount: Bits,
        amount_signed: bool,
    },
    /// Output bit `i` is bit `i` of `high` where bit `i` of `select` is set.
    Mux {
        select: Bits,
        low: Bits,
        high: Bits,
    },
    /// Places `word` in the slot that `select` names and clears the others.
    Demux {
        word: Bits,
        select: Bits,
    },
    FlipFlop(FlipFlop),
    /// Output bit `i` follows bit `i` of `data` while bit `i` of `enable` is set.
    Latch {
        name: String,
        enable: Bits,
        data: Bits,
    },
    MemoryRead {
        memory: MemoryId,
        address: Bits,
    },
}

impl Cell {
    /// Every net that the cell reads.
    pub(crate) fn operands(&self) -> Bits {
        match self {
            Self::Not { a } | Self::Negate { a } | Self::Reduce { a, .. } => a.clone(),
            Self::MemoryRead { address, .. } => address.clone(),
            Self::Word { a, b, .. }
            | Self::Division { a, b, .. }
            | Self::Compare { a, b, .. }
            | Self::Connect { a, b, .. }
            | Self::Shift { a, amount: b, .. }
            | Self::ShiftDown { a, amount: b, .. }
            | Self::Latch {
                enable: a, data: b, ..
            }
            | Self::Demux { word: a, select: b } => [a.as_slice(), b].concat(),
            Self::Mux { select, low, high } => [select.as_slice(), low, high].concat(),
            Self::FlipFlop(flip_flop) => {
                let mut nets = flip_flop.next.clone();
                nets.push(flip_flop.clock.net);
                nets.extend(flip_flop.enable.map(|enable| enable.net));
                if let Some(load) = &flip_flop.load {
                    nets.push(load.control.net);
                    nets.extend(&load.value);
                }
                nets
            }
        }
    }
}

/// A cell that drives `outputs`, which are never empty.
#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub(crate) cell: Cell,
    pub(crate) outputs: Vec<Signal>,
    pub(crate) position: Option<Position>,
}

#[derive(Clone, Debug)]
pub(crate) struct Memory {
    pub(crate) name: String,
    pub(crate) width: usize,
    pub(crate) lowest_index: i32,
    pub(crate) depth: u64,
    /// The power-on contents, word by word from the lowest index.
    pub(crate) contents: HashMap<u64, Vec<Trit>>,
    pub(crate) position: Option<Position>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Driver {
    Undriven,
    Net(Net),
    Input {
        port: usize,
        bit: usize,
    },
    Node {
        node: usize,
        bit: usize,
    },
    Instance {
        instance: usize,
        port: usize,
        bit: usize,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct Port {
    pub(crate) name: String,
    pub(crate) bits: Bits,
}

#[derive(Clone, Debug)]
pub(crate) struct NamedSignal {
    pub(crate) name: String,
    pub(crate) bits: Vec<Signal>,
    pub(crate) position: Option<Position>,
}

/// One elaborated module. Later write ports win over earlier ones.
#[derive(Clone, Debug, Default)]
pub(crate) struct NetlistModule {
    pub(crate) name: String,
    pub(crate) inputs: Vec<Port>,
    pub(crate) outputs: Vec<Port>,
    pub(crate) nodes: Vec<Node>,
    pub(crate) memories: Vec<Memory>,
    pub(crate) writes: Vec<(WritePort, Option<Position>)>,
    pub(crate) instances: Vec<(Instance, Option<Position>)>,
    pub(crate) signals: Vec<NamedSignal>,
    pub(crate) power_on: HashMap<Signal, bool>,
    pub(crate) drivers: Vec<Driver>,
    pub(crate) driven_again: HashSet<Signal>,
}

impl NetlistModule {
    pub(crate) fn driver(&self, signal: Signal) -> Driver {
        self.drivers
            .get(signal.0 as usize)
            .copied()
            .unwrap_or(Driver::Undriven)
    }

    /// The value of a signal that only other nets drive.
    pub(crate) fn constant(&self, signal: Signal) -> Option<Trit> {
        let mut net = Net::Signal(signal);
        loop {
            net = match net {
                Net::Constant(value) => return Some(value),
                Net::Signal(signal) => match self.driver(signal) {
                    Driver::Net(net) => net,
                    _ => return None,
                },
            };
        }
    }

    /// The node and the output bit of the multiplexer that drives `signal`.
    pub(crate) fn multiplexer(&self, signal: Signal) -> Option<(usize, usize)> {
        match self.driver(signal) {
            Driver::Node { node, bit } => {
                matches!(self.nodes[node].cell, Cell::Mux { .. }).then_some((node, bit))
            }
            _ => None,
        }
    }

    /// The low and the high arm of the multiplexer bit that drives `signal`.
    pub(crate) fn arms(&self, signal: Signal) -> Option<(Net, Net)> {
        let (node, bit) = self.multiplexer(signal)?;
        match &self.nodes[node].cell {
            Cell::Mux { low, high, .. } => Some((low[bit], high[bit])),
            _ => None,
        }
    }

    pub(crate) fn add_signal(&mut self, driver: Driver) -> Signal {
        self.drivers.push(driver);
        Signal(self.drivers.len() as u32 - 1)
    }

    pub(crate) fn add_node(
        &mut self,
        cell: Cell,
        width: usize,
        position: Option<Position>,
    ) -> Bits {
        let node = self.nodes.len();
        let outputs: Vec<Signal> = (0..width)
            .map(|bit| self.add_signal(Driver::Node { node, bit }))
            .collect();
        let nets = outputs.iter().map(|output| Net::Signal(*output)).collect();
        self.nodes.push(Node {
            cell,
            outputs,
            position,
        });
        nets
    }

    /// The signals that an output, an instance or a memory write depends on.
    fn observable(&self) -> HashSet<Signal> {
        let mut pending: Bits = Vec::new();
        for port in &self.outputs {
            pending.extend(&port.bits);
        }
        for (_, bits) in self
            .instances
            .iter()
            .flat_map(|(instance, _)| &instance.inputs)
        {
            pending.extend(bits);
        }
        for (port, _) in &self.writes {
            pending.push(port.clock.net);
            pending.extend(port.enable.iter().chain(&port.address).chain(&port.data));
        }
        let mut observable = HashSet::new();
        let mut visited = HashSet::new();
        while let Some(net) = pending.pop() {
            let Net::Signal(signal) = net else { continue };
            if !observable.insert(signal) {
                continue;
            }
            match self.driver(signal) {
                Driver::Net(net) => pending.push(net),
                Driver::Node { node, .. } if visited.insert(node) => {
                    pending.extend(self.nodes[node].cell.operands());
                }
                _ => {}
            }
        }
        observable
    }

    /// The declared signals that are observable and have more than one driver.
    pub(crate) fn contested(&self) -> Vec<&NamedSignal> {
        if self.driven_again.is_empty() {
            return Vec::new();
        }
        let observable = self.observable();
        let conflicts = |bit: &Signal| self.driven_again.contains(bit) && observable.contains(bit);
        self.signals
            .iter()
            .filter(|declared| declared.bits.iter().any(conflicts))
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Netlist {
    pub(crate) files: Vec<PathBuf>,
    pub(crate) modules: Vec<NetlistModule>,
}

impl Netlist {
    pub(crate) fn location(&self, position: Position) -> Location {
        Location {
            file: self.files[position.file].clone(),
            line: position.line,
            column: position.column,
        }
    }
}
