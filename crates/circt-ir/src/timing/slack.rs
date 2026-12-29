use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::iter;

use super::arrival::{Accumulator, Arrival, Place, ProductDelays, Terms};
use super::boundary::CellOutputs;
use super::graph::{multiplications, Function, Graph, Node, NodeId, Signal};
use super::paths::Paths;
use crate::accumulation::held_product;
use crate::ffi::Api;
use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::product::{Factor, Product};
use crate::target::{Dsp, Picoseconds, TargetCosts};
use crate::view::{HwModule, OpKind, Predicate};
use crate::word::Word;

/// The mean error of the estimates against mapped delay, as a part of the delay.
const MODEL_ERROR: f64 = 1.0 / 6.0;

/// The timing of a module that rewrites change. The limit for the paths that they
/// delay is the slowest path at the start, less the model error. A module where a
/// path closes on itself has no slack.
pub(crate) struct Slack<'c, 'm> {
    graph: Graph<'c, 'm>,
    /// The products that use DSPs.
    in_dsps: Vec<bool>,
    signals: Vec<Signal>,
    readers: Vec<Vec<NodeId>>,
    /// The number of nodes in front of each node, on the longest way.
    depths: Vec<u32>,
    limit: Picoseconds,
}

/// A term of a sum that a rewrite would make.
#[derive(Clone, Copy)]
pub(crate) struct Addend {
    arrival: Arrival,
    place: Place,
}

impl Addend {
    pub(crate) fn word(arrival: Arrival) -> Self {
        Self {
            arrival,
            place: Place::Word,
        }
    }

    pub(crate) fn carry(arrival: Arrival) -> Self {
        Self {
            arrival,
            place: Place::Carry,
        }
    }
}

impl<'c, 'm> Slack<'c, 'm> {
    pub(crate) fn of(costs: &'c dyn TargetCosts, module: HwModule<'m>) -> Self {
        Self::with_cells(costs, module, CellOutputs::new())
    }

    pub(crate) fn with_cells(
        costs: &'c dyn TargetCosts,
        module: HwModule<'m>,
        cell_outputs: CellOutputs<'m>,
    ) -> Self {
        let products = multiplications(module).map(|operation| operand_delays(costs, operation));
        let mut graph = Graph::of(costs, module, cell_outputs, products);
        for operation in module.operation().body() {
            for value in operation.results() {
                graph.node(value);
            }
        }
        let paths = Paths::through(graph);
        let in_dsps = paths.fastest_choice();
        let signals = paths.signals(&in_dsps);
        let slowest = paths.slowest(&in_dsps).overall();
        let limit = slowest.scaled(1.0 - MODEL_ERROR);
        let graph = paths.graph;
        let mut slack = Self {
            graph,
            in_dsps,
            signals,
            readers: Vec::new(),
            depths: Vec::new(),
            limit,
        };
        for index in 0..slack.graph.nodes.len() {
            slack.connect(NodeId(index));
        }
        slack
    }

    pub(crate) fn arrival(&self, value: Value<'m>) -> Arrival {
        match constant(self.graph.api, value) {
            Some(_) => Arrival::default(),
            None => self.signals[self.id(value).0].arrival,
        }
    }

    fn id(&self, value: Value<'m>) -> NodeId {
        let id = self.graph.known(value);
        id.expect("the timing has a node for each value of the module")
    }

    pub(crate) fn gates(&self, inputs: &[Arrival]) -> Arrival {
        self.graph.delays.gates(inputs.iter().copied())
    }

    /// The arrival of a bit that depends on all bits of `word`.
    pub(crate) fn all_bits(&self, word: Arrival) -> Arrival {
        self.graph.delays.block([word].into_iter(), Picoseconds(0))
    }

    pub(crate) fn addend(&self, value: Value<'m>) -> Addend {
        Addend {
            arrival: self.arrival(value),
            place: self.graph.place(value, &self.in_dsps),
        }
    }

    pub(crate) fn sum(&self, width: u32, addends: &[Addend]) -> Arrival {
        let delays = &self.graph.delays;
        let terms = addends
            .iter()
            .map(|addend| delays.term(addend.arrival, addend.place));
        let terms = terms.fold(Terms::default(), Terms::beside);
        delays.sum(terms, self.graph.costs.adder(width).delay)
    }

