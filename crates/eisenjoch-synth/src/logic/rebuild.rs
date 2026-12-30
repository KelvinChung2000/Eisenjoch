use super::choices::Trace;
use super::{Gate, LeafId, Literal, Network, Node, NodeId, Path, Root};
use crate::target::Picoseconds;

/// What becomes of the trees of equal gates.
#[derive(Clone, Copy)]
pub(super) enum Trees {
    Balanced,
    Kept,
}

impl Network {
    pub(super) fn slowest(&self) -> Picoseconds {
        let settled = |root: &Root| {
            root.end
                .of_path(self.estimates[root.literal.node().index()])
        };
        self.roots.iter().map(settled).max().unwrap_or_default()
    }

    /// The latest time for each node that does not delay the slowest path.
    pub(super) fn required(&self) -> Vec<Picoseconds> {
        let limit = self.slowest();
        let mut required = vec![Picoseconds(u64::MAX); self.nodes.len()];
        for root in &self.roots {
            let root_node = &mut required[root.literal.node().index()];
            *root_node = (*root_node).min(root.end.required(limit));
        }
        for id in self.ids().rev() {
            let time = required[id.index()];
            match self.node(id) {
                Node::Constant => {}
                Node::Leaf(leaf) => {
                    for path in self.paths(*leaf) {
                        let source = &mut required[path.source.index()];
                        *source = (*source).min(time.saturating_sub(path.delay));
                    }
                }
                Node::Front { source, .. } => {
                    let source = &mut required[source.node().index()];
                    *source = (*source).min(time);
                }
                Node::Gate(gate) => {
                    for input in gate.inputs() {
                        let input = &mut required[input.index()];
                        *input = (*input).min(time.saturating_sub(self.gate_delay));
                    }
                }
            }
        }
        required
    }

    /// An empty network whose leaves will be those of this one.
    pub(super) fn without_nodes(&self) -> Self {
        Self {
            leaves: self.leaves.clone(),
            ..Self::new(self.gate_delay)
        }
    }

    /// Adds a leaf of the network that this one started from. `sources` are the
    /// literals at the starts of its paths.
    pub(super) fn copy_leaf(
        &mut self,
        original: &Self,
        leaf: LeafId,
        sources: &[Literal],
    ) -> Literal {
        let first = self.paths.len();
        let paths = sources.iter().zip(original.paths(leaf));
        self.paths.extend(paths.map(|(source, path)| Path {
            source: source.node(),
            ..*path
        }));
        self.leaves[leaf.index()].paths = first..self.paths.len();
        let node = self.push(Node::Leaf(leaf));
        self.leaves[leaf.index()].node = node;
        node.literal()
    }

    pub(super) fn estimate(&self, literal: Literal) -> Picoseconds {
        self.estimates[literal.node().index()]
    }

    /// The network that the roots need, where `resolve` gives the literal that stands
    /// for another one. Balances the trees of gates.
    pub(super) fn rebuilt(&self, resolve: impl Fn(Literal) -> Literal) -> Self {
        self.traced(resolve, Trees::Balanced).0
    }

    /// Also returns what became of the nodes.
    pub(super) fn traced(
        &self,
        resolve: impl Fn(Literal) -> Literal,
        trees: Trees,
    ) -> (Self, Trace) {
        let mut readers = vec![0_u32; self.nodes.len()];
        let mut pending: Vec<_> = self.roots.iter().map(|root| root.literal).collect();
        while let Some(literal) = pending.pop() {
            let id = resolve(literal).node();
            readers[id.index()] += 1;
            if readers[id.index()] == 1 {
                pending.extend(self.sources(id).map(NodeId::literal));
            }
        }
        let mut result = self.without_nodes();
        let mut trace = Trace::none(self.nodes.len());
        trace.insert(NodeId(0), Literal::FALSE);
        let roots = self.roots.iter().map(|root| root.literal);
        let leaves = self.leaves.iter().map(|leaf| leaf.node.literal());
        for start in roots.chain(leaves) {
            let mut pending = vec![resolve(start).node()];
            while let Some(id) = pending.last().copied() {
                if trace.follow(id.literal()).is_some() {
                    pending.pop();
                    continue;
                }
                let inputs: Vec<_> = match self.node(id) {
                    Node::Constant => Vec::new(),
                    Node::Leaf(leaf) => {
                        let sources = self.paths(*leaf).iter();
                        sources.map(|path| resolve(path.source.literal())).collect()
                    }
                    Node::Front { source, .. } => vec![resolve(*source)],
                    Node::Gate(gate) => match trees {
                        Trees::Balanced => self.tree_inputs(*gate, &readers, &resolve),
                        Trees::Kept => gate.literals().map(&resolve).to_vec(),
                    },
                };
                let missing = inputs
                    .iter()
                    .filter(|input| trace.follow(**input).is_none());
                let missing: Vec<_> = missing.map(|input| input.node()).collect();
                if !missing.is_empty() {
                    pending.extend(missing);
                    continue;
                }
                let mut inputs = inputs.iter().map(|input| {
                    let literal = trace.follow(*input);
                    literal.expect("no input is missing")
                });
                result.origin = self.origin(id);
                let literal = match self.node(id) {
                    Node::Constant => Literal::FALSE,
                    Node::Leaf(leaf) => result.copy_leaf(self, *leaf, &inputs.collect::<Vec<_>>()),
                    Node::Front { max_inputs, .. } => {
                        let source = inputs.next().expect("a front has a source");
                        result.front(source, *max_inputs)
                    }
                    Node::Gate(Gate::And(_)) => result.all(inputs.collect()),
                    Node::Gate(Gate::Xor(_)) => result.parity(inputs.collect()),
                };
                trace.insert(id, literal);
                pending.pop();
            }
        }
        result.roots = self
            .roots
            .iter()
            .map(|root| {
                let literal = trace.follow(resolve(root.literal));
                Root {
                    literal: literal.expect("each root has a literal"),
                    ..*root
                }
            })
            .collect();
        (result, trace)
    }

    /// The inputs of the largest tree of equal gates at `gate` whose inner gates have
    /// no other reader.
    fn tree_inputs(
        &self,
        gate: Gate,
        readers: &[u32],
        resolve: &impl Fn(Literal) -> Literal,
    ) -> Vec<Literal> {
        let is_and = matches!(gate, Gate::And(_));
        let mut pending = gate.literals().to_vec();
        let mut inputs = Vec::new();
        while let Some(literal) = pending.pop() {
            let literal = resolve(literal);
            let inner = self.gate(literal.node());
            let inner = inner.filter(|inner| {
                let is_equal = match inner {
                    Gate::And(_) => is_and && !literal.is_inverted(),
                    Gate::Xor(_) => !is_and,
                };
                is_equal && readers[literal.node().index()] == 1
            });
            match inner {
                Some(inner) => {
                    let inverted = !is_and && literal.is_inverted();
                    let mut inner = inner.literals();
                    inner[0] = inner[0].inverted_if(inverted);
                    pending.extend(inner);
                }
                None => inputs.push(literal),
            }
        }
        inputs
    }
}
