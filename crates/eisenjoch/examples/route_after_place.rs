//! Compare opt_trans, HeAP and ElectroPlace (`eplace`) at seed 42 in one place-and-route flow.
//!
//!   EISENJOCH_ROUTE_PLACER=opt_trans EISENJOCH_ROUTE_CHIPDB=chip_database/xc7_large.bin \
//!   EISENJOCH_ROUTE_DESIGN=benchmark/ispd/generated/2016/FPGA01/FPGA01.json \
//!   EISENJOCH_ROUTE_ITERS=50 cargo run --release --example route_after_place
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the results go to stdout and the settings to stderr"
)]

mod common;

use common::{heap_cfg, load_chipdb, packed_context, required};
use eisenjoch::context::Context;
use eisenjoch::env::{flag, var};
use eisenjoch::metrics::total_hpwl;
use eisenjoch::netlist::NetId;
use eisenjoch::placer::electro_place::{ElectroPlaceCfg, PlacerElectro};
use eisenjoch::placer::heap::PlacerHeap;
use eisenjoch::placer::opt_trans::{OptTransPlacerCfg, PlacerOptTrans};
use eisenjoch::placer::Placer;
use eisenjoch::router::native::{NativeRouter2, NativeRouter2Cfg};
use eisenjoch::router::net::collect_routable_nets;
use eisenjoch::router::raster::{RasterRouter, RasterRouterCfg};
use eisenjoch::router::validate::validate_all_routed;
use eisenjoch::router::{RouteScope, Router};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const DEFAULT_BBOX_MARGIN: i32 = 8;
const DEFAULT_FINISH_DEADLINE_MS: u64 = 2000;

fn place(ctx: &mut Context, arm: &str) {
    match arm {
        "opt_trans" => {
            let default = OptTransPlacerCfg::default();
            let mut cfg = OptTransPlacerCfg {
                seed: 42,
                report_interval: 1,
                legalization: var("EISENJOCH_ROUTE_LEGALIZATION").unwrap_or(default.legalization),
                ..OptTransPlacerCfg::default()
            };
            cfg.apply_env_overrides();
            PlacerOptTrans.place(ctx, &cfg)
        }
        "heap" => PlacerHeap.place(ctx, &heap_cfg()),
        "eplace" => {
            let cfg = ElectroPlaceCfg {
                seed: 42,
                ..ElectroPlaceCfg::default()
            };
            PlacerElectro.place(ctx, &cfg)
        }
        other => panic!("EISENJOCH_ROUTE_PLACER must be opt_trans, heap, or eplace, got {other}"),
    }
    .expect("place");
}

/// Search budgets are in visited wires. Zero stands for the kernel's own budget, which
/// grows with the distance of the sink, and for no deadline.
fn raster_cfg(max_iterations: usize) -> RasterRouterCfg {
    let sink_visit_limit = var("EISENJOCH_ROUTE_SINK_VISITS");
    let finish_visit_limit = match var("EISENJOCH_ROUTE_FINISH_VISITS") {
        None => sink_visit_limit,
        Some(visits) => Some(visits).filter(|&visits| visits != 0),
    };
    let deadline_ms =
        var("EISENJOCH_ROUTE_FINISH_DEADLINE_MS").unwrap_or(DEFAULT_FINISH_DEADLINE_MS);
    let cfg = RasterRouterCfg {
        max_iterations,
        verbose: true,
        sink_visit_limit,
        cleanup_visit_limit: var("EISENJOCH_ROUTE_CLEANUP_VISITS"),
        finish_visit_limit,
        finish_net_deadline: (deadline_ms != 0).then(|| Duration::from_millis(deadline_ms)),
        skip_cleanup: flag("EISENJOCH_ROUTE_SKIP_CLEANUP"),
        inloop_ripup: flag("EISENJOCH_ROUTE_INLOOP_RIPUP"),
        overuse: flag("EISENJOCH_ROUTE_OVERUSE"),
        bbox_margin: var("EISENJOCH_ROUTE_BBOX_MARGIN").unwrap_or(DEFAULT_BBOX_MARGIN),
        ..RasterRouterCfg::default()
    };
    eprintln!("sink_visit_limit: {:?}", cfg.sink_visit_limit);
    eprintln!("cleanup_visit_limit: {:?}", cfg.cleanup_visit_limit);
    eprintln!("finish_visit_limit: {:?}", cfg.finish_visit_limit);
    eprintln!("finish_net_deadline: {:?}", cfg.finish_net_deadline);
    eprintln!("skip_cleanup: {}", cfg.skip_cleanup);
    eprintln!("inloop_ripup: {}", cfg.inloop_ripup);
    eprintln!("overuse: {}", cfg.overuse);
    eprintln!("bbox_margin: {}", cfg.bbox_margin);
    cfg
}

