//! Sweep opt_trans's Steiner pseudo-node weight λ (50 iterations, 8 threads, softmin),
//! reporting place and route time, HPWL and routed wirelength percentiles. The sweep stays
//! at or below 0.05, where routing still succeeds.
#![expect(clippy::print_stdout, reason = "the report goes to stdout")]

mod common;

use common::{arguments, load_chipdb, packed_context};
use eisenjoch::context::{Context, Net};
use eisenjoch::metrics::total_hpwl;
use eisenjoch::placer::opt_trans::{place_opt_trans, OptTransPlacerCfg};
use eisenjoch::router::raster::{RasterRouter, RasterRouterCfg};
use eisenjoch::router::Router;
use std::time::Instant;

const LAMBDAS: [f64; 6] = [0.0, 0.01, 0.02, 0.03, 0.04, 0.05];

#[derive(Default)]
struct Routed {
    alive: usize,
    partial: usize,
    empty_tree: usize,
    /// Pips of each fully routed net, in ascending order.
    wirelengths: Vec<usize>,
}

struct Report {
    label: String,
    place_secs: f64,
    hpwl: f64,
    route_secs: f64,
    route_ok: bool,
    routed: Routed,
}

impl Routed {
    fn measure(ctx: &Context) -> Self {
        let mut routed = Self::default();
        for net in ctx.nets() {
            if !net.is_alive() || !net.has_driver() || net.num_users() == 0 {
                continue;
            }
            routed.alive += 1;
            if net.wires().is_empty() {
                routed.empty_tree += 1;
            } else if reached_users(ctx, &net) == net.num_users() {
                let pips = net.wires().values().filter(|entry| entry.pip.is_some());
                routed.wirelengths.push(pips.count());
            } else {
                routed.partial += 1;
            }
        }
        routed.wirelengths.sort_unstable();
        routed
    }

    fn percentile(&self, p: f64) -> usize {
        let last = self.wirelengths.len().saturating_sub(1);
        let index = (last as f64 * p).round() as usize;
        self.wirelengths.get(index).copied().unwrap_or(0)
    }
}

fn reached_users(ctx: &Context, net: &Net) -> usize {
    let pins = net.users().iter().filter(|user| user.is_valid());
    pins.filter_map(|user| ctx.cell(user.cell).bel()?.pin_wire(user.port))
        .filter(|pin| {
            let mut reached = net.wires().contains_key(&pin.id());
            ctx.chipdb().node_wires_cb(pin.id(), |wire| {
                reached |= net.wires().contains_key(&wire);
            });
            reached
        })
        .count()
}

fn run_one(steiner_weight: f64, chipdb: &str, design: &str) -> Report {
    let label = format!("lambda={steiner_weight:.2}");
    println!("\n========== {label} ==========");
    let mut ctx = packed_context(load_chipdb(chipdb, None), design);
    let cfg = OptTransPlacerCfg {
        max_outer_iters: 50,
        num_threads: 8,
        steiner_weight,
        ..OptTransPlacerCfg::default()
    };
    let start = Instant::now();
    let placed = place_opt_trans(&mut ctx, &cfg);
    let place_secs = start.elapsed().as_secs_f64();
    if let Err(error) = placed {
        println!("{label} place FAILED: {error}");
        return Report {
            label,
            place_secs,
            hpwl: f64::NAN,
            route_secs: 0.0,
            route_ok: false,
            routed: Routed::default(),
        };
    }
    let hpwl = total_hpwl(&ctx);
    println!("{label} placed in {place_secs:.1}s, hpwl={hpwl:.0}");

    let cfg = RasterRouterCfg {
        max_iterations: 5,
        verbose: false,
        ..RasterRouterCfg::default()
    };
    let start = Instant::now();
    let outcome = RasterRouter.route(&mut ctx, &cfg);
    let route_secs = start.elapsed().as_secs_f64();
    match &outcome {
        Ok(()) => println!("{label} route OK in {route_secs:.1}s"),
        Err(error) => println!("{label} route ERR in {route_secs:.1}s: {error}"),
    }
    Report {
        label,
        place_secs,
        hpwl,
        route_secs,
        route_ok: outcome.is_ok(),
        routed: Routed::measure(&ctx),
    }
}

fn main() {
    eisenjoch::logging::to_stderr();
    let [chipdb, design] = arguments("probe_steiner_sweep <chipdb.bin> <design.json>");
    let reports = LAMBDAS.map(|lambda| run_one(lambda, &chipdb, &design));

    println!("\n\n================== STEINER SWEEP (sv3, opt_trans 50 iters 8 threads) ==================");
    println!(
        "{:<10} {:>8} {:>8} {:>9} {:>5} {:>12} {:>10} {:>5} {:>5} {:>5}",
        "lambda",
        "place(s)",
        "hpwl",
        "route(s)",
        "ok",
        "fully/alive",
        "wl_total",
        "p50",
        "p99",
        "max"
    );
    for r in &reports {
        println!(
            "{:<10} {:>8.1} {:>8.0} {:>9.1} {:>5} {:>7}/{:<4} {:>10} {:>5} {:>5} {:>5}",
            r.label,
            r.place_secs,
            r.hpwl,
            r.route_secs,
            if r.route_ok { "Ok" } else { "Err" },
            r.routed.wirelengths.len(),
            r.routed.alive,
            r.routed.wirelengths.iter().sum::<usize>(),
            r.routed.percentile(0.50),
            r.routed.percentile(0.99),
            r.routed.percentile(1.0)
        );
    }
    println!("\nDetails:");
    for r in &reports {
        println!(
            "  {:<10} partial={} empty_tree={}",
            r.label, r.routed.partial, r.routed.empty_tree
        );
    }
    println!(
        "\nHeAP baseline (from prior run): hpwl=12986, routed 293/298, total_wl=24515 (p50=52 p99=568 max=1024)"
    );
}
