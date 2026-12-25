use super::super::map_memories::model::{OutputReset, ALWAYS};
use super::super::map_memories::registers::Surroundings;
use super::super::map_memories::{register_words, Outputs};
use super::super::match_cells::term::Term;
use super::super::match_cells::{Behind, PatternId, ZERO};
use super::super::nets::Nets;
use super::plan::{Form, Plan, Product, Step, TileId, Word};
use crate::operation::{Operation, Value};
use crate::polarity::Polarity;
use crate::product::Multiplication;
use crate::rewrite::Rewriter;
use crate::target::{DspId, Extent, TargetCosts};
use crate::view::{HwModule, ResetKind};
use crate::wiring::Bit;

/// A product of a cell, with the sum that the cell adds it to.
pub(super) struct Anchor<'m> {
    pub(super) cell: PatternId,
    pub(super) product: Operation<'m>,
    pub(super) sum: Option<Operation<'m>>,
    pub(super) name: String,
}

/// A product that a cell computes, with the registers behind it.
#[derive(Clone)]
struct Made<'m> {
    cell: DspId,
    product: Operation<'m>,
    held: Term<'m>,
    name: String,
}

/// Rewrites products and sums into those that single cells compute.
pub(super) struct Builder<'a, 'm> {
    plan: &'a Plan<'a, 'm>,
    costs: &'a dyn TargetCosts,
    rewriter: &'a mut Rewriter<'m>,
    nets: Nets<'m>,
    /// The products of the cells, by product and tile.
    tiles: Vec<Vec<Option<Made<'m>>>>,
    names: Vec<String>,
}

impl<'m> Made<'m> {
    fn anchor(&self, sum: Option<Operation<'m>>) -> Anchor<'m> {
        Anchor {
            cell: PatternId(self.cell.0),
            product: self.product,
            sum,
            name: self.name.clone(),
        }
    }
}

impl<'a, 'm> Builder<'a, 'm> {
    pub(super) fn new(
        plan: &'a Plan<'a, 'm>,
        costs: &'a dyn TargetCosts,
        rewriter: &'a mut Rewriter<'m>,
    ) -> Self {
        let mut count = 0;
        let names = plan.products.iter().map(|product| {
            let name = match product.operation.name_hint() {
                Some(name) => name.to_owned(),
                None => format!("product_{count}"),
            };
            count += product
                .tiles
                .iter()
                .filter(|tile| tile.cell.is_some())
                .count();
            name
        });
        Self {
            names: names.collect(),
            tiles: Vec::new(),
            nets: Nets::default(),
            plan,
            costs,
            rewriter,
        }
    }

