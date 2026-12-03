//! Beckmann OT placement: outer Dial-logit solves cache soft-cost fields, inner
//! discrete coordinate descent moves cells to minimum-cost nodes.

use crate::common::IdString;
use crate::context::Context;
use crate::placer::init;
use crate::placer::pipeline::PlacerPipeline;
use crate::placer::report;
use crate::placer::PlacerError;
use rayon::{prelude::*, ThreadPoolBuilder};

use crate::placer::type_aware::TypeAwarePlacement;

use super::config::OptTransPlacerCfg;
use super::coord_descent::DcdInputs;
use super::network::PipeNetwork;
use super::resistance::ResistanceModel;

pub fn place_opt_trans(ctx: &mut Context, cfg: &OptTransPlacerCfg) -> Result<(), PlacerError> {
    let mut cfg = cfg.clone();
    cfg.apply_env_overrides();
    let t_alg = std::time::Instant::now();
    PlacerPipeline::prepare_discrete(ctx, cfg.seed, cfg.init_strategy)?;
    eprintln!(
        "  ALG_T prepare_discrete: {:.1}s",
        t_alg.elapsed().as_secs_f64()
    );
    crate::solver::set_solver_threads(cfg.num_threads);

    let target_scale = 1.0;
    let (cell_to_idx, idx_to_cell) = init::collect_movable_cells(ctx);
    eprintln!(
        "  ALG_T collect_movable: {:.1}s",
        t_alg.elapsed().as_secs_f64()
    );
    let alive_net_ids: Vec<_> = ctx
        .design
        .iter_alive_nets()
        .map(|(net_id, _)| net_id)
        .collect();
    let n = idx_to_cell.len();
    if n == 0 {
        PlacerPipeline::validate(ctx)?;
        return Ok(());
    }

    let mut cell_x = vec![0.0; n];
    let mut cell_y = vec![0.0; n];
    let phys_max_x = (ctx.chipdb().width() - 1) as f64;
    let phys_max_y = (ctx.chipdb().height() - 1) as f64;
    let phys_grid_w = ctx.chipdb().width() as usize;
    let phys_grid_h = ctx.chipdb().height() as usize;
    let solve_pool = ThreadPoolBuilder::new()
        .num_threads(cfg.num_threads.max(1))
        .build()
        .map_err(|e| PlacerError::PlacementFailed(format!("thread pool: {e}")))?;
    eprintln!("  ALG_T pre_network: {:.1}s", t_alg.elapsed().as_secs_f64());
    let mut network = PipeNetwork::from_context(ctx, target_scale);
    eprintln!("  ALG_T network: {:.2}s", t_alg.elapsed().as_secs_f64());

    match cfg.init_strategy {
        super::config::InitStrategy::Centroid => {
            init::init_positions_center_drop(ctx, &idx_to_cell, &mut cell_x, &mut cell_y);
        }
        super::config::InitStrategy::Topological => {
            init::init_positions_topological(ctx, &idx_to_cell, &mut cell_x, &mut cell_y);
        }
        _ => {
            init::init_positions_from_bels(ctx, &idx_to_cell, &mut cell_x, &mut cell_y);
        }
    }

    if crate::env::flag("EISENJOCH_OT_DUMP_DIST") {
        report_distribution("init", &cell_x, &cell_y, phys_max_x, phys_max_y);
    }

    solve_pool.install(|| {
        cell_x.par_iter_mut().for_each(|v| *v -= network.x0 as f64);
        cell_y.par_iter_mut().for_each(|v| *v -= network.y0 as f64);
    });

    let type_aware = TypeAwarePlacement::build(ctx, network.x0, network.y0);
    let cell_buckets: Vec<IdString> = idx_to_cell
        .iter()
        .map(|&ci| ctx.resolve_bucket(ctx.design.cell(ci).cell_type))
        .collect();
    let cell_pin_weights: Vec<f64> = idx_to_cell
        .iter()
        .map(|&ci| {
            let cell = ctx.cell(ci);
            cell.ports()
                .filter(|pin| cell.port_net(pin.port).is_some())
                .count() as f64
        })
        .collect();

    let resistance_model = ResistanceModel;
    let dcd_inputs = DcdInputs {
        cell_to_idx: &cell_to_idx,
        idx_to_cell: &idx_to_cell,
        alive_net_ids: &alive_net_ids,
        solve_pool: &solve_pool,
        resistance_model: &resistance_model,
        type_aware: &type_aware,
        cell_buckets: &cell_buckets,
        cell_pin_weights: &cell_pin_weights,
        phys_max_x,
        phys_max_y,
        phys_grid_w,
        phys_grid_h,
    };

    eprintln!(
        "Coordinate descent mode: {} cells, scale {:.2}",
        n, target_scale
    );

    // `EISENJOCH_OT_WARMUP_STARTS`: run N short random-start DCDs and keep the
    // lowest-energy one; the energy landscape has several basins.
    let warmup_starts = crate::env::var::<usize>("EISENJOCH_OT_WARMUP_STARTS").unwrap_or(0);
    let warmup_iters = crate::env::var::<usize>("EISENJOCH_OT_WARMUP_ITERS").unwrap_or(5);

    if warmup_starts >= 2 {
        eprintln!(
            "Warmup multi-start: {} candidates × {} iters",
            warmup_starts, warmup_iters
        );
        let mut best_energy = f64::INFINITY;
        let mut best_x = cell_x.clone();
        let mut best_y = cell_y.clone();

        for k in 0..warmup_starts {
            let mut wx = cell_x.clone();
            let mut wy = cell_y.clone();
            // Cells stay in their valid bucket; only which valid BEL they get changes.
            let warmup_seed = cfg
                .seed
                .wrapping_add(k as u64)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
            ctx.reseed_rng(warmup_seed);
            for &cid in &idx_to_cell {
                if let Some(bel) = ctx.design.cell(cid).bel {
                    if !ctx.design.cell(cid).bel_strength.is_locked() {
                        ctx.unbind_bel(bel);
                    }
                }
            }
            init::initial_placement(ctx)?;
            init::init_positions_from_bels(ctx, &idx_to_cell, &mut wx, &mut wy);
            solve_pool.install(|| {
                wx.par_iter_mut().for_each(|v| *v -= network.x0 as f64);
                wy.par_iter_mut().for_each(|v| *v -= network.y0 as f64);
            });

            network.reset();

            let mut warmup_cfg = cfg.clone();
            warmup_cfg.max_outer_iters = warmup_iters;
            let energy = super::coord_descent::run_inner_outer(
                ctx,
                &mut wx,
                &mut wy,
                &mut network,
                &warmup_cfg,
                &dcd_inputs,
            );
            eprintln!(
                "  Warmup {}/{}: seed=0x{:x} energy={:.1}",
                k + 1,
                warmup_starts,
                warmup_seed,
                energy
            );
            if energy < best_energy {
                best_energy = energy;
                best_x = wx;
                best_y = wy;
            }
        }

        eprintln!(
            "Warmup selected: energy={:.1} (continuing with full DCD)",
            best_energy
        );
        cell_x = best_x;
        cell_y = best_y;
        network.reset();
    }

    super::coord_descent::run_inner_outer(
        ctx,
        &mut cell_x,
        &mut cell_y,
        &mut network,
        &cfg,
        &dcd_inputs,
    );
    eprintln!("  ALG_T dcd_done: {:.2}s", t_alg.elapsed().as_secs_f64());
    super::coord_descent::report_collect_time();

    if crate::env::flag("EISENJOCH_OT_DUMP_SPAN_USAGE") {
        network.report_span_utilization("post-DCD");
    }

    let phys_x: Vec<f64> = cell_x.iter().map(|x| x + network.x0 as f64).collect();
    let phys_y: Vec<f64> = cell_y.iter().map(|y| y + network.y0 as f64).collect();

    // `EISENJOCH_OT_REPORT_HPWL=1`: report two wirelength passes no placement
    // decision reads; off by default so place time excludes measurement.
    let report_hpwl = crate::env::flag("EISENJOCH_OT_REPORT_HPWL");
    if report_hpwl {
        let pre_legal_hpwl = continuous_hpwl(ctx, &cell_to_idx, &phys_x, &phys_y);
        eprintln!("Pre-legalization: HPWL={:.0}", pre_legal_hpwl);
    }

    if crate::env::flag("EISENJOCH_OT_DUMP_DIST") {
        report_distribution("DCD-end", &phys_x, &phys_y, phys_max_x, phys_max_y);
    }

    crate::placer::legalize::legalize(ctx, &idx_to_cell, &phys_x, &phys_y, &cfg.legalization)?;
    eprintln!(
        "  ALG_T legalize_done: {:.2}s",
        t_alg.elapsed().as_secs_f64()
    );

    if crate::env::flag("EISENJOCH_OT_CHECK_ROUTABILITY") {
        let report_g = crate::placer::routability::check_routability_global(ctx);
        eprintln!(
            "Routability (global): {} nets ({} skipped) in {:.1}ms, {} infeasible, {} inconclusive",
            report_g.n_checked,
            report_g.n_skipped,
            report_g.elapsed_ms,
            report_g.infeasible.len(),
            report_g.n_inconclusive
        );
        for inf in report_g.infeasible.iter().take(15) {
            let net = ctx.net(inf.net_id);
            let name = ctx.name_of(net.name_id());
            eprintln!(
                "  global-infeasible: net='{}' driver={:?} unreached={}",
                name,
                inf.driver_wire,
                inf.unreached.len()
            );
        }

        let report_p = crate::placer::routability::check_routability(ctx);
        eprintln!(
            "Routability (per-pair): {} nets ({} skipped), {} pairs in {:.1}ms, {} infeasible, {} inconclusive",
            report_p.n_checked,
            report_p.n_skipped,
            report_p.n_pairs,
            report_p.elapsed_ms,
            report_p.infeasible.len(),
            report_p.n_inconclusive
        );
        for inf in report_p.infeasible.iter().take(15) {
            let net = ctx.net(inf.net_id);
            let name = ctx.name_of(net.name_id());
            eprintln!(
                "  perpair-infeasible: net='{}' driver={:?} unreached={}",
                name,
                inf.driver_wire,
                inf.unreached.len()
            );
        }
    }

    if report_hpwl {
        report::report_post_legalization(ctx);
    }
    // `EISENJOCH_OT_REPORT_TOP_NETS`: costly wirelength ranking, off by default.
    if crate::env::flag("EISENJOCH_OT_REPORT_TOP_NETS") {
        report::report_top_net_hpwl(ctx, 10);
    }
    report::dump_position_csv_from_env(
        ctx,
        "EISENJOCH_OT_DUMP_CSV",
        &idx_to_cell,
        &phys_x,
        &phys_y,
    )
    .expect("dump placement CSV");

    PlacerPipeline::validate(ctx)?;
    Ok(())
}

