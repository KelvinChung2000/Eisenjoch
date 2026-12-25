//! Compare HeAP and opt_trans on the top-fanout nets by fanout, HPWL and driver displacement
//! from the sink centroid. A driver is "pure" when the placer's filter skips every net into
//! it, so the report tests whether opt_trans strands pure drivers.
#![expect(clippy::print_stdout, reason = "the report goes to stdout")]

mod common;

use common::{arguments, load_chipdb, packed_context};
use eisenjoch::context::{Context, Net};
use eisenjoch::netlist::{CellId, NetId};
use eisenjoch::placer::heap::{PlacerHeap, PlacerHeapCfg};
use eisenjoch::placer::opt_trans::{OptTransPlacerCfg, PlacerOptTrans};
use eisenjoch::placer::Placer;

const TOP_NETS: usize = 20;
const NAME_WIDTH: usize = 36;
/// Nets that opt_trans skips by default (`skip_constants`).
const CONSTANT_NETS: [&str; 5] = ["$false", "$true", "$undef", "gnd", "vcc"];

struct NetDiag {
    name: String,
    net: NetId,
    fanout: usize,
    hpwl: i32,
    driver_displacement: f64,
    sink_rms_spread: f64,
    driver_is_pure: bool,
}

#[derive(Default)]
struct Totals {
    hpwl: i64,
    displacement: f64,
}

impl Totals {
    fn add(&mut self, diag: &NetDiag) {
        self.hpwl += i64::from(diag.hpwl);
        self.displacement += diag.driver_displacement;
    }
}

fn is_placed_net(net: &Net) -> bool {
    let is_constant = CONSTANT_NETS.contains(&net.name().to_lowercase().as_str());
    net.is_alive() && net.has_driver() && net.num_users() > 0 && !is_constant
}

/// The position of a pure driver has no opt_trans cost, so no sink cloud pulls it.
fn is_pure_driver(ctx: &Context, cell: CellId, driven: NetId) -> bool {
    !ctx.nets().any(|net| {
        let mut users = net.users().iter();
        net.id() != driven
            && is_placed_net(&net)
            && users.any(|user| user.is_valid() && user.cell == cell)
    })
}

fn diagnose(ctx: &Context, net_id: NetId) -> Option<NetDiag> {
    let net = ctx.net(net_id);
    if !is_placed_net(&net) {
        return None;
    }
    let driver = net.driver().filter(|driver| driver.is_valid())?;
    let at = ctx.cell(driver.cell).bel()?.loc();
    let users = net.users().iter().filter(|user| user.is_valid());
    let sinks: Vec<_> = users
        .filter_map(|user| Some(ctx.cell(user.cell).bel()?.loc()))
        .map(|loc| (loc.x, loc.y))
        .collect();
    if sinks.is_empty() {
        return None;
    }

    let span = |start: i32, coordinates: &mut dyn Iterator<Item = i32>| {
        let (low, high) =
            coordinates.fold((start, start), |(low, high), v| (low.min(v), high.max(v)));
        high - low
    };
    let hpwl =
        span(at.x, &mut sinks.iter().map(|s| s.0)) + span(at.y, &mut sinks.iter().map(|s| s.1));

    let count = sinks.len() as f64;
    let centre_x = sinks.iter().map(|s| f64::from(s.0)).sum::<f64>() / count;
    let centre_y = sinks.iter().map(|s| f64::from(s.1)).sum::<f64>() / count;
    let square_distances = sinks
        .iter()
        .map(|s| (f64::from(s.0) - centre_x).powi(2) + (f64::from(s.1) - centre_y).powi(2));
    Some(NetDiag {
        name: net.name().to_owned(),
        net: net_id,
        fanout: net.num_users(),
        hpwl,
        driver_displacement: (f64::from(at.x) - centre_x).abs()
            + (f64::from(at.y) - centre_y).abs(),
        sink_rms_spread: (square_distances.sum::<f64>() / count).sqrt(),
        driver_is_pure: is_pure_driver(ctx, driver.cell, net_id),
    })
}

fn top_fanout(ctx: &Context) -> Vec<NetDiag> {
    let nets = ctx.design.iter_net_indices();
    let mut diags: Vec<_> = nets.filter_map(|net| diagnose(ctx, net)).collect();
    diags.sort_by_key(|diag| std::cmp::Reverse(diag.fanout));
    diags.truncate(TOP_NETS);
    diags
}

fn print_row(name: &str, fanout: &str, placer: &str, diag: &NetDiag) {
    println!(
        "{name:<36}  {fanout:>5}  {placer:>9}  {:>6}  {:>7.1}  {:>7.1}  {:>6}",
        diag.hpwl, diag.driver_displacement, diag.sink_rms_spread, diag.driver_is_pure
    );
}

fn main() {
    eisenjoch::logging::to_stderr();
    let [chipdb, design] = arguments("probe_driver_skip_diag <chipdb.bin> <design.json>");

    println!("========== Placing with HeAP ==========");
    let mut heap_ctx = packed_context(load_chipdb(&chipdb, None), &design);
    PlacerHeap
        .place(&mut heap_ctx, &PlacerHeapCfg::default())
        .expect("heap place");
    let heap_diags = top_fanout(&heap_ctx);

    println!("\n========== Placing with opt_trans (50 iters, 8 threads, softmin on) ==========");
    let mut ot_ctx = packed_context(load_chipdb(&chipdb, None), &design);
    let cfg = OptTransPlacerCfg {
        max_outer_iters: 50,
        num_threads: 8,
        ..OptTransPlacerCfg::default()
    };
    PlacerOptTrans
        .place(&mut ot_ctx, &cfg)
        .expect("opt_trans place");

    println!("\n\n========= PER-NET DIAGNOSTIC (top-20 fanout) =========");
    println!(
        "{:<36}  {:>5}  {:>9}  {:>6}  {:>7}  {:>7}  {:>6}",
        "net_name", "fanout", "placer", "hpwl", "drv_disp", "spread", "pure"
    );
    let (mut heap, mut ot) = (Totals::default(), Totals::default());
    for diag in &heap_diags {
        let Some(ot_diag) = diagnose(&ot_ctx, diag.net) else {
            continue;
        };
        let name = match diag.name.len() {
            0..=NAME_WIDTH => diag.name.clone(),
            length => format!("…{}", &diag.name[length - NAME_WIDTH + 1..]),
        };
        print_row(&name, &diag.fanout.to_string(), "HeAP", diag);
        print_row("", "", "opt_trans", &ot_diag);
        heap.add(diag);
        ot.add(&ot_diag);
    }

    println!("\n========= TOTALS OVER TOP-20 FANOUT NETS =========");
    for (placer, totals) in [("HeAP ", &heap), ("opt_T", &ot)] {
        println!(
            "  {placer}  sum(hpwl) = {}    sum(drv_displace) = {:.1}",
            totals.hpwl, totals.displacement
        );
    }
    if heap.hpwl > 0 {
        let displacement_ratio = if heap.displacement > 0.0 {
            ot.displacement / heap.displacement
        } else {
            f64::NAN
        };
        println!(
            "  ratio  hpwl ot/heap = {:.3}   drv_displace ot/heap = {displacement_ratio:.3}",
            ot.hpwl as f64 / heap.hpwl as f64,
        );
    }

    let pure = heap_diags.iter().filter(|diag| diag.driver_is_pure).count();
    println!(
        "\n  top-20 nets with pure-driver cells: {pure}/{}",
        heap_diags.len()
    );
    if pure > 0 {
        println!("  (pure-driver hypothesis predicts opt_trans WORSE on these nets specifically)");
    }
}
