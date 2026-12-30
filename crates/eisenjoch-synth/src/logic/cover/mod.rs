mod resubstitution;
mod rounds;

use std::ops::{BitAnd, BitXor};
use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::cut::{Cut, Signatures};
use super::{Gate, LeafId, Network, Node, NodeId, Origin};
use crate::target::{LutLibrary, Picoseconds};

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

impl Candidate {
    /// Orders candidates by their area and then by their connections. Neither is negative.
    fn area_bits(&self) -> u64 {
        u64::from(self.area.to_bits()) << 32 | u64::from(self.edges.to_bits())
    }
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
    /// Whether `one` comes before `other`. A cut always comes before the cuts that hold
    /// all of its leaves.
    fn prefers(self, one: &Candidate, other: &Candidate) -> bool {
        let area = one.area_bits().cmp(&other.area_bits());
        let time = one.arrival.cmp(&other.arrival);
        let order = match self {
            Self::Delay => time.then(area),
            Self::Flow | Self::ExactArea => area.then(time),
        };
        order.then(one.cut.size().cmp(&other.cut.size())).is_lt()
    }

    /// Whether each cut that holds the leaves of `part` comes after `other`.
    fn excludes(self, part: &Candidate, other: &Candidate) -> bool {
        match self {
            Self::Delay => part.arrival > other.arrival,
            Self::Flow => part.area > other.area,
            Self::ExactArea => false,
        }
    }
}

/// The LUTs of the present cover.
struct Luts<'l> {
    library: &'l LutLibrary,
    /// The best cut of each gate.
    cuts: Vec<Option<Cut>>,
    /// The LUTs and roots that read each node.
    readers: Vec<u32>,
    /// The nodes whose LUTs a claim or a release takes along.
    cone: Vec<NodeId>,
}

impl Luts<'_> {
    /// Adds a LUT with this cut to the cover, and what only it reads. Returns the area
    /// and the connections that this adds.
    fn claim(&mut self, cut: &Cut) -> (u32, usize) {
        self.cone.clear();
        let mut visited = 0;
        let mut next = Some(cut);
        let (mut area, mut edges) = (0, 0);
        while let Some(cut) = next {
            area += self.library.cost(cut.size()).area;
            edges += cut.size();
            for leaf in cut.leaves() {
                let readers = &mut self.readers[leaf.index()];
                *readers += 1;
                if *readers == 1 && self.cuts[leaf.index()].is_some() {
                    self.cone.push(*leaf);
                }
            }
            next = self
                .cone
                .get(visited)
                .and_then(|id| self.cuts[id.index()].as_ref());
            visited += 1;
        }
        (area, edges)
    }

    /// Takes a LUT with this cut out of the cover, and what only it reads.
    fn release(&mut self, cut: &Cut) {
        self.cone.clear();
        let mut visited = 0;
        let mut next = Some(cut);
        while let Some(cut) = next {
            for leaf in cut.leaves() {
                let readers = &mut self.readers[leaf.index()];
                *readers -= 1;
                if *readers == 0 && self.cuts[leaf.index()].is_some() {
                    self.cone.push(*leaf);
                }
            }
            next = self
                .cone
                .get(visited)
                .and_then(|id| self.cuts[id.index()].as_ref());
            visited += 1;
        }
    }

    /// The area and the connections that a claim of this cut would add.
    fn cost(&mut self, cut: &Cut) -> (u32, usize) {
        let cost = self.claim(cut);
        let cone = self.cone.iter();
        let taken = cone.filter_map(|id| self.cuts[id.index()].as_ref());
        for cut in taken.chain([cut]) {
            for leaf in cut.leaves() {
                self.readers[leaf.index()] -= 1;
            }
        }
        cost
    }
}

/// The function of a LUT that its gates may not show.
#[derive(Clone, Copy)]
struct Known {
    cut: Cut,
    table: TruthTable,
    /// Whether the leaves of the cut bound a cone of gates.
    is_bounded: bool,
}

