use std::ops::Not;

use super::cut::Cut;
use super::recipe::{Cookbook, Function, Recipe, Term, INPUTS};
use super::{Gate, Literal, Network, Node, NodeId};
use crate::target::Picoseconds;

/// The cuts of each gate that the pass tries to compute with other gates.
const CUTS_FOR_EACH_NODE: usize = 24;
/// The gates that a shorter path may cost at one node.
const GATES_FOR_DELAY: u32 = 3;
/// The part of the slowest path by which a pass tries to shorten it.
const DELAY_STEP: u64 = 3;
/// A cone with more gates is not worth its time.
const MAX_CONE: usize = 64;

/// What a pass may trade.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Goal {
    /// Fewer gates.
    Gates,
    /// Fewer gates or other ones, which gives later passes other structures to improve.
    Structures,
    /// Shorter paths, for more gates.
    Delay,
}

/// Replaces gates by functions of the same signals that need fewer gates, but not
/// where this makes the slowest path longer.
pub(super) struct Resynthesis {
    network: Network,
    /// The gates and roots that read each node. A node without readers is dead.
    readers: Vec<u32>,
    replacements: Vec<Option<Literal>>,
    /// Empty for a node that has no cuts yet.
    cuts: Vec<Vec<Cut>>,
}

/// A signal of a structure that exists only in part.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Draft {
    Existing(Literal),
    New { index: usize, inverted: bool },
}

impl Draft {
    fn inverted_if(self, change: bool) -> Self {
        match self {
            Self::Existing(literal) => Self::Existing(literal.inverted_if(change)),
            Self::New { index, inverted } => Self::New {
                index,
                inverted: inverted != change,
            },
        }
    }
}

/// The gates that a structure adds to a network.
struct Estimate {
    known: Vec<(Function, Draft, Picoseconds)>,
    gates: u32,
}

impl Resynthesis {
    pub(super) fn of(network: &Network) -> Self {
        let count = network.len();
        let mut readers = vec![0; count];
        for root in network.roots() {
            readers[root.literal.node().index()] += 1;
        }
        for id in network.ids().rev() {
            if readers[id.index()] > 0 {
                for input in network.gate(id).into_iter().flat_map(Gate::inputs) {
                    readers[input.index()] += 1;
                }
            }
        }
        Self {
            network: network.clone(),
            readers,
            replacements: vec![None; count],
            cuts: vec![Vec::new(); count],
        }
    }

    pub(super) fn run(mut self, cookbook: &mut Cookbook, goal: Goal) -> Network {
        let required = self.network.required();
        let aim = Picoseconds(self.network.slowest().0 / DELAY_STEP);
        for id in self.network.ids().take(required.len()) {
            if let Node::Leaf(leaf) = *self.network.node(id) {
                let times = |source: NodeId| {
                    let source = self.resolve(source.literal()).node();
                    self.network.estimates[source.index()]
                };
                self.network.estimates[id.index()] = self.network.settling(leaf, times);
                continue;
            }
            let Some(gate) = self.network.gate(id) else {
                continue;
            };
            if self.readers[id.index()] == 0 {
                continue;
            }
            self.network.set_origin(self.network.origin(id));
            let present = match gate {
                Gate::And(inputs) => {
                    let [left, right] = inputs.map(|input| self.resolve(input));
                    self.network.and(left, right)
                }
                Gate::Xor(inputs) => {
                    let [left, right] = inputs.map(|input| self.resolve(input.literal()));
                    self.network.xor(left, right)
                }
            };
            self.grow();
            self.replace(id, present);
            let present = self.resolve(present).node();
            if self.network.gate(present).is_none() {
                continue;
            }
            let required = required[id.index()];
            let is_late = self.network.estimates[present.index()] > required.saturating_sub(aim);
            if goal != Goal::Delay || is_late {
                self.improve(present, required, cookbook, goal);
            }
        }
        self.into_network()
    }

    fn grow(&mut self) {
        let count = self.network.len();
        self.readers.resize(count, 0);
        self.replacements.resize(count, None);
        self.cuts.resize(count, Vec::new());
    }

    fn resolve(&self, mut literal: Literal) -> Literal {
        while let Some(next) = self.replacements[literal.node().index()] {
            literal = next.inverted_if(literal.is_inverted());
        }
        literal
    }

    fn inputs(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let inputs = self.network.gate(id).into_iter().flat_map(Gate::inputs);
        inputs.map(|input| self.resolve(input.literal()).node())
    }

    /// Adds `count` readers. Returns the gates that this brings back to life.
    fn claim(&mut self, id: NodeId, count: u32) -> u32 {
        let mut pending = vec![(id, count)];
        let mut gates = 0;
        while let Some((id, count)) = pending.pop() {
            let readers = &mut self.readers[id.index()];
            *readers += count;
            if *readers == count {
                gates += u32::from(self.network.gate(id).is_some());
                pending.extend(self.inputs(id).map(|input| (input, 1)));
            }
        }
        gates
    }

