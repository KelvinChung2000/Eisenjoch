use rustc_hash::{FxHashMap, FxHashSet};

use super::prover::{Comparison, Counterexample, Prover};
use super::responses::Random;
use super::{Gate, Literal, Network, Node, NodeId};
use crate::target::Picoseconds;

/// The steps of a simulation from the start.
const STEPS: usize = 256;
/// The steps without a change after which a simulation from a counterexample ends.
const QUIET_STEPS: usize = 16;
/// The nodes that all proofs of a network together can copy. Each round copies the network,
/// and without a last round nothing is proven.
const COPIED_NODES: usize = 5_000_000;
/// The steps after which one goes without a clock edge.
const STEPS_FOR_EACH_IDLE_ONE: usize = 8;
/// The steps after which the inputs change how often they are high.
const STEPS_FOR_EACH_DENSITY: usize = 16;

/// One bit that a register or a latch holds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Held {
    /// A leaf of the network.
    pub(crate) now: Literal,
    pub(crate) start: bool,
    /// After a clock edge.
    pub(crate) next: Literal,
    /// After a change of the inputs without a clock edge, if that can change the bit.
    pub(crate) between_edges: Option<Literal>,
}

/// The value of each node that never changes, for all inputs and in all states that the
/// logic reaches from its start. Simulation finds the candidates. A SAT solver proves that
/// they hold at the start, and that one step keeps them if they all hold before it.
pub(crate) struct Invariants(Vec<Option<bool>>);

impl Invariants {
    pub(crate) fn of(network: &Network, held: &[Held]) -> Self {
        let mut simulation = Simulation::new(network, held);
        let mut candidates = simulation.candidates();
        for _ in 0..COPIED_NODES / network.len() {
            if !candidates.concern_state(held) {
                break;
            }
            let refuted = Frames::of(network, held, &candidates).refuted();
            if refuted.claims.is_empty() {
                return candidates;
            }
            for id in refuted.claims {
                candidates.0[id.index()] = None;
            }
            simulation.follow(&refuted.states, &mut candidates);
        }
        Self(vec![None; network.len()])
    }

    pub(crate) fn value(&self, literal: Literal) -> Option<bool> {
        self.0[literal.node().index()].map(|value| value != literal.is_inverted())
    }

    fn concern_state(&self, held: &[Held]) -> bool {
        held.iter().any(|bit| self.value(bit.now).is_some())
    }

    /// Drops the candidates that fail in one of the `runs`, and tells whether there were any.
    fn drop_failing(&mut self, values: &[u64], runs: u64) -> bool {
        let mut drops = false;
        for (candidate, value) in self.0.iter_mut().zip(values) {
            if candidate.is_some_and(|candidate| (mask(candidate) ^ value) & runs != 0) {
                *candidate = None;
                drops = true;
            }
        }
        drops
    }

    /// The runs in which all candidates hold.
    fn runs_that_hold(&self, values: &[u64]) -> u64 {
        let candidates = self.0.iter().zip(values);
        candidates.fold(u64::MAX, |runs, (candidate, value)| match candidate {
            Some(candidate) => runs & !(mask(*candidate) ^ value),
            None => runs,
        })
    }
}

/// Copies of the logic, in which each candidate is a constant.
struct Frames {
    network: Network,
    /// The literals that are zero if the candidates hold.
    claims: Vec<(NodeId, Literal)>,
    /// The nodes that are constant because the candidates hold before the step.
    assumed: FxHashMap<NodeId, Literal>,
    /// The leaves of the logic before the step.
    leaves: Vec<(NodeId, Literal)>,
}

struct Refuted {
    claims: FxHashSet<NodeId>,
    /// The leaves before a step that refutes a claim.
    states: Vec<Counterexample>,
}

impl Frames {
    /// One copy at the start, one before a step, and one after each kind of step.
    fn of(logic: &Network, held: &[Held], candidates: &Invariants) -> Self {
        let mut frames = Self {
            network: Network::new(Picoseconds(0)),
            claims: Vec::new(),
            assumed: FxHashMap::default(),
            leaves: Vec::new(),
        };
        let start = held.iter().map(|bit| Literal::constant(bit.start));
        let start: Vec<_> = start.collect();
        let every = vec![true; logic.len()];
        frames.add(logic, held, &start, candidates, &every);
        let any = held.iter().map(|_| frames.network.leaf(Picoseconds(0), []));
        let any: Vec<_> = any.collect();
        let none = vec![false; logic.len()];
        let before = frames.add(logic, held, &any, candidates, &none);
        let is_leaf = |id: &NodeId| matches!(logic.node(*id), Node::Leaf(_));
        let leaves = logic.ids().filter(is_leaf);
        frames.leaves = leaves.map(|id| (id, before[id.index()])).collect();
        let after =
            |literal: Literal| before[literal.node().index()].inverted_if(literal.is_inverted());
        let next: Vec<_> = held.iter().map(|bit| after(bit.next)).collect();
        frames.add(logic, held, &next, candidates, &every);
        if held.iter().any(|bit| bit.between_edges.is_some()) {
            let next = held
                .iter()
                .map(|bit| after(bit.between_edges.unwrap_or(bit.now)));
            let next: Vec<_> = next.collect();
            let changing = change_between_edges(logic, held);
            frames.add(logic, held, &next, candidates, &changing);
        }
        frames
    }

