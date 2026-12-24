use std::cmp::Ordering;
use std::collections::HashMap;
use std::iter::{repeat, repeat_n};
use std::sync::Arc;

use num_bigint::BigUint;

use crate::accumulation::Accumulation;
use crate::estimate::logic_sites;
use crate::ffi::Api;
use crate::known_bits::{active_width, constant};
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure};
use crate::product::Multiplication;
use crate::rewrite::{
    rewrite_greedily, rewrite_module, Replacement, RewritePattern, Rewriter, Root,
};
use crate::target::{Dsps, Extent, Picoseconds, Resources, Sites, TargetCosts};
use crate::view::{Design, HwModule, OpKind};

/// Gives DSPs to the multiplications that save the most LUT sites with each of
/// them. The number of DSPs keeps the larger utilisation as low as possible.
#[derive(Clone)]
pub(super) struct AllocateDsps {
    costs: Arc<dyn TargetCosts>,
}

impl Pass for AllocateDsps {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "allocate-dsps";
    const SUMMARY: &'static str =
        "Choose for the whole design which multiplications use DSPs and which use LUTs";

    fn new(costs: Arc<dyn TargetCosts>) -> Self {
        Self { costs }
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let costs = &*self.costs;
        let mut logic = Sites(0);
        let mut multipliers = Vec::new();
        for (module, instances) in design.instance_counts()? {
            rewrite_greedily(module, &[&SplitProduct { costs }])?;
            logic = logic + logic_sites(costs, module) * instances;
            multipliers.extend(Multiplier::all_in(costs, module, instances));
        }
        for (multiplier, form) in allocate(costs, logic, multipliers) {
            multiplier.build(costs, form);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Form {
    Dsps,
    Luts,
}

struct Multiplier<'m> {
    module: HwModule<'m>,
    operation: Operation<'m>,
    accumulation: Option<Accumulation<'m>>,
    /// `None` if DSPs save no LUT sites.
    in_dsps: Option<InDsps>,
    /// The LUT sites of all instances.
    lut_sites: Sites,
    lut_delay: Picoseconds,
}

#[derive(Clone, Copy)]
struct InDsps {
    /// The DSPs of one instance.
    each: Dsps,
    /// The DSPs of all instances, and the LUT sites that they save.
    dsps: Dsps,
    saved: Sites,
}

impl InDsps {
    fn applied_to(self, used: Resources) -> Resources {
        Resources {
            sites: used.sites.saturating_sub(self.saved),
            dsps: used.dsps + self.dsps,
        }
    }

    fn sites_per_dsp(self) -> f64 {
        self.saved.0 as f64 / self.dsps.0 as f64
    }
}

impl<'m> Multiplier<'m> {
    fn all_in(costs: &dyn TargetCosts, module: HwModule<'m>, instances: u64) -> Vec<Self> {
        module
            .operation()
            .body()
            .filter(|operation| OpKind::read(*operation) == Some(OpKind::Mul))
            .map(|operation| {
                let product = multiplication(operation).product;
                let in_luts = product.in_luts(costs);
                let accumulation = Accumulation::of(operation);
                let in_dsps = product.in_dsps(costs).and_then(|cost| {
                    let absorbed = accumulation
                        .as_ref()
                        .map_or(Sites(0), |sum| sum.absorbed(costs, cost.dsps));
                    let saved = (in_luts.sites + absorbed).saturating_sub(cost.sites);
                    (saved > Sites(0)).then_some(InDsps {
                        each: cost.dsps,
                        dsps: cost.dsps * instances,
                        saved: saved * instances,
                    })
                });
                Self {
                    module,
                    operation,
                    accumulation,
                    in_dsps,
                    lut_sites: in_luts.sites * instances,
                    lut_delay: in_luts.delay,
                }
            })
            .collect()
    }

    fn by_sites_saved_per_dsp(&self, other: &Self) -> Ordering {
        let ratio = |multiplier: &Self| multiplier.in_dsps.map_or(0.0, InDsps::sites_per_dsp);
        ratio(other).total_cmp(&ratio(self))
    }

    fn dsps(&self) -> Option<Dsps> {
        self.in_dsps.map(|form| form.dsps)
    }

    /// The DSPs that join the cascade of the sum.
    fn cascaded(&self) -> Dsps {
        match self.in_dsps {
            Some(InDsps { each: Dsps(1), .. }) => Dsps(1),
            _ => Dsps(0),
        }
    }

    /// The sum that the product reaches in the same clock cycle.
    fn sum(&self) -> Option<&Accumulation<'m>> {
        self.accumulation.as_ref().filter(|sum| !sum.registered)
    }

    fn build(&self, costs: &dyn TargetCosts, form: Form) {
        let Multiplication { operands, product } = multiplication(self.operation);
        rewrite_module(self.module, |rewriter| {
            rewriter.insert_before(self.operation, self.operation);
            let value = match form {
                Form::Dsps => product.build_in_dsps(rewriter, operands),
                Form::Luts => Some(product.build_in_luts(rewriter, costs, operands)),
            };
            if let Some(value) = value {
                unsafe { rewriter.replace(self.operation, value) };
            }
        });
    }
}

fn multiplication(operation: Operation<'_>) -> Multiplication<'_> {
    Multiplication::read(operation).expect("a split product has two operands that are not zero")
}

/// Chooses a form for each multiplier, where `logic` is what the rest of the design takes.
///
/// A multiplier that would become the slowest one in LUTs keeps its DSPs, as long
/// as the device has enough for all of those.
fn allocate<'m>(
    costs: &dyn TargetCosts,
    logic: Sites,
    multipliers: Vec<Multiplier<'m>>,
) -> Vec<(Multiplier<'m>, Form)> {
    let capacity = costs.capacity();
    let sums = Sums::of(&multipliers);
    let slowest = multipliers
        .iter()
        .filter_map(|multiplier| sums.delay_in_dsps(costs, multiplier))
        .max()
        .unwrap_or_default();
    let mut used = Resources {
        sites: logic
            + multipliers
                .iter()
                .map(|multiplier| multiplier.lut_sites)
                .sum(),
        dsps: Dsps(0),
    };
    let (in_luts, mut candidates): (Vec<_>, Vec<_>) = multipliers
        .into_iter()
        .partition(|multiplier| multiplier.in_dsps.is_none());
    candidates.sort_by(Multiplier::by_sites_saved_per_dsp);

    let (critical, others): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|multiplier| sums.delay_in_luts(costs, multiplier) > slowest);
    let needed: Dsps = critical.iter().filter_map(Multiplier::dsps).sum();
    let (in_dsps, candidates) = if needed <= capacity.dsps() {
        (critical, others)
    } else {
        let mut all: Vec<_> = critical.into_iter().chain(others).collect();
        all.sort_by(Multiplier::by_sites_saved_per_dsp);
        (Vec::new(), all)
    };
    for saving in in_dsps.iter().filter_map(|multiplier| multiplier.in_dsps) {
        used = saving.applied_to(used);
    }

