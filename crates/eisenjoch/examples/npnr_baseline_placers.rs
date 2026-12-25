//! Score upstream nextpnr's placement and eisenjoch's `opt_trans` placement of the same
//! netlist with `get_net_metric` on the shared nextpnr fabric.
//!
//!   npnr_baseline_placers <chipdb.bin> <constids.inc> <bench.json> <placed.json>
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the scores go to stdout and the set-up steps to stderr"
)]

mod common;

use common::{
    arguments, bels_by_nextpnr_name, load_chipdb, net_metric_wirelength, nextpnr_bel_name,
    required, unpacked_context,
};
use eisenjoch::chipdb::BelId;
use eisenjoch::common::{PlaceStrength, TimingPortClass};
use eisenjoch::context::Context;
use eisenjoch::env::{flag, var};
use eisenjoch::netlist::CellPin;
use eisenjoch::packer::passes::{constrain_cell_pairs, remove_nextpnr_iobs, CellTypePort};
use eisenjoch::placer::opt_trans::{place_opt_trans, OptTransPlacerCfg};
use eisenjoch::placer::place_common::{get_net_metric, MetricType, WirelenT};
use eisenjoch::placer::{refine_placement, RefineCfg};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

fn load(chipdb: &str, constids: &str, design: &str) -> Context {
    let mut ctx = unpacked_context(load_chipdb(chipdb, Some(Path::new(constids))), design);
    trim_nextpnr_iobs(&mut ctx);
    adapt_cell_types(&mut ctx);
    apply_bel_constraints(&mut ctx);
    install_slice_valid(&mut ctx);
    ctx
}

/// The example uarch's pack() drops nextpnr's IO pseudo-cells, which would compete with
/// the synthesised INBUF/OUTBUF for IO bels.
fn trim_nextpnr_iobs(ctx: &mut Context) {
    let trimmed = remove_nextpnr_iobs(ctx).expect("trim iobs");
    eprintln!("  (trimmed {trimmed} nextpnr IO pseudo-cells)");
}

/// Retype cells as the example uarch buckets them: generic GND/VCC become
/// GND_DRV/VCC_DRV and INBUF/OUTBUF become IOB.
fn adapt_cell_types(ctx: &mut Context) {
    for (from, to) in [
        ("GND", "GND_DRV"),
        ("VCC", "VCC_DRV"),
        ("INBUF", "IOB"),
        ("OUTBUF", "IOB"),
    ] {
        let (from, to) = (ctx.id(from), ctx.id(to));
        let cells = ctx.design.iter_alive_cells();
        let matching: Vec<_> = cells
            .filter(|(_, cell)| cell.cell_type == from)
            .map(|(id, _)| id)
            .collect();
        for id in matching {
            ctx.design.cell_edit(id).set_type(to);
        }
    }
}

/// Lock cells carrying a `BEL` attribute, as nextpnr's placer constraints do. The clock
/// buffer must stay at X1Y0, the only tile with the `GCLK_OUT` pip into the clock ladder.
fn apply_bel_constraints(ctx: &mut Context) {
    let bel_attr = ctx.id("BEL");
    let by_name = bels_by_nextpnr_name(ctx);
    let cells = ctx.design.iter_alive_cells();
    let wanted: Vec<_> = cells
        .filter_map(|(id, cell)| Some((id, cell.attrs.get(&bel_attr)?.as_str())))
        .collect();
    for (cell, name) in wanted {
        let bel = *by_name
            .get(&name)
            .unwrap_or_else(|| panic!("BEL constraint names no such bel: {name}"));
        assert!(
            ctx.bind_bel(bel, cell, PlaceStrength::Locked),
            "BEL constraint {name} could not be bound"
        );
        eprintln!("  (locked {name} from BEL constraint)");
    }
}

/// Port of upstream `ExampleImpl::slice_valid` (`himbaechel/uarch/example/example.cc`):
/// when a slice's LUT (z) and FF (z+1) are both used, the FF's D must be the LUT's F net
/// or the LUT's I3 unused. Keyed off bel type, since IO tiles put IOBs at z = i.
fn install_slice_valid(ctx: &mut Context) {
    let mut by_loc: HashMap<(i32, i32, i32), BelId> = HashMap::new();
    for bel in ctx.chipdb().bels() {
        if matches!(ctx.chipdb().bel_type(bel), "LUT4" | "DFF") {
            let loc = ctx.chipdb().bel_loc(bel);
            by_loc.insert((loc.x, loc.y, loc.z), bel);
        }
    }
    let (lut_f, ff_d, lut_i3) = (ctx.id("F"), ctx.id("D"), ctx.id("I[3]"));

    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel: BelId| {
        let loc = ctx.chipdb().bel_loc(bel);
        let lut_z = match ctx.chipdb().bel_type(bel) {
            "LUT4" => loc.z,
            "DFF" => loc.z - 1,
            _ => return true,
        };
        let cell_at = |z| {
            let bel = *by_loc.get(&(loc.x, loc.y, z))?;
            Some(ctx.design.cell(ctx.bel(bel).bound_cell()?.id()))
        };
        let (Some(lut), Some(ff)) = (cell_at(lut_z), cell_at(lut_z + 1)) else {
            return true;
        };
        lut.port_net(lut_f) == ff.port_net(ff_d) || lut.port_net(lut_i3).is_none()
    }));
}

