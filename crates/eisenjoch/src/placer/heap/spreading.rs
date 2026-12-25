//! Port of nextpnr's HeAP `CutSpreader`: per BEL bucket, grow regions around
//! overfilled tiles until their utilisation fits, then cut them recursively and
//! interpolate cell positions linearly inside each half.

use std::collections::VecDeque;
use std::ops::RangeInclusive;

use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, Rect};
use crate::placer::PlacerError;
use rustc_hash::FxHashMap;

use super::state::HeapState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tile {
    x: i32,
    y: i32,
}

impl Tile {
    fn truncated(x: f64, y: f64, extent: Self) -> Self {
        Self {
            x: (x as i32).clamp(0, extent.x),
            y: (y as i32).clamp(0, extent.y),
        }
    }
}

pub(super) struct TileGrid<T> {
    rows: usize,
    columns: usize,
    cells: Vec<T>,
}

impl<T> TileGrid<T> {
    fn from_fn(extent: Tile, mut value: impl FnMut(i32, i32) -> T) -> Self {
        let columns = usize::try_from(extent.x + 1).expect("the grid extent is non-negative");
        let rows = usize::try_from(extent.y + 1).expect("the grid extent is non-negative");
        let cells = (0..=extent.x)
            .flat_map(|x| (0..=extent.y).map(move |y| (x, y)))
            .map(|(x, y)| value(x, y))
            .collect();
        Self {
            rows,
            columns,
            cells,
        }
    }

    fn index(&self, x: i32, y: i32) -> usize {
        let column = usize::try_from(x).expect("a spreader tile x is non-negative");
        let row = usize::try_from(y).expect("a spreader tile y is non-negative");
        assert!(
            column < self.columns && row < self.rows,
            "tile ({x}, {y}) is outside the {}x{} spreader grid",
            self.columns,
            self.rows
        );
        column * self.rows + row
    }

    fn at(&self, x: i32, y: i32) -> &T {
        &self.cells[self.index(x, y)]
    }

    fn at_mut(&mut self, x: i32, y: i32) -> &mut T {
        let index = self.index(x, y);
        &mut self.cells[index]
    }
}

enum Membership {
    Solved { chain_size: usize },
    Child { root: usize, offset: Tile },
}

struct SpreadCell {
    id: CellId,
    bucket: IdString,
    cluster: Option<CellId>,
    membership: Membership,
    bounds: Option<Rect>,
}

/// What spreading reads from the design, fixed for one HeAP run. Capacity
/// counts the BELs that locked cells do not hold, as upstream's `FastBels`.
pub(super) struct SpreadModel {
    extent: Tile,
    cells: Vec<SpreadCell>,
    capacity: Vec<(IdString, TileGrid<usize>)>,
}

impl SpreadModel {
    pub(super) fn build(
        ctx: &Context,
        movable_cells: &[CellId],
        cell_to_idx: &FxHashMap<CellId, usize>,
    ) -> Self {
        let is_available = |bel: &crate::context::Bel<'_>| {
            !bel.bound_cell()
                .is_some_and(|cell| cell.bel_strength().is_locked())
        };
        let extent = ctx.bels().filter(is_available).map(|bel| bel.loc()).fold(
            Tile { x: 0, y: 0 },
            |e, loc| Tile {
                x: e.x.max(loc.x),
                y: e.y.max(loc.y),
            },
        );

        let mut cluster_sizes: FxHashMap<CellId, usize> = FxHashMap::default();
        for (_, cell) in ctx.design.iter_alive_cells() {
            if let Some(root) = cell.cluster {
                *cluster_sizes.entry(root).or_default() += 1;
            }
        }

        let cells: Vec<SpreadCell> = movable_cells
            .iter()
            .map(|&id| {
                let info = ctx.design.cell(id);
                let membership = match info.cluster {
                    Some(root) if root != id => {
                        let offset = ctx.cluster_offset(id);
                        Membership::Child {
                            root: *cell_to_idx.get(&root).unwrap_or_else(|| {
                                panic!(
                                    "cluster child {} is movable but its root {} is not",
                                    ctx.name_of(info.name),
                                    ctx.name_of(ctx.design.cell(root).name)
                                )
                            }),
                            offset: Tile {
                                x: offset.x,
                                y: offset.y,
                            },
                        }
                    }
                    Some(_) => Membership::Solved {
                        chain_size: cluster_sizes[&id],
                    },
                    None => Membership::Solved { chain_size: 1 },
                };
                SpreadCell {
                    id,
                    bucket: ctx.resolve_bucket(info.cell_type),
                    cluster: info.cluster,
                    membership,
                    bounds: info
                        .region
                        .and_then(|region| ctx.design.region(region).bounding_box()),
                }
            })
            .collect();

