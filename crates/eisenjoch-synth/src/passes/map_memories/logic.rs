use std::collections::{HashMap, HashSet};

use super::model::Write;
use crate::ffi::Api;
use crate::operation::Value;
use crate::passes::pins::{Clause, Literal};
use crate::view::{OpKind, Predicate};
use crate::wiring::Bit;

/// Finds conditions that exclude each other from the ands, the ors, the muxes and the
/// comparisons with a constant that make them, by unit propagation.
pub(in crate::passes) struct Logic<'m> {
    api: &'static Api,
    known: HashMap<Literal<'m>, Vec<Clause<'m>>>,
}

impl<'m> Logic<'m> {
    /// The number of clauses at which a condition stays whole.
    const LIMIT: usize = 256;

    pub(in crate::passes) fn new(api: &'static Api) -> Self {
        Self {
            api,
            known: HashMap::new(),
        }
    }

    pub(super) fn api(&self) -> &'static Api {
        self.api
    }

    pub(super) fn literal(&self, bit: Bit<'m>, active: bool) -> Literal<'m> {
        Literal::of(self.api, bit, active)
    }

    /// Whether the literals cannot all hold. A `false` can also mean that the pass
    /// does not know.
    pub(super) fn exclude(&mut self, literals: &[Literal<'m>]) -> bool {
        let mut units: HashSet<Literal<'m>> = HashSet::new();
        let mut open = Vec::new();
        for literal in literals {
            for clause in self.clauses(*literal) {
                match clause.0.as_slice() {
                    [unit] => {
                        units.insert(*unit);
                    }
                    _ => open.push(clause),
                }
            }
        }
        loop {
            let is_false = |literal: &Literal<'m>| match literal.bit {
                Bit::Constant(level) => level != literal.active,
                Bit::Signal { .. } => units.contains(&literal.negated()),
            };
            if units.iter().any(is_false) {
                return true;
            }
            let mut found = Vec::new();
            for clause in &open {
                let mut left = clause.0.iter().filter(|literal| !is_false(literal));
                match (left.next(), left.next()) {
                    (None, _) => return true,
                    (Some(unit), None) if !units.contains(unit) => found.push(*unit),
                    _ => {}
                }
            }
            if found.is_empty() {
                return false;
            }
            units.extend(found);
        }
    }

    /// Whether the two ports never write at the same clock edge.
    pub(super) fn writes_exclude(&mut self, left: &Write<'m>, right: &Write<'m>) -> bool {
        let distinct = |write: &Write<'m>| write.enable.iter().copied().collect::<HashSet<_>>();
        let [left, right] = [left, right].map(distinct);
        left.iter().all(|first| {
            right.iter().all(|second| {
                let both = [first, second].map(|enable| self.literal(*enable, true));
                self.exclude(&both)
            })
        })
    }

    /// Clauses that all hold exactly if the literal does.
    fn clauses(&mut self, literal: Literal<'m>) -> Vec<Clause<'m>> {
        if let Some(clauses) = self.known.get(&literal) {
            return clauses.clone();
        }
        let whole = vec![Clause::from(literal)];
        self.known.insert(literal, whole.clone());
        let clauses = self.expand(literal).filter(|all| all.len() <= Self::LIMIT);
        let clauses = clauses.unwrap_or(whole);
        self.known.insert(literal, clauses.clone());
        clauses
    }

    fn all_of(&mut self, literals: impl Iterator<Item = Literal<'m>>) -> Vec<Clause<'m>> {
        let mut clauses = Vec::new();
        for literal in literals {
            clauses.extend(self.clauses(literal));
        }
        clauses
    }

    fn expand(&mut self, literal: Literal<'m>) -> Option<Vec<Clause<'m>>> {
        let api = self.api;
        let Literal {
            bit: Bit::Signal { value, index },
            active,
        } = literal
        else {
            return None;
        };
        let operation = value.defining_operation(api)?;
        let kind = OpKind::read(operation)?;
        let operands = operation.operands();
        let sides = |level: bool| {
            let bits = operands.iter().map(|operand| Bit::of(api, *operand, index));
            let literals = bits.map(|bit| Literal::of(api, bit, level));
            literals.collect::<Vec<_>>()
        };
        match (kind, active) {
            (OpKind::And, true) | (OpKind::Or, false) => {
                Some(self.all_of(sides(active).into_iter()))
            }
            (OpKind::And, false) | (OpKind::Or, true) => Some(vec![Clause(sides(active))]),
            (OpKind::ICmp(Predicate::Eq | Predicate::CaseEq), true)
            | (OpKind::ICmp(Predicate::Ne | Predicate::CaseNe), false) => {
                self.equality(operands[0], operands[1])
            }
            (OpKind::Mux, _) => {
                let select = Literal::of(api, Bit::of(api, operands[0], 0), true);
                let [high, low] = [operands[1], operands[2]]
                    .map(|arm| Literal::of(api, Bit::of(api, arm, index), active));
                let level = |arm: Literal<'m>| arm.bit.constant().map(|level| level == arm.active);
                match (level(high), level(low)) {
                    (Some(false), _) => Some(self.all_of([select.negated(), low].into_iter())),
                    (_, Some(false)) => Some(self.all_of([select, high].into_iter())),
                    (Some(true), _) => Some(vec![Clause(vec![select, low])]),
                    (_, Some(true)) => Some(vec![Clause(vec![select.negated(), high])]),
                    _ => Some(vec![
                        Clause(vec![select.negated(), high]),
                        Clause(vec![select, low]),
                    ]),
                }
            }
            _ => None,
        }
    }

    /// The levels of the bits that a comparison with a constant asks for.
    fn equality(&mut self, left: Value<'m>, right: Value<'m>) -> Option<Vec<Clause<'m>>> {
        let api = self.api;
        let pairs = Bit::all(api, left).zip(Bit::all(api, right));
        let literals = pairs.map(|pair| match pair {
            (Bit::Constant(level), bit) | (bit, Bit::Constant(level)) => {
                Some(Literal::of(api, bit, level))
            }
            _ => None,
        });
        let literals = literals.collect::<Option<Vec<_>>>()?;
        Some(self.all_of(literals.into_iter()))
    }
}
