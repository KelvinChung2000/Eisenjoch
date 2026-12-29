use std::ops::Add;

use super::super::match_cells::term::{holds, Term};
use crate::product::{Factor, Product};
use crate::target::{
    Blocks, Cost, Delay, Dsp, DspAdder, DspId, Extent, Multiplier, Sites, TargetCosts,
};
use crate::wiring::Bit;

/// The smallest widths of a product that is worth a cell.
const LEAST_OPERAND: u32 = 2;
const LEAST_RESULT: u32 = 9;

/// A part of a product, times 2 to the power of `weight`.
#[derive(Clone, Debug)]
pub(super) struct Tile<'m> {
    pub(super) operands: [Term<'m>; 2],
    pub(super) weight: u32,
    /// The part of the wider operand that it multiplies.
    row: usize,
    /// The cell that computes it. LUTs take a tile below the smallest widths.
    pub(super) cell: Option<DspId>,
}

impl Tile<'_> {
    pub(super) fn extent(&self) -> Extent {
        let [a, b] = self.extents();
        a.times(b)
    }

    fn extents(&self) -> [Extent; 2] {
        (self.operands.each_ref()).map(|term| term.clone().trimmed().extent())
    }
}

/// Finds the cells with the least area for a product of `width` bits. Returns `None` for
/// one that is not worth a cell.
pub(super) fn cover<'m>(
    costs: &dyn TargetCosts,
    operands: &[Term<'m>; 2],
    width: u32,
) -> Option<Vec<Tile<'m>>> {
    let all: Vec<_> = (0..costs.dsps().len()).map(DspId).collect();
    least(&all, costs, operands, width).map(|(tiles, _)| tiles)
}

/// The best cover with the cells in `usable`, and its area. Each of them can set the grid
/// of the tiles, and a tile that it computes can go to smaller cells.
fn least<'m>(
    usable: &[DspId],
    costs: &dyn TargetCosts,
    operands: &[Term<'m>; 2],
    width: u32,
) -> Option<(Vec<Tile<'m>>, f64)> {
    let covers = usable.iter().flat_map(|id| {
        let grid = split(&costs.dsps()[id.0], *id, operands.clone(), width).unwrap_or_default();
        let others = usable.iter().copied().filter(|other| other != id);
        let others: Vec<_> = others.collect();
        let smaller = (!others.is_empty()).then(|| refined(&others, costs, &grid, width));
        [Some(grid), smaller].into_iter().flatten()
    });
    let covers = covers.filter(|tiles| tiles.iter().any(|tile| tile.cell.is_some()));
    let ranked = covers.map(|tiles| {
        let count = tiles.iter().filter(|tile| tile.cell.is_some()).count();
        let area = area(costs, &tiles, width);
        (tiles, area, count)
    });
    let best = ranked.min_by(|(_, left, few), (_, right, many)| {
        left.total_cmp(right).then_with(|| few.cmp(many))
    });
    best.map(|(tiles, area, _)| (tiles, area))
}

/// The tiles of a grid, where cells among `others` take those that they compute in less
/// area.
fn refined<'m>(
    others: &[DspId],
    costs: &dyn TargetCosts,
    grid: &[Tile<'m>],
    width: u32,
) -> Vec<Tile<'m>> {
    let mut rows = grid.iter().map(|tile| tile.row + 1).max().unwrap_or(0);
    let tiles = grid.iter().flat_map(|tile| {
        let limit = tile.cell.map(|cell| cell_area(costs, cell));
        let kept = tile.extent().width.min(width - tile.weight);
        let better = least(others, costs, &tile.operands, kept);
        let better = better.filter(|(_, area)| limit.is_none_or(|limit| *area < limit));
        let Some((parts, _)) = better else {
            return vec![tile.clone()];
        };
        let first = rows;
        rows += parts.iter().map(|part| part.row + 1).max().unwrap_or(0);
        let parts = parts.into_iter().map(|part| Tile {
            weight: tile.weight + part.weight,
            row: first + part.row,
            ..part
        });
        parts.collect()
    });
    tiles.collect()
}

fn cell_area(costs: &dyn TargetCosts, cell: DspId) -> f64 {
    costs.dsps()[cell.0].footprint.sites(costs.capacity())
}

