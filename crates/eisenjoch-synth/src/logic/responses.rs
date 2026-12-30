use rustc_hash::FxHashMap;

use super::prover::Counterexample;
use super::{Gate, Literal, Network, Node, NodeId};
use crate::target::LutLibrary;

/// The words of outputs for each node. The first one stays, and lessons replace the
/// others in turn.
const WORDS: usize = 32;
/// The gates for each counterexample that a lesson waits for. A lesson takes time for
/// all gates.
const GATES_FOR_EACH_COUNTEREXAMPLE: usize = 2048;
const MAX_INPUTS: usize = LutLibrary::MAX_INPUTS;

/// One bit for each pattern of inputs of the logic.
#[derive(Clone, Copy)]
pub(super) struct Row([u64; WORDS]);

impl Row {
    const ONES: Self = Self([u64::MAX; WORDS]);

    fn joined(&self, other: &Self, join: impl Fn(u64, u64) -> u64) -> Self {
        Self(std::array::from_fn(|word| {
            join(self.0[word], other.0[word])
        }))
    }

    fn meets(&self, other: &Self) -> bool {
        let words = self.0.iter().zip(&other.0);
        words.fold(0, |all, (one, other)| all | one & other) != 0
    }
}

/// The outputs of each node for random inputs, and for those that told two nodes
/// apart.
pub(super) struct Responses {
    rows: Vec<Row>,
    /// Equal for nodes that respond alike or as complements.
    keys: Vec<u64>,
    /// The word that the next lesson replaces.
    oldest: usize,
    random: Random,
    /// What the next lesson takes up.
    counterexamples: Vec<Counterexample>,
}

impl Default for Responses {
    fn default() -> Self {
        let Patterns { oldest, random, .. } = Patterns::default();
        Self {
            rows: Vec::new(),
            keys: Vec::new(),
            oldest,
            random,
            counterexamples: Vec::new(),
        }
    }
}

/// Inputs of the logic that are worth trying again after a change of its gates.
pub(super) struct Patterns {
    /// In the order of the leaves.
    leaves: Vec<Row>,
    oldest: usize,
    random: Random,
}

impl Default for Patterns {
    fn default() -> Self {
        Self {
            leaves: Vec::new(),
            oldest: 1,
            random: Random::default(),
        }
    }
}

impl Responses {
    /// Finds the outputs of the nodes that have none, for random inputs.
    pub(super) fn extend(&mut self, network: &Network) {
        for id in network.ids().skip(self.rows.len()) {
            let row = self.row(network, id);
            self.push(row);
        }
    }

    /// The outputs for the patterns, or for random inputs if there are none yet.
    pub(super) fn of(network: &Network, patterns: Patterns) -> Self {
        let mut responses = Self {
            oldest: patterns.oldest,
            random: patterns.random,
            ..Self::default()
        };
        for id in network.ids() {
            let row = match network.node(id) {
                Node::Leaf(leaf) => patterns.leaves.get(leaf.index()).copied(),
                _ => None,
            };
            let row = row.unwrap_or_else(|| responses.row(network, id));
            responses.push(row);
        }
        responses
    }

    pub(super) fn into_patterns(self, network: &Network) -> Patterns {
        let leaves = network.leaves.iter();
        Patterns {
            leaves: leaves.map(|leaf| self.rows[leaf.node.index()]).collect(),
            oldest: self.oldest,
            random: self.random,
        }
    }

    fn row(&mut self, network: &Network, id: NodeId) -> Row {
        Row(std::array::from_fn(|word| match network.node(id) {
            Node::Constant => 0,
            Node::Leaf(_) => self.random.next(),
            Node::Front { source, .. } => self.output(*source, word),
            Node::Gate(gate) => self.gate_output(*gate, word),
        }))
    }

    fn push(&mut self, row: Row) {
        let mask = mask(&row);
        let words = row.0.iter().enumerate();
        let hashes = words.map(|(word, output)| hash(output ^ mask, word));
        self.keys.push(hashes.fold(0, |key, hash| key ^ hash));
        self.rows.push(row);
    }

    fn gate_output(&self, gate: Gate, word: usize) -> u64 {
        let [left, right] = gate.literals().map(|input| self.output(input, word));
        match gate {
            Gate::Xor(_) => left ^ right,
            Gate::And(_) => left & right,
        }
    }

    fn output(&self, literal: Literal, word: usize) -> u64 {
        let output = self.rows[literal.node().index()].0[word];
        output ^ if literal.is_inverted() { u64::MAX } else { 0 }
    }

    pub(super) fn key(&self, id: NodeId) -> u64 {
        self.keys[id.index()]
    }

    /// The first output. Of two complements, one has it set.
    pub(super) fn phase(&self, id: NodeId) -> bool {
        self.rows[id.index()].0[0] & 1 == 1
    }

