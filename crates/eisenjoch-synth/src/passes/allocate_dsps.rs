use std::cmp::{Ordering, Reverse};
use std::ops::Add;
use std::sync::Arc;

use num_bigint::BigUint;

use crate::accumulation::absorbed_adders;
use crate::cell::Declarations;
use crate::estimate::DesignResources;
use crate::ffi::Api;
use crate::known_bits::{active_width, constant};
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError, Unit};
use crate::passes::arith_combine::FactorEveryProduct;
use crate::product::Multiplication;
use crate::rewrite::{
    rewrite_greedily, rewrite_module, Replacement, RewritePattern, Rewriter, Root,
};
use crate::target::{
    self, Blocks, Capacity, Delay, Extent, Picoseconds, Resources, Sites, TargetCosts,
};
use crate::technology::{NetKind, Technology};
use crate::timing::{Paths, ProductDelays, Slowest, TimedCells};
use crate::view::{Design, HwModule, OpKind};

/// How much two delays of one design have to differ, as a share, before the slower one
/// is slower after technology mapping too.
const UNCERTAINTY: f64 = 0.11;

/// Chooses between DSPs and LUTs for every multiplication. The design has to fit
/// the device first. Its slowest path comes next, and then the balance between the
/// utilisation of the DSPs and that of the LUT sites. Products with a common factor
/// become one if that saves a larger share of the area than it adds to the delay.
#[derive(Clone)]
pub(super) struct AllocateDsps {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for AllocateDsps {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "allocate-dsps";
    const SUMMARY: &'static str =
        "Choose for the whole design which multiplications use DSPs and which use LUTs";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let costs = &*self.costs;
        if self.factoring_pays(&design)? {
            self.factor_products(&design)?;
        }
        let allocation = Allocation::of(costs, &self.technology, &design)?;
        let (used, forms) = allocation.choose();
        let capacity = costs.capacity();
        if capacity.shortage(used) > (0, Sites(0)) {
            design.warn(&format!(
                "The design does not fit the device. It needs an estimated {}. \
                 Choose a larger device or make the design smaller.",
                self.shares(used),
            ));
        }
        for (part, forms) in allocation.parts.iter().zip(forms) {
            for (multiplier, uses_dsps) in part.multipliers.iter().zip(forms) {
                multiplier.build(costs, uses_dsps);
            }
        }
        Ok(())
    }
}

impl AllocateDsps {
    /// How much of the LUT sites and of each kind of block `used` takes.
    fn shares(&self, used: Resources) -> String {
        let capacity = self.costs.capacity();
        let sites = format!("{} of the {} LUT sites", used.sites.0, capacity.sites().0);
        let blocks = self.technology.bels.kinds_in(used.blocks);
        let blocks = blocks.map(|(kind, bel)| {
            let [used, all] = [used.blocks, capacity.blocks()].map(|blocks| blocks.count(kind));
            format!("{used} of the {all} `{bel}` BELs")
        });
        let shares: Vec<_> = std::iter::once(sites).chain(blocks).collect();
        shares.join(" and ")
    }

    fn factor_products(&self, design: &Design<'_>) -> Result<(), PassFailure> {
        let costs = &*self.costs;
        design
            .modules()
            .try_for_each(|module| rewrite_greedily(module, &[&FactorEveryProduct { costs }]))
    }

    fn factoring_pays(&self, design: &Design<'_>) -> Result<bool, PassFailure> {
        let copies = [design.copy(), design.copy()];
        let [plain, factored] = copies.each_ref().map(|copy| Design::new(copy.operation()));
        self.factor_products(&factored)?;
        let multiplications = |design: &Design<'_>| {
            let bodies = design
                .modules()
                .flat_map(|module| module.operation().body());
            bodies
                .filter(|operation| OpKind::read(*operation) == Some(OpKind::Mul))
                .count()
        };
        if multiplications(&factored) >= multiplications(&plain) {
            return Ok(false);
        }
        let plain = Allocation::of(&*self.costs, &self.technology, &plain)?.outcome();
        let factored = Allocation::of(&*self.costs, &self.technology, &factored)?.outcome();
        Ok(factored.is_better_than(&plain))
    }
}

