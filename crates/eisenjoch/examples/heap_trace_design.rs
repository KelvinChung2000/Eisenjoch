//! HeAP counterpart to `ot_trace_design`: same chipdb, same design, same load
//! path, so placer wall-clock and peak RSS are directly comparable.
//!
//! It exists to answer "how long *should* this design take?" — `opt_trans`
//! being slow is only meaningful against the algorithm it is standing in for.
//! Both placers default to 20 outer iterations, so the comparison is at equal
//! iteration counts.
//!
//!   EISENJOCH_HEAP_TRACE_CHIPDB=chip_database/xc7_large.bin \
//!   EISENJOCH_HEAP_TRACE_DESIGN=benchmark/ispd/generated/2016/FPGA01/FPGA01.json \
//!   cargo run --release --example heap_trace_design
//!
//!   EISENJOCH_HEAP_MAX_ITERS=n   override the outer iteration count

use eisenjoch::chipdb::ChipDb;
use eisenjoch::context::Context;
use eisenjoch::frontend::parse_json;
use eisenjoch::metrics::{total_hpwl, total_line_estimate};
use eisenjoch::packer;
use eisenjoch::placer::heap::{PlacerHeap, PlacerHeapCfg};
use eisenjoch::placer::place_common::{get_net_metric, MetricType, WirelenT};
use eisenjoch::placer::Placer;
use std::env;
use std::path::Path;
use std::time::Instant;

fn required(var: &str) -> String {
    env::var(var).unwrap_or_else(|_| panic!("{var} must be set"))
}

