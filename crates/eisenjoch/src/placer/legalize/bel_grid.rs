//! Nearest-first walk over one bucket's BELs.

use crate::chipdb::BelId;
use crate::context::BucketGrid;
use crate::placer::legalize::common::distance_sq;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// The BELs at `positions` of the grid's bucket, sorted by `(dist_sq, position)`. The
/// position makes the order total, so [`RingCandidates`] reproduces it exactly.
pub(super) fn nearest_first(
    grid: BucketGrid<'_>,
    positions: impl Iterator<Item = usize>,
    target_x: f64,
    target_y: f64,
) -> Vec<BelId> {
    let mut candidates: Vec<(f64, usize)> = positions
        .map(|position| {
            let (x, y) = grid.xy(grid.bels()[position]);
            (distance_sq(x, y, target_x, target_y), position)
        })
        .collect();
    candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    candidates
        .iter()
        .map(|&(_, position)| grid.bels()[position])
        .collect()
}

/// Lazy nearest-BEL walk for one cell in `(dist_sq, enum_index)` order: exactly the
/// sequence [`nearest_first`] produces for the whole bucket, without materializing it.
/// A region-constrained cell uses `nearest_first`, because a walk from a target far
/// from the region would scan the whole device.
pub(super) struct RingCandidates<'a> {
    /// `enum_index` is a position in `grid.bels()`.
    grid: BucketGrid<'a>,
    /// Per enumeration index, true once bound; taken BELs are never pushed.
    taken: &'a [bool],
    target_x: f64,
    target_y: f64,
    cx: i32,
    cy: i32,
    /// Rings `0..=radius` have been pushed; `-1` before the first expansion.
    radius: i32,
    unpushed_min_dist_sq: f64,
    exhausted: bool,
    /// `(dist_sq bits, enum_index)`; `BelId` has no `Ord`, and `enum_index` is unique.
    heap: BinaryHeap<Reverse<(u64, u32)>>,
}

impl<'a> RingCandidates<'a> {
    pub(super) fn new(
        grid: BucketGrid<'a>,
        taken: &'a [bool],
        target_x: f64,
        target_y: f64,
    ) -> Self {
        assert_eq!(
            taken.len(),
            grid.bels().len(),
            "one taken flag per enumeration index"
        );
        let mut walk = Self {
            grid,
            taken,
            target_x,
            target_y,
            cx: target_x.round() as i32,
            cy: target_y.round() as i32,
            radius: -1,
            unpushed_min_dist_sq: 0.0,
            exhausted: false,
            heap: BinaryHeap::new(),
        };
        walk.unpushed_min_dist_sq = walk.ring_min_dist_sq(0);
        walk
    }

    fn dist_sq(&self, x: i32, y: i32) -> f64 {
        distance_sq(x, y, self.target_x, self.target_y)
    }

    /// Lower bound on `dist_sq` for every cell at Chebyshev radius `>= r`. Because
    /// `|cx - target_x| <= 0.5`, ring `r`'s nearest cells are its four side midpoints.
    /// Any cell at radius `>= r` dominates a same-side midpoint in `|dx|` and `|dy|`,
    /// so evaluating them with `dist_sq` keeps the bound exact in f64.
    fn ring_min_dist_sq(&self, r: i32) -> f64 {
        let (cx, cy) = (self.cx, self.cy);
        [
            self.dist_sq(cx + r, cy),
            self.dist_sq(cx - r, cy),
            self.dist_sq(cx, cy + r),
            self.dist_sq(cx, cy - r),
        ]
        .into_iter()
        .fold(f64::INFINITY, f64::min)
    }

    fn push_tile(&mut self, x: i32, y: i32) {
        let entries = self.grid.span(x, y);
        if entries.is_empty() {
            return;
        }
        let bits = self.dist_sq(x, y).to_bits();
        for e in entries {
            if self.taken[e] {
                continue;
            }
            self.heap.push(Reverse((bits, e as u32)));
        }
    }

