use num_bigint::BigUint;

use crate::ffi::Api;
use crate::known_bits::{constant, constant_extent, extent};
use crate::operation::{Operation, Value};
use crate::partial_products::PartialProducts;
use crate::rewrite::Rewriter;
use crate::shift_add::ShiftAdd;
use crate::target::{Cost, Extent, Multiplier, TargetCosts};
use crate::word::Word;

#[derive(Clone)]
pub(crate) enum Factor {
    Variable(Extent),
    /// A constant that is not zero.
    Constant(BigUint),
}

impl Factor {
    /// Returns `None` for the constant zero.
    pub(crate) fn of(api: &'static Api, word: Word<'_>) -> Option<Self> {
        match word.constant(api) {
            Some(value) => (value != BigUint::ZERO).then_some(Self::Constant(value)),
            None => Some(Self::Variable(word.extent(api))),
        }
    }

    fn extent(&self, width: u32) -> Extent {
        match self {
            Self::Variable(extent) => *extent,
            Self::Constant(value) => constant_extent(value, width),
        }
        .within(width)
    }
}

/// A multiplication in a word of `width` bits. The multiplier itself is as narrow
/// as the operands allow. The trailing zeros of a constant become a shift.
pub(crate) struct Product {
    left: Extent,
    right: Factor,
    product: Extent,
    shift: u32,
    width: u32,
}

impl Product {
    pub(crate) fn new(left: Extent, right: Factor, width: u32) -> Self {
        let (right, shift) = match right {
            Factor::Variable(extent) => (Factor::Variable(extent), 0),
            Factor::Constant(value) => {
                let value = low_bits(&value, width);
                let shift = value.trailing_zeros().expect("the constant is not zero") as u32;
                (Factor::Constant(value >> shift), shift)
            }
        };
        let kept = width - shift;
        let left = left.within(kept);
        let product = left.times(right.extent(kept)).within(kept);
        Self {
            left,
            right: match right {
                Factor::Constant(value) => Factor::Constant(low_bits(&value, product.width)),
                Factor::Variable(extent) => Factor::Variable(extent),
            },
            product,
            shift,
            width,
        }
    }

    /// The extent of the result in its word.
    pub(crate) fn extent(&self) -> Extent {
        Extent {
            width: self.product.width + self.shift,
            ..self.product
        }
        .within(self.width)
    }

    /// The extents of the operands of the multiplier itself, and the width of its product.
    pub(crate) fn multiplier(&self) -> ([Extent; 2], u32) {
        let Extent { width, .. } = self.product;
        ([self.left, self.right.extent(width)], width)
    }

    /// The trailing zeros of a constant operand, which the multiplier leaves out.
    pub(crate) fn shift(&self) -> u32 {
        self.shift
    }

    pub(crate) fn in_dsps(&self, costs: &dyn TargetCosts) -> Option<Multiplier> {
        let ([left, right], width) = self.multiplier();
        costs.multiplier(left, right, width)
    }

    pub(crate) fn in_luts(&self, costs: &dyn TargetCosts) -> Cost {
        match &self.right {
            Factor::Variable(right) => self.partial_products(costs, *right).cost(),
            Factor::Constant(constant) => self.shift_add(costs, constant).cost(),
        }
    }

    /// Returns `None` where the multiplication is already as narrow as it can be.
    pub(crate) fn build_in_dsps<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        operands: [Value<'m>; 2],
    ) -> Option<Value<'m>> {
        let Extent { width, .. } = self.product;
        (width < self.width).then(|| {
            let [left, right] = operands;
            let left = rewriter.resize(left, width, self.left.signed);
            let right = match &self.right {
                Factor::Variable(extent) => rewriter.resize(right, width, extent.signed),
                Factor::Constant(value) => rewriter.constant(width, value),
            };
            self.extend(rewriter, rewriter.mul(&[left, right]))
        })
    }

    pub(crate) fn build_in_luts<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        costs: &dyn TargetCosts,
        operands: [Value<'m>; 2],
    ) -> Value<'m> {
        let product = match &self.right {
            Factor::Variable(right) => self
                .partial_products(costs, *right)
                .build(rewriter, operands),
            Factor::Constant(value) => self.shift_add(costs, value).build(rewriter, operands[0]),
        };
        self.extend(rewriter, product)
    }

    fn partial_products(&self, costs: &dyn TargetCosts, right: Extent) -> PartialProducts {
        PartialProducts::plan(costs, [self.left, right], self.product.width)
    }

    fn shift_add(&self, costs: &dyn TargetCosts, constant: &BigUint) -> ShiftAdd {
        ShiftAdd::plan(costs, constant, self.left, self.product.width)
    }

    fn extend<'m>(&self, rewriter: &Rewriter<'m>, product: Value<'m>) -> Value<'m> {
        rewriter.shift_left(product, self.shift, self.width, self.product.signed)
    }
}

fn low_bits(value: &BigUint, width: u32) -> BigUint {
    value % (BigUint::from(1_u8) << width)
}

/// A `comb.mul` of two operands. A constant is the right one.
pub(crate) struct Multiplication<'m> {
    pub(crate) operands: [Value<'m>; 2],
    pub(crate) product: Product,
}

impl<'m> Multiplication<'m> {
    /// Returns `None` for a product of more operands or with the constant zero.
    pub(crate) fn read(operation: Operation<'m>) -> Option<Self> {
        let api = operation.api;
        let &[left, right] = operation.operands().as_slice() else {
            return None;
        };
        let operands = match constant(api, left) {
            Some(_) => [right, left],
            None => [left, right],
        };
        let factor = Factor::of(api, Word::whole(api, operands[1]))?;
        Some(Self {
            operands,
            product: Product::new(extent(api, operands[0]), factor, left.width(api)),
        })
    }
}
