use std::sync::Arc;

use super::resubstitution::Resubstitution;
use super::{is_bounded, Cover, Draft, Goal, Known, Mapper, Simplifier, TruthTable};
use crate::logic::choices::{Trace, Variant};
use crate::logic::cut::Cut;
use crate::logic::recipe::Cookbook;
use crate::logic::responses::Patterns;
use crate::logic::resynthesis::{self, Resynthesis};
use crate::logic::{Literal, Network, Node, NodeId};

/// A round that gains less than one part in this many of the product of area and delay is
/// the last one.
const LEAST_GAIN: u128 = 100;

/// A LUT for a node of a network.
struct Seed {
    node: NodeId,
    cut: Cut,
    table: TruthTable,
}

impl Seed {
    /// The LUT in the network that the trace leads to, if that has all of its nodes.
    fn moved(&self, trace: &Trace) -> Option<Self> {
        let leaves = self.cut.leaves().iter();
        let leaves = leaves.map(|leaf| trace.follow(leaf.literal()));
        let leaves: Vec<_> = leaves.collect::<Option<_>>()?;
        let mut nodes: Vec<_> = leaves.iter().map(|literal| literal.node()).collect();
        nodes.retain(|node| *node != Literal::FALSE.node());
        nodes.sort_unstable();
        nodes.dedup();
        let functions = leaves.iter().map(|literal| {
            let place = nodes.iter().position(|node| *node == literal.node());
            let function = place.map_or(TruthTable::FALSE, TruthTable::input);
            function.inverted_if(literal.is_inverted())
        });
        let table = self.table.of_functions(&functions.collect::<Vec<_>>());
        let output = trace.follow(self.node.literal())?;
        Some(Self {
            node: output.node(),
            cut: Cut::with_leaves(&nodes),
            table: table.inverted_if(output.is_inverted()),
        })
    }
}

impl Draft<'_> {
    /// Turns the LUTs into gates and covers these again, for as long as this pays. Each round
    /// starts with the last LUTs, so no path gets longer than the slowest one.
    pub(in crate::logic) fn refined(mut self) -> Cover {
        let mut cookbook = Cookbook::default();
        let mut patterns = Resubstitution::of(&mut self.0, Patterns::default()).run();
        let mut best = Simplifier::default().cover(&self.0);
        loop {
            self = self.next_round(&mut cookbook);
            patterns = Resubstitution::of(&mut self.0, patterns).run();
            let cover = Simplifier::default().cover(&self.0);
            let (old, new) = (best.cost.product(), cover.cost.product());
            if cover.cost.rank() < best.cost.rank() {
                best = cover;
            }
            if new * LEAST_GAIN >= old * (LEAST_GAIN - 1) {
                return best;
            }
        }
    }

    fn next_round(&self, cookbook: &mut Cookbook) -> Self {
        let (gates, trace) = self.gates(cookbook);
        let mut variants: Vec<Variant> = Vec::new();
        for goal in [resynthesis::Goal::Gates, resynthesis::Goal::SlowestPaths] {
            let last = variants.last();
            let network = last.map_or(&gates, |last| &last.network);
            let next = Resynthesis::of(network).variant(cookbook, goal);
            variants.push(match last {
                Some(last) => next.after(&last.trace),
                None => next,
            });
        }
        let (network, choices_trace) = gates.with_choices(&variants);
        let trace = trace.then(&choices_trace);
        let ids = self.0.network.ids().filter(|id| self.0.is_covered(*id));
        let seeds = ids.filter_map(|id| {
            let seed = Seed {
                node: id,
                cut: *self.0.cut(id),
                table: self.0.table(id),
            };
            seed.moved(&trace)
        });
        let mut mapper = Mapper::new(Arc::new(network), self.0.library);
        mapper.start_with(seeds);
        mapper.run(Goal::Delay);
        mapper.run(Goal::Flow);
        mapper.run_exact_passes();
        Self(mapper)
    }

    /// The gates that make the LUTs. A leaf without readers loses its paths.
    fn gates(&self, cookbook: &mut Cookbook) -> (Network, Trace) {
        let Self(mapper) = self;
        let network = &*mapper.network;
        let sources = |id: &NodeId, leaf| match mapper.is_used[id.index()] {
            true => network.paths(leaf),
            false => &[],
        };
        let mut is_needed = vec![false; network.len()];
        let roots = network.roots().iter().map(|root| root.literal.node());
        for id in roots.chain(network.leaves.iter().map(|leaf| leaf.node)) {
            is_needed[id.index()] = true;
        }
        for id in mapper.order.iter().rev() {
            if !is_needed[id.index()] {
                continue;
            }
            match network.node(*id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    for path in sources(id, *leaf) {
                        is_needed[path.source.index()] = true;
                    }
                }
                Node::Front { .. } | Node::Gate(_) => {
                    for leaf in mapper.cut(*id).leaves() {
                        is_needed[leaf.index()] = true;
                    }
                }
            }
        }
        let mut result = network.without_nodes();
        let mut trace = Trace::none(network.len());
        for id in mapper.order.iter().filter(|id| is_needed[id.index()]) {
            let follow = |id: &NodeId| {
                let literal = trace.follow(id.literal());
                literal.expect("each node comes after those that it reads")
            };
            result.set_origin(network.origin(*id));
            let literal = match network.node(*id) {
                Node::Constant => Literal::FALSE,
                Node::Leaf(leaf) => {
                    let sources = sources(id, *leaf).iter();
                    let sources: Vec<_> = sources.map(|path| follow(&path.source)).collect();
                    result.copy_leaf(network, *leaf, &sources)
                }
                node @ (Node::Front { .. } | Node::Gate(_)) => {
                    let inputs: Vec<_> = mapper.cut(*id).leaves().iter().map(follow).collect();
                    let TruthTable(words) = mapper.table(*id);
                    let output = cookbook.gates(&mut result, &words, &inputs);
                    match node {
                        Node::Front { max_inputs, .. } => result.front(output, *max_inputs),
                        _ => output,
                    }
                }
            };
            trace.insert(*id, literal);
        }
        for root in network.roots() {
            let literal = trace.follow(root.literal);
            result.add_root(literal.expect("each root is needed"), root.end);
        }
        (result, trace)
    }
}

impl Mapper<'_> {
    /// Takes these LUTs as the present cover. A node without one gets a LUT for its gate.
    fn start_with(&mut self, seeds: impl IntoIterator<Item = Seed>) {
        let network = self.network.clone();
        for Seed { node, cut, table } in seeds {
            let is_ordered = cut.leaves().last().is_some_and(|leaf| *leaf < node);
            let is_lut = matches!(network.node(node), Node::Front { .. } | Node::Gate(_));
            if is_lut && is_ordered {
                let known = Known {
                    cut,
                    table,
                    is_bounded: is_bounded(&network, node, &cut),
                };
                self.tables.insert(node, known);
                self.luts.cuts[node.index()] = Some(cut);
            }
        }
        for id in network.ids() {
            match network.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    let arrivals = |source: NodeId| self.arrivals[source.index()];
                    self.arrivals[id.index()] = network.settling(*leaf, arrivals);
                }
                Node::Front { .. } | Node::Gate(_) => {
                    let own = || Cut::with_leaves(&network.sources(id).collect::<Vec<_>>());
                    let cut = *self.luts.cuts[id.index()].get_or_insert_with(own);
                    self.arrivals[id.index()] = self.arrival(&cut);
                }
            }
        }
        self.limit = self.slowest();
        self.cover();
        let readers = self.luts.readers.iter().map(|readers| *readers as f32);
        self.expected_readers = readers.collect();
    }
}
