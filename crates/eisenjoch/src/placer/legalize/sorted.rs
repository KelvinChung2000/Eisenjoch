//! Nearest-BEL legalization with region support: greedy sequential assignment,
//! outer cells first, from one BEL pool per bucket.

use crate::chipdb::{BelId, Loc};
use crate::common::{IdString, PlaceStrength};
use crate::context::{BucketGrid, Context};
use crate::netlist::CellId;
use crate::placer::legalize::bel_grid::RingCandidates;
use crate::placer::legalize::common::{
    build_cell_pin_template, place_cluster_children, unbind_movable_cells, DriverNodeRegistry,
};
use crate::placer::type_aware::TypeAwarePlacement;
use crate::placer::PlacerError;
use rustc_hash::FxHashMap;
use std::sync::Arc;

use super::pin_access::AccessDemand;
use super::{leg_timers, Legalizer};

pub struct SortedLegalizer;

impl Legalizer for SortedLegalizer {
    fn legalize(
        &self,
        ctx: &mut Context,
        idx_to_cell: &[CellId],
        cell_x: &[f64],
        cell_y: &[f64],
        _type_aware: &TypeAwarePlacement,
    ) -> Result<f64, PlacerError> {
        sorted_legalize(ctx, idx_to_cell, cell_x, cell_y, _type_aware)
    }
}

/// Nearest-site placement, ranking sites within the first tile by pin access.
pub struct PinAccessLegalizer;

impl Legalizer for PinAccessLegalizer {
    fn legalize(
        &self,
        ctx: &mut Context,
        cells: &[CellId],
        x: &[f64],
        y: &[f64],
        _type_aware: &TypeAwarePlacement,
    ) -> Result<f64, PlacerError> {
        place_sorted(ctx, cells, x, y, true)
    }
}

struct Pool {
    bels: Arc<[BelId]>,
    /// Parallel to `bels`.
    taken: Vec<bool>,
}

/// One pool per bucket, so aliases share a list and its flags. `taken` starts
/// from current bindings; afterwards only assignment binds, so it stays exact.
fn build_pools(ctx: &Context, cell_infos: &[CellLegalizeInfo]) -> FxHashMap<IdString, Pool> {
    let mut pools: FxHashMap<IdString, Pool> = FxHashMap::default();
    for info in cell_infos {
        pools.entry(info.bucket).or_insert_with(|| {
            let bels = ctx.bucket_bel_list(info.bucket);
            let taken = bels.iter().map(|&b| !ctx.bel(b).is_available()).collect();
            Pool { bels, taken }
        });
    }
    pools
}

struct CellLegalizeInfo {
    cell_idx: CellId,
    /// Resolved, so aliases of one bucket share its pool.
    bucket: IdString,
    cell_type_name: String,
    cell_name: String,
    cell_region: Option<u32>,
    target_x: f64,
    target_y: f64,
    is_cluster_child: bool,
    /// For cluster roots: `(child_id, child_type, constr_x, constr_y, constr_z, abs_z)`.
    cluster_children: Vec<(CellId, IdString, i32, i32, i32, bool)>,
}

/// The BELs at `positions` of `info`'s bucket, sorted by `(dist_sq, enum_index)`.
/// `RingCandidates` must reproduce this exact sequence lazily.
fn candidate_list(
    info: &CellLegalizeInfo,
    grid: BucketGrid<'_>,
    positions: impl Iterator<Item = usize>,
) -> Vec<BelId> {
    // Ties broken on enumeration index make the order total, so a heap and an
    // unstable sort agree.
    let mut candidates: Vec<(BelId, f64, usize)> = positions
        .map(|order| {
            let bel_id = grid.bels()[order];
            let (bx, by) = grid.xy(bel_id);
            let dx = bx as f64 - info.target_x;
            let dy = by as f64 - info.target_y;
            (bel_id, dx * dx + dy * dy, order)
        })
        .collect();

    let cmp = |a: &(BelId, f64, usize), b: &(BelId, f64, usize)| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.2.cmp(&b.2))
    };

    candidates.sort_unstable_by(cmp);

    // Not `into_iter()`: in-place collect would keep the 24-byte-element
    // allocation alive to hold 8-byte ids.
    candidates.iter().map(|&(id, _, _)| id).collect()
}

