use num_bigint::BigUint;

use super::net::Net;
use crate::ffi::Api;
use crate::passes::arith_combine::sum::Term;

/// The numbers that a sum adds. A tree of adders takes a single bit at the carry input
/// of each adder, so there is one single less than there are rows, or fewer.
pub(super) struct Addends<'m> {
    /// Each has the width of the sum, with the lowest bit first.
    pub(super) rows: Vec<Vec<Net<'m>>>,
    pub(super) singles: Vec<Net<'m>>,
}

/// The rows to add before `rows` adders have a carry input for each of `singles`.
fn missing_rows(rows: usize, singles: usize) -> usize {
    (singles + 1).saturating_sub(rows).div_ceil(2)
}

/// How many bits a row has below the copies of its highest one.
fn active_width(row: &[Net<'_>]) -> usize {
    let copies = row.iter().rev().take_while(|net| Some(*net) == row.last());
    row.len() - copies.count()
}

impl<'m> Addends<'m> {
    /// The numbers whose sum has the low `width` bits of the sum of `terms`.
    pub(super) fn of(api: &'static Api, terms: &[Term<'m>], width: usize) -> Self {
        let modulus = BigUint::from(1_u8) << width;
        let mut constant = BigUint::ZERO;
        let mut subtract = |number: u8| constant += &modulus - number;
        let mut addends = Self {
            rows: Vec::new(),
            singles: Vec::new(),
        };
        let mut numbers = Vec::new();
        for term in terms {
            let bits = term.word.bits(api).into_iter().take(width);
            let row = bits.map(|bit| Net::behind(api, bit).inverted_if(term.negative));
            let row: Vec<_> = row.collect();
            if term.negative {
                numbers.push(BigUint::from(1_u8));
            }
            if let Some(number) = number(&row) {
                numbers.push(number);
                continue;
            }
            let (first, rest) = row.split_first().expect("a sum has bits");
            match rest {
                [padding, others @ ..] if others.iter().all(|net| net == padding) => {
                    if *padding == Net::Constant(false) {
                        addends.singles.push(*first);
                        continue;
                    }
                    if *padding == Net::Constant(true) {
                        subtract(2);
                        addends.singles.push(*first);
                        continue;
                    }
                    if padding == first {
                        subtract(1);
                        addends.singles.push(!*first);
                        continue;
                    }
                }
                _ => {}
            }
            addends.rows.push(row);
        }
        constant += numbers.iter().sum::<BigUint>();
        addends.add_constant(&(constant % modulus), width);
        addends.rows.sort_by_key(|row| active_width(row));
        addends
    }

    /// Adds a small constant as singles, if that takes no more rows than one for it.
    fn add_constant(&mut self, constant: &BigUint, width: usize) {
        let (rows, singles) = (self.rows.len(), self.singles.len());
        let with_row = rows + 1 + missing_rows(rows + 1, singles);
        let ones = usize::try_from(constant).ok();
        let ones = ones.filter(|ones| {
            let singles = singles.checked_add(*ones);
            singles.is_some_and(|singles| rows + missing_rows(rows, singles) <= with_row)
        });
        match ones {
            Some(ones) => {
                let ones = std::iter::repeat_n(Net::Constant(true), ones);
                self.singles.extend(ones);
            }
            None => self.rows.push(Net::of_constant(constant, width)),
        }
        for _ in 0..missing_rows(self.rows.len(), self.singles.len()) {
            let mut row = vec![Net::Constant(false); width];
            if let Some(single) = self.singles.pop() {
                row[0] = single;
            }
            self.rows.push(row);
        }
    }
}

fn number(row: &[Net<'_>]) -> Option<BigUint> {
    let mut number = BigUint::ZERO;
    for (index, net) in (0..).zip(row) {
        number.set_bit(index, net.constant()?);
    }
    Some(number)
}
