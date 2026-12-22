//! Search labels keyed by routing node: one slot per node, stamped with the
//! epoch that wrote it, so a search forgets every label by starting an epoch.

use zerocopy::FromZeros;

use super::graph::NodeId;

#[derive(Clone, Copy, Debug, FromZeros)]
#[repr(C)]
struct Slot<V> {
    epoch: u32,
    value: V,
}

/// A map from [`NodeId`] to `V` with constant-time lookup and clearing.
#[derive(Debug)]
pub struct NodeMap<V> {
    epoch: u32,
    slots: Box<[Slot<V>]>,
}

impl<V> Default for NodeMap<V> {
    fn default() -> Self {
        Self {
            epoch: 0,
            slots: Box::default(),
        }
    }
}

impl<V: Copy + FromZeros> NodeMap<V> {
    /// Forget every value and make room for nodes `0..nodes`. The slots are
    /// allocated zeroed, so a node never written costs no resident memory.
    pub fn reset(&mut self, nodes: usize) {
        if self.slots.len() != nodes {
            self.slots = <[Slot<V>]>::new_box_zeroed_with_elems(nodes)
                .expect("one slot per routing node fits in memory");
            self.epoch = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.slots.zero();
            self.epoch = 1;
        }
    }

    #[inline]
    pub fn get(&self, node: NodeId) -> Option<&V> {
        let slot = &self.slots[node.index()];
        (slot.epoch == self.epoch).then_some(&slot.value)
    }

    #[inline]
    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut V> {
        let slot = &mut self.slots[node.index()];
        (slot.epoch == self.epoch).then_some(&mut slot.value)
    }

    #[inline]
    pub fn insert(&mut self, node: NodeId, value: V) {
        self.slots[node.index()] = Slot {
            epoch: self.epoch,
            value,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_forgets_every_value_even_when_the_epoch_wraps() {
        let node = NodeId::from_raw(1);
        let mut map: NodeMap<u32> = NodeMap::default();
        map.reset(2);
        map.insert(node, 7);
        assert_eq!(map.get(node), Some(&7));
        assert_eq!(map.get(NodeId::from_raw(0)), None);
        map.reset(2);
        assert_eq!(map.get(node), None);
        map.epoch = 1;
        map.insert(node, 9);
        map.epoch = u32::MAX;
        map.reset(2);
        assert_eq!(map.get(node), None);
    }
}
