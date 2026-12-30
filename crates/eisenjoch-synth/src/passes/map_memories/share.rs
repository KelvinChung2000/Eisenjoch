use super::logic::Logic;
use super::model::{
    same_address, Collision, MemoryModel, Read, SyncRead, Targets, Word, Write, NEVER,
};
use crate::passes::nets::Nets;
use crate::rewrite::Rewriter;
use crate::wiring::Bit;

/// Joins ports, which is the `memory_share` step of Yosys, and drops the lanes and the
/// reads without a use.
pub(in crate::passes) struct Sharer<'a, 'm> {
    pub(in crate::passes) nets: &'a mut Nets<'m>,
    pub(in crate::passes) logic: &'a mut Logic<'m>,
}

impl<'m> MemoryModel<'m> {
    /// Keeps the targets that `is_used` takes, and the lanes that show in one of them.
    pub(in crate::passes) fn keep_used(&mut self, is_used: impl Fn(Bit<'m>) -> bool) {
        for targets in self.reads.iter_mut().flat_map(all_targets) {
            for lane in targets {
                lane.retain(|bit| is_used(*bit));
            }
        }
        self.reads.retain_mut(|read| {
            let mut targets = all_targets(read);
            targets.any(|targets| targets.iter().any(|lane| !lane.is_empty()))
        });
        let mut is_live = vec![false; self.width];
        for targets in self.reads.iter_mut().flat_map(all_targets) {
            for (is_live, lane) in is_live.iter_mut().zip(targets) {
                *is_live |= !lane.is_empty();
            }
        }
        for write in &mut self.writes {
            keep(&mut write.enable, &is_live);
            keep(&mut write.data, &is_live);
        }
        for read in &mut self.reads {
            for targets in all_targets(read) {
                keep(targets, &is_live);
            }
            if let Some(SyncRead { pins, .. }) = &mut read.synchronous {
                keep(&mut pins.start, &is_live);
                if let Some(reset) = &mut pins.reset {
                    keep(&mut reset.values, &is_live);
                }
            }
        }
        let contents = self.contents.take();
        self.contents = contents.and_then(|contents| contents.keep(&is_live));
        self.width = is_live.iter().filter(|is_live| **is_live).count();
        self.drop_idle_writes();
    }

    fn drop_idle_writes(&mut self) {
        let is_idle = |write: &Write<'m>| write.enable.iter().all(|enable| *enable == NEVER);
        let is_kept: Vec<_> = self.writes.iter().map(|write| !is_idle(write)).collect();
        keep(&mut self.writes, &is_kept);
        for read in self
            .reads
            .iter_mut()
            .filter_map(|read| read.synchronous.as_mut())
        {
            keep(&mut read.collisions, &is_kept);
        }
    }
}

fn all_targets<'r, 'm>(read: &'r mut Read<'m>) -> impl Iterator<Item = &'r mut Targets<'m>> {
    let asynchronous = read.asynchronous.iter_mut().map(|read| &mut read.targets);
    let synchronous = read.synchronous.iter_mut().map(|read| &mut read.targets);
    asynchronous.chain(synchronous)
}

fn keep<T>(items: &mut Vec<T>, is_kept: &[bool]) {
    let mut is_kept = is_kept.iter();
    items.retain(|_| *is_kept.next().expect("every item has a verdict"));
}

impl<'m> Sharer<'_, 'm> {
    pub(in crate::passes) fn share(
        &mut self,
        rewriter: &Rewriter<'m>,
        memory: &mut MemoryModel<'m>,
    ) {
        self.share_writes(rewriter, memory, |_, left, right| {
            same_address(&left.address, &right.address)
        });
        self.share_writes(rewriter, memory, Logic::writes_exclude);
        let mut reads: Vec<Read<'m>> = Vec::new();
        for read in memory.reads.drain(..) {
            match reads.iter_mut().find(|known| is_alike(known, &read)) {
                Some(known) => join(known, read),
                None => reads.push(read),
            }
        }
        memory.reads = reads;
    }

