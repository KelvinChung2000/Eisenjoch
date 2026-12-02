//! Legality trackers for DCD moves: which tiles a cell may occupy, and how many
//! shared output-mux slots each tile has left.

use crate::chipdb::{BelId, WireId};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, PortType};
use crate::placer::type_aware::TypeAwarePlacement;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

// ---------------------------------------------------------------------------
// Cell-validity mask: O(1) "is cell `ci` allowed at `(gx, gy)`?" lookup
// ---------------------------------------------------------------------------

/// Bit-packed per-cell validity overlay on top of `TypeAwarePlacement`.
///
/// Every placer needs to check whether a given cell can legally land at a
/// specific grid position before evaluating its cost. This struct answers that
/// in O(1). It is a static pre-computation derived from `TypeAwarePlacement`:
/// `is_valid(ci, gx, gy)` is true iff `(gx, gy)` is a valid position for the
/// bucket of cell `cell_ids[ci]`.
///
/// Validity depends only on a cell's *bucket*, never on the cell, so one mask
/// is stored per distinct bucket and cells index into it. A per-cell bitset
/// costs `n_cells * width * height` bits -- 634 MB on FPGA01 (76660 cells,
/// 311x223), which is a single 8.7 KB mask duplicated 76660 times. Per bucket
/// the same information is `n_buckets * width * height` bits plus 4 bytes per
/// cell: ~320 KB for the same design (measured: 634 MB -> 0.3 MB).
pub struct CellValidityMask {
    width: i32,
    height: i32,
    n_cells: usize,
    /// One bitmask per distinct bucket. Bit `gy*W + gx` is set iff the bucket
    /// may occupy that position.
    bucket_masks: Vec<Vec<u64>>,
    /// `cell_bucket[ci]` indexes `bucket_masks`. `u32::MAX` means the cell has
    /// no valid position at all (not in the type-aware tables).
    cell_bucket: Vec<u32>,
}

impl CellValidityMask {
    /// Build from an already-constructed `TypeAwarePlacement`. For each cell i,
    /// resolve its bucket, then mark every (gx, gy) in
    /// `valid_xs[bucket] × valid_ys[bucket][gx]` as allowed.
    ///
    /// `cell_ids[i]` must correspond to the cell referred to by index `i` in
    /// the placer's cell arrays (e.g. `idx_to_cell`). Fixed cells should still
    /// appear in `cell_ids`; the mask will simply encode their single allowed
    /// position via `TypeAwarePlacement` (or mark nothing if they are not in
    /// the type-aware tables — they are never queried).
    pub fn build(
        ctx: &Context,
        cell_ids: &[CellId],
        type_aware: &TypeAwarePlacement,
        width: i32,
        height: i32,
    ) -> Self {
        let n_cells = cell_ids.len();
        let bits_per_cell = (width as usize) * (height as usize);
        let words_per_mask = bits_per_cell.div_ceil(64);

        let mut bucket_masks: Vec<Vec<u64>> = Vec::new();
        let mut bucket_counts: Vec<usize> = Vec::new();
        let mut bucket_index: FxHashMap<IdString, u32> = FxHashMap::default();
        let mut cell_bucket = vec![u32::MAX; n_cells];

        for (ci, &cell_id) in cell_ids.iter().enumerate() {
            let bucket = ctx.resolve_bucket(ctx.design.cell(cell_id).cell_type);
            if let Some(&bi) = bucket_index.get(&bucket) {
                cell_bucket[ci] = bi;
                continue;
            }

            let xs = match type_aware.valid_xs.get(&bucket) {
                Some(xs) if !xs.is_empty() => xs,
                // no valid positions (e.g. fixed/non-placeable); leave unmapped
                _ => continue,
            };
            let Some(ys_map) = type_aware.valid_ys.get(&bucket) else {
                continue;
            };

            let mut mask = vec![0u64; words_per_mask];
            let mut set_count = 0usize;
            for &xf in xs {
                let gx = xf.round() as i32;
                if gx < 0 || gx >= width {
                    continue;
                }
                let Some(ys) = ys_map.get(&gx) else { continue };
                for &yf in ys {
                    let gy = yf.round() as i32;
                    if gy < 0 || gy >= height {
                        continue;
                    }
                    let bit = (gy as usize) * (width as usize) + (gx as usize);
                    mask[bit >> 6] |= 1u64 << (bit & 63);
                    set_count += 1;
                }
            }

            let bi = bucket_masks.len() as u32;
            bucket_masks.push(mask);
            bucket_counts.push(set_count);
            bucket_index.insert(bucket, bi);
            cell_bucket[ci] = bi;
        }

        let n_unmapped_cells = cell_bucket.iter().filter(|&&b| b == u32::MAX).count();

        let counts = |ci: usize| -> usize {
            let b = cell_bucket[ci];
            if b == u32::MAX {
                0
            } else {
                bucket_counts[b as usize]
            }
        };
        let min_set = (0..n_cells).map(counts).min().unwrap_or(0);
        let max_set = (0..n_cells).map(counts).max().unwrap_or(0);
        let avg_set: f64 = (0..n_cells).map(counts).sum::<usize>() as f64 / n_cells.max(1) as f64;
        eprintln!(
            "CellValidityMask: {} cells, {}x{} grid, {} bucket masks, per-cell valid positions: min={} avg={:.1} max={}, unmapped cells={}",
            n_cells, width, height, bucket_masks.len(), min_set, avg_set, max_set, n_unmapped_cells,
        );

        Self {
            width,
            height,
            n_cells,
            bucket_masks,
            cell_bucket,
        }
    }

