use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::arrival::{Accumulator, Arrival, Place, ProductDelays, Terms};
use super::boundary::CellOutputs;
use crate::accumulation::{held_product, Accumulation};
use crate::estimate::{bits, Loaded};
use crate::ffi::{Api, MlirOperation};
use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::target::{Delay, Delays, Dsp, Picoseconds, Read, TargetCosts};
use crate::view::{HwModule, MemoryRead, MemoryReadWrite, OpKind, Predicate};

/// The index of a node in its graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct NodeId(pub(super) usize);

/// The index of a multiplication among those of the module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProductId(pub(super) usize);

/// A value, or an end of a path.
pub(super) struct Node {
    pub(super) function: Function,
    pub(super) inputs: Vec<NodeId>,
}

impl Node {
    pub(super) fn is_end(&self) -> bool {
        matches!(self.function, Function::End { .. })
    }

    /// The inputs that a path to the node runs through.
    pub(super) fn sources(&self) -> &[NodeId] {
        match self.function {
            Function::End { .. } => &self.inputs[..1],
            _ => &self.inputs,
        }
    }
}

pub(super) enum Function {
    Start(Picoseconds),
    /// A register that holds a product. It moves into the DSP of the product.
    ProductRegister(ProductId),
    Wires,
    /// The bits from `low` on, as a share of the word.
    Extract(Range<f64>),
    /// Bitwise logic of its inputs.
    Gates,
    Block(Picoseconds),
    /// The output of a cell, with the delay from each input and the time after the clock.
    Cell {
        start: Picoseconds,
        delays: Vec<Picoseconds>,
    },
    Product(ProductId),
    /// Has the role of each input.
    Sum {
        roles: Vec<Role>,
        adder: Delay,
    },
    /// Reads its first input. The others are the muxes that the pins of a register
    /// take in. `product` is what the register holds.
    End {
        product: Option<ProductId>,
    },
}

#[derive(Clone, Copy)]
pub(super) enum Role {
    Word,
    Carry,
    /// Has the adder behind the product if its DSP takes that in.
    Product(ProductId, Option<Accumulator>),
    PartialSum,
}

/// What a node gives to its readers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Signal {
    pub(super) arrival: Arrival,
    /// Of a sum.
    pub(super) terms: Terms,
}

/// The combinational paths of a module. Each node comes after its inputs, until
/// a node is derived again.
pub(super) struct Graph<'c, 'm> {
    pub(super) api: &'static Api,
    pub(super) costs: &'c dyn TargetCosts,
    pub(super) delays: Delays,
    pub(super) module: HwModule<'m>,
    pub(super) nodes: Vec<Node>,
    pub(super) products: Vec<ProductDelays>,
    /// Whether a path closes on itself. The graph leaves out the word that closes it.
    pub(super) has_cycle: bool,
    /// Those of the cells whose delays are known.
    cell_outputs: CellOutputs<'m>,
    ids: HashMap<Value<'m>, NodeId>,
    multiplications: HashMap<Value<'m>, ProductId>,
    ends: HashMap<MlirOperation, Vec<NodeId>>,
}

/// A value whose inputs get their nodes first.
struct Open<'m> {
    value: Value<'m>,
    function: Function,
    inputs: Vec<Value<'m>>,
    visited: usize,
}

impl<'c, 'm> Graph<'c, 'm> {
    /// Takes the delays of each multiplication in the order of the module.
    pub(super) fn of(
        costs: &'c dyn TargetCosts,
        module: HwModule<'m>,
        cell_outputs: CellOutputs<'m>,
        product_delays: impl IntoIterator<Item = ProductDelays>,
    ) -> Self {
        let mut graph = Self::without_nodes(costs, module, cell_outputs, product_delays);
        for operation in module.operation().body() {
            graph.add_ends(operation);
        }
        graph
    }

    /// Knows how each value follows from others, but not yet when it settles.
    pub(super) fn without_nodes(
        costs: &'c dyn TargetCosts,
        module: HwModule<'m>,
        cell_outputs: CellOutputs<'m>,
        product_delays: impl IntoIterator<Item = ProductDelays>,
    ) -> Self {
        let mut graph = Self {
            api: module.operation().api,
            costs,
            delays: costs.delays(),
            module,
            nodes: Vec::new(),
            products: Vec::new(),
            has_cycle: false,
            cell_outputs,
            ids: HashMap::new(),
            multiplications: HashMap::new(),
            ends: HashMap::new(),
        };
        for (multiplication, delays) in multiplications(module).zip(product_delays) {
            graph.add_product(multiplication, delays);
        }
        graph
    }

