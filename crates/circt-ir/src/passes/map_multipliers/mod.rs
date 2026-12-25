mod block;
mod cells;
mod pack;
mod registers;
mod split;
mod term;
mod word;

use std::collections::HashSet;
use std::sync::Arc;

use super::allocate_dsps::SplitProduct;
use super::map_memories::{register_words, Outputs};
use super::nets::Nets;
use super::pins::Muxes;
use crate::cell::Declarations;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::product::Multiplication;
use crate::rewrite::{rewrite_greedily, rewrite_module, Rewriter};
use crate::target::TargetCosts;
use crate::technology::multiplier::MultiplierBlock;
use crate::technology::Technology;
use crate::timing::Slack;
use crate::view::{Design, HwModule, OpKind};
use crate::wiring::Bit;
use cells::CellBuilder;
use pack::{Joined, Packer};
use registers::RegisterFinder;

/// Makes generic multiplier cells of the technology for the products that are worth one,
/// and takes the registers and the adders around them in. LUTs compute the other
/// products.
#[derive(Clone)]
pub(super) struct MapMultipliers {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for MapMultipliers {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-multipliers";
    const SUMMARY: &'static str =
        "Map multiplications to the generic multiplier cell of the technology";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        let technology = setup.technology()?;
        match technology.multiplier {
            Some(_) => Ok(Self {
                costs: setup.costs(),
                technology,
            }),
            None => Err(SetupError::NoMultiplier),
        }
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let library = self.technology.multiplier.as_ref();
        let library = library.expect("the setup checks that there is a multiplier");
        let costs = &*self.costs;
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            let mut body = module.operation().body();
            if !body.any(|operation| OpKind::read(operation) == Some(OpKind::Mul)) {
                continue;
            }
            rewrite_greedily(module, &[&SplitProduct { costs }])?;
            rewrite_module(module, |rewriter| {
                map_module(module, library, costs, &mut declarations, rewriter);
            });
        }
        Ok(())
    }
}

fn map_module<'m>(
    module: HwModule<'m>,
    library: &MultiplierBlock,
    costs: &dyn TargetCosts,
    declarations: &mut Declarations<'m>,
    rewriter: &mut Rewriter<'m>,
) {
    let api = rewriter.api();
    let mut nets = Nets::default();
    let muxes = Muxes::of(module);
    let finder = RegisterFinder {
        api,
        muxes: &muxes,
        registers: &library.registers,
        held: HashSet::new(),
        taken: HashSet::new(),
    };
    let body: Vec<_> = module.operation().body().collect();
    let mut packer = Packer::new(library, costs, finder, Slack::of(costs, module));
    for operation in &body {
        if OpKind::read(*operation) == Some(OpKind::Mul) {
            packer.multiply(rewriter, *operation);
        }
    }
    for operation in &body {
        if let Some(OpKind::Add | OpKind::Sub) = OpKind::read(*operation) {
            packer.add(rewriter, *operation);
        }
    }
    packer.register_outputs();
    packer.route();
    packer.take_inputs(rewriter, &mut nets);

    let sources = packer.sources();
    let Packer {
        finder,
        blocks,
        words,
        joined,
        logic,
        ..
    } = packer;
    let mut cells = CellBuilder::new(library, &blocks);
    cells.build(rewriter, &mut nets, declarations);
    let inside = finder.held.iter().map(|bit| (*bit, Bit::Constant(false)));
    let mut outputs: Outputs<'m> = inside.collect();
    let sources = sources.into_iter();
    outputs.extend(sources.map(|(bit, source)| (bit, cells.bit(source))));
    let mut replaced = register_words(module, rewriter, &mut nets, &muxes, &outputs);
    replaced.extend(logic);
    for word in &words {
        rewriter.insert_before(word.operation, word.operation);
        let result = Bit::all(api, word.operation.results()[0]);
        let result: Vec<_> = result
            .map(|bit| outputs.get(&bit).copied().unwrap_or(Bit::Constant(false)))
            .collect();
        replaced.push((word.operation, nets.word(rewriter, &result)));
    }
    for product in &joined {
        let sum = add_parts(rewriter, &mut nets, costs, &cells, &blocks, product);
        replaced.push((product.operation, sum));
    }
    for (operation, value) in replaced {
        unsafe { rewriter.replace(operation, value) };
    }
}

/// Adds up the chains and the narrow tiles of a product in LUTs.
fn add_parts<'m>(
    rewriter: &mut Rewriter<'m>,
    nets: &mut Nets<'m>,
    costs: &dyn TargetCosts,
    cells: &CellBuilder<'_, 'm>,
    blocks: &[block::Block<'m>],
    product: &Joined<'m>,
) -> Value<'m> {
    let operation: Operation<'m> = product.operation;
    rewriter.insert_before(operation, operation);
    let width = operation.results()[0].width(rewriter.api());
    let mut parts = Vec::new();
    for chain in &product.chains {
        let word = word::Word {
            operation,
            low: vec![Bit::Constant(false); chain[0].weight as usize],
            chain: chain.clone(),
            shown: Vec::new(),
        };
        let bits: Vec<_> = (0..width)
            .map(|index| cells.bit(word.source(blocks, index)))
            .collect();
        parts.push(nets.word(rewriter, &bits));
    }
    for tile in &product.in_luts {
        let kept = width - product.shift - tile.weight;
        let [a, b] = [&tile.a, &tile.b].map(|term| nets.word(rewriter, &term.extended(kept)));
        let whole = rewriter.mul(&[a, b]);
        let source = whole.defining_operation(rewriter.api());
        let source = source.expect("a product has an op");
        let part = match Multiplication::read(source) {
            Some(part) => part.product.build_in_luts(rewriter, costs, part.operands),
            None => rewriter.constant(kept, &0_u8.into()),
        };
        unsafe { rewriter.erase(source) };
        parts.push(rewriter.shift_left(part, product.shift + tile.weight, width, false));
    }
    match parts[..] {
        [part] => part,
        _ => rewriter.add(&parts),
    }
}
