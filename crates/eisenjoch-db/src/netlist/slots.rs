//! Named records in reusable slots, shared by the cells and the nets of a design.

use super::indices::SlotId;
use crate::common::IdString;
use rustc_hash::FxHashMap;

pub(super) struct Slots<I, T> {
    by_name: FxHashMap<IdString, I>,
    records: Vec<Option<T>>,
    generations: Vec<u8>,
    free: Vec<u32>,
}

impl<I, T> Default for Slots<I, T> {
    fn default() -> Self {
        Self {
            by_name: FxHashMap::default(),
            records: Vec::new(),
            generations: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<I: SlotId, T> Slots<I, T> {
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.by_name.len()
    }

    /// Panics when the name is taken.
    pub(super) fn insert(&mut self, name: IdString, record: T) -> I {
        assert!(
            !self.by_name.contains_key(&name),
            "{} already exists in design",
            I::KIND
        );
        let slot = self.free.pop().unwrap_or_else(|| {
            self.records.push(None);
            self.generations.push(0);
            self.records.len() as u32 - 1
        });
        self.records[slot as usize] = Some(record);
        let id = I::new(slot, self.generations[slot as usize]);
        self.by_name.insert(name, id);
        id
    }

    pub(super) fn remove(&mut self, name: IdString) {
        if let Some(id) = self.by_name.remove(&name) {
            let slot = id.index();
            self.records[slot] = None;
            self.generations[slot] = self.generations[slot].wrapping_add(1);
            self.free.push(slot as u32);
        }
    }

    /// Panics when the new name is taken.
    pub(super) fn rename(&mut self, id: I, old: IdString, new: IdString) {
        assert!(
            !self.by_name.contains_key(&new),
            "cannot rename {} to an already-used name",
            I::KIND
        );
        self.by_name.remove(&old);
        self.by_name.insert(new, id);
    }

    pub(super) fn by_name(&self, name: IdString) -> Option<I> {
        self.by_name.get(&name).copied()
    }

    #[inline]
    pub(super) fn iter(&self) -> impl Iterator<Item = (I, &T)> + '_ {
        self.records
            .iter()
            .zip(&self.generations)
            .enumerate()
            .filter_map(|(slot, (record, &generation))| {
                Some((I::new(slot as u32, generation), record.as_ref()?))
            })
    }

    #[inline]
    pub(super) fn get(&self, id: I) -> &T {
        self.records[self.live_slot(id)]
            .as_ref()
            .expect("the record of a live id is present")
    }

    #[inline]
    pub(super) fn get_mut(&mut self, id: I) -> &mut T {
        let slot = self.live_slot(id);
        self.records[slot]
            .as_mut()
            .expect("the record of a live id is present")
    }

    #[inline]
    fn live_slot(&self, id: I) -> usize {
        let slot = id.index();
        assert_eq!(
            self.generations[slot],
            id.generation(),
            "stale {} id: its record was removed",
            I::KIND
        );
        slot
    }
}