    /// Joins the ports for which `can_join` holds. A later write has to pass the writes
    /// between the two, or the earlier one has to wait for them.
    fn share_writes(
        &mut self,
        rewriter: &Rewriter<'m>,
        memory: &mut MemoryModel<'m>,
        can_join: fn(&mut Logic<'m>, &Write<'m>, &Write<'m>) -> bool,
    ) {
        let mut first = 0;
        while first < memory.writes.len() {
            let mut second = first + 1;
            while second < memory.writes.len() {
                let [left, right] = [&memory.writes[first], &memory.writes[second]];
                let is_free = left.clock == right.clock
                    && can_join(self.logic, left, right)
                    && (!memory.is_ordered
                        || (memory.writes[first + 1..second].iter())
                            .all(|between| self.logic.writes_exclude(between, right)));
                let collisions = is_free.then(|| joined_collisions(memory, first, second));
                let Some(collisions) = collisions.flatten() else {
                    second += 1;
                    continue;
                };
                let right = memory.writes.remove(second);
                let joined = self.join(rewriter, &memory.writes[first], &right);
                memory.writes[first] = joined;
                let reads = memory
                    .reads
                    .iter_mut()
                    .filter_map(|read| read.synchronous.as_mut());
                for (read, collision) in reads.zip(collisions) {
                    read.collisions.remove(second);
                    read.collisions[first] = collision;
                }
            }
            first += 1;
        }
    }

    fn join(
        &mut self,
        rewriter: &Rewriter<'m>,
        first: &Write<'m>,
        second: &Write<'m>,
    ) -> Write<'m> {
        let writes = self.nets.either(rewriter, &second.enable);
        let address = if same_address(&first.address, &second.address) {
            first.address.clone()
        } else {
            let width = first.address.len().max(second.address.len());
            let pad = |address: &Word<'m>| {
                let mut address = address.clone();
                address.resize(width, NEVER);
                address
            };
            self.nets.select(
                rewriter,
                &vec![writes; width],
                &pad(&second.address),
                &pad(&first.address),
            )
        };
        let lanes = first.enable.iter().zip(&second.enable);
        let selects: Word<'m> = (lanes.clone())
            .map(|(left, right)| match *left == NEVER {
                true => Bit::Constant(true),
                false => *right,
            })
            .collect();
        Write {
            clock: first.clock,
            address,
            enable: lanes
                .map(|(left, right)| self.nets.either(rewriter, &[*left, *right]))
                .collect(),
            data: self
                .nets
                .select(rewriter, &selects, &second.data, &first.data),
        }
    }
}

/// What each synchronous read has to see of the joined port, if there is such a thing.
fn joined_collisions(
    memory: &MemoryModel<'_>,
    first: usize,
    second: usize,
) -> Option<Vec<Collision>> {
    let reads = memory
        .reads
        .iter()
        .filter_map(|read| read.synchronous.as_ref());
    let joined = reads.map(|read| read.collisions[first].both(read.collisions[second]));
    joined.collect()
}

fn is_alike(left: &Read<'_>, right: &Read<'_>) -> bool {
    let asynchronous = match (&left.asynchronous, &right.asynchronous) {
        (Some(left), Some(right)) => same_address(&left.address, &right.address),
        (left, right) => left.is_none() && right.is_none(),
    };
    let synchronous = match (&left.synchronous, &right.synchronous) {
        (Some(left), Some(right)) => {
            same_address(&left.address, &right.address)
                && left.pins == right.pins
                && left.collisions == right.collisions
        }
        (left, right) => left.is_none() && right.is_none(),
    };
    asynchronous && synchronous
}

fn join<'m>(known: &mut Read<'m>, mut read: Read<'m>) {
    for (known, new) in all_targets(known).zip(all_targets(&mut read)) {
        for (known, new) in known.iter_mut().zip(new) {
            known.append(new);
        }
    }
}
