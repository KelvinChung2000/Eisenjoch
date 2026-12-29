mod recoded;

use std::ops::Range;

use num_bigint::BigUint;

use crate::operation::Value;
use crate::rewrite::Rewriter;
use crate::target::{Choice, Cost, Extent, Picoseconds, Sites, TargetCosts};
use recoded::Recoded;

/// The adders that multiply two variables.
///
/// Each digit of the multiplier has two bits and selects 0, 1, 2 or 3 times the
/// multiplicand. The top digit of a signed multiplier counts from -2 to 1. The digits of
/// the `recoded` form need no 3 times the multiplicand.
pub(crate) struct PartialProducts {
    recoded: Option<Recoded>,
    multiplicand: Extent,
    multiplier: Extent,
    width: u32,
    swapped: bool,
    cost: Cost,
}

const DIGIT: u32 = 2;

/// The multiples of the multiplicand that a digit selects from.
fn digit_choice(digit: &Range<u32>) -> Choice {
    match digit.len() {
        1 => Choice::TwoValues,
        _ => Choice::Digit,
    }
}

/// The part with the most digits that a full tree of adders can have, and the rest.
fn halves(digits: &Range<u32>) -> Option<(Range<u32>, Range<u32>)> {
    let count = digits.len() as u32;
    (count > 1).then(|| {
        let middle = digits.start + count.next_power_of_two() / 2;
        (digits.start..middle, middle..digits.end)
    })
}

/// An adder of `width` bits behind `low`, whose LUTs also select the other addend.
fn adder_of_digit(costs: &dyn TargetCosts, low: Cost, width: u32, choice: Choice) -> Cost {
    let of_digit = costs.adder_of_choice(width, choice);
    let of_low = low.delay.before(costs.adder(width).delay);
    Cost {
        sites: low.sites + of_digit.sites,
        blocks: low.blocks,
        delay: of_low.beside(of_digit.delay),
    }
}

/// The sum of two words of the same width and of a carry into their lowest bits.
fn sum_with_carry<'m>(
    rewriter: &Rewriter<'m>,
    addends: [Value<'m>; 2],
    carry: Option<Value<'m>>,
) -> Value<'m> {
    let Some(carry) = carry else {
        return rewriter.add(&addends);
    };
    let width = addends[0].width(rewriter.api());
    let sum = rewriter.add(&addends.map(|addend| rewriter.concat(&[addend, carry])));
    rewriter.extract(sum, 1, width)
}

/// A partial product without the bits below its weight. `carry` still has to be added to it.
struct Partial<'m> {
    value: Value<'m>,
    carry: Option<Value<'m>>,
}

struct Operands<'m> {
    multiplicand: Value<'m>,
    triple: Option<Value<'m>>,
    multiplier: Value<'m>,
}

impl PartialProducts {
    /// The smallest form of the low `width` bits of the product.
    pub(crate) fn plan(costs: &dyn TargetCosts, operands: [Extent; 2], width: u32) -> Self {
        let [left, right] = operands.map(|extent| {
            Extent {
                width: extent.width.max(1),
                ..extent
            }
            .within(width)
        });
        [(left, right, false), (right, left, true)]
            .into_iter()
            .flat_map(|(multiplicand, multiplier, swapped)| {
                let plan = |recoded| Self {
                    recoded,
                    multiplicand,
                    multiplier,
                    width,
                    swapped,
                    cost: Cost::default(),
                };
                let recoded = Recoded::new([multiplicand, multiplier], width);
                let recoded = recoded.map(|recoded| plan(Some(recoded)));
                [Some(plan(None)), recoded]
            })
            .flatten()
            .map(|plan| Self {
                cost: plan.total_cost(costs),
                ..plan
            })
            .min_by_key(Self::rank)
            .expect("there are two operands")
    }

    pub(crate) fn cost(&self) -> Cost {
        self.cost
    }

    fn rank(&self) -> (Sites, Picoseconds) {
        (self.cost.sites, self.cost.delay.total())
    }

    fn total_cost(&self, costs: &dyn TargetCosts) -> Cost {
        if let Some(recoded) = &self.recoded {
            return recoded.cost(costs);
        }
        let triple = match self.triple_width() {
            Some(width) => costs.adder(width - 1),
            None => Cost::default(),
        };
        let bits = 0..self.multiplier.width;
        let product = self.cost_of(costs, bits.clone());
        let last = match self.is_negative(&bits) && Self::split(&bits).is_none() {
            true => costs.adder(self.extent(&bits).width),
            false => Cost::default(),
        };
        triple.before(product).before(last)
    }

    fn cost_of(&self, costs: &dyn TargetCosts, bits: Range<u32>) -> Cost {
        let Some((low, high)) = Self::split(&bits) else {
            return costs.mux(self.extent(&bits).width, digit_choice(&bits));
        };
        let shift = high.start - low.start;
        let carry = u32::from(self.pending_carry(&high));
        let width = self.extent(&bits).width - shift + carry;
        let low = self.cost_of(costs, low);
        if Self::split(&high).is_some() {
            let addends = low.beside(self.cost_of(costs, high));
            return addends.before(costs.adder(width));
        }
        adder_of_digit(costs, low, width, digit_choice(&high))
    }

