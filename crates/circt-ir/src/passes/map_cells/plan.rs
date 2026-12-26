use std::collections::HashMap;

use super::super::match_cells::term::{holds, Term};
use super::super::match_cells::{Behind, Design, Pattern, Shown, ZERO};
use super::multiplier::Adder;
use super::split::{above, chains, cover, Chains, Tile};
use crate::known_bits::extent;
use crate::operation::{Operation, Value};
use crate::product::Multiplication;
use crate::target::{DspId, Extent, TargetCosts};
use crate::timing::Slack;
use crate::view::OpKind;
use crate::wiring::Bit;

/// How the products and the sums of a module are divided among cells.
pub(super) struct Plan<'a, 'm> {
    /// The adders of the cells, each for a pattern and for a cell of the costs.
    adders: &'a [Option<Adder<'a>>],
    patterns: &'a [Pattern<'a>],
    costs: &'a dyn TargetCosts,
    slack: Slack<'a, 'm>,
    pub(super) design: Design<'m>,
    pub(super) products: Vec<Product<'m>>,
    pub(super) words: Vec<Word<'m>>,
    /// The products that LUTs compute, and the products that are zero.
    pub(super) in_luts: Vec<Operation<'m>>,
    pub(super) zeros: Vec<Operation<'m>>,
    /// The products of which LUTs add some parts, with their chains.
    pub(super) joined: Vec<(usize, Chains)>,
    /// The word and the position that each bit showed first.
    positions: HashMap<Bit<'m>, (usize, usize)>,
}

/// A product that cells compute, at least in part.
pub(super) struct Product<'m> {
    pub(super) operation: Operation<'m>,
    pub(super) tiles: Vec<Tile<'m>>,
    /// The zeros below the lowest tile.
    pub(super) shift: u32,
    /// The registers behind the product that move in front of its sum.
    pub(super) stages: Vec<Behind<'m>>,
}

/// A tile, by the numbers of its product and of the tile in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TileId {
    pub(super) product: usize,
    pub(super) tile: usize,
}

/// What a cell of a chain computes from its tiles and from the rest, which is what
/// comes from the cell before it or from the addend.
#[derive(Clone, Debug)]
pub(super) struct Step {
    pub(super) weight: u32,
    pub(super) tiles: Vec<TileId>,
    pub(super) form: Form,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Form {
    Sum,
    RestMinusProduct,
    ProductMinusRest,
}

/// The result of an op, which a chain of cells computes.
pub(super) struct Word<'m> {
    pub(super) operation: Operation<'m>,
    pub(super) steps: Vec<Step>,
    /// The operands of the sum that are not products.
    pub(super) addends: Vec<Value<'m>>,
    /// The bits of the design that show each bit now. They are the outputs of the
    /// registers that the chain holds, and nothing for a word that a sum took in.
    pub(super) shown: Shown<'m>,
}

impl Word<'_> {
    fn first(&self) -> u32 {
        self.steps[0].weight
    }

    fn last(&self) -> u32 {
        self.steps[self.steps.len() - 1].weight
    }
}

/// An operand of a sum that a chain computes, shifted to the left by `shift`.
#[derive(Clone, Copy)]
struct Summand {
    operand: usize,
    word: usize,
    shift: u32,
}