    /// O(1) check. Returns false for out-of-bounds or invalid-for-cell positions.
    #[inline(always)]
    /// Mask that permits every cell at every location. Used by cost-model
    /// tests and probes that want to isolate the objective from arch
    /// legality; production callers build from a `TypeAwarePlacement`.
    pub fn all_valid(n_cells: usize, width: i32, height: i32) -> Self {
        let words = ((width as usize) * (height as usize)).div_ceil(64).max(1);
        Self {
            width,
            height,
            n_cells,
            bucket_masks: vec![vec![u64::MAX; words]],
            cell_bucket: vec![0u32; n_cells],
        }
    }

    pub fn is_valid(&self, cell_idx: usize, gx: i32, gy: i32) -> bool {
        if cell_idx >= self.n_cells {
            return false;
        }
        if gx < 0 || gy < 0 || gx >= self.width || gy >= self.height {
            return false;
        }
        let bucket = self.cell_bucket[cell_idx];
        if bucket == u32::MAX {
            return false;
        }
        let bit = (gy as usize) * (self.width as usize) + (gx as usize);
        let word = self.bucket_masks[bucket as usize][bit >> 6];
        ((word >> (bit & 63)) & 1) == 1
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// Heap bytes held by the bitset. Diagnostic only.
    pub fn heap_bytes(&self) -> usize {
        self.bucket_masks
            .iter()
            .map(|m| m.capacity() * 8)
            .sum::<usize>()
            + self.cell_bucket.capacity() * 4
    }

    pub fn n_cells(&self) -> usize {
        self.n_cells
    }
}

// ---------------------------------------------------------------------------
// Runtime mux-slot tracker: enforce shared-output-mux capacity during DCD
// ---------------------------------------------------------------------------

/// Live per-tile tracker of how many cells with external fanout occupy each
/// tile, versus how many output-mux slots the silicon actually provides.
///
/// The xc7 slice physically shares one output multiplexer between a LUT and
/// its paired FF (and similar sharing across halfslices), so a tile that has
/// N raw BELs may only support K < N cells driving distinct external nets.
///
/// Capacity is derived from the chipdb: for each physical tile, count the
/// distinct routing-node roots among every output pin of every BEL in the
/// tile. Tiles without sharing (IOB, BUFG, BRAM) end up with capacity equal
/// to raw BEL count.
///
/// The tracker exposes `try_commit` — a hard runtime gate that the placer
/// calls right before mutating `cell_x[ci] / cell_y[ci]`. If the destination
/// tile is full, the move is rejected and the cell stays at its current
/// position; next sweep will re-propose.
pub struct MuxSlotTracker {
    /// Per (gx, gy): number of distinct output-mux slots.
    capacity: FxHashMap<(i32, i32), u32>,
    /// Per (gx, gy): current count of placed cells with external fanout.
    /// Pre-populated at build time with an `AtomicU32::new(0)` entry for every
    /// capacity-positive tile. The map's key set is frozen after build, so
    /// concurrent readers/mutators only touch the inner atomics — no locking.
    used: FxHashMap<(i32, i32), AtomicU32>,
    /// Per (gx, gy): rejection events accrued since the last drain. Used to
    /// build the Lagrangian-multiplier pressure field that the placer reads
    /// via `dist_cache.tile_pressure`. Same key set as `capacity`/`used`, so
    /// no concurrent insertions — only atomic increments.
    rejected_per_tile: FxHashMap<(i32, i32), AtomicU32>,
    /// Per cell index: does this cell drive at least one live, user-owned net?
    drives_external: Vec<bool>,
    /// Rejection counter for diagnostics.
    rejected: AtomicU64,
    /// Grid origin offset — physical (loc.x, loc.y) maps to (loc.x - x0, loc.y - y0).
    x0: i32,
    y0: i32,
}

impl MuxSlotTracker {
    /// Build the tracker. Walks every tile and counts distinct output-node
    /// roots; classifies each cell in `cell_ids` by whether it drives
    /// external fanout. `used` is zeroed — call `seed_positions` after.
    pub fn build(ctx: &Context, cell_ids: &[CellId], x0: i32, y0: i32) -> Self {
        let t = std::time::Instant::now();

        // Gather the active placement buckets from the movable-cell set.
        // Then use `bels_for_bucket` as the authoritative enumeration of
        // placeable BELs per bucket — that's what the legalizer uses and
        // accounts for cell_type_aliases / bucket resolution.
        let mut active_buckets: FxHashSet<IdString> = FxHashSet::default();
        for &cid in cell_ids {
            active_buckets.insert(ctx.resolve_bucket(ctx.design.cell(cid).cell_type));
        }

        // For each active bucket, walk its BELs; group by physical tile and
        // record the BEL ids. This mirrors what `TypeAwarePlacement` does
        // for capacity, but keeps the BEL list available so we can look up
        // output-pin wires.
        let mut bels_per_tile: FxHashMap<(i32, i32), Vec<BelId>> = FxHashMap::default();
        for &bucket in &active_buckets {
            for bel in ctx.bels_for_bucket(bucket) {
                let loc = bel.loc();
                bels_per_tile
                    .entry((loc.x - x0, loc.y - y0))
                    .or_default()
                    .push(bel.id());
            }
        }

        // Capacity[tile] = count of distinct output-node roots among the
        // output pins of active-bucket BELs in that tile.
        let mut capacity: FxHashMap<(i32, i32), u32> = FxHashMap::default();
        for (&tile_key, bels) in &bels_per_tile {
            let mut roots: FxHashSet<WireId> = FxHashSet::default();
            for &bel_id in bels {
                let bel_info = ctx.chipdb().bel_info(bel_id);
                for pin in bel_info.pins.get() {
                    if pin.dir() != 1 {
                        continue;
                    }
                    let wire = WireId::new(bel_id.tile(), pin.wire());
                    roots.insert(ctx.chipdb().canonical_wire(wire));
                }
            }
            if !roots.is_empty() {
                capacity.insert(tile_key, roots.len() as u32);
            }
        }

        // Per-cell external-fanout flag.
        let drives_external: Vec<bool> = cell_ids
            .iter()
            .map(|&cid| cell_drives_external(ctx, cid))
            .collect();

        let ext_count = drives_external.iter().filter(|&&b| b).count();
        let total_cap: u32 = capacity.values().sum();
        let bucket_names: Vec<String> = active_buckets
            .iter()
            .map(|b| ctx.name_of(*b).to_string())
            .collect();
        eprintln!(
            "MuxSlotTracker: {} cells ({} with external fanout), {} tiles, total_cap={}, active_buckets=[{}], built in {:.1}ms",
            cell_ids.len(),
            ext_count,
            capacity.len(),
            total_cap,
            bucket_names.join(","),
            t.elapsed().as_secs_f64() * 1000.0,
        );

        // Pre-populate `used` with a zeroed atomic counter for every
        // capacity-positive tile. The key set is closed after this point so
        // concurrent callers only touch the inner atomics.
        let mut used: FxHashMap<(i32, i32), AtomicU32> = FxHashMap::default();
        used.reserve(capacity.len());
        for &key in capacity.keys() {
            used.insert(key, AtomicU32::new(0));
        }
        let mut rejected_per_tile: FxHashMap<(i32, i32), AtomicU32> = FxHashMap::default();
        rejected_per_tile.reserve(capacity.len());
        for &key in capacity.keys() {
            rejected_per_tile.insert(key, AtomicU32::new(0));
        }

        Self {
            capacity,
            used,
            rejected_per_tile,
            drives_external,
            rejected: AtomicU64::new(0),
            x0,
            y0,
        }
    }