    /// Removes `count` readers. Returns the gates that die.
    fn release(&mut self, id: NodeId, count: u32) -> u32 {
        let mut pending = vec![(id, count)];
        let mut gates = 0;
        while let Some((id, count)) = pending.pop() {
            let readers = &mut self.readers[id.index()];
            *readers -= count;
            if *readers == 0 {
                gates += u32::from(self.network.gate(id).is_some());
                pending.extend(self.inputs(id).map(|input| (input, 1)));
            }
        }
        gates
    }

    fn replace(&mut self, old: NodeId, new: Literal) {
        let new = self.resolve(new);
        if new.node() == old {
            return;
        }
        let readers = self.readers[old.index()];
        self.claim(new.node(), readers);
        self.release(old, readers);
        self.replacements[old.index()] = Some(new);
    }

    fn cuts_of(&mut self, id: NodeId) -> Vec<Cut> {
        if self.cuts[id.index()].is_empty() {
            let mut kept: Vec<Cut> = Vec::with_capacity(CUTS_FOR_EACH_NODE + 1);
            let inputs: Vec<_> = self.inputs(id).collect();
            if let [left, right] = inputs[..] {
                let [left, right] = [left, right].map(|input| self.cuts_of(input));
                for one in &left {
                    for other in &right {
                        let Some(cut) = one.union(other, INPUTS) else {
                            continue;
                        };
                        if kept.iter().any(|old| old.is_within(&cut)) {
                            continue;
                        }
                        kept.retain(|old| !cut.is_within(old));
                        let place = kept.partition_point(|old| old.size() <= cut.size());
                        if place < CUTS_FOR_EACH_NODE {
                            kept.insert(place, cut);
                            kept.truncate(CUTS_FOR_EACH_NODE);
                        }
                    }
                }
            }
            kept.push(Cut::of(id));
            self.cuts[id.index()] = kept;
        }
        self.cuts[id.index()].clone()
    }

    fn improve(&mut self, id: NodeId, required: Picoseconds, cookbook: &mut Cookbook, goal: Goal) {
        let present = self.network.estimates[id.index()];
        let limit = match goal {
            Goal::Delay => present.saturating_sub(self.network.gate_delay),
            _ => required.max(present),
        };
        let mut best: Option<(i64, Picoseconds, Function, Recipe, bool, Cut)> = None;
        for cut in self.cuts_of(id) {
            if cut.leaves() == [id] {
                continue;
            }
            let Some(function) = self.function(id, &cut) else {
                continue;
            };
            let Term { function, inverted } = function.term();
            for leaf in cut.leaves() {
                self.claim(*leaf, 1);
            }
            let readers = self.readers[id.index()];
            let freed = self.release(id, readers);
            for recipe in cookbook.choices(function) {
                let budget = match goal {
                    Goal::Gates => freed - 1,
                    Goal::Structures => freed,
                    Goal::Delay => freed + GATES_FOR_DELAY,
                };
                let budget = match &best {
                    Some(best) if goal != Goal::Delay => {
                        budget.min((i64::from(freed) - best.0) as u32)
                    }
                    _ => budget,
                };
                let Some((gates, time)) = self.estimate(function, recipe, &cut, cookbook, budget)
                else {
                    continue;
                };
                let gain = i64::from(freed) - i64::from(gates);
                let is_better = best.as_ref().is_none_or(|best| match goal {
                    Goal::Delay => (time, -gain) < (best.1, -best.0),
                    _ => (-gain, time) < (-best.0, best.1),
                });
                if time <= limit && is_better {
                    best = Some((gain, time, function, recipe, inverted, cut));
                }
            }
            self.claim(id, readers);
            for leaf in cut.leaves() {
                self.release(*leaf, 1);
            }
        }
        if let Some((_, _, function, recipe, inverted, cut)) = best {
            let literal = self.build(function, recipe, &cut, cookbook);
            self.replace(id, literal.inverted_if(inverted));
        }
    }

    /// The function of `root` in terms of the leaves of `cut`. Returns `None` if a
    /// replacement moved the cone away from the leaves.
    fn function(&self, root: NodeId, cut: &Cut) -> Option<Function> {
        let leaves = cut.leaves().iter().copied();
        let mut known: Vec<_> = leaves.zip((0..).map(Function::input)).collect();
        let mut pending = vec![root];
        while let Some(id) = pending.last().copied() {
            let find = |id: NodeId| known.iter().find(|(node, _)| *node == id);
            if find(id).is_some() {
                pending.pop();
                continue;
            }
            let value = |literal: Literal| {
                let literal = self.resolve(literal);
                match find(literal.node()) {
                    Some((_, function)) => Ok(function.inverted_if(literal.is_inverted())),
                    None => Err(literal.node()),
                }
            };
            let gate = self.network.gate(id)?;
            let literals = match gate {
                Gate::And(inputs) => inputs,
                Gate::Xor(inputs) => inputs.map(NodeId::literal),
            };
            let function = match literals.map(value) {
                [Ok(left), Ok(right)] => match gate {
                    Gate::And(_) => left.and(right),
                    Gate::Xor(_) => left.xor(right),
                },
                missing => {
                    pending.extend(missing.into_iter().filter_map(Result::err));
                    if known.len() + pending.len() > MAX_CONE {
                        return None;
                    }
                    continue;
                }
            };
            known.push((id, function));
        }
        let root = known.iter().find(|(node, _)| *node == root);
        root.map(|(_, function)| *function)
    }

