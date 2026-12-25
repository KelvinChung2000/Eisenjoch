use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use super::super::map_memories::model::Clock;
use super::super::pins::{Condition, Data};
use super::chains::Chains;
use super::design::{Computed, Design, InFront, Levels, Load, Shown, Taken, Want, ZERO};
use super::library::{Pattern, Preference};
use crate::description::operator::Operator;
use crate::description::{
    Arm, Control, Domains, Effect, Level, Node, NodeId, PathBit, PathWord, PortBit, PortId,
    RegisterNode, Relation,
};
use crate::operation::{Operation, Value};
use crate::view::OpKind;
use crate::wiring::Bit;

/// How much of a design a match covers. A larger one is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Score {
    pub(super) operators: usize,
    pub(super) register_bits: usize,
    /// The nets that the routing has to bring to the cell, counted down.
    pub(super) spared_nets: i64,
}

/// What a match has settled about a cell so far, and what it still needs.
#[derive(Clone)]
pub(super) struct Draft<'d, 'm> {
    domains: Domains<'d>,
    /// The bits that the readers of each node need, for the nodes that are open.
    wanted: BTreeMap<NodeId, Wanted<'m>>,
    pub(super) inputs: BTreeMap<PortId, Rc<[Want<'m>]>>,
    pub(super) pins: BTreeMap<PortBit, Condition<'m>>,
    pub(super) clocks: BTreeMap<PortBit, Clock<'m>>,
    /// The bits that each register holds, for the registers that have a match.
    held: BTreeMap<NodeId, Vec<Want<'m>>>,
    /// The bits of the start parameters, by parameter and position.
    pub(super) starts: BTreeMap<(usize, u32), bool>,
    /// The operators in front of the anchor that the cell computes.
    pub(super) covered: Vec<Value<'m>>,
    /// The bits of the registers that the design does not need any more.
    pub(super) register_bits: usize,
    /// The cell in front of this one in the chain.
    pub(super) before: Option<usize>,
}

#[derive(Clone)]
struct Wanted<'m> {
    word: Rc<[Want<'m>]>,
    /// Whether the bits come from registers that have to stay in the design as well.
    is_copy: bool,
}

/// What the branches of a match can look up.
pub(super) struct Scene<'a, 'd, 'm> {
    pub(super) pattern: &'a Pattern<'d>,
    pub(super) design: &'a Design<'m>,
    /// What the nodes between the anchor and the output show.
    pub(super) known: &'a HashMap<NodeId, Rc<Shown<'m>>>,
    /// The registers on that way.
    pub(super) own: &'a Taken<'m>,
    /// The operators that belong to other cells.
    pub(super) is_claimed: &'a dyn Fn(Value<'m>) -> bool,
    pub(super) chain: ChainSource<'a, 'm>,
}

/// What can drive the input that wires connect to the cell before.
#[derive(Clone, Copy)]
pub(super) enum ChainSource<'a, 'm> {
    /// Nothing that is known yet.
    Unknown,
    /// One of the cells, for the cell of this number.
    Cells(&'a Chains<'m>, usize),
    Word(&'a [Bit<'m>]),
}

impl<'d, 'm> Draft<'d, 'm> {
    pub(super) fn new(pattern: &Pattern<'d>) -> Self {
        Self {
            domains: Domains::of(&pattern.description.options),
            wanted: BTreeMap::new(),
            inputs: BTreeMap::new(),
            pins: BTreeMap::new(),
            clocks: BTreeMap::new(),
            held: BTreeMap::new(),
            starts: BTreeMap::new(),
            covered: Vec::new(),
            register_bits: 0,
            before: None,
        }
    }

    pub(super) fn require(&mut self, relation: &'d Relation) -> bool {
        self.domains.require(relation)
    }

    pub(super) fn options(&self) -> Option<Vec<u8>> {
        self.domains.lowest()
    }

