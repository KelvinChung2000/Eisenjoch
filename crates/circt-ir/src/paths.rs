use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::accumulation::{only_register, Accumulation};
use crate::estimate::{bits, Loaded};
use crate::ffi::Api;
use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::target::{Delay, Delays, Picoseconds, TargetCosts};
use crate::view::{HwModule, MemoryRead, MemoryReadWrite, OpKind, Predicate};

/// The combinational paths of a module, for any choice of the multiplications
/// that use DSPs. Technology mapping adds up all terms of a sum in one chain, and
/// each product in a DSP takes one adder of that chain into the DSP.
pub(crate) struct Paths {
    delays: Delays,
    nodes: Vec<Node>,
    /// For each node, whether a path from a product with a choice leads to it.
    depends_on_products: Vec<bool>,
    ends: Vec<End>,
    products: Vec<ProductDelays>,
}

/// The slowest path that the form of a product can change, and the slowest one
/// of the others.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Slowest {
    pub(crate) through_products: Picoseconds,
    pub(crate) elsewhere: Picoseconds,
}

impl Slowest {
    pub(crate) fn beside(self, other: Self) -> Self {
        Self {
            through_products: self.through_products.max(other.through_products),
            elsewhere: self.elsewhere.max(other.elsewhere),
        }
    }
}

/// What the form of a multiplication changes in the timing.
#[derive(Clone, Copy)]
pub(crate) struct ProductDelays {
    pub(crate) in_luts: Delay,
    /// The number of blocks in series, or 0 without a form in DSPs.
    pub(crate) dsps: u64,
}

/// The index of a node that comes earlier in the list.
#[derive(Clone, Copy, PartialEq, Eq)]
struct NodeId(usize);

/// The index of a multiplication among those of the module.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProductId(usize);

struct Node {
    function: Function,
    inputs: Vec<NodeId>,
}

enum Function {
    Start(Picoseconds),
    /// A register that holds a product. It moves into the DSP of the product.
    ProductRegister(ProductId),
    Wires,
    /// The bits from `low` on, as a share of the word.
    Extract(Range<f64>),
    /// Bitwise logic of its inputs.
    Gates,
    /// Reads all bits before it settles any.
    Block(Picoseconds),
    Product(ProductId),
    /// Has the product of each input that is one.
    Sum {
        products: Vec<Option<ProductId>>,
        adder: Delay,
    },
}

struct End {
    value: NodeId,
    /// The product that the register at the end of the path holds.
    product: Option<ProductId>,
}

#[derive(Clone, Copy, Default)]
struct Terms {
    count: usize,
    settled: Delay,
}

impl Terms {
    fn include(&mut self, settled: Delay) {
        self.count += 1;
        self.settled = self.settled.beside(settled);
    }
}

impl Delays {
    /// Adds up the terms in LUTs first, and then the products in one DSP each.
    fn sum(&self, added: Terms, absorbed: Terms, adder: Delay) -> Delay {
        let compressors = Delay::of_all_bits(self.lut * compressor_levels(added.count));
        let in_luts = match added.count {
            0 | 1 => added.settled,
            _ => added.settled.before(compressors).before(adder),
        };
        let Some(following) = absorbed.count.checked_sub(1) else {
            return in_luts;
        };
        let first = match added.count {
            0 => absorbed.settled.total(),
            _ => (in_luts.total() + self.accumulate).max(absorbed.settled.total()),
        };
        Delay::of_all_bits(first + self.accumulate * following as u64)
    }
}

/// One bit behind a cone of gates, which technology mapping balances. An input
/// that settles late goes through fewer LUTs.
#[derive(Clone, Copy, Default)]
struct Bit {
    /// When the last input of the cone settles.
    inputs: f64,
    /// When the output would settle if a cone could use a part of a LUT.
    output: f64,
}

impl Bit {
    fn at(time: Picoseconds) -> Self {
        let time = time.0 as f64;
        Self {
            inputs: time,
            output: time,
        }
    }

    fn settled(self, lut: Picoseconds) -> Picoseconds {
        let luts = ((self.output - self.inputs) / lut.0 as f64).ceil();
        Picoseconds(self.inputs as u64) + lut * luts as u64
    }