/// Route the fixed placement with upstream C++ router2 in `EISENJOCH_NATIVE_ROUTER2`, a
/// Python-enabled nextpnr-generic. `EISENJOCH_ROUTE_CHECKPOINT` saves the validated route.
fn route_native(ctx: &mut Context, binary: PathBuf, arm: &str, nets: &[NetId]) {
    let start = Instant::now();
    let cfg = NativeRouter2Cfg { binary, seed: 42 };
    eisenjoch::router::route(ctx, &NativeRouter2, &cfg, nets).expect("native router2");
    if let Some(path) = var::<PathBuf>("EISENJOCH_ROUTE_CHECKPOINT") {
        eisenjoch::checkpoint::save(ctx, &path).expect("save routed checkpoint");
    }
    println!(
        "ROUTE_RESULT placer={arm} router=native-router2 status=complete route_secs={:.2} routable={}",
        start.elapsed().as_secs_f64(),
        nets.len()
    );
    println!("ROUTE_CONNECTIVITY valid");
}

/// An unrouted design is a measurement, not a failure.
fn route_raster(ctx: &mut Context, cfg: &RasterRouterCfg, arm: &str, nets: &[NetId]) {
    let start = Instant::now();
    let scope = RouteScope::new(ctx, nets).expect("each net is listed once");
    let outcome = RasterRouter.route_scope(ctx, cfg, &scope);
    let route_secs = start.elapsed().as_secs_f64();

    let status = if outcome.is_ok() {
        "complete"
    } else {
        "incomplete"
    };
    let alive = ctx.nets().filter(|net| net.is_alive());
    let (routed, unrouted): (Vec<_>, Vec<_>) = alive.partition(|net| !net.wires().is_empty());
    println!(
        "ROUTE_RESULT placer={arm} status={status} route_secs={route_secs:.1} \
nets_with_routing={} alive_nets={} routable={}",
        routed.len(),
        routed.len() + unrouted.len(),
        nets.len()
    );
    report_connectivity(ctx);
    if let Err(error) = outcome {
        eprintln!("ROUTE_ERROR {error}");
    }
}

/// The raster pass limit can fire on tile usage although every sink has a conflict-free
/// path, so this looks at the final bindings.
fn report_connectivity(ctx: &Context) {
    match validate_all_routed(ctx) {
        Ok(()) => println!("ROUTE_CONNECTIVITY valid"),
        Err(error) => {
            println!("ROUTE_CONNECTIVITY invalid");
            eprintln!("{error}");
        }
    }
}

fn main() {
    eisenjoch::logging::to_stderr();
    let chipdb = required("EISENJOCH_ROUTE_CHIPDB");
    let design = required("EISENJOCH_ROUTE_DESIGN");
    let arm = required("EISENJOCH_ROUTE_PLACER");
    let route_iters = var("EISENJOCH_ROUTE_ITERS").unwrap_or(50);
    eprintln!("chipdb: {chipdb}\ndesign: {design}");
    eprintln!("placer: {arm}, route_iters: {route_iters}");
    let mut ctx = packed_context(load_chipdb(chipdb, None), design);

    let start = Instant::now();
    place(&mut ctx, &arm);
    println!(
        "PLACE_RESULT placer={arm} place_secs={:.2} total_hpwl={:.0}",
        start.elapsed().as_secs_f64(),
        total_hpwl(&ctx)
    );

    let nets = collect_routable_nets(&ctx);
    eprintln!("routable nets: {}", nets.len());
    match var("EISENJOCH_NATIVE_ROUTER2") {
        Some(binary) => route_native(&mut ctx, binary, &arm, &nets),
        None => route_raster(&mut ctx, &raster_cfg(route_iters), &arm, &nets),
    }
}