    /// The sum of `addends` and `products` if cells of the kind `dsp` add the products one
    /// after the other. Each product comes with the number of cells that compute its parts.
    pub(crate) fn cascaded(
        &self,
        dsp: &Dsp,
        width: u32,
        addends: &[Value<'m>],
        products: &[(Value<'m>, usize)],
    ) -> Arrival {
        let delays = &self.graph.delays;
        let accumulator = Accumulator::of(dsp).expect("the cells add up the products");
        let settled = |arrival| delays.settled([arrival].into_iter()).total();
        let words: Vec<_> = addends
            .iter()
            .map(|addend| Addend::word(self.arrival(*addend)))
            .collect();
        let mut sum = (!words.is_empty()).then(|| settled(self.sum(width, &words)));
        let links = iter::once(accumulator.addend).chain(iter::repeat(accumulator.cascade));
        for ((product, dsps), link) in products.iter().zip(links) {
            let parts = accumulator.cascade * (*dsps as u64 - 1);
            let before = sum.map(|sum| sum + link + parts);
            let product = settled(self.arrival(*product));
            sum = Some(before.unwrap_or_default().max(product));
        }
        Arrival::of_all_bits(sum.unwrap_or_default())
    }

    /// The product of `product` as a term, in its faster form.
    pub(crate) fn product(&self, product: &Product, inputs: &[Arrival]) -> Addend {
        self.fastest_product(ProductDelays::of(self.graph.costs, product), inputs)
    }

    /// The product of `words`, which are not empty.
    pub(crate) fn product_of(&self, words: &[Word<'m>]) -> Addend {
        if let [word] = words {
            return Addend::word(self.arrival(word.value));
        }
        let inputs: Vec<_> = words.iter().map(|word| self.arrival(word.value)).collect();
        let words = words.iter().copied();
        let product = product_delays(self.graph.costs, self.graph.api, words);
        self.fastest_product(product, &inputs)
    }

    fn fastest_product(&self, product: ProductDelays, inputs: &[Arrival]) -> Addend {
        let delays = &self.graph.delays;
        let in_dsps = product.is_faster_in_dsps();
        let cell = product.in_dsps.filter(|_| in_dsps);
        let cell = cell.and_then(|in_dsps| in_dsps.only_cell);
        let dsp = cell.map(|cell| &self.graph.costs.dsps()[cell.0]);
        let accumulator = dsp.and_then(Accumulator::of);
        Addend {
            arrival: delays.product(inputs.iter().copied(), product, in_dsps),
            place: accumulator.map_or(Place::Word, Place::Dsp),
        }
    }

    pub(crate) fn comparison_with_constant(
        &self,
        input: Arrival,
        predicate: Predicate,
        width: u32,
    ) -> Arrival {
        let delay = self.graph.comparison(predicate, width, 1);
        self.graph.delays.block([input].into_iter(), delay)
    }

    pub(crate) fn shift(&self, inputs: &[Arrival], width: u32) -> Arrival {
        let inputs = inputs.iter().copied();
        self.graph.delays.block(inputs, self.graph.shift(width))
    }

    /// Whether the results of the ops may arrive at these times instead. The slowest
    /// path that changes may then not get slower, or has to stay within the limit.
    pub(crate) fn allows(&self, replaced: &[(Operation<'m>, Arrival)]) -> bool {
        let (replaced, changed) = self.replaced(replaced);
        if self.graph.has_cycle {
            return replaced.iter().all(|(id, signal)| {
                let arrival = self.signals[id.0].arrival;
                !signal.arrival.is_later_than(arrival)
            });
        }
        let ends = changed
            .iter()
            .filter(|(id, _)| self.graph.nodes[id.0].is_end());
        let arrivals = ends.map(|(id, after)| (self.signals[id.0], *after));
        let (before, after): (Vec<_>, Vec<_>) = arrivals
            .map(|(before, after)| (self.graph.settled(before), self.graph.settled(after)))
            .unzip();
        after.into_iter().max() <= before.into_iter().chain([self.limit]).max()
    }

    /// The new signals of the ops, and all signals that change with them.
    fn replaced(
        &self,
        replaced: &[(Operation<'m>, Arrival)],
    ) -> (HashMap<NodeId, Signal>, HashMap<NodeId, Signal>) {
        let delays = &self.graph.delays;
        let replaced = replaced.iter().map(|(operation, arrival)| {
            let signal = Signal {
                arrival: *arrival,
                terms: delays.term(*arrival, Place::Word),
            };
            (self.id(operation.results()[0]), signal)
        });
        let replaced: HashMap<_, _> = replaced.collect();
        let readers = replaced.keys().flat_map(|id| &self.readers[id.0]);
        let changed = self.propagate(readers.copied().collect(), &replaced);
        (replaced, changed)
    }

    /// The number of values in front of `value`, on the longest way.
    pub(crate) fn values_before(&self, value: Value<'m>) -> u32 {
        self.depths[self.id(value).0]
    }

    /// Makes the results of the ops arrive later if [`Self::allows`] it, and tells whether it
    /// does. A later change in front of the ops makes this one void.
    pub(crate) fn delay(&mut self, operations: &[Operation<'m>], delay: Picoseconds) -> bool {
        let later = operations.iter().map(|operation| {
            let arrival = self.arrival(operation.results()[0]);
            (*operation, arrival.later_by(delay))
        });
        let later: Vec<_> = later.collect();
        let is_allowed = self.allows(&later);
        if is_allowed {
            let (_, changed) = self.replaced(&later);
            for (id, signal) in changed {
                self.signals[id.0] = signal;
            }
        }
        is_allowed
    }

    /// Takes in a rewrite that made the ops `made`, drivers first, and gave `values`
    /// to the readers of the ops that it replaced.
    pub(crate) fn follow(&mut self, made: &[Operation<'m>], values: &[Value<'m>]) {
        if self.graph.has_cycle {
            *self = Self::of(self.graph.costs, self.graph.module);
            return;
        }
        for operation in made {
            if OpKind::read(*operation) == Some(OpKind::Mul) {
                let product = operand_delays(self.graph.costs, *operation);
                self.graph.add_product(*operation, product);
                let is_faster = product.is_faster_in_dsps();
                self.in_dsps.push(is_faster);
            }
            let constants = operation.operands().into_iter();
            let constants = constants.filter(|value| constant(operation.api, *value).is_some());
            for value in operation.results().into_iter().chain(constants) {
                self.graph.forget(value);
            }
        }
        let first_new = self.graph.nodes.len();
        for value in made.iter().flat_map(|operation| operation.results()) {
            self.graph.node(value);
        }
        let mut stale = Vec::new();
        for operation in self.affected(made, values) {
            for value in operation.results() {
                let id = self.id(value);
                if id.0 < first_new {
                    self.derive_again(id, value);
                    stale.push(id);
                }
            }
            for end in self.graph.add_ends(operation) {
                self.disconnect(end);
                self.graph.nodes[end.0].function = Function::Start(Picoseconds(0));
            }
        }
        for index in first_new..self.graph.nodes.len() {
            self.connect(NodeId(index));
            stale.push(NodeId(index));
        }
        for id in &stale {
            self.depths[id.0] = self.depth(*id);
        }
        for (id, signal) in self.propagate(stale, &HashMap::new()) {
            self.signals[id.0] = signal;
        }
    }

    /// The ops whose place in the timing the rewrite can change. Those are the ones
    /// behind the wires and muxes from the new values, and from the products and the
    /// sums that the new ops read.
    fn affected(&self, made: &[Operation<'m>], values: &[Value<'m>]) -> Vec<Operation<'m>> {
        let api = self.graph.api;
        let passes_on = |kind: &OpKind<'_>| {
            matches!(
                kind,
                OpKind::Mux | OpKind::Concat | OpKind::Extract { .. } | OpKind::Replicate
            )
        };
        let mut pending = values.to_vec();
        let mut visited = HashSet::new();
        let mut inputs: Vec<_> = made.iter().flat_map(|made| made.operands()).collect();
        while let Some(input) = inputs.pop() {
            let source = input.defining_operation(api);
            let source = source.filter(|_| visited.insert(input));
            match source.and_then(|source| Some((source, OpKind::read(source)?))) {
                Some((source, kind)) if passes_on(&kind) => inputs.extend(source.operands()),
                Some((_, OpKind::Add | OpKind::Sub | OpKind::Mul)) => pending.push(input),
                Some((source, OpKind::Register(_))) if held_product(source).is_some() => {
                    pending.push(input);
                }
                _ => {}
            }
        }
        let mut affected = Vec::new();
        let mut visited: HashSet<_> = pending.iter().copied().collect();
        let mut entered = HashSet::new();
        while let Some(value) = pending.pop() {
            for reader in value.users(api) {
                if entered.insert(reader.raw) {
                    affected.push(reader);
                    if OpKind::read(reader).is_some_and(|kind| passes_on(&kind)) {
                        let results = reader.results().into_iter();
                        pending.extend(results.filter(|result| visited.insert(*result)));
                    }
                }
            }
        }
        affected
    }

    fn derive_again(&mut self, id: NodeId, value: Value<'m>) {
        self.disconnect(id);
        let (function, inputs) = self.graph.function(value);
        for input in &inputs {
            if constant(self.graph.api, *input).is_some() {
                self.graph.forget(*input);
            }
        }
        let inputs = inputs.iter().map(|input| self.graph.node(*input)).collect();
        self.graph.nodes[id.0] = Node { function, inputs };
        self.connect(id);
    }

    fn connect(&mut self, id: NodeId) {
        let count = self.graph.nodes.len();
        self.signals.resize(count, Signal::default());
        self.readers.resize(count, Vec::new());
        self.depths.resize(count, 0);
        for input in &self.graph.nodes[id.0].inputs {
            self.readers[input.0].push(id);
        }
        self.depths[id.0] = self.depth(id);
    }

    fn disconnect(&mut self, id: NodeId) {
        for input in std::mem::take(&mut self.graph.nodes[id.0].inputs) {
            self.readers[input.0].retain(|reader| *reader != id);
        }
    }

    fn depth(&self, id: NodeId) -> u32 {
        let inputs = self.graph.nodes[id.0].inputs.iter();
        let deepest = inputs.map(|input| self.depths[input.0] + 1).max();
        deepest.unwrap_or(0)
    }

    /// The signals that change if those of `starts` are computed again and `fixed`
    /// ones have a given signal.
    fn propagate(
        &self,
        starts: Vec<NodeId>,
        fixed: &HashMap<NodeId, Signal>,
    ) -> HashMap<NodeId, Signal> {
        let entry = |id: NodeId| Reverse((self.depths[id.0], id));
        let mut pending: BinaryHeap<_> = starts.into_iter().map(entry).collect();
        let mut changed = fixed.clone();
        while let Some(next) = pending.pop() {
            while pending.peek() == Some(&next) {
                pending.pop();
            }
            let Reverse((_, id)) = next;
            if fixed.contains_key(&id) {
                continue;
            }
            let current = |id: NodeId| changed.get(&id).copied().unwrap_or(self.signals[id.0]);
            let node = &self.graph.nodes[id.0];
            let signal = self.graph.signal(node, &self.in_dsps, current);
            if signal != current(id) {
                changed.insert(id, signal);
                pending.extend(self.readers[id.0].iter().copied().map(entry));
            }
        }
        changed
    }
}

/// The delays of a product of `words`, one multiplication after the other. A
/// product with the constant zero has none.
fn product_delays<'m>(
    costs: &dyn TargetCosts,
    api: &'static Api,
    words: impl IntoIterator<Item = Word<'m>>,
) -> ProductDelays {
    let words = words.into_iter();
    let (constants, mut words): (Vec<_>, Vec<_>) =
        words.partition(|word| word.constant(api).is_some());
    words.extend(constants);
    let mut partial = words[0].extent(api);
    let mut total: Option<ProductDelays> = None;
    for word in &words[1..] {
        let Some(factor) = Factor::of(api, *word) else {
            return ProductDelays::default();
        };
        let product = Product::new(partial, factor, word.width());
        let next = ProductDelays::of(costs, &product);
        total = Some(total.map_or(next, |total| total.before(next)));
        partial = product.extent();
    }
    total.unwrap_or_default()
}

pub(super) fn operand_delays(
    costs: &dyn TargetCosts,
    multiplication: Operation<'_>,
) -> ProductDelays {
    let api = multiplication.api;
    let operands = multiplication.operands().into_iter();
    product_delays(costs, api, operands.map(|value| Word::whole(api, value)))
}
