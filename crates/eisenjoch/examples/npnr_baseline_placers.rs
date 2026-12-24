//! Score upstream nextpnr's placement and eisenjoch's `opt_trans` placement of the same
//! netlist with `get_net_metric` on the shared nextpnr fabric.
//!
//! Usage:
//!   npnr_baseline_placers <chipdb.bin> <constids.inc> <bench.json> <placed.json>
//!
//! Env: OT_REFINE_VALIDATE=1 runs our refiner on nextpnr's placement (`writeonly` only
//! rewrites it); OT_WRITE_PLACEMENT=<path> writes a placement JSON for nextpnr to route;
//! OT_PAIR_LUTFF=1 packs LUT/FF pairs; OT_REFINE=1 runs placer1_refine after opt_trans,
//! with OT_UNLOCK_IO=1 releasing the IO anchors first.

use eisenjoch::chipdb::{parse_constids_inc, BelId, ChipDb};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::frontend::parse_json;
use eisenjoch::placer::opt_trans::{place_opt_trans, OptTransPlacerCfg};
use eisenjoch::placer::place_common::{get_net_metric, MetricType, WirelenT};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

fn load(chipdb: &str, constids: &str, design: &str) -> Context {
    let known = parse_constids_inc(&std::fs::read_to_string(constids).expect("constids.inc"));
    let db = ChipDb::load_with_known_constids(Path::new(chipdb), &known).expect("load chipdb");
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(design).expect("read design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parse design");
    // The example uarch's pack() drops nextpnr's IO pseudo-cells, which would compete
    // with the synthesised INBUF/OUTBUF for IO bels.
    let trimmed = eisenjoch::packer::passes::remove_nextpnr_iobs(&mut ctx).expect("trim iobs");
    eprintln!("  (trimmed {trimmed} nextpnr IO pseudo-cells)");
    adapt_cell_types(&mut ctx);
    apply_bel_constraints(&mut ctx);
    install_slice_valid(&mut ctx);
    ctx
}

/// Lock cells carrying a `BEL` attribute, as nextpnr's placer constraints do. The clock
/// buffer must stay at X1Y0, the only tile with the `GCLK_OUT` pip into the clock ladder.
fn apply_bel_constraints(ctx: &mut Context) {
    let bel_attr = ctx.id("BEL");
    let by_name = bel_name_map(ctx);
    let wanted: Vec<_> = ctx
        .design
        .iter_alive_cells()
        .filter_map(|(c, cell)| Some((c, cell.attrs.get(&bel_attr)?.as_str())))
        .collect();
    for (c, name) in wanted {
        let bel = *by_name
            .get(&name)
            .unwrap_or_else(|| panic!("BEL constraint names no such bel: {name}"));
        assert!(
            ctx.bind_bel(bel, c, PlaceStrength::Locked),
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
        let bel_type = ctx.chipdb().bel_type(bel);
        if bel_type == "LUT4" || bel_type == "DFF" {
            let loc = ctx.chipdb().bel_loc(bel);
            by_loc.insert((loc.x, loc.y, loc.z), bel);
        }
    }
    let (lut_f, ff_d, lut_i3) = (ctx.id("F"), ctx.id("D"), ctx.id("I[3]"));

    ctx.set_validity_check(std::sync::Arc::new(move |ctx: &Context, bel: BelId| {
        let loc = ctx.chipdb().bel_loc(bel);
        let (lut_z, ff_z) = match ctx.chipdb().bel_type(bel) {
            "LUT4" => (loc.z, loc.z + 1),
            "DFF" => (loc.z - 1, loc.z),
            _ => return true,
        };
        let cell_at_z = |z| {
            by_loc
                .get(&(loc.x, loc.y, z))
                .and_then(|&b| ctx.bel(b).bound_cell().map(|c| c.id()))
        };
        let (Some(lut), Some(ff)) = (cell_at_z(lut_z), cell_at_z(ff_z)) else {
            return true;
        };
        let ff_fed_by_lut =
            ctx.design.cell(lut).port_net(lut_f) == ctx.design.cell(ff).port_net(ff_d);
        ff_fed_by_lut || ctx.design.cell(lut).port_net(lut_i3).is_none()
    }));
}

/// `"X{x}Y{y}/{bel}"` -> bel, the name form nextpnr reads and writes.
fn bel_name_map(ctx: &Context) -> HashMap<String, BelId> {
    let mut by_name = HashMap::new();
    for bel in ctx.chipdb().bels() {
        let loc = ctx.chipdb().bel_loc(bel);
        by_name.insert(
            format!("X{}Y{}/{}", loc.x, loc.y, ctx.chipdb().bel_name(bel)),
            bel,
        );
    }
    by_name
}

/// Write the input netlist with our placement as `NEXTPNR_BEL` attributes for nextpnr
/// to route. Without `BEL_STRENGTH` nextpnr binds at USER, which no placer moves; the
/// constant drivers its pack() creates are left for it to place.
fn write_placement_json(ctx: &Context, bench: &str, out: &str) {
    let mut root: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(bench).expect("read bench")).expect("json");
    let top = ctx.name_of(ctx.design.top_module).to_owned();
    let cells = root["modules"][&top]["cells"]
        .as_object_mut()
        .unwrap_or_else(|| panic!("no cells in module {top}"));

    let mut injected = 0usize;
    let mut unplaced = Vec::new();
    for (name, cell_json) in cells.iter_mut() {
        let id = ctx.id(name);
        let Some(c) = ctx.design.cell_by_name(id) else {
            panic!("JSON cell {name} is absent from our design")
        };
        match ctx.design.cell(c).bel {
            Some(bel) => {
                let loc = ctx.chipdb().bel_loc(bel);
                let bel_name = format!("X{}Y{}/{}", loc.x, loc.y, ctx.chipdb().bel_name(bel));
                cell_json["attributes"]["NEXTPNR_BEL"] = serde_json::Value::String(bel_name);
                // Drop `BEL` like upstream archInfoToAttributes(); the placer would bind
                // it a second time and fail.
                if let Some(a) = cell_json["attributes"].as_object_mut() {
                    a.remove("BEL");
                }
                injected += 1;
            }
            None => unplaced.push(name.clone()),
        }
    }
    assert!(unplaced.is_empty(), "cells left unplaced: {unplaced:?}");
    std::fs::write(out, serde_json::to_string(&root).expect("serialize")).expect("write placement");
    eprintln!("  (wrote {injected} NEXTPNR_BEL attrs to {out})");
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
        let (from_id, to_id) = (ctx.id(from), ctx.id(to));
        let victims: Vec<_> = ctx
            .design
            .iter_alive_cells()
            .filter(|(_, c)| c.cell_type == from_id)
            .map(|(i, _)| i)
            .collect();
        for i in victims {
            ctx.design.cell_edit(i).set_type(to_id);
        }
    }
}

