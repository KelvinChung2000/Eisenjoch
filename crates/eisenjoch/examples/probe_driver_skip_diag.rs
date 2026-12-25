//! For the top-fanout nets after HeAP and opt_trans placement, report fanout, HPWL,
//! driver displacement from the sink centroid, and whether the driver is "pure" (every
//! fan-in net is skipped by the placer's filter), to test whether opt_trans strands
//! pure drivers.

use eisenjoch::chipdb::ChipDb;
use eisenjoch::context::Context;
use eisenjoch::frontend::parse_json;
use eisenjoch::netlist::{CellId, NetId};
use eisenjoch::packer;
use eisenjoch::placer::heap::{PlacerHeap, PlacerHeapCfg};
use eisenjoch::placer::opt_trans::{place_opt_trans, OptTransPlacerCfg};
use eisenjoch::placer::Placer;
use std::path::Path;

fn load_fresh(chipdb_path: &str, design_path: &str) -> Context {
    let db = ChipDb::load(Path::new(chipdb_path)).expect("load chipdb");
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(design_path).expect("read design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parse design");
    packer::pack_default(&mut ctx).expect("pack");
    ctx
}

#[derive(Debug, Clone)]
struct NetDiag {
    name: String,
    net_idx: NetId,
    fanout: usize,
    hpwl: i32,
    drv_displace: f64,
    sink_rms_spread: f64,
    drv_is_pure: bool,
}

fn is_dead_net(ctx: &Context, net_idx: NetId) -> bool {
    let net = ctx.net(net_idx);
    if !net.is_alive() || !net.has_driver() || net.num_users() == 0 {
        return true;
    }
    let name = ctx.name_of(net.name_id()).to_lowercase();
    // opt_trans's default filter (skip_constants) treats these as constants.
    name == "$false" || name == "$true" || name == "$undef" || name == "gnd" || name == "vcc"
}

// A driver that is no user of another live non-constant net has zero opt_trans cost
// for its position, so no sink cloud pulls it.
fn driver_is_pure(ctx: &Context, net_idx: NetId, driver_cell: CellId) -> bool {
    !ctx.design.iter_net_indices().any(|other| {
        other != net_idx
            && !is_dead_net(ctx, other)
            && ctx
                .net(other)
                .users()
                .iter()
                .any(|u| u.is_valid() && u.cell == driver_cell)
    })
}

fn diag_net(ctx: &Context, net_idx: NetId) -> Option<NetDiag> {
    let net = ctx.net(net_idx);
    if is_dead_net(ctx, net_idx) {
        return None;
    }
    let drv = net.driver()?;
    if !drv.is_valid() {
        return None;
    }
    let drv_bel = ctx.cell(drv.cell).bel()?;
    let drv_loc = drv_bel.loc();
    let fanout = net.num_users();

    let mut sink_xs: Vec<i32> = Vec::with_capacity(fanout);
    let mut sink_ys: Vec<i32> = Vec::with_capacity(fanout);
    for u in net.users() {
        if !u.is_valid() {
            continue;
        }
        let Some(bel) = ctx.cell(u.cell).bel() else {
            continue;
        };
        let loc = bel.loc();
        sink_xs.push(loc.x);
        sink_ys.push(loc.y);
    }
    if sink_xs.is_empty() {
        return None;
    }

    let mut min_x = drv_loc.x;
    let mut max_x = drv_loc.x;
    let mut min_y = drv_loc.y;
    let mut max_y = drv_loc.y;
    for (&sx, &sy) in sink_xs.iter().zip(sink_ys.iter()) {
        min_x = min_x.min(sx);
        max_x = max_x.max(sx);
        min_y = min_y.min(sy);
        max_y = max_y.max(sy);
    }
    let hpwl = (max_x - min_x) + (max_y - min_y);

    let n = sink_xs.len() as f64;
    let centroid_x = sink_xs.iter().map(|&x| f64::from(x)).sum::<f64>() / n;
    let centroid_y = sink_ys.iter().map(|&y| f64::from(y)).sum::<f64>() / n;

    let drv_displace =
        (f64::from(drv_loc.x) - centroid_x).abs() + (f64::from(drv_loc.y) - centroid_y).abs();

    let sum_sq_dist_from_centroid = sink_xs
        .iter()
        .zip(sink_ys.iter())
        .map(|(&x, &y)| (f64::from(x) - centroid_x).powi(2) + (f64::from(y) - centroid_y).powi(2))
        .sum::<f64>();
    let sink_rms_spread = (sum_sq_dist_from_centroid / n).sqrt();
    let drv_is_pure = driver_is_pure(ctx, net_idx, drv.cell);

    Some(NetDiag {
        name: ctx.name_of(net.name_id()).to_owned(),
        net_idx,
        fanout,
        hpwl,
        drv_displace,
        sink_rms_spread,
        drv_is_pure,
    })
}

