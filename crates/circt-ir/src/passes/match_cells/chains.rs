use std::collections::HashMap;
use std::iter;

use super::super::pins::Data;
use super::design::{Shown, Want};
use crate::wiring::Bit;

/// The wires between neighbouring cells, and what each cell sends to the next one.
pub(super) struct Chains<'m> {
    length: usize,
    shown: Vec<Shown<'m>>,
    /// The cells that send a bit.
    senders: HashMap<Bit<'m>, Vec<usize>>,
    before: Vec<Option<usize>>,
    after: Vec<Option<usize>>,
}

impl<'m> Chains<'m> {
    pub(super) fn new(length: usize, shown: Vec<Shown<'m>>) -> Self {
        let mut senders: HashMap<_, Vec<_>> = HashMap::new();
        for (cell, word) in shown.iter().enumerate() {
            for bit in word.iter().flatten() {
                let cells = senders.entry(*bit).or_default();
                if cells.last() != Some(&cell) {
                    cells.push(cell);
                }
            }
        }
        Self {
            length,
            senders,
            before: vec![None; shown.len()],
            after: vec![None; shown.len()],
            shown,
        }
    }

    /// The cell that can send the bits of `word` to `cell`.
    pub(super) fn before(&self, cell: usize, word: &[Want<'m>]) -> Option<usize> {
        let mut bits = word.iter().filter_map(|want| match want {
            Some(Data::Bit(bit @ Bit::Signal { .. })) => Some(bit),
            _ => None,
        });
        let senders = self.senders.get(bits.next()?)?;
        let sends = |sender: usize| {
            let shown = self.shown[sender].iter();
            let mut pairs = shown.map(Some).chain(iter::repeat(None)).zip(word);
            pairs.all(|(shown, want)| match want {
                None => true,
                Some(Data::Bit(bit)) => shown.is_some_and(|shown| shown.contains(bit)),
                Some(Data::Mux { .. }) => false,
            })
        };
        let mut senders = senders.iter().copied();
        senders.find(|sender| self.can_link(*sender, cell) && sends(*sender))
    }

    /// Whether the wires of both cells are free, and the chain is neither too long nor
    /// a ring.
    fn can_link(&self, from: usize, to: usize) -> bool {
        let mut length = iter::successors(Some(to), |cell| self.after[*cell]).count();
        for cell in iter::successors(Some(from), |cell| self.before[*cell]) {
            if cell == to {
                return false;
            }
            length += 1;
        }
        self.after[from].is_none() && self.before[to].is_none() && length <= self.length
    }

    pub(super) fn link(&mut self, from: usize, to: usize) {
        debug_assert!(self.can_link(from, to));
        self.after[from] = Some(to);
        self.before[to] = Some(from);
    }
}