/// What the best choice for a design needs.
struct Outcome {
    shortage: (u64, Sites),
    utilisation: f64,
    delay: Picoseconds,
}

impl Outcome {
    fn is_better_than(&self, other: &Self) -> bool {
        let area_delay = |outcome: &Self| outcome.utilisation * outcome.delay.0 as f64;
        match self.shortage.cmp(&other.shortage) {
            Ordering::Less => true,
            Ordering::Equal => area_delay(self) < area_delay(other),
            Ordering::Greater => false,
        }
    }
}

/// The multipliers of one hw module and the paths that they lie on.
struct Part<'c, 'm> {
    multipliers: Vec<Multiplier<'m>>,
    paths: Paths<'c, 'm>,
}

impl<'c, 'm> Part<'c, 'm> {
    fn of(
        costs: &'c dyn TargetCosts,
        cells: TimedCells<'_, 'm>,
        module: HwModule<'m>,
        instances: u64,
    ) -> Result<Self, PassFailure> {
        let multipliers = Multiplier::all_in(costs, module, instances);
        let products = multipliers.iter().map(|multiplier| ProductDelays {
            in_luts: multiplier.lut_delay,
            in_dsps: multiplier.in_dsps.map(|form| form.each.into()),
        });
        Ok(Self {
            paths: Paths::of(costs, module, cells.outputs(module)?, products),
            multipliers,
        })
    }
}

struct Multiplier<'m> {
    module: HwModule<'m>,
    operation: Operation<'m>,
    /// `None` if DSPs save no LUT sites.
    in_dsps: Option<InDsps>,
    /// The LUT sites of all instances.
    lut_sites: Sites,
    lut_delay: Delay,
}

#[derive(Clone, Copy)]
struct InDsps {
    /// The form of one instance.
    each: target::Multiplier,
    /// The DSPs of all instances, and the LUT sites that they save.
    blocks: Blocks,
    saved: Sites,
}

impl InDsps {
    fn applied_to(self, used: Resources) -> Resources {
        Resources {
            sites: used.sites.saturating_sub(self.saved),
            blocks: used.blocks + self.blocks,
            ..used
        }
    }

    /// The LUT sites that the DSPs save, over those that take the same share of the
    /// device.
    fn gain(self, capacity: Capacity) -> f64 {
        self.saved.0 as f64 / capacity.sites_worth(self.blocks)
    }

    fn fits_beside(self, used: Resources, capacity: Capacity) -> bool {
        capacity.shortage(self.applied_to(used)).0 == 0
    }
}

impl<'m> Multiplier<'m> {
    fn all_in(costs: &dyn TargetCosts, module: HwModule<'m>, instances: u64) -> Vec<Self> {
        let multiplications = module
            .operation()
            .body()
            .filter(|operation| OpKind::read(*operation) == Some(OpKind::Mul));
        let (operations, in_dsps): (Vec<_>, Vec<_>) = multiplications
            .map(|operation| (operation, multiplication(operation).product.in_dsps(costs)))
            .unzip();
        let cells = in_dsps
            .iter()
            .map(|form| form.and_then(|form| form.only_cell));
        let products: Vec<_> = operations.into_iter().zip(cells).collect();
        let absorbed = absorbed_adders(costs, &products);
        products
            .iter()
            .zip(in_dsps)
            .zip(absorbed)
            .map(|((&(operation, _), in_dsps), absorbed)| {
                let in_luts = multiplication(operation).product.in_luts(costs);
                let in_dsps = in_dsps.and_then(|form| {
                    let saved = (in_luts.sites + absorbed).saturating_sub(form.cost.sites);
                    (saved > Sites(0)).then_some(InDsps {
                        each: form,
                        blocks: form.cost.blocks * instances,
                        saved: saved * instances,
                    })
                });
                Self {
                    module,
                    operation,
                    in_dsps,
                    lut_sites: in_luts.sites * instances,
                    lut_delay: in_luts.delay,
                }
            })
            .collect()
    }