    let mut lowest = capacity.utilisation(used);
    let mut chosen = 0;
    let savings = candidates
        .iter()
        .filter_map(|multiplier| multiplier.in_dsps);
    for (count, saving) in (1..).zip(savings) {
        used = saving.applied_to(used);
        let utilisation = capacity.utilisation(used);
        if utilisation < lowest {
            lowest = utilisation;
            chosen = count;
        }
    }
    let forms = repeat_n(Form::Dsps, in_dsps.len() + chosen).chain(repeat(Form::Luts));
    in_dsps
        .into_iter()
        .chain(candidates)
        .chain(in_luts)
        .zip(forms)
        .collect()
}

/// The products of each sum, by the result of its last adder.
struct Sums<'m>(HashMap<Value<'m>, SumOfProducts>);

#[derive(Clone, Copy, Default)]
struct SumOfProducts {
    products: u32,
    /// The DSPs that make one cascade if they hold all products.
    cascade: Dsps,
}

impl<'m> Sums<'m> {
    fn of(multipliers: &[Multiplier<'m>]) -> Self {
        let mut sums = HashMap::<_, SumOfProducts>::new();
        for multiplier in multipliers {
            if let Some(accumulation) = multiplier.sum() {
                let sum = sums.entry(accumulation.sum).or_default();
                sum.products += 1;
                sum.cascade = sum.cascade + multiplier.cascaded();
            }
        }
        Self(sums)
    }

    /// The delay of the product and its sum, with all products of the sum in DSPs.
    fn delay_in_dsps(
        &self,
        costs: &dyn TargetCosts,
        multiplier: &Multiplier<'m>,
    ) -> Option<Picoseconds> {
        let each = multiplier.in_dsps?.each;
        Some(match multiplier.sum() {
            Some(sum) if each == Dsps(1) => costs.cascade(self.0[&sum.sum].cascade),
            _ => costs.cascade(each) + self.adder_tree(costs, multiplier),
        })
    }

    fn delay_in_luts(&self, costs: &dyn TargetCosts, multiplier: &Multiplier<'m>) -> Picoseconds {
        multiplier.lut_delay + self.adder_tree(costs, multiplier)
    }

    fn adder_tree(&self, costs: &dyn TargetCosts, multiplier: &Multiplier<'m>) -> Picoseconds {
        multiplier.sum().map_or(Picoseconds(0), |sum| {
            let levels = self.0[&sum.sum]
                .products
                .next_power_of_two()
                .trailing_zeros();
            costs.adder(sum.adder_width).delay * levels.into()
        })
    }
}

/// Makes products of two operands, and folds the constant zero. A constant goes
/// to the operand that is ready first, unless that needs more DSPs.
struct SplitProduct<'c> {
    costs: &'c dyn TargetCosts,
}

