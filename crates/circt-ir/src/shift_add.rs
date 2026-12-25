use std::rc::Rc;

use num_bigint::BigUint;

use crate::operation::Value;
use crate::rewrite::Rewriter;
use crate::target::{Cost, Extent, Picoseconds, Sites, TargetCosts};

/// The adders that multiply a value by a constant.
///
/// The constant is in canonical signed digit form. Each product of a run of
/// digits is only as wide as its largest value.
pub(crate) struct ShiftAdd {
    width: u32,
    input: Extent,
    shift: u32,
    product: Rc<Product>,
}

struct Product {
    width: u32,
    cost: Cost,
    step: Step,
}

enum Step {
    Input,
    Combine(Combination),
    Negate(Rc<Product>),
}

struct Combination {
    high: Rc<Product>,
    low: Rc<Product>,
    shift: u32,
    form: Form,
}

#[derive(Clone, Copy)]
enum Form {
    HighPlusLow,
    HighMinusLow,
    LowMinusHigh,
}

#[derive(Clone, Copy)]
struct Digit {
    weight: u32,
    negative: bool,
}

impl ShiftAdd {
    /// The fastest adders for `value * constant` modulo 2 to the power of `width`,
    /// where `input` is the extent of `value`.
    pub(crate) fn plan(
        costs: &dyn TargetCosts,
        constant: &BigUint,
        input: Extent,
        width: u32,
    ) -> Self {
        let digits = signed_digits(constant, width);
        let shift = digits.first().expect("the constant is not zero").weight;
        let planner = Planner {
            costs,
            digits: &digits,
            input: Extent {
                width: input.width.max(1),
                ..input
            }
            .within(width - shift),
            width: width - shift,
        };
        Self {
            width,
            input: planner.input,
            shift,
            product: planner.plan(),
        }
    }

    pub(crate) fn cost(&self) -> Cost {
        self.product.cost
    }

    pub(crate) fn build<'m>(&self, rewriter: &Rewriter<'m>, value: Value<'m>) -> Value<'m> {
        let Extent { width, signed } = self.input;
        let input = rewriter.resize(value, width, signed);
        let product = self.product.build(rewriter, input, signed);
        rewriter.shift_left(product, self.shift, self.width, signed)
    }
}

struct Planner<'p> {
    costs: &'p dyn TargetCosts,
    digits: &'p [Digit],
    input: Extent,
    width: u32,
}