    /// Returns the products that need a cell. Those with a sum come first.
    pub(super) fn build(mut self, module: HwModule<'m>) -> Vec<Anchor<'m>> {
        let plan = self.plan;
        let words = plan.words.iter().filter(|word| !word.shown.is_empty());
        let words: Vec<_> = words.collect();
        let mut is_registered = vec![true; plan.products.len()];
        for word in &words {
            if let ([step], []) = (word.steps.as_slice(), word.addends.as_slice()) {
                if let [TileId { product, .. }] = step.tiles[..] {
                    is_registered[product] = false;
                }
            }
        }
        for (index, is_registered) in is_registered.iter().enumerate() {
            let tiles = self.multiply(index, *is_registered);
            self.tiles.push(tiles);
        }

        let mut outputs = Outputs::new();
        let registered = plan.products.iter().zip(&is_registered);
        for (product, _) in registered.filter(|(_, is_registered)| **is_registered) {
            let held = product.stages.iter().flat_map(|stage| &stage.held);
            outputs.extend(held.flatten().map(|bit| (*bit, ZERO)));
        }
        let mut anchors = Vec::new();
        let mut replaced = Vec::new();
        for word in words {
            let bits = self.chain(word, &mut anchors);
            let result = word.operation.results()[0];
            let own = Bit::all(self.rewriter.api(), result);
            let is_held = |shown: &Vec<_>, bit| !shown.contains(&bit);
            let is_behind = word
                .shown
                .iter()
                .zip(own)
                .any(|(shown, bit)| is_held(shown, bit));
            let product = &word.steps[0].tiles[0].product;
            let value = match is_behind && is_registered[*product] {
                true => {
                    for (shown, bit) in word.shown.iter().zip(&bits) {
                        outputs.extend(shown.iter().map(|known| (*known, *bit)));
                    }
                    self.rewriter.constant(bits.len() as u32, &0_u8.into())
                }
                false => self.nets.word(self.rewriter, &bits),
            };
            replaced.push((word.operation, value));
        }
        for (index, chains) in &plan.joined {
            let sum = self.join(*index, chains, &mut anchors);
            replaced.push((plan.products[*index].operation, sum));
        }
        for operation in &plan.zeros {
            self.rewriter.insert_before(*operation, *operation);
            let width = operation.results()[0].width(self.rewriter.api());
            let zero = self.rewriter.constant(width, &0_u8.into());
            replaced.push((*operation, zero));
        }
        for operation in &plan.in_luts {
            self.rewriter.insert_before(*operation, *operation);
            let Multiplication { operands, product } =
                Multiplication::read(*operation).expect("the products are split");
            let logic = product.build_in_luts(self.rewriter, self.costs, operands);
            replaced.push((*operation, logic));
        }
        let absorbed = plan.words.iter().filter(|word| word.shown.is_empty());
        for Word { operation, .. } in absorbed {
            self.rewriter.insert_before(*operation, *operation);
            let width = operation.results()[0].width(self.rewriter.api());
            let zero = self.rewriter.constant(width, &0_u8.into());
            replaced.push((*operation, zero));
        }
        let muxes = &plan.design.muxes;
        let registers = register_words(module, self.rewriter, &mut self.nets, muxes, &outputs);
        for (operation, value) in registers.into_iter().chain(replaced) {
            unsafe { self.rewriter.replace(operation, value) };
        }
        anchors.sort_by_key(|anchor| anchor.sum.is_none());
        anchors
    }

    /// The tiles of a product that cells compute.
    fn multiply(&mut self, index: usize, is_registered: bool) -> Vec<Option<Made<'m>>> {
        let plan = self.plan;
        let product: &Product<'m> = &plan.products[index];
        let api = self.rewriter.api();
        let operation = product.operation;
        self.rewriter.insert_before(operation, operation);
        let total = operation.results()[0].width(api);
        let tiles = product.tiles.iter().enumerate().map(|(number, tile)| {
            let cell = tile.cell?;
            let extent = tile.extent();
            let width = extent.width.min(total - product.shift - tile.weight);
            let operands = (tile.operands.each_ref()).map(|term| self.resize(term, width));
            let result = self.rewriter.mul(&operands);
            let name = match product.tiles.len() {
                1 => self.names[index].clone(),
                _ => format!("{}.{number}", self.names[index]),
            };
            let source = result.defining_operation(api);
            let source = source.expect("a product has an op");
            let mut bits: Vec<_> = Bit::all(api, result).collect();
            let stages = product.stages.iter().filter(|_| is_registered);
            for stage in stages {
                bits = self.register(&name, stage, &bits);
            }
            let signed = extent.signed && width == extent.width;
            Some(Made {
                cell,
                product: source,
                held: Term { bits, signed },
                name,
            })
        });
        tiles.collect()
    }

