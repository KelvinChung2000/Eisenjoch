use std::collections::HashMap;
use std::ops::{BitAnd, BitXor};

use super::cut::Cut;
use super::{Gate, LeafId, Network, Node, NodeId, Origin};
use crate::target::{LutCost, LutLibrary, Picoseconds};

const MAX_INPUTS: usize = LutLibrary::MAX_INPUTS;
/// The cuts that a node offers to its readers.
const CUTS_FOR_EACH_NODE: usize = 16;
const FLOW_PASSES: usize = 2;
const EXACT_PASSES: usize = 3;
const NEVER: Picoseconds = Picoseconds(u64::MAX);

/// A cut with what it costs.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    cut: Cut,
    arrival: Picoseconds,
    area: f32,
    /// The connections, counted like the area.
    edges: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Goal {
    Delay,
    /// The area of the cone, where readers share the area of a node.
    Flow,
    /// The area of the LUTs that only this node needs.
    ExactArea,
}

impl Goal {
    fn prefers(self, one: &Candidate, other: &Candidate) -> bool {
        let area = one
            .area
            .total_cmp(&other.area)
            .then(one.edges.total_cmp(&other.edges));
        let time = one.arrival.cmp(&other.arrival);
        let order = match self {
            Self::Delay => time.then(area),
            Self::Flow | Self::ExactArea => area.then(time),
        };
        order.then(one.cut.size().cmp(&other.cut.size())).is_lt()
    }
}

struct Mapper<'n> {
    network: &'n Network,
    library: &'n LutLibrary,
    /// The candidates of each gate, the best one first.
    candidates: Vec<Vec<Candidate>>,
    arrivals: Vec<Picoseconds>,
    required: Vec<Picoseconds>,
    /// The LUTs and roots that read each node in the present cover.
    readers: Vec<u32>,
    /// The number of readers that the area flow expects.
    expected_readers: Vec<f32>,
    is_used: Vec<bool>,
    /// The slowest path of the cover with the least delay.
    limit: Picoseconds,
}

impl<'n> Mapper<'n> {
    fn new(network: &'n Network, library: &'n LutLibrary) -> Self {
        let count = network.len();
        let mut mapper = Self {
            network,
            library,
            candidates: vec![Vec::new(); count],
            arrivals: vec![Picoseconds(0); count],
            required: vec![NEVER; count],
            readers: vec![0; count],
            expected_readers: vec![0.0; count],
            is_used: vec![false; count],
            limit: Picoseconds(0),
        };
        mapper.count_gate_readers();
        mapper
    }

