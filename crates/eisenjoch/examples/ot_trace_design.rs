//! Run `opt_trans` on any (chipdb, design) pair, printing per-iteration `E_decomp`
//! lines on stderr. Both env vars are required; `benchmark/**/*.json` is gitignored,
//! so the designs exist only in the main checkout.
//!
//!   EISENJOCH_OT_TRACE_CHIPDB=chip_database/xc7_large.bin \
//!   EISENJOCH_OT_TRACE_DESIGN=benchmark/ispd/generated/2016/FPGA01/FPGA01.json \
//!   EISENJOCH_OT_MAX_ITERS=20 cargo run --release --example ot_trace_design
//!
//! Congestion arms are selected purely through the placer's own env knobs:
//!   EISENJOCH_OT_BPR_ALPHA=0     disable both BPR channels (wire + switch matrix)
//!   EISENJOCH_OT_HARDEN_STEP=x   enable the non-decaying PathFinder history term

use eisenjoch::chipdb::ChipDb;
use eisenjoch::context::Context;
use eisenjoch::frontend::parse_json;
use eisenjoch::packer;
use eisenjoch::placer::opt_trans::{OptTransPlacerCfg, PlacerOptTrans};
use eisenjoch::placer::Placer;
use std::env;
use std::path::Path;

fn required(var: &str) -> String {
    env::var(var).unwrap_or_else(|_| panic!("{var} must be set"))
}

/// Prints VmRSS/VmHWM every 250ms on stderr, interleaved with the placer's phase markers.
fn spawn_rss_sampler() {
    std::thread::spawn(|| {
        let t0 = std::time::Instant::now();
        loop {
            let s = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
            let field = |name: &str| -> usize {
                for line in s.lines() {
                    if let Some(rest) = line.strip_prefix(name) {
                        return rest
                            .split_whitespace()
                            .next()
                            .and_then(|v| v.parse::<usize>().ok())
                            .expect("parse /proc field");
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

/// Router-agnostic congestion: one Bresenham line per driver-sink pair against a quarter
/// of the chipdb wire count. Overcounts high fanout; compare only placements of one design.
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
    let chipdb = required("EISENJOCH_OT_TRACE_CHIPDB");
    let design = required("EISENJOCH_OT_TRACE_DESIGN");
    eprintln!("chipdb: {chipdb}");
    eprintln!("design: {design}");

    let db = ChipDb::load(Path::new(&chipdb)).expect("load chipdb");
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(&design).expect("read design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parse design");
    packer::pack(&mut ctx, None).expect("pack");

    let mut cfg = OptTransPlacerCfg {
        seed: 42,
        report_interval: 1,
        ..OptTransPlacerCfg::default()
    };
    // Every other knob comes from the placer's env overrides, so an arm is exactly the
    // vars on the command line.
    cfg.apply_env_overrides();
    eprintln!(
        "cfg: max_outer_iters={} blend_alpha={} hardening_step={} graph_model={:?}",
        cfg.max_outer_iters, cfg.blend_alpha, cfg.hardening_step, cfg.graph_model,
    );

    // Times only the placer call, as `heap_trace_design` does.
    let t_place = std::time::Instant::now();
    PlacerOptTrans.place(&mut ctx, &cfg).expect("place");
    let place_secs = t_place.elapsed().as_secs_f64();
    eprintln!(
        "OT_RESULT place_secs={:.2} total_hpwl={:.0}",
        place_secs,
        eisenjoch::metrics::wirelength::total_hpwl(&ctx),
    );
    if std::env::var("EISENJOCH_OT_CHECK_CONGESTION")
        .ok()
        .as_deref()
        == Some("1")
    {
        report_congestion(&ctx, "opt_trans");
    }
}
