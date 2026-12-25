//! Legality trackers for DCD moves: which tiles a cell may occupy, and how many
//! shared output-mux slots each tile has left.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use rustc_hash::{FxHashMap, FxHashSet};

use super::network::Tile;
use super::positions::Positions;
use super::report::mean;
use crate::chipdb::{BelId, WireId};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, PortType};
use crate::placer::type_aware::TypeAwarePlacement;

/// Per-bucket bitmask answering `is_valid(cell, tile)` in O(1). Validity depends
/// only on a cell's bucket; a per-cell bitset would cost
/// `n_cells * width * height` bits.
pub(super) struct CellValidityMask {
    width: i32,
    height: i32,
    /// Bit `y * width + x` is set iff the bucket may occupy that tile.
    bucket_masks: Vec<Vec<u64>>,
    /// Index into `bucket_masks`.
    cell_bucket: Vec<u32>,
}

impl CellValidityMask {
    /// `cell_ids[i]` is the cell at placer index `i`.
    pub(super) fn build(
        ctx: &Context,
        cell_ids: &[CellId],
        type_aware: &TypeAwarePlacement,
        width: i32,
        height: i32,
    ) -> Self {
        let mut bucket_index: FxHashMap<IdString, u32> = FxHashMap::default();
        let mut bucket_masks = Vec::new();
        let cell_bucket: Vec<u32> = cell_ids
            .iter()
            .map(|&cell_id| {
                let bucket = ctx.resolve_bucket(ctx.design.cell(cell_id).cell_type);
                *bucket_index.entry(bucket).or_insert_with(|| {
                    bucket_masks.push(bucket_mask(type_aware, bucket, width, height));
                    bucket_masks.len() as u32 - 1
                })
            })
            .collect();

        let valid_tiles: Vec<u32> = bucket_masks
            .iter()
            .map(|mask| mask.iter().map(|word| word.count_ones()).sum())
            .collect();
        let per_cell = || cell_bucket.iter().map(|&b| valid_tiles[b as usize]);
        log::info!(
            "CellValidityMask: {} cells, {width}x{height} grid, {} bucket masks, per-cell valid positions: min={} avg={:.1} max={}, cells with none={}",
            cell_ids.len(),
            bucket_masks.len(),
            per_cell().min().unwrap_or(0),
            mean(per_cell().map(f64::from).sum(), cell_ids.len()),
            per_cell().max().unwrap_or(0),
            per_cell().filter(|&tiles| tiles == 0).count(),
        );
        Self {
            width,
            height,
            bucket_masks,
            cell_bucket,
        }
    }

    /// Isolates the objective from arch legality.
    #[cfg(test)]
    pub(super) fn all_valid(n_cells: usize, width: i32, height: i32) -> Self {
        Self {
            width,
            height,
            bucket_masks: vec![vec![u64::MAX; mask_words(width, height)]],
            cell_bucket: vec![0; n_cells],
        }
    }

    /// Tiles outside the grid are invalid.
    #[inline]
    pub(super) fn is_valid(&self, cell_idx: usize, (x, y): Tile) -> bool {
        let in_grid = (0..self.width).contains(&x) && (0..self.height).contains(&y);
        in_grid
            && self.cell_bucket.get(cell_idx).is_some_and(|&bucket| {
                let (word, bit) = mask_bit(self.width, x, y);
                self.bucket_masks[bucket as usize][word] & bit != 0
            })
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let masks = self.bucket_masks.iter().map(|mask| mask.capacity() * 8);
        masks.sum::<usize>() + self.cell_bucket.capacity() * 4
    }
}

fn mask_words(width: i32, height: i32) -> usize {
    (width as usize * height as usize).div_ceil(64)
}

/// The mask word of a tile and its bit within that word.
fn mask_bit(width: i32, x: i32, y: i32) -> (usize, u64) {
    let bit = y as usize * width as usize + x as usize;
    (bit >> 6, 1 << (bit & 63))
}

/// All zeros for a bucket with no valid tile.
fn bucket_mask(
    type_aware: &TypeAwarePlacement,
    bucket: IdString,
    width: i32,
    height: i32,
) -> Vec<u64> {
    let mut mask = vec![0u64; mask_words(width, height)];
    let columns = type_aware.valid_ys.get(&bucket).into_iter().flatten();
    for (&x, ys) in columns.filter(|(&x, _)| (0..width).contains(&x)) {
        for y in ys.iter().map(|y| y.round() as i32) {
            if (0..height).contains(&y) {
                let (word, bit) = mask_bit(width, x, y);
                mask[word] |= bit;
            }
        }
    }
    mask
}

