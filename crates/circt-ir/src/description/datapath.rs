use std::collections::{BTreeMap, BTreeSet};

use super::operator::Operator;
use super::options::Relation;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct NodeId(pub(crate) usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PortId(pub(crate) usize);

/// A bit inside a cell, behind all wiring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PathBit {
    Constant(bool),
    Node { node: NodeId, index: u32 },
}

pub(crate) type PathWord = Vec<PathBit>;

/// What a cell computes, as a graph of values whose width is free.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Datapath {
    pub(crate) inputs: Vec<InputPort>,
    pub(crate) outputs: Vec<OutputPort>,
    pub(crate) nodes: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InputPort {
    pub(crate) name: String,
    pub(crate) width: u32,
    pub(crate) role: Role,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutputPort {
    pub(crate) name: String,
    pub(crate) word: PathWord,
}

/// What an input does. A control has the level that makes it act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Data,
    Clock,
    Enable { active: bool },
    Reset { active: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    Input(PortId),
    Operator {
        operator: Operator,
        operands: Vec<PathWord>,
        width: u32,
    },
    /// A mux that options control.
    Choice(Vec<Arm>),
    Register(RegisterNode),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Arm {
    pub(crate) when: Relation,
    pub(crate) word: PathWord,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RegisterNode {
    pub(crate) trigger: Trigger,
    pub(crate) clock: PortBit,
    /// The level of the clock that makes the register load, or whose start does.
    pub(crate) active: Level,
    /// The controls, the one that outranks the others first.
    pub(crate) controls: Vec<Control>,
    pub(crate) data: PathWord,
    pub(crate) start: Vec<Level>,
}

/// When the clock makes a register load.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Trigger {
    /// At the edge that starts its active level.
    Edge,
    /// All the time that it is active, as in a latch.
    Level,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Control {
    pub(crate) pin: PortBit,
    pub(crate) effect: Effect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// The register loads its data.
    Enable,
    Reset {
        levels: Vec<Level>,
        is_asynchronous: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PortBit {
    pub(crate) port: PortId,
    pub(crate) index: u32,
}

/// A level that is fixed in the cell, or that a parameter or an option sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Unknown,
    Fixed(bool),
    /// A bit of a parameter that sets the start of registers.
    Start {
        parameter: usize,
        bit: u32,
    },
    /// The options choose it.
    Chosen {
        high: Relation,
        low: Relation,
    },
}

/// A place that reads the bits of a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Consumer {
    pub(crate) node: NodeId,
    /// The operand of an operator or the arm of a choice.
    pub(crate) position: usize,
}

impl Node {
    pub(crate) fn words(&self) -> &[PathWord] {
        match self {
            Self::Input(_) | Self::Choice(_) => &[],
            Self::Operator { operands, .. } => operands,
            Self::Register(register) => std::slice::from_ref(&register.data),
        }
    }

    /// The words that the node reads.
    pub(crate) fn sources(&self) -> impl Iterator<Item = &PathWord> {
        let arms = match self {
            Self::Choice(arms) => arms.as_slice(),
            _ => &[],
        };
        self.words().iter().chain(arms.iter().map(|arm| &arm.word))
    }
}

impl Datapath {
    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0]
    }

    pub(crate) fn width(&self, id: NodeId) -> u32 {
        match self.node(id) {
            Node::Input(port) => self.inputs[port.0].width,
            Node::Operator { width, .. } => *width,
            Node::Choice(arms) => arms[0].word.len() as u32,
            Node::Register(register) => register.data.len() as u32,
        }
    }

    pub(crate) fn input(&self, name: &str) -> Option<PortId> {
        let mut inputs = self.inputs.iter();
        inputs.position(|input| input.name == name).map(PortId)
    }

    /// The rarest operator, where a match starts.
    pub(crate) fn anchor(&self) -> Option<(NodeId, Operator)> {
        let operators = self.nodes.iter().enumerate();
        let operators = operators.filter_map(|(at, node)| match node {
            Node::Operator { operator, .. } => Some((NodeId(at), *operator)),
            _ => None,
        });
        operators.reduce(|best, next| match next.1.rarity() > best.1.rarity() {
            true => next,
            false => best,
        })
    }

    pub(crate) fn multiplies(&self) -> bool {
        matches!(self.anchor(), Some((_, Operator::Mul)))
    }

    pub(crate) fn consumers(&self) -> Vec<Vec<Consumer>> {
        let mut consumers = vec![Vec::new(); self.nodes.len()];
        for (at, node) in self.nodes.iter().enumerate() {
            for (position, word) in node.sources().enumerate() {
                for source in nodes_of(word) {
                    consumers[source.0].push(Consumer {
                        node: NodeId(at),
                        position,
                    });
                }
            }
        }
        consumers
    }

    /// A number for each node that is above those of the nodes that it reads, but for
    /// the paths from the output of a register back to it.
    pub(crate) fn order(&self) -> Vec<usize> {
        let mut order = vec![None; self.nodes.len()];
        let mut visited = vec![false; self.nodes.len()];
        let mut next = 0;
        let ends = self
            .outputs
            .iter()
            .flat_map(|output| nodes_of(&output.word));
        for end in ends {
            self.number(end, &mut visited, &mut order, &mut next);
        }
        order.into_iter().map(Option::unwrap_or_default).collect()
    }

    fn number(
        &self,
        id: NodeId,
        visited: &mut [bool],
        order: &mut [Option<usize>],
        next: &mut usize,
    ) {
        if std::mem::replace(&mut visited[id.0], true) {
            return;
        }
        for source in self.node(id).sources().flat_map(nodes_of) {
            self.number(source, visited, order, next);
        }
        order[id.0] = Some(*next);
        *next += 1;
    }

    /// The nodes that `start` depends on.
    pub(crate) fn cone(&self, start: NodeId) -> BTreeSet<NodeId> {
        let mut cone = BTreeSet::new();
        let mut open = vec![start];
        while let Some(id) = open.pop() {
            if cone.insert(id) {
                open.extend(self.node(id).sources().flat_map(nodes_of));
            }
        }
        cone
    }

    /// The bits that the words of the nodes take from the input `port` for their lowest
    /// one.
    pub(crate) fn offsets(&self, port: PortId) -> BTreeSet<u32> {
        let words = self.nodes.iter().flat_map(Node::sources);
        let lowest = words.filter_map(|word| match word.first()? {
            PathBit::Node { node, index } if *self.node(*node) == Node::Input(port) => Some(*index),
            _ => None,
        });
        lowest.collect()
    }

    pub(super) fn levels_mut(&mut self) -> impl Iterator<Item = &mut Level> {
        let registers = self.nodes.iter_mut().filter_map(|node| match node {
            Node::Register(register) => Some(register),
            _ => None,
        });
        registers.flat_map(|register| {
            let controls = register.controls.iter_mut();
            let resets = controls.filter_map(|control| match &mut control.effect {
                Effect::Reset { levels, .. } => Some(levels),
                Effect::Enable => None,
            });
            register.start.iter_mut().chain(resets.flatten())
        })
    }
}

/// The nodes of which a word has bits, each once.
pub(crate) fn nodes_of(word: &PathWord) -> impl Iterator<Item = NodeId> {
    let nodes = word.iter().filter_map(|bit| match bit {
        PathBit::Node { node, index } => Some((*node, *index)),
        PathBit::Constant(_) => None,
    });
    nodes.collect::<BTreeMap<_, _>>().into_keys()
}