    pub(super) fn note(&mut self, counterexample: Counterexample) {
        self.counterexamples.push(counterexample);
    }

    /// Takes up the counterexamples, and random changes of them, as soon as they are
    /// worth the time. Returns whether it did so.
    pub(super) fn learn(&mut self, network: &Network) -> bool {
        let gates = self.rows.len();
        if self.counterexamples.len() < (gates / GATES_FOR_EACH_COUNTEREXAMPLE).clamp(1, 64) {
            return false;
        }
        let counterexamples = std::mem::take(&mut self.counterexamples);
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
        for id in network.ids() {
            let output = match network.node(id) {
                Node::Constant => 0,
                Node::Front { source, .. } => self.output(*source, word),
                Node::Gate(gate) => self.gate_output(*gate, word),
                Node::Leaf(_) => {
                    let output = self.random.next();
                    match inputs.get(&id) {
                        None => output,
                        Some(inputs) => {
                            let changes = (0..4).fold(changed.unwrap_or(0), |changes, _| {
                                changes & self.random.next()
                            });
                            output & !inputs.known | (inputs.values ^ changes) & inputs.known
                        }
                    }
                }
            };
            let row = &mut self.rows[id.index()];
            let old = std::mem::replace(&mut row.0[word], output);
            let mask = mask(row);
            self.keys[id.index()] ^= hash(old ^ mask, word) ^ hash(output ^ mask, word);
        }
        true
    }

    /// The patterns for each combination of the inputs.
    fn combinations(&self, inputs: &[NodeId]) -> Vec<Row> {
        let mut combinations = Vec::with_capacity(1 << inputs.len());
        combinations.push(Row::ONES);
        for input in inputs {
            let input = &self.rows[input.index()];
            for index in 0..combinations.len() {
                let patterns = combinations[index];
                combinations[index] = patterns.joined(input, |patterns, input| patterns & !input);
                combinations.push(patterns.joined(input, |patterns, input| patterns & input));
            }
        }
        combinations
    }

    /// What the patterns say about `id` as a function of `inputs`.
    pub(super) fn relation(&self, id: NodeId, inputs: &[NodeId]) -> Relation {
        let output = &self.rows[id.index()];
        let mut relation = Relation::default();
        for (index, patterns) in self.combinations(inputs).iter().enumerate() {
            let zeros = patterns.joined(output, |patterns, output| patterns & !output);
            let ones = patterns.joined(output, |patterns, output| patterns & output);
            let is_seen = [&zeros, &ones].map(|patterns| patterns.meets(&Row::ONES));
            for value in [false, true] {
                if is_seen[usize::from(value)] {
                    relation.outputs.insert(index, value);
                }
            }
            if is_seen == [true, true] {
                relation.conflicts.push([zeros, ones]);
            }
        }
        relation
    }

    /// Whether `id` tells the outputs in each conflict apart.
    pub(super) fn settles(&self, id: NodeId, relation: &Relation) -> bool {
        let input = &self.rows[id.index()];
        relation.conflicts.iter().all(|sides| {
            let [zeros, ones] = sides.each_ref().map(|side| {
                let words = side.0.iter().zip(&input.0);
                words.fold([0, 0], |[low, high], (side, input)| {
                    [low | side & !input, high | side & input]
                })
            });
            (zeros[0] == 0 || ones[0] == 0) && (zeros[1] == 0 || ones[1] == 0)
        })
    }
}

/// What some patterns say about a node as a function of other nodes.
#[derive(Default)]
pub(super) struct Relation {
    outputs: Outputs,
    /// The patterns that give zero and one for the same inputs.
    conflicts: Vec<[Row; 2]>,
}

impl Relation {
    /// The outputs, unless one combination of the inputs gives both.
    pub(super) fn function(&self) -> Option<Outputs> {
        self.conflicts.is_empty().then_some(self.outputs)
    }
}

pub(super) type Table = [u64; 1 << (MAX_INPUTS - 6)];

/// The combinations of inputs for which a function gives zero and one.
#[derive(Clone, Copy, Default)]
pub(super) struct Outputs([Table; 2]);

impl Outputs {
    pub(super) fn insert(&mut self, index: usize, output: bool) {
        self.0[usize::from(output)][index / 64] |= 1 << (index % 64);
    }

    pub(super) fn has(&self, index: usize, output: bool) -> bool {
        self.0[usize::from(output)][index / 64] >> (index % 64) & 1 == 1
    }

    pub(super) fn ones(&self) -> Table {
        self.0[1]
    }
}

/// What the counterexamples say about a leaf, one in each bit.
#[derive(Default)]
struct Inputs {
    known: u64,
    values: u64,
}

/// Inverts the outputs of one of two complements.
fn mask(row: &Row) -> u64 {
    if row.0[0] & 1 == 1 {
        u64::MAX
    } else {
        0
    }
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