struct Mapper<'l> {
    network: Arc<Network>,
    library: &'l LutLibrary,
    /// The candidates that each node offers to its readers, the best one first and the
    /// node itself last.
    offers: Vec<Vec<Candidate>>,
    luts: Luts<'l>,
    /// The nodes in an order where each LUT comes after those that it reads.
    order: Vec<NodeId>,
    /// The functions of LUTs that come from another cover or from a proof.
    tables: FxHashMap<NodeId, Known>,
    arrivals: Vec<Picoseconds>,
    required: Vec<Picoseconds>,
    /// The part of the area and of the connections of each cone that one reader takes.
    shares: Vec<(f32, f32)>,
    /// The number of readers that the area flow expects.
    expected_readers: Vec<f32>,
    is_used: Vec<bool>,
    /// The slowest path of the cover with the least delay.
    limit: Picoseconds,
}

impl<'l> Mapper<'l> {
    fn new(network: Arc<Network>, library: &'l LutLibrary) -> Self {
        let count = network.len();
        let mut mapper = Self {
            order: network.ids().collect(),
            network,
            library,
            offers: Vec::new(),
            luts: Luts {
                library,
                cuts: vec![None; count],
                readers: vec![0; count],
                cone: Vec::new(),
            },
            tables: FxHashMap::default(),
            arrivals: vec![Picoseconds(0); count],
            required: vec![NEVER; count],
            shares: vec![(0.0, 0.0); count],
            expected_readers: vec![0.0; count],
            is_used: vec![false; count],
            limit: Picoseconds(0),
        };
        mapper.count_gate_readers();
        mapper
    }