    /// Seed the live `used` counts from the current grid positions of every
    /// external-fanout cell. `cell_gx/cell_gy` are in virtual grid coords
    /// (same convention as `(x0, y0)` passed to `build`). Cells placed on
    /// tiles without a capacity entry are silently untracked — they can't
    /// be committed to anyway.
    pub fn seed_positions(&mut self, cell_gx: &[i32], cell_gy: &[i32]) {
        for counter in self.used.values() {
            counter.store(0, Ordering::Relaxed);
        }
        for (ci, (&gx, &gy)) in cell_gx.iter().zip(cell_gy.iter()).enumerate() {
            if !self.drives_external.get(ci).copied().unwrap_or(false) {
                continue;
            }
            if let Some(counter) = self.used.get(&(gx, gy)) {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub fn drives_external(&self, cell_idx: usize) -> bool {
        self.drives_external.get(cell_idx).copied().unwrap_or(false)
    }

    /// Read-only check: would committing this move fit under capacity?
    /// Returns true for cells that don't drive external fanout or for
    /// null moves (same tile). Observes the live atomic counter — good
    /// enough to prune obviously-full destinations during a concurrent
    /// sweep, but the authoritative check still happens in `try_commit`
    /// (CAS against the live counter).
    #[inline]
    pub fn would_fit(
        &self,
        cell_idx: usize,
        from_gx: i32,
        from_gy: i32,
        to_gx: i32,
        to_gy: i32,
    ) -> bool {
        if !self.drives_external(cell_idx) {
            return true;
        }
        if from_gx == to_gx && from_gy == to_gy {
            return true;
        }
        let cap = self.capacity.get(&(to_gx, to_gy)).copied().unwrap_or(0);
        let used = self
            .used
            .get(&(to_gx, to_gy))
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0);
        used < cap
    }

    /// Hard runtime gate: try to commit the move `(from) -> (to)` for cell
    /// `cell_idx`. Returns true if committed, false if rejected. Safe to
    /// call concurrently from many threads — the destination counter is
    /// updated via CAS so only `cap` commits succeed per tile.
    ///
    /// No-op commit (same source and destination) always succeeds.
    pub fn try_commit(
        &self,
        cell_idx: usize,
        from_gx: i32,
        from_gy: i32,
        to_gx: i32,
        to_gy: i32,
    ) -> bool {
        if !self.drives_external(cell_idx) {
            return true;
        }
        if from_gx == to_gx && from_gy == to_gy {
            return true;
        }
        let cap = self.capacity.get(&(to_gx, to_gy)).copied().unwrap_or(0);
        let Some(to_entry) = self.used.get(&(to_gx, to_gy)) else {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            if let Some(rc) = self.rejected_per_tile.get(&(to_gx, to_gy)) {
                rc.fetch_add(1, Ordering::Relaxed);
            }
            return false;
        };
        let mut current = to_entry.load(Ordering::Relaxed);
        loop {
            if current >= cap {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                if let Some(rc) = self.rejected_per_tile.get(&(to_gx, to_gy)) {
                    rc.fetch_add(1, Ordering::Relaxed);
                }
                return false;
            }
            match to_entry.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        if let Some(from_entry) = self.used.get(&(from_gx, from_gy)) {
            let mut prev = from_entry.load(Ordering::Relaxed);
            while prev > 0 {
                match from_entry.compare_exchange_weak(
                    prev,
                    prev - 1,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => prev = actual,
                }
            }
        }
        true
    }

    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// Read each tile's pending rejection count (atomically resetting it to 0)
    /// and apply an EMA update to the provided per-node pressure vector:
    ///
    ///   `pressure[node] = decay * pressure[node] + step * rejected_this_iter[tile]`
    ///
    /// `tile_to_node` maps (gx, gy) → node index. Tiles whose node index is
    /// outside `pressure.len()` (shouldn't happen given the network grid) are
    /// silently skipped. Returns the total reject count drained.
    pub fn drain_rejection_pressure(
        &self,
        decay: f64,
        step: f64,
        pressure: &mut [f64],
        mut tile_to_node: impl FnMut(i32, i32) -> usize,
    ) -> u64 {
        if pressure.is_empty() {
            return 0;
        }
        let decay = decay.clamp(0.0, 1.0);
        for p in pressure.iter_mut() {
            *p *= decay;
        }
        let mut total = 0u64;
        for (&(gx, gy), counter) in &self.rejected_per_tile {
            let n = counter.swap(0, Ordering::Relaxed);
            if n == 0 {
                continue;
            }
            total += n as u64;
            let node = tile_to_node(gx, gy);
            if node < pressure.len() {
                pressure[node] += step * n as f64;
            }
        }
        total
    }

    /// True iff every tile has `used <= capacity`. O(populated_tiles).
    pub fn is_legal(&self) -> bool {
        for (k, counter) in &self.used {
            let used = counter.load(Ordering::Relaxed);
            if used > self.capacity.get(k).copied().unwrap_or(0) {
                return false;
            }
        }
        true
    }

    pub fn capacity_at(&self, gx: i32, gy: i32) -> u32 {
        self.capacity.get(&(gx, gy)).copied().unwrap_or(0)
    }

    pub fn used_at(&self, gx: i32, gy: i32) -> u32 {
        self.used
            .get(&(gx, gy))
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Report summary: capacity histogram + overflow tile count given the
    /// current `used` map. Useful post-DCD or at key milestones.
    pub fn report(&self, label: &str) {
        use std::collections::BTreeMap;
        let mut cap_hist: BTreeMap<u32, u32> = BTreeMap::new();
        for &c in self.capacity.values() {
            *cap_hist.entry(c).or_insert(0) += 1;
        }
        let mut populated_total = 0u32;
        let mut overflow_tiles = 0u32;
        let mut peak_excess: i32 = 0;
        let mut at_cap_tiles = 0u32;
        for (&key, counter) in &self.used {
            let u = counter.load(Ordering::Relaxed);
            populated_total += u;
            let cap = self.capacity.get(&key).copied().unwrap_or(0);
            if u > cap {
                overflow_tiles += 1;
                peak_excess = peak_excess.max(u as i32 - cap as i32);
            } else if u == cap && cap > 0 {
                at_cap_tiles += 1;
            }
        }
        let cap_hist_str: Vec<String> = cap_hist
            .iter()
            .filter(|(&k, _)| k > 0)
            .map(|(k, v)| format!("{}:{}", k, v))
            .collect();
        eprintln!(
            "MuxSlotTracker[{}]: populated_cells={}, overflow_tiles={}, at_cap_tiles={}, peak_excess={}, capacity_hist={{{}}}",
            label,
            populated_total,
            overflow_tiles,
            at_cap_tiles,
            peak_excess,
            cap_hist_str.join(","),
        );
    }

    pub fn x0(&self) -> i32 {
        self.x0
    }
    pub fn y0(&self) -> i32 {
        self.y0
    }
}

/// True iff the cell has an Out/InOut port bound to a live net with ≥1 user.
fn cell_drives_external(ctx: &Context, cell_id: CellId) -> bool {
    let cell = ctx.design.cell(cell_id);
    for port in cell.ports().values() {
        let pt = port.port_type();
        if !matches!(pt, PortType::Out | PortType::InOut) {
            continue;
        }
        let Some(net_id) = port.net() else { continue };
        let net = ctx.net(net_id);
        if net.is_alive() && net.num_users() > 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod cell_validity_mask_tests {
    use super::CellValidityMask;

    /// Validity is a property of a cell's bucket, so storage must not grow
    /// with the cell count beyond the one index per cell. The per-cell bitset
    /// this replaced cost `n_cells * W * H` bits -- 634 MB on FPGA01.
    #[test]
    fn storage_does_not_scale_with_cell_count() {
        const W: i32 = 311;
        const H: i32 = 223;
        for &(small, large) in &[(10usize, 10_000usize), (100, 100_000)] {
            let a = CellValidityMask::all_valid(small, W, H).heap_bytes();
            let b = CellValidityMask::all_valid(large, W, H).heap_bytes();

            // Only the u32 index per cell may grow.
            assert_eq!(
                b - a,
                (large - small) * 4,
                "storage grew by more than one u32 per cell ({small} -> {large})"
            );

            // And it must be nowhere near the old per-cell bitset.
            let per_cell_bitset = large * (W as usize) * (H as usize) / 8;
            assert!(
                b < per_cell_bitset / 1000,
                "storage {b} is within 1000x of the per-cell bitset {per_cell_bitset}"
            );
        }
    }

    #[test]
    fn all_valid_accepts_in_bounds_and_rejects_outside() {
        const W: i32 = 8;
        const H: i32 = 5;
        let mask = CellValidityMask::all_valid(4, W, H);

        for ci in 0..4usize {
            for gy in 0..H {
                for gx in 0..W {
                    assert!(mask.is_valid(ci, gx, gy), "cell {ci} at ({gx},{gy})");
                }
            }
        }

        for &(gx, gy) in &[(-1, 0), (0, -1), (W, 0), (0, H)] {
            assert!(!mask.is_valid(0, gx, gy), "out of bounds ({gx},{gy})");
        }
        assert!(!mask.is_valid(4, 0, 0), "cell index past n_cells");
    }
}