    /// A register like those of `stage`, which starts and resets to zero.
    fn register(&mut self, name: &str, stage: &Behind<'m>, next: &[Bit<'m>]) -> Vec<Bit<'m>> {
        let load = &stage.load;
        let enable = match load.enable.as_slice() {
            [] => ALWAYS,
            clauses => self.condition(&vec![clauses.to_vec()]),
        };
        let zeros = vec![false; next.len()];
        let reset = load.reset.as_ref().map(|condition| OutputReset {
            kind: match load.is_asynchronous {
                true => ResetKind::Asynchronous,
                false => ResetKind::Synchronous,
            },
            signal: self.condition(condition),
            values: zeros.clone(),
        });
        let mut levels = stage.levels.iter().flatten();
        let has_start = levels.any(|levels| levels.start.is_some());
        let mut surroundings = Surroundings {
            nets: &mut self.nets,
            rewriter: self.rewriter,
            name,
        };
        surroundings.register(
            "held",
            &load.clock,
            next,
            enable,
            reset.as_ref(),
            has_start.then_some(&zeros),
        )
    }

    fn condition(&mut self, condition: &super::super::pins::Condition<'m>) -> Bit<'m> {
        let net = self
            .nets
            .condition(self.rewriter, condition, Polarity::Positive);
        Bit::of(self.rewriter.api(), net, 0)
    }

    /// The integer in a word of `width` bits.
    fn resize(&mut self, term: &Term<'m>, width: u32) -> Value<'m> {
        if term.bits.is_empty() {
            return self.rewriter.constant(width, &0_u8.into());
        }
        let word = self.nets.word(self.rewriter, &term.bits);
        self.rewriter.resize(word, width, term.signed)
    }

    /// Builds the sums of a chain, and returns the bits of its word.
    fn chain(&mut self, word: &Word<'m>, anchors: &mut Vec<Anchor<'m>>) -> Vec<Bit<'m>> {
        let api = self.rewriter.api();
        let operation = word.operation;
        self.rewriter.insert_before(operation, operation);
        let total = operation.results()[0].width(api);
        let addend = match word.addends.as_slice() {
            [] => None,
            [addend] => Some(Term::of(api, *addend)),
            addends => Some(Term::of(api, self.rewriter.add(addends))),
        };
        self.steps(&word.steps, addend, total, anchors)
    }

    fn steps(
        &mut self,
        steps: &[Step],
        addend: Option<Term<'m>>,
        total: u32,
        anchors: &mut Vec<Anchor<'m>>,
    ) -> Vec<Bit<'m>> {
        let api = self.rewriter.api();
        let low = steps[0].weight;
        let mut bits = match &addend {
            Some(addend) => addend.extended(low),
            None => vec![ZERO; low as usize],
        };
        let mut rest = addend.map(|addend| addend.above(low));
        let extents = (self.plan).extents(steps, rest.as_ref().map(Term::extent), total);
        let extents = extents.expect("the plan has only sums that fit");
        for (index, (step, extent)) in steps.iter().zip(extents).enumerate() {
            let Extent { width, signed } = extent;
            let (width, signed) = match total - step.weight {
                kept if kept < width => (kept, false),
                _ => (width, signed),
            };
            let made = step.tiles.iter().map(|TileId { product, tile }| {
                let made = self.tiles[*product][*tile].clone();
                made.expect("a chain has only tiles in cells")
            });
            let made: Vec<_> = made.collect();
            let sum = match (rest.take(), made.as_slice()) {
                (None, [made]) => {
                    anchors.push(made.anchor(None));
                    made.held.clone()
                }
                (rest, _) => {
                    let rest = rest.map(|rest| self.resize(&rest, width));
                    let products = made.iter().map(|made| self.resize(&made.held, width));
                    let products: Vec<_> = products.collect();
                    let sum = match (step.form, rest, products.as_slice()) {
                        (Form::RestMinusProduct, Some(rest), [product]) => {
                            self.rewriter.sub(rest, *product)
                        }
                        (Form::ProductMinusRest, Some(rest), [product]) => {
                            self.rewriter.sub(*product, rest)
                        }
                        (Form::Sum, rest, products) => {
                            let operands = rest.into_iter().chain(products.iter().copied());
                            self.rewriter.add(&operands.collect::<Vec<_>>())
                        }
                        _ => unreachable!("a difference has one product and a rest"),
                    };
                    let source = sum.defining_operation(api);
                    let made = made.iter().enumerate();
                    anchors.extend(made.map(|(at, made)| made.anchor(source.filter(|_| at == 0))));
                    let bits = Bit::all(api, sum).collect();
                    Term { bits, signed }
                }
            };
            match steps.get(index + 1) {
                Some(next) => {
                    let shift = next.weight - step.weight;
                    bits.extend(sum.extended(shift));
                    rest = Some(sum.above(shift));
                }
                None => bits.extend(sum.extended(total - step.weight)),
            }
        }
        bits
    }

    /// Adds up the chains and the narrow tiles of a product in LUTs.
    fn join(
        &mut self,
        index: usize,
        chains: &[Vec<usize>],
        anchors: &mut Vec<Anchor<'m>>,
    ) -> Value<'m> {
        let plan = self.plan;
        let api = self.rewriter.api();
        let product = &plan.products[index];
        self.rewriter
            .insert_before(product.operation, product.operation);
        let width = product.operation.results()[0].width(api);
        let mut parts = Vec::new();
        for chain in chains {
            let steps = chain.iter().map(|tile| Step {
                weight: product.shift + product.tiles[*tile].weight,
                tiles: vec![TileId {
                    product: index,
                    tile: *tile,
                }],
                form: Form::Sum,
            });
            let steps: Vec<_> = steps.collect();
            let bits = self.steps(&steps, None, width, anchors);
            parts.push(self.nets.word(self.rewriter, &bits));
        }
        for tile in product.tiles.iter().filter(|tile| tile.cell.is_none()) {
            let kept = width - product.shift - tile.weight;
            let operands = (tile.operands.each_ref()).map(|term| self.resize(term, kept));
            let whole = self.rewriter.mul(&operands);
            let source = whole.defining_operation(api);
            let source = source.expect("a product has an op");
            let part = match Multiplication::read(source) {
                Some(part) => {
                    (part.product).build_in_luts(self.rewriter, self.costs, part.operands)
                }
                None => self.rewriter.constant(kept, &0_u8.into()),
            };
            unsafe { self.rewriter.erase(source) };
            let shift = product.shift + tile.weight;
            parts.push(self.rewriter.shift_left(part, shift, width, false));
        }
        match parts[..] {
            [part] => part,
            _ => self.rewriter.add(&parts),
        }
    }
}