    fn count_gate_readers(&mut self) {
        let network = self.network.clone();
        for root in network.roots() {
            let index = root.literal.node().index();
            self.is_used[index] = true;
            self.expected_readers[index] += 1.0;
        }
        for id in network.ids().rev() {
            if !self.is_used[id.index()] {
                continue;
            }
            match network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    for path in network.paths(*leaf) {
                        self.is_used[path.source.index()] = true;
                    }
                }
                Node::Front { .. } | Node::Gate(_) => {
                    for input in network.sources(id) {
                        self.is_used[input.index()] = true;
                        self.expected_readers[input.index()] += 1.0;
                    }
                    for choice in network.choices(id) {
                        for input in choice.gate.inputs() {
                            self.is_used[input.index()] = true;
                        }
                    }
                }
            }
        }
    }

    fn cut(&self, id: NodeId) -> &Cut {
        let cut = self.luts.cuts[id.index()].as_ref();
        cut.expect("each gate that the roots need has a cut")
    }

    fn is_covered(&self, id: NodeId) -> bool {
        self.luts.readers[id.index()] > 0 && self.luts.cuts[id.index()].is_some()
    }

    /// The function of a LUT in terms of the leaves of its cut.
    fn table(&self, id: NodeId) -> TruthTable {
        let cut = self.cut(id);
        match self.tables.get(&id) {
            Some(known) if known.cut == *cut => known.table,
            _ => cone_function(&self.network, id, cut),
        }
    }

    fn run(&mut self, goal: Goal) {
        let network = self.network.clone();
        self.offers.resize(network.len(), Vec::new());
        let mut kept = Vec::with_capacity(CUTS_FOR_EACH_NODE + 1);
        for id in network.ids() {
            if !self.is_used[id.index()] {
                continue;
            }
            kept.clear();
            match network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    let arrivals = |source: NodeId| self.arrivals[source.index()];
                    self.arrivals[id.index()] = network.settling(*leaf, arrivals);
                }
                Node::Front { .. } | Node::Gate(_) => {
                    self.choose(id, goal, &mut kept);
                    let best = kept[0];
                    let readers = self.expected_readers[id.index()].max(1.0);
                    self.arrivals[id.index()] = best.arrival;
                    self.shares[id.index()] = (best.area / readers, best.edges / readers);
                    self.luts.cuts[id.index()] = Some(best.cut);
                }
            }
            if let Some(known) = self.tables.get(&id).filter(|known| !known.is_bounded) {
                kept.retain(|candidate| candidate.cut != known.cut);
            }
            kept.push(self.candidate(Cut::of(id), goal));
            self.offers[id.index()].clone_from(&kept);
        }
        if goal == Goal::Delay {
            self.limit = self.slowest();
        }
        self.cover();
    }

    fn run_exact_passes(&mut self) {
        for _ in 0..EXACT_PASSES {
            self.run(Goal::ExactArea);
        }
    }

    /// Finds the candidates of a node and claims the best one, if something reads the node.
    fn choose(&mut self, id: NodeId, goal: Goal, kept: &mut Vec<Candidate>) {
        let is_covered = self.luts.readers[id.index()] > 0;
        let previous = self.luts.cuts[id.index()];
        if let Some(previous) = previous {
            if goal == Goal::ExactArea && is_covered {
                self.luts.release(&previous);
            }
            kept.push(self.candidate(previous, goal));
        }
        let limit = match goal {
            Goal::Delay => NEVER,
            Goal::Flow | Goal::ExactArea => self.required[id.index()],
        };
        let network = self.network.clone();
        match *network.node(id) {
            Node::Constant | Node::Leaf(_) => {}
            Node::Front { source, max_inputs } => {
                self.narrow(source.node(), max_inputs, goal, limit, kept);
            }
            Node::Gate(gate) => self.join(gate, goal, limit, kept),
        }
        for choice in network.choices(id) {
            self.join(choice.gate, goal, limit, kept);
        }
        if goal == Goal::ExactArea && is_covered {
            self.luts.claim(&kept[0].cut);
        }
    }

    /// Finds the best candidate among the cuts of `source` with up to `max_inputs` leaves.
    fn narrow(
        &mut self,
        source: NodeId,
        max_inputs: usize,
        goal: Goal,
        limit: Picoseconds,
        kept: &mut Vec<Candidate>,
    ) {
        for place in 0..self.offers[source.index()].len() {
            let cut = self.offers[source.index()][place].cut;
            if cut.size() > max_inputs {
                continue;
            }
            let candidate = self.candidate(cut, goal);
            let is_better = |best: &Candidate| goal.prefers(&candidate, best);
            if candidate.arrival <= limit && kept.first().is_none_or(is_better) {
                kept.clear();
                kept.push(candidate);
            }
        }
    }

    /// Finds the candidates that the cuts of the inputs of a gate give.
    fn join(&mut self, gate: Gate, goal: Goal, limit: Picoseconds, kept: &mut Vec<Candidate>) {
        let [left, right] = gate
            .inputs()
            .map(|input| std::mem::take(&mut self.offers[input.index()]));
        let signatures = Signatures::of(right.iter().map(|other| &other.cut));
        for one in &left {
            for other in signatures.partners(&one.cut, self.library.max_inputs()) {
                let other = &right[other];
                let worst = kept.get(CUTS_FOR_EACH_NODE - 1);
                let is_hopeless = |part: &Candidate| {
                    let is_late = part.arrival > limit;
                    is_late || worst.is_some_and(|worst| goal.excludes(part, worst))
                };
                if is_hopeless(one) {
                    break;
                }
                if is_hopeless(other) {
                    continue;
                }
                let Some(cut) = one.cut.union(&other.cut, self.library.max_inputs()) else {
                    continue;
                };
                let candidate = self.candidate(cut, goal);
                if candidate.arrival > limit {
                    continue;
                }
                let place = kept.partition_point(|old| !goal.prefers(&candidate, old));
                if place == CUTS_FOR_EACH_NODE {
                    continue;
                }
                let (better, worse) = kept.split_at(place);
                if better.iter().any(|old| old.cut.is_within(&cut)) {
                    continue;
                }
                if worse.iter().any(|old| cut.is_within(&old.cut)) {
                    kept.retain(|old| !cut.is_within(&old.cut));
                }
                kept.insert(place, candidate);
                kept.truncate(CUTS_FOR_EACH_NODE);
            }
        }
        for (input, offers) in gate.inputs().into_iter().zip([left, right]) {
            self.offers[input.index()] = offers;
        }
    }

    fn arrival(&self, cut: &Cut) -> Picoseconds {
        let mut arrivals = [Picoseconds(0); MAX_INPUTS];
        let arrivals = &mut arrivals[..cut.size()];
        for (arrival, leaf) in arrivals.iter_mut().zip(cut.leaves()) {
            *arrival = self.arrivals[leaf.index()];
        }
        arrivals.sort_unstable();
        self.library.cost(cut.size()).settling(arrivals)
    }

    fn candidate(&mut self, cut: Cut, goal: Goal) -> Candidate {
        let (area, edges) = match goal {
            Goal::Delay | Goal::Flow => {
                let shares = cut.leaves().iter().map(|leaf| self.shares[leaf.index()]);
                let area = self.library.cost(cut.size()).area;
                shares.fold((area as f32, cut.size() as f32), |sum, share| {
                    (sum.0 + share.0, sum.1 + share.1)
                })
            }
            Goal::ExactArea => {
                let (area, edges) = self.luts.cost(&cut);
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

    /// Takes the best cut of each node that the roots need, and derives when each
    /// node has to settle.
    fn cover(&mut self) {
        let network = self.network.clone();
        self.luts.readers.fill(0);
        self.required.fill(NEVER);
        for root in network.roots() {
            let index = root.literal.node().index();
            self.luts.readers[index] += 1;
            self.required[index] = self.required[index].min(root.end.required(self.limit));
        }
        for id in self.order.iter().rev().copied() {
            let required = self.required[id.index()];
            if required == NEVER {
                continue;
            }
            match network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    for path in network.paths(*leaf) {
                        let source = &mut self.required[path.source.index()];
                        *source = (*source).min(required.saturating_sub(path.delay));
                    }
                }
                Node::Front { .. } | Node::Gate(_) if self.luts.readers[id.index()] == 0 => {}
                Node::Front { .. } | Node::Gate(_) => {
                    let cut = *self.cut(id);
                    let mut leaves = cut.leaves().to_vec();
                    leaves.sort_by_key(|leaf| self.arrivals[leaf.index()]);
                    for (leaf, delay) in leaves.iter().zip(&self.library.cost(cut.size()).delays) {
                        self.luts.readers[leaf.index()] += 1;
                        let source = &mut self.required[leaf.index()];
                        *source = (*source).min(required.saturating_sub(*delay));
                    }
                }
            }
        }
        for (expected, readers) in self.expected_readers.iter_mut().zip(&self.luts.readers) {
            *expected = (*expected + 2.0 * *readers as f32) / 3.0;
        }
    }

    fn settled(&self) -> impl Iterator<Item = Picoseconds> + '_ {
        let roots = self.network.roots().iter();
        roots.map(|root| root.end.of_path(self.arrivals[root.literal.node().index()]))
    }

    fn slowest(&self) -> Picoseconds {
        self.settled().max().unwrap_or_default()
    }
}

