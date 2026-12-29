use batsat::{lbool, Callbacks, ClauseKind, Lit, Solver, SolverInterface, SolverOpts, Var};
use rustc_hash::FxHashMap;

use super::{Gate, Literal, Network, Node, NodeId};
use crate::target::Picoseconds;

/// The words of outputs for each node. The first one stays, and lessons replace the
/// others in turn.
const WORDS: usize = 32;
/// The gates for each counterexample that a lesson waits for. A lesson takes time for
/// all gates.
const GATES_FOR_EACH_COUNTEREXAMPLE: usize = 2048;
/// The conflicts after which a proof gives up.
const CONFLICTS: u32 = 100;
/// The nodes that a node is compared with.
const COMPARISONS: usize = 4;
/// The variables after which the solver starts afresh. It assigns all of them in
/// each proof that fails.
const VARIABLES: u32 = 500;

/// Joins the nodes that have the same function. Simulation finds the candidates, and
/// a SAT solver proves them.
pub(super) struct Sweep {
    network: Network,
    responses: Responses,
    classes: Classes,
    prover: Prover,
    counterexamples: Vec<Counterexample>,
}

impl Sweep {
    pub(super) fn run(old: &Network) -> Network {
        let mut sweep = Self {
            network: old.without_nodes(),
            responses: Responses::default(),
            classes: Classes::with_room_for(old.len()),
            prover: Prover::default(),
            counterexamples: Vec::new(),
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
                Comparison::Different(inputs) => self.counterexamples.push(inputs),
            }
        }
        self.classes.add(id, self.responses.key(id));
        let gates = self.network.len();
        if self.counterexamples.len() >= (gates / GATES_FOR_EACH_COUNTEREXAMPLE).clamp(1, 64) {
            let counterexamples = std::mem::take(&mut self.counterexamples);
            self.responses.learn(&self.network, &counterexamples);
            self.classes.sort_again(&self.responses);
        }
        None
    }
}

/// The outputs of each node for random inputs, and for those that told two nodes
/// apart.
struct Responses {
    words: [Vec<u64>; WORDS],
    /// Equal for nodes that respond alike or as complements.
    keys: Vec<u64>,
    /// The word that the next lesson replaces.
    oldest: usize,
    random: Random,
}

impl Default for Responses {
    fn default() -> Self {
        Self {
            words: Default::default(),
            keys: Vec::new(),
            oldest: 1,
            random: Random::default(),
        }
    }
}

impl Responses {
    /// Finds the outputs of the nodes that have none.
    fn extend(&mut self, network: &Network) {
        for index in self.keys.len()..network.len() {
            let id = NodeId(u32::try_from(index).expect("each node has an ID"));
            let mut key = 0;
            for word in 0..WORDS {
                let output = self.output(network, id, word);
                self.words[word].push(output);
                key ^= hash(output ^ self.mask(id), word);
            }
            self.keys.push(key);
        }
    }

    fn output(&mut self, network: &Network, id: NodeId, word: usize) -> u64 {
        let value = |id: NodeId| self.words[word][id.index()];
        match *network.node(id) {
            Node::Constant => 0,
            Node::Leaf(_) => self.random.next(),
            Node::Gate(Gate::Xor([left, right])) => value(left) ^ value(right),
            Node::Gate(Gate::And(inputs)) => {
                let [left, right] = inputs.map(|input| {
                    value(input.node()) ^ if input.is_inverted() { u64::MAX } else { 0 }
                });
                left & right
            }
        }
    }

    fn key(&self, id: NodeId) -> u64 {
        self.keys[id.index()]
    }

    /// The first output. Of two complements, one has it set.
    fn phase(&self, id: NodeId) -> bool {
        self.words[0][id.index()] & 1 == 1
    }

    fn mask(&self, id: NodeId) -> u64 {
        if self.phase(id) {
            u64::MAX
        } else {
            0
        }
    }

    /// Takes up the counterexamples, and random changes of them.
    fn learn(&mut self, network: &Network, counterexamples: &[Counterexample]) {
        let word = self.oldest;
        self.oldest = word % (WORDS - 1) + 1;
        let mut inputs: FxHashMap<NodeId, Inputs> = FxHashMap::default();
        for bit in 0..64 {
            for (id, input) in &counterexamples[bit % counterexamples.len()] {
                let inputs = inputs.entry(*id).or_default();
                inputs.known |= 1 << bit;
                inputs.values |= u64::from(*input) << bit;
            }
        }
        let changed = u64::MAX.checked_shl(counterexamples.len() as u32);
        let leaf_inputs = |id| match network.node(id) {
            Node::Leaf(_) => inputs.get(&id),
            _ => None,
        };
        for id in network.ids() {
            let mut output = self.output(network, id, word);
            if let Some(inputs) = leaf_inputs(id) {
                let changes = (0..4).fold(changed.unwrap_or(0), |changes, _| {
                    changes & self.random.next()
                });
                output = output & !inputs.known | (inputs.values ^ changes) & inputs.known;
            }
            let old = std::mem::replace(&mut self.words[word][id.index()], output);
            let mask = self.mask(id);
            self.keys[id.index()] ^= hash(old ^ mask, word) ^ hash(output ^ mask, word);
        }
    }
}