    fn count_gate_readers(&mut self) {
        for root in self.network.roots() {
            let index = root.literal.node().index();
            self.is_used[index] = true;
            self.expected_readers[index] += 1.0;
        }
        for id in self.network.ids().rev() {
            if !self.is_used[id.index()] {
                continue;
            }
            match self.network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    for path in self.network.paths(*leaf) {
                        self.is_used[path.source.index()] = true;
                    }
                }
                Node::Gate(gate) => {
                    for input in gate.inputs() {
                        self.is_used[input.index()] = true;
                        self.expected_readers[input.index()] += 1.0;
                    }
                }
            }
        }
    }

    fn lut(&self, cut: &Cut) -> &'n LutCost {
        self.library.cost(cut.leaves().len())
    }

    fn cut(&self, id: NodeId) -> &Cut {
        &self.candidates[id.index()][0].cut
    }

    fn run(&mut self, goal: Goal) {
        for id in self.network.ids() {
            if !self.is_used[id.index()] {
                continue;
            }
            match self.network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    let arrivals = |source: NodeId| self.arrivals[source.index()];
                    self.arrivals[id.index()] = self.network.settling(*leaf, arrivals);
                }
                Node::Gate(gate) => self.choose(id, *gate, goal),
            }
        }
        if goal == Goal::Delay {
            self.limit = self.slowest();
        }
        self.cover();
    }

    fn choose(&mut self, id: NodeId, gate: Gate, goal: Goal) {
        let is_covered = self.readers[id.index()] > 0;
        let previous = std::mem::take(&mut self.candidates[id.index()]);
        if goal == Goal::ExactArea && is_covered {
            self.release(&previous[0].cut);
        }
        let mut kept: Vec<Candidate> = Vec::with_capacity(CUTS_FOR_EACH_NODE + 1);
        let limit = match goal {
            Goal::Delay => NEVER,
            Goal::Flow | Goal::ExactArea => self.required[id.index()],
        };
        if let Some(best) = previous.first() {
            kept.push(self.candidate(best.cut, goal));
        }
        let [left, right] = gate.inputs().map(|input| self.offered(input));
        for one in &left {
            for other in &right {
                let Some(cut) = one.union(other, self.library.max_inputs()) else {
                    continue;
                };
                if kept.iter().any(|old| old.cut.is_within(&cut)) || self.arrival(&cut) > limit {
                    continue;
                }
                let candidate = self.candidate(cut, goal);
                kept.retain(|old| !cut.is_within(&old.cut));
                let place = kept
                    .iter()
                    .position(|old| goal.prefers(&candidate, old))
                    .unwrap_or(kept.len());
                if place < CUTS_FOR_EACH_NODE {
                    kept.insert(place, candidate);
                    kept.truncate(CUTS_FOR_EACH_NODE);
                }
            }
        }
        if goal == Goal::ExactArea && is_covered {
            self.claim(&kept[0].cut);
        }
        self.arrivals[id.index()] = kept[0].arrival;
        self.candidates[id.index()] = kept;
    }

    fn offered(&self, id: NodeId) -> Vec<Cut> {
        let candidates = self.candidates[id.index()].iter();
        candidates
            .map(|candidate| candidate.cut)
            .chain([Cut::of(id)])
            .collect()
    }

    fn arrival(&self, cut: &Cut) -> Picoseconds {
        let mut arrivals = [Picoseconds(0); MAX_INPUTS];
        let arrivals = &mut arrivals[..cut.leaves().len()];
        for (arrival, leaf) in arrivals.iter_mut().zip(cut.leaves()) {
            *arrival = self.arrivals[leaf.index()];
        }
        arrivals.sort_unstable();
        self.lut(cut).settling(arrivals)
    }

    fn candidate(&mut self, cut: Cut, goal: Goal) -> Candidate {
        let (area, edges) = match goal {
            Goal::Delay | Goal::Flow => {
                let shares = cut.leaves().iter().map(|leaf| {
                    let readers = self.expected_readers[leaf.index()].max(1.0);
                    self.candidates[leaf.index()]
                        .first()
                        .map_or((0.0, 0.0), |best| {
                            (best.area / readers, best.edges / readers)
                        })
                });
                shares.fold(
                    (self.lut(&cut).area as f32, f32::from(cut.size())),
                    |sum, share| (sum.0 + share.0, sum.1 + share.1),
                )
            }
            Goal::ExactArea => {
                let (area, edges) = self.claim(&cut);
                self.release(&cut);
                (area as f32, edges as f32)
            }
        };
        Candidate {
            cut,
            arrival: self.arrival(&cut),
            area,
            edges,
        }
    }

    /// Adds a LUT with this cut to the cover. Returns the area and the
    /// connections that this adds.
    fn claim(&mut self, cut: &Cut) -> (u32, u32) {
        let mut pending = vec![*cut];
        let (mut area, mut edges) = (0, 0);
        while let Some(cut) = pending.pop() {
            area += self.lut(&cut).area;
            edges += u32::from(cut.size());
            for leaf in cut.leaves() {
                self.readers[leaf.index()] += 1;
                if self.readers[leaf.index()] == 1 {
                    pending.extend(self.candidates[leaf.index()].first().map(|best| best.cut));
                }
            }
        }
        (area, edges)
    }

    /// Takes a LUT with this cut out of the cover, and what only it reads.
    fn release(&mut self, cut: &Cut) {
        let mut pending = vec![*cut];
        while let Some(cut) = pending.pop() {
            for leaf in cut.leaves() {
                self.readers[leaf.index()] -= 1;
                if self.readers[leaf.index()] == 0 {
                    pending.extend(self.candidates[leaf.index()].first().map(|best| best.cut));
                }
            }
        }
    }

    /// Takes the best cut of each node that the roots need, and derives when each
    /// node has to settle.
    fn cover(&mut self) {
        self.readers.fill(0);
        self.required.fill(NEVER);
        for root in self.network.roots() {
            let index = root.literal.node().index();
            self.readers[index] += 1;
            self.required[index] = self.required[index].min(root.end.required(self.limit));
        }
        for id in self.network.ids().rev() {
            let required = self.required[id.index()];
            if required == NEVER {
                continue;
            }
            match self.network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    for path in self.network.paths(*leaf) {
                        let source = &mut self.required[path.source.index()];
                        *source = (*source).min(required.saturating_sub(path.delay));
                    }
                }
                Node::Gate(_) if self.readers[id.index()] == 0 => {}
                Node::Gate(_) => {
                    let cut = *self.cut(id);
                    let mut leaves = cut.leaves().to_vec();
                    leaves.sort_by_key(|leaf| self.arrivals[leaf.index()]);
                    for (leaf, delay) in leaves.iter().zip(&self.lut(&cut).delays) {
                        self.readers[leaf.index()] += 1;
                        let source = &mut self.required[leaf.index()];
                        *source = (*source).min(required.saturating_sub(*delay));
                    }
                }
            }
        }
        for (expected, readers) in self.expected_readers.iter_mut().zip(&self.readers) {
            *expected = (*expected + 2.0 * *readers as f32) / 3.0;
        }
    }

    fn slowest(&self) -> Picoseconds {
        let roots = self.network.roots().iter();
        roots
            .map(|root| root.end.of_path(self.arrivals[root.literal.node().index()]))
            .max()
            .unwrap_or_default()
    }
}