/// The inputs of a LUT are the bits of the index into its table, the first one
/// being the least significant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TruthTable([u64; Self::WORDS]);

impl TruthTable {
    const WORDS: usize = 1 << (MAX_INPUTS - 6);
    const FALSE: Self = Self([0; Self::WORDS]);
    /// The functions that give the value of one input.
    const INPUTS: [Self; MAX_INPUTS] = {
        let mut inputs = [Self::FALSE; MAX_INPUTS];
        let mut place = 0;
        while place < MAX_INPUTS * Self::WORDS * 64 {
            let (input, index) = (place / (Self::WORDS * 64), place % (Self::WORDS * 64));
            inputs[input].0[index / 64] |= ((index >> input & 1) as u64) << (index % 64);
            place += 1;
        }
        inputs
    };

    /// The function that a table gives for its first inputs.
    fn of_inputs(table: [u64; Self::WORDS], inputs: usize) -> Self {
        Self(table).of_functions(&Self::INPUTS[..inputs])
    }

    /// The function that gives the value of one input.
    fn input(input: usize) -> Self {
        Self::INPUTS[input]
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
        match input.checked_sub(6) {
            None => {
                let low = !Self::INPUTS[input].0[0];
                let differs = |word: &u64| (word ^ word >> (1 << input)) & low != 0;
                self.0.iter().any(differs)
            }
            Some(input) => (0..Self::WORDS).any(|word| self.0[word] != self.0[word ^ 1 << input]),
        }
    }

