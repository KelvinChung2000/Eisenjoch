use super::term::{holds, Term};
use crate::target::{Extent, Picoseconds, TargetCosts};
use crate::technology::multiplier::{MultiplierBlock, Operand, Signs};
use crate::wiring::Bit;

/// A part of a product, times 2 to the power of `weight`.
#[derive(Clone, Debug)]
pub(super) struct Tile<'m> {
    /// The operands for the ports `a` and `b`.
    pub(super) a: Term<'m>,
    pub(super) b: Term<'m>,
    pub(super) weight: u32,
    /// The part of the first operand that it multiplies.
    row: usize,
    /// Whether a block computes it. LUTs take a tile below the smallest widths.
    pub(super) uses_block: bool,
}

impl Tile<'_> {
    pub(super) fn extent(&self) -> Extent {
        let [a, b] = [&self.a, &self.b].map(|term| term.clone().trimmed().extent());
        a.times(b)
    }
}

/// Splits a product of `width` bits into tiles as the `mul2dsp` rules of Yosys do.
/// Returns `None` for one that is not worth a block.
pub(super) fn split<'m>(
    block: &MultiplierBlock,
    operands: [Term<'m>; 2],
    width: u32,
) -> Option<Vec<Tile<'m>>> {
    let minimum = block.minimum;
    let is_worth = |narrow: u32, width: u32| narrow >= minimum.operand && width >= minimum.product;
    let is_full = |term: &Term<'_>| term.width() >= width;
    let is_signed = (operands.iter()).any(|term| term.signed && !is_full(term));
    let [left, right] = operands.map(|term| match (block.signs, is_signed) {
        (Signs::Signed | Signs::Alike, true) if is_full(&term) => Term {
            signed: true,
            ..term
        },
        (Signs::Signed | Signs::Alike, true) => term.into_signed(),
        _ => term,
    });
    if !is_worth(left.width().min(right.width()), width) {
        return None;
    }
    let [left, right] = [left, right].map(|term| match block.signs {
        Signs::Signed => term.into_signed(),
        _ => term,
    });
    let (wide, narrow) = match left.width() < right.width() {
        true => (right, left),
        false => (left, right),
    };
    let columns = parts(narrow, block.b, block.signs);
    let mut tiles = Vec::new();
    for (row, (a, high)) in parts(wide, block.a, block.signs).into_iter().enumerate() {
        for (b, low) in &columns {
            let weight = high + low;
            if weight >= width || a.is_zero() || b.is_zero() {
                continue;
            }
            let operand = a.width().min(b.width());
            tiles.push(Tile {
                uses_block: is_worth(operand, width.min(a.width() + b.width())),
                a: a.clone(),
                b: b.clone(),
                weight,
                row,
            });
        }
    }
    Some(tiles)
}

/// The parts of an operand with their lowest bits. All but the top one are unsigned, so
/// a block that reads them as signed needs a zero above them.
fn parts<'m>(term: Term<'m>, port: Operand, signs: Signs) -> Vec<(Term<'m>, u32)> {
    if term.width() <= port.width {
        return vec![(term, 0)];
    }
    let needs_sign = term.signed && signs != Signs::Separate;
    let step = port.part - u32::from(needs_sign);
    let count = (term.width() - port.width).div_ceil(step);
    let lower = (0..count).map(|index| {
        let low = index * step;
        let bits: Vec<Bit<'m>> = term.bits[low as usize..(low + step) as usize].to_vec();
        let part = Term {
            bits,
            signed: false,
        };
        let part = match needs_sign {
            true => part.into_signed(),
            false => part,
        };
        (part, low)
    });
    let mut parts: Vec<_> = lower.collect();
    let low = count * step;
    let top = Term {
        bits: term.bits[low as usize..].to_vec(),
        signed: term.signed,
    };
    parts.push((top, low));
    parts
}

/// The tiles that the post-adders sum up one after the other. LUTs add the chains.
pub(super) type Chains = Vec<Vec<usize>>;