/// Sum of `get_net_metric(WIRELENGTH)` over every net.
fn score(ctx: &Context) -> (WirelenT, usize) {
    let mut total: WirelenT = 0;
    let mut n = 0usize;
    for net in ctx.nets() {
        let mut tns = 0.0f32;
        total += get_net_metric(ctx, net.id(), MetricType::Wirelength, &mut tns);
        n += 1;
    }
    (total, n)
}

/// (total wirelength, net count) per net class.
#[derive(Default, Clone, Copy)]
struct ClassStats {
    lutff: (WirelenT, usize),
    io: (WirelenT, usize),
    core: (WirelenT, usize),
}

/// Split wirelength into `lutff` (LUT4.F feeding a single DFF.D, the nets nextpnr packs
/// into one slice), `io` (other nets touching an IO cell) and `core`.
fn score_by_class(ctx: &Context) -> ClassStats {
    let (iob, lut4, dff) = (ctx.id("IOB"), ctx.id("LUT4"), ctx.id("DFF"));
    let mut s = ClassStats::default();
    for net in ctx.nets() {
        let id = net.id();
        let info = ctx.design.net(id);
        let live: Vec<_> = info
            .users()
            .iter()
            .copied()
            .filter(|p| p.cell.is_some())
            .collect();
        let drv = info.driver().filter(|p| p.cell.is_some());

        let is_lutff = drv.is_some_and(|d| ctx.design.cell(d.cell).cell_type == lut4)
            && live.len() == 1
            && ctx.design.cell(live[0].cell).cell_type == dff;
        let touches_io = drv
            .into_iter()
            .chain(live.iter().copied())
            .any(|p| ctx.design.cell(p.cell).cell_type == iob);

        let mut tns = 0.0f32;
        let wl = get_net_metric(ctx, id, MetricType::Wirelength, &mut tns);
        let slot = if is_lutff {
            &mut s.lutff
        } else if touches_io {
            &mut s.io
        } else {
            &mut s.core
        };
        slot.0 += wl;
        slot.1 += 1;
    }
    s
}

fn report_classes(label: &str, s: ClassStats) {
    println!(
        "               {label:<9} lutff-pair {:>6} / {:>4} nets | io {:>6} / {:>4} | core {:>6} / {:>4}",
        s.lutff.0, s.lutff.1, s.io.0, s.io.1, s.core.0, s.core.1
    );
}

fn bound_count(ctx: &Context) -> (usize, usize) {
    let mut bound = 0usize;
    let mut total = 0usize;
    for cell_idx in ctx.design.iter_cell_indices() {
        total += 1;
        if ctx.design.cell(cell_idx).bel.is_some() {
            bound += 1;
        }
    }
    (bound, total)
}

