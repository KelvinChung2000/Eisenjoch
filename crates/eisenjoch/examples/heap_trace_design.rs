//! HeAP counterpart to `ot_trace_design`, to compare wall-clock and peak RSS per iteration.
//!
//!   EISENJOCH_HEAP_TRACE_CHIPDB=chip_database/xc7_large.bin EISENJOCH_HEAP_MAX_ITERS=20 \
//!   EISENJOCH_HEAP_TRACE_DESIGN=benchmark/ispd/generated/2016/FPGA01/FPGA01.json \
//!   cargo run --release --example heap_trace_design
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the result goes to stdout and the trace to stderr"
)]

mod common;

use common::{
    heap_cfg, load_chipdb, net_metric_wirelength, packed_context, report_congestion, required,
    spawn_rss_sampler,
};
use eisenjoch::env::flag;
use eisenjoch::metrics::{total_hpwl, total_line_estimate};
use eisenjoch::placer::heap::PlacerHeap;
use eisenjoch::placer::routability::check_routability_global;
use eisenjoch::placer::Placer;
use std::time::Instant;

fn main() {
    eisenjoch::logging::to_stderr();
    spawn_rss_sampler();
    let chipdb = required("EISENJOCH_HEAP_TRACE_CHIPDB");
    let design = required("EISENJOCH_HEAP_TRACE_DESIGN");
    eprintln!("chipdb: {chipdb}\ndesign: {design}");

    let start = Instant::now();
    let mut ctx = packed_context(load_chipdb(chipdb, None), design);
    eprintln!("load+pack: {:.1}s", start.elapsed().as_secs_f64());

    let cfg = heap_cfg();
    eprintln!("cfg: max_iterations={}", cfg.max_iterations);
    let start = Instant::now();
    PlacerHeap.place(&mut ctx, &cfg).expect("place");
    let place_secs = start.elapsed().as_secs_f64();

    if flag("EISENJOCH_OT_CHECK_CONGESTION") {
        report_congestion(&ctx, "heap");
    }
    if flag("EISENJOCH_OT_CHECK_ROUTABILITY") {
        let report = check_routability_global(&ctx);
        eprintln!(
            "Routability (global): {} nets ({} skipped) in {:.1}ms, {} infeasible, {} inconclusive",
            report.n_checked,
            report.n_skipped,
            report.elapsed_ms,
            report.infeasible.len(),
            report.n_inconclusive
        );
    }

    let cells = ctx.design.iter_alive_cells();
    let (placed, unplaced): (Vec<_>, Vec<_>) = cells.partition(|(_, cell)| cell.bel.is_some());
    let unplaced = unplaced.len();
    eprintln!("cells: placed={} unplaced={unplaced}", placed.len());
    assert_eq!(
        unplaced, 0,
        "HeAP left {unplaced} cells unplaced, which makes HPWL look better than it is"
    );

    let (wl, nets) = net_metric_wirelength(&ctx);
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