struct TileSlots {
    /// Distinct output-mux slots.
    capacity: u32,
    /// Cells with external fanout.
    used: AtomicU32,
    /// Rejected commits since the last drain.
    rejected: AtomicU32,
}

/// Per-tile count of cells with external fanout against the tile's distinct
/// output-mux slots: the xc7 slice shares an output mux between a LUT and its
/// FF, so a tile with N BELs may drive fewer than N external nets. `try_commit`
/// is the hard gate before a cell moves.
pub(super) struct MuxSlotTracker {
    /// Keys are frozen after build, so concurrent access only touches the atomics.
    tiles: FxHashMap<Tile, TileSlots>,
    drives_external: Vec<bool>,
    rejected: AtomicU64,
}

impl MuxSlotTracker {
    /// Every tile starts empty; call `seed_positions` after.
    pub(super) fn build(ctx: &Context, cell_ids: &[CellId]) -> Self {
        let active_buckets: FxHashSet<IdString> = cell_ids
            .iter()
            .map(|&cell_id| ctx.resolve_bucket(ctx.design.cell(cell_id).cell_type))
            .collect();
        let mut output_roots: FxHashMap<Tile, FxHashSet<WireId>> = FxHashMap::default();
        for &bucket in &active_buckets {
            for bel in ctx.bels_for_bucket(bucket) {
                let loc = bel.loc();
                output_roots
                    .entry((loc.x, loc.y))
                    .or_default()
                    .extend(output_wires(ctx, bel.id()));
            }
        }
        let tiles: FxHashMap<Tile, TileSlots> = output_roots
            .into_iter()
            .filter(|(_, roots)| !roots.is_empty())
            .map(|(tile, roots)| {
                let slots = TileSlots {
                    capacity: roots.len() as u32,
                    used: AtomicU32::new(0),
                    rejected: AtomicU32::new(0),
                };
                (tile, slots)
            })
            .collect();
        let drives_external: Vec<bool> = cell_ids
            .iter()
            .map(|&cell_id| cell_drives_external(ctx, cell_id))
            .collect();

        let bucket_names: Vec<&str> = active_buckets.iter().map(|&b| ctx.name_of(b)).collect();
        log::info!(
            "MuxSlotTracker: {} cells ({} with external fanout), {} tiles, total_cap={}, active_buckets=[{}]",
            cell_ids.len(),
            drives_external.iter().filter(|&&drives| drives).count(),
            tiles.len(),
            tiles.values().map(|slots| slots.capacity).sum::<u32>(),
            bucket_names.join(","),
        );
        Self {
            tiles,
            drives_external,
            rejected: AtomicU64::new(0),
        }
    }