/// Rebuild nextpnr's placement from `NEXTPNR_BEL`, porting `BaseCtx::attributesToArchInfo`.
/// Strength comes from `BEL_STRENGTH` (default USER), so the pinned clock buffer stays put.
fn apply_nextpnr_placement(ctx: &mut Context) {
    let by_name = bel_name_map(ctx);
    let bel_attr = ctx.id("NEXTPNR_BEL");
    let strength_attr = ctx.id("BEL_STRENGTH");
    let bindings: Vec<_> = ctx
        .design
        .iter_cell_indices()
        .filter_map(|c| {
            let cell = ctx.design.cell(c);
            let name = cell.attrs.get(&bel_attr)?.as_str();
            let strength = cell
                .attrs
                .get(&strength_attr)
                .and_then(|v| i64::from_str_radix(v.as_str().trim(), 2).ok())
                .map_or(PlaceStrength::User, place_strength_from_i64);
            Some((*by_name.get(&name)?, c, strength))
        })
        .collect();
    for (bel, c, strength) in bindings {
        assert!(ctx.bind_bel(bel, c, strength), "bind failed");
    }
}

fn place_strength_from_i64(v: i64) -> PlaceStrength {
    match v {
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

fn main() {
    eisenjoch::logging::to_stderr();
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 4 {
        eprintln!("usage: <chipdb.bin> <constids.inc> <bench.json> <placed.json>");
        std::process::exit(2);
    }
    let (chipdb, constids, bench, placed) = (&a[0], &a[1], &a[2], &a[3]);

    let mut ref_ctx = load(chipdb, constids, placed);
    apply_nextpnr_placement(&mut ref_ctx);
    let (ref_wl, ref_nets) = score(&ref_ctx);
    let (rb, rt) = bound_count(&ref_ctx);
    let rs = score_by_class(&ref_ctx);
    println!("nextpnr      : wirelength {ref_wl:>8}   nets {ref_nets:>5}   bound {rb}/{rt}");
    report_classes("", rs);

    // Control: rewrite nextpnr's placement unrefined, so a routing failure blames the writer.
    if std::env::var("OT_REFINE_VALIDATE").as_deref() == Ok("writeonly") {
        let path = std::env::var("OT_WRITE_PLACEMENT")
            .expect("OT_REFINE_VALIDATE=writeonly needs OT_WRITE_PLACEMENT");
        write_placement_json(&ref_ctx, bench, &path);
        return;
    }

    if std::env::var("OT_REFINE_VALIDATE").as_deref() == Ok("1") {
        // The timing term is silently off without a speed grade.
        let n_grades = ref_ctx.chipdb().num_speed_grades();
        let mut non_ignore = 0usize;
        for net in ref_ctx.nets() {
            let Some(d) = ref_ctx.design.net(net.id()).driver() else {
                continue;
            };
            if ref_ctx.port_timing_class(d.cell, d.port)
                != eisenjoch::common::TimingPortClass::Ignore
            {
                non_ignore += 1;
            }
        }
        println!("               speed grades {n_grades}, {non_ignore} nets with a timed driver");
        assert!(
            non_ignore > 0,
            "no net has a timed driver -- the timing half of the objective is \
             inert and the run is wirelength-only",
        );

        let cfg = eisenjoch::placer::RefineCfg::default();
        let t = Instant::now();
        let stats = eisenjoch::placer::refine_placement(&mut ref_ctx, &cfg)
            .expect("refine nextpnr placement");
        let (post_wl, _) = score(&ref_ctx);
        println!(
            "refine       : {ref_wl} -> {post_wl}  ({:+.1}%)  in {:.2}s",
            100.0 * (post_wl - ref_wl) as f64 / ref_wl as f64,
            t.elapsed().as_secs_f64(),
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
        // Write onto the original netlist: nextpnr's output still has the IO pseudo-cells,
        // which would trip its duplicate-name assertion.
        if let Ok(path) = std::env::var("OT_WRITE_PLACEMENT") {
            write_placement_json(&ref_ctx, bench, &path);
        }
        return;
    }

    let mut ot_ctx = load(chipdb, constids, bench);

    // Compare the value: an empty `OT_PAIR_LUTFF=` must not enable pairing.
    if std::env::var("OT_PAIR_LUTFF").as_deref() == Ok("1") {
        let (lut4, dff) = (ot_ctx.id("LUT4"), ot_ctx.id("DFF"));
        let (f, d) = (ot_ctx.id("F"), ot_ctx.id("D"));
        let n = eisenjoch::packer::passes::constrain_cell_pairs(
            &mut ot_ctx,
            &[eisenjoch::packer::passes::CellTypePort::new(lut4, f)],
            &[eisenjoch::packer::passes::CellTypePort::new(dff, d)],
            1,
            false,
        );
        eprintln!("  (constrained {n} LUTFF pairs)");
    }

    let t = Instant::now();
    let envf = |k: &str, d: f64| -> f64 { eisenjoch::env::var::<f64>(k).unwrap_or(d) };
    let envu = |k: &str, d: usize| -> usize { eisenjoch::env::var::<usize>(k).unwrap_or(d) };
    let mut cfg = OptTransPlacerCfg::default();
    cfg.num_threads = envu("OT_THREADS", 8);
    cfg.max_outer_iters = envu("OT_ITERS", 50);
    cfg.dcd_iters_per_cell = envu("OT_DCD_ITERS", cfg.dcd_iters_per_cell);
    cfg.steiner_weight = envf("OT_STEINER", cfg.steiner_weight);
    cfg.mst_edge_weight = envf("OT_MST", cfg.mst_edge_weight);
    cfg.seed = envu("OT_SEED", cfg.seed as usize) as u64;
    eprintln!(
        "  cfg: iters={} dcd_iters={} steiner={} mst={} seed={}",
        cfg.max_outer_iters,
        cfg.dcd_iters_per_cell,
        cfg.steiner_weight,
        cfg.mst_edge_weight,
        cfg.seed
    );
    match place_opt_trans(&mut ot_ctx, &cfg) {
        Ok(()) => {
            // nextpnr always follows legalisation with placer1_refine.
            if std::env::var("OT_REFINE").as_deref() == Ok("1") {
                // opt_trans locks IO cells as LOCKED anchors; release those no BEL attribute pins.
                if std::env::var("OT_UNLOCK_IO").as_deref() == Ok("1") {
                    let bel_attr = ot_ctx.id("BEL");
                    let to_free: Vec<_> = ot_ctx
                        .design
                        .iter_alive_cells()
                        .filter(|(_, c)| {
                            c.bel_strength.is_locked() && !c.attrs.contains_key(&bel_attr)
                        })
                        .map(|(id, c)| (id, c.bel))
                        .collect();
                    let n = to_free.len();
                    for (id, bel) in to_free {
                        ot_ctx
                            .design
                            .cell_edit(id)
                            .set_bel(bel, PlaceStrength::Weak);
                    }
                    eprintln!("  (released {n} anchor locks before refinement)");
                }
                let (pre_wl, _) = score(&ot_ctx);
                let rcfg = eisenjoch::placer::RefineCfg::default();
                let rt = Instant::now();
                let rstats = eisenjoch::placer::refine_placement(&mut ot_ctx, &rcfg)
                    .expect("refine opt_trans placement");
                let (post_wl, _) = score(&ot_ctx);
                println!(
                    "refine       : {pre_wl} -> {post_wl}  ({:+.1}%)  timing {:.3} -> {:.3}  \
                     {} cells {} chains  {:.2}s",
                    100.0 * (post_wl - pre_wl) as f64 / pre_wl as f64,
                    rstats.timing.cost_before,
                    rstats.timing.cost_after,
                    rstats.autoplaced,
                    rstats.chain_basis,
                    rt.elapsed().as_secs_f64(),
                );
            }
            let secs = t.elapsed().as_secs_f64();
            let (wl, nets) = score(&ot_ctx);
            let (b, tot) = bound_count(&ot_ctx);
            let os = score_by_class(&ot_ctx);
            if let Ok(path) = std::env::var("OT_WRITE_PLACEMENT") {
                write_placement_json(&ot_ctx, bench, &path);
            }
            println!(
                "opt_trans    : wirelength {wl:>8}   nets {nets:>5}   bound {b}/{tot}   {secs:.1}s"
            );
            report_classes("", os);
            println!(
                "               excess:   lutff-pair {:>6} | io {:>6} | core {:>6}",
                os.lutff.0 - rs.lutff.0,
                os.io.0 - rs.io.0,
                os.core.0 - rs.core.0
            );
            let ex_lutff = os.lutff.0 - rs.lutff.0;
            let ex_rest = (os.io.0 - rs.io.0) + (os.core.0 - rs.core.0);
            println!(
                "               lutff-class share of excess: {ex_lutff} of {} ({:.0}%)",
                ex_lutff + ex_rest,
                100.0 * ex_lutff as f64 / (ex_lutff + ex_rest).max(1) as f64
            );
            println!(
                "               excluding lutff class: ours {} vs nextpnr {} = {:.3}x",
                wl - os.lutff.0,
                ref_wl - rs.lutff.0,
                (wl - os.lutff.0) as f64 / (ref_wl - rs.lutff.0).max(1) as f64
            );
            if ref_wl > 0 {
                println!(
                    "\nratio opt_trans / nextpnr = {:.3}x",
                    wl as f64 / ref_wl as f64
                );
            }
        }
        Err(e) => println!(
            "opt_trans    : FAILED after {:.1}s: {e}",
            t.elapsed().as_secs_f64()
        ),
    }
}
