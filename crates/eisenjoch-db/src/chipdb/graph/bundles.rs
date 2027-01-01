use std::hash::Hasher;

use rustc_hash::FxHasher;

use super::{offset, PipClass};

#[inline]
fn hash_bundle(bundle: &[PipClass]) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write_usize(bundle.len());
    for &PipClass { pip, class } in bundle {
        let word = u32::from(pip) | (u32::from(class.0) << 16);
        hasher.write_u32(word);
    }
    hasher.finish()
}

/// Distinct runs of [`PipClass`], stored once in `pips` in the order they first come.
#[derive(Default)]
pub(super) struct Bundles {
    pub(super) pips: Vec<PipClass>,
    /// `(start, len)` in `pips` for each distinct bundle id `0..spans.len()`.
    spans: Vec<(u32, u32)>,
    /// Open-addressing hash table of `bundle_id + 1` (`0` = empty); power-of-two length.
    slots: Vec<u32>,
}

impl Bundles {
    #[inline]
    pub(super) fn matches(&self, id: u32, bundle: &[PipClass]) -> bool {
        let (start, len) = self.spans[id as usize];
        len as usize == bundle.len()
            && &self.pips[start as usize..start as usize + len as usize] == bundle
    }

    #[cold]
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(64);
        let mask = new_cap - 1;
        let mut slots = vec![0u32; new_cap];
        for (id, &(start, len)) in self.spans.iter().enumerate() {
            let slice = &self.pips[start as usize..start as usize + len as usize];
            let mut pos = (hash_bundle(slice) as usize) & mask;
            while slots[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            slots[pos] = (id as u32) + 1;
        }
        self.slots = slots;
    }

    /// Dense bundle id of `bundle`, adding it if it is new.
    pub(super) fn id_of(&mut self, bundle: &[PipClass]) -> u32 {
        let hash = hash_bundle(bundle);
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut pos = (hash as usize) & mask;
            loop {
                let entry = self.slots[pos];
                if entry == 0 {
                    break;
                }
                let id = entry - 1;
                if self.matches(id, bundle) {
                    return id;
                }
                pos = (pos + 1) & mask;
            }
        }
        if (self.spans.len() + 1) * 10 >= self.slots.len() * 7 {
            self.grow();
        }
        let start = offset(self.pips.len());
        let len = offset(bundle.len());
        self.pips.extend_from_slice(bundle);
        let id = offset(self.spans.len());
        self.spans.push((start, len));
        let mask = self.slots.len() - 1;
        let mut pos = (hash as usize) & mask;
        while self.slots[pos] != 0 {
            pos = (pos + 1) & mask;
        }
        self.slots[pos] = id + 1;
        id
    }

    /// Where `bundle` starts in `pips`, adding it if it is new.
    pub(super) fn start_of(&mut self, bundle: &[PipClass]) -> u32 {
        let id = self.id_of(bundle);
        self.spans[id as usize].0
    }

    /// Add every bundle of `other` in insertion order; returns where each dense
    /// bundle id of `other` went in `self.pips`.
    pub(super) fn absorb(&mut self, other: &Self) -> Vec<u32> {
        let mut moves = Vec::with_capacity(other.spans.len());
        for &(start, len) in &other.spans {
            let slice = &other.pips[start as usize..start as usize + len as usize];
            moves.push(self.start_of(slice));
        }
        moves
    }
}
