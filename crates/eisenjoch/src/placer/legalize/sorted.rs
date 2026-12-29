//! Nearest-BEL legalization with region support: greedy sequential assignment,
//! outer cells first, from one BEL pool per bucket.

use crate::chipdb::BelId;
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;
use rustc_hash::FxHashMap;
use std::sync::Arc;

use super::bel_grid::{nearest_first, RingCandidates};
use super::common::{
    bind_cell, distance_sq, keep_if_arch_valid, place_cluster_children, tiles_covered,
    unbind_movable_cells, ClusterShape, PinOwnership,
};
use super::pin_access::AccessDemand;
use super::PhaseTimer;

/// A BEL and its position in its pool. A region-constrained cell has no pool position.
pub(super) type Candidate = (BelId, Option<u32>);

struct Pool {
    bels: Arc<[BelId]>,
    /// Parallel to `bels`.
    taken: Vec<bool>,
}

/// One pool per bucket, so aliases share a list and its flags. `taken` starts
/// from current bindings; afterwards only assignment binds, so it stays exact.
fn build_pools(
    ctx: &Context,
    cell_types: impl Iterator<Item = IdString>,
) -> FxHashMap<IdString, Pool> {
    let mut pools = FxHashMap::default();
    for cell_type in cell_types {
        let bucket = ctx.resolve_bucket(cell_type);
        pools.entry(bucket).or_insert_with(|| {
            let bels = ctx.bucket_bel_list(bucket);
            let taken = bels.iter().map(|&b| !ctx.bel(b).is_available()).collect();
            Pool { bels, taken }
        });
    }
    pools
}

struct Assignment {
    ownership: PinOwnership,
    demand: Option<AccessDemand>,
    cluster_footprint_rejects: u64,
    shared_mux_rejects: u64,
    arch_validity_rejects: u64,
}

impl Assignment {
    /// Bind the cell to the first candidate that is available, fits its cluster
    /// footprint, avoids shared-mux conflicts and passes the arch check. `None`
    /// when every candidate was rejected.
    fn bind_first_legal(
        &mut self,
        ctx: &mut Context,
        cell: CellId,
        candidates: impl Iterator<Item = Candidate>,
    ) -> Result<Option<Candidate>, PlacerError> {
        let shape = ClusterShape::of(ctx, cell);
        let info = ctx.design.cell(cell);
        let required_z = (info.cluster == Some(cell) && info.constr_abs_z).then_some(info.constr_z);
        let strength = match info.cluster {
            Some(_) => PlaceStrength::Strong,
            None => PlaceStrength::Weak,
        };

        let mut candidates = candidates.peekable();
        let nearby = self.demand.as_ref().map_or_default(|demand| {
            demand.rank_nearest_tile(ctx, &self.ownership, cell, &mut candidates)
        });

        for (bel, pool_position) in nearby.into_iter().chain(candidates) {
            if !ctx.bel(bel).is_available() {
                continue;
            }
            let z = ctx.bel(bel).loc().z;
            let footprint = match required_z {
                Some(required) if required != z => None,
                _ => shape.child_bels(ctx, bel),
            };
            let Some(child_bels) = footprint else {
                self.cluster_footprint_rejects += 1;
                continue;
            };
            if !shape.claims_accepted(ctx, &self.ownership, bel, &child_bels) {
                self.shared_mux_rejects += 1;
                continue;
            }

            bind_cell(ctx, cell, bel, strength)?;
            let mut bound = vec![(cell, bel)];
            bound.extend(place_cluster_children(ctx, cell, bel)?);
            if !keep_if_arch_valid(ctx, &bound) {
                self.arch_validity_rejects += 1;
                continue;
            }

            if let Some(demand) = &mut self.demand {
                demand.record_all(ctx, &bound);
            }
            self.ownership.record_all(ctx, &bound);
            return Ok(Some((bel, pool_position)));
        }
        Ok(None)
    }
}

pub(super) fn legalize_sorted(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    assign_in_order(ctx, cells, cell_x, cell_y, |_| None)
}

pub(super) fn legalize_by_pin_access(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
) -> Result<f64, PlacerError> {
    let demand = |ctx: &Context| Some(AccessDemand::of_bound_cells(ctx));
    assign_in_order(ctx, cells, cell_x, cell_y, demand)
}

