use std::ops::Range;

use super::choices::{Trace, Variant};
use super::cut::{Cut, Signatures};
use super::rebuild::Trees;
use super::recipe::{Cookbook, Function, Join, Plan, PlanId, Term, INPUTS};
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
    /// A shorter slowest path, with changes only to the gates on it.
    SlowestPaths,
}

impl Goal {
    fn shortens(self) -> bool {
        matches!(self, Self::Delay | Self::SlowestPaths)
    }
}

/// Replaces gates by functions of the same signals that need fewer gates, but not
/// where this makes the slowest path longer.
pub(super) struct Resynthesis {
    network: Network,
    /// The gates and roots that read each node. A node without readers is dead.
    readers: Vec<u32>,
    replacements: Vec<Option<Literal>>,
    cuts: Vec<Cut>,
    /// The place in `cuts` of the cuts of each node, if it has them yet.
    cuts_of: Vec<Option<Range<usize>>>,
    tables: Tables,
    /// The readers that the last claim or release added or removed.
    changes: Vec<(NodeId, u32)>,
}

/// The functions of the nodes in one cone.
struct Tables {
    /// The function of each node, and the cone that it belongs to.
    functions: Vec<(u32, Function)>,
    cone: u32,
    known: usize,
    pending: Vec<NodeId>,
}

impl Tables {
    fn start(&mut self) {
        self.cone += 1;
        self.known = 0;
        self.pending.clear();
    }

    fn get(&self, id: NodeId) -> Option<Function> {
        let (cone, function) = self.functions[id.index()];
        (cone == self.cone).then_some(function)
    }

    fn insert(&mut self, id: NodeId, function: Function) {
        self.functions[id.index()] = (self.cone, function);
        self.known += 1;
    }
}

/// A place of a plan, for signals that exist in part.
#[derive(Clone, Copy)]
struct Draft {
    /// The signal, if the network has it.
    literal: Option<Literal>,
    time: Picoseconds,
}

