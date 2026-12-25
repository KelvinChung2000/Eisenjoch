use super::super::match_cells::term::{holds, Term};
use super::multiplier::Multiplier;
use crate::target::{Extent, Picoseconds, TargetCosts};

/// A part of a product, times 2 to the power of `weight`.
#[derive(Clone, Debug)]
pub(super) struct Tile<'m> {
    pub(super) operands: [Term<'m>; 2],
    pub(super) weight: u32,
    /// The part of the wider operand that it multiplies.
    row: usize,
    /// Whether a cell computes it. LUTs take a tile below the smallest widths.
    pub(super) uses_cell: bool,
}

impl Tile<'_> {
    pub(super) fn extent(&self) -> Extent {
        let [a, b] = (self.operands.each_ref()).map(|term| term.clone().trimmed().extent());
        a.times(b)
    }
}

/// Splits a product of `width` bits into partial products that cells compute. Returns
/// `None` for one that is not worth a cell.
pub(super) fn split<'m>(
    cell: &Multiplier<'_>,
    operands: [Term<'m>; 2],
    width: u32,
) -> Option<Vec<Tile<'m>>> {
    let minimum = cell.minimum;
    let is_worth = |narrow: u32, width: u32| narrow >= minimum.operand && width >= minimum.result;
    let is_full = |term: &Term<'_>| term.width() >= width;
    let is_signed = operands.iter().any(|term| term.signed && !is_full(term));
    let operands = operands.map(|term| Term {
        signed: term.signed || (is_signed && is_full(&term)),
        ..term
    });
    let signs = operands.each_ref().map(|term| term.signed);
    let padding = match is_signed {
        true => cell.widths.padding(signs),
        false => [0; 2],
    };
    let [left, right] = [0, 1].map(|at| operands[at].width() + padding[at]);
    if !is_worth(left.min(right), width) {
        return None;
    }
    let [left_term, right_term] = operands;
    let (wide, narrow) = match left < right {
        true => (right_term, left_term),
        false => (left_term, right_term),
    };
    let ports = cell.widths.widest([true; 2]);
    let is_swapped = ports[0] < ports[1];
    let place = |[wide, narrow]: [Term<'m>; 2]| match is_swapped {
        true => [narrow, wide],
        false => [wide, narrow],
    };
    let signs = [wide.signed, narrow.signed];
    let columns = parts(cell, narrow, usize::from(!is_swapped), signs[0])?;
    let rows = parts(cell, wide, usize::from(is_swapped), signs[1])?;
    let mut tiles = Vec::new();
    for (row, (wide, high)) in rows.into_iter().enumerate() {
        for (narrow, low) in &columns {
            let weight = high + low;
            if weight >= width || wide.is_zero() || narrow.is_zero() {
                continue;
            }
            let operands = place([wide.clone(), narrow.clone()]);
            let padding = cell
                .widths
                .padding(operands.each_ref().map(|term| term.signed));
            let [a, b] = [0, 1].map(|at| operands[at].width() + padding[at]);
            tiles.push(Tile {
                uses_cell: is_worth(a.min(b), width.min(a + b)),
                operands,
                weight,
                row,
            });
        }
    }
    Some(tiles)
}

/// The parts of the operand for `port` with their lowest bits. All but the top one are
/// unsigned. Their distance is one that the wires between the cells can shift by.
fn parts<'m>(
    cell: &Multiplier<'_>,
    term: Term<'m>,
    port: usize,
    other_is_signed: bool,
) -> Option<Vec<(Term<'m>, u32)>> {
    let widest = |signed: bool| {
        let widths = [false, other_is_signed].map(|other| match port {
            0 => cell.widths.widest([signed, other])[0],
            _ => cell.widths.widest([other, signed])[1],
        });
        widths[0].min(widths[1])
    };
    let (top, lower) = (widest(term.signed), widest(false));
    let shifts = cell.shifts.iter().copied();
    let step = shifts.filter(|shift| (1..=lower).contains(shift)).max();
    let step = step.unwrap_or(lower);
    if top == 0 || step == 0 {
        return None;
    }
    let count = term.width().saturating_sub(top).div_ceil(step);
    let lower = (0..count).map(|index| {
        let low = index * step;
        let bits = term.bits[low as usize..(low + step) as usize].to_vec();
        let signed = false;
        (Term { bits, signed }, low)
    });
    let low = count * step;
    let top = Term {
        bits: term.bits[low as usize..].to_vec(),
        signed: term.signed,
    };
    Some(lower.chain([(top, low)]).collect())
}