const OCCUPANCY_BINS: usize = 8;

fn report_distribution(stage: &str, x: &[f64], y: &[f64], max_x: f64, max_y: f64) {
    let n = x.len();
    if n == 0 {
        eprintln!("[dist {}] empty", stage);
        return;
    }
    let nf = n as f64;
    let mean_x: f64 = x.iter().sum::<f64>() / nf;
    let mean_y: f64 = y.iter().sum::<f64>() / nf;
    let var_x: f64 = x.iter().map(|v| (v - mean_x).powi(2)).sum::<f64>() / nf;
    let var_y: f64 = y.iter().map(|v| (v - mean_y).powi(2)).sum::<f64>() / nf;
    let mut observed_min_x = f64::INFINITY;
    let mut observed_max_x = f64::NEG_INFINITY;
    let mut observed_min_y = f64::INFINITY;
    let mut observed_max_y = f64::NEG_INFINITY;
    for i in 0..n {
        if x[i] < observed_min_x {
            observed_min_x = x[i];
        }
        if x[i] > observed_max_x {
            observed_max_x = x[i];
        }
        if y[i] < observed_min_y {
            observed_min_y = y[i];
        }
        if y[i] > observed_max_y {
            observed_max_y = y[i];
        }
    }
    let bin_width = (max_x + 1.0) / OCCUPANCY_BINS as f64;
    let bin_height = (max_y + 1.0) / OCCUPANCY_BINS as f64;
    let mut bins = [[0u32; OCCUPANCY_BINS]; OCCUPANCY_BINS];
    for i in 0..n {
        let bx = ((x[i] / bin_width).floor() as i32).clamp(0, OCCUPANCY_BINS as i32 - 1) as usize;
        let by = ((y[i] / bin_height).floor() as i32).clamp(0, OCCUPANCY_BINS as i32 - 1) as usize;
        bins[by][bx] += 1;
    }
    let mut near_centroid = 0u32;
    for i in 0..n {
        let dx = (x[i] - mean_x).abs();
        let dy = (y[i] - mean_y).abs();
        if dx <= 1.0 && dy <= 1.0 {
            near_centroid += 1;
        }
    }
    eprintln!(
        "[dist {}] n={} centroid=({:.1},{:.1}) std=({:.2},{:.2}) bbox=({:.0},{:.0})-({:.0},{:.0}) piled<=1tile={:.1}%",
        stage, n, mean_x, mean_y, var_x.sqrt(), var_y.sqrt(),
        observed_min_x, observed_min_y, observed_max_x, observed_max_y,
        100.0 * near_centroid as f64 / nf,
    );
    eprintln!("[dist {}] 8x8 occupancy (row top->bottom):", stage);
    for row in (0..OCCUPANCY_BINS).rev() {
        let line: Vec<String> = bins[row].iter().map(|c| format!("{:>6}", c)).collect();
        eprintln!("  {}", line.join(" "));
    }
}