/// A plan for the function of a cut, with what it brings.
struct Improvement {
    /// The gates that the network loses.
    gain: i64,
    time: Picoseconds,
    plan: PlanId,
    inverted: bool,
    cut: Cut,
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
                for input in network.sources(id) {
                    readers[input.index()] += 1;
                }
            }
        }
        Self {
            network: network.clone(),
            readers,
            replacements: vec![None; count],
            cuts: Vec::new(),
            cuts_of: vec![None; count],
            tables: Tables {
                functions: vec![(0, Function::default()); count],
                cone: 0,
                known: 0,
                pending: Vec::new(),
            },
            changes: Vec::new(),
        }
    }

    /// The result with its trees as they are, for structural choices.
    pub(super) fn variant(mut self, cookbook: &mut Cookbook, goal: Goal) -> Variant {
        let nodes = self.network.len();
        self.improve_all(cookbook, goal);
        let resolve = |literal| self.resolve(literal);
        let (network, resolved) = self.network.traced(resolve, Trees::Kept);
        let mut trace = Trace::none(nodes);
        for id in self.network.ids().take(nodes) {
            if let Some(literal) = resolved.follow(self.resolve(id.literal())) {
                trace.insert(id, literal);
            }
        }
        Variant { network, trace }
    }

    pub(super) fn run(mut self, cookbook: &mut Cookbook, goal: Goal) -> Network {
        self.improve_all(cookbook, goal);
        self.into_network()
    }

    fn improve_all(&mut self, cookbook: &mut Cookbook, goal: Goal) {
        let required = self.network.required();
        let aim = match goal {
            Goal::SlowestPaths => self.network.gate_delay,
            _ => Picoseconds(self.network.slowest().0 / DELAY_STEP),
        };
        for id in self.network.ids().take(required.len()) {
            if let Node::Leaf(leaf) = *self.network.node(id) {
                let times = |source: NodeId| {
                    let source = self.resolve(source.literal()).node();
                    self.network.estimates[source.index()]
                };
                self.network.estimates[id.index()] = self.network.settling(leaf, times);
                continue;
            }
            if let Node::Front { source, .. } = *self.network.node(id) {
                let source = self.resolve(source).node();
                self.network.estimates[id.index()] = self.network.estimates[source.index()];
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
            if !goal.shortens() || is_late {
                self.improve(present, required, cookbook, goal);
            }
        }
    }

    fn grow(&mut self) {
        let count = self.network.len();
        self.readers.resize(count, 0);
        self.replacements.resize(count, None);
        self.cuts_of.resize(count, None);
        self.tables
            .functions
            .resize(count, (0, Function::default()));
    }

    fn resolve(&self, mut literal: Literal) -> Literal {
        while let Some(next) = self.replacements[literal.node().index()] {
            literal = next.inverted_if(literal.is_inverted());
        }
        literal
    }

    fn inputs(&self, id: NodeId) -> Option<[NodeId; 2]> {
        let inputs = self.network.gate(id)?.inputs();
        Some(inputs.map(|input| self.resolve(input.literal()).node()))
    }

    /// Adds readers to the nodes, and to what this brings back to life.
    fn claim(&mut self, nodes: impl IntoIterator<Item = (NodeId, u32)>) {
        self.changes.clear();
        self.changes.extend(nodes);
        let mut place = 0;
        while let Some((id, count)) = self.changes.get(place).copied() {
            let readers = &mut self.readers[id.index()];
            *readers += count;
            if *readers == count {
                let inputs = self.inputs(id).into_iter().flatten();
                self.changes.extend(inputs.map(|input| (input, 1)));
            }
            place += 1;
        }
    }

    /// Removes readers of a node, and of what this leaves without a reader. Returns the
    /// gates that die.
    fn release(&mut self, id: NodeId, count: u32) -> u32 {
        self.changes.clear();
        self.changes.push((id, count));
        let mut place = 0;
        let mut gates = 0;
        while let Some((id, count)) = self.changes.get(place).copied() {
            let readers = &mut self.readers[id.index()];
            *readers -= count;
            if *readers == 0 {
                if let Some(inputs) = self.inputs(id) {
                    gates += 1;
                    self.changes.extend(inputs.map(|input| (input, 1)));
                }
            }
            place += 1;
        }
        gates
    }

    fn replace(&mut self, old: NodeId, new: Literal) {
        let new = self.resolve(new);
        if new.node() == old {
            return;
        }
        let readers = self.readers[old.index()];
        self.claim([(new.node(), readers)]);
        self.release(old, readers);
        self.replacements[old.index()] = Some(new);
    }

    fn cuts_of(&mut self, id: NodeId) -> Range<usize> {
        if let Some(cuts) = &self.cuts_of[id.index()] {
            return cuts.clone();
        }
        let mut kept: Vec<Cut> = Vec::with_capacity(CUTS_FOR_EACH_NODE + 1);
        if let Some(inputs) = self.inputs(id) {
            let [left, right] = inputs.map(|input| self.cuts_of(input));
            let right = &self.cuts[right];
            let signatures = Signatures::of(right.iter());
            let max_leaves = |kept: &[Cut]| match kept.get(CUTS_FOR_EACH_NODE - 1) {
                Some(last) => last.size() - 1,
                None => INPUTS,
            };
            for one in &self.cuts[left] {
                for other in signatures.partners(one, max_leaves(&kept)) {
                    let (other, max_leaves) = (&right[other], max_leaves(&kept));
                    let Some(cut) = one.union(other, max_leaves) else {
                        continue;
                    };
                    let place = kept.partition_point(|old| old.size() <= cut.size());
                    let (smaller, larger) = kept.split_at(place);
                    if smaller.iter().any(|old| old.is_within(&cut)) {
                        continue;
                    }
                    if larger.iter().any(|old| cut.is_within(old)) {
                        kept.retain(|old| !cut.is_within(old));
                    }
                    kept.insert(place, cut);
                    kept.truncate(CUTS_FOR_EACH_NODE);
                }
            }
        }
        kept.push(Cut::of(id));
        let first = self.cuts.len();
        self.cuts.extend(kept);
        let cuts = first..self.cuts.len();
        self.cuts_of[id.index()] = Some(cuts.clone());
        cuts
    }

    fn improve(&mut self, id: NodeId, required: Picoseconds, cookbook: &mut Cookbook, goal: Goal) {
        let present = self.network.estimates[id.index()];
        let limit = match goal {
            Goal::Delay | Goal::SlowestPaths => present.saturating_sub(self.network.gate_delay),
            _ => required.max(present),
        };
        let mut best: Option<Improvement> = None;
        let mut places = Vec::new();
        let mut claimed = Vec::new();
        for cut in self.cuts_of(id) {
            let cut = self.cuts[cut];
            if cut.leaves() == [id] {
                continue;
            }
            let Some(function) = self.function(id, &cut) else {
                continue;
            };
            let Term { function, inverted } = function.term();
            self.claim(cut.leaves().iter().map(|leaf| (*leaf, 1)));
            std::mem::swap(&mut self.changes, &mut claimed);
            let freed = self.release(id, self.readers[id.index()]);
            self.start_plans(&cut, &mut places);
            let balanced = (goal == Goal::SlowestPaths).then(|| cookbook.balanced(function));
            for plan in cookbook.choices(function).chain(balanced) {
                let budget = match goal {
                    Goal::Gates => freed - 1,
                    Goal::Structures => freed,
                    Goal::Delay | Goal::SlowestPaths => freed + GATES_FOR_DELAY,
                };
                let budget = match &best {
                    Some(best) if !goal.shortens() => {
                        budget.min((i64::from(freed) - best.gain) as u32)
                    }
                    _ => budget,
                };
                let estimate = self.estimate(cookbook.plan(plan), &mut places, budget);
                let Some((gates, time)) = estimate else {
                    continue;
                };
                let gain = i64::from(freed) - i64::from(gates);
                let is_better = best.as_ref().is_none_or(|best| match goal {
                    Goal::Delay | Goal::SlowestPaths => (time, -gain) < (best.time, -best.gain),
                    _ => (-gain, time) < (-best.gain, best.time),
                });
                if time <= limit && is_better {
                    best = Some(Improvement {
                        gain,
                        time,
                        plan,
                        inverted,
                        cut,
                    });
                }
            }
            for (id, count) in &self.changes {
                self.readers[id.index()] += count;
            }
            for (id, count) in &claimed {
                self.readers[id.index()] -= count;
            }
        }
        if let Some(best) = best {
            let literal = self.build(cookbook.plan(best.plan), &best.cut);
            self.replace(id, literal.inverted_if(best.inverted));
        }
    }

    /// The function of `root` in terms of the leaves of `cut`. Returns `None` if a
    /// replacement moved the cone away from the leaves.
    fn function(&mut self, root: NodeId, cut: &Cut) -> Option<Function> {
        self.tables.start();
        for (input, leaf) in cut.leaves().iter().enumerate() {
            self.tables.insert(*leaf, Function::input(input));
        }
        self.tables.pending.push(root);
        while let Some(id) = self.tables.pending.last().copied() {
            if self.tables.get(id).is_some() {
                self.tables.pending.pop();
                continue;
            }
            let gate = self.network.gate(id)?;
            let literals = gate.literals().map(|literal| self.resolve(literal));
            let values = literals.map(|literal| {
                let function = self.tables.get(literal.node())?;
                Some(function.inverted_if(literal.is_inverted()))
            });
            let [Some(left), Some(right)] = values else {
                let missing = literals.iter().zip(values);
                let missing = missing.filter(|(_, value)| value.is_none());
                let missing = missing.map(|(literal, _)| literal.node());
                self.tables.pending.extend(missing);
                if self.tables.known + self.tables.pending.len() > MAX_CONE {
                    return None;
                }
                continue;
            };
            let function = match gate {
                Gate::And(_) => left.and(right),
                Gate::Xor(_) => left.xor(right),
            };
            self.tables.insert(id, function);
        }
        self.tables.get(root)
    }

    /// Puts the leaves of `cut` and zero in the first places.
    fn start_plans(&self, cut: &Cut, places: &mut Vec<Draft>) {
        let zero = Draft {
            literal: Some(Literal::FALSE),
            time: Picoseconds(0),
        };
        places.clear();
        places.extend(cut.leaves().iter().map(|leaf| Draft {
            literal: Some(leaf.literal()),
            time: self.network.estimates[leaf.index()],
        }));
        places.resize(INPUTS + 1, zero);
    }

    /// The gates that a plan adds and when it settles, or `None` for more gates than
    /// `budget`.
    fn estimate(
        &self,
        plan: &Plan,
        places: &mut Vec<Draft>,
        budget: u32,
    ) -> Option<(u32, Picoseconds)> {
        places.truncate(INPUTS + 1);
        let mut gates = 0;
        for step in &plan.steps {
            let [left, right] = step.sides.map(|side| places[side.place]);
            let literals = [left, right].map(|draft| draft.literal);
            let existing = match literals {
                [Some(left), Some(right)] => {
                    let left = left.inverted_if(step.sides[0].inverted);
                    let right = right.inverted_if(step.sides[1].inverted);
                    match step.join {
                        Join::And => self.network.known_and(left, right),
                        Join::Or => self.network.known_and(!left, !right).map(|and| !and),
                        Join::Xor => self.network.known_xor(left, right),
                    }
                }
                _ => None,
            };
            places.push(if let Some(literal) = existing {
                let literal = self.resolve(literal);
                let id = literal.node();
                let is_dead = self.readers[id.index()] == 0 && self.network.gate(id).is_some();
                gates += u32::from(is_dead);
                Draft {
                    literal: Some(literal),
                    time: self.network.estimates[id.index()],
                }
            } else {
                gates += 1;
                Draft {
                    literal: None,
                    time: left.time.max(right.time) + self.network.gate_delay,
                }
            });
            if gates > budget {
                return None;
            }
        }
        Some((gates, places[plan.output].time))
    }

    fn build(&mut self, plan: &Plan, cut: &Cut) -> Literal {
        let leaves = cut.leaves().iter().map(|leaf| leaf.literal());
        plan.build(leaves, |join, left, right| {
            let literal = self.network.joined(join, left, right);
            self.grow();
            self.resolve(literal)
        })
    }

    fn into_network(self) -> Network {
        self.network.rebuilt(|literal| self.resolve(literal))
    }
}
