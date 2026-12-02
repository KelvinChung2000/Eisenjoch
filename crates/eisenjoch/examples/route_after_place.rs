//! Compare opt_trans, HeAP, and ElectroPlace using the same place-and-route flow.
//! All three arms use seed 42 and share the same packer and router settings.
//!
//!   EISENJOCH_ROUTE_CHIPDB=chip_database/xc7_large.bin \
//!   EISENJOCH_ROUTE_DESIGN=benchmark/ispd/generated/2016/FPGA01/FPGA01.json \
//!   EISENJOCH_ROUTE_PLACER=opt_trans EISENJOCH_ROUTE_ITERS=50 \
//!   cargo run --release --example route_after_place

//! Set EISENJOCH_NATIVE_ROUTER2 to the path of a Python-enabled nextpnr-generic
//! executable to route the fixed placement with upstream C++ router2.
//! EISENJOCH_ROUTE_CHECKPOINT saves a native run after physical route validation.

use eisenjoch::chipdb::ChipDb;
use eisenjoch::context::Context;
use eisenjoch::frontend::parse_json;
use eisenjoch::packer;
use eisenjoch::placer::electro_place::{ElectroPlaceCfg, PlacerElectro};
use eisenjoch::placer::heap::{PlacerHeap, PlacerHeapCfg};
use eisenjoch::placer::opt_trans::{OptTransPlacerCfg, PlacerOptTrans};
use eisenjoch::placer::Placer;
use eisenjoch::router::net::collect_routable_nets;
use eisenjoch::router::raster::{RasterRouter, RasterRouterCfg};
use eisenjoch::router::Router;
use std::env;
use std::path::Path;
use std::time::Instant;

fn required(var: &str) -> String {
    env::var(var).unwrap_or_else(|_| panic!("{var} must be set"))
}

/// Nets carrying at least one bound wire. The per-pass router lines carry the
/// authoritative routed/failed split; this is the count that survives the cap.
fn nets_with_routing(ctx: &Context) -> (usize, usize) {
    let mut with = 0usize;
    let mut alive = 0usize;
    for net_idx in ctx.design.iter_net_indices() {
        let net = ctx.net(net_idx);
        if !net.is_alive() {
            continue;
        }
        alive += 1;
        if !net.wires().is_empty() {
            with += 1;
        }
    }
    (with, alive)
}

