use std::ops::Range;

use crate::product::Product;
use crate::target::{Delay, Delays, Picoseconds, TargetCosts};

const LUT_INPUTS: f64 = 6.0;
/// The LUT of an adder reads one bit of an operand and four signals for the other.
const LEAVES_IN_ADDER_LUT: f64 = 4.0;
const ROUNDING: f64 = 1e-6;

/// One bit behind a cone of gates, which technology mapping balances. An input
/// that settles late goes through fewer LUTs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Bit {
    /// When the last input of the cone settles.
    inputs: f64,
    /// When the output would settle if a cone could use a part of a LUT.
    output: f64,
}

impl Bit {
    fn at(time: Picoseconds) -> Self {
        let time = time.0 as f64;
        Self {
            inputs: time,
            output: time,
        }
    }

    /// When the cone settles, if the LUT that reads it takes in `leaves` of its signals.
    fn settled(self, lut: Picoseconds, leaves: f64) -> Picoseconds {
        let levels = (self.output - self.inputs) / lut.0 as f64 - leaves.log(LUT_INPUTS);
        Picoseconds(self.inputs as u64) + lut * (levels - ROUNDING).ceil().max(0.0) as u64
    }

    fn beside(self, other: Self) -> Self {
        Self {
            inputs: self.inputs.max(other.inputs),
            output: self.output.max(other.output),
        }
    }

    fn through_gate(lut: Picoseconds, sources: impl Iterator<Item = Self> + Clone) -> Self {
        let latest = sources.clone().fold(Self::default(), Self::beside);
        let lut = lut.0 as f64;
        let leaves = sources.map(|source| LUT_INPUTS.powf((source.output - latest.output) / lut));
        Self {
            output: latest.output + lut * leaves.sum::<f64>().max(1.0).log(LUT_INPUTS),
            ..latest
        }
    }

    /// The bit at `share` of the way from `self` to `highest`.
    fn towards(self, highest: Self, share: f64) -> Self {
        let between = |from: f64, to: f64| from + (to - from) * share;
        Self {
            inputs: between(self.inputs, highest.inputs),
            output: between(self.output, highest.output),
        }
    }
}

/// When the bits of a word settle, between its lowest and its highest one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Arrival {
    lowest: Bit,
    highest: Bit,
}

impl Arrival {
    pub(super) fn at(delay: Delay) -> Self {
        Self {
            lowest: Bit::at(delay.lowest_bit),
            highest: Bit::at(delay.total()),
        }
    }

    pub(super) fn of_all_bits(time: Picoseconds) -> Self {
        Self::at(Delay::of_all_bits(time))
    }

    fn settled(self, lut: Picoseconds, leaves: f64) -> Delay {
        let lowest_bit = self.lowest.settled(lut, leaves);
        Delay {
            lowest_bit,
            carry: self.highest.settled(lut, leaves).saturating_sub(lowest_bit),
        }
    }

    pub(super) fn is_later_than(self, other: Self) -> bool {
        let is_later =
            |bit: Bit, other: Bit| bit.inputs > other.inputs || bit.output > other.output;
        is_later(self.lowest, other.lowest) || is_later(self.highest, other.highest)
    }
}

/// Where technology mapping adds a term of a sum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Word,
    /// A single bit. One of them takes the carry input of the adder.
    Carry,
    /// A product that brings the adder of its DSP.
    Dsp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Addends {
    words: usize,
    carries: usize,
    settled: Delay,
    /// The same, if the LUTs of the adder take in the last gates of one word.
    merged: Delay,
}

impl Addends {
    fn beside(self, other: Self) -> Self {
        let merged = [
            self.merged.beside(other.settled),
            self.settled.beside(other.merged),
        ];
        let [first, second] = merged;
        Self {
            words: self.words + other.words,
            carries: self.carries + other.carries,
            settled: self.settled.beside(other.settled),
            merged: match first.total() <= second.total() {
                true => first,
                false => second,
            },
        }
    }
}

/// The terms of a sum. A sum that only another sum reads passes its terms on,
/// because technology mapping adds up all of them in one chain.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Terms {
    in_luts: Addends,
    in_dsps: Addends,
}

impl Terms {
    pub(super) fn beside(self, other: Self) -> Self {
        Self {
            in_luts: self.in_luts.beside(other.in_luts),
            in_dsps: self.in_dsps.beside(other.in_dsps),
        }
    }
}

/// What the form of a multiplication changes in the timing.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ProductDelays {
    pub(crate) in_luts: Delay,
    /// The number of blocks in series, or 0 without a form in DSPs.
    pub(crate) dsps: u64,
}

impl ProductDelays {
    pub(super) fn of(costs: &dyn TargetCosts, product: &Product) -> Self {
        Self {
            in_luts: product.in_luts(costs).delay,
            dsps: product.in_dsps(costs).map_or(0, |cost| cost.dsps.0),
        }
    }