    /// A candidate outside `claimed` holds already.
    fn add(
        &mut self,
        logic: &Network,
        held: &[Held],
        state: &[Literal],
        candidates: &Invariants,
        claimed: &[bool],
    ) -> Vec<Literal> {
        let mut copies = vec![None; logic.len()];
        for (bit, literal) in held.iter().zip(state) {
            copies[bit.now.node().index()] = Some(*literal);
        }
        let mut known: Vec<Literal> = Vec::with_capacity(logic.len());
        for id in logic.ids() {
            let input =
                |input: Literal| known[input.node().index()].inverted_if(input.is_inverted());
            let literal = match (logic.node(id), copies[id.index()]) {
                (_, Some(state)) => state,
                (Node::Constant, None) => Literal::FALSE,
                (Node::Leaf(_), None) => self.network.leaf(Picoseconds(0), []),
                (Node::Front { source, .. }, None) => input(*source),
                (Node::Gate(Gate::And([left, right])), None) => {
                    self.network.and(input(*left), input(*right))
                }
                (Node::Gate(Gate::Xor(inputs)), None) => {
                    let [left, right] = inputs.map(|node| input(node.literal()));
                    self.network.xor(left, right)
                }
            };
            let assumed = self.assumed.get(&literal.node());
            let literal = assumed.map_or(literal, |assumed| {
                assumed.inverted_if(literal.is_inverted())
            });
            known.push(match candidates.0[id.index()] {
                Some(value) => {
                    let constant = Literal::constant(value);
                    if literal != constant {
                        if claimed[id.index()] {
                            self.claims.push((id, literal.inverted_if(value)));
                        } else {
                            let assumed = constant.inverted_if(literal.is_inverted());
                            self.assumed.insert(literal.node(), assumed);
                        }
                    }
                    Literal::constant(value)
                }
                None => literal,
            });
        }
        known
    }

    fn refuted(&self) -> Refuted {
        let mut prover = Prover::default();
        let mut random = Random::default();
        let mut proven = FxHashSet::default();
        let mut refuted = FxHashSet::default();
        let mut states = Vec::new();
        for (id, literal) in &self.claims {
            if refuted.contains(id) || proven.contains(literal) {
                continue;
            }
            let zero = Literal::constant(literal.is_inverted());
            match prover.compare(&self.network, literal.node(), zero) {
                Comparison::Equal => {
                    proven.insert(*literal);
                }
                Comparison::Unknown => {
                    refuted.insert(*id);
                }
                Comparison::Different(counterexample) => {
                    let values = self.values_near(&counterexample, &mut random);
                    let claims = self.claims.iter();
                    let fails = claims.filter(|(_, claim)| value(&values, *claim) != 0);
                    refuted.extend(fails.map(|(id, _)| *id));
                    let leaves = self.leaves.iter();
                    let leaves = leaves.map(|(id, leaf)| (*id, value(&values, *leaf) & 1 == 1));
                    states.push(leaves.collect());
                }
            }
        }
        Refuted {
            claims: refuted,
            states,
        }
    }

    /// The values of the nodes for the counterexample and for random changes of it.
    fn values_near(&self, counterexample: &Counterexample, random: &mut Random) -> Vec<u64> {
        let mut inputs = vec![None; self.network.len()];
        for (id, input) in counterexample {
            inputs[id.index()] = Some(mask(*input));
        }
        simulate(&self.network, |id| {
            let changes = random.next() & random.next() & random.next() & !1;
            match inputs[id.index()] {
                Some(input) => input ^ changes,
                None => random.next(),
            }
        })
    }
}

/// Whether each node depends on a bit that can change without a clock edge.
fn change_between_edges(logic: &Network, held: &[Held]) -> Vec<bool> {
    let mut changes = vec![false; logic.len()];
    for bit in held.iter().filter(|bit| bit.between_edges.is_some()) {
        changes[bit.now.node().index()] = true;
    }
    for id in logic.ids() {
        if let Some(gate) = logic.gate(id) {
            changes[id.index()] = gate.inputs().iter().any(|input| changes[input.index()]);
        }
    }
    changes
}

