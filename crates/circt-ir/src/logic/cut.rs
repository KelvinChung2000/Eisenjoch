use super::NodeId;
use crate::target::LutLibrary;

const MAX_LEAVES: usize = LutLibrary::MAX_INPUTS;

/// The signals that a LUT at some node reads, in ascending order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cut {
    leaves: [NodeId; MAX_LEAVES],
    size: u8,
    /// Has a bit set for each leaf, so that most comparisons need no look at them.
    signature: u64,
}

impl Cut {
    pub(super) fn of(leaf: NodeId) -> Self {
        Self {
            leaves: [leaf; MAX_LEAVES],
            size: 1,
            signature: 1 << (leaf.index() % 64),
        }
    }

    pub(super) fn size(&self) -> usize {
        self.size.into()
    }

    pub(super) fn leaves(&self) -> &[NodeId] {
        &self.leaves[..self.size.into()]
    }

    /// Returns `None` for more than `max_leaves` leaves.
    pub(super) fn union(&self, other: &Self, max_leaves: usize) -> Option<Self> {
        let signature = self.signature | other.signature;
        if signature.count_ones() as usize > max_leaves {
            return None;
        }
        let (left, right) = (self.leaves(), other.leaves());
        let mut leaves = self.leaves;
        let (mut from_left, mut from_right, mut size) = (0, 0, 0);
        while from_left < left.len() || from_right < right.len() {
            let next = match (left.get(from_left), right.get(from_right)) {
                (Some(one), Some(other)) => *one.min(other),
                (Some(one), None) | (None, Some(one)) => *one,
                (None, None) => unreachable!("the loop has a leaf left"),
            };
            *leaves[..max_leaves].get_mut(size)? = next;
            size += 1;
            from_left += usize::from(left.get(from_left) == Some(&next));
            from_right += usize::from(right.get(from_right) == Some(&next));
        }
        Some(Self {
            leaves,
            size: size as u8,
            signature,
        })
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
