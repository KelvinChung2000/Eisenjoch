//! Search labels keyed by routing node, on pages claimed when first written. A
//! new epoch disowns every page, so a search forgets its labels in constant time.

use zerocopy::FromZeros;

use super::graph::NodeId;

/// Nodes on one page, one bit of `Page::present` each.
const PAGE: usize = u64::BITS as usize * 2;

#[derive(Clone, Copy, Debug, FromZeros)]
#[repr(C)]
struct PageRef {
    epoch: u32,
    page: u32,
}

#[derive(Debug, FromZeros)]
#[repr(C)]
struct Page<V> {
    present: [u64; 2],
    values: [V; PAGE],
}

impl<V> Page<V> {
    #[inline]
    fn has(&self, slot: usize) -> bool {
        self.present[slot / 64] >> (slot % 64) & 1 != 0
    }
}

/// A map from [`NodeId`] to `V` with constant-time lookup and clearing. Its
/// resident memory follows the most pages written between two resets.
#[derive(Debug)]
pub struct NodeMap<V> {
    epoch: u32,
    nodes: usize,
    directory: Box<[PageRef]>,
    /// The pages claimed since the reset, then those left from longer searches.
    pages: Vec<Page<V>>,
    claimed: usize,
}

impl<V> Default for NodeMap<V> {
    fn default() -> Self {
        Self {
            epoch: 0,
            nodes: 0,
            directory: Box::default(),
            pages: Vec::new(),
            claimed: 0,
        }
    }
}

impl<V: Copy + FromZeros> NodeMap<V> {
    /// Forget every value and make room for nodes `0..nodes`. Only the directory
    /// takes memory for every node; pages are kept for the next search.
    pub fn reset(&mut self, nodes: usize) {
        if self.nodes != nodes {
            self.directory = <[PageRef]>::new_box_zeroed_with_elems(nodes.div_ceil(PAGE))
                .expect("the page directory fits in memory");
            self.nodes = nodes;
            self.epoch = 0;
        }
        self.claimed = 0;
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.directory.zero();
            self.epoch = 1;
        }
    }

    #[inline]
    fn page(&self, node: NodeId) -> Option<usize> {
        let entry = self.directory[node.index() / PAGE];
        (entry.epoch == self.epoch).then_some(entry.page as usize)
    }

    #[inline]
    pub fn get(&self, node: NodeId) -> Option<&V> {
        let page = &self.pages[self.page(node)?];
        let slot = node.index() % PAGE;
        page.has(slot).then(|| &page.values[slot])
    }

    #[inline]
    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut V> {
        let page = self.page(node)?;
        let page = &mut self.pages[page];
        let slot = node.index() % PAGE;
        page.has(slot).then(|| &mut page.values[slot])
    }

    #[inline]
    pub fn insert(&mut self, node: NodeId, value: V) {
        let page = match self.page(node) {
            Some(page) => page,
            None => self.claim(node),
        };
        let page = &mut self.pages[page];
        let slot = node.index() % PAGE;
        page.present[slot / 64] |= 1 << (slot % 64);
        page.values[slot] = value;
    }

    #[cold]
    fn claim(&mut self, node: NodeId) -> usize {
        let page = self.claimed;
        self.claimed += 1;
        match self.pages.get_mut(page) {
            Some(page) => page.present = [0; 2],
            None => self.pages.push(Page::new_zeroed()),
        }
        self.directory[node.index() / PAGE] = PageRef {
            epoch: self.epoch,
            page: u32::try_from(page).expect("a page index fits in u32"),
        };
        page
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

    #[test]
    fn a_reused_page_holds_only_what_the_new_epoch_wrote() {
        let node = |page: usize, slot: usize| NodeId::from_raw((page * PAGE + slot) as u32);
        let mut map: NodeMap<usize> = NodeMap::default();
        for page in 0..4 {
            map.reset(4 * PAGE);
            for slot in [page, 64 + page] {
                map.insert(node(page, slot), slot);
            }
            let held = (0..4)
                .flat_map(|page| (0..PAGE).map(move |slot| (page, slot)))
                .filter(|&(page, slot)| map.get(node(page, slot)).is_some());
            assert!(held.eq([(page, page), (page, 64 + page)]));
            assert_eq!(map.pages.len(), 1);
        }
    }
}
