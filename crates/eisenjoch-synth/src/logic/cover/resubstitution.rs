use std::sync::Arc;

use rustc_hash::FxHashSet;

use super::{Known, Mapper, TruthTable, MAX_INPUTS};
use crate::logic::cut::Cut;
use crate::logic::prover::{Prover, Resubstitute};
use crate::logic::responses::{Outputs, Patterns, Responses};
use crate::logic::{Network, Node, NodeId};

/// The signals behind a LUT that can replace one of its inputs.
const WINDOW: usize = 300;
/// The LUTs that can do so too, for each reader of a signal in the window.
const READERS: usize = 30;
/// The proofs for each input of a LUT. Later ones rarely succeed.
const PROOFS: usize = 2;

/// Replaces the inputs of LUTs by signals that the cover already has, where this frees
/// LUTs and no path gets too long. The function of each node stays as it is.
pub(super) struct Resubstitution<'m, 'l> {
    mapper: &'m mut Mapper<'l>,
    network: Arc<Network>,
    responses: Responses,
    prover: Prover,
    /// The LUTs that read each node, with some that did so before.
    readers: Vec<Vec<NodeId>>,
    /// The place of each node in the order of the mapper.
    places: Vec<usize>,
}

/// The area and the connections that a LUT adds to the cover.
type Price = (u32, usize);

impl<'m, 'l> Resubstitution<'m, 'l> {
    pub(super) fn of(mapper: &'m mut Mapper<'l>, patterns: Patterns) -> Self {
        let network = mapper.network.clone();
        let arrivals = &mapper.arrivals;
        mapper.order.sort_by_key(|id| arrivals[id.index()]);
        let mut places = vec![0; network.len()];
        for (place, id) in mapper.order.iter().enumerate() {
            places[id.index()] = place;
        }
        let mut readers = vec![Vec::new(); network.len()];
        let gates = network.ids().filter(|id| network.gate(*id).is_some());
        for id in gates.filter(|id| mapper.is_covered(*id)) {
            for leaf in mapper.cut(id).leaves() {
                readers[leaf.index()].push(id);
            }
        }
        Self {
            responses: Responses::of(&network, patterns),
            mapper,
            network,
            prover: Prover::default(),
            readers,
            places,
        }
    }

    /// Goes from the earliest signals to the latest, so that the times of all signals that
    /// a LUT can read are final. Returns the patterns with what the proofs added.
    pub(super) fn run(mut self) -> Patterns {
        let network = self.network.clone();
        for id in self.mapper.order.clone() {
            if !self.mapper.is_used[id.index()] {
                continue;
            }
            match network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    let arrivals = |source: NodeId| self.mapper.arrivals[source.index()];
                    self.mapper.arrivals[id.index()] = network.settling(*leaf, arrivals);
                }
                Node::Front { .. } => {
                    let arrival = self.mapper.arrival(self.mapper.cut(id));
                    self.mapper.arrivals[id.index()] = arrival;
                }
                Node::Gate(_) => {
                    while self.mapper.is_covered(id) && self.improves(id) {}
                    let cut = *self.mapper.cut(id);
                    self.mapper.arrivals[id.index()] = self.mapper.arrival(&cut);
                }
            }
        }
        self.mapper.cover();
        self.responses.into_patterns(&network)
    }

    fn improves(&mut self, id: NodeId) -> bool {
        let cut = *self.mapper.cut(id);
        if cut.size() < 2 {
            return false;
        }
        let price = self.price(&cut, &cut);
        let mut window = None;
        for (input, leaf) in cut.leaves().iter().enumerate() {
            let others = cut.without(input);
            let relation = self.responses.relation(id, others.leaves());
            if let Some(outputs) = relation.function() {
                if self.is_replaced(id, &others, outputs) {
                    return true;
                }
                continue;
            }
            if self.mapper.luts.readers[leaf.index()] > 1 || self.price(&cut, &others) >= price {
                continue;
            }
            let window = window.get_or_insert_with(|| self.window(id, &cut));
            let mut candidates = Vec::new();
            for divisor in window.iter() {
                if !self.responses.settles(*divisor, &relation) {
                    continue;
                }
                let new = others.union(&Cut::of(*divisor), MAX_INPUTS);
                let new = new.expect("the new input takes the place of an old one");
                let arrival = self.mapper.arrival(&new);
                let new_price = self.price(&cut, &new);
                if arrival <= self.mapper.required[id.index()] && new_price < price {
                    candidates.push((new_price, arrival, *divisor, new));
                }
            }
            candidates.sort_by_key(|(price, arrival, divisor, _)| (*price, *arrival, *divisor));
            for (_, _, _, new) in candidates.iter().take(PROOFS) {
                let relation = self.responses.relation(id, new.leaves());
                let outputs = relation.function();
                if outputs.is_some_and(|outputs| self.is_replaced(id, new, outputs)) {
                    return true;
                }
            }
        }
        false
    }

    /// What the cover pays for a LUT with the cut `new` in the place of the one with `old`.
    fn price(&mut self, old: &Cut, new: &Cut) -> Price {
        let luts = &mut self.mapper.luts;
        luts.release(old);
        let price = luts.cost(new);
        luts.claim(old);
        price
    }

    /// The signals that the LUTs near `id` read or make, without those that depend on `id`
    /// and those that it reads.
    fn window(&self, id: NodeId, cut: &Cut) -> Vec<NodeId> {
        let mut window = cut.leaves().to_vec();
        let mut known: FxHashSet<_> = window.iter().copied().chain([id]).collect();
        let mut place = 0;
        while let Some(next) = window.get(place).copied() {
            place += 1;
            if !self.mapper.is_covered(next) {
                continue;
            }
            for leaf in self.mapper.cut(next).leaves() {
                if window.len() < WINDOW && known.insert(*leaf) {
                    window.push(*leaf);
                }
            }
        }
        for place in 0..window.len() {
            let readers = self.readers[window[place].index()].iter().take(READERS);
            let readers = readers.filter(|reader| {
                let comes_first = self.places[reader.index()] < self.places[id.index()];
                comes_first && self.mapper.is_covered(**reader)
            });
            window.extend(readers.filter(|reader| known.insert(**reader)));
        }
        window.split_off(cut.size())
    }

    /// Gives the LUT of `id` the inputs `new`, if they determine its function.
    fn is_replaced(&mut self, id: NodeId, new: &Cut, outputs: Outputs) -> bool {
        let inputs = new.leaves();
        match self.prover.resubstitute(&self.network, id, inputs, outputs) {
            Resubstitute::Function(table) => {
                let old = *self.mapper.cut(id);
                self.mapper.luts.release(&old);
                self.mapper.luts.claim(new);
                self.mapper.luts.cuts[id.index()] = Some(*new);
                let known = Known {
                    cut: *new,
                    table: TruthTable::of_inputs(table, inputs.len()),
                    is_bounded: false,
                };
                self.mapper.tables.insert(id, known);
                for leaf in inputs.iter().filter(|leaf| !old.leaves().contains(leaf)) {
                    self.readers[leaf.index()].push(id);
                }
                true
            }
            Resubstitute::Different(counterexample) => {
                self.responses.note(counterexample);
                self.responses.learn(&self.network);
                false
            }
            Resubstitute::Unknown => false,
        }
    }
}
