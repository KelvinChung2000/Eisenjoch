use super::NodeId;
use crate::target::LutLibrary;

const MAX_LEAVES: usize = LutLibrary::MAX_INPUTS;
/// Comes after every node.
const NONE: NodeId = NodeId(u32::MAX);

/// The signals that a LUT at some node reads, in ascending order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cut {
    /// Ends with [`NONE`] in each place without a leaf.
    leaves: [NodeId; MAX_LEAVES],
    size: u8,
    /// Has a bit set for each leaf, so that most comparisons need no look at them.
    signature: u64,
}

impl Cut {
    pub(super) fn of(leaf: NodeId) -> Self {
        let mut leaves = [NONE; MAX_LEAVES];
        leaves[0] = leaf;
        Self {
            leaves,
            size: 1,
            signature: 1 << (leaf.index() % 64),
        }
    }

    /// The cut with these leaves, which are in ascending order.
    pub(super) fn with_leaves(nodes: &[NodeId]) -> Self {
        let mut leaves = [NONE; MAX_LEAVES];
        leaves[..nodes.len()].copy_from_slice(nodes);
        let signatures = nodes.iter().map(|leaf| 1 << (leaf.index() % 64));
        Self {
            leaves,
            size: nodes.len() as u8,
            signature: signatures.fold(0, |all, one: u64| all | one),
        }
    }

    pub(super) fn size(&self) -> usize {
        self.size.into()
    }

    pub(super) fn leaves(&self) -> &[NodeId] {
        &self.leaves[..self.size.into()]
    }

    /// The cut without the leaf at one place.
    pub(super) fn without(&self, place: usize) -> Self {
        let mut leaves = self.leaves;
        leaves.copy_within(place + 1.., place);
        Self::with_leaves(&leaves[..self.size() - 1])
    }

    fn short_signature(&self) -> u32 {
        (self.signature | self.signature >> 32) as u32
    }

    /// Returns `None` for more than `max_leaves` leaves.
    #[inline]
    pub(super) fn union(&self, other: &Self, max_leaves: usize) -> Option<Self> {
        let signature = self.signature | other.signature;
        if signature.count_ones() as usize > max_leaves {
            return None;
        }
        self.merged(other, signature, max_leaves)
    }

    fn merged(&self, other: &Self, signature: u64, max_leaves: usize) -> Option<Self> {
        let leaf = |cut: &Self, place: usize| cut.leaves.get(place).copied().unwrap_or(NONE);
        let mut leaves = [NONE; MAX_LEAVES];
        let (mut from_left, mut from_right) = (0, 0);
        for size in 0..=max_leaves {
            let one = leaf(self, from_left);
            let other = leaf(other, from_right);
            let next = one.min(other);
            if next == NONE {
                return Some(Self {
                    leaves,
                    size: size as u8,
                    signature,
                });
            }
            *leaves[..max_leaves].get_mut(size)? = next;
            from_left += usize::from(one == next);
            from_right += usize::from(other == next);
        }
        None
    }

    pub(super) fn is_within(&self, other: &Self) -> bool {
        self.size <= other.size
            && self.signature & !other.signature == 0
            && self
                .leaves()
                .iter()
                .all(|leaf| other.leaves().contains(leaf))
    }
}

/// Short signatures of the cuts that a node offers. They rule out most partners of a cut
/// at once.
pub(super) struct Signatures {
    signatures: [u32; Self::MAX_CUTS],
    count: usize,
}

impl Signatures {
    const MAX_CUTS: usize = 32;

    pub(super) fn of<'c>(cuts: impl ExactSizeIterator<Item = &'c Cut>) -> Self {
        let count = cuts.len();
        let mut signatures = [0; Self::MAX_CUTS];
        for (signature, cut) in signatures[..count].iter_mut().zip(cuts) {
            *signature = cut.short_signature();
        }
        Self { signatures, count }
    }

    /// The places of the cuts whose union with `cut` may have at most `max_leaves` leaves.
    pub(super) fn partners(&self, cut: &Cut, max_leaves: usize) -> Places {
        let signature = cut.short_signature();
        let mut excess = self.signatures;
        for leaves in &mut excess {
            let mut rest = *leaves | signature;
            for removed in 0..MAX_LEAVES {
                rest &= rest.wrapping_sub(u32::from(removed < max_leaves));
            }
            *leaves = rest;
        }
        let excess = excess[..self.count].iter().enumerate();
        Places(excess.fold(0, |places, (place, leaves)| {
            places | u32::from(*leaves == 0) << place
        }))
    }
}

/// A set of places in a list.
pub(super) struct Places(u32);

impl Iterator for Places {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let place = self.0.trailing_zeros();
        self.0 &= self.0.wrapping_sub(1);
        (place < u32::BITS).then_some(place as usize)
    }
}
