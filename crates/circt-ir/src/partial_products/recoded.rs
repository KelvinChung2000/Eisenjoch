use std::ops::Range;

use num_bigint::BigUint;

use super::{adder_of_digit, halves, sum_with_carry, DIGIT};
use crate::operation::Value;
use crate::rewrite::Rewriter;
use crate::target::{Choice, Cost, Extent, TargetCosts};

/// The rows of a multiplier with radix-4 Booth recoding.
///
/// Digit `k` reads the bits `2k - 1` to `2k + 1` and counts from -2 to 2, so that no row
/// needs 3 times the multiplicand. A negative row is the complement, and the adder that
/// joins it to the next one takes the missing 1 as its carry input.
pub(super) struct Recoded {
    multiplicand: Extent,
    /// The width of the multiplier, which has no sign.
    multiplier: u32,
    width: u32,
}

/// The sum of some rows, less the 1 that the last one of them lacks if it is negative.
struct Rows<'m> {
    value: Value<'m>,
    is_negative: Option<Value<'m>>,
}

impl Recoded {
    /// Returns `None` for a multiplier with a sign that the product shows.
    pub(super) fn new([multiplicand, multiplier]: [Extent; 2], width: u32) -> Option<Self> {
        (!multiplier.signed).then_some(Self {
            multiplicand,
            multiplier: multiplier.width,
            width,
        })
    }

    fn digits(&self) -> Range<u32> {
        0..(self.multiplier / DIGIT + 1).min(self.width.div_ceil(DIGIT))
    }

    pub(super) fn cost(&self, costs: &dyn TargetCosts) -> Cost {
        self.cost_of(costs, self.digits())
    }

    fn cost_of(&self, costs: &dyn TargetCosts, digits: Range<u32>) -> Cost {
        let Some((low, high)) = halves(&digits) else {
            return costs.mux(self.logic_width(digits.start), self.choice(digits.start));
        };
        let width = self.extent(&digits).width - passed(&low);
        let is_row = halves(&low).is_none();
        let low = self.cost_of(costs, low);
        if halves(&high).is_some() {
            let addends = low.beside(self.cost_of(costs, high));
            return addends.before(costs.adder(width));
        }
        let choice = self.choice(high.start);
        let above = match is_row {
            true => width - DIGIT,
            false => width,
        };
        Cost {
            sites: low.sites + costs.adder_of_choice(above, choice).sites,
            ..adder_of_digit(costs, low, width, choice)
        }
    }

    /// The bits of a row that need a LUT. The top bit of the complement of a multiplicand
    /// without a sign is a bit of the multiplier.
    fn logic_width(&self, digit: u32) -> u32 {
        let row = self.extent(&(digit..digit + 1));
        row.width - u32::from(row.signed && !self.multiplicand.signed)
    }

    fn choice(&self, digit: u32) -> Choice {
        match self.multiplier.saturating_sub(DIGIT * digit) {
            0 => Choice::TwoValues,
            1 if digit == 0 => Choice::TwoValues,
            _ => Choice::Digit,
        }
    }

    fn can_be_negative(&self, digit: u32) -> bool {
        DIGIT * digit + 1 < self.multiplier
    }

    /// The extent of the sum of these rows.
    fn extent(&self, digits: &Range<u32>) -> Extent {
        let Extent { width, signed } = self.multiplicand;
        let first = DIGIT * digits.start;
        let extent = match self.can_be_negative(digits.end - 1) {
            true => Extent::signed(width + DIGIT * digits.len() as u32 - u32::from(signed)),
            false => Extent {
                width: width + self.multiplier - first,
                signed,
            },
        };
        extent.within(self.width - first)
    }

