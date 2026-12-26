use crate::description::operator::Operator;
use crate::description::{
    nodes_of, Consumer, Datapath, Description, Node, NodeId, PathBit, PathWord, PortId,
    RegisterNode,
};
use crate::target::{Device, Footprint};

/// What a match prefers for a word that several parts of a cell can give. Constants
/// and the neighbour in the chain cost no routing, and a register saves logic. A part
/// that computes something is only worth it if the design has the operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Preference {
    Constant,
    Known,
    Chain,
    Register,
    OptionalRegister,
    Input,
    Computed,
}

/// The position of a pattern in the list of a matcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::passes) struct PatternId(pub(in crate::passes) usize);

/// A shape of a cell, prepared for matching.
#[derive(Debug)]
pub(in crate::passes) struct Pattern<'d> {
    pub(in crate::passes) description: &'d Description,
    pub(in crate::passes) shape: usize,
    pub(in crate::passes) datapath: &'d Datapath,
    /// The rarest operator, where a match starts. A cell of registers alone has none.
    pub(in crate::passes) anchor: Option<Anchor>,
    pub(in crate::passes) chain_input: Option<PortId>,
    pub(super) consumers: Vec<Vec<Consumer>>,
    /// See [`Datapath::order`].
    pub(super) order: Vec<usize>,
    preferences: Vec<Preference>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::passes) struct Anchor {
    pub(in crate::passes) node: NodeId,
    pub(in crate::passes) operator: Operator,
}

/// How the result of the anchor gets to another operator.
pub(in crate::passes) struct Way<'d> {
    /// The registers on the way that has most of them.
    pub(in crate::passes) registers: Vec<&'d RegisterNode>,
    /// The operand that it is there.
    pub(in crate::passes) position: usize,
}

impl<'d> Pattern<'d> {
    /// The patterns of the shapes that a device has.
    pub(in crate::passes) fn all(descriptions: &'d [Description], device: &Device) -> Vec<Self> {
        let patterns = descriptions.iter().flat_map(|description| {
            let shapes = 0..description.shapes.len();
            let shapes = shapes.filter(|shape| device.offers(&description.name, *shape));
            shapes.map(|shape| Self::new(description, shape))
        });
        patterns.collect()
    }

    fn new(description: &'d Description, shape: usize) -> Self {
        let datapath = &description.shapes[shape].datapath;
        let anchor = datapath.anchor();
        let anchor = anchor.map(|(node, operator)| Anchor { node, operator });
        let chain = description.chain.as_ref();
        let chain_input = chain.and_then(|chain| datapath.input(&chain.input));
        let nodes = (0..datapath.nodes.len()).map(NodeId);
        let preferences = nodes.map(|id| preference_of(datapath, chain_input, id));
        let preferences = preferences.collect();
        let mut consumers = datapath.consumers();
        for consumers in &mut consumers {
            let is_register = |at: NodeId| matches!(datapath.node(at), Node::Register(_));
            consumers.sort_by_key(|consumer| !is_register(consumer.node));
        }
        Self {
            description,
            shape,
            datapath,
            anchor,
            chain_input,
            consumers,
            order: datapath.order(),
            preferences,
        }
    }

    pub(in crate::passes) fn operator(&self) -> Option<Operator> {
        self.anchor.map(|anchor| anchor.operator)
    }

    pub(in crate::passes) fn start(&self) -> Anchor {
        self.anchor.expect("a match starts at an operator")
    }

    pub(in crate::passes) fn footprint(&self) -> Footprint {
        self.description.shapes[self.shape].footprint
    }

    /// The output that wires connect to the next cell.
    pub(super) fn chain_output(&self) -> Option<usize> {
        let chain = self.description.chain.as_ref()?;
        let mut outputs = self.datapath.outputs.iter();
        outputs.position(|output| output.name == chain.output)
    }

