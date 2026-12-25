use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::live::LiveProgress;
use crate::netlist::CellId;
use crate::placer::opt_trans::InitStrategy;
use crate::placer::{PlacerError, PlacerPipeline};
use log::debug;

use super::config::PlacerHeapCfg;
use super::state::HeapState;

type Placement = Vec<(CellId, BelId, PlaceStrength)>;

pub fn place_heap(ctx: &mut Context, cfg: &PlacerHeapCfg) -> Result<(), PlacerError> {
    debug!("HeAP Placer: starting...");

    PlacerPipeline::prepare_discrete(ctx, cfg.seed, InitStrategy::Topological)?;
    let mut state = HeapState::new(ctx, cfg);

    let num_cells = state.movable_cells.len();
    if num_cells == 0 {
        debug!("HeAP Placer: no moveable cells, nothing to do.");
        return Ok(());
    }
    debug!("HeAP Placer: {num_cells} moveable cells.");

    state.sync_positions_from_bels(ctx);
    state.alpha = 0.0;
    for _ in 0..cfg.initial_solve_rounds {
        state.solve_analytical(ctx);
    }
    debug!("HeAP Placer: initial placement done.");

    let mut solved_hpwl = 0.0f64;
    let mut legal_hpwl = f64::MAX;
    let mut best_hpwl = f64::MAX;
    let mut stalled = 0usize;
    let mut best_solution: Placement = Vec::new();
    let mut iter = 0usize;

    let solve_still_promising = |solved: f64, legal: f64| match cfg.solved_legal_ratio {
        Some(ratio) => solved <= legal * ratio,
        None => true,
    };

    while stalled < cfg.stall_limit
        && solve_still_promising(solved_hpwl, legal_hpwl)
        && iter < cfg.max_iterations
    {
        state.alpha = cfg.alpha * iter as f64;
        state.solve_analytical(ctx);
        solved_hpwl = state.continuous_hpwl(ctx);

        let spread = state.spread(ctx)?;
        if crate::env::flag("EISENJOCH_HEAP_REPORT_SPREAD") {
            for bucket in &spread {
                log::info!(
                    "HeAP iter {iter} spread {}: {} regions, tile overfill max {} -> {}, total {} -> {}",
                    ctx.name_of(bucket.bucket),
                    bucket.regions,
                    bucket.before.max_tile,
                    bucket.after.max_tile,
                    bucket.before.total,
                    bucket.after.total
                );
            }
        }
        state.legalize(ctx)?;
        ctx.offer_live(LiveProgress::bound("place", Some(iter)))?;
        legal_hpwl = crate::metrics::wirelength::total_hpwl(ctx);

        if cfg.congestion_weight > 0.0 {
            state.congestion_targets = Some(state.compute_congestion_targets(ctx));
        }

        debug!(
            "HeAP Placer: iter={iter}, solved={solved_hpwl:.0}, legal={legal_hpwl:.0}, alpha={:.4}",
            state.alpha
        );

        if legal_hpwl < best_hpwl {
            best_hpwl = legal_hpwl;
            stalled = 0;
            best_solution = ctx
                .design
                .iter_alive_cells()
                .filter_map(|(ci, cell)| cell.bel.map(|bel| (ci, bel, cell.bel_strength)))
                .collect();
        } else {
            stalled += 1;
        }

        iter += 1;
    }

    debug!("HeAP Placer: stopped after {iter} iteration(s), best legal HPWL {best_hpwl:.0}.");
    restore_solution(ctx, &best_solution);

    PlacerPipeline::validate(ctx)?;

    debug!("HeAP Placer: done.");
    Ok(())
}

fn restore_solution(ctx: &mut Context, solution: &Placement) {
    for &(cell_idx, _, _) in solution {
        if let Some(bel) = ctx.cell(cell_idx).bel_id() {
            ctx.unbind_bel(bel);
        }
    }
    for &(cell_idx, bel, strength) in solution {
        ctx.bind_bel(bel, cell_idx, strength);
    }
}