    fn expand(&mut self) {
        self.radius += 1;
        let r = self.radius;
        let (cx, cy) = (self.cx, self.cy);
        if r == 0 {
            self.push_tile(cx, cy);
        } else {
            for x in (cx - r)..=(cx + r) {
                self.push_tile(x, cy - r);
                self.push_tile(x, cy + r);
            }
            for y in ((cy - r + 1)..(cy + r)) {
                self.push_tile(cx - r, y);
                self.push_tile(cx + r, y);
            }
        }
        self.unpushed_min_dist_sq = self.ring_min_dist_sq(r + 1);
        self.exhausted = cx - r <= 0
            && cy - r <= 0
            && cx + r >= self.grid.width() - 1
            && cy + r >= self.grid.height() - 1;
    }
}

impl Iterator for RingCandidates<'_> {
    /// The enumeration index lets the caller mark the BEL taken once bound. A BEL is
    /// emitted only when it is strictly nearer than every unpushed tile: on a tie an
    /// unexplored BEL may hold a lower index, and ties are common in one tile.
    type Item = (BelId, u32);

    fn next(&mut self) -> Option<(BelId, u32)> {
        loop {
            match self.heap.peek() {
                Some(&Reverse((bits, _)))
                    if self.exhausted || f64::from_bits(bits) < self.unpushed_min_dist_sq =>
                {
                    let Reverse((_, e)) = self.heap.pop().expect("just peeked");
                    return Some((self.grid.bels()[e as usize], e));
                }
                None if self.exhausted => return None,
                _ => self.expand(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// `per_tile` BELs in every `stride`-th column and row of a `dim x dim` grid, in
    /// the order a bucket list holds them: tile index `y * dim + x`, then slot.
    fn grid_bels(dim: i32, stride: i32, per_tile: i32) -> Vec<BelId> {
        let lines = move || (0..dim).step_by(stride as usize);
        lines()
            .flat_map(|y| lines().map(move |x| y * dim + x))
            .flat_map(|tile| (0..per_tile).map(move |z| BelId::new(tile, z)))
            .collect()
    }

    /// `per_tile` BELs in each listed tile, in bucket order.
    fn bels_at(dim: i32, tiles: &[(i32, i32)], per_tile: i32) -> Vec<BelId> {
        let mut bels: Vec<BelId> = tiles
            .iter()
            .flat_map(|&(x, y)| (0..per_tile).map(move |z| BelId::new(y * dim + x, z)))
            .collect();
        bels.sort_by_key(|b| (b.tile(), b.index()));
        bels
    }

    fn walk(grid: BucketGrid<'_>, taken: &[bool], x: f64, y: f64) -> Vec<BelId> {
        RingCandidates::new(grid, taken, x, y)
            .map(|(bel, _)| bel)
            .collect()
    }

    #[test]
    fn spans_cover_each_tile_exactly() {
        let bels = grid_bels(6, 1, 3);
        let grid = BucketGrid::new(&bels, 6, 6);
        let mut seen = 0;
        for x in 0..6 {
            for y in 0..6 {
                let entries = grid.at(x, y);
                assert_eq!(entries.len(), 3, "tile ({x},{y})");
                assert!(entries.iter().all(|&bel| grid.xy(bel) == (x, y)));
                seen += entries.len();
            }
        }
        assert_eq!(seen, bels.len(), "grid dropped or duplicated entries");
    }

    #[test]
    fn empty_tiles_return_an_empty_span() {
        let bels = bels_at(8, &[(2, 3)], 2);
        let grid = BucketGrid::new(&bels, 8, 8);
        assert_eq!(grid.at(2, 3).len(), 2);
        assert!(grid.at(0, 0).is_empty());
        assert!(grid.at(7, 7).is_empty());
    }

    #[test]
    fn out_of_bounds_lookups_are_empty_not_a_panic() {
        let bels = grid_bels(4, 1, 2);
        let grid = BucketGrid::new(&bels, 4, 4);
        for (x, y) in [(-1, 0), (0, -1), (4, 0), (0, 4), (-7, 9)] {
            assert!(grid.span(x, y).is_empty(), "({x},{y})");
        }
    }

    /// The full sequence, not only the first pick: assignment walks hundreds of
    /// candidates deep. A dense grid binds in ring 0 and never exercises
    /// `unpushed_min_dist_sq`, so sparse layouts are here too.
    #[rstest]
    #[case::dense_4_per_tile(10, grid_bels(10, 1, 4))]
    #[case::dense_1_per_tile(7, grid_bels(7, 1, 1))]
    #[case::dense_3_per_tile(9, grid_bels(9, 1, 3))]
    #[case::dense_8_per_tile(20, grid_bels(20, 1, 8))]
    #[case::sparse_stride_3(21, grid_bels(21, 3, 2))]
    #[case::sparse_stride_7(28, grid_bels(28, 7, 1))]
    #[case::ring_order_is_not_distance_order(8, bels_at(8, &[(3, 0), (2, 2), (1, 3), (0, 1)], 1))]
    #[case::corners(20, bels_at(20, &[(1, 1), (1, 18), (18, 1), (18, 18), (9, 10), (19, 19)], 3))]
    #[case::one_bel(6, bels_at(6, &[(3, 3)], 1))]
    #[case::no_bels(6, Vec::new())]
    fn the_walk_emits_the_nearest_first_sequence(#[case] dim: i32, #[case] bels: Vec<BelId>) {
        let grid = BucketGrid::new(&bels, dim, dim);
        let free = vec![false; bels.len()];
        let extent = f64::from(dim);
        for (x, y) in [
            (0.0, 0.0),
            (4.5, 4.5),
            (4.4999, 4.5001),
            (3.0, 7.0),
            (2.25, 6.75),
            (8.5, 0.25),
            (9.5, 9.5),
            (10.5, 10.5),
            (5.5, 12.25),
            (extent - 1.0, 0.0),
            (extent - 1.0, extent - 1.0),
            (-0.5, 8.5),
            (-1.5, 2.0),
            (-1.0, -1.0),
            (3.0, -1.5),
            (extent + 1.5, extent + 0.5),
        ] {
            let want = nearest_first(grid, 0..bels.len(), x, y);
            assert_eq!(want.len(), bels.len());
            assert_eq!(walk(grid, &free, x, y), want, "target ({x}, {y})");
        }
    }

    /// From `(1.5, 0.0)` rings centre on x = 2, so `(3,0)` is ring 1 and `(0,0)` ring 2.
    #[test]
    fn an_exact_tie_is_won_by_the_lower_index_in_the_outer_ring() {
        let bels = bels_at(5, &[(0, 0), (3, 0)], 1);
        let grid = BucketGrid::new(&bels, 5, 5);
        assert_eq!(walk(grid, &[false; 2], 1.5, 0.0), bels);
    }

    #[test]
    fn nearest_first_lists_only_the_given_positions() {
        let bels = grid_bels(6, 1, 2);
        let grid = BucketGrid::new(&bels, 6, 6);
        let far_corner: Vec<BelId> = grid.span(5, 5).map(|i| bels[i]).collect();
        assert_eq!(far_corner.len(), 2);
        assert_eq!(nearest_first(grid, grid.span(5, 5), 0.0, 0.0), far_corner);
        let everywhere = nearest_first(grid, 0..bels.len(), 0.0, 0.0);
        assert_ne!(everywhere[0], far_corner[0]);
    }

    #[test]
    fn taken_bels_are_skipped_without_disturbing_the_order() {
        let bels = grid_bels(8, 1, 2);
        let grid = BucketGrid::new(&bels, 8, 8);
        let taken: Vec<bool> = (0..bels.len()).map(|i| i % 3 == 0).collect();
        let free = (0..bels.len()).filter(|&i| !taken[i]);
        assert_eq!(
            walk(grid, &taken, 3.0, 3.0),
            nearest_first(grid, free, 3.0, 3.0)
        );
    }

    #[test]
    fn taking_one_candidate_does_not_walk_the_grid() {
        let bels = grid_bels(64, 1, 4);
        let free = vec![false; bels.len()];
        let grid = BucketGrid::new(&bels, 64, 64);
        let mut walk = RingCandidates::new(grid, &free, 32.0, 32.0);
        let (first, _) = walk.next().expect("a candidate");
        assert_eq!(grid.xy(first), (32, 32));
        assert!(
            walk.heap.len() < 100,
            "walk buffered {} candidates to emit one",
            walk.heap.len()
        );
    }
}