/// Bind the cell to the first candidate that is available, fits its cluster
/// footprint, avoids shared-mux conflicts and passes the arch check. Returns the
/// squared displacement, or `None` if every candidate was rejected.
#[allow(clippy::too_many_arguments)]
fn try_bind_cell(
    ctx: &mut Context,
    info: &CellLegalizeInfo,
    registry: &mut DriverNodeRegistry,
    demand: &mut Option<AccessDemand>,
    // `(BelId, enumeration index)`; `u32::MAX` when there is no index.
    candidates: impl Iterator<Item = (BelId, u32)>,
    cluster_footprint_rejects: &mut u64,
    shared_mux_rejects: &mut u64,
    arch_validity_rejects: &mut u64,
) -> Result<Option<(f64, u32)>, PlacerError> {
    let root_template = build_cell_pin_template(ctx, info.cell_idx);
    let child_templates: Vec<_> = info
        .cluster_children
        .iter()
        .map(|&(child_id, ..)| build_cell_pin_template(ctx, child_id))
        .collect();

    let mut candidates = candidates.peekable();
    let nearby = demand.as_ref().map_or_else(Vec::new, |demand| {
        demand.rank_nearest_tile(ctx, registry, info.cell_idx, &mut candidates)
    });

    'outer: for (bel, enum_index) in nearby.into_iter().chain(candidates) {
        let bel_view = ctx.bel(bel);
        if !bel_view.is_available() {
            continue;
        }
        let root_loc = bel_view.loc();

        let mut child_bels: Vec<(CellId, BelId)> = Vec::new();
        for &(child_id, child_type, cx_off, cy_off, cz_off, abs_z) in &info.cluster_children {
            let want_x = root_loc.x + cx_off;
            let want_y = root_loc.y + cy_off;
            let want_z = if abs_z { cz_off } else { root_loc.z + cz_off };
            let Some(child_bel) = ctx.bucket_bel_at(child_type, Loc::new(want_x, want_y, want_z))
            else {
                *cluster_footprint_rejects += 1;
                continue 'outer;
            };
            if !ctx.bel(child_bel).is_available() {
                *cluster_footprint_rejects += 1;
                continue 'outer;
            }
            child_bels.push((child_id, child_bel));
        }

        if !registry.is_legal_template(ctx, &root_template, bel) {
            *shared_mux_rejects += 1;
            continue 'outer;
        }
        // Aligned with `child_templates`: the loop above bails on the first missing child.
        for (i, &(_, child_bel)) in child_bels.iter().enumerate() {
            if !registry.is_legal_template(ctx, &child_templates[i], child_bel) {
                *shared_mux_rejects += 1;
                continue 'outer;
            }
        }

        // Refinement only moves cells at or below STRONG, so PLACER would freeze
        // them. Mirror upstream: plain cells WEAK, cluster-constrained STRONG.
        let root_strength = match ctx.design.cell(info.cell_idx).cluster {
            Some(_) => PlaceStrength::Strong,
            None => PlaceStrength::Weak,
        };
        if !ctx.bind_bel(bel, info.cell_idx, root_strength) {
            return Err(PlacerError::PlacementFailed(format!(
                "Failed to bind cell {} to BEL {}",
                info.cell_name, bel,
            )));
        }

        // Tile-level rule, so it needs the cell bound; checked last as the costliest.
        if !ctx.is_bel_location_valid(bel) {
            ctx.unbind_bel(bel);
            *arch_validity_rejects += 1;
            continue 'outer;
        }
        place_cluster_children(ctx, info.cell_idx, bel)?;

        // Not redundant: a lone LUT is valid, but binding its FF can make the
        // slice illegal. Recheck the root too, since children share its tile.
        let child_bound: Vec<BelId> = child_bels
            .iter()
            .map(|&(child_id, _)| {
                ctx.design
                    .cell(child_id)
                    .bel
                    .expect("place_cluster_children must bind child")
            })
            .collect();
        if !std::iter::once(bel)
            .chain(child_bound.iter().copied())
            .all(|b| ctx.is_bel_location_valid(b))
        {
            for &b in &child_bound {
                ctx.unbind_bel(b);
            }
            ctx.unbind_bel(bel);
            *arch_validity_rejects += 1;
            continue 'outer;
        }

        if let Some(demand) = demand {
            demand.record(ctx, info.cell_idx, bel);
            for (&(child, _), &site) in child_bels.iter().zip(&child_bound) {
                demand.record(ctx, child, site);
            }
        }
        registry.record(ctx, info.cell_idx, bel);
        for (&(child_id, _), &bound_bel) in child_bels.iter().zip(&child_bound) {
            registry.record(ctx, child_id, bound_bel);
        }

        let loc = ctx.bel(bel).loc();
        let dx = loc.x as f64 - info.target_x;
        let dy = loc.y as f64 - info.target_y;
        return Ok(Some((dx * dx + dy * dy, enum_index)));
    }

    Ok(None)
}

