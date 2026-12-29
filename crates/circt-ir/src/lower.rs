use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::{self, Write};

use crate::cycle::combinational_cycles;
use crate::fold::{is_zero, Roots};
use crate::latch::recover_latches;
use crate::netlist::{
    extended, AsyncLoad, Bits, Cell, Clock, Comparison, Connective, Control, Definition,
    DivisionOperator, Driver, FlipFlop, Instance, MemoryId, NamedSignal, Net, Netlist,
    NetlistModule, Node, Parameter, ParameterValue, Port, Position, Reduction, ShiftOperator,
    Signal, WordOperator,
};
use crate::residue::{Residue, ResidueCause, Residues};
use crate::view::HwModule;

mod memory;

pub(crate) use memory::holds_memory;

/// Prints `netlist` as MLIR assembly in the hw, comb and seq dialects.
pub(crate) fn lower(mut netlist: Netlist) -> Result<String, Residues> {
    let modules = netlist.modules.iter_mut();
    let roots: Vec<Result<Roots, Signal>> = modules.map(recover_latches).collect();
    let mut text = String::new();
    let mut externs = Externs::default();
    let mut residues = Vec::new();
    for (module, roots) in netlist.modules.iter().zip(roots) {
        match ModuleLowering::new(&netlist, module, roots) {
            Ok(lowering) => match lowering.lower(&mut externs) {
                Ok(body) => text.push_str(&body),
                Err(found) => residues.extend(found),
            },
            Err(found) => residues.extend(found),
        }
    }
    text.push_str(&externs.text);
    Residues::new(residues).map_or(Ok(text), Err)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Input(usize),
    Node(usize),
    Instance { instance: usize, port: usize },
    Memory(usize),
    Word(usize),
    Temporary(usize),
}

impl fmt::Display for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(port) => write!(formatter, "%p{port}"),
            Self::Node(node) => write!(formatter, "%n{node}"),
            Self::Instance { instance, port } => write!(formatter, "%i{instance}_{port}"),
            Self::Memory(memory) => write!(formatter, "%m{memory}"),
            Self::Word(index) => write!(formatter, "%w{index}"),
            Self::Temporary(index) => write!(formatter, "%t{index}"),
        }
    }
}

#[derive(Clone, Copy)]
struct Place {
    value: Value,
    width: usize,
    bit: usize,
}

struct SynchronousReset {
    control: Control,
    value: Bits,
    otherwise: Bits,
}

pub(crate) struct Quoted<'a>(pub(crate) &'a str);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_char('"')?;
        for byte in self.0.bytes() {
            match byte {
                b'"' | b'\\' => write!(formatter, "\\{}", byte as char)?,
                b' '..=b'~' => formatter.write_char(byte as char)?,
                _ => write!(formatter, "\\{byte:02X}")?,
            }
        }
        formatter.write_char('"')
    }
}

fn joined<T: fmt::Display>(items: impl IntoIterator<Item = T>) -> String {
    let items: Vec<String> = items.into_iter().map(|item| item.to_string()).collect();
    items.join(", ")
}

fn literal(bits: impl Iterator<Item = bool>) -> String {
    let bits: Vec<bool> = bits.collect();
    let digit = |bits: &[bool]| {
        let value = bits
            .iter()
            .rev()
            .fold(0, |value, bit| value << 1 | u32::from(*bit));
        char::from_digit(value, 16).expect("four bits make one digit")
    };
    let digits: String = bits.chunks(4).rev().map(digit).collect();
    format!("0x{digits}")
}

fn constant_bits(value: u64, width: usize) -> Bits {
    (0..width)
        .map(|bit| match bit < 64 && value >> bit & 1 == 1 {
            true => Net::HIGH,
            false => Net::LOW,
        })
        .collect()
}

#[derive(PartialEq, Eq)]
struct Signature {
    module: String,
    inputs: Vec<(String, usize)>,
    outputs: Vec<(String, usize)>,
    parameters: Vec<(String, String)>,
}

#[derive(Default)]
struct Externs {
    text: String,
    symbols: Vec<(Signature, String)>,
    latches: BTreeSet<usize>,
}

impl Externs {
    fn symbol(&mut self, signature: Signature) -> String {
        if let Some((_, symbol)) = self.symbols.iter().find(|(known, _)| *known == signature) {
            return symbol.clone();
        }
        let symbol = format!("{}.extern{}", signature.module, self.symbols.len());
        let ports = |ports: &[(String, usize)], direction: &str| -> Vec<String> {
            ports
                .iter()
                .enumerate()
                .map(|(index, (name, width))| match direction {
                    "in" => format!("in %p{index} {} : i{width}", Quoted(name)),
                    _ => format!("out {} : i{width}", Quoted(name)),
                })
                .collect()
        };
        let declared = [
            ports(&signature.inputs, "in"),
            ports(&signature.outputs, "out"),
        ];
        let parameters = parameter_list(
            signature
                .parameters
                .iter()
                .map(|(name, ty)| format!("{}: {ty}", Quoted(name))),
        );
        writeln!(
            self.text,
            "hw.module.extern @{}{parameters}({}) attributes {{verilogName = {}}}",
            Quoted(&symbol),
            joined(declared.concat()),
            Quoted(&signature.module),
        )
        .expect("a String takes any text");
        self.symbols.push((signature, symbol.clone()));
        symbol
    }