impl RewritePattern for SplitProduct<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Mul]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        if Multiplication::read(root).is_some() {
            return None;
        }
        Some(vec![Replacement {
            operation: root,
            value: self.split(root, rewriter),
        }])
    }
}

impl SplitProduct<'_> {
    fn split<'m>(&self, root: Operation<'m>, rewriter: &mut Rewriter<'m>) -> Value<'m> {
        let api = root.api;
        let width = root.results()[0].width(api);
        let mut variables = root.operands();
        let factor = variables
            .extract_if(.., |operand| constant(api, *operand).is_some())
            .filter_map(|operand| constant(api, operand))
            .reduce(|left, right| left * right)
            .map(|factor| factor % (BigUint::from(1_u8) << width));
        rewriter.derive_from(&[root]);
        let chain = |factors: &[Value<'m>]| {
            let mut factors = factors.iter().copied();
            let first = factors.next().expect("a product has an operand");
            factors.fold(first, |product, factor| rewriter.mul(&[product, factor]))
        };
        let factor = match factor {
            Some(factor) if factor == BigUint::from(1_u8) && !variables.is_empty() => None,
            factor => factor,
        };
        let Some(factor) = factor else {
            return chain(&variables);
        };
        let constant = rewriter.constant(width, &factor);
        if factor == BigUint::ZERO || variables.is_empty() {
            return constant;
        }

        let earliest = (0..variables.len())
            .min_by_key(|index| {
                let variable = variables[*index];
                (is_product(api, variable), active_width(api, variable))
            })
            .expect("a variable is left");
        let active = |values: &[Value<'m>]| {
            let active = values.iter().map(|value| active_width(api, *value));
            active.sum::<u32>().min(width)
        };
        let scaled = variables.remove(earliest);
        let dsps = |scaled_width: u32| {
            let [scaled, others] =
                [scaled_width.min(width), active(&variables)].map(Extent::unsigned);
            let multiplier = self.costs.multiplier(scaled, others, width);
            multiplier.map(|cost| cost.dsps)
        };
        let input_width = active(&[scaled]);
        if dsps(input_width + factor.bits() as u32) > dsps(input_width) {
            variables.insert(earliest, scaled);
            return rewriter.mul(&[chain(&variables), constant]);
        }
        variables.push(rewriter.mul(&[scaled, constant]));
        chain(&variables)
    }
}

fn is_product(api: &'static Api, value: Value<'_>) -> bool {
    value.defining_operation(api).and_then(OpKind::read) == Some(OpKind::Mul)
}