/// Rebuild nextpnr's placement from `NEXTPNR_BEL`, porting `BaseCtx::attributesToArchInfo`.
/// Strength comes from `BEL_STRENGTH` (default USER), so the pinned clock buffer stays put.
fn apply_nextpnr_placement(ctx: &mut Context) {
    let by_name = bels_by_nextpnr_name(ctx);
    let (bel_attr, strength_attr) = (ctx.id("NEXTPNR_BEL"), ctx.id("BEL_STRENGTH"));
    let cells = ctx.design.iter_cells();
    let bindings: Vec<_> = cells
        .filter_map(|(id, cell)| {
            let name = cell.attrs.get(&bel_attr)?.as_str();
            let strength = cell.attrs.get(&strength_attr);
            let strength = strength
                .and_then(|v| i64::from_str_radix(v.as_str().trim(), 2).ok())
                .map_or(PlaceStrength::User, place_strength);
            Some((*by_name.get(&name)?, id, strength))
        })
        .collect();
    for (bel, cell, strength) in bindings {
        assert!(ctx.bind_bel(bel, cell, strength), "bind failed");
    }
}

fn place_strength(value: i64) -> PlaceStrength {
    match value {
        0 => PlaceStrength::None,
        1 => PlaceStrength::Weak,
        2 => PlaceStrength::Strong,
        3 => PlaceStrength::Placer,
        4 => PlaceStrength::Fixed,
        5 => PlaceStrength::Locked,
        6 => PlaceStrength::User,
        other => panic!("BEL_STRENGTH {other} is not a PlaceStrength"),
    }
}

/// Write the input netlist with our placement as `NEXTPNR_BEL` attributes for nextpnr
/// to route. Without `BEL_STRENGTH` nextpnr binds at USER, which no placer moves. `BEL` goes,
/// as in upstream archInfoToAttributes(), because the placer would bind it a second time.
/// The constant drivers its pack() creates are left for it to place.
fn write_placement_json(ctx: &Context, bench: &str, out: &str) {
    let text = std::fs::read_to_string(bench).expect("read bench");
    let mut root: serde_json::Value = serde_json::from_str(&text).expect("json");
    let top = ctx.name_of(ctx.design.top_module).to_owned();
    let cells = root["modules"][&top]["cells"]
        .as_object_mut()
        .unwrap_or_else(|| panic!("no cells in module {top}"));

    let mut unplaced = Vec::new();
    for (name, cell_json) in cells.iter_mut() {
        let Some(cell) = ctx.design.cell_by_name(ctx.id(name)) else {
            panic!("JSON cell {name} is absent from our design")
        };
        if let Some(bel) = ctx.design.cell(cell).bel {
            let attributes = &mut cell_json["attributes"];
            attributes["NEXTPNR_BEL"] = nextpnr_bel_name(ctx, bel).into();
            if let Some(attributes) = attributes.as_object_mut() {
                attributes.remove("BEL");
            }
        } else {
            unplaced.push(name);
        }
    }
    assert!(unplaced.is_empty(), "cells left unplaced: {unplaced:?}");
    let injected = cells.len();
    std::fs::write(out, serde_json::to_string(&root).expect("serialize")).expect("write placement");
    eprintln!("  (wrote {injected} NEXTPNR_BEL attrs to {out})");
}

#[derive(Default, Clone, Copy)]
struct Class {
    wirelength: WirelenT,
    nets: usize,
}

/// Wirelength of the `lutff` nets (LUT4.F feeding a single DFF.D, which nextpnr packs into
/// one slice), the other nets that touch an IO cell and the rest.
#[derive(Default, Clone, Copy)]
struct Classes {
    lutff: Class,
    io: Class,
    core: Class,
}

impl Classes {
    fn score(ctx: &Context) -> Self {
        let (iob, lut4, dff) = (ctx.id("IOB"), ctx.id("LUT4"), ctx.id("DFF"));
        let mut classes = Self::default();
        for net in ctx.nets() {
            let info = ctx.design.net(net.id());
            let type_of = |port: &CellPin| {
                port.cell
                    .is_some()
                    .then(|| ctx.design.cell(port.cell).cell_type)
            };
            let driver = info.driver().and_then(|port| type_of(&port));
            let users: Vec<_> = info.users().iter().filter_map(type_of).collect();
            let class = if driver == Some(lut4) && users == [dff] {
                &mut classes.lutff
            } else if driver == Some(iob) || users.contains(&iob) {
                &mut classes.io
            } else {
                &mut classes.core
            };
            let mut tns = 0.0;
            class.wirelength += get_net_metric(ctx, net.id(), MetricType::Wirelength, &mut tns);
            class.nets += 1;
        }
        classes
    }
}

