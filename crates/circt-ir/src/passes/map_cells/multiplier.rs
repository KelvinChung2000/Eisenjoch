use super::super::match_cells::Design;
use super::super::match_cells::{Load, Matcher, Pattern};
use crate::description::operator::Operator;
use crate::description::{Node, NodeId, RegisterNode};
use crate::target::{Dsp, DspAdder, DspDelays, Widths};
use crate::technology::Technology;
use crate::wiring::Bit;

/// The adders behind the multiplier of a cell.
pub(super) struct Adder<'d> {
    pub(super) width: u32,
    /// The number of products in one sum.
    pub(super) products: usize,
    /// Whether the cell gives an addend minus a product.
    pub(super) subtracts_product: bool,
    /// Whether the cell gives a product minus an addend.
    pub(super) subtracts_addend: bool,
    inner: Vec<&'d RegisterNode>,
    outer: Vec<&'d RegisterNode>,
}

fn widths_of(pattern: &Pattern<'_>, design: &Design<'_>) -> Widths {
    let limit = pattern.datapath.width(pattern.start().node);
    let widest = |signs: [bool; 2], port: usize| {
        let widths: Vec<_> = (1..=limit).collect();
        let accepts = |width: &u32| {
            let operand = |at| match at == port {
                true => sample(*width, signs[at], limit),
                false => sample(1, signs[at], limit),
            };
            Matcher::accepts(pattern, design, &[operand(0), operand(1)])
        };
        widths.partition_point(accepts) as u32
    };
    let signs = [false, true];
    Widths(signs.map(|left| signs.map(|right| [0, 1].map(|at| widest([left, right], at)))))
}

/// An integer that needs all of its `count` bits, in a word of `width` bits.
fn sample(count: u32, signed: bool, width: u32) -> Vec<Bit<'static>> {
    let bits = (0..width).map(|index| match signed {
        true => index + 1 >= count,
        false => index + 1 == count,
    });
    bits.map(Bit::Constant).collect()
}

/// The laws of the cell that `pattern` describes, without its delays.
pub(super) fn dsp_of(pattern: &Pattern<'_>, design: &Design<'_>, technology: &Technology) -> Dsp {
    let description = pattern.description;
    let bel = description.shapes[pattern.shape].bel.as_ref();
    let shifts = pattern.chain_input.into_iter();
    let adder = Adder::of(pattern);
    Dsp {
        cell: description.name.clone(),
        shape: pattern.shape,
        kind: technology.block_kind(bel.expect("a cell that multiplies has a BEL")),
        area: pattern.area(),
        minimum: (description.minimum).expect("a cell that multiplies has a minimum"),
        widths: widths_of(pattern, design),
        shifts: shifts
            .flat_map(|port| pattern.datapath.offsets(port))
            .collect(),
        chain_length: description.chain.as_ref().map(|chain| chain.length),
        adder: adder.map(|adder| DspAdder {
            width: adder.width,
            products: adder.products,
            adds_registered_products: !adder.inner.is_empty(),
        }),
        delays: DspDelays::default(),
    }
}

impl<'d> Adder<'d> {
    pub(super) fn of(pattern: &Pattern<'d>) -> Option<Self> {
        let datapath = pattern.datapath;
        let is_product = |id: &NodeId| match datapath.node(*id) {
            Node::Operator { operator, .. } => *operator == Operator::Mul,
            _ => false,
        };
        let mut best: Option<Self> = None;
        let mut subtracts = [false; 2];
        for at in (0..datapath.nodes.len()).map(NodeId) {
            let Node::Operator {
                operator, width, ..
            } = datapath.node(at)
            else {
                continue;
            };
            let Some(way) = pattern.way_to(at) else {
                continue;
            };
            match operator {
                Operator::Sub => subtracts[way.position] = true,
                Operator::Add => {
                    let products = datapath.cone(at).iter().filter(|id| is_product(id)).count();
                    if best.as_ref().is_none_or(|best| best.products < products) {
                        best = Some(Self {
                            width: *width,
                            products,
                            subtracts_product: false,
                            subtracts_addend: false,
                            inner: way.registers,
                            outer: pattern.registers_behind(at),
                        });
                    }
                }
                Operator::Mul | Operator::Mux => {}
            }
        }
        let [subtracts_addend, subtracts_product] = subtracts;
        best.map(|adder| Self {
            subtracts_product,
            subtracts_addend,
            ..adder
        })
    }

    /// Whether registers with these pins, which start and reset to zero, find a place
    /// between the multiplier and the adder, and one more behind the adder.
    pub(super) fn holds<'m>(
        &self,
        pattern: &Pattern<'d>,
        inner: &[&Load<'m>],
        outer: Option<&Load<'m>>,
    ) -> bool {
        let has_places =
            inner.len() <= self.inner.len() && (outer.is_none() || !self.outer.is_empty());
        let inner = self.inner.iter().copied().zip(inner.iter().copied());
        let outer = self.outer.first().copied().zip(outer);
        has_places && Matcher::holds_zeros(pattern, inner.chain(outer))
    }
}