/// The inputs of a LUT are the bits of the index into its table, the first one
/// being the least significant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TruthTable([u64; TruthTable::WORDS]);

impl TruthTable {
    const WORDS: usize = 1 << (MAX_INPUTS - 6);
    const FALSE: Self = Self([0; Self::WORDS]);

    fn from_outputs(output: impl Fn(usize) -> bool) -> Self {
        let mut table = Self::FALSE;
        for index in 0..1 << MAX_INPUTS {
            table.0[index / 64] |= u64::from(output(index)) << (index % 64);
        }
        table
    }

    /// The function that gives the value of one input.
    fn input(input: usize) -> Self {
        Self::from_outputs(|index| index >> input & 1 == 1)
    }

    fn inverted_if(self, inverted: bool) -> Self {
        let mask = if inverted { u64::MAX } else { 0 };
        Self(self.0.map(|word| word ^ mask))
    }

    fn joined(self, other: Self, join: impl Fn(u64, u64) -> u64) -> Self {
        Self(std::array::from_fn(|word| {
            join(self.0[word], other.0[word])
        }))
    }

    fn depends_on(self, input: usize) -> bool {
        (0..1 << MAX_INPUTS).any(|index| self.output(index) != self.output(index ^ 1 << input))
    }

    /// The function where each input takes the value of a function in `inputs`.
    fn of_functions(self, inputs: &[Self]) -> Self {
        Self::from_outputs(|index| {
            let inputs = inputs.iter().enumerate();
            self.output(inputs.fold(0, |inner, (input, function)| {
                inner | usize::from(function.output(index)) << input
            }))
        })
    }

    pub(crate) fn output(self, index: usize) -> bool {
        self.0[index / 64] >> (index % 64) & 1 == 1
    }
}

