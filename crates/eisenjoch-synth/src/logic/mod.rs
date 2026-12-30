mod choices;
mod cover;
mod cut;
mod induction;
mod optimisation;
mod prover;
mod rebuild;
mod recipe;
mod responses;
mod resynthesis;
mod sweep;
#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hash::{Hash, Hasher};
use std::ops::{Not, Range};

use rustc_hash::FxHashMap;

use crate::target::Picoseconds;
use choices::Choice;

pub(crate) use cover::{Cover, Driver, Signal};
pub(crate) use induction::{Held, Invariants};

/// The index of a node in its network. Each node comes after the nodes that it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct NodeId(u32);

impl NodeId {
    pub(crate) fn at(index: usize) -> Self {
        Self(index as u32)
    }

    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }

    pub(crate) fn literal(self) -> Literal {
        Literal(self.0 << 1)
    }
}

/// A node or its complement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Literal(u32);

impl Literal {
    pub(crate) const FALSE: Self = Self(0);
    pub(crate) const TRUE: Self = Self(1);

    pub(crate) fn constant(value: bool) -> Self {
        Self::FALSE.inverted_if(value)
    }

    pub(crate) fn node(self) -> NodeId {
        NodeId(self.0 >> 1)
    }

    pub(crate) fn is_inverted(self) -> bool {
        self.0 & 1 == 1
    }

    pub(crate) fn inverted_if(self, inverted: bool) -> Self {
        Self(self.0 ^ u32::from(inverted))
    }
}

impl Not for Literal {
    type Output = Self;

    fn not(self) -> Self {
        self.inverted_if(true)
    }
}

/// A function of two signals. The inputs are in ascending order. A complement in
/// front of an XOR moves behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    And([Literal; 2]),
    Xor([NodeId; 2]),
}

impl Hash for Gate {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let [low, high] = match self {
            Self::And(inputs) => inputs.map(|input| input.0),
            Self::Xor(inputs) => inputs.map(|input| input.0),
        };
        state.write_u64(u64::from(low) << 32 | u64::from(high));
    }
}

impl Gate {
    pub(crate) fn inputs(self) -> [NodeId; 2] {
        match self {
            Self::And(inputs) => inputs.map(Literal::node),
            Self::Xor(inputs) => inputs,
        }
    }

    fn literals(self) -> [Literal; 2] {
        match self {
            Self::And(inputs) => inputs,
            Self::Xor(inputs) => inputs.map(NodeId::literal),
        }
    }
}

/// A path from `source` through something that is not logic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Path {
    pub(crate) source: NodeId,
    pub(crate) delay: Picoseconds,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    /// Zero.
    Constant,
    /// A signal from outside.
    Leaf(LeafId),
    /// The LUT in front of a pin, which gives `source` to that pin alone.
    Front {
        source: Literal,
        max_inputs: usize,
    },
    Gate(Gate),
}

/// The index of a signal from outside among those of the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LeafId(u32);

impl LeafId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// It settles at `start`, or when the last of its paths settles.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Leaf {
    node: NodeId,
    start: Picoseconds,
    paths: Range<usize>,
}

/// What a node comes from, in a numbering of the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Origin(pub(crate) u32);

/// How the reader of a signal changes the length of the path to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct End {
    /// The time that the reader needs before its clock edge.
    pub(crate) setup: Picoseconds,
    /// The part of the path that the reader takes in.
    pub(crate) absorbed: Picoseconds,
}

impl End {
    /// When a path ends whose signal settles at `time`.
    fn of_path(self, time: Picoseconds) -> Picoseconds {
        (time + self.setup).saturating_sub(self.absorbed)
    }

    /// When the signal has to settle for the path to end at `limit`.
    fn required(self, limit: Picoseconds) -> Picoseconds {
        (limit + self.absorbed).saturating_sub(self.setup)
    }
}

/// A signal that something outside the logic reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Root {
    pub(crate) literal: Literal,
    pub(crate) end: End,
}

/// The logic of a module, bit by bit. Equal gates exist once.
#[derive(Clone)]
pub(crate) struct Network {
    nodes: Vec<Node>,
    origins: Vec<Origin>,
    /// The origin of the nodes that follow.
    origin: Origin,
    leaves: Vec<Leaf>,
    paths: Vec<Path>,
    roots: Vec<Root>,
    gates: FxHashMap<Gate, NodeId>,
    /// Other gates for some nodes, whose inputs come before the node.
    choices: FxHashMap<NodeId, Vec<Choice>>,
    gate_delay: Picoseconds,
    /// When each node settles, if every gate takes `gate_delay`.
    estimates: Vec<Picoseconds>,
}

impl PartialEq for Network {
    /// The other fields follow from these.
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes
            && self.origins == other.origins
            && self.leaves == other.leaves
            && self.paths == other.paths
            && self.roots == other.roots
            && self.gate_delay == other.gate_delay
    }
}