    /// The function where each input takes the value of a function in `inputs`. It does
    /// not depend on further inputs.
    fn of_functions(self, inputs: &[Self]) -> Self {
        let outputs = 0..1 << inputs.len();
        let mut functions: Vec<_> = outputs
            .map(|index| Self::FALSE.inverted_if(self.output(index)))
            .collect();
        for input in inputs {
            for index in 0..functions.len() / 2 {
                let [low, high] = [functions[2 * index], functions[2 * index + 1]];
                functions[index] = Self(std::array::from_fn(|word| {
                    let input = input.0[word];
                    high.0[word] & input | low.0[word] & !input
                }));
            }
            functions.truncate(functions.len() / 2);
        }
        functions[0]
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
    /// When each root settles, with the setup time behind it.
    pub(crate) settled: Vec<Picoseconds>,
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
    pub(super) fn rank(self) -> (u128, Picoseconds) {
        (self.product(), self.delay)
    }

    pub(super) fn product(self) -> u128 {
        u128::from(self.delay.0) * u128::from(self.area)
    }
}

/// A cover that shares area between readers by estimate.
pub(super) struct Draft<'l>(Mapper<'l>);

impl<'l> Draft<'l> {
    /// The draft has the least delay that the structure of the network allows. Paths with
    /// slack give it up for area.
    pub(super) fn of(network: Arc<Network>, library: &'l LutLibrary) -> Self {
        let mut mapper = Mapper::new(network, library);
        mapper.run(Goal::Delay);
        for _ in 0..FLOW_PASSES {
            mapper.run(Goal::Flow);
        }
        mapper.offers = Vec::new();
        Self(mapper)
    }

    pub(super) fn cost(&self) -> Cost {
        let ids = self.0.network.ids();
        let covered = ids.filter(|id| self.0.luts.readers[id.index()] > 0);
        let cuts = covered.filter_map(|id| self.0.luts.cuts[id.index()]);
        Cost {
            delay: self.0.slowest(),
            area: cuts.map(|cut| self.0.library.cost(cut.size()).area).sum(),
        }
    }

    /// Gives up more area, now that each node knows the LUTs that read it.
    pub(super) fn finished(&mut self) -> Cover {
        self.0.run_exact_passes();
        Simplifier::default().cover(&self.0)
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
    ids: FxHashMap<(Vec<Signal>, TruthTable), LutId>,
    /// The value of each node that the cover has.
    values: Vec<Option<Value>>,
    /// The LUTs in front of pins that the device adds.
    added_fronts: u32,
}

impl Simplifier {
    fn cover(mut self, mapper: &Mapper<'_>) -> Cover {
        let network = &*mapper.network;
        self.values = vec![None; network.len()];
        for id in mapper.order.iter().copied() {
            let value = match network.node(id) {
                Node::Constant => Some(Value::Constant(false)),
                Node::Leaf(leaf) => Some(Value::Signal(Phase {
                    base: Signal::Leaf(*leaf),
                    inverted: false,
                })),
                Node::Front { .. } | Node::Gate(_) if mapper.luts.readers[id.index()] == 0 => None,
                node @ (Node::Front { .. } | Node::Gate(_)) => {
                    let (cut, table) = (mapper.cut(id), mapper.table(id));
                    let is_front = matches!(node, Node::Front { .. });
                    Some(self.lut(network.origin(id), cut.leaves(), table, is_front))
                }
            };
            self.values[id.index()] = value;
        }
        let roots = network.roots().iter();
        let roots: Vec<_> = roots
            .map(|root| {
                let value = self.value(root.literal.node());
                value.inverted_if(root.literal.is_inverted())
            })
            .collect();
        let added_area = self.added_fronts * mapper.library.cost(1).area;
        let (mut luts, roots) = self.with_phases(network, &roots);
        sort_inputs(&mut luts, mapper);
        let areas = luts
            .iter()
            .map(|lut| mapper.library.cost(lut.inputs.len()).area);
        let cost = Cost {
            delay: mapper.slowest(),
            area: areas.sum::<u32>() + added_area,
        };
        Cover {
            luts,
            roots,
            settled: mapper.settled().collect(),
            cost,
        }
    }