/// HPWL from continuous cell positions; mirrors `metrics::wirelength::total_hpwl`.
fn continuous_hpwl(
    ctx: &Context,
    cell_to_idx: &rustc_hash::FxHashMap<crate::netlist::CellId, usize>,
    phys_x: &[f64],
    phys_y: &[f64],
) -> f64 {
    use rayon::prelude::*;

    let net_ids: Vec<crate::netlist::NetId> =
        ctx.design.iter_alive_nets().map(|(id, _)| id).collect();

    net_ids
        .par_iter()
        .map(|&net_id| {
            let net = ctx.net(net_id);
            if !net.is_alive() || net.users().is_empty() {
                return 0.0;
            }
            let Some(driver_pin) = net.driver_cell_port() else {
                return 0.0;
            };

            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;

            let mut visit = |cid: crate::netlist::CellId| {
                if let Some(&idx) = cell_to_idx.get(&cid) {
                    min_x = min_x.min(phys_x[idx]);
                    max_x = max_x.max(phys_x[idx]);
                    min_y = min_y.min(phys_y[idx]);
                    max_y = max_y.max(phys_y[idx]);
                    return;
                }
                let cell = ctx.design.cell(cid);
                if let Some(root_id) = cell.cluster {
                    if root_id != cid {
                        if let Some(&ridx) = cell_to_idx.get(&root_id) {
                            let x = phys_x[ridx] + cell.constr_x as f64;
                            let y = phys_y[ridx] + cell.constr_y as f64;
                            min_x = min_x.min(x);
                            max_x = max_x.max(x);
                            min_y = min_y.min(y);
                            max_y = max_y.max(y);
                            return;
                        }
                    }
                }
                if let Some(bel) = cell.bel {
                    let loc = ctx.bel(bel).loc();
                    min_x = min_x.min(loc.x as f64);
                    max_x = max_x.max(loc.x as f64);
                    min_y = min_y.min(loc.y as f64);
                    max_y = max_y.max(loc.y as f64);
                }
            };

            visit(driver_pin.cell);
            for u in net.users() {
                if u.is_valid() {
                    visit(u.cell);
                }
            }

            if min_x.is_finite() {
                (max_x - min_x) + (max_y - min_y)
            } else {
                0.0
            }
        })
        .sum()
}