impl Network {
    /// `gate_delay` is the part of the delay of a LUT that one gate takes. Trees of
    /// gates balance their inputs with it.
    pub(crate) fn new(gate_delay: Picoseconds) -> Self {
        Self {
            nodes: vec![Node::Constant],
            origins: vec![Origin::default()],
            origin: Origin::default(),
            leaves: Vec::new(),
            paths: Vec::new(),
            roots: Vec::new(),
            gates: FxHashMap::default(),
            choices: FxHashMap::default(),
            gate_delay,
            estimates: vec![Picoseconds(0)],
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub(crate) fn ids(&self) -> impl DoubleEndedIterator<Item = NodeId> {
        (0..self.nodes.len() as u32).map(NodeId)
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    pub(crate) fn gate(&self, id: NodeId) -> Option<Gate> {
        match self.node(id) {
            Node::Gate(gate) => Some(*gate),
            _ => None,
        }
    }

    /// The nodes that a node of logic reads.
    fn sources(&self, id: NodeId) -> impl Iterator<Item = NodeId> {
        let (first, second) = match self.node(id) {
            Node::Constant | Node::Leaf(_) => (None, None),
            Node::Front { source, .. } => (Some(source.node()), None),
            Node::Gate(gate) => {
                let [left, right] = gate.inputs();
                (Some(left), Some(right))
            }
        };
        first.into_iter().chain(second)
    }

    pub(crate) fn origin(&self, id: NodeId) -> Origin {
        self.origins[id.index()]
    }

    pub(crate) fn set_origin(&mut self, origin: Origin) {
        self.origin = origin;
    }

    pub(crate) fn leaf_origin(&self, leaf: LeafId) -> Origin {
        self.origin(self.leaf_node(leaf))
    }

    fn leaf_node(&self, leaf: LeafId) -> NodeId {
        self.leaves[leaf.index()].node
    }

    pub(crate) fn paths(&self, leaf: LeafId) -> &[Path] {
        &self.paths[self.leaves[leaf.index()].paths.clone()]
    }

    /// When `leaf` settles, if each node settles at its time in `times`.
    fn settling(&self, leaf: LeafId, times: impl Fn(NodeId) -> Picoseconds) -> Picoseconds {
        let paths = self.paths(leaf).iter();
        let times = paths.map(|path| times(path.source) + path.delay);
        times.fold(self.leaves[leaf.index()].start, Picoseconds::max)
    }

    pub(crate) fn roots(&self) -> &[Root] {
        &self.roots
    }

    pub(crate) fn leaf(
        &mut self,
        start: Picoseconds,
        paths: impl IntoIterator<Item = Path>,
    ) -> Literal {
        let first = self.paths.len();
        self.paths.extend(paths);
        let paths = first..self.paths.len();
        let leaf = LeafId(self.leaves.len() as u32);
        let node = NodeId(self.nodes.len() as u32);
        self.leaves.push(Leaf { node, start, paths });
        self.push(Node::Leaf(leaf)).literal()
    }

    /// The LUT in front of a pin that takes a LUT with up to `max_inputs` inputs. A
    /// constant needs none.
    pub(crate) fn front(&mut self, source: Literal, max_inputs: usize) -> Literal {
        match self.node(source.node()) {
            Node::Constant => source,
            _ => self.push(Node::Front { source, max_inputs }).literal(),
        }
    }

    pub(crate) fn add_root(&mut self, literal: Literal, end: End) {
        self.roots.push(Root { literal, end });
    }

    /// The conjunction, if it is trivial or its gate exists.
    fn known_and(&self, left: Literal, right: Literal) -> Option<Literal> {
        let inputs = sorted(left, right);
        let [low, high] = inputs;
        if low == Literal::FALSE || low == !high {
            return Some(Literal::FALSE);
        }
        if low == Literal::TRUE || low == high {
            return Some(high);
        }
        self.gates.get(&Gate::And(inputs)).map(|id| id.literal())
    }

    pub(crate) fn and(&mut self, left: Literal, right: Literal) -> Literal {
        if let Some(known) = self.known_and(left, right) {
            return known;
        }
        let inputs = sorted(left, right);
        let [low, high] = inputs;
        for (one, other) in [(low, high), (high, low)] {
            if let Some(simpler) = self.simplified(one, other) {
                return simpler;
            }
        }
        if let Some([left, right]) = self.xor_of(low, high) {
            return self.xor(left, right);
        }
        self.add_gate(Gate::And(inputs))
    }

    pub(crate) fn or(&mut self, left: Literal, right: Literal) -> Literal {
        !self.and(!left, !right)
    }

    /// The parity, if it is trivial or its gate exists.
    fn known_xor(&self, left: Literal, right: Literal) -> Option<Literal> {
        let inverted = left.is_inverted() != right.is_inverted();
        let [low, high] = sorted(left.node(), right.node());
        let known = if low == high {
            Literal::FALSE
        } else if low == Literal::FALSE.node() {
            high.literal()
        } else {
            self.gates.get(&Gate::Xor([low, high]))?.literal()
        };
        Some(known.inverted_if(inverted))
    }

    pub(crate) fn xor(&mut self, left: Literal, right: Literal) -> Literal {
        if let Some(known) = self.known_xor(left, right) {
            return known;
        }
        let inverted = left.is_inverted() != right.is_inverted();
        let [low, high] = sorted(left.node(), right.node());
        if let Some(Gate::Xor([first, second])) = self.gate(high) {
            if low == first {
                return second.literal().inverted_if(inverted);
            }
            if low == second {
                return first.literal().inverted_if(inverted);
            }
        }
        self.add_gate(Gate::Xor([low, high])).inverted_if(inverted)
    }

    pub(crate) fn mux(
        &mut self,
        select: Literal,
        when_true: Literal,
        when_false: Literal,
    ) -> Literal {
        if when_true == !when_false {
            return self.xor(select, when_false);
        }
        let taken = self.and(select, when_true);
        let other = self.and(!select, when_false);
        self.or(taken, other)
    }

    pub(crate) fn all(&mut self, inputs: Vec<Literal>) -> Literal {
        self.tree(inputs, Literal::TRUE, Self::and)
    }

    pub(crate) fn parity(&mut self, inputs: Vec<Literal>) -> Literal {
        self.tree(inputs, Literal::FALSE, Self::xor)
    }

    /// Joins the two earliest signals first.
    fn tree(
        &mut self,
        mut inputs: Vec<Literal>,
        empty: Literal,
        join: fn(&mut Self, Literal, Literal) -> Literal,
    ) -> Literal {
        inputs.sort_unstable();
        let entry = |network: &Self, literal: Literal| {
            Reverse((network.estimates[literal.node().index()], literal))
        };
        let entries = inputs.iter().map(|input| entry(self, *input));
        let mut pending: BinaryHeap<_> = entries.collect();
        while let Some(Reverse((_, first))) = pending.pop() {
            let Some(Reverse((_, second))) = pending.pop() else {
                return first;
            };
            let joined = join(self, first, second);
            pending.push(entry(self, joined));
        }
        empty
    }

    /// The conjunction of `one` and `other`, where the inputs of the gate behind
    /// `one` make it simpler.
    fn simplified(&mut self, one: Literal, other: Literal) -> Option<Literal> {
        let Some(Gate::And([first, second])) = self.gate(one.node()) else {
            return None;
        };
        if one.is_inverted() {
            if other == !first || other == !second {
                return Some(other);
            }
            if other == first {
                return Some(self.and(other, !second));
            }
            if other == second {
                return Some(self.and(other, !first));
            }
            return None;
        }
        if other == first || other == second {
            return Some(one);
        }
        if other == !first || other == !second {
            return Some(Literal::FALSE);
        }
        match self.gate(other.node()) {
            Some(Gate::And(inputs)) if !other.is_inverted() => inputs
                .iter()
                .any(|input| *input == !first || *input == !second)
                .then_some(Literal::FALSE),
            _ => None,
        }
    }

    /// The inputs of the XOR that the conjunction of the two is.
    fn xor_of(&self, left: Literal, right: Literal) -> Option<[Literal; 2]> {
        let neither = |literal: Literal| match self.gate(literal.node()) {
            Some(Gate::And(inputs)) if literal.is_inverted() => Some(inputs),
            _ => None,
        };
        let [first, second] = neither(left)?;
        let opposite = neither(right)?;
        (opposite == [!first, !second]).then_some([first, second])
    }

    fn add_gate(&mut self, gate: Gate) -> Literal {
        let id = self.push(Node::Gate(gate));
        self.gates.insert(gate, id);
        id.literal()
    }

    fn push(&mut self, node: Node) -> NodeId {
        let time = |id: NodeId| self.estimates[id.index()];
        let estimate = match &node {
            Node::Constant => Picoseconds(0),
            Node::Leaf(leaf) => self.settling(*leaf, time),
            Node::Front { source, .. } => time(source.node()),
            Node::Gate(gate) => {
                let [left, right] = gate.inputs();
                time(left).max(time(right)) + self.gate_delay
            }
        };
        self.estimates.push(estimate);
        let id =
            NodeId(u32::try_from(self.nodes.len()).expect("a network has fewer than 2^31 nodes"));
        self.nodes.push(node);
        self.origins.push(self.origin);
        id
    }
}

fn sorted<T: Ord + Copy>(one: T, other: T) -> [T; 2] {
    [one.min(other), one.max(other)]
}
