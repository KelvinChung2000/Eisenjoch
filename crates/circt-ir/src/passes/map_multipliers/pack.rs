use std::collections::HashMap;
use std::mem;

use super::super::nets::Nets;
use super::super::pins::Data;
use super::block::{Addend, Block, Load, Packed, PreSum, Route, Source};
use super::registers::{Behind, RegisterFinder};
use super::split::{chains, split, Tile};
use super::term::{holds, Term};
use super::word::{Link, Word};
use crate::operation::{Operation, Value};
use crate::product::Multiplication;
use crate::rewrite::Rewriter;
use crate::target::{Extent, TargetCosts};
use crate::technology::multiplier::{MultiplierBlock, Signs, Stage, Summand};
use crate::timing::Slack;
use crate::view::OpKind;
use crate::wiring::Bit;

const ZERO: Bit<'static> = Bit::Constant(false);

/// Finds what the blocks of a module compute.
pub(super) struct Packer<'a, 'm> {
    pub(super) library: &'a MultiplierBlock,
    pub(super) costs: &'a dyn TargetCosts,
    pub(super) finder: RegisterFinder<'a, 'm>,
    pub(super) slack: Slack<'a, 'm>,
    pub(super) blocks: Vec<Block<'m>>,
    pub(super) words: Vec<Word<'m>>,
    /// The products of which LUTs add some parts.
    pub(super) joined: Vec<Joined<'m>>,
    /// The products that LUTs compute, and the products that are zero.
    pub(super) logic: Vec<(Operation<'m>, Value<'m>)>,
    /// The word and the position that each bit showed first.
    positions: HashMap<Bit<'m>, (usize, usize)>,
}

/// A product that LUTs add up from the chains and from the tiles below the smallest
/// widths.
pub(super) struct Joined<'m> {
    pub(super) operation: Operation<'m>,
    pub(super) chains: Vec<Vec<Link>>,
    pub(super) in_luts: Vec<Tile<'m>>,
    pub(super) shift: u32,
}

/// An operand of a sum that a chain computes, shifted to the left by `shift`.
#[derive(Clone, Copy)]
struct Product {
    operand: usize,
    word: usize,
    shift: u32,
}

impl<'a, 'm> Packer<'a, 'm> {
    pub(super) fn new(
        library: &'a MultiplierBlock,
        costs: &'a dyn TargetCosts,
        finder: RegisterFinder<'a, 'm>,
        slack: Slack<'a, 'm>,
    ) -> Self {
        Self {
            library,
            costs,
            finder,
            slack,
            blocks: Vec::new(),
            words: Vec::new(),
            joined: Vec::new(),
            logic: Vec::new(),
            positions: HashMap::new(),
        }
    }

    /// Gives blocks to a multiplication, and takes in the registers behind it.
    pub(super) fn multiply(&mut self, rewriter: &mut Rewriter<'m>, operation: Operation<'m>) {
        rewriter.insert_before(operation, operation);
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
        if terms.iter().any(Term::is_zero) {
            let zero = rewriter.constant(result.width(api), &0_u8.into());
            self.logic.push((operation, zero));
            return;
        }
        let zeros = terms.each_ref().map(Term::trailing_zeros);
        let zeros_below = zeros[0] + zeros[1];
        if zeros_below >= width {
            let zero = rewriter.constant(result.width(api), &0_u8.into());
            self.logic.push((operation, zero));
            return;
        }
        shift += zeros_below;
        width -= zeros_below;
        let terms = [0, 1].map(|at| terms[at].above(zeros[at]).within(width));
        let Some(tiles) = split(self.library, terms, width) else {
            let logic =
                multiplication
                    .product
                    .build_in_luts(rewriter, self.costs, multiplication.operands);
            self.logic.push((operation, logic));
            return;
        };
        let chains = chains(self.library, self.costs, &tiles, width);
        let total = result.width(api);
        let name = match operation.name_hint() {
            Some(name) => name.to_owned(),
            None => format!("product_{}", self.blocks.len()),
        };
        let chains = chains.iter().map(|chain| {
            let links = chain.iter().map(|tile| {
                let link = Link {
                    block: self.blocks.len(),
                    weight: shift + tiles[*tile].weight,
                };
                let name = match tiles.len() {
                    1 => name.clone(),
                    _ => format!("{name}.{tile}"),
                };
                let block = self.block(operation, name, &tiles[*tile], total - link.weight);
                self.blocks.push(block);
                link
            });
            links.collect::<Vec<_>>()
        });
        let mut chains: Vec<_> = chains.collect();
        for chain in &chains {
            self.connect(chain, None, false, total);
        }
        let in_luts: Vec<_> = tiles.into_iter().filter(|tile| !tile.uses_block).collect();
        if chains.len() > 1 || !in_luts.is_empty() {
            self.joined.push(Joined {
                operation,
                chains,
                in_luts,
                shift,
            });
            return;
        }
        let chain = chains.remove(0);
        let shown = Bit::all(api, result).map(|bit| vec![bit]).collect();
        let word = self.show(Word {
            operation,
            low: vec![ZERO; chain[0].weight as usize],
            chain,
            shown,
        });
        self.pipeline(word);
    }

