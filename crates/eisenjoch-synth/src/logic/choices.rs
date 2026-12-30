use super::{sorted, Gate, Literal, Network, Node, NodeId};

/// Another gate that gives a node or its complement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub(super) gate: Gate,
    pub(super) inverted: bool,
}

/// What became of the nodes of a network in another one with the same functions.
pub(super) struct Trace(Vec<Option<Literal>>);

impl Trace {
    pub(super) fn none(nodes: usize) -> Self {
        Self(vec![None; nodes])
    }

    pub(super) fn insert(&mut self, id: NodeId, literal: Literal) {
        self.0[id.index()] = Some(literal);
    }

    /// Returns `None` if the other network does not have the node.
    pub(super) fn follow(&self, literal: Literal) -> Option<Literal> {
        let found = self.0[literal.node().index()]?;
        Some(found.inverted_if(literal.is_inverted()))
    }

    pub(super) fn then(&self, next: &Self) -> Self {
        let literals = self.0.iter();
        let literals = literals.map(|literal| literal.and_then(|literal| next.follow(literal)));
        Self(literals.collect())
    }
}

/// A network with the same functions as another one.
pub(super) struct Variant {
    pub(super) network: Network,
    pub(super) trace: Trace,
}

impl Variant {
    /// This variant of a network that is a variant itself.
    pub(super) fn after(self, trace: &Trace) -> Self {
        Self {
            trace: trace.then(&self.trace),
            ..self
        }
    }
}

/// The nodes of a variant, as far as the result has them.
struct Placement<'v> {
    network: &'v Network,
    literals: Vec<Option<Literal>>,
    /// Whether a node stands for one of the original network, which decides its place.
    is_traced: Vec<bool>,
}

impl Network {
    /// This network with the gates of the variants as choices. A choice whose inputs come
    /// after the node is left out, so the gates have no loops.
    pub(super) fn with_choices(&self, variants: &[Variant]) -> (Self, Trace) {
        let mut result = self.without_nodes();
        let mut own = Trace::none(self.len());
        let mut placements: Vec<_> = variants.iter().map(Placement::of).collect();
        for id in self.ids() {
            result.set_origin(self.origin(id));
            let traces = variants
                .iter()
                .map(|variant| variant.trace.follow(id.literal()));
            let follow = |literal| own.follow(literal);
            let literal = match self.node(id) {
                Node::Constant => Literal::FALSE,
                Node::Leaf(leaf) => {
                    let paths = self.paths(*leaf).iter();
                    let sources = paths.map(|path| follow(path.source.literal()));
                    let sources = sources.collect::<Option<Vec<_>>>();
                    let sources = sources.expect("each leaf comes after its sources");
                    result.copy_leaf(self, *leaf, &sources)
                }
                Node::Front { source, max_inputs } => {
                    let source = follow(*source);
                    let source = source.expect("each front comes after its source");
                    result.front(source, *max_inputs)
                }
                Node::Gate(gate) => {
                    let choices = placements.iter_mut().zip(traces.clone());
                    let choices = choices
                        .filter_map(|(placement, trace)| placement.choice(&mut result, trace?));
                    let choices: Vec<_> = choices.collect();
                    let copy = gate.map(follow);
                    let copy = copy.expect("each gate comes after its two inputs");
                    let node = result.node_of(copy.gate);
                    for choice in choices {
                        result.add_choice(node.node(), choice);
                    }
                    node.inverted_if(copy.inverted)
                }
            };
            own.insert(id, literal);
            for (placement, trace) in placements.iter_mut().zip(traces) {
                if let Some(trace) = trace {
                    let place = &mut placement.literals[trace.node().index()];
                    place.get_or_insert(literal.inverted_if(trace.is_inverted()));
                }
            }
        }
        for root in self.roots() {
            let literal = own.follow(root.literal);
            result.add_root(literal.expect("the result has each node"), root.end);
        }
        (result, own)
    }

    fn node_of(&mut self, gate: Gate) -> Literal {
        match self.gates.get(&gate) {
            Some(id) => id.literal(),
            None => self.add_gate(gate),
        }
    }

    fn add_choice(&mut self, id: NodeId, choice: Choice) {
        let [left, right] = choice.gate.inputs();
        if self.gate(id) != Some(choice.gate) && left < id && right < id {
            let choices = self.choices.entry(id).or_default();
            if !choices.contains(&choice) {
                choices.push(choice);
            }
        }
    }

    pub(super) fn choices(&self, id: NodeId) -> &[Choice] {
        self.choices.get(&id).map_or(&[], Vec::as_slice)
    }
}

impl<'v> Placement<'v> {
    fn of(variant: &'v Variant) -> Self {
        let network = &variant.network;
        let mut literals = vec![None; network.len()];
        literals[0] = Some(Literal::FALSE);
        let mut is_traced = vec![false; network.len()];
        for literal in variant.trace.0.iter().flatten() {
            is_traced[literal.node().index()] = true;
        }
        Self {
            network,
            literals,
            is_traced,
        }
    }

    fn literal(&self, literal: Literal) -> Option<Literal> {
        let found = self.literals[literal.node().index()]?;
        Some(found.inverted_if(literal.is_inverted()))
    }

    /// The gate behind `literal`, if the result has all of its inputs or can get them.
    fn choice(&mut self, result: &mut Network, literal: Literal) -> Option<Choice> {
        let gate = self.network.gate(literal.node())?;
        for input in gate.inputs() {
            self.place(result, input)?;
        }
        let choice = gate.map(|input| self.literal(input))?;
        Some(Choice {
            inverted: choice.inverted != literal.is_inverted(),
            ..choice
        })
    }

    /// Adds a node and the gates behind it, or returns `None` if the original network has yet
    /// to place one of them.
    fn place(&mut self, result: &mut Network, start: NodeId) -> Option<()> {
        let mut pending = vec![start];
        while let Some(id) = pending.last().copied() {
            if self.literals[id.index()].is_some() {
                pending.pop();
                continue;
            }
            if self.is_traced[id.index()] {
                return None;
            }
            let gate = self.network.gate(id)?;
            let inputs = gate.inputs().into_iter();
            let missing = inputs.filter(|input| self.literals[input.index()].is_none());
            let missing: Vec<_> = missing.collect();
            if missing.is_empty() {
                let choice = gate.map(|input| self.literal(input))?;
                let node = result.node_of(choice.gate);
                self.literals[id.index()] = Some(node.inverted_if(choice.inverted));
                pending.pop();
            }
            pending.extend(missing);
        }
        Some(())
    }
}

impl Gate {
    /// The gate with other inputs, or `None` if it would not need both of them.
    fn map(self, literal: impl Fn(Literal) -> Option<Literal>) -> Option<Choice> {
        let [left, right] = self.literals().map(literal);
        let (left, right) = (left?, right?);
        let constant = Literal::FALSE.node();
        let nodes = [left.node(), right.node()];
        if nodes[0] == nodes[1] || nodes.contains(&constant) {
            return None;
        }
        Some(match self {
            Self::And(_) => Choice {
                gate: Self::And(sorted(left, right)),
                inverted: false,
            },
            Self::Xor(_) => Choice {
                gate: Self::Xor(sorted(nodes[0], nodes[1])),
                inverted: left.is_inverted() != right.is_inverted(),
            },
        })
    }
}
