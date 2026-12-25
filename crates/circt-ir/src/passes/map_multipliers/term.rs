use std::iter;

use crate::ffi::Api;
use crate::known_bits::extent;
use crate::operation::Value;
use crate::target::Extent;
use crate::wiring::Bit;

const ZERO: Bit<'static> = Bit::Constant(false);

/// An integer in its lowest bits. The bits above them are zero, or copies of the top
/// one if it is signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Term<'m> {
    pub(super) bits: Vec<Bit<'m>>,
    pub(super) signed: bool,
}

impl<'m> Term<'m> {
    pub(super) fn of(api: &'static Api, value: Value<'m>) -> Self {
        let Extent { width, signed } = extent(api, value);
        let bits = Bit::all(api, value).take(width as usize).collect();
        Self { bits, signed }.trimmed()
    }

    /// The same integer without the top bits that repeat what follows them.
    pub(super) fn trimmed(mut self) -> Self {
        if self.signed {
            while matches!(self.bits[..], [.., next, top] if next == top) {
                self.bits.pop();
            }
            self.signed = self.bits.last().is_some_and(|top| *top != ZERO);
        }
        while !self.signed && self.bits.last() == Some(&ZERO) {
            self.bits.pop();
        }
        self
    }

    pub(super) fn width(&self) -> u32 {
        self.bits.len() as u32
    }

    pub(super) fn extent(&self) -> Extent {
        Extent {
            width: self.width(),
            signed: self.signed,
        }
    }

    /// The lowest `width` bits of the integer.
    pub(super) fn extended(&self, width: u32) -> Vec<Bit<'m>> {
        let fill = match (self.signed, self.bits.last()) {
            (true, Some(top)) => *top,
            _ => ZERO,
        };
        let bits = self.bits.iter().copied().chain(iter::repeat(fill));
        bits.take(width as usize).collect()
    }

    /// The same integer as a signed one.
    pub(super) fn into_signed(mut self) -> Self {
        if !self.signed {
            self.bits.push(ZERO);
            self.signed = true;
        }
        self
    }

    /// The number of factors two that the constant bits show.
    pub(super) fn trailing_zeros(&self) -> u32 {
        self.bits.iter().take_while(|bit| **bit == ZERO).count() as u32
    }

    pub(super) fn is_zero(&self) -> bool {
        self.bits.iter().all(|bit| *bit == ZERO)
    }

    /// The bits from `low` on, as the integer above them.
    pub(super) fn above(&self, low: u32) -> Self {
        let bits = self.bits.iter().skip(low as usize).copied().collect();
        let above = Self {
            bits,
            signed: self.signed,
        };
        match (above.bits.is_empty(), self.signed) {
            (true, true) => Self {
                bits: self.bits.last().copied().into_iter().collect(),
                signed: true,
            },
            _ => above,
        }
    }

    /// The lowest `width` bits, which are the whole integer if it has no more.
    pub(super) fn within(self, width: u32) -> Self {
        match self.width() > width {
            true => Self {
                bits: self.extended(width),
                signed: false,
            },
            false => self,
        }
    }

    /// Whether a port of `width` bits holds the integer.
    pub(super) fn fits(&self, width: u32, signed: bool) -> bool {
        holds(self.extent(), width, signed)
    }
}

/// Whether a word of `width` bits holds every integer with this extent.
pub(super) fn holds(extent: Extent, width: u32, signed: bool) -> bool {
    match (signed, extent.signed) {
        (true, false) => extent.width < width,
        (false, true) => false,
        _ => extent.width <= width,
    }
}