/// What the counterexamples say about a leaf, one in each bit.
#[derive(Default)]
struct Inputs {
    known: u64,
    values: u64,
}

fn hash(output: u64, word: usize) -> u64 {
    let mixed = (output ^ output >> 32).wrapping_add(word as u64 + 1);
    let mixed = mixed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed ^ mixed >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93)
}

/// The generator xorshift64*.
pub(super) struct Random(u64);

impl Default for Random {
    fn default() -> Self {
        Self(1)
    }
}

impl Random {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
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

/// The values of the leaves that tell two nodes apart.
pub(super) type Counterexample = Vec<(NodeId, bool)>;

pub(super) enum Comparison {
    Equal,
    Different(Counterexample),
    Unknown,
}

pub(super) struct Prover {
    solver: Solver<Budget>,
    variables: FxHashMap<NodeId, Var>,
    /// The variables that stand for leaves.
    leaves: Vec<(NodeId, Var)>,
    /// The memory of the clause that goes to the solver.
    clause: Vec<Lit>,
}

/// Stops the solver after [`CONFLICTS`] conflicts.
#[derive(Default)]
struct Budget {
    conflicts: u32,
}

impl Callbacks for Budget {
    fn on_start(&mut self) {
        self.conflicts = 0;
    }

    fn on_new_clause(&mut self, _: &[Lit], kind: ClauseKind) {
        self.conflicts += u32::from(kind == ClauseKind::Learnt);
    }

    fn stop(&self) -> bool {
        self.conflicts > CONFLICTS
    }
}

impl Default for Prover {
    fn default() -> Self {
        Self {
            solver: Solver::new(SolverOpts::default(), Budget::default()),
            variables: FxHashMap::default(),
            leaves: Vec::new(),
            clause: Vec::new(),
        }
    }
}

impl Prover {
    pub(super) fn compare(&mut self, network: &Network, one: NodeId, other: Literal) -> Comparison {
        if self.solver.num_vars() > VARIABLES {
            *self = Self::default();
        }
        let one = self.literal(network, one.literal());
        let other = self.literal(network, other);
        for assumptions in [[one, !other], [!one, other]] {
            let result = self.solver.solve_limited(&assumptions);
            if result == lbool::TRUE {
                let leaves = self.leaves.iter();
                let leaves = leaves
                    .map(|(id, variable)| (*id, self.solver.value_var(*variable) == lbool::TRUE));
                return Comparison::Different(leaves.collect());
            }
            if result != lbool::FALSE {
                return Comparison::Unknown;
            }
        }
        Comparison::Equal
    }

    /// The literal of the solver, after the clauses of the logic behind it.
    fn literal(&mut self, network: &Network, literal: Literal) -> Lit {
        let mut pending = vec![literal.node()];
        while let Some(id) = pending.pop() {
            if self.variables.contains_key(&id) {
                continue;
            }
            let gate = network.gate(id);
            let inputs = gate.into_iter().flat_map(Gate::inputs);
            let first = pending.len();
            pending.push(id);
            pending.extend(inputs.filter(|input| !self.variables.contains_key(input)));
            if pending.len() > first + 1 {
                continue;
            }
            pending.pop();
            let variable = self.solver.new_var_default();
            self.variables.insert(id, variable);
            let output = Lit::new(variable, true);
            match gate {
                Some(Gate::And(inputs)) => {
                    let [left, right] = inputs.map(|input| self.known(input));
                    self.add([!output, left]);
                    self.add([!output, right]);
                    self.add([output, !left, !right]);
                }
                Some(Gate::Xor(inputs)) => {
                    let [left, right] = inputs.map(|input| self.known(input.literal()));
                    self.add([!output, left, right]);
                    self.add([!output, !left, !right]);
                    self.add([output, !left, right]);
                    self.add([output, left, !right]);
                }
                None => {
                    self.leaves.push((id, variable));
                    if id == Literal::FALSE.node() {
                        self.add([!output]);
                    }
                }
            }
        }
        self.known(literal)
    }

    fn add<const LITERALS: usize>(&mut self, clause: [Lit; LITERALS]) {
        self.clause.clear();
        self.clause.extend(clause);
        self.solver.add_clause_reuse(&mut self.clause);
    }

    fn known(&self, literal: Literal) -> Lit {
        Lit::new(self.variables[&literal.node()], !literal.is_inverted())
    }
}
