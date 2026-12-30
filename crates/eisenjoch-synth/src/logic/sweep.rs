use super::prover::{Comparison, Prover};
use super::responses::Responses;
use super::{Gate, Literal, Network, Node, NodeId};
use crate::target::Picoseconds;

/// The nodes that a node is compared with.
const COMPARISONS: usize = 4;
/// Joins the nodes that have the same function. Simulation finds the candidates, and
/// a SAT solver proves them.
pub(super) struct Sweep {
    network: Network,
    responses: Responses,
    classes: Classes,
    prover: Prover,
}

impl Sweep {
    pub(super) fn run(old: &Network) -> Network {
        let mut sweep = Self {
            network: old.without_nodes(),
            responses: Responses::default(),
            classes: Classes::with_room_for(old.len()),
            prover: Prover::default(),
        };
        sweep.responses.extend(&sweep.network);
        let constant = Literal::FALSE.node();
        sweep.classes.add(constant, sweep.responses.key(constant));
        let required = old.required();
        let mut known: Vec<Literal> = Vec::with_capacity(old.len());
        for id in old.ids() {
            let known_input =
                |input: Literal| known[input.node().index()].inverted_if(input.is_inverted());
            sweep.network.set_origin(old.origin(id));
            let present = sweep.network.len();
            let literal = match *old.node(id) {
                Node::Constant => Literal::FALSE,
                Node::Leaf(leaf) => {
                    let sources = old.paths(leaf).iter();
                    let sources = sources.map(|path| known_input(path.source.literal()));
                    let sources: Vec<_> = sources.collect();
                    sweep.network.copy_leaf(old, leaf, &sources)
                }
                Node::Front { source, max_inputs } => {
                    sweep.network.front(known_input(source), max_inputs)
                }
                Node::Gate(Gate::And([left, right])) => {
                    sweep.network.and(known_input(left), known_input(right))
                }
                Node::Gate(Gate::Xor(inputs)) => {
                    let [left, right] = inputs.map(|input| known_input(input.literal()));
                    sweep.network.xor(left, right)
                }
            };
            sweep.responses.extend(&sweep.network);
            let is_new = literal.node().index() >= present;
            let equal = if is_new && old.gate(id).is_some() {
                let limit = required[id.index()].max(sweep.network.estimate(literal));
                sweep.equal_node(literal.node(), limit)
            } else {
                None
            };
            known.push(match equal {
                Some(equal) => equal.inverted_if(literal.is_inverted()),
                None => literal,
            });
        }
        for root in old.roots() {
            let literal = known[root.literal.node().index()];
            let literal = literal.inverted_if(root.literal.is_inverted());
            sweep.network.add_root(literal, root.end);
        }
        sweep.network.rebuilt(|literal| literal)
    }

    /// The literal of an earlier node with the function of `id`. Without one, later
    /// nodes can find `id`.
    fn equal_node(&mut self, id: NodeId, limit: Picoseconds) -> Option<Literal> {
        let candidates: Vec<_> = self
            .classes
            .members(self.responses.key(id))
            .filter(|candidate| self.responses.key(*candidate) == self.responses.key(id))
            .filter(|candidate| self.network.estimate(candidate.literal()) <= limit)
            .take(COMPARISONS)
            .collect();
        for candidate in candidates {
            let is_opposite = self.responses.phase(id) != self.responses.phase(candidate);
            let candidate = candidate.literal().inverted_if(is_opposite);
            match self.prover.compare(&self.network, id, candidate) {
                Comparison::Equal => return Some(candidate),
                Comparison::Unknown => {}
                Comparison::Different(inputs) => self.responses.note(inputs),
            }
        }
        self.classes.add(id, self.responses.key(id));
        if self.responses.learn(&self.network) {
            self.classes.sort_again(&self.responses);
        }
        None
    }
}

/// The nodes by their key, the earliest first. Nodes with other keys can share a
/// chain.
struct Classes {
    nodes: Vec<(NodeId, Option<u32>)>,
    /// The first and the last place in `nodes` of each chain.
    chains: Vec<Option<[u32; 2]>>,
}

impl Classes {
    fn with_room_for(count: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(count),
            chains: vec![None; count.next_power_of_two()],
        }
    }

    fn members(&self, key: u64) -> impl Iterator<Item = NodeId> + '_ {
        let first = self.chains[self.chain(key)].map(|[first, _]| first);
        let places = std::iter::successors(first, |place| self.nodes[*place as usize].1);
        places.map(|place| self.nodes[place as usize].0)
    }

    fn chain(&self, key: u64) -> usize {
        key as usize & (self.chains.len() - 1)
    }

    fn add(&mut self, id: NodeId, key: u64) {
        let place = self.nodes.len() as u32;
        self.nodes.push((id, None));
        self.append(place, key);
    }

    fn append(&mut self, place: u32, key: u64) {
        let chain = self.chain(key);
        self.chains[chain] = Some(match self.chains[chain] {
            Some([first, last]) => {
                self.nodes[last as usize].1 = Some(place);
                [first, place]
            }
            None => [place, place],
        });
    }

    /// Follows the keys after a lesson.
    fn sort_again(&mut self, responses: &Responses) {
        self.chains.fill(None);
        for place in 0..self.nodes.len() {
            let (id, next) = &mut self.nodes[place];
            *next = None;
            let key = responses.key(*id);
            self.append(place as u32, key);
        }
    }
}
