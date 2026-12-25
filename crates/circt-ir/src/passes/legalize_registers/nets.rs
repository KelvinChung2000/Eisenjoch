use std::collections::HashMap;

use num_bigint::BigUint;

use super::pins::{Clause, Condition, Data, Literal};
use crate::operation::Value;
use crate::register_type::Polarity;
use crate::rewrite::Rewriter;
use crate::wiring::Bit;

/// The single-bit values that the pins of one module use, each made once.
#[derive(Default)]
pub(super) struct Nets<'m> {
    bits: HashMap<Bit<'m>, Value<'m>>,
    inverters: HashMap<Value<'m>, Value<'m>>,
    clauses: HashMap<Clause<'m>, Value<'m>>,
    products: HashMap<Vec<Clause<'m>>, Value<'m>>,
    sums: HashMap<Condition<'m>, Value<'m>>,
}

impl<'m> Nets<'m> {
    pub(super) fn bit(&mut self, rewriter: &Rewriter<'m>, bit: Bit<'m>) -> Value<'m> {
        *self.bits.entry(bit).or_insert_with(|| match bit {
            Bit::Constant(constant) => rewriter.constant(1, &BigUint::from(u8::from(constant))),
            Bit::Signal { value, index } => rewriter.bit(value, index),
        })
    }

    pub(super) fn inverted(&mut self, rewriter: &Rewriter<'m>, net: Value<'m>) -> Value<'m> {
        let inverters = self.inverters.entry(net);
        *inverters.or_insert_with(|| rewriter.not(net))
    }

    fn literal(&mut self, rewriter: &Rewriter<'m>, literal: Literal<'m>) -> Value<'m> {
        if let Bit::Constant(constant) = literal.bit {
            return self.bit(rewriter, Bit::Constant(constant == literal.active));
        }
        let net = self.bit(rewriter, literal.bit);
        match literal.active {
            true => net,
            false => self.inverted(rewriter, net),
        }
    }

    pub(super) fn data(&mut self, rewriter: &Rewriter<'m>, data: &Data<'m>) -> Value<'m> {
        match data {
            Data::Bit(bit) => self.bit(rewriter, *bit),
            Data::Mux { select, high, low } => {
                let [high, low] = [high, low].map(|arm| self.data(rewriter, arm));
                let (when_true, when_false) = match select.active {
                    true => (high, low),
                    false => (low, high),
                };
                rewriter.mux(self.bit(rewriter, select.bit), when_true, when_false)
            }
        }
    }

    fn clause(&mut self, rewriter: &Rewriter<'m>, clause: &Clause<'m>) -> Value<'m> {
        if let Some(value) = self.clauses.get(clause) {
            return *value;
        }
        let literals = clause.0.iter();
        let nets = literals.map(|literal| self.literal(rewriter, *literal));
        let nets: Vec<_> = nets.collect();
        let value = match nets.as_slice() {
            [] => self.bit(rewriter, Bit::Constant(false)),
            [net] => *net,
            nets => rewriter.or(nets),
        };
        self.clauses.insert(clause.clone(), value);
        value
    }

    fn all_of(&mut self, rewriter: &Rewriter<'m>, clauses: &[Clause<'m>]) -> Value<'m> {
        if let Some(value) = self.products.get(clauses) {
            return *value;
        }
        let nets = clauses.iter().map(|clause| self.clause(rewriter, clause));
        let nets: Vec<_> = nets.collect();
        let value = match nets.as_slice() {
            [] => self.bit(rewriter, Bit::Constant(true)),
            [net] => *net,
            nets => rewriter.and(nets),
        };
        self.products.insert(clauses.to_vec(), value);
        value
    }

    /// A net that has the level `polarity` while the condition holds.
    pub(super) fn condition(
        &mut self,
        rewriter: &Rewriter<'m>,
        condition: &Condition<'m>,
        polarity: Polarity,
    ) -> Value<'m> {
        if let (Some(literal), Polarity::Negative) = (single_literal(condition), polarity) {
            return self.literal(rewriter, literal.negated());
        }
        let holds = self.any_of(rewriter, condition);
        match polarity {
            Polarity::Positive => holds,
            Polarity::Negative => self.inverted(rewriter, holds),
        }
    }

    fn any_of(&mut self, rewriter: &Rewriter<'m>, products: &Condition<'m>) -> Value<'m> {
        if let Some(value) = self.sums.get(products) {
            return *value;
        }
        let nets = products
            .iter()
            .map(|clauses| self.all_of(rewriter, clauses));
        let nets: Vec<_> = nets.collect();
        let value = match nets.as_slice() {
            [] => self.bit(rewriter, Bit::Constant(false)),
            [net] => *net,
            nets => rewriter.or(nets),
        };
        self.sums.insert(products.clone(), value);
        value
    }
}

/// The literal that a condition consists of.
pub(super) fn single_literal<'m>(condition: &[Vec<Clause<'m>>]) -> Option<Literal<'m>> {
    let [product] = condition else {
        return None;
    };
    let [Clause(literals)] = product.as_slice() else {
        return None;
    };
    match literals.as_slice() {
        [literal] => Some(*literal),
        _ => None,
    }
}
