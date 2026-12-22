//! Dial's bucket queue for searches over integer delays.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::DelayT;

/// Items an empty bucket keeps room for. A larger buffer goes back to the
/// allocator, so that one crowded search does not leave every bucket large.
const KEPT_CAPACITY: usize = 128;

/// A priority queue that pops in `(distance, item)` order, as a binary heap
/// does, for searches whose pushes lie at or after the last pop and less than
/// the span beyond it.
#[derive(Debug)]
pub struct BucketQueue<T> {
    /// The bucket at each distance ahead.
    ring: Vec<Vec<T>>,
    in_ring: usize,
    least: DelayT,
    /// The bucket at `least`, sorted from last to first.
    head: Vec<T>,
    /// What joined the bucket at `least` after it was sorted.
    joined: BinaryHeap<Reverse<T>>,
}

impl<T: Ord> Default for BucketQueue<T> {
    fn default() -> Self {
        Self {
            ring: Vec::new(),
            in_ring: 0,
            least: 0,
            head: Vec::new(),
            joined: BinaryHeap::new(),
        }
    }
}

impl<T: Copy + Ord> BucketQueue<T> {
    /// Empty the queue for distances from `least` on. `span` must exceed every
    /// arc's delay and the spread of the distances a search starts from.
    pub fn reset(&mut self, span: usize, least: DelayT) {
        self.ring.iter_mut().for_each(empty);
        self.ring.resize_with(span, Vec::new);
        self.in_ring = 0;
        self.least = least;
        empty(&mut self.head);
        self.joined.clear();
    }

    pub fn len(&self) -> usize {
        self.head.len() + self.joined.len() + self.in_ring
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn push(&mut self, distance: DelayT, item: T) {
        assert!(
            distance >= self.least && ((distance - self.least) as usize) < self.ring.len(),
            "distance {distance} lies within {} of the least queued, {}",
            self.ring.len(),
            self.least
        );
        if distance == self.least {
            self.joined.push(Reverse(item));
            return;
        }
        let slot = distance as usize % self.ring.len();
        self.ring[slot].push(item);
        self.in_ring += 1;
    }

    /// The first entry that is `live`, dropping the others ahead of it.
    #[inline]
    pub fn peek(&mut self, live: impl Fn(DelayT, T) -> bool) -> Option<(DelayT, T)> {
        loop {
            while let Some(item) = self.first() {
                if live(self.least, item) {
                    return Some((self.least, item));
                }
                self.pop();
            }
            if self.in_ring == 0 {
                return None;
            }
            self.least += 1;
            self.open_head();
        }
    }

    /// Move the bucket at `least` out of the ring and sort it.
    fn open_head(&mut self) {
        let slot = self.least as usize % self.ring.len();
        empty(&mut self.head);
        std::mem::swap(&mut self.head, &mut self.ring[slot]);
        self.in_ring -= self.head.len();
        self.head.sort_unstable_by(|a, b| b.cmp(a));
    }

    /// Remove the entry [`Self::peek`] returned.
    #[inline]
    pub fn pop(&mut self) {
        match (self.head.last(), self.joined.peek()) {
            (Some(head), Some(Reverse(joined))) if joined < head => drop(self.joined.pop()),
            (Some(_), _) => drop(self.head.pop()),
            (None, _) => drop(self.joined.pop()),
        }
    }

    /// Every queued entry, live or not, in no particular order.
    pub fn entries(&self) -> impl Iterator<Item = (DelayT, T)> + '_ {
        let ahead = (1..self.ring.len()).flat_map(move |offset| {
            let distance = self.least + offset as DelayT;
            let bucket = &self.ring[distance as usize % self.ring.len()];
            bucket.iter().map(move |&item| (distance, item))
        });
        let joined = self.joined.iter().map(|&Reverse(item)| item);
        let first = self.head.iter().copied().chain(joined);
        first.map(|item| (self.least, item)).chain(ahead)
    }

    #[inline]
    fn first(&self) -> Option<T> {
        match (self.head.last(), self.joined.peek()) {
            (Some(&head), Some(&Reverse(joined))) => Some(head.min(joined)),
            (Some(&head), None) => Some(head),
            (None, joined) => joined.map(|&Reverse(item)| item),
        }
    }
}

fn empty<T>(bucket: &mut Vec<T>) {
    match bucket.capacity() > KEPT_CAPACITY {
        true => *bucket = Vec::new(),
        false => bucket.clear(),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::every_arc_positive(1)]
    #[case::some_arcs_zero(0)]
    fn entries_pop_in_the_order_of_a_binary_heap(#[case] least_arc: DelayT) {
        const SPAN: usize = 50;
        let mut state = 7u32;
        let mut random = |bound: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) % bound
        };
        let mut queue = BucketQueue::default();
        for start in [0, 1_000] {
            queue.reset(SPAN, start);
            queue.push(start, 0);
            let mut heap = BinaryHeap::from([Reverse((start, 0))]);
            for _ in 0..2_000 {
                let popped = queue.peek(|_, _| true);
                assert_eq!(popped, heap.pop().map(|Reverse(entry)| entry));
                let Some((distance, _)) = popped else { break };
                queue.pop();
                for _ in 0..random(4) {
                    let arc = least_arc + random(SPAN as u32 - 1) as DelayT;
                    let item = random(1_000);
                    queue.push(distance + arc, item);
                    heap.push(Reverse((distance + arc, item)));
                }
                assert_eq!(queue.len(), heap.len());
            }
            let mut left: Vec<_> = queue.entries().collect();
            left.sort_unstable();
            let expected: Vec<_> = heap.into_sorted_vec().into_iter().rev().collect();
            assert_eq!(
                left,
                expected.into_iter().map(|Reverse(e)| e).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn peek_drops_the_entries_that_are_not_live() {
        let mut queue = BucketQueue::default();
        queue.reset(10, 0);
        for (distance, item) in [(3, 'a'), (3, 'b'), (5, 'a')] {
            queue.push(distance, item);
        }
        let live = |distance, item| (distance, item) != (3, 'a');
        assert_eq!(queue.peek(live), Some((3, 'b')));
        queue.pop();
        assert_eq!(queue.peek(live), Some((5, 'a')));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    #[should_panic(expected = "distance 10 lies within 10 of the least queued, 0")]
    fn a_push_beyond_the_span_panics() {
        let mut queue = BucketQueue::default();
        queue.reset(10, 0);
        queue.push(10, 'a');
    }

    #[rstest]
    #[case::small_bucket(KEPT_CAPACITY)]
    #[case::crowded_bucket(100 * KEPT_CAPACITY)]
    fn a_drained_queue_keeps_little_memory(#[case] queued: usize) {
        const SPAN: usize = 10;
        let mut queue = BucketQueue::default();
        queue.reset(SPAN, 0);
        for distance in 1..SPAN as DelayT {
            (0..queued).for_each(|item| queue.push(distance, item));
        }
        while queue.peek(|_, _| true).is_some() {
            queue.pop();
        }
        queue.reset(SPAN, 0);
        let kept = queue.ring.iter().chain([&queue.head]).map(Vec::capacity);
        assert!(kept.sum::<usize>() <= (SPAN + 1) * KEPT_CAPACITY);
    }
}
