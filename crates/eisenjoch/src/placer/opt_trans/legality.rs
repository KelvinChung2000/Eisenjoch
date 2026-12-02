//! Legality trackers for DCD moves: which tiles a cell may occupy, and how many
//! shared output-mux slots each tile has left.

use crate::chipdb::{BelId, WireId};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, PortType};
use crate::placer::type_aware::TypeAwarePlacement;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Per-bucket validity bitmask answering `is_valid(ci, gx, gy)` in O(1).
/// Validity depends only on a cell's bucket, so masks are stored per bucket and
/// cells index them; a per-cell bitset would cost `n_cells * width * height` bits.
pub struct CellValidityMask {
    width: i32,
    height: i32,
    n_cells: usize,
    /// Bit `gy*W + gx` is set iff the bucket may occupy that position.
    bucket_masks: Vec<Vec<u64>>,
    /// Index into `bucket_masks`; `u32::MAX` means no valid position.
    cell_bucket: Vec<u32>,
}

impl CellValidityMask {
    /// `cell_ids[i]` is the cell at placer index `i`. Cells absent from the
    /// type-aware tables get no valid position; they are never queried.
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
                // Fixed or non-placeable: leave unmapped.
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

    /// Out-of-bounds positions are invalid.
    #[inline(always)]
    /// For tests and probes that isolate the objective from arch legality.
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

/// Per-tile count of cells with external fanout against the tile's distinct
/// output-mux slots: the xc7 slice shares an output mux between a LUT and its
/// FF, so a tile with N BELs may drive fewer than N external nets. `try_commit`
/// is the hard gate before a cell moves; a full tile rejects the move.
pub struct MuxSlotTracker {
    /// Distinct output-mux slots per tile.
    capacity: FxHashMap<(i32, i32), u32>,
    /// Cells with external fanout per tile. Keys are frozen after build, so
    /// concurrent access only touches the atomics.
    used: FxHashMap<(i32, i32), AtomicU32>,
    /// Rejections since the last drain, feeding `dist_cache.tile_pressure`.
    rejected_per_tile: FxHashMap<(i32, i32), AtomicU32>,
    drives_external: Vec<bool>,
    rejected: AtomicU64,
    /// Physical `(loc.x, loc.y)` maps to `(loc.x - x0, loc.y - y0)`.
    x0: i32,
    y0: i32,
}

impl MuxSlotTracker {
    /// `used` starts zeroed; call `seed_positions` after.
    pub fn build(ctx: &Context, cell_ids: &[CellId], x0: i32, y0: i32) -> Self {
        let t = std::time::Instant::now();

        // `bels_for_bucket` is what the legalizer enumerates, so cell_type_aliases
        // resolve the same way.
        let mut active_buckets: FxHashSet<IdString> = FxHashSet::default();
        for &cid in cell_ids {
            active_buckets.insert(ctx.resolve_bucket(ctx.design.cell(cid).cell_type));
        }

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

        // Capacity is the distinct output-node roots among active-bucket BEL output pins.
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

    /// `cell_gx/cell_gy` are virtual grid coords. Cells on tiles without a
    /// capacity entry stay untracked; nothing can be committed there.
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

    /// Racy pre-check against the live counter to prune full destinations;
    /// `try_commit` is authoritative. True for non-external cells and same-tile moves.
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

    /// Commits through CAS, so at most `cap` commits succeed per tile from any
    /// number of threads. Same-tile moves always succeed.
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

    /// Drains each tile's rejection count into
    /// `pressure[node] = decay * pressure[node] + step * rejected[tile]`.
    /// Returns the total drained.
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

    /// Validity is per bucket, so storage must not grow with the cell count
    /// beyond one index per cell.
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

            // Nowhere near a per-cell bitset.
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