    /// Cells on tiles without output-mux slots stay untracked; nothing can be
    /// committed there.
    pub(super) fn seed_positions(&self, positions: &Positions) {
        for slots in self.tiles.values() {
            slots.used.store(0, Ordering::Relaxed);
        }
        for cell_idx in (0..positions.len()).filter(|&ci| self.drives_external[ci]) {
            if let Some(slots) = self.tiles.get(&positions.tile(cell_idx)) {
                slots.used.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub(super) fn drives_external(&self, cell_idx: usize) -> bool {
        self.drives_external.get(cell_idx).copied().unwrap_or(false)
    }

    #[inline]
    fn needs_no_slot(&self, cell_idx: usize, from: Tile, to: Tile) -> bool {
        !self.drives_external(cell_idx) || from == to
    }

    /// Racy pre-check against the live counter to prune full destinations;
    /// `try_commit` is authoritative.
    #[inline]
    pub(super) fn would_fit(&self, cell_idx: usize, from: Tile, to: Tile) -> bool {
        self.needs_no_slot(cell_idx, from, to)
            || self
                .tiles
                .get(&to)
                .is_some_and(|slots| slots.used.load(Ordering::Relaxed) < slots.capacity)
    }

    /// Commits through CAS, so a tile never exceeds its capacity from any number
    /// of threads. Same-tile moves always succeed.
    pub(super) fn try_commit(&self, cell_idx: usize, from: Tile, to: Tile) -> bool {
        if self.needs_no_slot(cell_idx, from, to) {
            return true;
        }
        let destination = self.tiles.get(&to);
        let took_slot = destination.is_some_and(|slots| {
            slots
                .used
                .try_update(Ordering::AcqRel, Ordering::Relaxed, |used| {
                    (used < slots.capacity).then_some(used + 1)
                })
                .is_ok()
        });
        if !took_slot {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            if let Some(slots) = destination {
                slots.rejected.fetch_add(1, Ordering::Relaxed);
            }
            return false;
        }
        if let Some(slots) = self.tiles.get(&from) {
            let used = slots.used.fetch_sub(1, Ordering::AcqRel);
            assert!(
                used > 0,
                "cell {cell_idx} leaves {from:?}, where no slot is in use. \
                 Seed the tracker from the positions the sweeps move."
            );
        }
        true
    }

    pub(super) fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// Drains each tile's rejection count into
    /// `pressure[node] = decay * pressure[node] + step * rejected[tile]`.
    /// Returns the total drained.
    pub(super) fn drain_rejection_pressure(
        &self,
        decay: f64,
        step: f64,
        pressure: &mut [f64],
        width: i32,
    ) -> u64 {
        for p in pressure.iter_mut() {
            *p *= decay;
        }
        let mut total = 0u64;
        for (&(x, y), slots) in &self.tiles {
            let rejected = slots.rejected.swap(0, Ordering::Relaxed);
            if rejected > 0 {
                total += u64::from(rejected);
                pressure[(y * width + x) as usize] += step * f64::from(rejected);
            }
        }
        total
    }

    pub(super) fn is_legal(&self) -> bool {
        self.tiles
            .values()
            .all(|slots| slots.used.load(Ordering::Relaxed) <= slots.capacity)
    }

    pub(super) fn report(&self, label: &str) {
        let mut tiles_by_capacity: BTreeMap<u32, usize> = BTreeMap::new();
        let (mut populated, mut overflowing, mut at_capacity, mut peak_excess) = (0, 0, 0, 0);
        for slots in self.tiles.values() {
            *tiles_by_capacity.entry(slots.capacity).or_default() += 1;
            let used = slots.used.load(Ordering::Relaxed);
            populated += used;
            overflowing += usize::from(used > slots.capacity);
            at_capacity += usize::from(used == slots.capacity);
            peak_excess = peak_excess.max(used.saturating_sub(slots.capacity));
        }
        log::info!(
            "MuxSlotTracker[{label}]: populated_cells={populated}, overflow_tiles={overflowing}, at_cap_tiles={at_capacity}, peak_excess={peak_excess}, tiles_by_capacity={tiles_by_capacity:?}",
        );
    }
}

/// Canonical wires of the BEL's output pins; pins that share one share a mux slot.
fn output_wires(ctx: &Context, bel: BelId) -> impl Iterator<Item = WireId> + '_ {
    const OUTPUT_PIN: i32 = 1;
    ctx.chipdb()
        .bel_info(bel)
        .pins
        .get()
        .iter()
        .filter(|pin| pin.dir() == OUTPUT_PIN)
        .map(move |pin| {
            ctx.chipdb()
                .canonical_wire(WireId::new(bel.tile(), pin.wire()))
        })
}

/// True iff an output port drives a live net with a user.
fn cell_drives_external(ctx: &Context, cell_id: CellId) -> bool {
    ctx.design.cell(cell_id).ports().values().any(|port| {
        matches!(port.port_type(), PortType::Out | PortType::InOut)
            && port.net().is_some_and(|net_id| {
                let net = ctx.net(net_id);
                net.is_alive() && net.num_users() > 0
            })
    })
}

#[cfg(test)]
mod tests {
    use super::CellValidityMask;

    /// Validity is per bucket, so storage must not grow with the cell count
    /// beyond one u32 index per cell.
    #[rstest::rstest]
    #[case(10, 10_000)]
    #[case(100, 100_000)]
    fn storage_does_not_scale_with_cell_count(#[case] small: usize, #[case] large: usize) {
        const W: i32 = 311;
        const H: i32 = 223;
        let small_bytes = CellValidityMask::all_valid(small, W, H).heap_bytes();
        let large_bytes = CellValidityMask::all_valid(large, W, H).heap_bytes();
        assert_eq!(large_bytes - small_bytes, (large - small) * 4);

        let per_cell_bitset = large * (W as usize) * (H as usize) / 8;
        assert!(
            large_bytes < per_cell_bitset / 1000,
            "storage {large_bytes} is within 1000x of the per-cell bitset {per_cell_bitset}"
        );
    }

    #[test]
    fn all_valid_accepts_in_bounds_and_rejects_outside() {
        const W: i32 = 8;
        const H: i32 = 5;
        const CELLS: usize = 4;
        let mask = CellValidityMask::all_valid(CELLS, W, H);
        for cell in 0..CELLS {
            for y in 0..H {
                for x in 0..W {
                    assert!(mask.is_valid(cell, (x, y)), "cell {cell} at ({x},{y})");
                }
            }
        }
        for tile in [(-1, 0), (0, -1), (W, 0), (0, H)] {
            assert!(!mask.is_valid(0, tile), "out of bounds {tile:?}");
        }
        assert!(!mask.is_valid(CELLS, (0, 0)), "cell index past the end");
    }
}
