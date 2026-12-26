use super::arrival::ProductDelays;
use super::boundary::CellOutputs;
use super::graph::{Function, Graph, NodeId, Signal};
use crate::target::{Picoseconds, TargetCosts};
use crate::view::HwModule;

/// The paths of a module for any choice of the multiplications that use DSPs.
/// Technology mapping adds up all terms of a sum in one chain, and each product in
/// a DSP takes one adder of that chain into the DSP.
pub(crate) struct Paths<'c, 'm> {
    pub(super) graph: Graph<'c, 'm>,
    /// The nodes behind a product that has a choice, each after its inputs.
    dependent: Vec<NodeId>,
    /// The place of each node in `dependent`.
    places: Vec<Option<usize>>,
    /// The signals of the other nodes.
    fixed: Vec<Signal>,
    elsewhere: Picoseconds,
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

    pub(crate) fn overall(self) -> Picoseconds {
        self.through_products.max(self.elsewhere)
    }
}

impl<'c, 'm> Paths<'c, 'm> {
    /// Takes the delays of each multiplication in the order of the module.
    pub(crate) fn of(
        costs: &'c dyn TargetCosts,
        module: HwModule<'m>,
        cell_outputs: CellOutputs<'m>,
        products: impl IntoIterator<Item = ProductDelays>,
    ) -> Self {
        Self::through(Graph::of(costs, module, cell_outputs, products))
    }

    pub(super) fn through(graph: Graph<'c, 'm>) -> Self {
        let mut dependent = Vec::new();
        let mut places: Vec<Option<usize>> = Vec::with_capacity(graph.nodes.len());
        let mut fixed: Vec<Signal> = Vec::with_capacity(graph.nodes.len());
        let mut elsewhere = Picoseconds(0);
        let in_luts = vec![false; graph.products.len()];
        for (index, node) in graph.nodes.iter().enumerate() {
            let has_choice = match &node.function {
                Function::Product(product) | Function::ProductRegister(product) => {
                    graph.products[product.0].in_dsps.is_some()
                }
                _ => false,
            };
            let mut sources = node.sources().iter();
            if has_choice || sources.any(|input| places[input.0].is_some()) {
                places.push(Some(dependent.len()));
                dependent.push(NodeId(index));
                fixed.push(Signal::default());
                continue;
            }
            places.push(None);
            let signal = graph.signal(node, &in_luts, |input| fixed[input.0]);
            if node.is_end() {
                elsewhere = elsewhere.max(graph.settled(signal));
            }
            fixed.push(signal);
        }
        Self {
            graph,
            dependent,
            places,
            fixed,
            elsewhere,
        }
    }

    /// The slowest paths, where the products with `in_dsps` set use DSPs.
    pub(crate) fn slowest(&self, in_dsps: &[bool]) -> Slowest {
        let signals = self.dependent_signals(in_dsps);
        let ends = self.dependent.iter().zip(&signals);
        let ends = ends.filter(|(id, _)| self.graph.nodes[id.0].is_end());
        let latest = ends.map(|(_, signal)| self.graph.settled(*signal)).max();
        Slowest {
            through_products: latest.unwrap_or_default(),
            elsewhere: self.elsewhere,
        }
    }

    /// The slowest path through each product that has a choice.
    pub(crate) fn through_each_product(&self, in_dsps: &[bool]) -> Vec<Picoseconds> {
        let signals = self.dependent_signals(in_dsps);
        let settled = |id: NodeId| self.graph.settled(self.signal(&signals, id));
        let mut slowest: Vec<Option<Picoseconds>> = vec![None; signals.len()];
        let mut products = vec![Picoseconds(0); self.graph.products.len()];
        for (place, id) in self.dependent.iter().enumerate().rev() {
            let node = &self.graph.nodes[id.0];
            let path = match node.is_end() {
                true => Some(settled(*id)),
                false => slowest[place],
            };
            let Some(path) = path else {
                continue;
            };
            if let Function::Product(product) | Function::ProductRegister(product) = node.function {
                products[product.0] = products[product.0].max(path);
            }
            let inputs = node.sources();
            let latest = inputs.iter().map(|input| settled(*input)).max();
            for input in inputs {
                let Some(place) = self.places[input.0] else {
                    continue;
                };
                let slack = latest.unwrap_or_default().saturating_sub(settled(*input));
                slowest[place] = slowest[place].max(Some(path.saturating_sub(slack)));
            }
        }
        products
    }

    /// For each product, whether its slowest path is faster in DSPs, if all products
    /// had that form.
    pub(crate) fn faster_in_dsps(&self) -> Vec<bool> {
        let products = &self.graph.products;
        let through = |in_dsps| self.through_each_product(&vec![in_dsps; products.len()]);
        let delays = through(false).into_iter().zip(through(true));
        delays
            .zip(products)
            .map(|((in_luts, in_dsps), product)| product.in_dsps.is_some() && in_dsps < in_luts)
            .collect()
    }

    /// The products that a pass which looks for the fastest design puts in DSPs.
    pub(super) fn fastest_choice(&self) -> Vec<bool> {
        let products = self.graph.products.iter();
        let alone = products.map(|product| self.graph.delays.is_faster_in_dsps(*product));
        let choices = [self.faster_in_dsps(), alone.collect()];
        let fastest = choices
            .into_iter()
            .min_by_key(|in_dsps| self.slowest(in_dsps).overall());
        fastest.expect("there are two choices")
    }

    pub(super) fn signals(&self, in_dsps: &[bool]) -> Vec<Signal> {
        let dependent = self.dependent_signals(in_dsps);
        let ids = (0..self.fixed.len()).map(NodeId);
        ids.map(|id| self.signal(&dependent, id)).collect()
    }

    fn dependent_signals(&self, in_dsps: &[bool]) -> Vec<Signal> {
        let mut signals = Vec::with_capacity(self.dependent.len());
        for id in &self.dependent {
            let node = &self.graph.nodes[id.0];
            let signal = self
                .graph
                .signal(node, in_dsps, |input| self.signal(&signals, input));
            signals.push(signal);
        }
        signals
    }

    fn signal(&self, dependent: &[Signal], id: NodeId) -> Signal {
        self.places[id.0].map_or(self.fixed[id.0], |place| dependent[place])
    }
}