/// The area of the cells and of the LUTs.
fn area(costs: &dyn TargetCosts, tiles: &[Tile<'_>], width: u32) -> f64 {
    let cells = tiles.iter().filter_map(|tile| tile.cell);
    let cells: f64 = cells.map(|cell| cell_area(costs, cell)).sum();
    cells + lut_sites(costs, tiles, &chains(costs, tiles, width), width).0 as f64
}

/// The widths of the adders for the last sum, the widest one first. A term passes on the
/// bits of the others below its weight.
fn adder_widths(tiles: &[Tile<'_>], chains: &Chains, width: u32) -> Vec<u32> {
    let in_luts = tiles.iter().filter(|tile| tile.cell.is_none());
    let lowest = |chain: &Vec<usize>| chain.iter().map(|tile| tiles[*tile].weight).min();
    let mut weights: Vec<_> = chains.iter().filter_map(lowest).collect();
    weights.extend(in_luts.map(|tile| tile.weight));
    weights.sort_unstable();
    let above_lowest = weights.into_iter().skip(1);
    above_lowest.map(|weight| width - weight).collect()
}

/// The LUTs for the narrow tiles and for the last sum.
fn lut_sites(costs: &dyn TargetCosts, tiles: &[Tile<'_>], chains: &Chains, width: u32) -> Sites {
    let in_luts = tiles.iter().filter(|tile| tile.cell.is_none());
    let adders = adder_widths(tiles, chains, width).into_iter();
    let adders = adders.map(|width| costs.adder(width).sites);
    let products = in_luts.map(|tile| {
        let [left, right] = tile.extents();
        let right = Factor::Variable(right);
        let product = Product::new(left, right, width - tile.weight);
        product.in_luts(costs).sites
    });
    products.chain(adders).sum()
}

/// What the cells and the LUTs for a product of `width` bits cost. Returns `None` for one
/// that is not worth a cell.
pub(crate) fn multiplier(
    costs: &dyn TargetCosts,
    operands: [Extent; 2],
    width: u32,
) -> Option<Multiplier> {
    let operands = operands.map(any_integer);
    let tiles = cover(costs, &operands, width)?;
    let chains = chains(costs, &tiles, width);
    let blocks = tiles.iter().filter_map(|tile| tile.cell);
    let blocks = blocks.map(|cell| costs.dsps()[cell.0].footprint.blocks);
    Some(Multiplier {
        cost: Cost {
            sites: lut_sites(costs, &tiles, &chains, width),
            blocks: blocks.fold(Blocks::NONE, Blocks::add),
            delay: delay(costs, &tiles, &chains, width),
        },
        only_cell: match tiles.as_slice() {
            [tile] => tile.cell,
            _ => None,
        },
    })
}

/// An integer that needs all bits of its extent, and of which no part is zero.
fn any_integer(extent: Extent) -> Term<'static> {
    let bits = (0..extent.width).map(|index| !extent.signed || index + 2 != extent.width);
    Term {
        bits: bits.map(Bit::Constant).collect(),
        signed: extent.signed,
    }
}

/// The delay of the chains and of the LUTs that add them up. The first cell of a chain
/// gives the lowest bits, and the last one the highest bits. All bits of a cell settle
/// together, so the carry of the first adder starts behind the slowest chain.
fn delay(costs: &dyn TargetCosts, tiles: &[Tile<'_>], chains: &Chains, width: u32) -> Delay {
    let chains_alone = chains.iter().map(|chain| {
        let cell = tiles[chain[0]].cell;
        let cell = cell.expect("a chain has only tiles in cells");
        let delays = &costs.dsps()[cell.0].delays;
        Delay {
            lowest_bit: delays.multiply,
            carry: delays.cascade * (chain.len() as u64 - 1),
        }
    });
    let slowest = chains_alone.fold(Delay::default(), Delay::beside);
    let adders = adder_widths(tiles, chains, width);
    let Some(widest) = adders.first() else {
        return slowest;
    };
    let levels = (adders.len() + 1).next_power_of_two().trailing_zeros();
    let adder = costs.adder(*widest).delay;
    Delay {
        carry: slowest.carry + adder.lowest_bit * u64::from(levels) + adder.carry,
        ..slowest
    }
}

/// Splits a product of `width` bits into partial products for one kind of cell. Returns
/// `None` for one that is not worth a cell.
fn split<'m>(cell: &Dsp, id: DspId, operands: [Term<'m>; 2], width: u32) -> Option<Vec<Tile<'m>>> {
    let is_worth = |narrow: u32, width: u32| narrow >= LEAST_OPERAND && width >= LEAST_RESULT;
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
    let columns = parts(cell, &narrow, usize::from(!is_swapped), signs[0])?;
    let rows = parts(cell, &wide, usize::from(is_swapped), signs[1])?;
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
                cell: is_worth(a.min(b), width.min(a + b)).then_some(id),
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
    cell: &Dsp,
    term: &Term<'m>,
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

pub(super) fn chains(costs: &dyn TargetCosts, tiles: &[Tile<'_>], width: u32) -> Chains {
    let ids = (0..costs.dsps().len()).map(DspId);
    ids.flat_map(|id| chains_of(id, costs, tiles, width))
        .collect()
}

/// The faster one of a single chain and a chain for each part of the wider operand, for
/// the tiles of one kind of cell.
fn chains_of(id: DspId, costs: &dyn TargetCosts, tiles: &[Tile<'_>], width: u32) -> Chains {
    let in_cells = (0..tiles.len()).filter(|tile| tiles[*tile].cell == Some(id));
    let mut in_cells: Vec<_> = in_cells.collect();
    let cell = &costs.dsps()[id.0];
    let Some(DspAdder {
        width: adder_width, ..
    }) = cell.adder
    else {
        return in_cells.into_iter().map(|tile| vec![tile]).collect();
    };
    let limit = costs
        .device()
        .chain_length(&cell.cell)
        .unwrap_or(usize::MAX);
    let unbroken = |order: &[usize]| unbroken(adder_width, limit, tiles, order);
    let rows = in_cells.chunk_by(|left, right| tiles[*left].row == tiles[*right].row);
    let rows = rows.flat_map(unbroken).collect();
    in_cells.sort_by_key(|tile| tiles[*tile].weight);
    let single = unbroken(&in_cells);
    let total = |chains: &Chains| delay(costs, tiles, chains, width).total();
    match total(&rows) < total(&single) {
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

    use super::*;
    use crate::target::{DspDelays, Footprint, Widths};

    const WIDE_PORT: u32 = 25;
    const NARROW_PORT: u32 = 18;

    fn dsp48e1() -> Dsp {
        let signs = [false, true];
        let widest = |signs: [bool; 2]| {
            [
                WIDE_PORT - u32::from(!signs[0]),
                NARROW_PORT - u32::from(!signs[1]),
            ]
        };
        Dsp {
            cell: "$mul_add".into(),
            shape: 0,
            footprint: Footprint::default(),
            widths: Widths(signs.map(|left| signs.map(|right| widest([left, right])))),
            shifts: vec![0, 17],
            adder: None,
            delays: DspDelays::default(),
        }
    }

    /// The DSP48E1 blocks that the `mul2dsp` rules of Yosys make for a multiplier.
    fn mul2dsp([left, right]: [Extent; 2], width: u32) -> usize {
        let is_signed = |extent: Extent| extent.signed || extent.width >= width;
        let signed = [left, right]
            .iter()
            .any(|extent| extent.signed && extent.width < width);
        let operand =
            |extent: Extent| extent.width.min(width) + u32::from(signed && !is_signed(extent));
        let (left, right) = (operand(left), operand(right));
        if left.min(right) < LEAST_OPERAND || width < LEAST_RESULT {
            return 0;
        }
        let sign_bit = u32::from(!signed);
        blocks(
            left.max(right) + sign_bit,
            left.min(right) + sign_bit,
            width,
            width,
        )
    }

    /// Counts the blocks of a signed multiplier whose product has `width` bits, of
    /// which the low `used` ones have a use.
    fn blocks(wide: u32, narrow: u32, width: u32, used: u32) -> usize {
        if used == 0 || wide.min(narrow) < LEAST_OPERAND || width < LEAST_RESULT {
            return 0;
        }
        let (split, other, limit) = if wide > WIDE_PORT {
            (wide, narrow, WIDE_PORT)
        } else if narrow > NARROW_PORT {
            (narrow, wide, NARROW_PORT)
        } else {
            return 1;
        };
        let step = NARROW_PORT - 1;
        let block = |part: u32, width: u32, index: u32| {
            let used = used.saturating_sub(index * step);
            match limit {
                WIDE_PORT => blocks(part, other, width, used),
                _ => blocks(other, part, width, used),
            }
        };
        let count = (split - limit).div_ceil(step);
        let last = split - count * step;
        let full: usize = (0..count)
            .map(|index| block(NARROW_PORT, width.min(other + NARROW_PORT), index))
            .sum();
        full + block(last, other + last, count)
    }

    #[rstest]
    fn the_split_needs_as_many_cells_as_mul2dsp(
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
                    let tiles = split(&cell, DspId(0), extents.map(any_integer), width);
                    let tiles = tiles.unwrap_or_default();
                    let cells = tiles.iter().filter(|tile| tile.cell.is_some()).count();
                    let expected = mul2dsp(extents, width);
                    assert_eq!(cells, expected, "{extents:?} to {width} bits");
                }
            }
        }
    }
}