    /// How the anchor feeds the operator `to`, if no other operator comes first.
    pub(in crate::passes) fn way_to(&self, to: NodeId) -> Option<Way<'d>> {
        let ways = self.ways(self.start().node);
        let ways = ways.into_iter().filter_map(|(registers, end)| match end {
            Some(Consumer { node, position }) if node == to => Some(Way {
                registers,
                position,
            }),
            _ => None,
        });
        ways.reduce(
            |best, next| match next.registers.len() > best.registers.len() {
                true => next,
                false => best,
            },
        )
    }

    /// The registers between an operator and an output.
    pub(in crate::passes) fn registers_behind(&self, from: NodeId) -> Vec<&'d RegisterNode> {
        let ways = self.ways(from).into_iter();
        let ends = ways.filter_map(|(registers, end)| end.is_none().then_some(registers));
        ends.max_by_key(Vec::len).unwrap_or_default()
    }

    /// The ways from a node through registers and choices to the next operator or, with
    /// `None`, to an output.
    fn ways(&self, from: NodeId) -> Vec<(Vec<&'d RegisterNode>, Option<Consumer>)> {
        let mut ways = Vec::new();
        let mut open = vec![(from, Vec::new(), vec![from])];
        while let Some((at, registers, visited)) = open.pop() {
            if (self.free_outputs()).any(|(_, word)| nodes_of(word).eq([at])) {
                ways.push((registers.clone(), None));
            }
            for consumer in &self.consumers[at.0] {
                let mut registers = registers.clone();
                match self.datapath.node(consumer.node) {
                    Node::Operator { .. } => {
                        ways.push((registers, Some(*consumer)));
                        continue;
                    }
                    Node::Register(register) => registers.push(register),
                    Node::Choice(_) | Node::Input(_) => {}
                }
                if !visited.contains(&consumer.node) {
                    let visited = [visited.as_slice(), &[consumer.node]].concat();
                    open.push((consumer.node, registers, visited));
                }
            }
        }
        ways
    }

    pub(super) fn preference(
        &self,
        word: &PathWord,
        is_known: impl Fn(NodeId) -> bool,
    ) -> Preference {
        let nodes = nodes_of(word);
        let preferences = nodes.map(|id| match is_known(id) {
            true => Preference::Known,
            false => self.preferences[id.0],
        });
        preferences.max().unwrap_or(Preference::Constant)
    }

    /// The outputs that the design can read, which are all but that of the chain.
    pub(super) fn free_outputs(&self) -> impl Iterator<Item = (usize, &'d PathWord)> + use<'_, 'd> {
        let chain = self.description.chain.as_ref();
        let outputs = self.datapath.outputs.iter().enumerate();
        outputs
            .filter(move |(_, output)| chain.is_none_or(|chain| chain.output != output.name))
            .map(|(at, output)| (at, &output.word))
    }

    /// The bits of a word in the cell, looked up in the values of its nodes.
    pub(super) fn follow<T>(
        word: &PathWord,
        constant: impl Fn(bool) -> T,
        node: impl Fn(NodeId, usize) -> T,
    ) -> Vec<T> {
        let bits = word.iter().map(|bit| match bit {
            PathBit::Constant(level) => constant(*level),
            PathBit::Node { node: id, index } => node(*id, *index as usize),
        });
        bits.collect()
    }
}

fn preference_of(datapath: &Datapath, chain_input: Option<PortId>, id: NodeId) -> Preference {
    let computes = |id| {
        let cone = datapath.cone(id);
        let mut nodes = cone.iter().map(|id| datapath.node(*id));
        nodes.any(|node| matches!(node, Node::Operator { .. }))
    };
    match datapath.node(id) {
        Node::Input(port) if Some(*port) == chain_input => Preference::Chain,
        Node::Input(_) => Preference::Input,
        _ if computes(id) => Preference::Computed,
        Node::Register(_) => Preference::Register,
        Node::Choice(arms) => {
            let preferences = arms.iter().map(|arm| {
                let nodes = nodes_of(&arm.word);
                let preferences = nodes.map(|id| preference_of(datapath, chain_input, id));
                preferences.max().unwrap_or(Preference::Constant)
            });
            match preferences.min().unwrap_or(Preference::Constant) {
                Preference::Register => Preference::OptionalRegister,
                preference => preference,
            }
        }
        Node::Operator { .. } => unreachable!("an operator computes"),
    }
}
