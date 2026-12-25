//! Beckmann OT placement: outer Dial-logit solves cache soft-cost fields, inner
//! discrete coordinate descent moves cells to minimum-cost nodes.

use std::time::Instant;

use rayon::ThreadPoolBuilder;

use super::config::{InitStrategy, OptTransPlacerCfg};
use super::coord_descent::{self, DescentInputs};
use super::network::PipeNetwork;
use super::positions::Positions;
use super::report::{self, Report};
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::pipeline::PlacerPipeline;
use crate::placer::type_aware::TypeAwarePlacement;
use crate::placer::{init, legalize, report as placer_report, PlacerError};

pub fn place_opt_trans(ctx: &mut Context, cfg: &OptTransPlacerCfg) -> Result<(), PlacerError> {
    let mut cfg = cfg.clone();
    cfg.apply_env_overrides();
    let start = Instant::now();
    let log_phase =
        |phase: &str| log::info!("  ALG_T {phase}: {:.2}s", start.elapsed().as_secs_f64());

    PlacerPipeline::prepare_discrete(ctx, cfg.seed, cfg.init_strategy)?;
    log_phase("prepare_discrete");
    crate::solver::set_solver_threads(cfg.num_threads);
    let (cell_to_idx, idx_to_cell) = init::collect_movable_cells(ctx);
    if idx_to_cell.is_empty() {
        return PlacerPipeline::validate(ctx);
    }
    let solve_pool = ThreadPoolBuilder::new()
        .num_threads(cfg.num_threads.max(1))
        .build()
        .map_err(|e| PlacerError::PlacementFailed(format!("thread pool: {e}")))?;
    let mut network = PipeNetwork::from_context(ctx, &cfg);
    log_phase("network");

    let mut positions = initial_positions(ctx, cfg.init_strategy, &idx_to_cell);
    if cfg.diagnostics.wants(Report::CellDistribution) {
        report::cell_distribution("init", &positions, &network);
    }
    let cell_buckets: Vec<_> = idx_to_cell
        .iter()
        .map(|&cell_id| ctx.resolve_bucket(ctx.design.cell(cell_id).cell_type))
        .collect();
    let cell_pin_weights: Vec<f64> = idx_to_cell
        .iter()
        .map(|&cell_id| {
            let ports = ctx.design.cell(cell_id).ports();
            ports.values().filter(|port| port.net().is_some()).count() as f64
        })
        .collect();
    let inputs = DescentInputs {
        cell_to_idx: &cell_to_idx,
        idx_to_cell: &idx_to_cell,
        cell_buckets: &cell_buckets,
        cell_pin_weights: &cell_pin_weights,
        type_aware: &TypeAwarePlacement::build(ctx, 0, 0),
        solve_pool: &solve_pool,
    };

    if cfg.warmup.starts >= 2 {
        positions = best_warmup_positions(ctx, &mut network, &cfg, &inputs)?;
    }
    coord_descent::descend(ctx, &mut positions, &mut network, &cfg, &inputs);
    log_phase("dcd_done");

    if cfg.diagnostics.wants(Report::SpanUtilization) {
        network.report_span_utilization();
    }
    if cfg.diagnostics.wants(Report::Wirelength) {
        let hpwl = report::continuous_hpwl(ctx, &cell_to_idx, &positions);
        log::info!("Pre-legalization: HPWL={hpwl:.0}");
    }
    if cfg.diagnostics.wants(Report::CellDistribution) {
        report::cell_distribution("DCD-end", &positions, &network);
    }

    let Positions { x, y } = &positions;
    legalize::legalize(ctx, &idx_to_cell, x, y, &cfg.legalization)?;
    log_phase("legalize_done");

    if cfg.diagnostics.wants(Report::Routability) {
        report::routability(ctx);
    }
    if cfg.diagnostics.wants(Report::Wirelength) {
        placer_report::report_post_legalization(ctx);
    }
    if cfg.diagnostics.wants(Report::TopNets) {
        placer_report::report_top_net_hpwl(ctx, 10);
    }
    placer_report::dump_position_csv_from_env(ctx, "EISENJOCH_OT_DUMP_CSV", &idx_to_cell, x, y)
        .expect("dump placement CSV");
    PlacerPipeline::validate(ctx)
}

fn initial_positions(ctx: &Context, strategy: InitStrategy, cells: &[CellId]) -> Positions {
    let mut positions = Positions {
        x: vec![0.0; cells.len()],
        y: vec![0.0; cells.len()],
    };
    let Positions { x, y } = &mut positions;
    match strategy {
        InitStrategy::Centroid => init::init_positions_center_drop(ctx, cells, x, y),
        InitStrategy::Topological => init::init_positions_topological(ctx, cells, x, y),
        InitStrategy::RandomBel | InitStrategy::Uniform => {
            init::init_positions_from_bels(ctx, cells, x, y);
        }
    }
    positions
}

/// Runs the short warm-up descents and returns the lowest-energy result. Cells
/// stay in their valid bucket; only which valid BEL each one gets changes.
fn best_warmup_positions(
    ctx: &mut Context,
    network: &mut PipeNetwork,
    cfg: &OptTransPlacerCfg,
    inputs: &DescentInputs<'_>,
) -> Result<Positions, PlacerError> {
    let starts = cfg.warmup.starts;
    let warmup_cfg = OptTransPlacerCfg {
        max_outer_iters: cfg.warmup.iters,
        ..cfg.clone()
    };
    let mut best: Option<(f64, Positions)> = None;
    for k in 0..starts {
        let seed = cfg
            .seed
            .wrapping_add(k as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ctx.reseed_rng(seed);
        for &cell_id in inputs.idx_to_cell {
            let cell = ctx.design.cell(cell_id);
            if let Some(bel) = cell.bel.filter(|_| !cell.bel_strength.is_locked()) {
                ctx.unbind_bel(bel);
            }
        }
        init::initial_placement(ctx)?;
        let mut positions = initial_positions(ctx, InitStrategy::RandomBel, inputs.idx_to_cell);
        network.reset();
        let energy = coord_descent::descend(ctx, &mut positions, network, &warmup_cfg, inputs);
        log::info!(
            "  Warmup {}/{starts}: seed=0x{seed:x} energy={energy:.1}",
            k + 1
        );
        if best.as_ref().is_none_or(|&(lowest, _)| energy < lowest) {
            best = Some((energy, positions));
        }
    }
    network.reset();
    let (energy, positions) = best.expect("the warm-up has at least two starts");
    log::info!("Warmup selected: energy={energy:.1} (continuing with full DCD)");
    Ok(positions)
}