    /// The width of 3 times the multiplicand, if a digit selects it.
    fn triple_width(&self) -> Option<u32> {
        let positive_bits = self.multiplier.width - u32::from(self.multiplier.signed);
        (positive_bits >= DIGIT)
            .then(|| self.extent(&(0..DIGIT)).width)
            .filter(|width| *width > 1)
    }

    fn is_negative(&self, bits: &Range<u32>) -> bool {
        self.multiplier.signed && bits.end == self.multiplier.width
    }

    fn pending_carry(&self, bits: &Range<u32>) -> bool {
        self.is_negative(bits) && Self::split(bits).is_none()
    }

    /// The extent of the multiplicand times these bits of the multiplier.
    fn extent(&self, bits: &Range<u32>) -> Extent {
        let digits = Extent {
            width: bits.len() as u32,
            signed: self.is_negative(bits),
        };
        let product = match (digits.signed, digits.width) {
            (false, 1) => self.multiplicand,
            _ => self.multiplicand.times(digits),
        };
        product.within(self.width - bits.start)
    }

    fn split(bits: &Range<u32>) -> Option<(Range<u32>, Range<u32>)> {
        let digits = 0..(bits.len() as u32).div_ceil(DIGIT);
        halves(&digits).map(|(low, _)| {
            let middle = bits.start + low.end * DIGIT;
            (bits.start..middle, middle..bits.end)
        })
    }

    pub(crate) fn build<'m>(&self, rewriter: &Rewriter<'m>, operands: [Value<'m>; 2]) -> Value<'m> {
        let [left, right] = operands;
        let (multiplicand, multiplier) = if self.swapped {
            (right, left)
        } else {
            (left, right)
        };
        let Extent { width, signed } = self.multiplicand;
        let multiplicand = rewriter.resize(multiplicand, width, signed);
        if let Some(recoded) = &self.recoded {
            return recoded.build(rewriter, multiplicand, multiplier);
        }
        let operands = Operands {
            multiplicand,
            triple: self.triple_width().map(|width| {
                rewriter.add(&[
                    rewriter.shift_left(multiplicand, 1, width, signed),
                    rewriter.resize(multiplicand, width, signed),
                ])
            }),
            multiplier: rewriter.resize(multiplier, self.multiplier.width, false),
        };
        let bits = 0..self.multiplier.width;
        let Partial { value, carry } = self.build_bits(rewriter, &operands, bits.clone());
        let value = match carry {
            Some(carry) => {
                let width = self.extent(&bits).width;
                rewriter.add(&[value, rewriter.zero_extend(carry, width)])
            }
            None => value,
        };
        rewriter.resize(value, self.width, self.extent(&bits).signed)
    }

    fn build_bits<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        operands: &Operands<'m>,
        bits: Range<u32>,
    ) -> Partial<'m> {
        let Some((low, high)) = Self::split(&bits) else {
            return self.build_digit(rewriter, operands, bits);
        };
        let shift = high.start - low.start;
        let signs = [&low, &high].map(|bits| self.extent(bits).signed);
        let width = self.extent(&bits).width;
        let low = self.build_bits(rewriter, operands, low).value;
        let high = self.build_bits(rewriter, operands, high);
        let low_width = low.width(rewriter.api());
        let overlap = rewriter.extract(low, shift, low_width - shift);
        let addends = [
            rewriter.resize(overlap, width - shift, signs[0]),
            rewriter.resize(high.value, width - shift, signs[1]),
        ];
        let sum = sum_with_carry(rewriter, addends, high.carry);
        Partial {
            value: rewriter.concat(&[sum, rewriter.extract(low, 0, shift)]),
            carry: None,
        }
    }

    fn build_digit<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        operands: &Operands<'m>,
        bits: Range<u32>,
    ) -> Partial<'m> {
        let Extent { signed, .. } = self.multiplicand;
        let width = self.extent(&bits).width;
        let bit = |index| rewriter.extract(operands.multiplier, index, 1);
        let zero = rewriter.constant(width, &BigUint::ZERO);
        let once = rewriter.resize(operands.multiplicand, width, signed);
        let twice = rewriter.shift_left(operands.multiplicand, 1, width, signed);
        let has_two_bits = bits.len() as u32 == DIGIT;
        let low = bit(bits.start);
        let positive = rewriter.mux(low, once, zero);
        if self.is_negative(&bits) {
            let sign = bit(bits.end - 1);
            let negated = |value| rewriter.xor(&[value, rewriter.replicate(sign, width)]);
            let magnitude = match has_two_bits {
                true => rewriter.mux(sign, rewriter.mux(low, once, twice), positive),
                false => positive,
            };
            return Partial {
                value: negated(magnitude),
                carry: Some(sign),
            };
        }
        let value = match (has_two_bits, operands.triple) {
            (true, Some(triple)) => {
                let triple = rewriter.resize(triple, width, signed);
                let high = bit(bits.start + 1);
                rewriter.mux(high, rewriter.mux(low, triple, twice), positive)
            }
            _ => positive,
        };
        Partial { value, carry: None }
    }
}
