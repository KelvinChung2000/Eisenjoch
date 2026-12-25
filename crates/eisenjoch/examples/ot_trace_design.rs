//! Print the per-iteration `E_decomp` lines of `opt_trans`. `EISENJOCH_OT_*` picks the arm.
//!
//!   EISENJOCH_OT_TRACE_CHIPDB=chip_database/xc7_large.bin EISENJOCH_OT_MAX_ITERS=20 \
//!   EISENJOCH_OT_TRACE_DESIGN=benchmark/ispd/generated/2016/FPGA01/FPGA01.json \
//!   cargo run --release --example ot_trace_design
#![expect(clippy::print_stderr, reason = "the trace goes to stderr")]

mod common;

use common::{load_chipdb, packed_context, report_congestion, required, spawn_rss_sampler};
use eisenjoch::env::flag;
use eisenjoch::metrics::total_hpwl;
use eisenjoch::placer::opt_trans::{OptTransPlacerCfg, PlacerOptTrans};
use eisenjoch::placer::Placer;
use std::time::Instant;

fn main() {
    eisenjoch::logging::to_stderr();
    spawn_rss_sampler();
    let chipdb = required("EISENJOCH_OT_TRACE_CHIPDB");
    let design = required("EISENJOCH_OT_TRACE_DESIGN");
    eprintln!("chipdb: {chipdb}\ndesign: {design}");
    let mut ctx = packed_context(load_chipdb(chipdb, None), design);

    let mut cfg = OptTransPlacerCfg {
        seed: 42,
        report_interval: 1,
        ..OptTransPlacerCfg::default()
    };
    cfg.apply_env_overrides();
    eprintln!(
        "cfg: max_outer_iters={} blend_alpha={} hardening_step={} graph_model={:?}",
        cfg.max_outer_iters, cfg.blend_alpha, cfg.hardening_step, cfg.graph_model,
    );

    let start = Instant::now();
    PlacerOptTrans.place(&mut ctx, &cfg).expect("place");
    let place_secs = start.elapsed().as_secs_f64();
    eprintln!(
        "OT_RESULT place_secs={place_secs:.2} total_hpwl={:.0}",
        total_hpwl(&ctx)
    );
    if flag("EISENJOCH_OT_CHECK_CONGESTION") {
        report_congestion(&ctx, "opt_trans");
    }
}