impl<'a, 'm> Plan<'a, 'm> {
    pub(super) fn new(
        adders: &'a [Option<Adder<'a>>],
        patterns: &'a [Pattern<'a>],
        costs: &'a dyn TargetCosts,
        slack: Slack<'a, 'm>,
        design: Design<'m>,
    ) -> Self {
        Self {
            adders,
            patterns,
            costs,
            slack,
            design,
            products: Vec::new(),
            words: Vec::new(),
            in_luts: Vec::new(),
            zeros: Vec::new(),
            joined: Vec::new(),
            positions: HashMap::new(),
        }
    }

    /// Divides a multiplication into tiles, and takes in the registers behind it.
    pub(super) fn multiply(&mut self, operation: Operation<'m>) {
        let api = operation.api;
        let result = operation.results()[0];
        let multiplication = Multiplication::read(operation);
        let multiplication = multiplication.expect("the products are split");
        let ([left, right], mut width) = multiplication.product.multiplier();
        let mut shift = multiplication.product.shift();
        let bits = |operand: usize, low: u32, extent: Extent| {
            let bits = Bit::all(api, multiplication.operands[operand]);
            let bits = bits.skip(low as usize).take(extent.width as usize);
            Term {
                bits: bits.collect(),
                signed: extent.signed,
            }
        };
        let terms = [bits(0, 0, left), bits(1, shift, right)];
        let zeros = terms.each_ref().map(Term::trailing_zeros);
        let zeros_below = zeros[0] + zeros[1];
        if terms.iter().any(Term::is_zero) || zeros_below >= width {
            self.zeros.push(operation);
            return;
        }
        shift += zeros_below;
        width -= zeros_below;
        let terms = [0, 1].map(|at| terms[at].above(zeros[at]).within(width));
        let Some(tiles) = cover(self.costs, &terms, width) else {
            self.in_luts.push(operation);
            return;
        };
        let chains = chains(self.costs, &tiles, width);
        let product = self.products.len();
        let is_whole = tiles.iter().all(|tile| tile.cell.is_some());
        let steps = |chain: &Vec<usize>| {
            let steps = chain.iter().map(|tile| Step {
                weight: shift + tiles[*tile].weight,
                tiles: vec![TileId {
                    product,
                    tile: *tile,
                }],
                form: Form::Sum,
            });
            steps.collect::<Vec<_>>()
        };
        match chains.as_slice() {
            [chain] if is_whole => {
                let shown = Bit::all(api, result).map(|bit| vec![bit]).collect();
                let steps = steps(chain);
                let cell = tiles[0].cell.expect("cells compute the whole product");
                let (stages, shown) = self.pipeline(cell, &steps, shown);
                self.products.push(Product {
                    operation,
                    tiles,
                    shift,
                    stages,
                });
                self.show(Word {
                    operation,
                    steps,
                    addends: Vec::new(),
                    shown,
                });
            }
            _ => {
                self.joined.push((product, chains));
                self.products.push(Product {
                    operation,
                    tiles,
                    shift,
                    stages: Vec::new(),
                });
            }
        }
    }

    fn show(&mut self, word: Word<'m>) {
        let index = self.words.len();
        for (at, known) in word.shown.iter().enumerate() {
            let known = known.iter().map(|bit| (*bit, (index, at)));
            self.positions.extend(known);
        }
        self.words.push(word);
    }

    /// Finds the registers behind a product that cells can hold between their
    /// multipliers and their adders. The register behind several cells moves in front
    /// of their sum only if another one follows, which stays at the output.
    fn pipeline(
        &mut self,
        cell: DspId,
        steps: &[Step],
        mut shown: Shown<'m>,
    ) -> (Vec<Behind<'m>>, Shown<'m>) {
        let mut stages: Vec<Behind<'m>> = Vec::new();
        let Some(adder) = &self.adders[cell.0] else {
            return (stages, shown);
        };
        while let Some(behind) = self.design.behind(&shown, &self.design.taken) {
            let loads = stages.iter().chain([&behind]).map(|stage| &stage.load);
            let loads: Vec<_> = loads.collect();
            let next = (steps.len() > 1).then(|| {
                let last = steps[steps.len() - 1].weight;
                let held = &behind.held[last as usize..];
                self.design.behind(held, &self.design.taken)
            });
            let next = match &next {
                None => None,
                Some(None) => break,
                Some(Some(next)) => Some(&next.load),
            };
            if !starts_at_zero(&behind) || !adder.holds(&self.patterns[cell.0], &loads, next) {
                break;
            }
            shown.clone_from(&behind.held);
            stages.push(behind);
        }
        for stage in &stages {
            self.design.taken.add(stage);
        }
        (stages, shown)
    }

    /// Lets cells take over a sum or a difference with a product in it. A sum that
    /// passes several cells may not make the slowest path slower.
    pub(super) fn add(&mut self, operation: Operation<'m>) {
        let Some((order, form)) = self.order(operation) else {
            return;
        };
        let Some(first) = order.first() else {
            return;
        };
        let adders = self.adders;
        let adder = &adders[self.cell(first).0];
        let adder = adder.as_ref().expect("the cells of the order can add");
        let latest = &order[order.len() - 1..];
        let mut orders = [order.as_slice(), latest].into_iter();
        let is_on_time = |order: &&[Summand]| {
            let fits_one_cell = self.chain(adder, order, form).len() == 1;
            fits_one_cell || self.is_on_time(operation, order)
        };
        if let Some(order) = orders.find(is_on_time) {
            self.take_sum(adder, operation, order, form);
        }
    }

    /// The products that cells add up, in the order of their chain, and what the first
    /// or the last of them does with the rest. Only the last one can have several cells.
    fn order(&self, operation: Operation<'m>) -> Option<(Vec<Summand>, Form)> {
        let adder_of = |summand: &Summand| self.adders[self.cell(summand).0].as_ref();
        let subtracts =
            |summand: &Summand, does: fn(&Adder<'_>) -> bool| adder_of(summand).is_some_and(does);
        let operands = operation.operands().into_iter().enumerate();
        let summands = operands.map(|(operand, value)| {
            let summand = self.product_in(operation, operand, value);
            summand.filter(|summand| adder_of(summand).is_some())
        });
        let summands: Vec<_> = summands.collect();
        let length = |summand: &Summand| self.words[summand.word].steps.len();
        if OpKind::read(operation) == Some(OpKind::Sub) {
            return match summands[..] {
                [minuend, Some(subtrahend)]
                    if subtracts(&subtrahend, |adder| adder.subtracts_product) =>
                {
                    let place = self.place(&subtrahend);
                    let links =
                        |minuend: &Summand| self.place(minuend) == place && length(minuend) == 1;
                    let order = minuend.filter(links).into_iter().chain([subtrahend]);
                    Some((order.collect(), Form::RestMinusProduct))
                }
                [Some(minuend), _] if subtracts(&minuend, |adder| adder.subtracts_addend) => {
                    Some((vec![minuend], Form::ProductMinusRest))
                }
                _ => None,
            };
        }
        let mut summands: Vec<_> = summands.into_iter().flatten().collect();
        let places = summands.iter().map(|summand| self.place(summand));
        let place = places.max_by_key(|place| {
            let alike = summands.iter();
            alike
                .filter(|summand| self.place(summand) == *place)
                .count()
        })?;
        summands.retain(|summand| self.place(summand) == place);
        let (DspId(cell), _) = place;
        let products = self.adders[cell].as_ref().map_or(1, |adder| adder.products);
        let (single, long): (Vec<_>, Vec<_>) = summands
            .into_iter()
            .partition(|summand| length(summand) == 1);
        let long = long.first().copied();
        let name = &self.costs.dsps()[cell].cell;
        let limit = self.costs.device().chain_length(name).unwrap_or(1);
        let free = limit.saturating_sub(long.as_ref().map_or(0, length));
        let mut order: Vec<_> = single.into_iter().take(free * products).collect();
        order.extend(long);
        Some((order, Form::Sum))
    }

    /// The kind of the cells of a word, and its position in a sum. Only products that
    /// agree in both share a chain.
    fn place(&self, summand: &Summand) -> (DspId, u32) {
        (self.cell(summand), self.base(summand))
    }

    fn cell(&self, summand: &Summand) -> DspId {
        self.cell_of(&self.words[summand.word].steps)
    }

    fn cell_of(&self, steps: &[Step]) -> DspId {
        let cell = self.tile(steps[0].tiles[0]).cell;
        cell.expect("a chain has only tiles in cells")
    }

    /// The position of the first tile of a product in a sum.
    fn base(&self, summand: &Summand) -> u32 {
        summand.shift + self.words[summand.word].first()
    }

    fn is_on_time(&self, operation: Operation<'m>, order: &[Summand]) -> bool {
        let operands = operation.operands();
        let products = order.iter().map(|summand| {
            let length = self.words[summand.word].steps.len();
            (operands[summand.operand], length)
        });
        let products: Vec<_> = products.collect();
        let width = operation.results()[0].width(operation.api);
        let dsp = &self.costs.dsps()[self.cell(&order[0]).0];
        let addends = others(&operands, order);
        let arrival = self.slack.cascaded(dsp, width, &addends, &products);
        self.slack.allows(&[(operation, arrival)])
    }

    fn take_sum(
        &mut self,
        adder: &Adder<'_>,
        operation: Operation<'m>,
        order: &[Summand],
        form: Form,
    ) {
        let api = operation.api;
        let width = operation.results()[0].width(api);
        let low = self.base(&order[0]);
        let addends = others(&operation.operands(), order);
        let has_low_bits = match addends[..] {
            [] => false,
            [addend] => Bit::all(api, addend)
                .take(low as usize)
                .any(|bit| bit != ZERO),
            _ => low > 0,
        };
        if form == Form::ProductMinusRest && has_low_bits {
            return;
        }
        let rest = self.addend(&addends, width);
        let rest = rest.map(|rest| above(rest, low));
        let fits = |rest: Extent| holds(rest, adder.width, true) || width - low <= adder.width;
        if !rest.is_none_or(fits) {
            return;
        }
        let steps = self.chain(adder, order, form);
        if self.extents(&steps, rest, width).is_none() {
            return;
        }
        for summand in order {
            self.words[summand.word].shown = Vec::new();
        }
        let shown = Bit::all(api, operation.results()[0]);
        self.show(Word {
            operation,
            steps,
            addends,
            shown: shown.map(|bit| vec![bit]).collect(),
        });
    }

    /// The steps of the products in one chain. Products with a single tile share a cell
    /// that adds up several of them.
    fn chain(&self, adder: &Adder<'_>, order: &[Summand], form: Form) -> Vec<Step> {
        let mut steps: Vec<Step> = Vec::new();
        for (index, summand) in order.iter().enumerate() {
            let is_last = index + 1 == order.len();
            let moved = self.words[summand.word].steps.iter().map(|step| Step {
                weight: step.weight + summand.shift,
                form: match form {
                    Form::RestMinusProduct if is_last => form,
                    Form::ProductMinusRest if step.weight == self.words[summand.word].first() => {
                        form
                    }
                    _ => step.form,
                },
                tiles: step.tiles.clone(),
            });
            let moved: Vec<_> = moved.collect();
            match (steps.last_mut(), moved.as_slice()) {
                (Some(last), [step])
                    if last.tiles.len() < adder.products
                        && last.weight == step.weight
                        && [last.form, step.form] == [Form::Sum; 2] =>
                {
                    last.tiles.extend(&step.tiles);
                }
                _ => steps.extend(moved),
            }
        }
        steps
    }

    /// The extent of a sum that LUTs add up in front of the cell.
    pub(super) fn addend(&self, addends: &[Value<'m>], width: u32) -> Option<Extent> {
        let extents = addends
            .iter()
            .map(|addend| extent(self.design.api, *addend));
        let widest = extents.reduce(Extent::including)?;
        Some(match addends.len() {
            1 => widest,
            count => widest.with_carries(count).within(width),
        })
    }

    pub(super) fn tile(&self, TileId { product, tile }: TileId) -> &Tile<'m> {
        &self.products[product].tiles[tile]
    }

    /// The integers that each step gives, in a word of `width` bits. Returns `None` if
    /// a sum does not fit the cell and the word needs it.
    pub(super) fn extents(
        &self,
        steps: &[Step],
        rest: Option<Extent>,
        width: u32,
    ) -> Option<Vec<Extent>> {
        let adder = self.adders[self.cell_of(steps).0].as_ref();
        let adder_width = adder.map(|adder| adder.width);
        let mut rest = rest.map(|extent| (steps[0].weight, extent));
        let mut extents = Vec::with_capacity(steps.len());
        for step in steps {
            let mut operands: Vec<_> = step
                .tiles
                .iter()
                .map(|id| self.tile(*id).extent())
                .collect();
            operands.extend(rest.map(|(low, extent)| above(extent, step.weight - low)));
            let count = operands.len();
            let widest = operands.into_iter().reduce(Extent::including)?;
            let sum = match (count, step.form) {
                (1, Form::Sum | Form::ProductMinusRest) => widest,
                (_, Form::Sum) => widest.with_carries(count),
                _ => Extent::signed(widest.width + 1),
            };
            let sum = match adder_width {
                Some(adder) if count > 1 && !holds(sum, adder, true) => {
                    (width - step.weight <= adder).then(|| Extent::signed(adder))?
                }
                _ => sum,
            };
            extents.push(sum);
            rest = Some((step.weight, sum));
        }
        Some(extents)
    }

    /// The product that an operand of `operation` consists of, if nothing else reads it
    /// and its first cell has an adder to spare.
    fn product_in(
        &self,
        operation: Operation<'m>,
        operand: usize,
        value: Value<'m>,
    ) -> Option<Summand> {
        let bits: Vec<_> = Bit::all(operation.api, value).collect();
        let low = bits.iter().position(|bit| *bit != ZERO)?;
        let (index, at) = *self.positions.get(&bits[low])?;
        let shift = low.checked_sub(at)?;
        let word = &self.words[index];
        let is_free = word.addends.is_empty() && word.steps[0].form == Form::Sum;
        let is_first = word.first() as usize + shift < bits.len();
        let is_whole = word.last() as usize + shift < bits.len();
        let mut above = bits[shift..].iter().enumerate();
        let matches = above.all(|(at, bit)| self.shows(word, at, *bit));
        let mut shown = word.shown.iter().flatten();
        let own = &self.design.taken;
        let is_sole = shown.all(|bit| {
            let count = bits.iter().filter(|other| *other == bit).count();
            !self.design.is_read(*bit, own)
                || self.design.sole_operation(*bit, own) == Some((operation, count))
        });
        let shift = shift as u32;
        (is_free && is_first && is_whole && matches && is_sole).then_some(Summand {
            operand,
            word: index,
            shift,
        })
    }

    /// Whether `bit` is the bit `index` of the integer that the word holds.
    fn shows(&self, word: &Word<'m>, index: usize, bit: Bit<'m>) -> bool {
        let is_at = |index: usize| {
            let known = word.shown.get(index);
            known.is_some_and(|known| known.contains(&bit))
        };
        let extents = self.extents(&word.steps, None, word.shown.len() as u32);
        let Extent { width, signed } = *extents
            .as_ref()
            .and_then(|extents| extents.last())
            .expect("the chain of a word fits its cells");
        let top = (width + word.last()) as usize;
        let mut above = top - usize::from(signed)..word.shown.len();
        is_at(index) || (index >= top && (above.any(is_at) || (!signed && bit == ZERO)))
    }
}

fn starts_at_zero(behind: &Behind<'_>) -> bool {
    let mut levels = behind.levels.iter().flatten();
    levels.all(|levels| levels.start != Some(true) && levels.reset != Some(true))
}

/// The operands that are not among the products.
fn others<'m>(operands: &[Value<'m>], products: &[Summand]) -> Vec<Value<'m>> {
    let is_product = |operand: &usize| products.iter().any(|product| product.operand == *operand);
    let others = (0..operands.len()).filter(|operand| !is_product(operand));
    others.map(|operand| operands[operand]).collect()
}