/// Clusters that cover the most tiles go first, since a lone cell can break up the only free run
/// of tiles. Outer cells go next. Binds plain cells WEAK and clustered cells STRONG, as upstream
/// does, because refinement only moves cells at or below STRONG.
fn assign_in_order(
    ctx: &mut Context,
    cells: &[CellId],
    cell_x: &[f64],
    cell_y: &[f64],
    demand_of: impl FnOnce(&Context) -> Option<AccessDemand>,
) -> Result<f64, PlacerError> {
    if cells.is_empty() {
        return Ok(0.0);
    }
    unbind_movable_cells(ctx, cells);

    let centre_x = (f64::from(ctx.chipdb().width()) - 1.0) / 2.0;
    let centre_y = (f64::from(ctx.chipdb().height()) - 1.0) / 2.0;
    let from_centre = |i: usize| (cell_x[i] - centre_x).powi(2) + (cell_y[i] - centre_y).powi(2);
    let tiles: Vec<usize> = cells.iter().map(|&c| tiles_covered(ctx, c)).collect();
    let mut order: Vec<usize> = (0..cells.len()).collect();
    order.sort_by(|&a, &b| {
        let outer_first = from_centre(b)
            .partial_cmp(&from_centre(a))
            .unwrap_or(std::cmp::Ordering::Equal);
        tiles[b].cmp(&tiles[a]).then(outer_first)
    });

    let timer = PhaseTimer::start();
    let cell_types = cells.iter().map(|&cell| ctx.design.cell(cell).cell_type);
    let mut pools = build_pools(ctx, cell_types);
    timer.log("pools");
    let mut assignment = Assignment {
        ownership: PinOwnership::of_bound_cells(ctx),
        demand: demand_of(ctx),
        cluster_footprint_rejects: 0,
        shared_mux_rejects: 0,
        arch_validity_rejects: 0,
    };
    timer.log("registry_seed");

    let mut total_displacement = 0.0;
    for i in order {
        let cell = cells[i];
        let info = ctx.design.cell(cell);
        if info.cluster.is_some_and(|root| root != cell) {
            continue;
        }
        let (x, y) = (cell_x[i], cell_y[i]);
        let cell_type = info.cell_type;
        let pool = pools
            .get_mut(&ctx.resolve_bucket(cell_type))
            .expect("every cell type has a pool");
        let grid = ctx.bucket_grid(&pool.bels);
        let bound = if let Some(region) = info.region {
            let in_region = ctx.bucket_positions_in_region(&pool.bels, region);
            let candidates = nearest_first(grid, in_region, x, y);
            assignment.bind_first_legal(ctx, cell, candidates.into_iter().map(|b| (b, None)))
        } else {
            let candidates = RingCandidates::new(grid, &pool.taken, x, y);
            assignment.bind_first_legal(ctx, cell, candidates.map(|(b, i)| (b, Some(i))))
        }?;
        let Some((bel, pool_position)) = bound else {
            return Err(PlacerError::NoBelsAvailable(format!(
                "{} (no available BELs for cell {} after {} cluster-footprint, {} shared-mux and {} arch-validity rejections)",
                ctx.name_of(cell_type),
                ctx.name_of(ctx.design.cell(cell).name),
                assignment.cluster_footprint_rejects,
                assignment.shared_mux_rejects,
                assignment.arch_validity_rejects,
            )));
        };
        if let Some(position) = pool_position {
            pool.taken[position as usize] = true;
        }
        let loc = ctx.bel(bel).loc();
        total_displacement += distance_sq(loc.x, loc.y, x, y);
    }

    timer.log("phase_b_done");
    log::info!(
        "  SortedLegalizer: cluster_rejects={} shared_mux_rejects={} arch_validity_rejects={}",
        assignment.cluster_footprint_rejects,
        assignment.shared_mux_rejects,
        assignment.arch_validity_rejects,
    );
    Ok(total_displacement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_do_not_scale_with_alias_count() {
        let mut ctx = crate::context::example_context();
        let list = ctx.bucket_bel_list(ctx.id("DFF"));
        let aliases: Vec<IdString> = (0..50)
            .map(|i| {
                let alias = format!("ALIAS{i}");
                ctx.add_cell_type_alias(&alias, "DFF");
                ctx.id(&alias)
            })
            .collect();
        let pools = build_pools(&ctx, aliases.into_iter());
        assert_eq!(pools.len(), 1);
        let pool = pools.values().next().expect("one pool");
        assert!(Arc::ptr_eq(&pool.bels, &list));
        assert_eq!(pool.taken.len(), list.len());
    }
}