    pub(super) fn add_product(&mut self, multiplication: Operation<'m>, delays: ProductDelays) {
        let product = ProductId(self.products.len());
        self.products.push(delays);
        self.multiplications
            .insert(multiplication.results()[0], product);
    }

    pub(super) fn known(&self, value: Value<'m>) -> Option<NodeId> {
        self.ids.get(&value).copied()
    }

    /// Forgets the node of a value whose address now belongs to another one.
    pub(super) fn forget(&mut self, value: Value<'m>) {
        self.ids.remove(&value);
    }

    /// The node of `value`, after the nodes of all values that it depends on.
    pub(super) fn node(&mut self, value: Value<'m>) -> NodeId {
        if let Some(id) = self.known(value) {
            return id;
        }
        let mut open = HashSet::from([value]);
        let mut stack = vec![self.open(value)];
        while let Some(top) = stack.last_mut() {
            if let Some(&input) = top.inputs.get(top.visited) {
                top.visited += 1;
                if !self.ids.contains_key(&input) {
                    match open.insert(input) {
                        true => stack.push(self.open(input)),
                        false => self.has_cycle = true,
                    }
                }
                continue;
            }
            let Open {
                value,
                function,
                inputs,
                ..
            } = stack.pop().expect("the loop has the top of the stack");
            let inputs = inputs.iter().filter_map(|input| self.known(*input));
            let node = Node {
                function,
                inputs: inputs.collect(),
            };
            let id = self.push(node);
            self.ids.insert(value, id);
        }
        self.ids[&value]
    }