struct Score {
    wirelength: WirelenT,
    classes: Classes,
}

/// Print the wirelength of a placement, in total and per class.
fn report(ctx: &Context, label: &str, suffix: &str) -> Score {
    let (wirelength, nets) = net_metric_wirelength(ctx);
    let cells = ctx.design.iter_cells().count();
    let bound = ctx
        .design
        .iter_cells()
        .filter(|(_, cell)| cell.bel.is_some())
        .count();
    println!(
        "{label:<13}: wirelength {wirelength:>8}   nets {nets:>5}   bound {bound}/{cells}{suffix}"
    );
    let classes = Classes::score(ctx);
    let Classes { lutff, io, core } = classes;
    println!(
        "                         lutff-pair {:>6} / {:>4} nets | io {:>6} / {:>4} | core {:>6} / {:>4}",
        lutff.wirelength, lutff.nets, io.wirelength, io.nets, core.wirelength, core.nets
    );
    Score {
        wirelength,
        classes,
    }
}

/// Run our refiner on nextpnr's own placement.
fn refine_nextpnr_placement(ctx: &mut Context, before: WirelenT) {
    let drivers = ctx
        .nets()
        .filter_map(|net| ctx.design.net(net.id()).driver());
    let timed = drivers
        .filter(|port| ctx.port_timing_class(port.cell, port.port) != TimingPortClass::Ignore)
        .count();
    println!(
        "               speed grades {}, {timed} nets with a timed driver",
        ctx.chipdb().num_speed_grades()
    );
    assert!(
        timed > 0,
        "no net has a timed driver -- the timing half of the objective is \
         inert and the run is wirelength-only",
    );

    let start = Instant::now();
    let stats = refine_placement(ctx, &RefineCfg::default()).expect("refine nextpnr placement");
    let (after, _) = net_metric_wirelength(ctx);
    println!(
        "refine       : {before} -> {after}  ({:+.1}%)  in {:.2}s",
        percent_change(before, after),
        start.elapsed().as_secs_f64(),
    );
    println!(
        "               autoplaced {} chains {} iters {} moves {}/{} accepted",
        stats.autoplaced,
        stats.chain_basis,
        stats.iterations,
        stats.moves_accepted,
        stats.moves_tried,
    );
    println!(
        "               timing cost {:.3} -> {:.3}, {} critical arcs",
        stats.timing.cost_before, stats.timing.cost_after, stats.timing.critical_arcs,
    );
    assert!(
        stats.autoplaced + stats.chain_basis > 0,
        "refiner had nothing to move -- check bind strengths",
    );
}

fn percent_change(before: WirelenT, after: WirelenT) -> f64 {
    100.0 * (after - before) as f64 / before as f64
}

fn pair_luts_with_flip_flops(ctx: &mut Context) {
    let lut_out = CellTypePort::new(ctx.id("LUT4"), ctx.id("F"));
    let ff_in = CellTypePort::new(ctx.id("DFF"), ctx.id("D"));
    let pairs = constrain_cell_pairs(ctx, &[lut_out], &[ff_in], 1, false);
    eprintln!("  (constrained {pairs} LUTFF pairs)");
}

fn opt_trans_cfg() -> OptTransPlacerCfg {
    let default = OptTransPlacerCfg::default();
    let cfg = OptTransPlacerCfg {
        num_threads: var("OT_THREADS").unwrap_or(8),
        max_outer_iters: var("OT_ITERS").unwrap_or(50),
        dcd_iters_per_cell: var("OT_DCD_ITERS").unwrap_or(default.dcd_iters_per_cell),
        steiner_weight: var("OT_STEINER").unwrap_or(default.steiner_weight),
        mst_edge_weight: var("OT_MST").unwrap_or(default.mst_edge_weight),
        seed: var("OT_SEED").unwrap_or(default.seed),
        ..default
    };
    eprintln!(
        "  cfg: iters={} dcd_iters={} steiner={} mst={} seed={}",
        cfg.max_outer_iters,
        cfg.dcd_iters_per_cell,
        cfg.steiner_weight,
        cfg.mst_edge_weight,
        cfg.seed
    );
    cfg
}