    fn latch(&mut self, width: usize) -> String {
        let symbol = format!("{}{width}", HwModule::LATCH);
        if self.latches.insert(width) {
            let last = width - 1;
            let definition = format!(
                "module {symbol}(input en, input [{last}:0] d, output reg [{last}:0] q);\n  \
                 always_latch if (en) q = d;\n\
                 endmodule\n"
            );
            writeln!(
                self.text,
                "hw.module.extern @{symbol}(in %en \"en\" : i1, in %d \"d\" : i{width}, \
                 out \"q\" : i{width}) attributes {{{} = {}}}",
                HwModule::DEFINITION,
                Quoted(&definition),
            )
            .expect("a String takes any text");
        }
        symbol
    }
}

fn parameter_list(parameters: impl Iterator<Item = String>) -> String {
    match joined(parameters) {
        list if list.is_empty() => list,
        list => format!("<{list}>"),
    }
}

fn parameter_type(value: &ParameterValue) -> String {
    match value {
        ParameterValue::Integer(bits) => format!("i{}", bits.len()),
        ParameterValue::Text(_) => "none".to_owned(),
    }
}

fn parameter_value(value: &ParameterValue) -> String {
    match value {
        ParameterValue::Integer(bits) => literal(bits.iter().copied()),
        ParameterValue::Text(text) => Quoted(text).to_string(),
    }
}

struct ModuleLowering<'n> {
    netlist: &'n Netlist,
    module: &'n NetlistModule,
    roots: Roots,
    places: HashMap<Signal, Place>,
    words: HashMap<Bits, Value>,
    clocks: HashMap<Clock, Value>,
    text: String,
    location: String,
    temporaries: usize,
    residues: Vec<Residue>,
}

impl<'n> ModuleLowering<'n> {
    fn new(
        netlist: &'n Netlist,
        module: &'n NetlistModule,
        roots: Result<Roots, Signal>,
    ) -> Result<Self, Vec<Residue>> {
        let residue = |declared: Option<&NamedSignal>| Residue {
            module: Some(module.name.clone()),
            cause: ResidueCause::CombinationalCycle {
                signal: declared.map(|declared| declared.name.clone()),
            },
            location: declared
                .and_then(|declared| declared.position)
                .map(|position| netlist.location(position)),
        };
        let roots = roots.map_err(|signal| {
            let holds = |declared: &&NamedSignal| declared.bits.contains(&signal);
            vec![residue(module.signals.iter().find(holds))]
        })?;
        let cycles = combinational_cycles(module, &roots);
        if !cycles.is_empty() {
            let cyclic = |bit: &Signal| match roots.root(Net::Signal(*bit)) {
                Net::Signal(root) => cycles.contains(&root),
                Net::Constant(_) => false,
            };
            let residues: Vec<Residue> = module
                .signals
                .iter()
                .filter(|declared| declared.bits.iter().any(cyclic))
                .map(|declared| residue(Some(declared)))
                .collect();
            return Err(match residues.is_empty() {
                true => vec![residue(None)],
                false => residues,
            });
        }
        let mut lowering = Self {
            netlist,
            module,
            roots,
            places: HashMap::new(),
            words: HashMap::new(),
            clocks: HashMap::new(),
            text: String::new(),
            location: String::new(),
            temporaries: 0,
            residues: Vec::new(),
        };
        lowering.place_signals();
        Ok(lowering)
    }

    fn place_signals(&mut self) {
        let module = self.module;
        for (index, port) in module.inputs.iter().enumerate() {
            self.place(&port.bits, Value::Input(index));
        }
        for (index, node) in module.nodes.iter().enumerate() {
            let live: Bits = self.live_outputs(node).map(|(_, output)| output).collect();
            self.place(&live, Value::Node(index));
        }
        for (instance, (cell, _)) in module.instances.iter().enumerate() {
            for (port, (_, bits)) in cell.outputs.iter().enumerate() {
                self.place(bits, Value::Instance { instance, port });
            }
        }
    }

    fn place(&mut self, bits: &[Net], value: Value) {
        for (bit, net) in bits.iter().enumerate() {
            if let Net::Signal(signal) = net {
                let width = bits.len();
                self.places.insert(*signal, Place { value, width, bit });
            }
        }
    }