impl Planner<'_> {
    fn plan(&self) -> Rc<Product> {
        let last = self.digits.len() - 1;
        let mut runs: Vec<Vec<Rc<Product>>> = Vec::new();
        for high in 0..=last {
            let mut ending_here = vec![Rc::new(self.input())];
            for low in (0..high).rev() {
                let width = self.width_of_run(low, high);
                let product = (low..high)
                    .map(|split| {
                        let upper = &ending_here[high - split - 1];
                        let lower = &runs[split][split - low];
                        self.combine(self.combination((low, split, high), upper, lower), width)
                    })
                    .min_by_key(Product::rank)
                    .expect("a run of two digits has a split");
                ending_here.push(Rc::new(product));
            }
            runs.push(ending_here);
        }

        let magnitude = &runs[last][last];
        if !self.digits[last].negative {
            return Rc::clone(magnitude);
        }
        let reversed = (0..last)
            .filter(|split| !self.digits[*split].negative)
            .map(|split| {
                let difference = Combination {
                    high: Rc::clone(&runs[last][last - split - 1]),
                    low: Rc::clone(&runs[split][split]),
                    shift: self.digits[split + 1].weight - self.digits[0].weight,
                    form: Form::LowMinusHigh,
                };
                self.combine(difference, self.width)
            });
        let fastest = reversed
            .chain([self.negated(magnitude)])
            .min_by_key(Product::rank)
            .expect("a negation is always possible");
        Rc::new(fastest)
    }

    fn width_of_run(&self, low: usize, high: usize) -> u32 {
        let sum_of = |negative| -> BigUint {
            self.digits[low..=high]
                .iter()
                .filter(|digit| digit.negative == negative)
                .map(|digit| BigUint::from(1_u8) << (digit.weight - self.digits[low].weight))
                .sum()
        };
        let sign = self.digits[high].negative;
        let magnitude = sum_of(sign) - sum_of(!sign);
        let width = if self.input.signed {
            (magnitude - 1_u8).bits() as u32 + self.input.width
        } else {
            let largest = magnitude * ((BigUint::from(1_u8) << self.input.width) - 1_u8);
            largest.bits() as u32
        };
        self.width.min(width)
    }

    fn combination(
        &self,
        (low, split, high): (usize, usize, usize),
        upper: &Rc<Product>,
        lower: &Rc<Product>,
    ) -> Combination {
        let shift = self.digits[split + 1].weight - self.digits[low].weight;
        let same_sign = self.digits[split].negative == self.digits[high].negative;
        let is_three = shift == 2 && upper.is_input() && lower.is_input();
        let (shift, form) = match (same_sign, is_three) {
            (true, _) => (shift, Form::HighPlusLow),
            (false, true) => (1, Form::HighPlusLow),
            (false, false) => (shift, Form::HighMinusLow),
        };
        Combination {
            high: Rc::clone(upper),
            low: Rc::clone(lower),
            shift,
            form,
        }
    }

    fn input(&self) -> Product {
        Product {
            width: self.input.width,
            cost: Cost::default(),
            step: Step::Input,
        }
    }

    fn combine(&self, combination: Combination, width: u32) -> Product {
        let adder = match combination.form {
            _ if combination.is_concatenation(self.input.signed) => Cost::default(),
            Form::HighPlusLow => self.costs.adder(width - combination.shift),
            Form::LowMinusHigh => self.costs.subtractor(width - combination.shift),
            Form::HighMinusLow => self.costs.subtractor(width),
        };
        self.product(width, adder, Step::Combine(combination))
    }

    fn negated(&self, magnitude: &Rc<Product>) -> Product {
        let negation = self.costs.subtractor(self.width);
        self.product(self.width, negation, Step::Negate(Rc::clone(magnitude)))
    }

    fn product(&self, width: u32, adder: Cost, step: Step) -> Product {
        let inputs = match &step {
            Step::Input => Cost::default(),
            Step::Negate(product) => product.cost,
            Step::Combine(Combination { high, low, .. }) => high.cost.beside(low.cost),
        };
        Product {
            width,
            cost: inputs.before(adder),
            step,
        }
    }
}

impl Product {
    fn rank(&self) -> (Picoseconds, Sites) {
        (self.cost.delay.total(), self.cost.sites)
    }

    fn is_input(&self) -> bool {
        matches!(self.step, Step::Input)
    }

    fn build<'m>(&self, rewriter: &Rewriter<'m>, input: Value<'m>, signed: bool) -> Value<'m> {
        match &self.step {
            Step::Input => input,
            Step::Negate(product) => {
                let product = product.build(rewriter, input, signed);
                let product = rewriter.resize(product, self.width, signed);
                rewriter.sub(rewriter.constant(self.width, &BigUint::ZERO), product)
            }
            Step::Combine(combination) => combination.build(rewriter, input, signed, self.width),
        }
    }
}

impl Combination {
    fn is_concatenation(&self, signed: bool) -> bool {
        !signed && matches!(self.form, Form::HighPlusLow) && self.low.width <= self.shift
    }

    fn build<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        input: Value<'m>,
        signed: bool,
        width: u32,
    ) -> Value<'m> {
        let high = self.high.build(rewriter, input, signed);
        let low = self.low.build(rewriter, input, signed);
        if self.is_concatenation(signed) {
            let high = rewriter.resize(high, width - self.shift, false);
            return rewriter.concat(&[high, rewriter.resize(low, self.shift, false)]);
        }
        let high = rewriter.shift_left(high, self.shift, width, signed);
        let low = rewriter.resize(low, width, signed);
        match self.form {
            Form::HighPlusLow => rewriter.add(&[high, low]),
            Form::HighMinusLow => rewriter.sub(high, low),
            Form::LowMinusHigh => rewriter.sub(low, high),
        }
    }
}

/// The digits of `constant` in canonical signed digit form, lowest first. Those
/// that a word of `width` bits cannot hold are left out.
fn signed_digits(constant: &BigUint, width: u32) -> Vec<Digit> {
    let mut rest = constant.clone();
    let mut digits = Vec::new();
    for weight in 0..width {
        if rest.bit(0) {
            let negative = rest.bit(1);
            digits.push(Digit { weight, negative });
            if negative {
                rest += 1_u8;
            }
        }
        rest >>= 1;
    }
    digits
}
