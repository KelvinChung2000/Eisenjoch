use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::super::pins::Data;
use super::design::{Computed, Design, Levels, Shown, Taken, ZERO};
use super::draft::{assignments, Draft};
use super::library::Pattern;
use crate::description::operator::Operator;
use crate::description::{nodes_of, Consumer, Node, NodeId, PathWord, RegisterNode};
use crate::operation::Operation;
use crate::view::OpKind;
use crate::wiring::Bit;

/// The way from the anchor of a cell to one of its outputs, with the operators and the
/// registers of the design on it.
#[derive(Clone)]
pub(super) struct Trunk<'d, 'm> {
    pub(super) draft: Draft<'d, 'm>,
    /// What each node on the way shows.
    pub(super) known: HashMap<NodeId, Rc<Shown<'m>>>,
    pub(super) taken: Taken<'m>,
    /// The number of followers that the cell computes.
    pub(super) followers: usize,
    register_bits: usize,
    pub(super) output: usize,
}

/// Finds the trunks of one anchor.
pub(super) struct Climber<'a, 'd, 'm> {
    pub(super) pattern: &'a Pattern<'d>,
    pub(super) design: &'a Design<'m>,
    /// The operators behind the anchor that the cell may compute, in their order.
    pub(super) followers: &'a [Operation<'m>],
}

impl<'d, 'm> Trunk<'d, 'm> {
    /// Sorts the trunks that cover most first, and then those with the fewest options
    /// in use.
    fn rank(&self) -> Option<(usize, usize, i64)> {
        let options = self.draft.options()?;
        let used = options.iter().filter(|value| **value != 0).count();
        Some((self.followers, self.register_bits, -(used as i64)))
    }

    /// What a word shows whose nodes are on the way.
    pub(super) fn shown(&self, word: &PathWord) -> Shown<'m> {
        Pattern::follow(
            word,
            |level| vec![Bit::Constant(level)],
            |id, index| {
                let shown = self.known.get(&id);
                let bits = shown.and_then(|shown| shown.get(index));
                bits.cloned().unwrap_or_default()
            },
        )
    }
}

