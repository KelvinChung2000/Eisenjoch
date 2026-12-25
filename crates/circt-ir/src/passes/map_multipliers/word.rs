use super::block::{Block, Source};
use crate::operation::Operation;
use crate::target::Extent;
use crate::wiring::Bit;

const ZERO: Bit<'static> = Bit::Constant(false);

/// A block, and the position of its lowest bit in a word.
#[derive(Clone, Copy, Debug)]
pub(super) struct Link {
    pub(super) block: usize,
    pub(super) weight: u32,
}

/// The result of an op, which a chain of blocks computes.
pub(super) struct Word<'m> {
    pub(super) operation: Operation<'m>,
    /// The bits below the first block.
    pub(super) low: Vec<Bit<'m>>,
    pub(super) chain: Vec<Link>,
    /// The bits of the design that show each bit now. They are the outputs of the
    /// registers that the chain holds, and nothing for a word that a sum took in.
    pub(super) shown: Vec<Vec<Bit<'m>>>,
}

impl<'m> Word<'m> {
    pub(super) fn first(&self) -> Link {
        self.chain[0]
    }

    pub(super) fn last(&self) -> Link {
        self.chain[self.chain.len() - 1]
    }

    pub(super) fn source(&self, blocks: &[Block<'m>], index: u32) -> Source<'m> {
        let mut links = self.chain.iter().rev();
        match links.find(|link| link.weight <= index) {
            Some(Link { block, weight }) => blocks[*block].source(*block, index - weight),
            None => Source::Bit(self.low[index as usize]),
        }
    }

    /// Whether `bit` is the bit `index` of the integer that the word holds.
    pub(super) fn shows(&self, blocks: &[Block<'m>], index: usize, bit: Bit<'m>) -> bool {
        let is_at = |index: usize| {
            let known = self.shown.get(index);
            known.is_some_and(|known| known.contains(&bit))
        };
        let Link { block, weight } = self.last();
        let Extent { width, signed } = blocks[block].output;
        let top = (width + weight) as usize;
        let mut above = top - usize::from(signed)..self.shown.len();
        is_at(index) || (index >= top && (above.any(is_at) || (!signed && bit == ZERO)))
    }
}