/// The faster one of a single chain and a chain for each part of the wider operand.
pub(super) fn chains(
    block: &MultiplierBlock,
    costs: &dyn TargetCosts,
    tiles: &[Tile<'_>],
    width: u32,
) -> Chains {
    let in_blocks = (0..tiles.len()).filter(|tile| tiles[*tile].uses_block);
    let mut in_blocks: Vec<_> = in_blocks.collect();
    if block.post_adder.is_none() {
        return in_blocks.into_iter().map(|tile| vec![tile]).collect();
    }
    let rows = in_blocks.chunk_by(|left, right| tiles[*left].row == tiles[*right].row);
    let rows = rows.flat_map(|row| unbroken(block, tiles, row)).collect();
    in_blocks.sort_by_key(|tile| tiles[*tile].weight);
    let single = unbroken(block, tiles, &in_blocks);
    let in_luts = tiles.iter().filter(|tile| !tile.uses_block).count();
    let delay = |chains: &Chains| -> Picoseconds {
        let delays = costs.delays();
        let longest = chains.iter().map(Vec::len).max().unwrap_or(1) as u64;
        let levels = (chains.len() + in_luts)
            .next_power_of_two()
            .trailing_zeros();
        delays.multiply
            + delays.cascade * (longest - 1)
            + costs.adder(width).delay.total() * levels.into()
    };
    match delay(&rows) < delay(&single) {
        true => rows,
        false => single,
    }
}

/// Breaks a chain where the sum needs more bits than a block has, or where the cascade
/// of the technology ends.
fn unbroken(block: &MultiplierBlock, tiles: &[Tile<'_>], order: &[usize]) -> Chains {
    let limit = (block.cascade.as_ref()).map_or(usize::MAX, |cascade| cascade.length);
    let mut chains: Chains = Vec::new();
    let mut last: Option<(u32, Extent)> = None;
    for tile in order {
        let Tile { weight, .. } = tiles[*tile];
        let product = tiles[*tile].extent();
        let sum = last.map(|(low, sum)| {
            let rest = Extent {
                width: sum.width.saturating_sub(weight - low).max(1),
                ..sum
            };
            product.including(rest).with_carries(2)
        });
        let fits = sum.filter(|sum| holds(*sum, block.output_width(), true));
        match (chains.last_mut(), fits) {
            (Some(chain), Some(sum)) if chain.len() < limit => {
                chain.push(*tile);
                last = Some((weight, sum));
            }
            _ => {
                chains.push(vec![*tile]);
                last = Some((weight, product));
            }
        }
    }
    chains
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rstest::rstest;

    use super::*;
    use crate::target::Dsps;
    use crate::technology::Technology;
    use crate::xc7::Xc7;

    fn variable(extent: Extent) -> Term<'static> {
        Term {
            bits: vec![Bit::Constant(true); extent.width as usize],
            signed: extent.signed,
        }
    }

    #[rstest]
    fn the_split_needs_the_blocks_that_the_costs_count(
        #[values([false, false], [true, true], [true, false], [false, true])] signed: [bool; 2],
    ) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let technology = Technology::load(&root.join("technologies/xc7")).unwrap();
        let block = technology.multiplier.unwrap();
        for left in 1..=64 {
            for right in 1..=64 {
                for width in 2..=left + right {
                    let extents = [(left, signed[0]), (right, signed[1])];
                    let extents = extents
                        .map(|(width, signed)| Extent { width, signed })
                        .map(|extent| extent.within(width));
                    let tiles = split(&block, extents.map(variable), width).unwrap_or_default();
                    let blocks = tiles.iter().filter(|tile| tile.uses_block).count() as u64;
                    let costs = Xc7::XC7A100T.multiplier(extents[0], extents[1], width);
                    let counted = costs.map_or(Dsps(0), |cost| cost.dsps);
                    assert_eq!(Dsps(blocks), counted, "{extents:?} to {width} bits");
                }
            }
        }
    }
}