/// Returns total squared displacement.
pub fn sorted_legalize(
    ctx: &mut Context,
    idx_to_cell: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
    _type_aware: &TypeAwarePlacement,
) -> Result<f64, PlacerError> {
    place_sorted(ctx, idx_to_cell, cell_x, cell_y, false)
}

fn place_sorted(
    ctx: &mut Context,
    idx_to_cell: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
    prefer_pin_access: bool,
) -> Result<f64, PlacerError> {
    let n = idx_to_cell.len();
    if n == 0 {
        return Ok(0.0);
    }

    unbind_movable_cells(ctx, idx_to_cell);

    // Outer cells first.
    let grid_w = ctx.chipdb().width();
    let grid_h = ctx.chipdb().height();
    let cx = (grid_w as f64 - 1.0) / 2.0;
    let cy = (grid_h as f64 - 1.0) / 2.0;
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        let da = (cell_x[a] - cx).powi(2) + (cell_y[a] - cy).powi(2);
        let db = (cell_x[b] - cx).powi(2) + (cell_y[b] - cy).powi(2);
        db.partial_cmp(&da).unwrap_or(std::cmp::Ordering::Equal)
    });

    let t_leg = std::time::Instant::now();
    let cell_infos: Vec<CellLegalizeInfo> = order
        .iter()
        .map(|&idx| {
            let cell_idx = idx_to_cell[idx];
            let cell = ctx.cell(cell_idx);
            let is_cluster_child = cell.cluster().is_some_and(|root_id| root_id != cell_idx);
            let cluster_children: Vec<(CellId, IdString, i32, i32, i32, bool)> = ctx
                .design
                .clusters
                .get(&cell_idx)
                .map(|cluster| {
                    cluster
                        .constr_children
                        .iter()
                        .map(|&child_id| {
                            let child = ctx.design.cell(child_id);
                            (
                                child_id,
                                child.cell_type,
                                child.constr_x,
                                child.constr_y,
                                child.constr_z,
                                child.constr_abs_z,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            CellLegalizeInfo {
                cell_idx,
                bucket: ctx.resolve_bucket(cell.cell_type_id()),
                cell_type_name: cell.cell_type().to_owned(),
                cell_name: cell.name().to_owned(),
                cell_region: ctx.design.cell(cell_idx).region,
                target_x: cell_x[idx],
                target_y: cell_y[idx],
                is_cluster_child,
                cluster_children,
            }
        })
        .collect();

    if leg_timers() {
        eprintln!("  LEG_T cell_infos: {:.3}s", t_leg.elapsed().as_secs_f64());
    }
    let mut pools = build_pools(ctx, &cell_infos);

    if leg_timers() {
        eprintln!("  LEG_T pools: {:.3}s", t_leg.elapsed().as_secs_f64());
    }
    let mut registry = DriverNodeRegistry::seed_from_bound(ctx);
    let mut demand = prefer_pin_access.then(|| AccessDemand::seed_from_bound(ctx));
    if leg_timers() {
        eprintln!(
            "  LEG_T registry_seed: {:.3}s",
            t_leg.elapsed().as_secs_f64()
        );
    }
    let mut shared_mux_rejects: u64 = 0;
    let mut arch_validity_rejects: u64 = 0;
    let mut cluster_footprint_rejects: u64 = 0;

    let mut total_displacement = 0.0;

    for info in &cell_infos {
        if info.is_cluster_child {
            continue;
        }

        // A ring walk from a target far from the cell's region would scan the
        // whole device, so region-constrained cells use the materialized list.
        let pool = &pools[&info.bucket];
        let grid = ctx.bucket_grid(&pool.bels);
        let disp = if let Some(rid) = info.cell_region {
            let candidates =
                candidate_list(info, grid, ctx.bucket_positions_in_region(&pool.bels, rid));
            if candidates.is_empty() {
                return Err(PlacerError::NoBelsAvailable(info.cell_type_name.clone()));
            }
            try_bind_cell(
                ctx,
                info,
                &mut registry,
                &mut demand,
                candidates.into_iter().map(|b| (b, u32::MAX)),
                &mut cluster_footprint_rejects,
                &mut shared_mux_rejects,
                &mut arch_validity_rejects,
            )?
        } else {
            if pool.bels.is_empty() {
                return Err(PlacerError::NoBelsAvailable(info.cell_type_name.clone()));
            }
            try_bind_cell(
                ctx,
                info,
                &mut registry,
                &mut demand,
                RingCandidates::new(grid, &pool.taken, info.target_x, info.target_y),
                &mut cluster_footprint_rejects,
                &mut shared_mux_rejects,
                &mut arch_validity_rejects,
            )?
        };

        match disp {
            Some((d, enum_index)) => {
                total_displacement += d;
                if enum_index != u32::MAX {
                    pools
                        .get_mut(&info.bucket)
                        .expect("pool exists for this bucket")
                        .taken[enum_index as usize] = true;
                }
            }
            None => {
                return Err(PlacerError::NoBelsAvailable(format!(
                    "{} (no available BELs for cell {} after {} cluster-footprint, {} shared-mux and {} arch-validity rejections)",
                    info.cell_type_name,
                    info.cell_name,
                    cluster_footprint_rejects,
                    shared_mux_rejects,
                    arch_validity_rejects,
                )))
            }
        }
    }

    if leg_timers() {
        eprintln!(
            "  LEG_T phase_b_done: {:.3}s",
            t_leg.elapsed().as_secs_f64()
        );
    }
    eprintln!(
        "  SortedLegalizer: cluster_rejects={} shared_mux_rejects={} arch_validity_rejects={}",
        cluster_footprint_rejects, shared_mux_rejects, arch_validity_rejects,
    );

    Ok(total_displacement)
}

#[cfg(test)]
mod candidate_list_tests {
    use super::*;

    /// `per_tile` slots at every (x, y), so equidistant candidates are common.
    fn grid_bels(dim: i32, per_tile: i32) -> Vec<BelId> {
        (0..dim * dim)
            .flat_map(|tile| (0..per_tile).map(move |z| BelId::new(tile, z)))
            .collect()
    }

    fn info_at(target_x: f64, target_y: f64) -> CellLegalizeInfo {
        CellLegalizeInfo {
            cell_idx: CellId::NONE,
            bucket: IdString(1),
            cell_type_name: "SLICE".to_string(),
            cell_name: "c0".to_string(),
            cell_region: None,
            target_x,
            target_y,
            is_cluster_child: false,
            cluster_children: Vec::new(),
        }
    }

    #[test]
    fn a_region_constrained_cell_sees_only_its_regions_bels() {
        let bels = grid_bels(6, 2);
        let grid = BucketGrid::new(&bels, 6, 6);

        // The far corner from the target, so an unfiltered list would differ.
        let in_region: Vec<usize> = grid.span(5, 5).collect();
        assert_eq!(in_region.len(), 2, "fixture: (5,5) should hold 2 BELs");

        let got = candidate_list(&info_at(0.0, 0.0), grid, in_region.iter().copied());
        let want: Vec<BelId> = in_region.iter().map(|&i| bels[i]).collect();
        assert_eq!(got, want);

        let unconstrained = candidate_list(&info_at(0.0, 0.0), grid, 0..bels.len());
        assert_eq!(unconstrained.len(), bels.len());
        assert_ne!(
            unconstrained[0], got[0],
            "fixture is not discriminating: nearest BEL is already in the region"
        );
    }

    #[test]
    fn pools_do_not_scale_with_alias_count() {
        let mut ctx = crate::context::example_context();
        let list = ctx.bucket_bel_list(ctx.id("DFF"));
        let mut infos = Vec::new();
        for i in 0..50 {
            let alias = format!("ALIAS{i}");
            ctx.add_cell_type_alias(&alias, "DFF");
            let mut info = info_at(0.0, 0.0);
            info.bucket = ctx.resolve_bucket(ctx.id(alias.as_str()));
            infos.push(info);
        }
        let pools = build_pools(&ctx, &infos);
        assert_eq!(pools.len(), 1);
        let pool = pools.values().next().expect("one pool");
        assert!(Arc::ptr_eq(&pool.bels, &list));
        assert_eq!(pool.taken.len(), list.len());
    }

    /// Mostly empty tiles, so the walk actually expands.
    fn sparse_bels(dim: i32, stride: i32, per_tile: i32) -> Vec<BelId> {
        let mut bels = Vec::new();
        for y in (0..dim).step_by(stride as usize) {
            for x in (0..dim).step_by(stride as usize) {
                for z in 0..per_tile {
                    bels.push(BelId::new(y * dim + x, z));
                }
            }
        }
        bels
    }

    /// The full sequence, not just the first pick: assignment walks hundreds of
    /// candidates deep.
    #[test]
    fn the_walk_emits_candidate_lists_exact_sequence() {
        let layouts: Vec<(&str, i32, Vec<BelId>)> = vec![
            ("dense 10x10 x4", 10, grid_bels(10, 4)),
            ("dense 7x7 x1", 7, grid_bels(7, 1)),
            ("dense 20x20 x8", 20, grid_bels(20, 8)),
            ("sparse stride 3", 21, sparse_bels(21, 3, 2)),
            ("sparse stride 7", 28, sparse_bels(28, 7, 1)),
        ];
        for (label, dim, bels) in &layouts {
            let grid = BucketGrid::new(bels, *dim, *dim);
            for &(tx, ty) in &[
                (0.0, 0.0),
                (4.5, 4.5),
                (3.0, 7.0),
                (2.25, 6.75),
                (*dim as f64 - 1.0, *dim as f64 - 1.0),
                (-1.5, 2.0),
                (*dim as f64 + 1.5, *dim as f64 + 0.5),
            ] {
                let want = candidate_list(&info_at(tx, ty), grid, 0..bels.len());
                let free = vec![false; bels.len()];
                let got: Vec<BelId> = RingCandidates::new(grid, &free, tx, ty)
                    .map(|(id, _)| id)
                    .collect();
                assert_eq!(
                    got.len(),
                    want.len(),
                    "{label} target=({tx},{ty}): walk emitted {} of {} candidates",
                    got.len(),
                    want.len()
                );
                assert_eq!(got, want, "{label} target=({tx},{ty}): order diverged");
            }
        }
    }
}