    fn build(&self, costs: &dyn TargetCosts, uses_dsps: bool) {
        let Multiplication { operands, product } = multiplication(self.operation);
        rewrite_module(self.module, |rewriter| {
            rewriter.insert_before(self.operation, self.operation);
            let value = match uses_dsps {
                true => product.build_in_dsps(rewriter, operands),
                false => Some(product.build_in_luts(rewriter, costs, operands)),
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

/// A multiplier that can use DSPs, by its part and its place there.
#[derive(Clone, Copy)]
struct Candidate {
    part: usize,
    index: usize,
    saving: InDsps,
    /// The slowest path through the product in either form, where every other
    /// product has its faster form.
    in_luts: Picoseconds,
    in_dsps: Picoseconds,
}

/// What DSPs do to the slowest path.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Effect {
    /// Only DSPs meet the limit. The slowest group of paths comes first.
    Faster(Reverse<u32>),
    Neutral,
    /// The sum of the product becomes a cascade that misses the limit.
    Slower,
}

impl Candidate {
    fn effect(&self, limit: Picoseconds, uncertainty: f64) -> Effect {
        if self.in_luts > limit && self.in_luts >= self.in_dsps {
            let above_limit = self.in_luts.0 as f64 / limit.0.max(1) as f64;
            Effect::Faster(Reverse(above_limit.log(1.0 + uncertainty) as u32))
        } else if self.in_dsps > limit {
            Effect::Slower
        } else {
            Effect::Neutral
        }
    }
}

/// The multipliers of `order` up to `count` use DSPs, without those that find none left.
struct Choice {
    order: usize,
    count: usize,
    used: Resources,
    delay: Picoseconds,
}

struct Allocation<'c, 'm> {
    costs: &'c dyn TargetCosts,
    /// The rest of the design.
    others: Resources,
    parts: Vec<Part<'c, 'm>>,
}

impl<'c, 'm> Allocation<'c, 'm> {
    fn of(
        costs: &'c dyn TargetCosts,
        technology: &Technology,
        design: &Design<'m>,
    ) -> Result<Self, PassFailure> {
        let cells = TimedCells {
            nets: NetKind::Operator,
            technology,
            declarations: &Declarations::of(design),
        };
        let mut parts = Vec::new();
        for (module, instances) in design.instance_counts()? {
            rewrite_greedily(module, &[&SplitProduct { costs }])?;
            parts.push(Part::of(costs, cells, module, instances)?);
        }
        Ok(Self {
            costs,
            others: DesignResources::without_products(design, costs)?.used(),
            parts,
        })
    }

    fn outcome(&self) -> Outcome {
        let (used, forms) = self.choose();
        let capacity = self.costs.capacity();
        Outcome {
            shortage: capacity.shortage(used),
            utilisation: self.utilisation(used),
            delay: self.slowest(&forms).overall(),
        }
    }

    /// The share of the scarcest resource that a choice can change. A design with many
    /// block RAMs would make all choices equal if they counted too.
    fn utilisation(&self, used: Resources) -> f64 {
        let dsps = self.costs.dsps().iter().map(|dsp| dsp.footprint.blocks);
        let dsps = dsps.fold(Blocks::NONE, Blocks::add);
        self.costs.capacity().utilisation(Resources {
            blocks: used.blocks.of_kinds_in(dsps),
            ..used
        })
    }

    /// Finds the choice that fits the device, then the one without a slower path,
    /// and then the one with the lowest utilisation.
    fn choose(&self) -> (Resources, Vec<Vec<bool>>) {
        let uncertainty = UNCERTAINTY;
        let limit = |slowest: Slowest| {
            let through_products = slowest.through_products.scaled(1.0 + uncertainty);
            through_products.max(slowest.elsewhere.scaled(1.0 / (1.0 + uncertainty)))
        };

        let faster: Vec<_> = self
            .parts
            .iter()
            .map(|part| part.paths.faster_in_dsps())
            .collect();
        let fastest = limit(self.slowest(&faster));
        let mut by_area = self.candidates(&faster);
        let capacity = self.costs.capacity();
        let gain = |candidate: &Candidate| candidate.saving.gain(capacity);
        by_area.sort_by(|one, other| gain(other).total_cmp(&gain(one)));
        let mut by_delay = by_area.clone();
        by_delay.sort_by_key(|candidate| candidate.effect(fastest, uncertainty));

        let orders = [by_delay, by_area];
        let choices: Vec<_> = (0..)
            .zip(&orders)
            .flat_map(|(order, candidates)| self.prefixes(order, candidates))
            .collect();
        let shortage = |choice: &Choice| capacity.shortage(choice.used);
        let smallest = choices.iter().map(shortage).min();
        let fitting = || {
            let choices = choices.iter();
            choices.filter(|choice| Some(shortage(choice)) == smallest)
        };
        let elsewhere = self.slowest(&self.all_in_luts()).elsewhere;
        let through_products = fitting().map(|choice| choice.delay).min();
        let limit = limit(Slowest {
            through_products: through_products.expect("no DSPs at all is one choice"),
            elsewhere,
        });
        let best = fitting()
            .filter(|choice| choice.delay <= limit)
            .min_by(|left, right| {
                let utilisation = |choice: &Choice| self.utilisation(choice.used);
                utilisation(left).total_cmp(&utilisation(right))
            })
            .expect("the fastest choice meets the limit");
        let mut forms = self.all_in_luts();
        let mut used = self.used_in_luts();
        for candidate in &orders[best.order][..best.count] {
            if candidate.saving.fits_beside(used, capacity) {
                used = candidate.saving.applied_to(used);
                forms[candidate.part][candidate.index] = true;
            }
        }
        (used, forms)
    }

    fn all_in_luts(&self) -> Vec<Vec<bool>> {
        let parts = self.parts.iter();
        parts
            .map(|part| vec![false; part.multipliers.len()])
            .collect()
    }

    fn used_in_luts(&self) -> Resources {
        let multipliers = self.parts.iter().flat_map(|part| &part.multipliers);
        let sites = multipliers.map(|multiplier| multiplier.lut_sites).sum();
        Resources {
            sites: self.others.sites + sites,
            ..self.others
        }
    }

    fn slowest(&self, forms: &[Vec<bool>]) -> Slowest {
        let parts = self.parts.iter().zip(forms);
        parts
            .map(|(part, forms)| part.paths.slowest(forms))
            .fold(Slowest::default(), Slowest::beside)
    }

    fn candidates(&self, faster: &[Vec<bool>]) -> Vec<Candidate> {
        let mut candidates = Vec::new();
        for (part, Part { multipliers, paths }) in self.parts.iter().enumerate() {
            for (index, multiplier) in multipliers.iter().enumerate() {
                let through = |in_dsps| {
                    let mut forms = faster[part].clone();
                    forms[index] = in_dsps;
                    paths.through_each_product(&forms)[index]
                };
                candidates.extend(multiplier.in_dsps.map(|saving| Candidate {
                    part,
                    index,
                    saving,
                    in_luts: through(false),
                    in_dsps: through(true),
                }));
            }
        }
        candidates
    }

    fn prefixes(&self, order: usize, candidates: &[Candidate]) -> Vec<Choice> {
        let capacity = self.costs.capacity();
        let mut used = self.used_in_luts();
        let mut forms = self.all_in_luts();
        let slowest = |part: usize, forms: &[Vec<bool>]| {
            self.parts[part]
                .paths
                .slowest(&forms[part])
                .through_products
        };
        let mut delays: Vec<_> = (0..forms.len()).map(|part| slowest(part, &forms)).collect();
        let choice = |count, used, delays: &[Picoseconds]| Choice {
            order,
            count,
            used,
            delay: delays.iter().copied().max().unwrap_or_default(),
        };
        let mut choices = vec![choice(0, used, &delays)];
        for (count, candidate) in (1..).zip(candidates) {
            if !candidate.saving.fits_beside(used, capacity) {
                continue;
            }
            used = candidate.saving.applied_to(used);
            forms[candidate.part][candidate.index] = true;
            delays[candidate.part] = slowest(candidate.part, &forms);
            choices.push(choice(count, used, &delays));
        }
        choices
    }
}

/// Makes products of two operands, and folds the constant zero. A constant goes
/// to the operand that is ready first, unless that needs more DSPs.
pub(super) struct SplitProduct<'c> {
    pub(super) costs: &'c dyn TargetCosts,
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
            multiplier.map(|multiplier| multiplier.cost.blocks.total())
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
