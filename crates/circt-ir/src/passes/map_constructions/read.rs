use std::collections::HashSet;

use num_bigint::BigUint;

use super::nets::{Net, Nets};
use super::operator::Operator;
use crate::cell::Setting;
use crate::operation::{Operation, Value};
use crate::passes::arith_combine::sum::{Sum, Term};
use crate::passes::cover_luts::is_within;
use crate::target::OperandLimit;
use crate::technology::constructions::Constructions;
use crate::view::{Constant, HwModule, OpKind, Predicate};
use crate::word::Word;

const ADD: &str = "$add";
const SUM: &str = "$sum";

/// An op of a design as an output of an operator.
pub(super) struct Request<'m> {
    pub(super) root: Operation<'m>,
    pub(super) operator: Operator,
    pub(super) output: &'static str,
    /// Whether the op is the complement of the output.
    pub(super) is_inverted: bool,
}

/// The sums, the differences and the order comparisons of a module that are too wide for the
/// LUT mapper to read.
pub(super) fn requests<'m>(
    constructions: &Constructions,
    nets: &mut Nets<'m>,
    module: HwModule<'m>,
) -> Vec<Request<'m>> {
    let api = module.operation().api;
    let mut sums = Vec::new();
    let mut requests = Vec::new();
    for root in module.operation().body() {
        match OpKind::read(root) {
            Some(OpKind::Add | OpKind::Sub) if !is_within(OperandLimit::SUM, root) => {
                sums.extend(Sum::read(api, Word::whole(api, root.results()[0])));
            }
            Some(OpKind::ICmp(predicate)) if !is_within(OperandLimit::COMPARISON, root) => {
                requests.extend(comparison(constructions, nets, root, predicate));
            }
            _ => {}
        }
    }
    let nested = sums.iter().flat_map(|sum| &sum.nested);
    let nested = nested.map(|operation| operation.results()[0]);
    let nested: HashSet<_> = nested.collect();
    sums.retain(|sum| !nested.contains(&sum.root.results()[0]));
    requests.extend(sums.into_iter().map(|Sum { root, terms, .. }| Request {
        root,
        operator: sum(constructions, nets, &terms, root.results()[0].width(api)),
        output: "Y",
        is_inverted: false,
    }));
    requests
}

fn sum<'m>(
    constructions: &Constructions,
    nets: &mut Nets<'m>,
    terms: &[Term<'m>],
    width: u32,
) -> Operator {
    let mut word = |term: &Term<'m>| -> Vec<Net> {
        let bits = term.word.bits(nets.api()).into_iter();
        bits.map(|bit| nets.net(bit)).collect()
    };
    let (one, other) = match terms {
        [] => (None, None),
        [term] => (None, Some(term)),
        [one, other] if !one.negative => (Some(one), Some(other)),
        [other, one] if !one.negative => (Some(one), Some(other)),
        _ => {
            let negative = terms.iter().enumerate();
            let negative = negative.fold(BigUint::ZERO, |mut bits, (at, term)| {
                bits.set_bit(at as u64, term.negative);
                bits
            });
            let count = terms.len() as u32;
            let parameters = vec![
                ("WIDTH".to_owned(), integer(width)),
                ("TERMS".to_owned(), integer(count)),
                (
                    "NEGATIVE".to_owned(),
                    Setting::Integer(Constant::new(count, &negative)),
                ),
            ];
            let inputs = vec![("T".to_owned(), terms.iter().flat_map(word).collect())];
            return Operator::new(constructions, SUM, parameters, inputs);
        }
    };
    let zero = || vec![Net::constant(false); width as usize];
    let one = one.map_or_else(zero, &mut word);
    let is_negative = other.is_some_and(|term| term.negative);
    let other = other.map_or_else(zero, word);
    addition(constructions, one, other, is_negative)
}

/// The sum of two words, or their difference as the sum with the complement and a carry.
fn addition(
    constructions: &Constructions,
    one: Vec<Net>,
    other: Vec<Net>,
    is_negative: bool,
) -> Operator {
    let parameters = vec![("WIDTH".to_owned(), integer(one.len() as u32))];
    let other = other.into_iter();
    let other = other.map(|net| net.inverted_if(is_negative));
    let inputs = vec![
        ("A".to_owned(), one),
        ("B".to_owned(), other.collect()),
        ("CI".to_owned(), vec![Net::constant(is_negative)]),
    ];
    Operator::new(constructions, ADD, parameters, inputs)
}

/// A comparison is a carry out of the difference. Returns `None` for a test for equality.
fn comparison<'m>(
    constructions: &Constructions,
    nets: &mut Nets<'m>,
    root: Operation<'m>,
    predicate: Predicate,
) -> Option<Request<'m>> {
    let (is_swapped, is_signed, is_inverted) = match predicate {
        Predicate::Uge => (false, false, false),
        Predicate::Ult => (false, false, true),
        Predicate::Ule => (true, false, false),
        Predicate::Ugt => (true, false, true),
        Predicate::Sge => (false, true, false),
        Predicate::Slt => (false, true, true),
        Predicate::Sle => (true, true, false),
        Predicate::Sgt => (true, true, true),
        Predicate::Eq
        | Predicate::Ne
        | Predicate::CaseEq
        | Predicate::CaseNe
        | Predicate::WildcardEq
        | Predicate::WildcardNe => return None,
    };
    let operands: Vec<Value<'m>> = root.operands();
    let (large, small) = match is_swapped {
        true => (operands[1], operands[0]),
        false => (operands[0], operands[1]),
    };
    let [large, small] = [large, small].map(|value| nets.all(value));
    Some(Request {
        root,
        operator: addition(constructions, large, small, true),
        output: if is_signed { "SIGNED_CO" } else { "CO" },
        is_inverted,
    })
}

fn integer(value: u32) -> Setting {
    Setting::Integer(Constant::new(32, &BigUint::from(value)))
}
