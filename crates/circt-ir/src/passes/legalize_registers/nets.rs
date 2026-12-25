use std::collections::HashMap;

use num_bigint::BigUint;

use super::pins::Literal;
use crate::operation::Value;
use crate::register_type::Polarity;
use crate::rewrite::Rewriter;
use crate::wiring::Bit;

/// The products of literals that each fulfil a condition.
pub(super) type Condition<'m> = Vec<Vec<Literal<'m>>>;

/// The single-bit values that the pins of one module use, each made once.
#[derive(Default)]
pub(super) struct Nets<'m> {
    bits: HashMap<Bit<'m>, Value<'m>>,
    inverters: HashMap<Value<'m>, Value<'m>>,
    products: HashMap<Vec<Literal<'m>>, Value<'m>>,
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

    fn all_of(&mut self, rewriter: &Rewriter<'m>, literals: &[Literal<'m>]) -> Value<'m> {
        if let Some(value) = self.products.get(literals) {
            return *value;
        }
        let nets = literals
            .iter()
            .map(|literal| self.literal(rewriter, *literal));
        let nets: Vec<_> = nets.collect();
        let value = match nets.as_slice() {
            [] => self.bit(rewriter, Bit::Constant(true)),
            [net] => *net,
            nets => rewriter.and(nets),
        };
        self.products.insert(literals.to_vec(), value);
        value
    }

    /// A net that has the level `polarity` while the condition holds.
    pub(super) fn condition(
        &mut self,
        rewriter: &Rewriter<'m>,
        condition: &Condition<'m>,
        polarity: Polarity,
    ) -> Value<'m> {
        if let ([literals], false) = (condition.as_slice(), polarity.is_positive()) {
            if let [literal] = literals.as_slice() {
                return self.literal(rewriter, literal.negated());
            }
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
            .map(|literals| self.all_of(rewriter, literals));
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