/// What drives an input of a LUT or a root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Signal {
    Leaf(LeafId),
    Lut(LutId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Driver {
    Constant(bool),
    Signal(Signal),
}

/// The index of a LUT in its cover. Each LUT comes after the LUTs that it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LutId(usize);

impl LutId {
    pub(crate) fn index(self) -> usize {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lut {
    pub(crate) origin: Origin,
    /// The one that settles first comes first.
    pub(crate) inputs: Vec<Signal>,
    pub(crate) table: TruthTable,
}

/// LUTs that compute the roots of a network from its leaves.
#[derive(Clone, Debug)]
pub(crate) struct Cover {
    pub(crate) luts: Vec<Lut>,
    /// The drivers of the roots, in the order of the network.
    pub(crate) roots: Vec<Driver>,
    pub(crate) cost: Cost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cost {
    pub(crate) delay: Picoseconds,
    pub(crate) area: u32,
}

impl Cost {
    /// Orders costs by the product of area and delay, where each LUT is worth the same
    /// part of the delay in small and in large logic, and then by the delay.
    pub(super) fn rank(self) -> (u64, Picoseconds) {
        (self.delay.0 * u64::from(self.area), self.delay)
    }
}

impl Cover {
    /// The cover has the least delay that the structure of the network allows.
    /// Paths with slack give it up for area.
    pub(crate) fn of(network: &Network, library: &LutLibrary) -> Self {
        let mut mapper = Mapper::new(network, library);
        mapper.run(Goal::Delay);
        for _ in 0..FLOW_PASSES {
            mapper.run(Goal::Flow);
        }
        for _ in 0..EXACT_PASSES {
            mapper.run(Goal::ExactArea);
        }
        Simplifier::default().cover(&mapper)
    }
}

/// A signal of the simplified cover or its complement.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Phase<T> {
    base: T,
    inverted: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    Constant(bool),
    Signal(Phase<Signal>),
}

impl Value {
    fn inverted_if(self, inverted: bool) -> Self {
        match self {
            Self::Constant(value) => Self::Constant(value != inverted),
            Self::Signal(phase) => Self::Signal(Phase {
                inverted: phase.inverted != inverted,
                ..phase
            }),
        }
    }
}

/// Removes the inputs that a table does not depend on, and then the LUTs that are
/// constants, wires, inverters or copies of another LUT.
#[derive(Default)]
struct Simplifier {
    luts: Vec<Lut>,
    ids: HashMap<(Vec<Signal>, TruthTable), LutId>,
    values: HashMap<NodeId, Value>,
}

impl Simplifier {
    fn cover(mut self, mapper: &Mapper<'_>) -> Cover {
        let network = mapper.network;
        for id in network.ids() {
            let value = match network.node(id) {
                Node::Constant => Value::Constant(false),
                Node::Leaf(leaf) => Value::Signal(Phase {
                    base: Signal::Leaf(*leaf),
                    inverted: false,
                }),
                Node::Gate(_) if mapper.readers[id.index()] == 0 => continue,
                Node::Gate(_) => {
                    let cut = mapper.cut(id);
                    let table = cone_function(network, id, cut);
                    self.lut(network.origin(id), cut.leaves(), table)
                }
            };
            self.values.insert(id, value);
        }
        let roots = network.roots().iter();
        let roots: Vec<_> = roots
            .map(|root| {
                let value = self.values[&root.literal.node()];
                value.inverted_if(root.literal.is_inverted())
            })
            .collect();
        let (mut luts, roots) = self.with_phases(network, &roots);
        sort_inputs(&mut luts, mapper);
        let areas = luts
            .iter()
            .map(|lut| mapper.library.cost(lut.inputs.len()).area);
        let cost = Cost {
            delay: mapper.slowest(),
            area: areas.sum(),
        };
        Cover { luts, roots, cost }
    }

    fn lut(&mut self, origin: Origin, leaves: &[NodeId], table: TruthTable) -> Value {
        let values: Vec<_> = leaves.iter().map(|leaf| self.values[leaf]).collect();
        let mut inputs: Vec<_> = values
            .iter()
            .filter_map(|value| match value {
                Value::Constant(_) => None,
                Value::Signal(phase) => Some(phase.base),
            })
            .collect();
        inputs.sort_unstable();
        inputs.dedup();
        let functions = values.iter().map(|value| match value {
            Value::Constant(value) => TruthTable::FALSE.inverted_if(*value),
            Value::Signal(phase) => {
                let place = inputs.binary_search(&phase.base);
                let place = place.expect("the inputs hold the base of each value");
                TruthTable::input(place).inverted_if(phase.inverted)
            }
        });
        let table = table.of_functions(&functions.collect::<Vec<_>>());
        let needed = (0..inputs.len()).filter(|input| table.depends_on(*input));
        let needed: Vec<_> = needed.collect();
        let mut projections = [TruthTable::FALSE; MAX_INPUTS];
        for (place, input) in needed.iter().enumerate() {
            projections[*input] = TruthTable::input(place);
        }
        let table = table.of_functions(&projections[..inputs.len()]);
        let inputs: Vec<_> = needed.iter().map(|input| inputs[*input]).collect();
        let inverted = table.output(0);
        match inputs[..] {
            [] => return Value::Constant(inverted),
            [base] => return Value::Signal(Phase { base, inverted }),
            _ => {}
        }
        let table = table.inverted_if(inverted);
        let next = LutId(self.luts.len());
        let id = *self.ids.entry((inputs.clone(), table)).or_insert(next);
        if id == next {
            self.luts.push(Lut {
                origin,
                inputs,
                table,
            });
        }
        Value::Signal(Phase {
            base: Signal::Lut(id),
            inverted,
        })
    }

    /// Every table gives zero for zeros so far. Turns the LUTs that the roots read
    /// into the phase that they read, and copies those that they read in both.
    fn with_phases(self, network: &Network, roots: &[Value]) -> (Vec<Lut>, Vec<Driver>) {
        let is_read = self.readers(roots);
        let mut wanted = vec![[false; 2]; self.luts.len()];
        for root in roots {
            if let Value::Signal(Phase {
                base: Signal::Lut(id),
                inverted,
            }) = root
            {
                wanted[id.0][usize::from(*inverted)] = true;
            }
        }
        let mut luts: Vec<Lut> = Vec::new();
        let mut signals: Vec<[Option<Signal>; 2]> = Vec::new();
        for ((lut, wanted), is_read) in self.luts.into_iter().zip(&wanted).zip(&is_read) {
            let mut signal = [None; 2];
            if *is_read {
                let mut flips = [false; MAX_INPUTS];
                let inputs = lut.inputs.iter().zip(&mut flips).map(|(input, flip)| {
                    let Signal::Lut(id) = input else {
                        return *input;
                    };
                    let [plain, inverted] = signals[id.0];
                    *flip = plain.is_none();
                    plain
                        .or(inverted)
                        .expect("a LUT that another one reads exists")
                });
                let inputs: Vec<_> = inputs.collect();
                let functions = flips[..inputs.len()].iter().enumerate();
                let functions =
                    functions.map(|(input, flip)| TruthTable::input(input).inverted_if(*flip));
                let functions: Vec<_> = functions.collect();
                let table = lut.table.of_functions(&functions);
                for inverted in [false, true] {
                    if wanted[usize::from(inverted)] || (!inverted && !wanted[1]) {
                        signal[usize::from(inverted)] = Some(Signal::Lut(LutId(luts.len())));
                        luts.push(Lut {
                            origin: lut.origin,
                            inputs: inputs.clone(),
                            table: table.inverted_if(inverted),
                        });
                    }
                }
            }
            signals.push(signal);
        }
        let mut inverters = HashMap::new();
        let roots = roots.iter().map(|root| match *root {
            Value::Constant(value) => Driver::Constant(value),
            Value::Signal(Phase {
                base: Signal::Lut(id),
                inverted,
            }) => {
                let signal = signals[id.0][usize::from(inverted)];
                Driver::Signal(signal.expect("the cover has each phase that a root reads"))
            }
            Value::Signal(Phase {
                base: Signal::Leaf(leaf),
                inverted: true,
            }) => {
                let inverter = *inverters.entry(leaf).or_insert_with(|| {
                    luts.push(Lut {
                        origin: network.leaf_origin(leaf),
                        inputs: vec![Signal::Leaf(leaf)],
                        table: TruthTable::input(0).inverted_if(true),
                    });
                    LutId(luts.len() - 1)
                });
                Driver::Signal(Signal::Lut(inverter))
            }
            Value::Signal(Phase { base, .. }) => Driver::Signal(base),
        });
        let roots = roots.collect();
        (luts, roots)
    }

    fn readers(&self, roots: &[Value]) -> Vec<bool> {
        let mut is_read = vec![false; self.luts.len()];
        let read = roots.iter().filter_map(|root| match root {
            Value::Signal(phase) => Some(phase.base),
            Value::Constant(_) => None,
        });
        let mut pending: Vec<_> = read.collect();
        while let Some(signal) = pending.pop() {
            if let Signal::Lut(id) = signal {
                if !std::mem::replace(&mut is_read[id.0], true) {
                    pending.extend(&self.luts[id.0].inputs);
                }
            }
        }
        is_read
    }
}

/// The function of `root` in terms of the leaves of `cut`.
fn cone_function(network: &Network, root: NodeId, cut: &Cut) -> TruthTable {
    let leaves = cut.leaves().iter().copied();
    let inputs = (0..MAX_INPUTS).map(TruthTable::input);
    let mut functions: HashMap<NodeId, TruthTable> = leaves.zip(inputs).collect();
    let mut pending = vec![root];
    while let Some(id) = pending.last().copied() {
        if functions.contains_key(&id) {
            pending.pop();
            continue;
        }
        let gate = network
            .gate(id)
            .expect("the leaves of a cut bound its cone");
        let [left, right] = gate.inputs();
        let (Some(one), Some(other)) = (functions.get(&left), functions.get(&right)) else {
            pending.extend([left, right]);
            continue;
        };
        let function = match gate {
            Gate::And([left, right]) => {
                let one = one.inverted_if(left.is_inverted());
                one.joined(other.inverted_if(right.is_inverted()), BitAnd::bitand)
            }
            Gate::Xor(_) => one.joined(*other, BitXor::bitxor),
        };
        functions.insert(id, function);
    }
    functions[&root]
}

/// Many devices have pins of different speed, so the order tells which input is late.
fn sort_inputs(luts: &mut [Lut], mapper: &Mapper<'_>) {
    let mut arrivals: Vec<Picoseconds> = Vec::with_capacity(luts.len());
    for lut in luts {
        let arrival = |signal: Signal| match signal {
            Signal::Leaf(leaf) => mapper.arrivals[mapper.network.leaf_node(leaf).index()],
            Signal::Lut(id) => arrivals[id.0],
        };
        let mut order: Vec<_> = lut.inputs.iter().copied().zip(0..).collect();
        order.sort_by_key(|(input, _)| arrival(*input));
        let settled: Vec<_> = order.iter().map(|(input, _)| arrival(*input)).collect();
        arrivals.push(mapper.library.cost(order.len()).settling(&settled));
        let mut functions = vec![TruthTable::FALSE; order.len()];
        for (place, (_, old)) in order.iter().enumerate() {
            functions[*old] = TruthTable::input(place);
        }
        lut.table = lut.table.of_functions(&functions);
        lut.inputs = order.into_iter().map(|(input, _)| input).collect();
    }
}