/// The tiles that cells sum up one after the other. LUTs add the chains.
pub(super) type Chains = Vec<Vec<usize>>;

/// The faster one of a single chain and a chain for each part of the wider operand.
pub(super) fn chains(
    cell: &Multiplier<'_>,
    costs: &dyn TargetCosts,
    tiles: &[Tile<'_>],
    width: u32,
) -> Chains {
    let in_cells = (0..tiles.len()).filter(|tile| tiles[*tile].uses_cell);
    let mut in_cells: Vec<_> = in_cells.collect();
    let Some(adder) = &cell.adder else {
        return in_cells.into_iter().map(|tile| vec![tile]).collect();
    };
    let limit = cell.chain_length.unwrap_or(usize::MAX);
    let unbroken = |order: &[usize]| unbroken(adder.width, limit, tiles, order);
    let rows = in_cells.chunk_by(|left, right| tiles[*left].row == tiles[*right].row);
    let rows = rows.flat_map(unbroken).collect();
    in_cells.sort_by_key(|tile| tiles[*tile].weight);
    let single = unbroken(&in_cells);
    let in_luts = tiles.iter().filter(|tile| !tile.uses_cell).count();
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

/// Breaks a chain where the sum needs more bits than a cell has, or where the wires
/// between the cells end.
fn unbroken(adder_width: u32, limit: usize, tiles: &[Tile<'_>], order: &[usize]) -> Chains {
    let mut chains: Chains = Vec::new();
    let mut last: Option<(u32, Extent)> = None;
    for tile in order {
        let Tile { weight, .. } = tiles[*tile];
        let product = tiles[*tile].extent();
        let sum = last.map(|(low, sum)| {
            let rest = above(sum, weight - low);
            product.including(rest).with_carries(2)
        });
        let fits = sum.filter(|sum| holds(*sum, adder_width, true));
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

/// The extent of an integer without its lowest `low` bits.
pub(super) fn above(extent: Extent, low: u32) -> Extent {
    Extent {
        width: extent.width.saturating_sub(low).max(1),
        ..extent
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::super::multiplier::Widths;
    use super::*;
    use crate::description::Minimum;
    use crate::target::Dsps;
    use crate::wiring::Bit;
    use crate::xc7::Xc7;

    fn variable(extent: Extent) -> Term<'static> {
        Term {
            bits: vec![Bit::Constant(true); extent.width as usize],
            signed: extent.signed,
        }
    }

    fn dsp48e1() -> Multiplier<'static> {
        let widest = |signs: [bool; 2]| [24 + u32::from(signs[0]), 17 + u32::from(signs[1])];
        let signs = [false, true];
        Multiplier {
            minimum: Minimum {
                operand: 2,
                result: 9,
            },
            widths: Widths(signs.map(|left| signs.map(|right| widest([left, right])))),
            shifts: vec![0, 17],
            chain_length: Some(20),
            adder: None,
        }
    }

    #[rstest]
    fn the_split_needs_the_cells_that_the_costs_count(
        #[values([false, false], [true, true], [true, false], [false, true])] signed: [bool; 2],
    ) {
        let cell = dsp48e1();
        for left in 1..=64 {
            for right in 1..=64 {
                for width in 2..=left + right {
                    let extents = [(left, signed[0]), (right, signed[1])];
                    let extents = extents
                        .map(|(width, signed)| Extent { width, signed })
                        .map(|extent| extent.within(width));
                    let tiles = split(&cell, extents.map(variable), width).unwrap_or_default();
                    let cells = tiles.iter().filter(|tile| tile.uses_cell).count() as u64;
                    let costs = Xc7::XC7A100T.multiplier(extents[0], extents[1], width);
                    let counted = costs.map_or(Dsps(0), |cost| cost.dsps);
                    assert_eq!(Dsps(cells), counted, "{extents:?} to {width} bits");
                }
            }
        }
    }
}
