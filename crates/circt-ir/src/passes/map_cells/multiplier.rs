use super::super::match_cells::Design;
use super::super::match_cells::{Load, Matcher, Pattern};
use crate::description::operator::Operator;
use crate::description::{Minimum, Node, NodeId, RegisterNode};
use crate::wiring::Bit;

/// What the laws of products and sums need to know about a cell that multiplies.
pub(super) struct Multiplier<'d> {
    pub(super) area: f64,
    pub(super) minimum: Minimum,
    pub(super) widths: Widths,
    /// The shifts to the right on the way from one cell to the next.
    pub(super) shifts: Vec<u32>,
    /// The longest chain that wires connect, if there are any.
    pub(super) chain_length: Option<usize>,
    pub(super) adder: Option<Adder<'d>>,
}

/// The widest operands that a cell multiplies, by the signs of both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Widths(pub(super) [[[u32; 2]; 2]; 2]);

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

impl Widths {
    fn of(pattern: &Pattern<'_>, design: &Design<'_>) -> Self {
        let limit = pattern.datapath.width(pattern.start().node);
        let widest = |signs: [bool; 2], port: usize| {
            let accepts = |width: &u32| {
                let operand = |at| match at == port {
                    true => sample(*width, signs[at], limit),
                    false => sample(1, signs[at], limit),
                };
                Matcher::accepts(pattern, design, &[operand(0), operand(1)])
            };
            (1..=limit).take_while(accepts).last().unwrap_or(0)
        };
        let signs = [false, true];
        Self(signs.map(|left| signs.map(|right| [0, 1].map(|at| widest([left, right], at)))))
    }

    pub(super) fn widest(&self, [left, right]: [bool; 2]) -> [u32; 2] {
        self.0[usize::from(left)][usize::from(right)]
    }

    /// The bits that unsigned operands leave free in the ports of the cell.
    pub(super) fn padding(&self, signs: [bool; 2]) -> [u32; 2] {
        let (most, widest) = (self.widest([true; 2]), self.widest(signs));
        [0, 1].map(|at| most[at].saturating_sub(widest[at]))
    }
}

/// An integer that needs all of its `count` bits, in a word of `width` bits.
fn sample(count: u32, signed: bool, width: u32) -> Vec<Bit<'static>> {
    let bits = (0..width).map(|index| match signed {
        true => index + 1 >= count,
        false => index + 1 == count,
    });
    bits.map(Bit::Constant).collect()
}

impl<'d> Multiplier<'d> {
    pub(super) fn of(pattern: &Pattern<'d>, design: &Design<'_>) -> Self {
        let chain = pattern.description.chain.as_ref();
        let shifts = pattern.chain_input.into_iter();
        let minimum = pattern.description.minimum;
        Self {
            area: pattern.area(),
            minimum: minimum.expect("the pass checks the minimum of each cell"),
            widths: Widths::of(pattern, design),
            shifts: shifts
                .flat_map(|port| pattern.datapath.offsets(port))
                .collect(),
            chain_length: chain.map(|chain| chain.length),
            adder: Adder::of(pattern),
        }
    }
}

impl<'d> Adder<'d> {
    fn of(pattern: &Pattern<'d>) -> Option<Self> {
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
