use std::cell::OnceCell;
use std::collections::HashMap;

use super::cells::Outputs;
use super::model::{AsyncRead, MemoryModel, SyncRead, Word};
use crate::logic::{End, Literal, Network};
use crate::target::{LutLibrary, Picoseconds};
use crate::view::{Contents, Memory};
use crate::wiring::Bit;

/// The words that a memory starts with, lane by lane. A bit that may have any value has
/// none.
#[derive(Clone, Debug)]
pub(in crate::passes) struct InitialWords {
    words: Vec<Vec<Option<bool>>>,
    /// The area of the LUTs that show a word, which takes a cover to find.
    area_in_luts: OnceCell<u32>,
}

impl InitialWords {
    pub(super) fn of(memory: &Memory<'_>, contents: Contents<'_>) -> Self {
        let words = 0..memory.depth;
        let words = words.map(|word| {
            let lanes = 0..memory.width;
            lanes.map(|lane| contents.bit(word, lane)).collect()
        });
        Self {
            words: words.collect(),
            area_in_luts: OnceCell::new(),
        }
    }

    /// The value that a lane has in every word, if there is one.
    fn constant(&self, lane: usize) -> Option<bool> {
        let mut known = self.words.iter().filter_map(|word| word[lane]);
        let first = known.next().unwrap_or_default();
        known.all(|bit| bit == first).then_some(first)
    }

    /// Drops lanes, and returns `None` if the others may have any value.
    pub(super) fn keep(mut self, is_kept: &[bool]) -> Option<Self> {
        self.area_in_luts = OnceCell::new();
        for word in &mut self.words {
            let mut is_kept = is_kept.iter();
            word.retain(|_| *is_kept.next().expect("every lane has a verdict"));
        }
        let mut bits = self.words.iter().flatten();
        bits.any(Option::is_some).then_some(self)
    }

    /// A bit, which has no value above the last word.
    pub(in crate::passes) fn bit(&self, word: usize, lane: usize) -> Option<bool> {
        self.words.get(word).and_then(|word| word[lane])
    }

    /// The word at an address, if the address is known.
    pub(super) fn at(&self, address: impl Iterator<Item = Option<bool>>) -> Vec<Option<bool>> {
        let undefined = || vec![None; self.words[0].len()];
        let bits = (0..).zip(address);
        let word = bits.map(|(at, bit)| bit.map(|bit| usize::from(bit) << at));
        match word.sum::<Option<usize>>() {
            Some(word) => self.words.get(word).cloned().unwrap_or_else(undefined),
            None => undefined(),
        }
    }

    /// The words as constants. Bits without a value make parts of the table alike.
    pub(in crate::passes) fn constants(&self) -> Vec<Word<'static>> {
        let lanes = self.lanes();
        let words = 0..self.words.len();
        let words = words.map(|word| lanes.iter().map(|lane| Bit::Constant(lane[word])).collect());
        words.collect()
    }

    /// The bits of each lane, up to a power of two.
    fn lanes(&self) -> Vec<Vec<bool>> {
        let depth = self.words.len().next_power_of_two();
        let lanes = (0..self.words[0].len()).map(|lane| {
            let mut bits: Vec<_> = (0..depth).map(|word| self.bit(word, lane)).collect();
            fill(&mut bits);
            bits.into_iter().map(|bit| bit == Some(true)).collect()
        });
        lanes.collect()
    }

    /// The area of the LUTs that show the word at an address.
    pub(super) fn area_in_luts(&self, library: &LutLibrary) -> u32 {
        *self.area_in_luts.get_or_init(|| self.cover(library))
    }

    fn cover(&self, library: &LutLibrary) -> u32 {
        let lanes = self.lanes();
        let mut table = Table {
            network: Network::new(library.least_delay()),
            address: Vec::new(),
            known: HashMap::new(),
        };
        for _ in 0..lanes[0].len().trailing_zeros() {
            let bit = table.network.leaf(Picoseconds(0), []);
            table.address.push(bit);
        }
        for lane in &lanes {
            let shown = table.part(lane);
            table.network.add_root(shown, End::default());
        }
        table.network.sketched(library).cost.area
    }
}

impl<'m> MemoryModel<'m> {
    /// Shows the lanes that never change as constants, if nothing writes the memory.
    pub(super) fn take_constant_lanes(&mut self, outputs: &mut Outputs<'m>) {
        let (Some(contents), []) = (&self.contents, self.writes.as_slice()) else {
            return;
        };
        let constants = (0..self.width).filter_map(|lane| Some((lane, contents.constant(lane)?)));
        for (lane, value) in constants {
            for read in &mut self.reads {
                if let Some(SyncRead { pins, targets, .. }) = &mut read.synchronous {
                    let reset = pins.reset.as_ref().map(|reset| reset.values[lane]);
                    if [pins.start[lane], reset].contains(&Some(!value)) {
                        continue;
                    }
                    take(&mut targets[lane], value, outputs);
                }
                if let Some(AsyncRead { targets, .. }) = &mut read.asynchronous {
                    take(&mut targets[lane], value, outputs);
                }
            }
        }
    }
}

fn take<'m>(targets: &mut Vec<Bit<'m>>, value: bool, outputs: &mut Outputs<'m>) {
    let targets = targets.drain(..);
    outputs.extend(targets.map(|target| (target, Bit::Constant(value))));
}

/// The logic of a table, in which equal parts exist once.
struct Table<'t> {
    network: Network,
    address: Vec<Literal>,
    known: HashMap<&'t [bool], Literal>,
}

impl<'t> Table<'t> {
    /// Shows a bit of a part whose size is a power of two.
    fn part(&mut self, bits: &'t [bool]) -> Literal {
        if bits.iter().all(|bit| *bit == bits[0]) {
            return Literal::constant(bits[0]);
        }
        if let Some(known) = self.known.get(bits) {
            return *known;
        }
        let (low, high) = bits.split_at(bits.len() / 2);
        let select = self.address[low.len().trailing_zeros() as usize];
        let [low, high] = [low, high].map(|half| self.part(half));
        let shown = self.network.mux(select, high, low);
        self.known.insert(bits, shown);
        shown
    }
}

/// Gives a value to each bit without one, so that halves become equal where they can.
fn fill(bits: &mut [Option<bool>]) {
    let known = bits.iter().copied().flatten().next();
    if bits.iter().flatten().all(|bit| Some(*bit) == known) {
        bits.fill(known.or(Some(false)));
        return;
    }
    let (low, high) = bits.split_at_mut(bits.len() / 2);
    let mut pairs = low.iter().zip(high.iter());
    if pairs.all(|(low, high)| low.is_none() || high.is_none() || low == high) {
        for (low, high) in low.iter_mut().zip(high.iter_mut()) {
            *low = low.or(*high);
        }
        fill(low);
        high.copy_from_slice(low);
    } else {
        fill(low);
        fill(high);
    }
}
