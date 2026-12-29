//! Type-aware snap legalization: snap each cell to a compatible tile, spread
//! overcrowded tiles, then bind BELs at the snapped positions.

use crate::chipdb::BelId;
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::type_aware::TypeAwarePlacement;
use crate::placer::PlacerError;

use rustc_hash::{FxHashMap, FxHashSet};

use super::common::{
    bind_cluster, distance_sq, manhattan_ring, unbind_movable_cells, ClusterShape, PinOwnership,
    MAX_SEARCH_RADIUS,
};

type BucketTile = (IdString, i32, i32);

/// One tile per cell, each compatible with the cell's bucket and within its capacity.
pub(super) struct SnappedCells {
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    buckets: Vec<IdString>,
}

impl SnappedCells {
    fn tile(&self, i: usize) -> BucketTile {
        let (x, y) = (self.x[i].round() as i32, self.y[i].round() as i32);
        (self.buckets[i], x, y)
    }
}

/// Snap to compatible tiles and spread overflow without binding any BEL.
pub(super) fn snap_to_tiles(
    ctx: &Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
    type_aware: &TypeAwarePlacement,
) -> SnappedCells {
    let buckets: Vec<IdString> = cells
        .iter()
        .map(|&cell| ctx.resolve_bucket(ctx.design.cell(cell).cell_type))
        .collect();
    let mut snapped = SnappedCells {
        x: cell_x.to_vec(),
        y: cell_y.to_vec(),
        buckets,
    };
    for i in 0..cells.len() {
        let bucket = snapped.buckets[i];
        snapped.x[i] = type_aware.snap_x(bucket, cell_x[i]);
        snapped.y[i] = type_aware.snap_y(bucket, snapped.x[i] as i32, cell_y[i]);
    }
    let spread = spread_overcrowded(ctx, cells, type_aware, &mut snapped);
    log::info!("  Snap: moved {spread} cells off full tiles");
    snapped
}

pub(super) fn legalize_snap(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    let started = std::time::Instant::now();
    let type_aware = TypeAwarePlacement::build(ctx, 0, 0);
    let snapped = snap_to_tiles(ctx, cells, cell_x, cell_y, &type_aware);
    unbind_movable_cells(ctx, cells);

    let mut ownership = PinOwnership::of_bound_cells(ctx);
    let mut free_bels: FxHashMap<BucketTile, Vec<BelId>> = FxHashMap::default();
    let buckets: FxHashSet<IdString> = snapped.buckets.iter().copied().collect();
    for bucket in buckets {
        for bel in ctx.bels_for_bucket(bucket).filter(|b| b.is_available()) {
            let loc = bel.loc();
            let tile = free_bels.entry((bucket, loc.x, loc.y)).or_default();
            tile.push(bel.id());
        }
    }

    let shapes: Vec<ClusterShape> = cells
        .iter()
        .map(|&cell| ClusterShape::of(ctx, cell))
        .collect();
    let (with_children, lone): (Vec<usize>, Vec<usize>) =
        (0..cells.len()).partition(|&i| shapes[i].has_children());

    let mut shared_mux_rejects = 0u64;
    let mut total_displacement = 0.0;
    for i in with_children.into_iter().chain(lone) {
        let (bucket, tx, ty) = snapped.tile(i);
        let mut take_legal_bel = |(dx, dy)| {
            let (x, y) = (tx + dx, ty + dy);
            let bels = free_bels.get_mut(&(bucket, x, y))?;
            let legal = bels.iter().position(|&bel| {
                if !ctx.bel(bel).is_available() {
                    return false;
                }
                let fits = shapes[i].fits(ctx, &ownership, bel);
                shared_mux_rejects += u64::from(!fits);
                fits
            })?;
            Some((bels.swap_remove(legal), x, y))
        };
        let found = (0..=MAX_SEARCH_RADIUS)
            .flat_map(manhattan_ring)
            .find_map(&mut take_legal_bel);
        let Some((bel, x, y)) = found else {
            return Err(PlacerError::NoBelsAvailable(format!(
                "{} at ({tx}, {ty}) (shared-mux rejections: {shared_mux_rejects})",
                ctx.name_of(bucket),
            )));
        };
        total_displacement += distance_sq(x, y, cell_x[i], cell_y[i]);
        let bound = bind_cluster(ctx, cells[i], bel, PlaceStrength::Placer)?;
        ownership.record_all(ctx, &bound);
    }

    log::info!(
        "Snap legalize: {} cells, rms_disp={:.1}, shared_mux_rejects={shared_mux_rejects}, {}ms",
        cells.len(),
        (total_displacement / cells.len().max(1) as f64).sqrt(),
        started.elapsed().as_millis(),
    );
    Ok(total_displacement)
}