    /// The output bits that a node must compute. Only a multiplexer or a
    /// demultiplexer leaves out a bit that folds into another net.
    fn live_outputs<'s>(&'s self, node: &'s Node) -> impl Iterator<Item = (usize, Net)> + 's {
        let sparse = matches!(node.cell, Cell::Mux { .. } | Cell::Demux { .. });
        node.outputs
            .iter()
            .enumerate()
            .filter(move |(_, output)| !sparse || self.roots.is_root(**output))
            .map(|(bit, output)| (bit, Net::Signal(*output)))
    }

    fn lower(mut self, externs: &mut Externs) -> Result<String, Vec<Residue>> {
        let module = self.module;
        for (index, node) in module.nodes.iter().enumerate() {
            self.locate(node.position);
            self.lower_node(index, node, externs);
        }
        for index in 0..module.memories.len() {
            self.lower_memory(MemoryId(index));
        }
        for (index, (instance, position)) in module.instances.iter().enumerate() {
            self.locate(*position);
            self.lower_instance(index, instance, externs);
        }
        self.location.clear();
        let outputs: Vec<(Value, usize)> = module
            .outputs
            .iter()
            .map(|port| (self.word(&port.bits), port.bits.len()))
            .collect();
        if !self.residues.is_empty() {
            return Err(self.residues);
        }
        let types = joined(outputs.iter().map(|(_, width)| format!("i{width}")));
        let values = joined(outputs.iter().map(|(value, _)| value));
        let terminator = match outputs.is_empty() {
            true => "hw.output".to_owned(),
            false => format!("hw.output {values} : {types}"),
        };
        Ok(format!(
            "hw.module @{}({}) {{\n{}  {terminator}\n}}\n",
            Quoted(&module.name),
            self.port_list(),
            self.text,
        ))
    }

    fn port_list(&self) -> String {
        let input = |(index, port): (usize, &Port)| {
            format!("in %p{index} {} : i{}", Quoted(&port.name), port.bits.len())
        };
        let output = |port: &Port| format!("out {} : i{}", Quoted(&port.name), port.bits.len());
        let inputs = self.module.inputs.iter().enumerate().map(input);
        joined(inputs.chain(self.module.outputs.iter().map(output)))
    }

    fn locate(&mut self, position: Option<Position>) {
        self.location = position.map_or_else(String::new, |position| {
            let file = self.netlist.files[position.file].to_string_lossy();
            format!(
                " loc({}:{}:{})",
                Quoted(&file),
                position.line,
                position.column
            )
        });
    }

    fn reject(&mut self, cause: ResidueCause, position: Option<Position>) {
        self.residues.push(Residue {
            module: Some(self.module.name.clone()),
            cause,
            location: position.map(|position| self.netlist.location(position)),
        });
    }

    fn define(&mut self, value: Value, op: fmt::Arguments<'_>) {
        let location = &self.location;
        writeln!(self.text, "  {value} = {op}{location}").expect("a String takes any text");
    }

    fn perform(&mut self, op: fmt::Arguments<'_>) {
        writeln!(self.text, "  {op}{}", self.location).expect("a String takes any text");
    }

    fn emit(&mut self, op: fmt::Arguments<'_>) -> Value {
        let value = Value::Temporary(self.temporaries);
        self.temporaries += 1;
        self.define(value, op);
        value
    }

    fn constant(&mut self, bits: Bits) -> Value {
        self.word(&bits)
    }

    fn word(&mut self, bits: &[Net]) -> Value {
        if bits.is_empty() {
            return self.word(&[Net::LOW]);
        }
        let defined = |net: &Net| match self.roots.root(*net) {
            net if is_zero(net) => Net::LOW,
            net => net,
        };
        let bits: Bits = bits.iter().map(defined).collect();
        if let Some(value) = self.words.get(&bits) {
            return *value;
        }
        let parts = self.parts(&bits);
        let value = match parts.as_slice() {
            [(value, _)] => *value,
            parts => {
                let values = joined(parts.iter().rev().map(|(value, _)| value));
                let types = joined(parts.iter().rev().map(|(_, width)| format!("i{width}")));
                self.emit(format_args!("comb.concat {values} : {types}"))
            }
        };
        self.words.insert(bits, value);
        value
    }