    fn value(&self, id: NodeId) -> Value {
        let value = self.values[id.index()];
        value.expect("the cover has each node that a LUT or a root reads")
    }

    /// The LUT in front of a pin is no copy of another one, but the device adds it where the
    /// cover has a wire.
    fn lut(
        &mut self,
        origin: Origin,
        leaves: &[NodeId],
        table: TruthTable,
        is_front: bool,
    ) -> Value {
        let values: Vec<_> = leaves.iter().map(|leaf| self.value(*leaf)).collect();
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
            [base] => {
                self.added_fronts += u32::from(is_front);
                return Value::Signal(Phase { base, inverted });
            }
            _ => {}
        }
        let table = table.inverted_if(inverted);
        let next = LutId(self.luts.len());
        let id = match is_front {
            true => next,
            false => *self.ids.entry((inputs.clone(), table)).or_insert(next),
        };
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
        let mut inverters = FxHashMap::default();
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

/// Whether each path from an input of the logic to `root` passes a leaf of `cut`.
fn is_bounded(network: &Network, root: NodeId, cut: &Cut) -> bool {
    Cone::of(network, cut).function(root).is_some()
}

/// The function of `root` in terms of the leaves of `cut`.
fn cone_function(network: &Network, root: NodeId, cut: &Cut) -> TruthTable {
    let function = Cone::of(network, cut).function(root);
    function.expect("the leaves of a cut bound its cone")
}

/// The gates between the leaves of a cut and a node.
struct Cone<'n> {
    network: &'n Network,
    first_leaf: NodeId,
    /// The functions of the nodes, or `None` where a path passes no leaf.
    functions: Vec<(NodeId, Option<TruthTable>)>,
}

impl<'n> Cone<'n> {
    fn of(network: &'n Network, cut: &Cut) -> Self {
        let leaves = cut.leaves().iter().copied();
        Self {
            network,
            first_leaf: cut.leaves()[0],
            functions: leaves.zip(TruthTable::INPUTS.map(Some)).collect(),
        }
    }

    /// Takes the first gate of each node whose inputs the leaves bound.
    fn function(&mut self, id: NodeId) -> Option<TruthTable> {
        if let Some((_, known)) = self.functions.iter().find(|(node, _)| *node == id) {
            return *known;
        }
        if let Node::Front { source, .. } = *self.network.node(id) {
            let function = self.function(source.node())?;
            return Some(function.inverted_if(source.is_inverted()));
        }
        let gate = self.network.gate(id).filter(|_| id > self.first_leaf);
        let function = gate.and_then(|gate| {
            let choices = self.network.choices(id).iter();
            let choices = choices.map(|choice| (choice.gate, choice.inverted));
            let mut gates = [(gate, false)].into_iter().chain(choices);
            gates.find_map(|(gate, inverted)| {
                let [left, right] = gate.inputs();
                let one = self.function(left)?;
                let other = self.function(right)?;
                let function = match gate {
                    Gate::And([left, right]) => {
                        let one = one.inverted_if(left.is_inverted());
                        one.joined(other.inverted_if(right.is_inverted()), BitAnd::bitand)
                    }
                    Gate::Xor(_) => one.joined(other, BitXor::bitxor),
                };
                Some(function.inverted_if(inverted))
            })
        });
        self.functions.push((id, function));
        function
    }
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