fn main() {
    let chipdb = required("EISENJOCH_ROUTE_CHIPDB");
    let design = required("EISENJOCH_ROUTE_DESIGN");
    let arm = required("EISENJOCH_ROUTE_PLACER");
    let route_iters: usize = env::var("EISENJOCH_ROUTE_ITERS")
        .unwrap_or_else(|_| "50".into())
        .parse()
        .expect("EISENJOCH_ROUTE_ITERS must be an integer");
    eprintln!("chipdb: {chipdb}");
    eprintln!("design: {design}");
    eprintln!("placer: {arm}, route_iters: {route_iters}");

    let db = ChipDb::load(Path::new(&chipdb)).expect("load chipdb");
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(&design).expect("read design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parse design");
    packer::pack(&mut ctx, None).expect("pack");

    let t_place = Instant::now();
    match arm.as_str() {
        "opt_trans" => {
            let mut cfg = OptTransPlacerCfg {
                seed: 42,
                report_interval: 1,
                ..OptTransPlacerCfg::default()
            };
            if let Ok(legalization) = env::var("EISENJOCH_ROUTE_LEGALIZATION") {
                cfg.legalization = legalization;
            }
            cfg.apply_env_overrides();
            PlacerOptTrans.place(&mut ctx, &cfg).expect("place");
        }
        "heap" => {
            let mut cfg = PlacerHeapCfg {
                seed: 42,
                ..PlacerHeapCfg::default()
            };
            if let Ok(v) = env::var("EISENJOCH_HEAP_MAX_ITERS") {
                cfg.max_iterations = v
                    .parse()
                    .expect("EISENJOCH_HEAP_MAX_ITERS must be an integer");
            }
            PlacerHeap.place(&mut ctx, &cfg).expect("place");
        }
        "eplace" => {
            let cfg = ElectroPlaceCfg {
                seed: 42,
                ..ElectroPlaceCfg::default()
            };
            PlacerElectro.place(&mut ctx, &cfg).expect("place");
        }
        other => panic!("EISENJOCH_ROUTE_PLACER must be opt_trans, heap, or eplace, got {other}"),
    }
    let place_secs = t_place.elapsed().as_secs_f64();
    let hpwl = eisenjoch::metrics::wirelength::total_hpwl(&ctx);
    println!("PLACE_RESULT placer={arm} place_secs={place_secs:.2} total_hpwl={hpwl:.0}");

    let nets = collect_routable_nets(&ctx);
    eprintln!("routable nets: {}", nets.len());

    if let Some(binary) = env::var_os("EISENJOCH_NATIVE_ROUTER2") {
        let start = Instant::now();
        eisenjoch::router::native::route(&mut ctx, &binary, 42).expect("native router2");
        eisenjoch::router::validate::validate_all_routed(&ctx).expect("physical route validation");
        if let Some(path) = env::var_os("EISENJOCH_ROUTE_CHECKPOINT") {
            eisenjoch::checkpoint::save(&ctx, Path::new(&path)).expect("save routed checkpoint");
        }
        println!("ROUTE_RESULT placer={arm} router=native-router2 status=complete route_secs={:.2} routable={}", start.elapsed().as_secs_f64(), nets.len());
        println!("ROUTE_CONNECTIVITY valid");
        return;
    }

    // A doomed sink spends ~214k pops under the kernel default, over half the
    // router's total. EISENJOCH_ROUTE_SINK_VISITS caps that; unset keeps the default.
    let sink_visit_limit = env::var("EISENJOCH_ROUTE_SINK_VISITS").ok().map(|v| {
        v.parse()
            .expect("EISENJOCH_ROUTE_SINK_VISITS must be an integer")
    });
    eprintln!("sink_visit_limit: {sink_visit_limit:?}");

    let cleanup_visit_limit = env::var("EISENJOCH_ROUTE_CLEANUP_VISITS").ok().map(|v| {
        v.parse()
            .expect("EISENJOCH_ROUTE_CLEANUP_VISITS must be an integer")
    });
    eprintln!("cleanup_visit_limit: {cleanup_visit_limit:?}");

    // The finisher shared the negotiation cap until this knob split them, so
    // unset it inherits `sink_visit_limit` and every earlier measurement stays
    // comparable. `0` selects the kernel default, which scales with the sink's
    // distance from the tree instead of sitting flat.
    let finish_visit_limit = match env::var("EISENJOCH_ROUTE_FINISH_VISITS").ok() {
        None => sink_visit_limit,
        Some(v) => match v
            .parse()
            .expect("EISENJOCH_ROUTE_FINISH_VISITS must be an integer")
        {
            0 => None,
            n => Some(n),
        },
    };
    eprintln!("finish_visit_limit: {finish_visit_limit:?}");

    // `0` removes the finisher's wall-clock per-net deadline. Raising the pop
    // budget raises per-sink cost by the same factor, so a fixed wall would
    // abandon the sinks the budget was raised to reach.
    let finish_net_deadline = match env::var("EISENJOCH_ROUTE_FINISH_DEADLINE_MS").ok() {
        None => Some(std::time::Duration::from_millis(2000)),
        Some(v) => match v
            .parse()
            .expect("EISENJOCH_ROUTE_FINISH_DEADLINE_MS must be an integer")
        {
            0 => None,
            ms => Some(std::time::Duration::from_millis(ms)),
        },
    };
    eprintln!("finish_net_deadline: {finish_net_deadline:?}");

    // Cleanup recovers 1.4% of failed nets at 8.1s each. Skipping it asks
    // whether the pass loop's tile congestion history converges on its own.
    let skip_cleanup = env::var("EISENJOCH_ROUTE_SKIP_CLEANUP").ok().as_deref() == Some("1");
    eprintln!("skip_cleanup: {skip_cleanup}");

    // Scoped rip-up in the pass loop; cleanup keeps only const/clock paths.
    let inloop_ripup = env::var("EISENJOCH_ROUTE_INLOOP_RIPUP").ok().as_deref() == Some("1");
    eprintln!("inloop_ripup: {inloop_ripup}");

    // PathFinder over-use negotiation; EISENJOCH_ROUTE_PRESENT / _PRESENT_GROWTH /
    // _HIST_GAIN tune the pricing schedule inside the router.
    let overuse = env::var("EISENJOCH_ROUTE_OVERUSE").ok().as_deref() == Some("1");
    eprintln!("overuse: {overuse}");

    // Per-net bbox margin. The default 8 fences every search into a corridor
    // holding a fraction of the fabric's ~1957 wires per tile, while the
    // hottest tile on the chip uses ~700 of them: the residual demand fails
    // for want of reachable capacity, not existing capacity.
    let bbox_margin: i32 = env::var("EISENJOCH_ROUTE_BBOX_MARGIN")
        .ok()
        .map(|v| {
            v.parse()
                .expect("EISENJOCH_ROUTE_BBOX_MARGIN must be an integer")
        })
        .unwrap_or(8);
    eprintln!("bbox_margin: {bbox_margin}");

    let cfg = RasterRouterCfg {
        max_iterations: route_iters,
        verbose: true,
        sink_visit_limit,
        cleanup_visit_limit,
        finish_visit_limit,
        finish_net_deadline,
        skip_cleanup,
        inloop_ripup,
        overuse,
        bbox_margin,
        ..RasterRouterCfg::default()
    };
    let t_route = Instant::now();
    let outcome = RasterRouter.route_nets(&mut ctx, &cfg, &nets);
    let route_secs = t_route.elapsed().as_secs_f64();

    // An unrouted design is the measurement, not a crash: the error text is
    // printed and the trajectory reported rather than propagated as a panic.
    let (status, detail) = match &outcome {
        Ok(()) => ("complete".to_string(), String::new()),
        Err(e) => ("incomplete".to_string(), e.to_string()),
    };
    let (routed, alive) = nets_with_routing(&ctx);
    println!(
        "ROUTE_RESULT placer={arm} status={status} route_secs={route_secs:.1} \
nets_with_routing={routed} alive_nets={alive} routable={}",
        nets.len()
    );
    // The raster pass limit can fire on tile usage even when every sink
    // has a conflict-free path. Inspect the actual final bindings as well.
    if let Err(err) = eisenjoch::router::validate::validate_all_routed(&ctx) {
        println!("ROUTE_CONNECTIVITY invalid");
        eprintln!("{err}");
    } else {
        println!("ROUTE_CONNECTIVITY valid");
    }
    if !detail.is_empty() {
        eprintln!("ROUTE_ERROR {detail}");
    }
}
