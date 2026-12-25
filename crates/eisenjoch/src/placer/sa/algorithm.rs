use crate::chipdb::BelId;
use crate::common::IdString;
use crate::context::Context;
use crate::metrics::total_hpwl;
use crate::netlist::CellId;
use log::debug;
use rustc_hash::FxHashMap;
use std::sync::Arc;

use super::config::PlacerSaCfg;
use super::congestion::CongestionCache;
use super::swap::try_swap;
use crate::placer::opt_trans::InitStrategy;
use crate::placer::PlacerError;
use crate::placer::PlacerPipeline;

/// Candidate BELs keyed by bucket, not cell type, so aliases share one list. A region
/// list holds only that region's BELs, since moves index into it at random.
#[derive(Default)]
struct Candidates {
    by_bucket: FxHashMap<IdString, Arc<[BelId]>>,
    by_region: FxHashMap<(IdString, u32), Vec<BelId>>,
}

impl Candidates {
    fn collect(ctx: &Context, movable: &[CellId]) -> Self {
        let mut candidates = Self::default();
        for &cell in movable {
            let info = ctx.design.cell(cell);
            let bucket = ctx.resolve_bucket(info.cell_type);
            let bels = candidates
                .by_bucket
                .entry(bucket)
                .or_insert_with(|| ctx.bucket_bel_list(bucket));
            if let Some(region) = info.region {
                candidates
                    .by_region
                    .entry((bucket, region))
                    .or_insert_with(|| {
                        ctx.bucket_positions_in_region(bels, region)
                            .map(|i| bels[i])
                            .collect()
                    });
            }
        }
        candidates
    }

    fn of(&self, ctx: &Context, cell: CellId) -> &[BelId] {
        let info = ctx.design.cell(cell);
        let bucket = ctx.resolve_bucket(info.cell_type);
        match info.region {
            Some(region) => &self.by_region[&(bucket, region)],
            None => &self.by_bucket[&bucket],
        }
    }
}

/// A random candidate BEL for a random cell, or `None` when the draw gives no move.
fn propose(
    ctx: &mut Context,
    movable: &[CellId],
    candidates: &Candidates,
) -> Option<(CellId, BelId)> {
    let cell = movable[ctx.rng_mut().next_range(movable.len() as u32) as usize];
    let home = ctx.design.cell(cell).bel?;
    let bels = candidates.of(ctx, cell);
    if bels.is_empty() {
        return None;
    }
    let target = bels[ctx.rng_mut().next_range(bels.len() as u32) as usize];
    let occupant_fits_home = ctx.bel(target).bound_cell().is_none_or(|occupant| {
        let occupant = ctx.design.cell(occupant.id());
        ctx.bel(home).is_valid_for_cell_type(occupant.cell_type)
            && occupant
                .region
                .is_none_or(|region| ctx.is_bel_in_region(home, region))
    });
    occupant_fits_home.then_some((cell, target))
}

/// Metropolis criterion. An improvement draws no random number.
fn accepts(ctx: &mut Context, delta: f64, temperature: f64) -> bool {
    delta <= 0.0
        || f64::from(ctx.rng_mut().next_u32()) / f64::from(u32::MAX) < (-delta / temperature).exp()
}

pub fn place_sa(ctx: &mut Context, cfg: &PlacerSaCfg) -> Result<(), PlacerError> {
    PlacerPipeline::prepare_discrete(ctx, cfg.seed, InitStrategy::Topological)?;

    let movable: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| !cell.bel_strength.is_locked())
        .map(|(id, _)| id)
        .collect();
    if movable.is_empty() {
        return Ok(());
    }
    let candidates = Candidates::collect(ctx, &movable);
    let mut cost = total_hpwl(ctx);
    let mut congestion = (cfg.congestion_weight > 0.0).then(|| CongestionCache::new(ctx));

    let mut temperature = cost * cfg.initial_temp_factor / movable.len() as f64;
    if temperature < cfg.min_temp {
        temperature = cfg.min_temp * 10.0;
    }
    debug!(
        "SA Placer: {} movable cells, initial HPWL = {cost:.2}, temperature = {temperature:.6}",
        movable.len()
    );

    let inner_iters = (movable.len() as i32 * cfg.inner_iters_per_cell).max(1) as u32;
    let mut iteration = 0u32;
    while temperature > cfg.min_temp {
        let mut accepted = 0u32;
        for _ in 0..inner_iters {
            let Some((cell, target)) = propose(ctx, &movable, &candidates) else {
                continue;
            };
            let Some(swap) = try_swap(ctx, cell, target, congestion.as_mut()) else {
                continue;
            };
            let delta = swap.delta_cost + cfg.congestion_weight * swap.delta_congestion;
            if accepts(ctx, delta, temperature) {
                cost += swap.delta_cost;
                accepted += 1;
            } else {
                swap.revert(ctx, congestion.as_mut());
            }
        }

        temperature *= cfg.cooling_rate;
        iteration += 1;
        if iteration.is_multiple_of(50) {
            debug!(
                "SA Placer: iter={iteration}, temp={temperature:.6}, HPWL={cost:.2}, accept_rate={:.2}%",
                (f64::from(accepted) / f64::from(inner_iters)) * 100.0
            );
        }
    }
    debug!("SA Placer: finished after {iteration} iterations, HPWL = {cost:.2}");
    if let Some(congestion) = &congestion {
        debug!(
            "SA Placer: final congestion cost = {:.2}",
            congestion.total_congestion_cost()
        );
    }

    PlacerPipeline::validate(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::example_context;
    use crate::netlist::Rect;

    /// Aliases of one bucket share its candidate list, and a region list
    /// holds that region's BELs once per bucket, however many types use it.
    #[test]
    fn candidate_lists_do_not_scale_with_alias_count() {
        let mut ctx = example_context();
        let region = ctx.design.add_region(ctx.id("r"));
        ctx.design
            .region_mut(region)
            .rects
            .push(Rect::new(1, 1, 2, 2));
        let mut cells = Vec::new();
        for i in 0..50 {
            let alias = format!("ALIAS{i}");
            ctx.add_cell_type_alias(&alias, "LUT6");
            let cell = ctx
                .design
                .add_cell(ctx.id(format!("c{i}").as_str()), ctx.id(alias.as_str()));
            if i % 2 == 0 {
                ctx.design.cell_edit(cell).set_region(Some(region));
            }
            cells.push(cell);
        }
        let candidates = Candidates::collect(&ctx, &cells);
        let lut = ctx.id("LUT6");
        assert_eq!(candidates.by_bucket.len(), 1);
        assert!(Arc::ptr_eq(
            &candidates.by_bucket[&lut],
            &ctx.bucket_bel_list(lut)
        ));
        assert_eq!(candidates.by_region.len(), 1);
        let in_region = ctx.bels_for_bucket_in_region(lut, region).count();
        assert!(in_region > 0);
        assert_eq!(candidates.by_region[&(lut, region)].len(), in_region);
    }
}