    fn beside(self, other: Self) -> Self {
        Self {
            inputs: self.inputs.max(other.inputs),
            output: self.output.max(other.output),
        }
    }

    fn through_gate(lut: Picoseconds, sources: impl Iterator<Item = Self> + Clone) -> Self {
        let latest = sources.clone().fold(Self::default(), Self::beside);
        let lut = lut.0 as f64;
        let leaves = sources.map(|source| LUT_INPUTS.powf((source.output - latest.output) / lut));
        Self {
            output: latest.output + lut * leaves.sum::<f64>().max(1.0).log(LUT_INPUTS),
            ..latest
        }
    }

    /// The bit at `share` of the way from `self` to `highest`.
    fn towards(self, highest: Self, share: f64) -> Self {
        let between = |from: f64, to: f64| from + (to - from) * share;
        Self {
            inputs: between(self.inputs, highest.inputs),
            output: between(self.output, highest.output),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Arrival {
    lowest: Bit,
    highest: Bit,
}

impl Arrival {
    fn at(delay: Delay) -> Self {
        Self {
            lowest: Bit::at(delay.lowest_bit),
            highest: Bit::at(delay.total()),
        }
    }

    fn settled(self, lut: Picoseconds) -> Delay {
        let lowest_bit = self.lowest.settled(lut);
        Delay {
            lowest_bit,
            carry: self.highest.settled(lut).saturating_sub(lowest_bit),
        }
    }
}

const LUT_INPUTS: f64 = 6.0;

/// The levels of a tree of LUTs that joins `inputs` signals.
fn lut_levels(inputs: u32) -> u64 {
    f64::from(inputs).log(LUT_INPUTS).ceil().max(1.0) as u64
}

/// The levels of 3:2 compressors that bring `terms` numbers down to two.
fn compressor_levels(mut terms: usize) -> u64 {
    let mut levels = 0;
    while terms > 2 {
        terms -= terms / 3;
        levels += 1;
    }
    levels
}

impl Paths {
    pub(crate) fn of<'m>(
        costs: &dyn TargetCosts,
        module: HwModule<'m>,
        products: &[(Operation<'m>, ProductDelays)],
    ) -> Self {
        Builder::new(costs, module, products).build(products)
    }

    /// The slowest paths, where the products with `in_dsps` set use DSPs.
    pub(crate) fn slowest(&self, in_dsps: &[bool]) -> Slowest {
        let arrivals = self.arrivals(in_dsps);
        let latest = |depends: bool| {
            let ends = self.ends.iter();
            let ends = ends.filter(|end| self.depends_on_products[end.value.0] == depends);
            let times = ends.map(|end| self.end_time(end, &arrivals, in_dsps));
            times.max().unwrap_or_default()
        };
        Slowest {
            through_products: latest(true),
            elsewhere: latest(false),
        }
    }

    /// The slowest path through each product.
    pub(crate) fn through_each_product(&self, in_dsps: &[bool]) -> Vec<Picoseconds> {
        let arrivals = self.arrivals(in_dsps);
        let settled = |id: NodeId| arrivals[id.0].settled(self.delays.lut).total();
        let mut slowest: Vec<Option<Picoseconds>> = vec![None; self.nodes.len()];
        for end in &self.ends {
            let path = &mut slowest[end.value.0];
            *path = (*path).max(Some(self.end_time(end, &arrivals, in_dsps)));
        }
        let mut products = vec![Picoseconds(0); self.products.len()];
        for (index, Node { function, inputs }) in self.nodes.iter().enumerate().rev() {
            let Some(path) = slowest[index] else {
                continue;
            };
            if let Function::Product(product) | Function::ProductRegister(product) = function {
                products[product.0] = products[product.0].max(path);
            }
            let latest = inputs.iter().map(|input| settled(*input)).max();
            for input in inputs {
                let slack = latest.unwrap_or_default().saturating_sub(settled(*input));
                let through_input = &mut slowest[input.0];
                *through_input = (*through_input).max(Some(path.saturating_sub(slack)));
            }
        }
        products
    }

    fn absorbs(&self, in_dsps: &[bool], product: ProductId) -> bool {
        in_dsps[product.0] && self.products[product.0].dsps == 1
    }

    fn end_time(&self, end: &End, arrivals: &[Arrival], in_dsps: &[bool]) -> Picoseconds {
        let delays = &self.delays;
        let settled = arrivals[end.value.0].settled(delays.lut).total();
        match end.product {
            Some(product) if self.absorbs(in_dsps, product) => {
                settled.saturating_sub(delays.multiply) + delays.multiply_to_register
            }
            _ => settled,
        }
    }

    fn arrivals(&self, in_dsps: &[bool]) -> Vec<Arrival> {
        let delays = &self.delays;
        let absorbs = |product: ProductId| self.absorbs(in_dsps, product);
        let lut = delays.lut;
        let mut arrivals: Vec<Arrival> = Vec::with_capacity(self.nodes.len());
        for Node { function, inputs } in &self.nodes {
            let sources = || inputs.iter().map(|input| arrivals[input.0]);
            let settled = || {
                let sources = sources().map(|source| source.settled(lut));
                sources.fold(Delay::default(), Delay::beside)
            };
            let at = Delay::of_all_bits;
            let each_bit = |function: &dyn Fn(fn(Arrival) -> Bit) -> Bit| Arrival {
                lowest: function(|arrival| arrival.lowest),
                highest: function(|arrival| arrival.highest),
            };
            let latest = |bit| sources().map(bit).fold(Bit::default(), Bit::beside);
            let settles = match function {
                Function::Wires => {
                    arrivals.push(each_bit(&latest));
                    continue;
                }
                Function::Gates => {
                    arrivals.push(each_bit(&|bit| Bit::through_gate(lut, sources().map(bit))));
                    continue;
                }
                Function::Extract(part) => {
                    let Arrival { lowest, highest } = each_bit(&latest);
                    arrivals.push(Arrival {
                        lowest: lowest.towards(highest, part.start),
                        highest: lowest.towards(highest, part.end),
                    });
                    continue;
                }
                Function::Start(time) => at(*time),
                Function::ProductRegister(product) if absorbs(*product) => {
                    at(delays.registered_product)
                }
                Function::ProductRegister(_) => at(delays.register),
                Function::Block(delay) => at(settled().total() + *delay),
                Function::Product(product) => {
                    let ProductDelays { in_luts, dsps } = self.products[product.0];
                    match dsps.checked_sub(1).filter(|_| in_dsps[product.0]) {
                        Some(following) => {
                            let blocks = delays.multiply + delays.cascade * following;
                            at(settled().total() + blocks)
                        }
                        None => settled().before(in_luts),
                    }
                }
                Function::Sum { products, adder } => {
                    let mut added = Terms::default();
                    let mut absorbed = Terms::default();
                    for (source, product) in sources().zip(products) {
                        let source = source.settled(lut);
                        match product.is_some_and(absorbs) {
                            true => absorbed.include(source),
                            false => added.include(source),
                        }
                    }
                    delays.sum(added, absorbed, *adder)
                }
            };
            arrivals.push(Arrival::at(settles));
        }
        arrivals
    }
}

#[derive(Clone, Copy)]
enum Addend<'m> {
    PartialSum(Value<'m>),
    Product(ProductId),
}

struct Builder<'c, 'm> {
    api: &'static Api,
    costs: &'c dyn TargetCosts,
    module: HwModule<'m>,
    products: HashMap<Value<'m>, ProductId>,
    /// The operands of adders that end a product or a partial sum without other uses.
    addends: HashMap<Value<'m>, Addend<'m>>,
    /// The registers that hold nothing but a product.
    product_registers: HashMap<Value<'m>, ProductId>,
    ids: HashMap<Value<'m>, NodeId>,
    nodes: Vec<Node>,
}

impl<'c, 'm> Builder<'c, 'm> {
    fn new(
        costs: &'c dyn TargetCosts,
        module: HwModule<'m>,
        products: &[(Operation<'m>, ProductDelays)],
    ) -> Self {
        let api = module.operation().api;
        let mut builder = Self {
            api,
            costs,
            module,
            products: HashMap::new(),
            addends: HashMap::new(),
            product_registers: HashMap::new(),
            ids: HashMap::new(),
            nodes: Vec::new(),
        };
        for (index, (operation, _)) in products.iter().enumerate() {
            let product = ProductId(index);
            builder.products.insert(operation.results()[0], product);
            if let Some(register) = only_register(*operation) {
                builder.product_registers.insert(register, product);
            }
            if let Some(Accumulation { operand, .. }) = Accumulation::of(*operation) {
                builder.addends.insert(operand, Addend::Product(product));
            }
        }
        for operation in module.operation().body() {
            if let Some(OpKind::Add | OpKind::Sub) = OpKind::read(operation) {
                if let Some(Accumulation { operand, .. }) = Accumulation::of(operation) {
                    let sum = Addend::PartialSum(operation.results()[0]);
                    builder.addends.insert(operand, sum);
                }
            }
        }
        builder
    }

    fn build(mut self, products: &[(Operation<'m>, ProductDelays)]) -> Paths {
        let mut ends = Vec::new();
        for operation in self.module.operation().body() {
            let mut sampled = operation.operands();
            let mut product = None;
            match OpKind::read(operation) {
                Some(OpKind::Register(register)) => {
                    let held = operation.results()[0];
                    product = self.product_registers.get(&held).copied();
                    let Loaded { controls, data } = Loaded::of(self.api, register.next, held);
                    sampled.extend(controls);
                    sampled.push(data);
                    sampled.swap_remove(0);
                }
                Some(
                    OpKind::Output
                    | OpKind::Instance { .. }
                    | OpKind::MemoryRead(_)
                    | OpKind::MemoryWrite(_)
                    | OpKind::MemoryReadWrite(_),
                ) => {}
                _ => continue,
            }
            for value in sampled {
                let value = self.node(value);
                ends.push(End { value, product });
            }
        }
        let mut depends_on_products: Vec<bool> = Vec::with_capacity(self.nodes.len());
        for Node { function, inputs } in &self.nodes {
            let has_choice = match function {
                Function::Product(product) | Function::ProductRegister(product) => {
                    products[product.0].1.dsps > 0
                }
                _ => false,
            };
            let depends = has_choice || inputs.iter().any(|input| depends_on_products[input.0]);
            depends_on_products.push(depends);
        }
        Paths {
            delays: self.costs.delays(),
            nodes: self.nodes,
            depends_on_products,
            ends,
            products: products.iter().map(|(_, delays)| *delays).collect(),
        }
    }

    /// The node of `value`, after the nodes of all values that it depends on. A
    /// path that closes on itself is cut.
    fn node(&mut self, value: Value<'m>) -> NodeId {
        let mut open = HashSet::new();
        let mut stack = vec![value];
        while let Some(&next) = stack.last() {
            if self.ids.contains_key(&next) {
                stack.pop();
                continue;
            }
            let (function, inputs) = self.function(next);
            if open.insert(next) {
                let missing = inputs.iter().filter(|input| !self.ids.contains_key(input));
                stack.extend(missing.filter(|input| !open.contains(input)));
                continue;
            }
            stack.pop();
            let inputs = inputs.iter().filter_map(|input| self.ids.get(input));
            let node = Node {
                function,
                inputs: inputs.copied().collect(),
            };
            self.ids.insert(next, NodeId(self.nodes.len()));
            self.nodes.push(node);
        }
        self.ids[&value]
    }

    /// How a value follows from others, without the constants among them.
    fn function(&self, value: Value<'m>) -> (Function, Vec<Value<'m>>) {
        let api = self.api;
        let start = |time| (Function::Start(time), Vec::new());
        let Some(operation) = value.defining_operation(api) else {
            return start(Picoseconds(0));
        };
        let Some(kind) = OpKind::read(operation) else {
            return start(Picoseconds(0));
        };
        let delays = self.costs.delays();
        let mut variables = operation.operands();
        variables.retain(|operand| constant(api, *operand).is_none());
        let widest = variables.iter().map(|variable| bits(api, *variable)).max();
        let widest = widest.unwrap_or(0);
        let levels = |count: u64| Function::Block(delays.lut * count);
        let function = match kind {
            OpKind::Register(_) => {
                return match self.product_registers.get(&value) {
                    Some(product) => (Function::ProductRegister(*product), Vec::new()),
                    None => start(delays.register),
                }
            }
            OpKind::MemoryRead(MemoryRead { memory, .. })
            | OpKind::MemoryReadWrite(MemoryReadWrite { memory, .. }) => {
                let memory = memory.defining_operation(api).and_then(OpKind::read);
                let Some(OpKind::Memory(memory)) = memory else {
                    unreachable!("a verified port has a memory")
                };
                let delay = self.costs.memory(memory.depth, memory.width).delay.total();
                if memory.read_latency > 0 {
                    return start(delay);
                }
                Function::Block(delay)
            }
            OpKind::Constant(_)
            | OpKind::AggregateConstant(_)
            | OpKind::Instance { .. }
            | OpKind::Memory(_)
            | OpKind::ConstantClock(_) => return start(Picoseconds(0)),
            OpKind::Mul => Function::Product(self.products[&value]),
            OpKind::Add | OpKind::Sub => {
                let (terms, products) = self.terms(value).into_iter().unzip();
                let adder = self.costs.adder(bits(api, value)).delay;
                return (Function::Sum { products, adder }, terms);
            }
            _ if is_gate(&kind) => return (Function::Gates, self.gate_inputs(value)),
            OpKind::ICmp(Predicate::Eq | Predicate::Ne) => {
                levels(lut_levels(widest * variables.len() as u32))
            }
            OpKind::ICmp(_) if variables.len() < 2 => {
                Function::Block(self.costs.comparison_with_constant(widest).delay.total())
            }
            OpKind::ICmp(_) => Function::Block(self.costs.comparison(widest).delay.total()),
            OpKind::Extract { low_bit } => {
                let source = f64::from(operation.operands()[0].width(api));
                let highest_bit = low_bit + value.width(api);
                Function::Extract(f64::from(low_bit) / source..f64::from(highest_bit) / source)
            }
            OpKind::Parity => levels(lut_levels(widest)),
            OpKind::ArrayGet => {
                let index = operation.operands()[1].width(api);
                levels(u64::from(index).div_ceil(2))
            }
            OpKind::Shl | OpKind::ShrU | OpKind::ShrS if variables.len() > 1 => {
                let stages = bits(api, value).next_power_of_two().trailing_zeros();
                levels(u64::from(stages).div_ceil(2))
            }
            OpKind::DivU | OpKind::DivS | OpKind::ModU | OpKind::ModS => {
                let row = self.costs.adder(bits(api, value)).delay.total();
                Function::Block(row * u64::from(bits(api, value)))
            }
            _ => Function::Wires,
        };
        (function, variables)
    }

    /// The variables that a cone of gates reads.
    fn gate_inputs(&self, output: Value<'m>) -> Vec<Value<'m>> {
        let mut inputs = Vec::new();
        let mut seen = HashSet::from([output]);
        let mut pending = vec![output];
        while let Some(value) = pending.pop() {
            let source = value.defining_operation(self.api);
            match source.and_then(|source| Some((source, OpKind::read(source)?))) {
                Some((_, OpKind::Constant(_))) => {}
                Some((gate, kind)) if is_gate(&kind) => {
                    let operands = gate.operands().into_iter();
                    pending.extend(operands.filter(|operand| seen.insert(*operand)));
                }
                _ => inputs.push(value),
            }
        }
        inputs
    }

    /// The addends of a sum, with those of the partial sums that have no other use.
    fn terms(&self, sum: Value<'m>) -> Vec<(Value<'m>, Option<ProductId>)> {
        let mut terms = Vec::new();
        let mut pending = vec![sum];
        while let Some(sum) = pending.pop() {
            let adder = sum.defining_operation(self.api);
            for operand in adder.expect("an adder makes the sum").operands() {
                match self.addends.get(&operand) {
                    Some(Addend::PartialSum(partial)) => pending.push(*partial),
                    Some(Addend::Product(product)) => terms.push((operand, Some(*product))),
                    None => terms.push((operand, None)),
                }
            }
        }
        terms
    }
}

fn is_gate(kind: &OpKind<'_>) -> bool {
    use OpKind::{And, Mux, Or, TruthTable, Xor};
    matches!(kind, And | Or | Xor | Mux | TruthTable(_))
}
