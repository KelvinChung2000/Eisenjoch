use super::net::{known_sum, Net};

/// A carry chain that adds two bits at each place. Of the two, a constant comes before
/// a net and a net before an inverted one, because the carry selects the first one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Chain<'m> {
    pub(super) pairs: Vec<[Net<'m>; 2]>,
    pub(super) carry: Net<'m>,
}

/// What the bits of a sum above its chain are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Above<'m> {
    Nothing,
    /// The carry out of the chain, and then copies of a net.
    CarryThen(Net<'m>),
    /// Copies of the inverted carry out.
    InvertedCarry,
    /// Copies of the highest bit of the chain.
    HighestBit,
}

/// A sum whose chain has only the places that need it.
pub(super) struct ShortSum<'m> {
    /// The bits below the chain.
    pub(super) low: Vec<Net<'m>>,
    pub(super) chain: Chain<'m>,
    pub(super) above: Above<'m>,
}

fn in_order<'m>([one, other]: [Net<'m>; 2]) -> [Net<'m>; 2] {
    let rank = |net| match net {
        Net::Constant(_) => 0,
        Net::Signal { inverted, .. } => 1 + u8::from(inverted),
    };
    match rank(other) < rank(one) {
        true => [other, one],
        false => [one, other],
    }
}

/// The sum and the carry of the lowest place where the chain can do without it. A place
/// that inverts its carry stays, because the inverter would take as much.
fn known_place<'m>([one, other]: [Net<'m>; 2], carry: Net<'m>) -> Option<[Net<'m>; 2]> {
    let known = known_sum([one, other, carry]);
    known.filter(|[sum, carry]| carry.constant().is_some() || *sum != !*carry)
}

impl<'m> Chain<'m> {
    pub(super) fn new(pairs: impl IntoIterator<Item = [Net<'m>; 2]>, carry: Net<'m>) -> Self {
        Self {
            pairs: pairs.into_iter().map(in_order).collect(),
            carry,
        }
    }

    /// The chain with a carry out if `large` is at least `small`.
    pub(super) fn at_least(large: &[Net<'m>], small: &[Net<'m>]) -> Self {
        let pairs = large.iter().zip(small);
        Self::new(
            pairs.map(|(large, small)| [*large, !*small]),
            Net::Constant(true),
        )
    }

    pub(super) fn has_constants_only(&self) -> bool {
        let mut pairs = self.pairs.iter();
        pairs.all(|[first, _]| first.constant().is_some())
    }

    pub(super) fn sum(mut self) -> ShortSum<'m> {
        let mut low = Vec::new();
        for [one, other] in &self.pairs {
            let Some([sum, carry]) = known_place([*one, *other], self.carry) else {
                break;
            };
            low.push(sum);
            self.carry = carry;
        }
        self.pairs.drain(..low.len());
        let above = self.shorten();
        ShortSum {
            low,
            chain: self,
            above,
        }
    }

    /// Takes off the highest places that repeat others.
    fn shorten(&mut self) -> Above<'m> {
        let Some(&[one, other]) = self.pairs.last() else {
            return Above::Nothing;
        };
        let copies = self.pairs.iter().rev();
        let copies = copies.take_while(|pair| **pair == [one, other]).count();
        let first_copy = self.pairs.len() - copies;
        let (length, above) = if one == other {
            (first_copy, Above::CarryThen(one))
        } else if one == !other {
            (first_copy, Above::InvertedCarry)
        } else if copies > 2 {
            (first_copy + 2, Above::HighestBit)
        } else {
            (self.pairs.len(), Above::Nothing)
        };
        self.pairs.truncate(length);
        above
    }

    /// The chain without the places that its carry out does not depend on.
    pub(super) fn carry_only(self) -> Self {
        let mut carry = self.carry;
        let mut kept: Vec<[Net<'m>; 2]> = Vec::new();
        for [one, other] in self.pairs {
            if one == !other {
                continue;
            }
            if one == other {
                kept.clear();
                carry = one;
                continue;
            }
            if kept.is_empty() {
                if let Some([_, next]) = known_place([one, other], carry) {
                    carry = next;
                    continue;
                }
            }
            let pair = [one, other];
            let inverse = in_order([!one, !other]);
            if kept
                .last()
                .is_some_and(|last| *last == pair || *last == inverse)
            {
                kept.pop();
            }
            kept.push(pair);
        }
        Self { pairs: kept, carry }
    }
}