/// Average position of the other pins on each cell's nets, or the cell's own position
/// when it shares no net. Fixed cells anchor at their BEL, clustered children at their
/// root plus offset.
fn pin_centroids(ctx: &Context, cells: &[CellId], snapped: &SnappedCells) -> Vec<(f64, f64)> {
    let index_of: FxHashMap<CellId, usize> =
        cells.iter().enumerate().map(|(i, &c)| (c, i)).collect();

    let pin_pos = |cell_id: CellId| -> Option<(f64, f64)> {
        let cell = ctx.design.cell(cell_id);
        if let Some(&i) = index_of.get(&cell_id) {
            return Some((snapped.x[i], snapped.y[i]));
        }
        if let Some(&i) = cell.cluster.and_then(|root| index_of.get(&root)) {
            return Some((
                snapped.x[i] + f64::from(cell.constr_x),
                snapped.y[i] + f64::from(cell.constr_y),
            ));
        }
        let loc = ctx.cell_loc(cell_id)?;
        Some((f64::from(loc.x), f64::from(loc.y)))
    };

    let mut sums = vec![(0.0f64, 0.0f64, 0u32); cells.len()];
    let mut pins: Vec<(CellId, f64, f64)> = Vec::new();
    for (_, net) in ctx.design.iter_alive_nets() {
        if net.users().is_empty() {
            continue;
        }
        let users = net.users().iter().filter(|user| user.is_valid());
        let pin_cells = net.driver().into_iter().chain(users.copied());
        pins.clear();
        pins.extend(pin_cells.filter_map(|pin| {
            let (x, y) = pin_pos(pin.cell)?;
            Some((pin.cell, x, y))
        }));
        if pins.len() < 2 {
            continue;
        }

        let net_x: f64 = pins.iter().map(|&(_, x, _)| x).sum();
        let net_y: f64 = pins.iter().map(|&(_, _, y)| y).sum();
        for &(cell, x, y) in &pins {
            if let Some(&i) = index_of.get(&cell) {
                let (sum_x, sum_y, count) = &mut sums[i];
                *sum_x += net_x - x;
                *sum_y += net_y - y;
                *count += pins.len() as u32 - 1;
            }
        }
    }

    sums.into_iter()
        .enumerate()
        .map(|(i, (x, y, count))| match count {
            0 => (snapped.x[i], snapped.y[i]),
            _ => (x / f64::from(count), y / f64::from(count)),
        })
        .collect()
}

/// Each over-capacity (bucket, tile) keeps the cells whose pin centroid is closest and
/// evicts the rest. An evicted cell takes the free slot nearest its centroid on the
/// first ring around the tile, which bounds displacement. Returns the cells moved.
fn spread_overcrowded(
    ctx: &Context,
    cells: &[CellId],
    type_aware: &TypeAwarePlacement,
    snapped: &mut SnappedCells,
) -> usize {
    let centroids = pin_centroids(ctx, cells, snapped);

    let mut piles: FxHashMap<BucketTile, Vec<usize>> = FxHashMap::default();
    for i in 0..cells.len() {
        piles.entry(snapped.tile(i)).or_default().push(i);
    }
    let mut piles: Vec<(BucketTile, Vec<usize>)> = piles.into_iter().collect();
    piles.sort_by_key(|(_, pile)| std::cmp::Reverse(pile.len()));

    let mut free_slots: FxHashMap<BucketTile, u32> = FxHashMap::default();
    for (&bucket, capacities) in &type_aware.tile_capacity {
        for (&(x, y), &capacity) in capacities {
            free_slots.insert((bucket, x, y), capacity);
        }
    }

    let mut moved = 0;
    for (tile, mut pile) in piles {
        let capacity = free_slots.get(&tile).copied().unwrap_or(0);
        let kept = pile.len().min(capacity as usize);
        free_slots.insert(tile, capacity - kept as u32);
        if kept == pile.len() {
            continue;
        }

        let (bucket, tx, ty) = tile;
        let centroid_dist = |i: usize, x: i32, y: i32| {
            let (cx, cy) = centroids[i];
            distance_sq(x, y, cx, cy)
        };
        pile.sort_by(|&a, &b| centroid_dist(a, tx, ty).total_cmp(&centroid_dist(b, tx, ty)));
        for &i in &pile[kept..] {
            let nearest_free = (1..=MAX_SEARCH_RADIUS).find_map(|radius| {
                manhattan_ring(radius)
                    .map(|(dx, dy)| (tx + dx, ty + dy))
                    .filter(|&(x, y)| free_slots.get(&(bucket, x, y)).is_some_and(|&n| n > 0))
                    .min_by(|&(ax, ay), &(bx, by)| {
                        centroid_dist(i, ax, ay).total_cmp(&centroid_dist(i, bx, by))
                    })
            });
            let Some((x, y)) = nearest_free else {
                continue;
            };
            *free_slots
                .get_mut(&(bucket, x, y))
                .expect("the slot was just found") -= 1;
            snapped.x[i] = f64::from(x);
            snapped.y[i] = f64::from(y);
            moved += 1;
        }
    }
    moved
}