impl<'d, 'm> Climber<'_, 'd, 'm> {
    /// The trunks in groups that cover the same, the best group first.
    pub(super) fn trunks(&self, anchor: Shown<'m>) -> Vec<Vec<Trunk<'d, 'm>>> {
        let from = self.pattern.start().node;
        let start = Trunk {
            draft: Draft::new(self.pattern),
            known: HashMap::from([(from, Rc::new(anchor))]),
            taken: Taken::default(),
            followers: 0,
            register_bits: 0,
            output: 0,
        };
        let mut found = Vec::new();
        self.climb(start, from, &mut found);
        let ranked = found.into_iter();
        let ranked = ranked.filter_map(|trunk| Some((trunk.rank()?, trunk)));
        let mut ranked: Vec<_> = ranked.collect();
        ranked.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
        let mut groups: Vec<(_, Vec<_>)> = Vec::new();
        for (rank, trunk) in ranked {
            match groups.last_mut() {
                Some((known, group)) if *known == rank => group.push(trunk),
                _ => groups.push((rank, vec![trunk])),
            }
        }
        groups.into_iter().map(|(_, group)| group).collect()
    }

    fn climb(&self, trunk: Trunk<'d, 'm>, at: NodeId, found: &mut Vec<Trunk<'d, 'm>>) {
        for (output, word) in self.pattern.free_outputs() {
            if nodes_of(word).eq([at]) && self.shows_enough(&trunk, at, word) {
                let trunk = trunk.clone();
                found.push(Trunk { output, ..trunk });
            }
        }
        for Consumer { node: id, position } in &self.pattern.consumers[at.0] {
            if trunk.known.contains_key(id) {
                continue;
            }
            match self.pattern.datapath.node(*id) {
                Node::Input(_) => unreachable!("an input reads no node"),
                Node::Choice(arms) => {
                    let arm = &arms[*position];
                    let mut next = trunk.clone();
                    if next.draft.require(&arm.when) {
                        let shown = next.shown(&arm.word);
                        next.known.insert(*id, Rc::new(shown));
                        self.climb(next, *id, found);
                    }
                }
                Node::Register(register) => {
                    if let Some(next) = self.take_register(&trunk, *id, register) {
                        self.climb(next, *id, found);
                    }
                }
                Node::Operator {
                    operator,
                    operands,
                    width,
                } => {
                    let shown = trunk.shown(&operands[*position]);
                    let place = Place {
                        id: *id,
                        operator: *operator,
                        operands,
                        width: *width,
                        position: *position,
                        shown,
                    };
                    for next in self.follow(&trunk, &place) {
                        self.climb(next, *id, found);
                    }
                    if operator.passes(*position) {
                        let mut next = trunk.clone();
                        let mut others = (0..operands.len()).filter(|at| at != position);
                        if others.all(|other| next.draft.want_zero(&operands[other])) {
                            next.known.insert(*id, Rc::new(place.shown));
                            self.climb(next, *id, found);
                        }
                    }
                }
            }
        }
    }

    /// Whether an output has every bit of a node that the design still reads.
    fn shows_enough(&self, trunk: &Trunk<'d, 'm>, at: NodeId, word: &PathWord) -> bool {
        let output: HashSet<_> = trunk.shown(word).into_iter().flatten().collect();
        let inside = trunk.known[&at].chunk_by(PartialEq::eq);
        let mut inside = inside.flat_map(|alike| &alike[0]);
        inside.all(|bit| output.contains(bit) || !self.design.is_read(*bit, &trunk.taken))
    }

    /// Takes the registers behind a word into the cell.
    fn take_register(
        &self,
        trunk: &Trunk<'d, 'm>,
        id: NodeId,
        register: &'d RegisterNode,
    ) -> Option<Trunk<'d, 'm>> {
        let word = trunk.shown(&register.data);
        let mut behind = self.design.behind(&word, &trunk.taken)?;
        let mut next = trunk.clone();
        let levels = behind.levels.iter().enumerate();
        let levels = levels.flat_map(|(index, levels)| levels.iter().map(move |one| (index, *one)));
        if !next
            .draft
            .load(self.pattern, register, &behind.load, levels)
        {
            return None;
        }
        let held = behind.held.iter().filter(|held| !held.is_empty());
        next.register_bits += held.count();
        next.taken.add(&behind);
        let stays_zero = Levels {
            start: Some(false),
            reset: behind.load.reset.as_ref().map(|_| false),
        };
        for (index, bits) in word.iter().enumerate() {
            if bits.contains(&ZERO) {
                let mut draft = next.draft.clone();
                let levels = [(index, stays_zero)];
                if draft.load(self.pattern, register, &behind.load, levels) {
                    behind.held[index].push(ZERO);
                }
            }
        }
        next.known.insert(id, Rc::new(behind.held));
        Some(next)
    }

    /// Lets an operator of the cell compute the next follower, in all orders of the
    /// other operands.
    fn follow(&self, trunk: &Trunk<'d, 'm>, place: &Place<'d, 'm>) -> Vec<Trunk<'d, 'm>> {
        let Some(follower) = self.followers.get(trunk.followers) else {
            return Vec::new();
        };
        let kind = OpKind::read(*follower);
        let is_same = kind.as_ref().and_then(Operator::of) == Some(place.operator);
        if !is_same || !place.operator.is_modular() {
            return Vec::new();
        }
        let api = self.design.api;
        let Some(computed) = Computed::read(api, *follower, place.operator, place.width) else {
            return Vec::new();
        };
        let is_ours = |operand: &usize| {
            let wants = computed.operands[*operand].iter().zip(&place.shown);
            let mut wants = wants.filter_map(|(want, shown)| Some((want.as_ref()?, shown)));
            let is_shown = wants.all(|(want, shown)| match want {
                Data::Bit(bit) => shown.contains(bit),
                Data::Mux { .. } => false,
            });
            let commutes = place.operator.is_commutative() || *operand == place.position;
            commutes
                && is_shown
                && (self.design).only_reads(*follower, *operand, &place.shown, &trunk.taken)
        };
        let Some(ours) = (0..computed.operands.len()).find(is_ours) else {
            return Vec::new();
        };
        let free: Vec<_> = (0..place.operands.len())
            .filter(|at| *at != place.position)
            .collect();
        let others: Vec<_> = (0..computed.operands.len())
            .filter(|at| *at != ours)
            .collect();
        let orders = assignments(place.operator, free.len(), others.len());
        let next = orders.into_iter().filter_map(|order| {
            let mut next = trunk.clone();
            next.followers += 1;
            let mut words = free.iter().zip(order);
            let fits = words.all(|(at, operand)| {
                let word = &place.operands[*at];
                match operand {
                    Some(operand) => {
                        let wants = &computed.operands[others[operand]];
                        next.draft.want(word, wants, false)
                    }
                    None => next.draft.want_zero(word),
                }
            });
            next.known.insert(place.id, Rc::new(computed.shown.clone()));
            fits.then_some(next)
        });
        next.collect()
    }
}

/// An operator of the cell on the way, and the operand that comes from the anchor.
struct Place<'d, 'm> {
    id: NodeId,
    operator: Operator,
    operands: &'d [PathWord],
    width: u32,
    position: usize,
    shown: Shown<'m>,
}