    /// The gates that a recipe adds and when it settles, or `None` for more gates
    /// than `budget`.
    fn estimate(
        &self,
        function: Function,
        recipe: Recipe,
        cut: &Cut,
        cookbook: &mut Cookbook,
        budget: u32,
    ) -> Option<(u32, Picoseconds)> {
        let leaves = cut.leaves().iter().enumerate();
        let mut estimate = Estimate {
            known: leaves
                .map(|(input, leaf)| {
                    let time = self.network.estimates[leaf.index()];
                    (
                        Function::input(input),
                        Draft::Existing(leaf.literal()),
                        time,
                    )
                })
                .collect(),
            gates: 0,
        };
        let (_, time) = self.draft(function, recipe, cookbook, budget, &mut estimate)?;
        Some((estimate.gates, time))
    }

    fn draft(
        &self,
        function: Function,
        recipe: Recipe,
        cookbook: &mut Cookbook,
        budget: u32,
        estimate: &mut Estimate,
    ) -> Option<(Draft, Picoseconds)> {
        let known = estimate.known.iter();
        if let Some((_, draft, time)) = known.clone().find(|(known, ..)| *known == function) {
            return Some((*draft, *time));
        }
        let mut side = |term: Term| {
            let recipe = cookbook.best(term.function);
            let (draft, time) = self.draft(term.function, recipe, cookbook, budget, estimate)?;
            Some((draft.inverted_if(term.inverted), time))
        };
        let sides = match recipe {
            Recipe::Zero => return Some((Draft::Existing(Literal::FALSE), Picoseconds(0))),
            Recipe::Input(_) => unreachable!("the cut has a leaf for each input"),
            Recipe::And([left, right]) | Recipe::Or([left, right]) => [side(left)?, side(right)?],
            Recipe::Xor(sides) => {
                let [left, right] = sides.map(Function::term);
                [side(left)?, side(right)?]
            }
        };
        let [(left, left_time), (right, right_time)] = sides;
        let existing = match (left, right) {
            (Draft::Existing(left), Draft::Existing(right)) => match recipe {
                Recipe::Or(_) => self.network.known_and(!left, !right).map(Literal::not),
                Recipe::Xor(_) => self.network.known_xor(left, right),
                _ => self.network.known_and(left, right),
            },
            _ => None,
        };
        let (draft, time) = match existing {
            Some(literal) => {
                let literal = self.resolve(literal);
                let index = literal.node().index();
                let is_dead =
                    self.readers[index] == 0 && self.network.gate(literal.node()).is_some();
                estimate.gates += u32::from(is_dead);
                (Draft::Existing(literal), self.network.estimates[index])
            }
            None => {
                estimate.gates += 1;
                let draft = Draft::New {
                    index: estimate.known.len(),
                    inverted: false,
                };
                (draft, left_time.max(right_time) + self.network.gate_delay)
            }
        };
        if estimate.gates > budget {
            return None;
        }
        estimate.known.push((function, draft, time));
        Some((draft, time))
    }

    fn build(
        &mut self,
        function: Function,
        recipe: Recipe,
        cut: &Cut,
        cookbook: &mut Cookbook,
    ) -> Literal {
        let inputs = cut.leaves().iter().enumerate();
        let mut known: Vec<_> = inputs
            .map(|(input, leaf)| (Function::input(input), leaf.literal()))
            .collect();
        self.build_from(function, recipe, cookbook, &mut known)
    }

    fn build_from(
        &mut self,
        function: Function,
        recipe: Recipe,
        cookbook: &mut Cookbook,
        known: &mut Vec<(Function, Literal)>,
    ) -> Literal {
        if let Some((_, literal)) = known.iter().find(|(known, _)| *known == function) {
            return *literal;
        }
        let mut side = |this: &mut Self, term: Term| {
            let recipe = cookbook.best(term.function);
            let literal = this.build_from(term.function, recipe, cookbook, known);
            literal.inverted_if(term.inverted)
        };
        let literal = match recipe {
            Recipe::Zero => Literal::FALSE,
            Recipe::Input(_) => unreachable!("the cut has a leaf for each input"),
            Recipe::And([left, right]) => {
                let left = side(self, left);
                let right = side(self, right);
                self.network.and(left, right)
            }
            Recipe::Or([left, right]) => {
                let left = side(self, left);
                let right = side(self, right);
                self.network.or(left, right)
            }
            Recipe::Xor(sides) => {
                let [left, right] = sides.map(Function::term);
                let left = side(self, left);
                let right = side(self, right);
                self.network.xor(left, right)
            }
        };
        self.grow();
        let literal = self.resolve(literal);
        known.push((function, literal));
        literal
    }

    fn into_network(self) -> Network {
        self.network.rebuilt(|literal| self.resolve(literal))
    }
}