    fn parts(&mut self, bits: &[Net]) -> Vec<(Value, usize)> {
        let mut parts = Vec::new();
        let mut start = 0;
        while start < bits.len() {
            let rest = &bits[start..];
            let first = rest[0];
            let run = |follows: &dyn Fn(usize, Net) -> bool| {
                let mut nets = rest.iter().enumerate();
                nets.position(|(index, net)| !follows(index, *net))
                    .unwrap_or(rest.len())
            };
            let (value, width) = match first {
                Net::Constant(_) => {
                    let width = run(&|_, net| matches!(net, Net::Constant(_)));
                    (self.literal(&rest[..width]), width)
                }
                Net::Signal(signal) => {
                    let place = self.places[&signal];
                    let follows = |index: usize, net: Net| match net {
                        Net::Signal(signal) => {
                            let next = self.places[&signal];
                            next.value == place.value && next.bit == place.bit + index
                        }
                        Net::Constant(_) => false,
                    };
                    let slice = run(&follows);
                    let copies = run(&|_, net| net == first);
                    if copies > 1 {
                        let bit = self.extract(place, 1);
                        let copy =
                            self.emit(format_args!("comb.replicate {bit} : (i1) -> i{copies}"));
                        (copy, copies)
                    } else {
                        (self.extract(place, slice), slice)
                    }
                }
            };
            parts.push((value, width));
            start += width;
        }
        parts
    }

    fn literal(&mut self, bits: &[Net]) -> Value {
        if let Some(value) = self.words.get(bits) {
            return *value;
        }
        let width = bits.len();
        let digits = literal(bits.iter().map(|net| *net == Net::HIGH));
        let value = self.emit(format_args!("hw.constant {digits} : i{width}"));
        self.words.insert(bits.to_vec(), value);
        value
    }

    fn extract(&mut self, place: Place, width: usize) -> Value {
        if width == place.width {
            return place.value;
        }
        let Place { value, bit, .. } = place;
        let source = place.width;
        self.emit(format_args!(
            "comb.extract {value} from {bit} : (i{source}) -> i{width}"
        ))
    }

    fn low_bits(&mut self, value: Value, width: usize, wanted: usize) -> Value {
        let bit = 0;
        self.extract(Place { value, width, bit }, wanted)
    }

    fn inverted(&mut self, value: Value, width: usize) -> Value {
        let ones = self.constant(vec![Net::HIGH; width]);
        self.emit(format_args!("comb.xor {value}, {ones} : i{width}"))
    }

    fn is_true(&mut self, bits: &[Net]) -> Value {
        let value = self.word(bits);
        let width = bits.len().max(1);
        if width == 1 {
            return value;
        }
        let zero = self.constant(vec![Net::LOW; width]);
        self.emit(format_args!("comb.icmp ne {value}, {zero} : i{width}"))
    }

    fn mux(&mut self, select: Value, high: Value, low: Value, ty: &str) -> Value {
        self.emit(format_args!("comb.mux {select}, {high}, {low} : {ty}"))
    }

    fn asserted(&mut self, control: Control) -> Value {
        let value = self.word(&[control.net]);
        match control.active_high {
            true => value,
            false => self.inverted(value, 1),
        }
    }

    fn clock(&mut self, clock: Clock) -> Value {
        let clock = Clock {
            net: self.roots.root(clock.net),
            ..clock
        };
        if let Some(value) = self.clocks.get(&clock) {
            return *value;
        }
        let value = if clock.rising {
            let level = self.word(&[clock.net]);
            self.emit(format_args!("seq.to_clock {level}"))
        } else {
            let rising = self.clock(Clock {
                rising: true,
                ..clock
            });
            self.emit(format_args!("seq.clock_inv {rising}"))
        };
        self.clocks.insert(clock, value);
        value
    }

