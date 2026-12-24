use std::sync::Arc;

use num_bigint::BigUint;

use crate::ffi::Api;
use crate::known_bits::{active_width, constant};
use crate::operation::{Operation, Value};
use crate::pass::{NoFixedPoint, Pass};
use crate::rewrite::{rewrite_greedily, Replacement, RewritePattern, Rewriter, Root};
use crate::shift_add::ShiftAdd;
use crate::target::TargetCosts;
use crate::view::{HwModule, OpKind};

#[derive(Clone)]
pub(super) struct StrengthReduce {
    costs: Arc<dyn TargetCosts>,
}

impl Pass for StrengthReduce {
    const NAME: &'static str = "strength-reduce";
    const SUMMARY: &'static str =
        "Turn multiplications by a constant into shifts and adds where they are cheaper";

    fn new(costs: Arc<dyn TargetCosts>) -> Self {
        Self { costs }
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), NoFixedPoint> {
        let costs = &*self.costs;
        rewrite_greedily(module, &[&ConstantProduct { costs }])
    }
}

struct ConstantProduct<'c> {
    costs: &'c dyn TargetCosts,
}

impl RewritePattern for ConstantProduct<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Mul]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        Some(vec![Replacement {
            operation: root,
            value: self.reduce(root, rewriter)?,
        }])
    }
}

impl ConstantProduct<'_> {
    fn reduce<'m>(&self, root: Operation<'m>, rewriter: &mut Rewriter<'m>) -> Option<Value<'m>> {
        let api = root.api;
        let width = root.results()[0].width(api);
        let mut variables = root.operands();
        let factor = variables
            .extract_if(.., |operand| constant(api, *operand).is_some())
            .filter_map(|operand| constant(api, operand))
            .reduce(|left, right| left * right)?
            % (BigUint::from(1_u8) << width);
        let earliest = (0..variables.len()).min_by_key(|index| {
            let variable = variables[*index];
            (is_product(api, variable), active_width(api, variable))
        })?;
        let product_width = |values: &[Value<'m>]| {
            let active = values.iter().map(|value| active_width(api, *value));
            active.sum::<u32>().min(width)
        };
        let active = product_width(&variables);
        if factor == BigUint::ZERO {
            rewriter.derive_from(&[root]);
            return Some(rewriter.constant(width, &BigUint::ZERO));
        }

        let factor_width = factor.bits() as u32;
        let mut others = variables.clone();
        let mut scaled = vec![others.remove(earliest)];
        let multiplier = |width| self.costs.multiplier(width, product_width(&others)).dsps;
        let input_width = product_width(&scaled);
        if multiplier(width.min(input_width + factor_width)) > multiplier(input_width) {
            scaled = variables;
            others.clear();
        }

        let adders = ShiftAdd::plan(self.costs, &factor, product_width(&scaled), width);
        let area = |cost| self.costs.capacity().area(cost);
        if area(adders.cost()) > area(self.costs.multiplier(active, factor_width)) {
            return None;
        }
        rewriter.derive_from(&[root]);
        others.push(adders.build(rewriter, product(rewriter, &scaled)));
        Some(product(rewriter, &others))
    }
}

fn is_product(api: &'static Api, value: Value<'_>) -> bool {
    value.defining_operation(api).and_then(OpKind::read) == Some(OpKind::Mul)
}

fn product<'m>(rewriter: &Rewriter<'m>, factors: &[Value<'m>]) -> Value<'m> {
    match factors {
        [factor] => *factor,
        factors => rewriter.mul(factors),
    }
}