        let mut capacity: Vec<(IdString, TileGrid<usize>)> = Vec::new();
        for cell in &cells {
            if capacity.iter().any(|(bucket, _)| *bucket == cell.bucket) {
                continue;
            }
            let mut grid = TileGrid::from_fn(extent, |_, _| 0usize);
            for bel in ctx.bucket_bel_list(cell.bucket).iter() {
                let bel = ctx.bel(*bel);
                if is_available(&bel) {
                    let loc = bel.loc();
                    *grid.at_mut(loc.x, loc.y) += 1;
                }
            }
            capacity.push((cell.bucket, grid));
        }

        Self {
            extent,
            cells,
            capacity,
        }
    }

    fn solved_tiles(&self, cell_x: &[f64], cell_y: &[f64]) -> Vec<Tile> {
        let mut tiles: Vec<Tile> = cell_x
            .iter()
            .zip(cell_y)
            .map(|(&x, &y)| Tile::truncated(x, y, self.extent))
            .collect();
        self.follow_roots(&mut tiles);
        tiles
    }

    fn follow_roots(&self, tiles: &mut [Tile]) {
        for (i, cell) in self.cells.iter().enumerate() {
            if let Membership::Child { root, offset } = cell.membership {
                tiles[i] = Tile {
                    x: (tiles[root].x + offset.x).clamp(0, self.extent.x),
                    y: (tiles[root].y + offset.y).clamp(0, self.extent.y),
                };
            }
        }
    }

    fn overfill(&self, bucket: IdString, bels: &TileGrid<usize>, tiles: &[Tile]) -> Overfill {
        Overfill::of(
            bels,
            self.cells
                .iter()
                .zip(tiles)
                .filter(|(cell, _)| cell.bucket == bucket)
                .map(|(_, &tile)| tile),
            self.extent,
        )
    }

    fn chain_size(&self, cell: usize) -> usize {
        match self.cells[cell].membership {
            Membership::Solved { chain_size } => chain_size,
            Membership::Child { .. } => {
                unreachable!("a cluster child is never a cut cell")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overfill {
    pub max_tile: usize,
    pub total: usize,
}

impl Overfill {
    fn of(bels: &TileGrid<usize>, tiles: impl Iterator<Item = Tile>, extent: Tile) -> Self {
        let mut occupancy = TileGrid::from_fn(extent, |_, _| 0usize);
        for tile in tiles {
            *occupancy.at_mut(tile.x, tile.y) += 1;
        }
        occupancy
            .cells
            .iter()
            .zip(&bels.cells)
            .map(|(&cells, &bels)| cells.saturating_sub(bels))
            .fold(Self::default(), |acc, over| Self {
                max_tile: acc.max_tile.max(over),
                total: acc.total + over,
            })
    }
}

/// Tile overfill of one bucket before its spreader ran and after every
/// spreader ran and cluster children followed their roots.
#[derive(Clone, Copy, Debug)]
pub struct BucketSpread {
    pub bucket: IdString,
    pub regions: usize,
    pub before: Overfill,
    pub after: Overfill,
}

impl HeapState {
    /// Run one cut spreader per bucket of the movable cells, then leave every
    /// cell at its truncated tile with cluster children following their root.
    /// Fails when a region cannot grow to hold its cells.
    pub fn spread(&mut self, ctx: &Context) -> Result<Vec<BucketSpread>, PlacerError> {
        let Self {
            cfg,
            spread_model: model,
            cell_x,
            cell_y,
            ..
        } = self;
        let mut tiles = model.solved_tiles(cell_x, cell_y);
        let mut runs = Vec::with_capacity(model.capacity.len());
        for (bucket, bels) in &model.capacity {
            let before = model.overfill(*bucket, bels, &tiles);
            let spreader = CutSpreader::new(
                model,
                *bucket,
                bels,
                cfg.beta,
                RawPositions {
                    x: cell_x,
                    y: cell_y,
                },
                &mut tiles,
            );
            runs.push((*bucket, bels, spreader.run(ctx)?, before));
        }
        model.follow_roots(&mut tiles);
        for (i, tile) in tiles.iter().enumerate() {
            cell_x[i] = f64::from(tile.x);
            cell_y[i] = f64::from(tile.y);
        }
        Ok(runs
            .into_iter()
            .map(|(bucket, bels, regions, before)| BucketSpread {
                bucket,
                regions,
                before,
                after: model.overfill(bucket, bels, &tiles),
            })
            .collect())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

impl Axis {
    fn other(self) -> Self {
        match self {
            Self::X => Self::Y,
            Self::Y => Self::X,
        }
    }

    fn along(self, rect: Rect) -> (i32, i32) {
        match self {
            Self::X => (rect.x0, rect.x1),
            Self::Y => (rect.y0, rect.y1),
        }
    }

    fn across(self, rect: Rect) -> (i32, i32) {
        self.other().along(rect)
    }

    fn tile(self, along: i32, across: i32) -> (i32, i32) {
        match self {
            Self::X => (along, across),
            Self::Y => (across, along),
        }
    }

    fn split(self, rect: Rect, cut: i32) -> (Rect, Rect) {
        match self {
            Self::X => (
                Rect::new(rect.x0, rect.y0, cut, rect.y1),
                Rect::new(cut + 1, rect.y0, rect.x1, rect.y1),
            ),
            Self::Y => (
                Rect::new(rect.x0, rect.y0, rect.x1, cut),
                Rect::new(rect.x0, cut + 1, rect.x1, rect.y1),
            ),
        }
    }
}

fn covers(outer: Rect, inner: Rect) -> bool {
    inner.x0 >= outer.x0 && inner.y0 >= outer.y0 && inner.x1 <= outer.x1 && inner.y1 <= outer.y1
}

fn union(a: Rect, b: Rect) -> Rect {
    Rect::new(
        a.x0.min(b.x0),
        a.y0.min(b.y0),
        a.x1.max(b.x1),
        a.y1.max(b.y1),
    )
}

fn tiles_of(rect: Rect) -> impl Iterator<Item = (i32, i32)> {
    (rect.x0..=rect.x1).flat_map(move |x| (rect.y0..=rect.y1).map(move |y| (x, y)))
}

#[derive(Clone, Copy, Debug)]
struct SpreaderRegion {
    rect: Rect,
    cells: usize,
    bels: usize,
    merged: bool,
}

impl SpreaderRegion {
    fn overused(&self, beta: f32) -> bool {
        if self.bels < 4 {
            self.cells > self.bels
        } else {
            self.cells as f32 > beta * self.bels as f32
        }
    }
}

struct RawPositions<'a> {
    x: &'a mut [f64],
    y: &'a mut [f64],
}

impl RawPositions<'_> {
    fn on(&mut self, axis: Axis) -> &mut [f64] {
        match axis {
            Axis::X => self.x,
            Axis::Y => self.y,
        }
    }
}

struct CutSpreader<'a> {
    model: &'a SpreadModel,
    bucket: IdString,
    bels: &'a TileGrid<usize>,
    beta: f32,
    raw: RawPositions<'a>,
    tiles: &'a mut [Tile],
    occupancy: TileGrid<usize>,
    groups: TileGrid<Option<usize>>,
    chain_extents: TileGrid<Rect>,
    cell_extents: FxHashMap<CellId, Rect>,
    cells_at: TileGrid<Vec<usize>>,
    regions: Vec<SpreaderRegion>,
}

impl<'a> CutSpreader<'a> {
    fn new(
        model: &'a SpreadModel,
        bucket: IdString,
        bels: &'a TileGrid<usize>,
        beta: f32,
        raw: RawPositions<'a>,
        tiles: &'a mut [Tile],
    ) -> Self {
        let extent = model.extent;
        let members: Vec<usize> = (0..model.cells.len())
            .filter(|&i| model.cells[i].bucket == bucket)
            .collect();
        let mut occupancy = TileGrid::from_fn(extent, |_, _| 0usize);
        let mut cell_extents: FxHashMap<CellId, Rect> = FxHashMap::default();
        for &i in &members {
            let tile = tiles[i];
            *occupancy.at_mut(tile.x, tile.y) += 1;
            if let Some(root) = model.cells[i].cluster {
                let here = Rect::new(tile.x, tile.y, tile.x, tile.y);
                cell_extents
                    .entry(root)
                    .and_modify(|extent| *extent = union(*extent, here))
                    .or_insert(here);
            }
        }
        let mut chain_extents = TileGrid::from_fn(extent, |x, y| Rect::new(x, y, x, y));
        let mut cells_at = TileGrid::from_fn(extent, |_, _| Vec::new());
        for &i in &members {
            let tile = tiles[i];
            if let Some(root) = model.cells[i].cluster {
                let chain = chain_extents.at_mut(tile.x, tile.y);
                *chain = union(*chain, cell_extents[&root]);
            }
            if let Membership::Solved { .. } = model.cells[i].membership {
                cells_at.at_mut(tile.x, tile.y).push(i);
            }
        }
        Self {
            model,
            bucket,
            bels,
            beta,
            raw,
            tiles,
            occupancy,
            groups: TileGrid::from_fn(extent, |_, _| None),
            chain_extents,
            cell_extents,
            cells_at,
            regions: Vec::new(),
        }
    }

    fn run(mut self, ctx: &Context) -> Result<usize, PlacerError> {
        self.find_overused_regions();
        self.expand_regions(ctx)?;
        let mut queue: VecDeque<(usize, Axis)> = (0..self.regions.len())
            .filter(|&id| !self.regions[id].merged)
            .map(|id| (id, Axis::X))
            .collect();
        let regions = queue.len();
        while let Some((id, axis)) = queue.pop_front() {
            if self.regions[id].cells == 0 {
                continue;
            }
            for cut_axis in [axis, axis.other()] {
                if let Some(halves) = self.cut_region(id, cut_axis) {
                    queue.extend(halves.map(|half| (half, cut_axis.other())));
                    break;
                }
            }
        }
        Ok(regions)
    }

    fn bels_at(&self, x: i32, y: i32) -> usize {
        *self.bels.at(x, y)
    }

    fn overfilled(&self, x: i32, y: i32) -> bool {
        *self.occupancy.at(x, y) > self.bels_at(x, y)
    }

    fn merge_regions(&mut self, merged: usize, mergee: usize) {
        let rect = self.regions[mergee].rect;
        for (x, y) in tiles_of(rect) {
            assert_eq!(
                *self.groups.at(x, y),
                Some(mergee),
                "tile ({x}, {y}) of a merged region belongs to another group"
            );
            *self.groups.at_mut(x, y) = Some(merged);
            self.regions[merged].cells += *self.occupancy.at(x, y);
            self.regions[merged].bels += self.bels_at(x, y);
        }
        self.regions[mergee].merged = true;
        self.grow_region(merged, rect);
    }

    fn grow_region(&mut self, id: usize, target: Rect) {
        let old = self.regions[id].rect;
        if covers(old, target) {
            return;
        }
        self.regions[id].rect = union(old, target);

        for x in self.regions[id].rect.x0..old.x0 {
            self.process_column(id, x);
        }
        for x in old.x1 + 1..=target.x1 {
            self.process_column(id, x);
        }
        for y in self.regions[id].rect.y0..old.y0 {
            self.process_row(id, y);
        }
        let mut y = old.y1 + 1;
        while y <= self.regions[id].rect.y1 {
            self.process_row(id, y);
            y += 1;
        }
    }

    /// Processing a tile can grow the region, so the end is read again at each step.
    fn process_column(&mut self, id: usize, x: i32) {
        let mut y = self.regions[id].rect.y0;
        while y <= self.regions[id].rect.y1 {
            self.process_location(id, x, y);
            y += 1;
        }
    }

    /// Processing a tile can grow the region, so the end is read again at each step.
    fn process_row(&mut self, id: usize, y: i32) {
        let mut x = self.regions[id].rect.x0;
        while x <= self.regions[id].rect.x1 {
            self.process_location(id, x, y);
            x += 1;
        }
    }

    fn process_location(&mut self, id: usize, x: i32, y: i32) {
        match *self.groups.at(x, y) {
            None => {
                self.regions[id].bels += self.bels_at(x, y);
                self.regions[id].cells += *self.occupancy.at(x, y);
            }
            Some(other) if other != id => self.merge_regions(id, other),
            Some(_) => {}
        }
        *self.groups.at_mut(x, y) = Some(id);
        let chain = *self.chain_extents.at(x, y);
        self.grow_region(id, chain);
    }

    fn find_overused_regions(&mut self) {
        let extent = self.model.extent;
        for x in 0..=extent.x {
            for y in 0..=extent.y {
                if self.groups.at(x, y).is_some() || !self.overfilled(x, y) {
                    continue;
                }
                let id = self.regions.len();
                *self.groups.at_mut(x, y) = Some(id);
                self.regions.push(SpreaderRegion {
                    rect: Rect::new(x, y, x, y),
                    cells: *self.occupancy.at(x, y),
                    bels: self.bels_at(x, y),
                    merged: false,
                });
                let mut expanded = true;
                while expanded {
                    expanded = false;
                    let r = self.regions[id].rect;
                    if r.x1 < extent.x && (r.y0..=r.y1).any(|ry| self.overfilled(r.x1 + 1, ry)) {
                        expanded = true;
                        self.grow_region(id, Rect::new(r.x0, r.y0, r.x1 + 1, r.y1));
                    }
                    let r = self.regions[id].rect;
                    if r.y1 < extent.y && (r.x0..=r.x1).any(|rx| self.overfilled(rx, r.y1 + 1)) {
                        expanded = true;
                        self.grow_region(id, Rect::new(r.x0, r.y0, r.x1, r.y1 + 1));
                    }
                }
            }
        }
    }

    fn grow_step(&mut self, id: usize, target: impl Fn(Rect) -> Option<Rect>) -> bool {
        match target(self.regions[id].rect) {
            Some(rect) => {
                self.grow_region(id, rect);
                true
            }
            None => false,
        }
    }

    fn expand_regions(&mut self, ctx: &Context) -> Result<(), PlacerError> {
        let extent = self.model.extent;
        let beta = self.beta;
        let mut overused: VecDeque<usize> = (0..self.regions.len())
            .filter(|&id| !self.regions[id].merged && self.regions[id].overused(beta))
            .collect();
        let grow_x: [fn(Rect, Tile) -> Option<Rect>; 2] = [
            |r, _| (r.x0 > 0).then(|| Rect::new(r.x0 - 1, r.y0, r.x1, r.y1)),
            |r, e| (r.x1 < e.x).then(|| Rect::new(r.x0, r.y0, r.x1 + 1, r.y1)),
        ];
        let grow_y: [fn(Rect, Tile) -> Option<Rect>; 2] = [
            |r, _| (r.y0 > 0).then(|| Rect::new(r.x0, r.y0 - 1, r.x1, r.y1)),
            |r, e| (r.y1 < e.y).then(|| Rect::new(r.x0, r.y0, r.x1, r.y1 + 1)),
        ];
        while let Some(id) = overused.pop_front() {
            if self.regions[id].merged {
                continue;
            }
            while self.regions[id].overused(beta) {
                let mut changed = false;
                for steps in [grow_x, grow_y] {
                    for step in steps {
                        if self.grow_step(id, |r| step(r, extent)) {
                            changed = true;
                            if !self.regions[id].overused(beta) {
                                break;
                            }
                        }
                    }
                }
                if !changed {
                    let r = self.regions[id];
                    if r.cells > r.bels {
                        return Err(PlacerError::PlacementFailed(format!(
                            "HeAP spreading could not expand region ({}, {}) |_> ({}, {}) of {} {} cells past its {} BELs; the device has too few {} BELs for the design",
                            r.rect.x0,
                            r.rect.y0,
                            r.rect.x1,
                            r.rect.y1,
                            r.cells,
                            ctx.name_of(self.bucket),
                            r.bels,
                            ctx.name_of(self.bucket),
                        )));
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    fn slice_bels(&self, axis: Axis, along: i32, rect: Rect) -> usize {
        let (lo, hi) = axis.across(rect);
        (lo..=hi)
            .map(|across| {
                let (x, y) = axis.tile(along, across);
                self.bels_at(x, y)
            })
            .sum()
    }

    fn rect_bels(&self, rect: Rect) -> usize {
        tiles_of(rect).map(|(x, y)| self.bels_at(x, y)).sum()
    }

    fn chain_span(&self, cell: usize, axis: Axis) -> i32 {
        self.cell_extents
            .get(&self.model.cells[cell].id)
            .map_or(1, |extent| {
                let (lo, hi) = axis.along(*extent);
                hi - lo + 1
            })
    }

    /// The first and last slice of `rect` along `axis` that hold a BEL.
    fn trimmed_span(&self, axis: Axis, rect: Rect) -> (i32, i32) {
        let (mut lo, mut hi) = axis.along(rect);
        let (first, last) = (lo, hi);
        while lo < last && self.slice_bels(axis, lo, rect) == 0 {
            lo += 1;
        }
        while hi > first && self.slice_bels(axis, hi, rect) == 0 {
            hi -= 1;
        }
        (lo, hi)
    }

    /// The first slice of `allowed` after which a cut leaves both sides closest in utilisation.
    fn balanced_cut(
        &self,
        axis: Axis,
        region: SpreaderRegion,
        slices: RangeInclusive<i32>,
        allowed: RangeInclusive<i32>,
        left_cells: usize,
        right_cells: usize,
    ) -> Option<i32> {
        let mut left_bels = 0usize;
        let mut right_bels = region.bels;
        let mut best_cut = None;
        let mut best_delta_u = f64::MAX;
        for i in slices {
            let slither = self.slice_bels(axis, i, region.rect);
            left_bels += slither;
            right_bels = right_bels
                .checked_sub(slither)
                .expect("a region's BEL count covers every slice inside it");
            if allowed.contains(&i) {
                let delta_u = (left_cells + right_cells) as f64
                    * (left_cells as f64 / left_bels.max(1) as f64
                        - right_cells as f64 / right_bels.max(1) as f64)
                        .abs();
                if delta_u < best_delta_u {
                    best_delta_u = delta_u;
                    best_cut = Some(i);
                }
            }
        }
        best_cut
    }

    fn cut_region(&mut self, id: usize, axis: Axis) -> Option<[usize; 2]> {
        let r = self.regions[id];
        let mut cut_cells: Vec<usize> = tiles_of(r.rect)
            .flat_map(|(x, y)| self.cells_at.at(x, y).iter().copied())
            .collect();
        let model = self.model;
        let size = |cell: usize| model.chain_size(cell);
        let total_cells: usize = cut_cells.iter().map(|&c| size(c)).sum();
        let raw = self.raw.on(axis);
        cut_cells.sort_by(|&a, &b| raw[a].total_cmp(&raw[b]));
        if cut_cells.len() < 2 {
            return None;
        }

        let mut pivot_cells = 0usize;
        let mut pivot = 0usize;
        for &cell in &cut_cells {
            pivot_cells += size(cell);
            if pivot_cells >= total_cells / 2 {
                break;
            }
            pivot += 1;
        }
        pivot = pivot.min(cut_cells.len() - 1);

        let (clearance_l, clearance_r) =
            cut_cells
                .iter()
                .enumerate()
                .fold((0, 0), |(left, right), (i, &cell)| {
                    let span = self.chain_span(cell, axis);
                    if i < pivot {
                        (left.max(span), right)
                    } else {
                        (left, right.max(span))
                    }
                });

        let (trimmed_l, trimmed_r) = self.trimmed_span(axis, r.rect);
        if trimmed_r - trimmed_l < clearance_l.max(clearance_r) {
            return None;
        }

        let mut left_cells: usize = cut_cells[..=pivot].iter().map(|&c| size(c)).sum();
        let mut right_cells: usize = cut_cells[pivot + 1..].iter().map(|&c| size(c)).sum();
        let allowed = trimmed_l + clearance_l - 1..=trimmed_r - clearance_r + 1;
        let best_cut = self.balanced_cut(
            axis,
            r,
            trimmed_l..=trimmed_r,
            allowed,
            left_cells,
            right_cells,
        )?;
        let (left_rect, right_rect) = axis.split(r.rect, best_cut);
        let left_bels = self.rect_bels(left_rect);
        let right_bels = self.rect_bels(right_rect);
        if left_bels == 0 || right_bels == 0 {
            return None;
        }

        let utilisation_delta = |left: usize, right: usize| {
            left as f64 / left_bels.max(1) as f64 - right as f64 / right_bels.max(1) as f64
        };
        while pivot > 0 && utilisation_delta(left_cells, right_cells) > 0.0 {
            let moved = size(cut_cells[pivot]);
            left_cells -= moved;
            right_cells += moved;
            pivot -= 1;
        }
        while pivot < cut_cells.len() - 1 && utilisation_delta(left_cells, right_cells) < 0.0 {
            let moved = size(cut_cells[pivot + 1]);
            left_cells += moved;
            right_cells -= moved;
            pivot += 1;
        }

        self.spread_binlerp(
            axis,
            &cut_cells[..],
            0..pivot + 1,
            f64::from(trimmed_l),
            f64::from(best_cut),
        );
        self.spread_binlerp(
            axis,
            &cut_cells[..],
            pivot + 1..cut_cells.len(),
            f64::from(best_cut + 1),
            f64::from(trimmed_r),
        );

        for (x, y) in tiles_of(r.rect) {
            self.cells_at.at_mut(x, y).clear();
        }
        for &cell in &cut_cells {
            let tile = Tile {
                x: (self.raw.x[cell] as i32).clamp(r.rect.x0, r.rect.x1),
                y: (self.raw.y[cell] as i32).clamp(r.rect.y0, r.rect.y1),
            };
            self.tiles[cell] = tile;
            self.cells_at.at_mut(tile.x, tile.y).push(cell);
        }

        let halves = [
            (left_rect, left_cells, left_bels),
            (right_rect, right_cells, right_bels),
        ];
        Some(halves.map(|(rect, cells, bels)| {
            let half = self.regions.len();
            self.regions.push(SpreaderRegion {
                rect,
                cells,
                bels,
                merged: false,
            });
            for (x, y) in tiles_of(rect) {
                *self.groups.at_mut(x, y) = Some(half);
            }
            half
        }))
    }

    fn spread_binlerp(
        &mut self,
        axis: Axis,
        cut_cells: &[usize],
        cells: std::ops::Range<usize>,
        area_l: f64,
        area_r: f64,
    ) {
        let n = cells.len();
        let model = self.model;
        let raw = self.raw.on(axis);
        if n <= 2 {
            for i in cells {
                raw[cut_cells[i]] = area_l + i as f64 * ((area_r - area_l) / n as f64);
            }
            return;
        }
        let k = n.min(10);
        let mut bin_bounds = vec![(cells.start, area_l)];
        bin_bounds.extend((1..k).map(|i| {
            let area = area_l + ((area_r - area_l + 0.99) * i as f64) / k as f64;
            (cells.start + (n * i) / k, area)
        }));
        bin_bounds.push((cells.end, area_r + 0.99));
        for bin in bin_bounds.windows(2) {
            let ((first, area_lo), (end, area_hi)) = (bin[0], bin[1]);
            let orig_left = raw[cut_cells[first]];
            let orig_right = raw[cut_cells[end - 1]];
            let orig_span = (orig_right - orig_left).max(0.00001);
            for &cell in &cut_cells[first..end] {
                let pos = raw[cell];
                assert!(
                    pos >= orig_left && pos <= orig_right,
                    "cut cells are sorted along the cut axis"
                );
                let (lo, hi) = match model.cells[cell].bounds.map(|rect| axis.along(rect)) {
                    Some((limit_lo, limit_hi)) => {
                        let limit = |v: f64| v.min(f64::from(limit_hi)).max(f64::from(limit_lo));
                        (limit(area_lo), limit(area_hi))
                    }
                    None => (area_lo, area_hi),
                };
                raw[cell] = lo + (hi - lo) / orig_span * (pos - orig_left);
            }
        }
    }
}