    fn lower_node(&mut self, index: usize, node: &Node, externs: &mut Externs) {
        let result = Value::Node(index);
        let width = node.outputs.len();
        match &node.cell {
            Cell::Not { a } => {
                let [a, ones] = [a.as_slice(), &vec![Net::HIGH; width]].map(|bits| self.word(bits));
                self.define(result, format_args!("comb.xor {a}, {ones} : i{width}"));
            }
            Cell::Negate { a } => {
                let [zero, a] = [&vec![Net::LOW; width], a].map(|bits| self.word(bits));
                self.define(result, format_args!("comb.sub {zero}, {a} : i{width}"));
            }
            Cell::Reduce {
                operator,
                inverted,
                a,
            } => self.lower_reduction(result, *operator, *inverted, a),
            Cell::Word { operator, a, b } => self.lower_word_operator(result, *operator, a, b),
            Cell::Division {
                operator,
                signed,
                a,
                b,
            } => {
                let op = match (operator, signed) {
                    (DivisionOperator::Divide, false) => "divu",
                    (DivisionOperator::Divide, true) => "divs",
                    (DivisionOperator::Remainder, false) => "modu",
                    (DivisionOperator::Remainder, true) => "mods",
                };
                let operands = [a, b].map(|bits| self.word(bits));
                self.define_low_bits(result, width, a.len(), op, operands);
            }
            Cell::Compare { operator, a, b } => {
                let predicate = match operator {
                    Comparison::Equal => "eq",
                    Comparison::NotEqual => "ne",
                    Comparison::Less { signed: false } => "ult",
                    Comparison::Less { signed: true } => "slt",
                    Comparison::LessEqual { signed: false } => "ule",
                    Comparison::LessEqual { signed: true } => "sle",
                    Comparison::Greater { signed: false } => "ugt",
                    Comparison::Greater { signed: true } => "sgt",
                    Comparison::GreaterEqual { signed: false } => "uge",
                    Comparison::GreaterEqual { signed: true } => "sge",
                };
                let width = a.len().max(1);
                let [a, b] = [a, b].map(|bits| self.word(bits));
                self.define(
                    result,
                    format_args!("comb.icmp {predicate} {a}, {b} : i{width}"),
                );
            }
            Cell::Connect { operator, a, b } => {
                let [mut a, b] = [a, b].map(|bits| self.is_true(bits));
                if *operator == Connective::Implies {
                    a = self.inverted(a, 1);
                }
                let op = match operator {
                    Connective::And => "and",
                    Connective::Or | Connective::Implies => "or",
                    Connective::Equivalent => "icmp eq",
                };
                self.define(result, format_args!("comb.{op} {a}, {b} : i1"));
            }
            Cell::Shift {
                operator,
                a,
                amount,
            } => {
                let op = match operator {
                    ShiftOperator::Left => "shl",
                    ShiftOperator::Right => "shru",
                    ShiftOperator::ArithmeticRight => "shrs",
                };
                let signed = *operator == ShiftOperator::ArithmeticRight;
                self.define_shift(result, width, op, [a, amount], signed);
            }
            Cell::ShiftDown {
                a,
                amount,
                amount_signed,
            } => self.lower_shift_down(result, width, a, amount, *amount_signed),
            Cell::Mux { select, low, high } => self.lower_mux(result, node, [select, low, high]),
            Cell::Demux { word, select } => self.lower_demux(result, node, word, select),
            Cell::FlipFlop(flip_flop) => self.lower_flip_flop(result, node, flip_flop),
            Cell::Latch { name, enable, data } => {
                self.lower_latch(result, name, [enable, data], externs)
            }
            Cell::MemoryRead { .. } => {}
        }
    }

    fn define_low_bits(
        &mut self,
        result: Value,
        width: usize,
        source: usize,
        op: &str,
        [a, b]: [Value; 2],
    ) {
        if width == source {
            self.define(result, format_args!("comb.{op} {a}, {b} : i{source}"));
            return;
        }
        let wide = self.emit(format_args!("comb.{op} {a}, {b} : i{source}"));
        self.define(
            result,
            format_args!("comb.extract {wide} from 0 : (i{source}) -> i{width}"),
        );
    }

    fn lower_reduction(&mut self, result: Value, operator: Reduction, inverted: bool, a: &[Net]) {
        let width = a.len().max(1);
        let value = self.word(a);
        let (fill, predicate) = match (operator, inverted) {
            (Reduction::And, false) => (Net::HIGH, "eq"),
            (Reduction::And, true) => (Net::HIGH, "ne"),
            (Reduction::Or, false) => (Net::LOW, "ne"),
            (Reduction::Or, true) => (Net::LOW, "eq"),
            (Reduction::Xor, false) => {
                self.define(result, format_args!("comb.parity {value} : i{width}"));
                return;
            }
            (Reduction::Xor, true) => {
                let odd = self.emit(format_args!("comb.parity {value} : i{width}"));
                let one = self.constant(vec![Net::HIGH]);
                self.define(result, format_args!("comb.xor {odd}, {one} : i1"));
                return;
            }
        };
        let limit = self.constant(vec![fill; width]);
        self.define(
            result,
            format_args!("comb.icmp {predicate} {value}, {limit} : i{width}"),
        );
    }

    fn lower_word_operator(&mut self, result: Value, operator: WordOperator, a: &[Net], b: &[Net]) {
        let width = a.len();
        let op = match operator {
            WordOperator::Add => "add",
            WordOperator::Subtract => "sub",
            WordOperator::Multiply => "mul",
            WordOperator::And => "and",
            WordOperator::Or => "or",
            WordOperator::Xor | WordOperator::Xnor => "xor",
        };
        let [a, b] = [a, b].map(|bits| self.word(bits));
        if operator == WordOperator::Xnor {
            let ones = self.constant(vec![Net::HIGH; width]);
            self.define(result, format_args!("comb.xor {a}, {b}, {ones} : i{width}"));
            return;
        }
        self.define(result, format_args!("comb.{op} {a}, {b} : i{width}"));
    }