/// opt_trans locks IO cells as anchors. Release those that no BEL attribute pins.
fn release_io_anchors(ctx: &mut Context) {
    let bel_attr = ctx.id("BEL");
    let cells = ctx.design.iter_alive_cells();
    let anchors: Vec<_> = cells
        .filter(|(_, cell)| cell.bel_strength.is_locked() && !cell.attrs.contains_key(&bel_attr))
        .map(|(id, cell)| (id, cell.bel))
        .collect();
    for &(id, bel) in &anchors {
        ctx.design.cell_edit(id).set_bel(bel, PlaceStrength::Weak);
    }
    eprintln!(
        "  (released {} anchor locks before refinement)",
        anchors.len()
    );
}

/// nextpnr always follows legalisation with placer1_refine.
fn refine_opt_trans_placement(ctx: &mut Context) {
    let (before, _) = net_metric_wirelength(ctx);
    let start = Instant::now();
    let stats = refine_placement(ctx, &RefineCfg::default()).expect("refine opt_trans placement");
    let (after, _) = net_metric_wirelength(ctx);
    println!(
        "refine       : {before} -> {after}  ({:+.1}%)  timing {:.3} -> {:.3}  \
         {} cells {} chains  {:.2}s",
        percent_change(before, after),
        stats.timing.cost_before,
        stats.timing.cost_after,
        stats.autoplaced,
        stats.chain_basis,
        start.elapsed().as_secs_f64(),
    );
}

fn report_excess(ours: &Score, reference: &Score) {
    let excess = |class: fn(&Classes) -> Class| {
        class(&ours.classes).wirelength - class(&reference.classes).wirelength
    };
    let (lutff, io, core) = (excess(|c| c.lutff), excess(|c| c.io), excess(|c| c.core));
    println!("               excess:   lutff-pair {lutff:>6} | io {io:>6} | core {core:>6}");
    let total = lutff + io + core;
    println!(
        "               lutff-class share of excess: {lutff} of {total} ({:.0}%)",
        100.0 * lutff as f64 / total.max(1) as f64
    );
    let ours_rest = ours.wirelength - ours.classes.lutff.wirelength;
    let reference_rest = reference.wirelength - reference.classes.lutff.wirelength;
    println!(
        "               excluding lutff class: ours {ours_rest} vs nextpnr {reference_rest} = {:.3}x",
        ours_rest as f64 / reference_rest.max(1) as f64
    );
    if reference.wirelength > 0 {
        println!(
            "\nratio opt_trans / nextpnr = {:.3}x",
            ours.wirelength as f64 / reference.wirelength as f64
        );
    }
}

/// `OT_REFINE_VALIDATE=1` runs our refiner on nextpnr's placement and `writeonly` only
/// rewrites it. `OT_WRITE_PLACEMENT=<path>` writes a placement JSON for nextpnr to route.
/// `OT_PAIR_LUTFF=1` packs LUT/FF pairs. `OT_REFINE=1` runs placer1_refine after opt_trans,
/// and `OT_UNLOCK_IO=1` releases the IO anchors before it.
fn main() {
    eisenjoch::logging::to_stderr();
    let [chipdb, constids, bench, placed] =
        arguments("npnr_baseline_placers <chipdb.bin> <constids.inc> <bench.json> <placed.json>");

    let mut ctx = load(&chipdb, &constids, &placed);
    apply_nextpnr_placement(&mut ctx);
    let reference = report(&ctx, "nextpnr", "");

    let write_to = var::<String>("OT_WRITE_PLACEMENT");
    match var::<String>("OT_REFINE_VALIDATE").as_deref() {
        None | Some("0") => {}
        Some("writeonly") => {
            return write_placement_json(&ctx, &bench, &required("OT_WRITE_PLACEMENT"));
        }
        Some("1") => {
            refine_nextpnr_placement(&mut ctx, reference.wirelength);
            if let Some(path) = write_to {
                write_placement_json(&ctx, &bench, &path);
            }
            return;
        }
        Some(other) => panic!("OT_REFINE_VALIDATE must be 1 or writeonly, got {other}"),
    }

    let mut ctx = load(&chipdb, &constids, &bench);
    if flag("OT_PAIR_LUTFF") {
        pair_luts_with_flip_flops(&mut ctx);
    }
    let start = Instant::now();
    if let Err(error) = place_opt_trans(&mut ctx, &opt_trans_cfg()) {
        let secs = start.elapsed().as_secs_f64();
        println!("opt_trans    : FAILED after {secs:.1}s: {error}");
        return;
    }
    if flag("OT_REFINE") {
        if flag("OT_UNLOCK_IO") {
            release_io_anchors(&mut ctx);
        }
        refine_opt_trans_placement(&mut ctx);
    }
    let secs = start.elapsed().as_secs_f64();
    if let Some(path) = write_to {
        write_placement_json(&ctx, &bench, &path);
    }
    let ours = report(&ctx, "opt_trans", &format!("   {secs:.1}s"));
    report_excess(&ours, &reference);
}