    fn open(&self, value: Value<'m>) -> Open<'m> {
        let (function, inputs) = self.function(value);
        Open {
            value,
            function,
            inputs,
            visited: 0,
        }
    }

    fn push(&mut self, node: Node) -> NodeId {
        self.nodes.push(node);
        NodeId(self.nodes.len() - 1)
    }

    /// Returns the ends that `operation` had before.
    pub(super) fn add_ends(&mut self, operation: Operation<'m>) -> Vec<NodeId> {
        let api = self.api;
        let mut sampled = operation.operands();
        let mut ends = Vec::new();
        match OpKind::read(operation) {
            Some(OpKind::Register(register)) => {
                let held = operation.results()[0];
                let Loaded {
                    controls,
                    data,
                    muxes,
                } = Loaded::of(api, register.next, held);
                sampled.swap_remove(0);
                sampled.extend(controls);
                let product = held_product(operation).map(|product| self.product(product));
                let inputs = [data].into_iter().chain(muxes);
                let inputs = inputs.map(|value| self.node(value)).collect();
                ends.push(self.push(Node {
                    function: Function::End { product },
                    inputs,
                }));
            }
            Some(
                OpKind::Output
                | OpKind::Instance { .. }
                | OpKind::MemoryRead(_)
                | OpKind::MemoryWrite(_)
                | OpKind::MemoryReadWrite(_),
            ) => {}
            _ => return Vec::new(),
        }
        for value in sampled {
            let inputs = vec![self.node(value)];
            ends.push(self.push(Node {
                function: Function::End { product: None },
                inputs,
            }));
        }
        self.ends.insert(operation.raw, ends).unwrap_or_default()
    }

    pub(super) fn product(&self, multiplication: Operation<'m>) -> ProductId {
        self.multiplications[&multiplication.results()[0]]
    }

    /// How a value follows from others.
    pub(super) fn function(&self, value: Value<'m>) -> (Function, Vec<Value<'m>>) {
        let api = self.api;
        let start = |time| (Function::Start(time), Vec::new());
        let Some(operation) = value.defining_operation(api) else {
            return start(Picoseconds(0));
        };
        let Some(kind) = OpKind::read(operation) else {
            return start(Picoseconds(0));
        };
        let delays = &self.delays;
        let mut variables = operation.operands();
        if !matches!(kind, OpKind::Add | OpKind::Sub) {
            variables.retain(|operand| constant(api, *operand).is_none());
        }
        let widest = || variables.iter().map(|variable| bits(api, *variable)).max();
        let widest = || widest().unwrap_or(0);
        let levels = |count: u64| Function::Block(delays.lut * count);
        let function = match kind {
            OpKind::Register(_) => {
                return match held_product(operation) {
                    Some(product) => (Function::ProductRegister(self.product(product)), Vec::new()),
                    None => start(delays.register),
                }
            }
            OpKind::MemoryRead(MemoryRead { memory, .. })
            | OpKind::MemoryReadWrite(MemoryReadWrite { memory, .. }) => {
                let memory = memory.defining_operation(api).and_then(OpKind::read);
                let Some(OpKind::Memory(memory)) = memory else {
                    unreachable!("a verified port has a memory")
                };
                let read = Read::with_latency(memory.read_latency);
                let cost = self.costs.memory(memory.depth, memory.width, read);
                let delay = cost.delay.total();
                if memory.read_latency > 0 {
                    return start(delay);
                }
                Function::Block(delay)
            }
            OpKind::Instance { .. } => {
                let Some(output) = self.cell_outputs.get(&value) else {
                    return start(Picoseconds(0));
                };
                let (inputs, delays) = output.paths.iter().unzip();
                let start = output.start;
                return (Function::Cell { start, delays }, inputs);
            }
            OpKind::Constant(_)
            | OpKind::AggregateConstant(_)
            | OpKind::Memory(_)
            | OpKind::ConstantClock(_) => return start(Picoseconds(0)),
            OpKind::Mul => Function::Product(self.product(operation)),
            OpKind::Add | OpKind::Sub => {
                let terms = variables.iter().map(|operand| self.term(*operand));
                let (terms, roles) = terms.unzip();
                let width = bits(api, value);
                let adder = match kind {
                    OpKind::Sub => self.costs.subtractor(width).delay,
                    _ => self.costs.adder(width).delay,
                };
                return (Function::Sum { roles, adder }, terms);
            }
            OpKind::And
            | OpKind::Or
            | OpKind::Xor
            | OpKind::Mux
            | OpKind::TruthTable(_)
            | OpKind::AndInverter(_) => Function::Gates,
            OpKind::ICmp(predicate) => {
                Function::Block(self.comparison(predicate, widest(), variables.len()))
            }
            OpKind::Extract { low_bit } => {
                let source = f64::from(operation.operands()[0].width(api));
                let highest_bit = low_bit + value.width(api);
                Function::Extract(f64::from(low_bit) / source..f64::from(highest_bit) / source)
            }
            OpKind::Parity => levels(delays.lut_levels(widest())),
            OpKind::ArrayGet => {
                let index = operation.operands()[1].width(api);
                levels(delays.select_levels(index))
            }
            OpKind::Shl | OpKind::ShrU | OpKind::ShrS if variables.len() > 1 => {
                Function::Block(self.shift(bits(api, value)))
            }
            OpKind::DivU | OpKind::DivS | OpKind::ModU | OpKind::ModS => {
                let row = self.costs.subtractor(bits(api, value)).delay.total();
                Function::Block(row * u64::from(bits(api, value)))
            }
            _ => Function::Wires,
        };
        (function, variables)
    }

    pub(super) fn comparison(
        &self,
        predicate: Predicate,
        width: u32,
        variables: usize,
    ) -> Picoseconds {
        match predicate {
            Predicate::Eq | Predicate::Ne => {
                self.delays.lut * self.delays.lut_levels(width * variables as u32)
            }
            _ if variables < 2 => self.costs.comparison_with_constant(width).delay.total(),
            _ => self.costs.comparison(width).delay.total(),
        }
    }

    /// The delay of a shift by a variable amount.
    pub(super) fn shift(&self, width: u32) -> Picoseconds {
        let stages = width.next_power_of_two().trailing_zeros();
        self.delays.lut * self.delays.select_levels(stages)
    }

    /// What an adder adds with `operand`, and its role there.
    fn term(&self, operand: Value<'m>) -> (Value<'m>, Role) {
        let source = Accumulation::behind(self.api, operand);
        let source = source.filter(|(_, accumulation)| accumulation.operand == operand);
        match source {
            Some((source, accumulation)) => match self.product_role(source, &accumulation) {
                Some(role) => (operand, role),
                None => (source.results()[0], Role::PartialSum),
            },
            None => (operand, self.word_role(operand)),
        }
    }

    fn product_role(&self, source: Operation<'m>, accumulation: &Accumulation<'m>) -> Option<Role> {
        let is_product = OpKind::read(source) == Some(OpKind::Mul);
        is_product.then(|| {
            let product = self.product(source);
            let dsp = self.only_dsp(product);
            let dsp = dsp.filter(|dsp| accumulation.fits(dsp));
            Role::Product(product, dsp.and_then(Accumulator::of))
        })
    }

    fn word_role(&self, value: Value<'m>) -> Role {
        match bits(self.api, value) {
            1 => Role::Carry,
            _ => Role::Word,
        }
    }

    /// The DSP of a product that needs only one.
    pub(super) fn only_dsp(&self, product: ProductId) -> Option<&'c Dsp> {
        let in_dsps = self.products[product.0].in_dsps;
        let cell = in_dsps.and_then(|in_dsps| in_dsps.only_cell);
        cell.map(|cell| &self.costs.dsps()[cell.0])
    }

