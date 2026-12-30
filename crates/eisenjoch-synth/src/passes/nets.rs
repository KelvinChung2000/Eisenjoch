use std::collections::HashMap;

use num_bigint::BigUint;

use super::pins::{Clause, Condition, Data, Literal};
use crate::operation::Value;
use crate::polarity::Polarity;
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

    /// The bits as one value, the least significant one first.
    pub(super) fn word(&mut self, rewriter: &Rewriter<'m>, bits: &[Bit<'m>]) -> Value<'m> {
        let mut parts = Vec::new();
        for run in bits.chunk_by(|low, high| follows(*low, *high)) {
            let width = run.len() as u32;
            parts.push(match run[0] {
                Bit::Constant(_) => {
                    let ones = run.iter().rev().fold(BigUint::ZERO, |ones, bit| {
                        (ones << 1_u8) | BigUint::from(u8::from(*bit == Bit::Constant(true)))
                    });
                    rewriter.constant(width, &ones)
                }
                signal @ Bit::Signal { .. } if width == 1 => self.bit(rewriter, signal),
                Bit::Signal { value, index } if width == value.width(rewriter.api()) => {
                    debug_assert_eq!(index, 0);
                    value
                }
                Bit::Signal { value, index } => rewriter.extract(value, index, width),
            });
        }
        parts.reverse();
        match parts.as_slice() {
            [part] => *part,
            parts => rewriter.concat(parts),
        }
    }

    /// Holds if one of the bits does.
    pub(super) fn either(&mut self, rewriter: &Rewriter<'m>, bits: &[Bit<'m>]) -> Bit<'m> {
        let mut products: Condition<'m> = Vec::new();
        for bit in bits {
            match bit {
                Bit::Constant(true) => return *bit,
                Bit::Constant(false) => {}
                Bit::Signal { .. } => {
                    let product = vec![Literal::of(rewriter.api(), *bit, true).into()];
                    if !products.contains(&product) {
                        products.push(product);
                    }
                }
            }
        }
        let net = self.condition(rewriter, &products, Polarity::Positive);
        Bit::of(rewriter.api(), net, 0)
    }

    /// Holds if all of the bits do.
    pub(super) fn every(&mut self, rewriter: &Rewriter<'m>, bits: &[Bit<'m>]) -> Bit<'m> {
        let mut clauses: Vec<Clause<'m>> = Vec::new();
        for bit in bits {
            match bit {
                Bit::Constant(false) => return *bit,
                Bit::Constant(true) => {}
                Bit::Signal { .. } => {
                    let clause = Literal::of(rewriter.api(), *bit, true).into();
                    if !clauses.contains(&clause) {
                        clauses.push(clause);
                    }
                }
            }
        }
        let net = self.condition(rewriter, &vec![clauses], Polarity::Positive);
        Bit::of(rewriter.api(), net, 0)
    }

    /// Holds if the address is `row`. Rows share the halves of their decoders.
    pub(super) fn selects_row(
        &mut self,
        rewriter: &Rewriter<'m>,
        address: &[Bit<'m>],
        row: usize,
    ) -> Bit<'m> {
        match address {
            [] => Bit::Constant(true),
            [Bit::Constant(level)] => Bit::Constant(*level == (row == 1)),
            [bit] if row == 1 => *bit,
            [bit] => {
                let net = self.bit(rewriter, *bit);
                Bit::of(rewriter.api(), self.inverted(rewriter, net), 0)
            }
            _ => {
                let middle = address.len() / 2;
                let (low, high) = address.split_at(middle);
                let halves = [
                    self.selects_row(rewriter, low, row % (1 << middle)),
                    self.selects_row(rewriter, high, row >> middle),
                ];
                self.every(rewriter, &halves)
            }
        }
    }

    /// The row with the number `address`. A number without a row reads any of them.
    pub(super) fn row(
        &mut self,
        rewriter: &Rewriter<'m>,
        rows: &[Vec<Bit<'m>>],
        address: &[Bit<'m>],
    ) -> Vec<Bit<'m>> {
        let ([_, _, ..], Some((top, rest))) = (rows, address.split_last()) else {
            return rows[0].clone();
        };
        let half = 1 << rest.len();
        if rows.len() <= half || rows[half..] == rows[..half] {
            return self.row(rewriter, &rows[..half.min(rows.len())], rest);
        }
        let low = self.row(rewriter, &rows[..half], rest);
        let high = self.row(rewriter, &rows[half..], rest);
        self.select(rewriter, &vec![*top; low.len()], &high, &low)
    }

    /// The bits of `high` where `select` is high, and those of `low` elsewhere.
    pub(super) fn select(
        &mut self,
        rewriter: &Rewriter<'m>,
        select: &[Bit<'m>],
        high: &[Bit<'m>],
        low: &[Bit<'m>],
    ) -> Vec<Bit<'m>> {
        let mut selected = Vec::with_capacity(select.len());
        for run in select.chunk_by(|left, right| left == right) {
            let lanes = selected.len()..selected.len() + run.len();
            let [high, low] = [&high[lanes.clone()], &low[lanes]];
            match run[0] {
                _ if high == low => selected.extend(high),
                Bit::Constant(true) => selected.extend(high),
                Bit::Constant(false) => selected.extend(low),
                signal @ Bit::Signal { .. } => {
                    let [high, low] = [high, low].map(|arm| self.word(rewriter, arm));
                    let value = rewriter.mux(self.bit(rewriter, signal), high, low);
                    let indices = 0..run.len() as u32;
                    selected.extend(indices.map(|index| Bit::Signal { value, index }));
                }
            }
        }
        selected
    }

    pub(super) fn inverted(&mut self, rewriter: &Rewriter<'m>, net: Value<'m>) -> Value<'m> {
        let inverters = self.inverters.entry(net);
        *inverters.or_insert_with(|| rewriter.not(net))
    }

    pub(super) fn literal(&mut self, rewriter: &Rewriter<'m>, literal: Literal<'m>) -> Value<'m> {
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

/// Whether one constant, or one part of a value, holds both bits.
fn follows(low: Bit<'_>, high: Bit<'_>) -> bool {
    match (low, high) {
        (Bit::Constant(_), Bit::Constant(_)) => true,
        (
            Bit::Signal { value, index },
            Bit::Signal {
                value: next,
                index: next_index,
            },
        ) => value == next && index + 1 == next_index,
        _ => false,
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