fn collect_top_fanout(ctx: &Context, top_n: usize) -> Vec<NetDiag> {
    let mut diags: Vec<NetDiag> = ctx
        .design
        .iter_net_indices()
        .filter_map(|net_idx| diag_net(ctx, net_idx))
        .collect();
    diags.sort_by_key(|d| std::cmp::Reverse(d.fanout));
    diags.truncate(top_n);
    diags
}

fn place_heap(ctx: &mut Context) {
    let cfg = PlacerHeapCfg::default();
    PlacerHeap.place(ctx, &cfg).expect("heap place");
}

fn place_otb(ctx: &mut Context) {
    let cfg = OptTransPlacerCfg {
        max_outer_iters: 50,
        num_threads: 8,
        ..OptTransPlacerCfg::default()
    };
    place_opt_trans(ctx, &cfg).expect("opt_trans place");
}

fn main() {
    eisenjoch::logging::to_stderr();
    let mut args = std::env::args().skip(1);
    let (Some(chipdb_path), Some(design_path)) = (args.next(), args.next()) else {
        eprintln!("usage: probe_driver_skip_diag <chipdb.bin> <design.json>");
        std::process::exit(2);
    };

    println!("========== Placing with HeAP ==========");
    let mut ctx_heap = load_fresh(&chipdb_path, &design_path);
    place_heap(&mut ctx_heap);
    let heap_diags = collect_top_fanout(&ctx_heap, 20);

    println!("\n========== Placing with opt_trans (50 iters, 8 threads, softmin on) ==========");
    let mut ctx_ot = load_fresh(&chipdb_path, &design_path);
    place_otb(&mut ctx_ot);

    println!("\n\n========= PER-NET DIAGNOSTIC (top-20 fanout) =========");
    println!(
        "{:<36}  {:>5}  {:>9}  {:>6}  {:>7}  {:>7}  {:>6}",
        "net_name", "fanout", "placer", "hpwl", "drv_disp", "spread", "pure"
    );
    let mut total_heap_hpwl = 0i64;
    let mut total_ot_hpwl = 0i64;
    let mut total_heap_disp = 0.0f64;
    let mut total_ot_disp = 0.0f64;
    for d_heap in &heap_diags {
        let Some(d_ot) = diag_net(&ctx_ot, d_heap.net_idx) else {
            continue;
        };
        let short_name = if d_heap.name.len() > 36 {
            format!("…{}", &d_heap.name[d_heap.name.len() - 35..])
        } else {
            d_heap.name.clone()
        };
        println!(
            "{:<36}  {:>5}  {:>9}  {:>6}  {:>7.1}  {:>7.1}  {:>6}",
            short_name,
            d_heap.fanout,
            "HeAP",
            d_heap.hpwl,
            d_heap.drv_displace,
            d_heap.sink_rms_spread,
            d_heap.drv_is_pure
        );
        println!(
            "{:<36}  {:>5}  {:>9}  {:>6}  {:>7.1}  {:>7.1}  {:>6}",
            "",
            "",
            "opt_trans",
            d_ot.hpwl,
            d_ot.drv_displace,
            d_ot.sink_rms_spread,
            d_ot.drv_is_pure
        );
        total_heap_hpwl += i64::from(d_heap.hpwl);
        total_ot_hpwl += i64::from(d_ot.hpwl);
        total_heap_disp += d_heap.drv_displace;
        total_ot_disp += d_ot.drv_displace;
    }

    println!("\n========= TOTALS OVER TOP-20 FANOUT NETS =========");
    println!("  HeAP   sum(hpwl) = {total_heap_hpwl}    sum(drv_displace) = {total_heap_disp:.1}");
    println!("  opt_T  sum(hpwl) = {total_ot_hpwl}    sum(drv_displace) = {total_ot_disp:.1}");
    if total_heap_hpwl > 0 {
        println!(
            "  ratio  hpwl ot/heap = {:.3}   drv_displace ot/heap = {:.3}",
            total_ot_hpwl as f64 / total_heap_hpwl as f64,
            if total_heap_disp > 0.0 {
                total_ot_disp / total_heap_disp
            } else {
                f64::NAN
            }
        );
    }

    // Purity is a netlist property, so both placers' counts should match.
    let pure_count: usize = heap_diags.iter().filter(|d| d.drv_is_pure).count();
    println!(
        "\n  top-20 nets with pure-driver cells: {}/{}",
        pure_count,
        heap_diags.len()
    );
    if pure_count > 0 {
        println!("  (pure-driver hypothesis predicts opt_trans WORSE on these nets specifically)");
    }
}
