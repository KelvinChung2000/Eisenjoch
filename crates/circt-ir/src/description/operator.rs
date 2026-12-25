use crate::target::Extent;
use crate::view::OpKind;

/// An operator that cells compute, with the laws that a match uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Operator {
    Add,
    Sub,
    Mul,
    Mux,
}

impl Operator {
    pub(crate) fn of(kind: &OpKind<'_>) -> Option<Self> {
        match kind {
            OpKind::Add => Some(Self::Add),
            OpKind::Sub => Some(Self::Sub),
            OpKind::Mul => Some(Self::Mul),
            OpKind::Mux => Some(Self::Mux),
            _ => None,
        }
    }

    /// How seldom designs have the operator. A match starts at the rarest one of a cell.
    pub(crate) fn rarity(self) -> u32 {
        match self {
            Self::Mul => 3,
            Self::Add | Self::Sub => 2,
            Self::Mux => 1,
        }
    }

    pub(crate) fn is_commutative(self) -> bool {
        matches!(self, Self::Add | Self::Mul)
    }

    /// Whether the low bits of the result depend on the low bits of the operands only.
    pub(crate) fn is_modular(self) -> bool {
        self != Self::Mux
    }

    /// Whether the result is the operand at `position` if the others are zero.
    pub(crate) fn passes(self, position: usize) -> bool {
        match self {
            Self::Add => true,
            Self::Sub => position == 0,
            Self::Mul | Self::Mux => false,
        }
    }

    /// The extent of the exact result.
    pub(crate) fn extent(self, operands: &[Extent]) -> Extent {
        let widest = || {
            let operands = operands.iter().copied();
            operands
                .reduce(Extent::including)
                .expect("every operator has operands")
        };
        match self {
            Self::Add => widest().with_carries(operands.len()),
            Self::Sub => Extent::signed(widest().width + 1),
            Self::Mul => {
                let operands = operands.iter().copied();
                operands
                    .reduce(Extent::times)
                    .expect("every operator has operands")
            }
            Self::Mux => widest(),
        }
    }
}