/// 64 random runs of the logic.
struct Simulation<'n> {
    network: &'n Network,
    held: &'n [Held],
    /// The place in `held` of the leaves that hold a bit.
    places: Vec<Option<usize>>,
    /// How often each leaf is high.
    densities: Vec<Density>,
    random: Random,
}

#[derive(Clone, Copy)]
enum Density {
    Low,
    Even,
    High,
}

impl<'n> Simulation<'n> {
    fn new(network: &'n Network, held: &'n [Held]) -> Self {
        let mut places = vec![None; network.len()];
        for (place, bit) in held.iter().enumerate() {
            places[bit.now.node().index()] = Some(place);
        }
        Self {
            network,
            held,
            places,
            densities: vec![Density::Even; network.len()],
            random: Random::default(),
        }
    }

    /// The nodes that keep their value in runs from the start.
    fn candidates(&mut self) -> Invariants {
        let start: Vec<_> = self.held.iter().map(|bit| mask(bit.start)).collect();
        let mut values = self.values(&start);
        let first = values.iter().map(|value| Some(value & 1 == 1));
        let mut candidates = Invariants(first.collect());
        for step in 1..STEPS {
            candidates.drop_failing(&values, u64::MAX);
            if !candidates.concern_state(self.held) {
                break;
            }
            let has_edge = !step.is_multiple_of(STEPS_FOR_EACH_IDLE_ONE);
            values = self.after(&values, step, has_edge);
        }
        candidates
    }

    /// Drops the candidates that fail in runs from states in which all of them hold.
    fn follow(&mut self, states: &[Counterexample], candidates: &mut Invariants) {
        for states in states.chunks(u64::BITS as usize) {
            let mut leaves = vec![0; self.network.len()];
            for run in 0..u64::BITS as usize {
                for (id, input) in &states[run % states.len()] {
                    leaves[id.index()] |= u64::from(*input) << run;
                }
            }
            let mut values = simulate(self.network, |id| leaves[id.index()]);
            let runs = candidates.runs_that_hold(&values);
            let mut quiet_steps = 0;
            for step in 0.. {
                if runs == 0 || quiet_steps > QUIET_STEPS || !candidates.concern_state(self.held) {
                    break;
                }
                values = self.after(&values, step, true);
                quiet_steps = match candidates.drop_failing(&values, runs) {
                    true => 0,
                    false => quiet_steps + 1,
                };
            }
        }
    }

    /// The values after a step with random inputs.
    fn after(&mut self, values: &[u64], step: usize, has_edge: bool) -> Vec<u64> {
        if step.is_multiple_of(STEPS_FOR_EACH_DENSITY) {
            for density in &mut self.densities {
                *density = match self.random.next() % 4 {
                    0 => Density::Low,
                    1 => Density::High,
                    _ => Density::Even,
                };
            }
        }
        let state = self.held.iter().map(|bit| match has_edge {
            true => value(values, bit.next),
            false => value(values, bit.between_edges.unwrap_or(bit.now)),
        });
        let state: Vec<_> = state.collect();
        self.values(&state)
    }

    fn values(&mut self, state: &[u64]) -> Vec<u64> {
        let random = &mut self.random;
        simulate(self.network, |id| {
            let mut join = |join: fn(u64, u64) -> u64| {
                (0..3).fold(random.next(), |word, _| join(word, random.next()))
            };
            match (self.places[id.index()], self.densities[id.index()]) {
                (Some(place), _) => state[place],
                (None, Density::Low) => join(|one, other| one & other),
                (None, Density::High) => join(|one, other| one | other),
                (None, Density::Even) => random.next(),
            }
        })
    }
}

fn simulate(network: &Network, mut leaf: impl FnMut(NodeId) -> u64) -> Vec<u64> {
    let mut values = Vec::with_capacity(network.len());
    for id in network.ids() {
        values.push(match *network.node(id) {
            Node::Constant => 0,
            Node::Leaf(_) => leaf(id),
            Node::Front { source, .. } => value(&values, source),
            Node::Gate(Gate::And([left, right])) => value(&values, left) & value(&values, right),
            Node::Gate(Gate::Xor([left, right])) => values[left.index()] ^ values[right.index()],
        });
    }
    values
}

fn value(values: &[u64], literal: Literal) -> u64 {
    values[literal.node().index()] ^ mask(literal.is_inverted())
}

fn mask(value: bool) -> u64 {
    if value {
        u64::MAX
    } else {
        0
    }
}