    /// Asks the nodes behind `word` for the bits. Returns `false` if two readers of a
    /// node need different ones, or if a constant is wrong.
    #[must_use]
    pub(super) fn want(&mut self, word: &PathWord, wants: &[Want<'m>], is_copy: bool) -> bool {
        let mut asked: BTreeMap<NodeId, Vec<(usize, &Data<'m>)>> = BTreeMap::new();
        for (bit, want) in word.iter().zip(wants) {
            let Some(want) = want else {
                continue;
            };
            match bit {
                PathBit::Constant(level) if *want == Data::Bit(Bit::Constant(*level)) => {}
                PathBit::Constant(_) => return false,
                PathBit::Node { node, index } => {
                    asked
                        .entry(*node)
                        .or_default()
                        .push((*index as usize, want));
                }
            }
        }
        for (node, asked) in asked {
            let known = self.wanted.get(&node);
            let is_copy = is_copy || known.is_some_and(|known| known.is_copy);
            let mut merged = known.map_or_else(Vec::new, |known| known.word.to_vec());
            for (index, want) in asked {
                if merged.len() <= index {
                    merged.resize(index + 1, None);
                }
                match &merged[index] {
                    None => merged[index] = Some(want.clone()),
                    Some(other) if other == want => {}
                    Some(_) => return false,
                }
            }
            let word = merged.into();
            self.wanted.insert(node, Wanted { word, is_copy });
        }
        true
    }

    pub(super) fn want_zero(&mut self, word: &PathWord) -> bool {
        let zeros = vec![Some(Data::Bit(ZERO)); word.len()];
        self.want(word, &zeros, false)
    }

    /// Gives the pins of a register what the registers of the design have. Returns
    /// `false` if the register lacks a control, or if a pin does something else already.
    #[must_use]
    pub(super) fn load(
        &mut self,
        node: &'d RegisterNode,
        load: &Load<'m>,
        levels: impl IntoIterator<Item = (usize, Levels)>,
    ) -> bool {
        let known = self.clocks.entry(node.clock).or_insert(load.clock);
        let is_same_edge = node.trigger == load.trigger && *known == load.clock;
        if !is_same_edge || !self.level(&node.active, load.clock.literal.active) {
            return false;
        }
        let always: Condition<'m> = vec![Vec::new()];
        let mut enable = (!load.enable.is_empty()).then(|| vec![load.enable.clone()]);
        let mut reset = load.reset.clone();
        let mut reset_levels = None;
        for Control { pin, effect } in &node.controls {
            let condition = match effect {
                Effect::Enable => {
                    let mut condition = enable.take().unwrap_or_else(|| always.clone());
                    if condition != always {
                        condition.extend(reset.iter().flatten().cloned());
                    }
                    condition
                }
                Effect::Reset {
                    levels,
                    is_asynchronous,
                } => match reset.take_if(|_| *is_asynchronous == load.is_asynchronous) {
                    Some(condition) => {
                        reset_levels = Some(levels);
                        condition
                    }
                    None => Condition::new(),
                },
            };
            if *self.pins.entry(*pin).or_insert_with(|| condition.clone()) != condition {
                return false;
            }
        }
        if enable.is_some() || reset.is_some() {
            return false;
        }
        levels.into_iter().all(|(index, wanted)| {
            let starts = wanted
                .start
                .is_none_or(|start| self.level(&node.start[index], start));
            let resets = match (reset_levels, wanted.reset) {
                (Some(levels), Some(reset)) => self.level(&levels[index], reset),
                _ => true,
            };
            starts && resets
        })
    }

    fn level(&mut self, level: &'d Level, wanted: bool) -> bool {
        match level {
            Level::Unknown => false,
            Level::Fixed(level) => *level == wanted,
            Level::Start { parameter, bit } => {
                let known = self.starts.entry((*parameter, *bit)).or_insert(wanted);
                *known == wanted
            }
            Level::Chosen { high, low } => self.require(if wanted { high } else { low }),
        }
    }

    pub(super) fn score(&self) -> Score {
        let nets = self.inputs.values().flat_map(|word| word.iter());
        let nets = nets.filter(|want| match want {
            None => false,
            Some(Data::Bit(bit)) => bit.constant().is_none(),
            Some(Data::Mux { .. }) => true,
        });
        Score {
            operators: self.covered.len(),
            register_bits: self.register_bits,
            spared_nets: -(nets.count() as i64),
        }
    }

    /// Finds the rest of the match, the best one where operands can change places.
    /// Returns `None` if the cell cannot give what is open.
    pub(super) fn complete(mut self, scene: &Scene<'_, 'd, 'm>) -> Option<Self> {
        let Scene {
            pattern,
            design,
            known,
            ..
        } = scene;
        loop {
            let open = self.wanted.keys().copied();
            let Some(id) = open.max_by_key(|id| pattern.order[id.0]) else {
                return self.is_consistent().then_some(self);
            };
            let wanted = self.wanted.remove(&id).expect("the node is open");
            if let Some(shown) = known.get(&id) {
                if !shows(shown, &wanted.word) {
                    return None;
                }
                continue;
            }
            match pattern.datapath.node(id) {
                Node::Input(port) if Some(*port) == pattern.chain_input => {
                    let is_zero =
                        |want: &Want<'m>| want.as_ref().is_none_or(|want| *want == Data::Bit(ZERO));
                    if wanted.word.iter().all(is_zero) {
                        continue;
                    }
                    match scene.chain {
                        ChainSource::Unknown => return None,
                        ChainSource::Cells(chains, cell) => {
                            self.before = Some(chains.before(cell, &wanted.word)?);
                        }
                        ChainSource::Word(word) => {
                            let mut wants = wanted.word.iter().zip(0..);
                            let is_there = wants.all(|(want, index)| match want {
                                None => true,
                                Some(Data::Bit(bit)) => word.get(index) == Some(bit),
                                Some(Data::Mux { .. }) => false,
                            });
                            if !is_there {
                                return None;
                            }
                            self.inputs.insert(*port, wanted.word);
                        }
                    }
                }
                Node::Input(port) => {
                    self.inputs.insert(*port, wanted.word);
                }
                Node::Choice(arms) => {
                    let is_known = |id: NodeId| known.contains_key(&id);
                    let ranked = arms.iter();
                    let ranked = ranked.map(|arm| (pattern.preference(&arm.word, is_known), arm));
                    let mut ranked: Vec<_> = ranked.collect();
                    ranked.sort_by_key(|(preference, _)| *preference);
                    let take = |(_, arm): &(Preference, &'d Arm)| {
                        let mut next = self.clone();
                        let fits = next.require(&arm.when)
                            && next.want(&arm.word, &wanted.word, wanted.is_copy);
                        fits.then(|| next.complete(scene))?
                    };
                    let computed = ranked
                        .partition_point(|(preference, _)| *preference < Preference::Computed);
                    let (plain, computed) = ranked.split_at(computed);
                    let plain = plain.iter().find_map(take);
                    return best(plain.into_iter().chain(computed.iter().filter_map(take)));
                }
                Node::Register(register) => {
                    let wanted = Wanted {
                        word: self.not_held(id, &wanted.word)?,
                        ..wanted
                    };
                    if wanted.word.iter().all(Option::is_none) {
                        continue;
                    }
                    let take = |front: InFront<'m>| {
                        let mut next = self.clone();
                        let fits = next.take_register(register, front, wanted.is_copy);
                        fits.then(|| next.complete(scene))?
                    };
                    let front = design.in_front(&wanted.word, scene.own, true)?;
                    let has_reset = front.load.reset.is_some();
                    return take(front).or_else(|| {
                        let front = has_reset
                            .then(|| design.in_front(&wanted.word, scene.own, false))
                            .flatten()?;
                        take(front)
                    });
                }
                Node::Operator {
                    operator,
                    operands,
                    width,
                } => {
                    let covered = (!wanted.is_copy)
                        .then(|| self.cover(scene, *operator, *width, &wanted.word))
                        .flatten();
                    let covered = covered.and_then(|(value, wants)| {
                        let mut next = self.clone();
                        next.covered.push(value);
                        next.assign(scene, *operator, operands, &wants)
                    });
                    return covered
                        .or_else(|| self.pass_through(scene, *operator, operands, &wanted.word));
                }
            }
        }
    }

    /// The bits that the register does not hold yet, or `None` if it holds other ones.
    /// A register that loads its own bits, as a row of stages does, is asked again.
    fn not_held(&mut self, id: NodeId, word: &[Want<'m>]) -> Option<Rc<[Want<'m>]>> {
        let held = self.held.entry(id).or_default();
        if held.len() < word.len() {
            held.resize(word.len(), None);
        }
        let open = held.iter_mut().zip(word).map(|(held, want)| match held {
            Some(_) if want.is_none() || held == want => Some(None),
            Some(_) => None,
            None => {
                held.clone_from(want);
                Some(want.clone())
            }
        });
        open.collect()
    }

    fn take_register(
        &mut self,
        register: &'d RegisterNode,
        front: InFront<'m>,
        is_copy: bool,
    ) -> bool {
        let levels = front.levels.iter().enumerate();
        let levels = levels.filter_map(|(index, levels)| Some((index, (*levels)?)));
        if !is_copy && !front.is_shared {
            self.register_bits += levels.clone().count();
        }
        self.load(register, &front.load, levels)
            && self.want(&register.data, &front.data, is_copy || front.is_shared)
    }

    /// The operator of the design that makes a word, if nothing else reads it.
    fn cover(
        &self,
        scene: &Scene<'_, 'd, 'm>,
        operator: Operator,
        width: u32,
        word: &[Want<'m>],
    ) -> Option<(Value<'m>, Vec<Vec<Want<'m>>>)> {
        let api = scene.design.api;
        let Some(Some(Data::Bit(Bit::Signal { value, index: 0 }))) = word.first() else {
            return None;
        };
        let operation: Operation<'m> = value.defining_operation(api)?;
        let is_same = Operator::of(&OpKind::read(operation)?) == Some(operator);
        if !is_same || (scene.is_claimed)(*value) {
            return None;
        }
        let needed = word.iter().rposition(Option::is_some)? + 1;
        let mut computed = Computed::read(api, operation, operator, width)?;
        let is_sole = |bit: Bit<'m>| {
            !scene.design.is_read(bit, scene.own)
                || scene.design.sole_operation(bit, scene.own).is_some()
        };
        if !shows(&computed.shown, word) || !Bit::all(api, *value).all(is_sole) {
            return None;
        }
        for operand in &mut computed.operands {
            operand[needed..].fill(None);
        }
        Some((*value, computed.operands))
    }

    /// Gives the operands of an operator to those of the cell, in the best order.
    pub(super) fn assign(
        self,
        scene: &Scene<'_, 'd, 'm>,
        operator: Operator,
        operands: &'d [PathWord],
        wants: &[Vec<Want<'m>>],
    ) -> Option<Self> {
        let orders = assignments(operator, operands.len(), wants.len());
        let completed = orders.into_iter().filter_map(|order| {
            let mut next = self.clone();
            let mut words = operands.iter().zip(&order);
            let fits = words.all(|(word, operand)| match operand {
                Some(operand) => next.want(word, &wants[*operand], false),
                None => next.want_zero(word),
            });
            fits.then(|| next.complete(scene))?
        });
        best(completed)
    }

    /// Lets the word pass an operator whose other operands are zero.
    fn pass_through(
        self,
        scene: &Scene<'_, 'd, 'm>,
        operator: Operator,
        operands: &'d [PathWord],
        word: &[Want<'m>],
    ) -> Option<Self> {
        let is_zero = word.iter().flatten().all(|want| *want == Data::Bit(ZERO));
        let passes = (0..operands.len()).filter(|position| is_zero || operator.passes(*position));
        let completed = passes.filter_map(|position| {
            let mut next = self.clone();
            let mut words = operands.iter().enumerate();
            let fits = words.all(|(at, operand)| match at == position && !is_zero {
                true => next.want(operand, word, false),
                false => next.want_zero(operand),
            });
            fits.then(|| next.complete(scene))?
        });
        match is_zero {
            true => completed.take(1).next(),
            false => best(completed),
        }
    }

    /// Whether no input needs the result of an operator that the cell computes.
    fn is_consistent(&self) -> bool {
        let mut inputs = self.inputs.values().flat_map(|word| word.iter());
        inputs.all(|want| match want {
            Some(Data::Bit(Bit::Signal { value, .. })) => !self.covered.contains(value),
            _ => true,
        })
    }
}

/// The first of the best drafts.
pub(super) fn best<'d, 'm>(drafts: impl Iterator<Item = Draft<'d, 'm>>) -> Option<Draft<'d, 'm>> {
    drafts.reduce(|best, next| match next.score() > best.score() {
        true => next,
        false => best,
    })
}

/// Whether each needed bit is one of those that the cell shows there.
fn shows<'m>(shown: &Shown<'m>, word: &[Want<'m>]) -> bool {
    let mut bits = word.iter().enumerate();
    bits.all(|(index, want)| match want {
        None => true,
        Some(Data::Bit(bit)) => shown.get(index).is_some_and(|shown| shown.contains(bit)),
        Some(Data::Mux { .. }) => false,
    })
}

/// The orders in which `count` operands can go to `places`, with `None` for a place
/// that stays free. An operator that does not commute has only its own order.
pub(super) fn assignments(
    operator: Operator,
    places: usize,
    count: usize,
) -> Vec<Vec<Option<usize>>> {
    if count > places {
        return Vec::new();
    }
    let own: Vec<_> = (0..places).map(|at| (at < count).then_some(at)).collect();
    if !operator.is_commutative() {
        return vec![own];
    }
    let mut orders = vec![Vec::new()];
    for _ in 0..places {
        let longer = orders.iter().flat_map(|order: &Vec<Option<usize>>| {
            let mut left = own.clone();
            for used in order {
                let at = left.iter().position(|operand| operand == used);
                left.remove(at.expect("an order takes each operand once"));
            }
            left.dedup();
            left.into_iter()
                .map(|operand| [order.as_slice(), &[operand]].concat())
        });
        orders = longer.collect();
    }
    orders
}