/// Background RSS sampler, byte-for-byte the behaviour of `ot_trace_design`'s
/// so the two logs can be compared with the same greps.
fn spawn_rss_sampler() {
    std::thread::spawn(|| {
        let t0 = Instant::now();
        loop {
            let s = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
            let field = |name: &str| -> usize {
                for line in s.lines() {
                    if let Some(rest) = line.strip_prefix(name) {
                        return rest
                            .split_whitespace()
                            .next()
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                    }
                }
                0
            };
            eprintln!(
                "RSS_SAMPLE t={:.1}s rss={:.0}MB hwm={:.0}MB",
                t0.elapsed().as_secs_f64(),
                field("VmRSS:") as f64 / 1024.0,
                field("VmHWM:") as f64 / 1024.0,
            );
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
}

/// Sum of `get_net_metric(WIRELENGTH)` over every net — the same referee
/// `npnr_baseline_placers` uses, validated against upstream's own function.
fn score(ctx: &Context) -> (WirelenT, usize) {
    let mut total: WirelenT = 0;
    let mut nets = 0usize;
    let mut tns = 0.0;
    for net_idx in ctx.design.iter_net_indices() {
        let net = ctx.net(net_idx);
        if !net.is_alive() {
            continue;
        }
        nets += 1;
        total += get_net_metric(ctx, net.id(), MetricType::Wirelength, &mut tns);
    }
    (total, nets)
}

/// Router-agnostic congestion of the placement currently bound in `ctx`.
///
/// Demand is one Bresenham line per driver-sink pair and capacity is the
/// chipdb wire count over four, so the absolute ratio is an overcount on
/// high-fanout nets. It is comparable between two placements of the same
/// design on the same device, which is what it is used for here.
fn report_congestion(ctx: &eisenjoch::context::Context, tag: &str) {
    use eisenjoch::metrics::congestion::estimate_congestion;
    let report = estimate_congestion(ctx, 1.0);
    let w = report.h_congestion.first().map_or(0, |r| r.len());
    let h = report.h_congestion.len();
    let mut over = 0usize;
    let mut interior_over = 0usize;
    let mut cost = 0.0f64;
    for y in 0..h {
        for x in 0..w {
            for grid in [&report.h_congestion, &report.v_congestion] {
                let r = grid[y][x];
                cost += r * r;
                if r > 1.0 {
                    over += 1;
                    if x > 0 && y > 0 && x + 1 < w && y + 1 < h {
                        interior_over += 1;
                    }
                }
            }
        }
    }
    eprintln!(
        "CONGESTION[{tag}] avg={:.4} max={:.1} over_cap={over} interior_over={interior_over} \
cost={cost:.3e}",
        report.avg_congestion, report.max_congestion,
    );
}

fn main() {
    spawn_rss_sampler();
    let chipdb = required("EISENJOCH_HEAP_TRACE_CHIPDB");
    let design = required("EISENJOCH_HEAP_TRACE_DESIGN");
    eprintln!("chipdb: {chipdb}");
    eprintln!("design: {design}");

    let t_load = Instant::now();
    let db = ChipDb::load(Path::new(&chipdb)).expect("load chipdb");
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(&design).expect("read design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parse design");
    packer::pack(&mut ctx, None).expect("pack");
    eprintln!("load+pack: {:.1}s", t_load.elapsed().as_secs_f64());

    let mut cfg = PlacerHeapCfg {
        seed: 42,
        ..PlacerHeapCfg::default()
    };
    if let Ok(v) = env::var("EISENJOCH_HEAP_MAX_ITERS") {
        cfg.max_iterations = v
            .parse()
            .expect("EISENJOCH_HEAP_MAX_ITERS must be an integer");
    }
    eprintln!("cfg: max_iterations={}", cfg.max_iterations);

    let t_place = Instant::now();
    PlacerHeap.place(&mut ctx, &cfg).expect("place");
    let place_secs = t_place.elapsed().as_secs_f64();

    // Same gate and same metric opt_trans applies to its own result, so the two
    // placements can be compared on routability rather than wirelength alone.
    if std::env::var("EISENJOCH_OT_CHECK_CONGESTION")
        .ok()
        .as_deref()
        == Some("1")
    {
        report_congestion(&ctx, "heap");
    }

    if std::env::var("EISENJOCH_OT_CHECK_ROUTABILITY")
        .ok()
        .as_deref()
        == Some("1")
    {
        let report = eisenjoch::placer::routability::check_routability_global(&ctx);
        eprintln!(
            "Routability (global): {} nets ({} skipped) in {:.1}ms, {} infeasible, {} inconclusive",
            report.n_checked,
            report.n_skipped,
            report.elapsed_ms,
            report.infeasible.len(),
            report.n_inconclusive
        );
    }

    // Two metrics on purpose. `total_hpwl` is what opt_trans's own
    // post-legalization line reports, so it is the only one comparable against
    // `ot_trace_design`'s output; `get_net_metric` is the referee validated
    // against upstream nextpnr. Printing both keeps the comparison honest and
    // shows how far apart the two definitions actually are.
    // Guard the comparison: an unplaced or origin-stacked cell would make the
    // HPWL look *better*, not worse, so the count has to be checked before any
    // quality claim is made from it.
    let mut placed = 0usize;
    let mut unplaced = 0usize;
    for (c, _) in ctx.design.iter_alive_cells() {
        if ctx.cell(c).bel().is_some() {
            placed += 1
        } else {
            unplaced += 1
        }
    }
    eprintln!("cells: placed={placed} unplaced={unplaced}");
    assert_eq!(unplaced, 0, "HeAP left {unplaced} cells unplaced");

    let (wl, nets) = score(&ctx);
    let hpwl = total_hpwl(&ctx);
    let line = total_line_estimate(&ctx);
    eprintln!("HeAP place: {place_secs:.1}s");
    eprintln!("Post-placement: HPWL={hpwl:.0}, line={line:.0}");
    eprintln!("HeAP get_net_metric: {wl} over {nets} nets");
    println!(
        "HEAP_RESULT place_secs={place_secs:.2} total_hpwl={hpwl:.0} line={line:.0} \
get_net_metric={wl} nets={nets}"
    );
}