    fn trimmed<'b>(&self, bits: &'b [Net]) -> &'b [Net] {
        let used = bits
            .iter()
            .rposition(|net| !is_zero(self.roots.root(*net)))
            .map_or(1, |last| last + 1);
        &bits[..used.min(bits.len())]
    }

    fn define_shift(
        &mut self,
        result: Value,
        width: usize,
        op: &str,
        [a, amount]: [&[Net]; 2],
        signed: bool,
    ) {
        let amount = self.trimmed(amount);
        let source = a.len().max(amount.len());
        let operands = [
            self.word(&extended(a, source, signed)),
            self.word(&extended(amount, source, false)),
        ];
        self.define_low_bits(result, width, source, op, operands);
    }

    fn lower_shift_down(
        &mut self,
        result: Value,
        width: usize,
        a: &[Net],
        amount: &[Net],
        amount_signed: bool,
    ) {
        let a = extended(a, a.len().max(width), false);
        let sign = amount.last().map(|sign| self.roots.root(*sign));
        if !amount_signed || sign.is_none_or(is_zero) {
            self.define_shift(result, width, "shru", [&a, amount], false);
            return;
        }
        if let Some(negated) = self.negated_operand(amount) {
            if is_zero(self.roots.root(negated[negated.len() - 1])) {
                self.define_shift(result, width, "shl", [&a, negated], false);
                return;
            }
        }
        let count = amount.len();
        let source = a.len().max(count);
        let word = self.word(&extended(&a, source, false));
        let zero = self.constant(vec![Net::LOW; count]);
        let offset = self.word(amount);
        let opposite = self.emit(format_args!("comb.sub {zero}, {offset} : i{count}"));
        let ty = format!("i{source}");
        let shifted = [("shru", offset), ("shl", opposite)].map(|(op, amount)| {
            let amount = self.widened(amount, count, source);
            self.emit(format_args!("comb.{op} {word}, {amount} : {ty}"))
        });
        let negative = self.word(&amount[count - 1..]);
        let [down, up] = shifted;
        let either = self.mux(negative, up, down, &ty);
        self.define(
            result,
            format_args!("comb.extract {either} from 0 : (i{source}) -> i{width}"),
        );
    }

    fn negated_operand(&self, bits: &[Net]) -> Option<&'n [Net]> {
        let Net::Signal(first) = self.roots.root(*bits.first()?) else {
            return None;
        };
        let Driver::Node { node, bit: 0 } = self.module.driver(first) else {
            return None;
        };
        let node = &self.module.nodes[node];
        let Cell::Negate { a } = &node.cell else {
            return None;
        };
        let whole = bits.len() == node.outputs.len()
            && bits
                .iter()
                .zip(&node.outputs)
                .all(|(net, output)| self.roots.root(*net) == Net::Signal(*output));
        whole.then_some(a)
    }

    fn widened(&mut self, value: Value, width: usize, wanted: usize) -> Value {
        if width == wanted {
            return value;
        }
        let padding = wanted - width;
        let zero = self.constant(vec![Net::LOW; padding]);
        self.emit(format_args!(
            "comb.concat {zero}, {value} : i{padding}, i{width}"
        ))
    }

    fn lower_mux(&mut self, result: Value, node: &Node, [select, low, high]: [&[Net]; 3]) {
        let live: Vec<usize> = self.live_outputs(node).map(|(bit, _)| bit).collect();
        let mut groups: Vec<(Net, Vec<usize>)> = Vec::new();
        for bit in live {
            let select = self.roots.root(select[bit]);
            match groups.last_mut() {
                Some((last, bits)) if *last == select => bits.push(bit),
                _ => groups.push((select, vec![bit])),
            }
        }
        let operands = |lowering: &mut Self, (select, bits): &(Net, Vec<usize>)| {
            let arm = |arm: &[Net]| -> Bits { bits.iter().map(|bit| arm[*bit]).collect() };
            [
                lowering.word(&[*select]),
                lowering.word(&arm(high)),
                lowering.word(&arm(low)),
            ]
        };
        match groups.as_slice() {
            [] => {}
            [group] => {
                let [select, high, low] = operands(self, group);
                let width = group.1.len();
                self.define(
                    result,
                    format_args!("comb.mux {select}, {high}, {low} : i{width}"),
                );
            }
            groups => {
                let mut parts = Vec::new();
                for group in groups {
                    let [select, high, low] = operands(self, group);
                    let ty = format!("i{}", group.1.len());
                    parts.push((self.mux(select, high, low, &ty), ty));
                }
                let values = joined(parts.iter().rev().map(|(value, _)| value));
                let types = joined(parts.iter().rev().map(|(_, ty)| ty));
                self.define(result, format_args!("comb.concat {values} : {types}"));
            }
        }
    }

    fn lower_demux(&mut self, result: Value, node: &Node, word: &[Net], select: &[Net]) {
        let live: HashSet<usize> = self.live_outputs(node).map(|(bit, _)| bit).collect();
        let selected = self.word(select);
        let width = select.len();
        let mut parts = Vec::new();
        for slot in 0..node.outputs.len() / word.len() {
            let kept: Bits = word
                .iter()
                .enumerate()
                .filter(|(bit, _)| live.contains(&(slot * word.len() + bit)))
                .map(|(_, net)| *net)
                .collect();
            if kept.is_empty() {
                continue;
            }
            let index = self.constant(constant_bits(slot as u64, width));
            let hit = self.emit(format_args!("comb.icmp eq {selected}, {index} : i{width}"));
            let ty = format!("i{}", kept.len());
            let value = match self.uniform(&kept) {
                Some(Net::HIGH) if kept.len() == 1 => hit,
                _ => {
                    let zero = self.constant(vec![Net::LOW; kept.len()]);
                    let kept = self.word(&kept);
                    self.mux(hit, kept, zero, &ty)
                }
            };
            parts.push((value, ty));
        }
        let values = joined(parts.iter().rev().map(|(value, _)| value));
        let types = joined(parts.iter().rev().map(|(_, ty)| ty));
        self.define(result, format_args!("comb.concat {values} : {types}"));
    }

    fn uniform(&self, bits: &[Net]) -> Option<Net> {
        self.roots.uniform(bits)
    }

    fn lower_flip_flop(&mut self, result: Value, node: &Node, flip_flop: &FlipFlop) {
        let width = node.outputs.len();
        let ty = format!("i{width}");
        let clock = self.clock(flip_flop.clock);
        let clear = match (&flip_flop.load, flip_flop.enable) {
            (None, None) => self.synchronous_reset(&flip_flop.next),
            _ => None,
        };
        let mut next = match &clear {
            Some(clear) => self.word(&clear.otherwise),
            None => self.word(&flip_flop.next),
        };
        if let Some(enable) = flip_flop.enable {
            let enable = self.asserted(enable);
            next = self.mux(enable, next, result, &ty);
        }
        let reset = match (&flip_flop.load, &clear) {
            (Some(AsyncLoad { control, value }), _) => Some(("async", control, value)),
            (None, Some(clear)) => Some(("sync", &clear.control, &clear.value)),
            (None, None) => None,
        };
        let reset = reset.map(|(kind, control, value)| {
            let control = self.asserted(*control);
            let value = self.word(value);
            format!(" reset {kind} {control}, {value}")
        });
        let states: Vec<Option<bool>> = node
            .outputs
            .iter()
            .map(|output| self.module.power_on.get(output).copied())
            .collect();
        let preset = states.iter().any(Option::is_some).then(|| {
            let bits = states.iter().map(|state| state.unwrap_or(false));
            format!(" preset {}", literal(bits))
        });
        let name = Quoted(&flip_flop.name);
        self.define(
            result,
            format_args!(
                "seq.firreg {next} clock {clock}{}{} {{name = {name}}} : {ty}",
                reset.unwrap_or_default(),
                preset.unwrap_or_default(),
            ),
        );
    }

    fn lower_latch(
        &mut self,
        result: Value,
        name: &str,
        [enable, data]: [&[Net]; 2],
        externs: &mut Externs,
    ) {
        let mut groups: Vec<(Net, Bits)> = Vec::new();
        for (enable, data) in enable.iter().zip(data) {
            let enable = self.roots.root(*enable);
            match groups.last_mut() {
                Some((last, word)) if *last == enable => word.push(*data),
                _ => groups.push((enable, vec![*data])),
            }
        }
        let whole = groups.len() == 1;
        let mut parts = Vec::new();
        for (enable, data) in groups {
            let width = data.len();
            let [enable, data] = [self.word(&[enable]), self.word(&data)];
            let latch = externs.latch(width);
            let op = format!(
                "hw.instance {} @{latch}(en: {enable}: i1, d: {data}: i{width}) -> (q: i{width})",
                Quoted(name)
            );
            match whole {
                true => self.define(result, format_args!("{op}")),
                false => parts.push((self.emit(format_args!("{op}")), format!("i{width}"))),
            }
        }
        if !whole {
            let values = joined(parts.iter().rev().map(|(value, _)| value));
            let types = joined(parts.iter().rev().map(|(_, ty)| ty));
            self.define(result, format_args!("comb.concat {values} : {types}"));
        }
    }

    /// The outermost choice of `next`, if one arm of it is constant in every bit.
    fn synchronous_reset(&self, next: &[Net]) -> Option<SynchronousReset> {
        let mut select = None;
        let mut arms = [Vec::new(), Vec::new()];
        for net in next.iter().map(|net| self.roots.root(*net)) {
            let choice = match net {
                Net::Constant(_) => [net, net],
                Net::Signal(signal) => {
                    let Driver::Node { node, bit } = self.module.driver(signal) else {
                        return None;
                    };
                    let Cell::Mux {
                        select: selects,
                        low,
                        high,
                    } = &self.module.nodes[node].cell
                    else {
                        return None;
                    };
                    let chosen = self.roots.root(selects[bit]);
                    if *select.get_or_insert(chosen) != chosen {
                        return None;
                    }
                    [low[bit], high[bit]]
                }
            };
            for (arm, net) in arms.iter_mut().zip(choice) {
                arm.push(net);
            }
        }
        let net = select?;
        let [low, high] = arms;
        let (active_high, value, otherwise) = if self.is_constant(&high) {
            (true, high, low)
        } else if self.is_constant(&low) {
            (false, low, high)
        } else {
            return None;
        };
        Some(SynchronousReset {
            control: Control { net, active_high },
            value,
            otherwise,
        })
    }

    fn is_constant(&self, bits: &[Net]) -> bool {
        bits.iter()
            .all(|net| matches!(self.roots.root(*net), Net::Constant(_)))
    }

    fn lower_instance(&mut self, index: usize, instance: &Instance, externs: &mut Externs) {
        let widths = |ports: &[(String, Bits)]| -> Vec<(String, usize)> {
            ports
                .iter()
                .map(|(name, bits)| (name.clone(), bits.len()))
                .collect()
        };
        let (symbol, inputs, outputs) = match instance.definition {
            Definition::BlackBox => {
                let typed = |parameter: &Parameter| {
                    (parameter.name.clone(), parameter_type(&parameter.value))
                };
                let signature = Signature {
                    module: instance.module.clone(),
                    inputs: widths(&instance.inputs),
                    outputs: widths(&instance.outputs),
                    parameters: instance.parameters.iter().map(typed).collect(),
                };
                let outputs = widths(&instance.outputs);
                (externs.symbol(signature), instance.inputs.clone(), outputs)
            }
            Definition::Module => {
                let module = (self.netlist.modules.iter())
                    .find(|module| module.name == instance.module)
                    .expect("sv-elab elaborates every module that it instantiates");
                let connected = |port: &Port| {
                    let named = |(name, _): &&(String, Bits)| *name == port.name;
                    let undriven = || vec![Net::UNDEFINED; port.bits.len()];
                    let bits = instance.inputs.iter().find(named);
                    (
                        port.name.clone(),
                        bits.map_or_else(undriven, |(_, bits)| bits.clone()),
                    )
                };
                let output = |port: &Port| (port.name.clone(), port.bits.len());
                (
                    instance.module.clone(),
                    module.inputs.iter().map(connected).collect(),
                    module.outputs.iter().map(output).collect(),
                )
            }
        };
        let name = match instance.name.as_str() {
            "" => format!("{}_{index}", instance.module),
            name => name.to_owned(),
        };
        let arguments = joined(inputs.iter().map(|(name, bits)| {
            let value = self.word(bits);
            format!("{}: {value}: i{}", Quoted(name), bits.len())
        }));
        let types = joined(
            outputs
                .iter()
                .map(|(name, width)| format!("{}: i{width}", Quoted(name))),
        );
        let parameters = parameter_list(instance.parameters.iter().map(|parameter| {
            let ty = parameter_type(&parameter.value);
            let value = parameter_value(&parameter.value);
            format!("{}: {ty} = {value}", Quoted(&parameter.name))
        }));
        let results = joined(outputs.iter().enumerate().map(|(position, (name, _))| {
            let named = |(output, _): &(String, Bits)| output == name;
            match instance.outputs.iter().position(named) {
                Some(port) => Value::Instance {
                    instance: index,
                    port,
                }
                .to_string(),
                None => format!("%i{index}_unconnected_{position}"),
            }
        }));
        let assignment = match outputs.is_empty() {
            true => String::new(),
            false => format!("{results} = "),
        };
        let attributes = joined(instance.attributes.iter().map(|attribute| {
            let ty = parameter_type(&attribute.value);
            let value = parameter_value(&attribute.value);
            format!(
                "#hw.param.decl<{}: {ty} = {value}>",
                Quoted(&attribute.name)
            )
        }));
        let attributes = match attributes.is_empty() {
            true => attributes,
            false => format!(" {{{} = [{attributes}]}}", HwModule::VERILOG_ATTRIBUTES),
        };
        self.perform(format_args!(
            "{assignment}hw.instance {} @{}{parameters}({arguments}) -> ({types}){attributes}",
            Quoted(&name),
            Quoted(&symbol),
        ));
    }
}