    /// The product of this one and a further factor. It has a form in DSPs if both
    /// have one.
    pub(super) fn before(self, next: Self) -> Self {
        Self {
            in_luts: self.in_luts.before(next.in_luts),
            dsps: match self.dsps.min(next.dsps) {
                0 => 0,
                _ => self.dsps + next.dsps,
            },
        }
    }
}

/// The levels of a tree of LUTs that joins `inputs` signals.
pub(super) fn lut_levels(inputs: u32) -> u64 {
    f64::from(inputs).log(LUT_INPUTS).ceil().max(1.0) as u64
}

/// The levels of 3:2 compressors that bring `terms` numbers down to two.
fn compressor_levels(mut terms: usize) -> u64 {
    let mut levels = 0;
    while terms > 2 {
        terms -= terms / 3;
        levels += 1;
    }
    levels
}

impl Delays {
    pub(super) fn settled(&self, inputs: impl Iterator<Item = Arrival>) -> Delay {
        let settled = inputs.map(|input| input.settled(self.lut, 1.0));
        settled.fold(Delay::default(), Delay::beside)
    }

    pub(super) fn wires(&self, inputs: impl Iterator<Item = Arrival>) -> Arrival {
        inputs.fold(Arrival::default(), |latest, input| Arrival {
            lowest: latest.lowest.beside(input.lowest),
            highest: latest.highest.beside(input.highest),
        })
    }

    /// The bits in `part`, which is a share of the word.
    pub(super) fn extract(
        &self,
        inputs: impl Iterator<Item = Arrival>,
        part: &Range<f64>,
    ) -> Arrival {
        let Arrival { lowest, highest } = self.wires(inputs);
        Arrival {
            lowest: lowest.towards(highest, part.start),
            highest: lowest.towards(highest, part.end),
        }
    }

    pub(super) fn gates(&self, inputs: impl Iterator<Item = Arrival> + Clone) -> Arrival {
        Arrival {
            lowest: Bit::through_gate(self.lut, inputs.clone().map(|input| input.lowest)),
            highest: Bit::through_gate(self.lut, inputs.map(|input| input.highest)),
        }
    }

    /// An operator that reads all bits before it settles any.
    pub(super) fn block(
        &self,
        inputs: impl Iterator<Item = Arrival>,
        delay: Picoseconds,
    ) -> Arrival {
        Arrival::of_all_bits(self.settled(inputs).total() + delay)
    }

    pub(super) fn product(
        &self,
        inputs: impl Iterator<Item = Arrival>,
        product: ProductDelays,
        in_dsps: bool,
    ) -> Arrival {
        match product.dsps.checked_sub(1).filter(|_| in_dsps) {
            Some(following) => self.block(inputs, self.multiply + self.cascade * following),
            None => Arrival::at(self.settled(inputs).before(product.in_luts)),
        }
    }

    /// Whether the DSPs give the product earlier than LUTs.
    pub(super) fn is_faster_in_dsps(&self, product: ProductDelays) -> bool {
        let in_dsps = product
            .dsps
            .checked_sub(1)
            .map(|following| self.multiply + self.cascade * following);
        in_dsps.is_some_and(|in_dsps| in_dsps < product.in_luts.total())
    }

    pub(super) fn term(&self, arrival: Arrival, place: Place) -> Terms {
        let addends = |words, carries| Addends {
            words,
            carries,
            settled: arrival.settled(self.lut, 1.0),
            merged: arrival.settled(self.lut, LEAVES_IN_ADDER_LUT),
        };
        let (in_luts, in_dsps) = match place {
            Place::Word => (addends(1, 0), Addends::default()),
            Place::Carry => (addends(0, 1), Addends::default()),
            Place::Dsp => (Addends::default(), addends(1, 0)),
        };
        Terms { in_luts, in_dsps }
    }

    /// Adds up the terms in LUTs first, and then the products in one DSP each.
    pub(super) fn sum(&self, Terms { in_luts, in_dsps }: Terms, adder: Delay) -> Arrival {
        let words = in_luts.words + in_luts.carries.saturating_sub(1);
        let compressors = Delay::of_all_bits(self.lut * compressor_levels(words));
        let added = match words + in_luts.carries.min(1) {
            0 | 1 => in_luts.settled,
            _ if words > 2 => in_luts.settled.before(compressors).before(adder),
            _ => in_luts.merged.before(adder),
        };
        let Some(following) = in_dsps.words.checked_sub(1) else {
            return Arrival::at(added);
        };
        let first = match words + in_luts.carries {
            0 => in_dsps.settled.total(),
            _ => (added.total() + self.accumulate).max(in_dsps.settled.total()),
        };
        Arrival::of_all_bits(first + self.accumulate * following as u64)
    }
}
