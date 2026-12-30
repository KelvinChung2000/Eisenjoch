use std::collections::HashMap;
use std::iter;

use super::super::pins::Data;
use super::design::{Shown, Want};
use super::library::PatternId;
use crate::wiring::Bit;

/// What a cell sends to the next one of its pattern, in a chain of up to `length`.
pub(super) struct Sent<'m> {
    pub(super) pattern: PatternId,
    pub(super) length: usize,
    pub(super) shown: Shown<'m>,
}

/// The wires between neighbouring cells, and what each cell sends to the next one.
pub(super) struct Chains<'m> {
    sent: Vec<Sent<'m>>,
    /// The cells that send a bit.
    senders: HashMap<Bit<'m>, Vec<usize>>,
    before: Vec<Option<usize>>,
    after: Vec<Option<usize>>,
}

impl<'m> Chains<'m> {
    pub(super) fn new(sent: Vec<Sent<'m>>) -> Self {
        let mut senders: HashMap<_, Vec<_>> = HashMap::new();
        for (cell, sent) in sent.iter().enumerate() {
            for bit in sent.shown.iter().flatten() {
                let cells = senders.entry(*bit).or_default();
                if cells.last() != Some(&cell) {
                    cells.push(cell);
                }
            }
        }
        Self {
            senders,
            before: vec![None; sent.len()],
            after: vec![None; sent.len()],
            sent,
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
            let shown = self.sent[sender].shown.iter();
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

    /// Whether the wires of both cells fit and are free, and the chain is neither too
    /// long nor a ring.
    fn can_link(&self, from: usize, to: usize) -> bool {
        let mut length = iter::successors(Some(to), |cell| self.after[*cell]).count();
        for cell in iter::successors(Some(from), |cell| self.before[*cell]) {
            if cell == to {
                return false;
            }
            length += 1;
        }
        self.sent[from].pattern == self.sent[to].pattern
            && self.after[from].is_none()
            && self.before[to].is_none()
            && length <= self.sent[to].length
    }

    pub(super) fn link(&mut self, from: usize, to: usize) {
        debug_assert!(self.can_link(from, to));
        self.after[from] = Some(to);
        self.before[to] = Some(from);
    }
}