    fn chosen_dsp(&self, product: ProductId, in_dsps: &[bool]) -> Option<&'c Dsp> {
        self.only_dsp(product).filter(|_| in_dsps[product.0])
    }

    /// Where the only adder that reads `term` adds it.
    pub(super) fn place(&self, term: Value<'m>, in_dsps: &[bool]) -> Place {
        let source = Accumulation::behind(self.api, term);
        let product =
            source.and_then(|(source, accumulation)| self.product_role(source, &accumulation));
        self.place_of(product.unwrap_or_else(|| self.word_role(term)), in_dsps)
    }

    fn place_of(&self, role: Role, in_dsps: &[bool]) -> Place {
        match role {
            Role::Product(product, Some(accumulator)) if in_dsps[product.0] => {
                Place::Dsp(accumulator)
            }
            Role::Carry => Place::Carry,
            _ => Place::Word,
        }
    }

    /// The signal of `node`, where the products with `in_dsps` set use DSPs.
    pub(super) fn signal(
        &self,
        node: &Node,
        in_dsps: &[bool],
        signals: impl Fn(NodeId) -> Signal,
    ) -> Signal {
        let delays = &self.delays;
        let inputs = node.sources().iter();
        let inputs = inputs.map(|input| signals(*input).arrival);
        let arrival = match &node.function {
            Function::Start(time) => Arrival::of_all_bits(*time),
            Function::ProductRegister(product) => {
                Arrival::of_all_bits(match self.chosen_dsp(*product, in_dsps) {
                    Some(dsp) => dsp.delays.registered_product,
                    None => delays.register,
                })
            }
            Function::Wires => delays.wires(inputs),
            Function::Extract(part) => delays.extract(inputs, part),
            Function::Gates => delays.gates(inputs),
            Function::Block(delay) => delays.block(inputs, *delay),
            Function::Cell {
                start,
                delays: paths,
            } => {
                let paths = inputs.zip(paths);
                let paths = paths.map(|(input, delay)| delays.block([input].into_iter(), *delay));
                delays.wires(paths.chain([Arrival::of_all_bits(*start)]))
            }
            Function::Product(product) => {
                delays.product(inputs, self.products[product.0], in_dsps[product.0])
            }
            Function::Sum { roles, adder } => {
                let terms = node.inputs.iter().zip(roles).map(|(input, role)| {
                    let signal = signals(*input);
                    match role {
                        Role::PartialSum => signal.terms,
                        role => delays.term(signal.arrival, self.place_of(*role, in_dsps)),
                    }
                });
                let terms = terms.fold(Terms::default(), Terms::beside);
                return Signal {
                    arrival: delays.sum(terms, *adder),
                    terms,
                };
            }
            Function::End { product } => {
                let settled = delays.settled(inputs).total();
                let dsp = product.and_then(|product| self.chosen_dsp(product, in_dsps));
                Arrival::of_all_bits(match dsp {
                    Some(Dsp { delays, .. }) => {
                        settled.saturating_sub(delays.multiply) + delays.multiply_to_register
                    }
                    None => settled,
                })
            }
        };
        Signal {
            arrival,
            terms: Terms::default(),
        }
    }

    pub(super) fn settled(&self, signal: Signal) -> Picoseconds {
        self.delays.settled([signal.arrival].into_iter()).total()
    }
}

pub(super) fn multiplications<'m>(module: HwModule<'m>) -> impl Iterator<Item = Operation<'m>> {
    let operations = module.operation().body();
    operations.filter(|operation| OpKind::read(*operation) == Some(OpKind::Mul))
}