    fn block(
        &self,
        origin: Operation<'m>,
        name: String,
        tile: &Tile<'m>,
        needed: u32,
    ) -> Block<'m> {
        Block {
            name,
            origin,
            product: tile.extent(),
            signed: match self.library.signs {
                Signs::Signed => [true; 2],
                Signs::Alike | Signs::Separate => [tile.a.signed, tile.b.signed],
            },
            a: tile.a.clone(),
            b: tile.b.clone(),
            pre_sum: None,
            addend: Addend::None,
            negated: None,
            output: tile.extent(),
            needed,
            packed: Packed::default(),
        }
    }

    /// Records what the bits of a word show, and returns its number.
    fn show(&mut self, word: Word<'m>) -> usize {
        let index = self.words.len();
        self.words.push(word);
        self.locate(index);
        index
    }

    fn locate(&mut self, index: usize) {
        for (at, known) in self.words[index].shown.iter().enumerate() {
            let known = known.iter().map(|bit| (*bit, (index, at)));
            self.positions.extend(known);
        }
    }

    /// Lets every block of a chain add the output of the one before it. Returns `false`
    /// and changes nothing if a sum does not fit the output and the word needs it.
    fn connect(
        &mut self,
        chain: &[Link],
        addend: Option<Extent>,
        is_difference: bool,
        width: u32,
    ) -> bool {
        let output_width = self.library.output_width();
        let mut below = addend.map(|extent| (chain[0].weight, extent));
        let mut outputs = Vec::with_capacity(chain.len());
        for Link { block, weight } in chain {
            let product = self.blocks[*block].product;
            let output = match below {
                None => product,
                Some((low, extent)) => {
                    let sum = product.including(Extent {
                        width: extent.width.saturating_sub(weight - low).max(1),
                        ..extent
                    });
                    let sum = Extent {
                        width: sum.width + 1,
                        signed: sum.signed || is_difference,
                    };
                    if holds(sum, output_width, true) {
                        sum
                    } else if width - weight <= output_width {
                        Extent::signed(output_width)
                    } else {
                        return false;
                    }
                }
            };
            outputs.push(output);
            below = Some((*weight, output));
        }
        for (Link { block, weight }, output) in chain.iter().zip(outputs) {
            self.blocks[*block].output = output;
            self.blocks[*block].needed = width - weight;
        }
        for pair in chain.windows(2) {
            self.blocks[pair[1].block].addend = Addend::Block {
                block: pair[0].block,
                shift: pair[1].weight - pair[0].weight,
                route: Route::Fabric,
            };
        }
        true
    }

    /// Takes the registers behind a product into the blocks, between their multipliers
    /// and their post-adders. The register behind several blocks moves in front of their
    /// sum only if another one follows, which stays at the output.
    fn pipeline(&mut self, word: usize) {
        while let Some(behind) = self.finder.behind(&self.words[word].shown) {
            let Behind { load, held, .. } = &behind;
            let Word { chain, .. } = &self.words[word];
            let registers = &self.library.registers;
            let accepts = |link: &Link| {
                let packed = &self.blocks[link.block].packed;
                packed.accepts(registers, Stage::Product, load)
            };
            let has_next = || {
                let last = self.words[word].last();
                let next = self.finder.behind(&held[last.weight as usize..]);
                next.is_some_and(|next| {
                    let packed = &self.blocks[last.block].packed;
                    packed.accepts(registers, Stage::Output, &next.load)
                })
            };
            if !chain.iter().all(accepts) || (chain.len() > 1 && !has_next()) {
                return;
            }
            for link in chain {
                let packed = &mut self.blocks[link.block].packed;
                packed.add(registers, Stage::Product, load);
            }
            self.finder.take(&behind);
            self.words[word].shown = behind.held;
            self.locate(word);
        }
    }

    /// Lets post-adders take over a sum or a difference with a product in it. A sum that
    /// passes several blocks may not make the slowest path slower.
    pub(super) fn add(&mut self, rewriter: &mut Rewriter<'m>, operation: Operation<'m>) {
        let Some((order, negated)) = self.order(operation) else {
            return;
        };
        if order.is_empty() {
            return;
        }
        let latest = &order[order.len() - 1..];
        let orders = [order.as_slice(), latest];
        let on_time = orders
            .iter()
            .find(|order| self.is_on_time(operation, order));
        if let Some(order) = on_time {
            self.take_sum(rewriter, operation, order, negated);
        }
    }

    /// The products whose blocks add up the operands, in the order of their chain, and
    /// what they subtract. The last one is the only one that can have several blocks.
    fn order(&self, operation: Operation<'m>) -> Option<(Vec<Product>, Option<Summand>)> {
        let adder = self.library.post_adder.as_ref()?;
        let operands = operation.operands().into_iter().enumerate();
        let products = operands.map(|(operand, value)| self.product_in(operation, operand, value));
        let products: Vec<_> = products.collect();
        let length = |product: &Product| self.words[product.word].chain.len();
        if OpKind::read(operation) == Some(OpKind::Sub) {
            let subtracts = |summand| adder.subtracts.contains(&summand);
            return match products[..] {
                [minuend, Some(subtrahend)] if subtracts(Summand::Product) => {
                    let low = self.base(&subtrahend);
                    let links =
                        |minuend: &Product| self.base(minuend) == low && length(minuend) == 1;
                    let order = minuend.filter(links).into_iter().chain([subtrahend]);
                    Some((order.collect(), Some(Summand::Product)))
                }
                [Some(minuend), _] if subtracts(Summand::Addend) => {
                    Some((vec![minuend], Some(Summand::Addend)))
                }
                _ => None,
            };
        }
        let mut products: Vec<_> = products.into_iter().flatten().collect();
        let low = products.iter().map(|product| self.base(product));
        let low = low.max_by_key(|low| {
            let alike = products.iter().filter(|product| self.base(product) == *low);
            alike.count()
        })?;
        products.retain(|product| self.base(product) == low);
        let (single, long): (Vec<_>, Vec<_>) = products
            .into_iter()
            .partition(|product| length(product) == 1);
        let long = long.first().copied();
        let limit = (self.library.cascade.as_ref()).map_or(1, |cascade| cascade.length);
        let free = limit.saturating_sub(long.as_ref().map_or(0, length));
        let mut order: Vec<_> = single.into_iter().take(free).collect();
        order.extend(long);
        Some((order, None))
    }

    /// The position of the first block of a product in a sum.
    fn base(&self, product: &Product) -> u32 {
        product.shift + self.words[product.word].first().weight
    }

    fn is_on_time(&self, operation: Operation<'m>, order: &[Product]) -> bool {
        let operands = operation.operands();
        let products = order.iter().map(|product| {
            let length = self.words[product.word].chain.len();
            (operands[product.operand], length)
        });
        let products: Vec<_> = products.collect();
        if let [(_, 1)] = products[..] {
            return true;
        }
        let width = operation.results()[0].width(operation.api);
        let arrival = self
            .slack
            .cascaded(width, &others(&operands, order), &products);
        self.slack.allows(&[(operation, arrival)])
    }

    fn take_sum(
        &mut self,
        rewriter: &mut Rewriter<'m>,
        operation: Operation<'m>,
        order: &[Product],
        negated: Option<Summand>,
    ) {
        let api = operation.api;
        let width = operation.results()[0].width(api);
        let low = self.base(&order[0]);
        let term = match others(&operation.operands(), order)[..] {
            [] => None,
            [value] => Some(Term::of(api, value)),
            ref others => {
                rewriter.insert_before(operation, operation);
                Some(Term::of(api, rewriter.add(others)))
            }
        };
        let below = term.as_ref().map(|term| term.extended(low));
        let below = below.unwrap_or_else(|| vec![ZERO; low as usize]);
        if negated == Some(Summand::Addend) && below.iter().any(|bit| *bit != ZERO) {
            return;
        }
        let term = term.map(|term| term.above(low));
        let output_width = self.library.output_width();
        let fits = |term: &Term<'m>| term.fits(output_width, true) || width - low <= output_width;
        if !term.as_ref().is_none_or(fits) {
            return;
        }
        let chain = order.iter().flat_map(|product| {
            let links = self.words[product.word].chain.iter();
            links.map(|link| Link {
                weight: link.weight + product.shift,
                ..*link
            })
        });
        let chain: Vec<_> = chain.collect();
        let extent = term.as_ref().map(Term::extent);
        if !self.connect(&chain, extent, negated.is_some(), width) {
            return;
        }
        let first = &mut self.blocks[chain[0].block];
        if let Some(term) = term {
            first.addend = Addend::Term(term);
        }
        match negated {
            Some(Summand::Product) => {
                let subtrahend = order[order.len() - 1].word;
                for link in &self.words[subtrahend].chain {
                    self.blocks[link.block].negated = negated;
                }
            }
            _ => first.negated = negated,
        }
        for product in order {
            self.words[product.word].shown = Vec::new();
        }
        let shown = Bit::all(api, operation.results()[0]);
        self.show(Word {
            operation,
            low: below,
            chain,
            shown: shown.map(|bit| vec![bit]).collect(),
        });
    }

    /// The product that an operand of `operation` consists of, if nothing else reads it
    /// and its first block has a post-adder to spare.
    fn product_in(
        &self,
        operation: Operation<'m>,
        operand: usize,
        value: Value<'m>,
    ) -> Option<Product> {
        let bits: Vec<_> = Bit::all(operation.api, value).collect();
        let low = bits.iter().position(|bit| *bit != ZERO)?;
        let (index, at) = *self.positions.get(&bits[low])?;
        let shift = low.checked_sub(at)?;
        let word = &self.words[index];
        let is_free = matches!(self.blocks[word.first().block].addend, Addend::None);
        let is_first = word.first().weight as usize + shift < bits.len();
        let is_whole = word.last().weight as usize + shift < bits.len();
        let mut above = bits[shift..].iter().enumerate();
        let matches = above.all(|(at, bit)| word.shows(&self.blocks, at, *bit));
        let mut shown = word.shown.iter().flatten();
        let is_sole = shown.all(|bit| {
            let count = bits.iter().filter(|other| *other == bit).count();
            !self.finder.is_read(*bit)
                || self.finder.sole_operation(*bit) == Some((operation, count))
        });
        let shift = shift as u32;
        (is_free && is_first && is_whole && matches && is_sole).then_some(Product {
            operand,
            word: index,
            shift,
        })
    }

    /// Takes the registers behind the last block of every word into its output.
    pub(super) fn register_outputs(&mut self) {
        for index in 0..self.words.len() {
            loop {
                let word = &self.words[index];
                let Link { block, weight } = word.last();
                let Some(above) = word.shown.get(weight as usize..) else {
                    break;
                };
                let registers = &self.library.registers;
                let packed = &mut self.blocks[block].packed;
                let Some(behind) = (self.finder.behind(above))
                    .filter(|behind| packed.accepts(registers, Stage::Output, &behind.load))
                else {
                    break;
                };
                packed.add(registers, Stage::Output, &behind.load);
                self.finder.take(&behind);
                self.words[index]
                    .shown
                    .splice(weight as usize.., behind.held);
            }
        }
    }

    /// Where the bits of the design come from that the blocks show.
    pub(super) fn sources(&self) -> HashMap<Bit<'m>, Source<'m>> {
        let mut sources = HashMap::new();
        for word in &self.words {
            for (index, shown) in (0..).zip(&word.shown) {
                let source = word.source(&self.blocks, index);
                sources.extend(shown.iter().map(|bit| (*bit, source)));
            }
        }
        sources
    }

    /// Uses the cascades between blocks, and the accumulators.
    pub(super) fn route(&mut self) {
        let sources = self.sources();
        let mut successors: Vec<Option<usize>> = vec![None; self.blocks.len()];
        for index in 0..self.blocks.len() {
            if let Addend::Block { block, shift, .. } = self.blocks[index].addend {
                if self.cascades(&mut successors, block, index, shift) {
                    self.blocks[index].addend = Addend::Block {
                        block,
                        shift,
                        route: Route::Cascade,
                    };
                }
            }
        }
        for index in 0..self.blocks.len() {
            let Addend::Term(term) = &self.blocks[index].addend else {
                continue;
            };
            let Some((block, shift)) = self.shown_in(&sources, term, self.blocks[index].needed)
            else {
                continue;
            };
            let adder = self.library.post_adder.as_ref();
            let accumulates = adder.is_some_and(|adder| adder.accumulates);
            if block == index {
                let count = self.blocks[index].packed.count(Stage::Output);
                if accumulates && shift == 0 && count == 1 {
                    self.blocks[index].addend = Addend::Output;
                }
            } else if self.cascades(&mut successors, block, index, shift) {
                self.blocks[index].addend = Addend::Block {
                    block,
                    shift,
                    route: Route::Cascade,
                };
            }
        }
    }

    /// The block whose output without its lowest bits is `term`, if there is one.
    fn shown_in(
        &self,
        sources: &HashMap<Bit<'m>, Source<'m>>,
        term: &Term<'m>,
        needed: u32,
    ) -> Option<(usize, u32)> {
        let Source::Block { block, bit: shift } = *sources.get(term.bits.first()?)? else {
            return None;
        };
        let output = self.blocks[block].output;
        let is_whole = needed <= term.width()
            || (output.width.saturating_sub(shift) <= term.width() && output.signed == term.signed);
        let mut bits = (shift..).zip(&term.bits);
        let is_shown = bits
            .all(|(index, bit)| sources.get(bit) == Some(&self.blocks[block].source(block, index)));
        (is_whole && is_shown).then_some((block, shift))
    }

    /// Whether the cascade can lead from one block to another, and reserves it.
    fn cascades(
        &self,
        successors: &mut [Option<usize>],
        from: usize,
        to: usize,
        shift: u32,
    ) -> bool {
        let Some(cascade) = &self.library.cascade else {
            return false;
        };
        let before = |block: usize| match self.blocks[block].addend {
            Addend::Block {
                block,
                route: Route::Cascade,
                ..
            } => Some(block),
            _ => None,
        };
        let chain = std::iter::successors(Some(from), |block| before(*block));
        let after = std::iter::successors(Some(to), |block| successors[*block]);
        let mut length = after.count();
        for block in chain {
            if block == to {
                return false;
            }
            length += 1;
        }
        let is_free = successors[from].is_none() && length <= cascade.length;
        let fits = is_free && cascade.shifts.contains(&shift);
        if fits {
            successors[from] = Some(to);
        }
        fits
    }

    /// Takes the adders and the registers in front of every block into it.
    pub(super) fn take_inputs(&mut self, rewriter: &mut Rewriter<'m>, nets: &mut Nets<'m>) {
        for index in 0..self.blocks.len() {
            let origin = self.blocks[index].origin;
            rewriter.insert_before(origin, origin);
            if self.library.pre_adder.is_some() && !self.pre_add(index) {
                let block = &self.blocks[index];
                let [a, b] = [self.library.a, self.library.b].map(|port| port.width);
                if block.b.fits(a, block.signed[1]) && block.a.fits(b, block.signed[0]) {
                    self.swap(index);
                    if !self.pre_add(index) {
                        self.swap(index);
                    }
                }
            }
            for stage in [Stage::A, Stage::B, Stage::C, Stage::D] {
                while let Some((load, data)) = self.register_at(index, stage) {
                    let data = data.iter().map(|data| {
                        let net = nets.data(rewriter, data);
                        Bit::of(rewriter.api(), net, 0)
                    });
                    let data = data.collect();
                    let block = &mut self.blocks[index];
                    let registers = &self.library.registers;
                    block.packed.add(registers, stage, &load);
                    block.input_mut(stage).expect("the stage is in use").bits = data;
                }
            }
        }
    }

    fn swap(&mut self, index: usize) {
        let block = &mut self.blocks[index];
        mem::swap(&mut block.a, &mut block.b);
        block.signed.reverse();
    }

    /// The register in front of an input, if the block has one more there.
    fn register_at(&self, index: usize, stage: Stage) -> Option<(Load<'m>, Vec<Data<'m>>)> {
        let block = &self.blocks[index];
        let port = match stage {
            Stage::B => self.library.b.width,
            Stage::C => self.library.output_width(),
            _ => self.library.a.width,
        };
        let term = block.input(stage)?;
        let mut bits = term.bits.clone();
        if !term.signed && term.width() < port {
            bits.push(ZERO);
        }
        [true, false].into_iter().find_map(|can_reset| {
            let (load, mut data) = self.finder.in_front(&bits, can_reset)?;
            data.truncate(term.bits.len());
            let accepts = (block.packed).accepts(&self.library.registers, stage, &load);
            accepts.then_some((load, data))
        })
    }

    /// Takes the adder in front of `a` into the block, with a register behind it.
    fn pre_add(&mut self, index: usize) -> bool {
        let block = &self.blocks[index];
        let a = block.a.clone().trimmed();
        let sole = |bit: &Bit<'m>| self.finder.sole_operation(*bit);
        let is_own = |bit: &Bit<'m>| {
            sole(bit).is_some_and(|(reader, _)| reader == block.origin)
                && !block.b.bits.contains(bit)
        };
        if !a.bits.iter().all(is_own) {
            return false;
        }
        let mut register = None;
        let mut sum = self.pre_sum(block, &a);
        if sum.is_none() {
            let found = [true, false].into_iter().find_map(|can_reset| {
                let (load, data) = self.finder.in_front(&a.bits, can_reset)?;
                let registers = &self.library.registers;
                let accepts = (block.packed).accepts(registers, Stage::PreSum, &load);
                let bits = data.into_iter().map(|data| match data {
                    Data::Bit(bit) => sole(&bit).map(|_| bit),
                    Data::Mux { .. } => None,
                });
                let bits: Option<Vec<_>> = bits.collect();
                Some((load, bits.filter(|_| accepts)?))
            });
            if let Some((load, bits)) = found {
                let behind = Term {
                    bits,
                    signed: a.signed,
                };
                sum = self.pre_sum(block, &behind);
                register = Some(load);
            }
        }
        let Some((a, pre_sum)) = sum else {
            return false;
        };
        let block = &mut self.blocks[index];
        block.a = a;
        block.pre_sum = Some(pre_sum);
        if let Some(load) = register {
            let registers = &self.library.registers;
            block.packed.add(registers, Stage::PreSum, &load);
        }
        true
    }

    /// The operands of the adder that makes `sum`, if the pre-adder gives the same.
    fn pre_sum(&self, block: &Block<'m>, sum: &Term<'m>) -> Option<(Term<'m>, PreSum<'m>)> {
        let api = self.finder.api;
        let Some(Bit::Signal { value, index: 0 }) = sum.bits.first().copied() else {
            return None;
        };
        let adder = value.defining_operation(api)?;
        if self.words.iter().any(|word| word.operation == adder) {
            return None;
        }
        let subtracts = match OpKind::read(adder)? {
            OpKind::Add => false,
            OpKind::Sub => true,
            _ => return None,
        };
        let can_subtract = self.library.pre_adder.is_some_and(|adder| adder.subtracts);
        let &[left, right] = adder.operands().as_slice() else {
            return None;
        };
        let mut bits = (0..).zip(&sum.bits);
        if (subtracts && !can_subtract)
            || !bits.all(|(index, bit)| *bit == Bit::Signal { value, index })
        {
            return None;
        }
        let mut terms = [left, right].map(|operand| Term::of(api, operand));
        let width = value.width(api);
        let extent = terms[0].extent().including(terms[1].extent());
        let extent = Extent {
            width: extent.width + 1,
            signed: extent.signed || subtracts,
        };
        let is_whole = sum.width() == width || Term::of(api, value) == *sum;
        let is_exact = is_whole && holds(extent, width, sum.signed);
        if !is_exact {
            if block.needed > sum.width() {
                return None;
            }
            terms = terms.map(|term| Term {
                bits: term.extended(sum.width()),
                signed: block.signed[0],
            });
        }
        let port = self.library.a.width;
        if !terms.iter().all(|term| term.fits(port, block.signed[0])) {
            return None;
        }
        let [left, right] = terms;
        let depth = |term: &Term<'m>| self.finder.depth(&term.bits);
        let (d, a) = match !subtracts && depth(&left) > depth(&right) {
            true => (right, left),
            false => (left, right),
        };
        Some((a, PreSum { d, subtracts }))
    }
}

/// The operands that are not among the products.
fn others<'m>(operands: &[Value<'m>], products: &[Product]) -> Vec<Value<'m>> {
    let is_product = |operand: &usize| products.iter().any(|product| product.operand == *operand);
    let others = (0..operands.len()).filter(|operand| !is_product(operand));
    others.map(|operand| operands[operand]).collect()
}