    pub(super) fn build<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        multiplicand: Value<'m>,
        multiplier: Value<'m>,
    ) -> Value<'m> {
        let digits = self.digits();
        let Extent { signed, .. } = self.extent(&digits);
        let Rows { value, is_negative } =
            self.build_rows(rewriter, [multiplicand, multiplier], digits);
        assert!(
            is_negative.is_none(),
            "the last row of a multiplier without a sign is complete"
        );
        rewriter.resize(value, self.width, signed)
    }

    fn build_rows<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        operands: [Value<'m>; 2],
        digits: Range<u32>,
    ) -> Rows<'m> {
        let Some((low, high)) = halves(&digits) else {
            return self.build_row(rewriter, operands, digits.start);
        };
        let [low_extent, high_extent] = [&low, &high].map(|digits| self.extent(digits));
        let passed = passed(&low);
        let width = self.extent(&digits).width - passed;
        let low = self.build_rows(rewriter, operands, low);
        let high = self.build_rows(rewriter, operands, high);
        let carry = low.is_negative.expect("only the last digit has no sign");
        let above = rewriter.extract(low.value, passed, low_extent.width - passed);
        let addends = [
            rewriter.resize(above, width, low_extent.signed),
            rewriter.shift_left(high.value, DIGIT, width, high_extent.signed),
        ];
        let sum = sum_with_carry(rewriter, addends, Some(carry));
        Rows {
            value: match passed {
                0 => sum,
                _ => rewriter.concat(&[sum, rewriter.extract(low.value, 0, passed)]),
            },
            is_negative: high.is_negative,
        }
    }

    fn build_row<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        [multiplicand, multiplier]: [Value<'m>; 2],
        digit: u32,
    ) -> Rows<'m> {
        let Extent { width, .. } = self.extent(&(digit..digit + 1));
        let first = DIGIT * digit;
        let bit =
            |index: u32| (index < self.multiplier).then(|| rewriter.extract(multiplier, index, 1));
        let below = first.checked_sub(1).and_then(bit);
        let (low, high) = (bit(first), bit(first + 1));
        let Extent { signed, .. } = self.multiplicand;
        let zero = rewriter.constant(width, &BigUint::ZERO);
        let once = rewriter.resize(multiplicand, width, signed);
        let twice = || rewriter.shift_left(multiplicand, 1, width, signed);
        let is_twice = match (low, high) {
            (Some(low), Some(high)) => Some(rewriter.xor(&[low, high])),
            (low, None) => low.filter(|_| below.is_some()),
            (None, Some(_)) => unreachable!("the bits of a digit follow each other"),
        };
        let is_once = match (below, low) {
            (Some(below), Some(low)) => rewriter.xor(&[below, low]),
            (one, other) => one.or(other).expect("a digit has a bit"),
        };
        let otherwise = is_twice.map_or(zero, |select| rewriter.mux(select, twice(), zero));
        let magnitude = rewriter.mux(is_once, once, otherwise);
        let Some(sign) = high else {
            return Rows {
                value: magnitude,
                is_negative: None,
            };
        };
        if self.width - first <= DIGIT {
            return Rows {
                value: negated_if(rewriter, sign, magnitude),
                is_negative: None,
            };
        }
        Rows {
            value: rewriter.xor(&[magnitude, rewriter.replicate(sign, width)]),
            is_negative: Some(sign),
        }
    }
}

/// The low bits of the first half that reach the sum without an adder. The adder starts at
/// the last digit of that half, which lacks a 1 if it is negative.
fn passed(low: &Range<u32>) -> u32 {
    DIGIT * (low.len() as u32 - 1)
}

/// The two's complement of up to two bits, which needs no carry chain.
fn negated_if<'m>(rewriter: &Rewriter<'m>, sign: Value<'m>, magnitude: Value<'m>) -> Value<'m> {
    if magnitude.width(rewriter.api()) == 1 {
        return magnitude;
    }
    let [low, high] = [0, 1].map(|index| rewriter.extract(magnitude, index, 1));
    let borrow = rewriter.and(&[sign, low]);
    rewriter.concat(&[rewriter.xor(&[high, borrow]), low])
}
