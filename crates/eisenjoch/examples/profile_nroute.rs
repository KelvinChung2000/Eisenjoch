//! Route one placed design with nRoute and write its search profile.
//!
//!   EISENJOCH_PROFILE_MODE=timing|stats|graph EISENJOCH_PROFILE_OUT=<dir>
//!   EISENJOCH_PROFILE_FIXTURE=<npnr_baseline dir> | EISENJOCH_PROFILE_CHIPDB,
//!   EISENJOCH_PROFILE_DESIGN and EISENJOCH_PROFILE_PLACEMENT

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the result line goes to stdout and the progress to stderr"
)]

mod common;

use common::{bels_by_nextpnr_name, load_chipdb, packed_context, required, unpacked_context};
use eisenjoch::checkpoint::{self, Checkpoint};
use eisenjoch::chipdb::{Direction, EveryArc};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{fixup_lut_pairs, Context};
use eisenjoch::env::{choice, flag, var};
use eisenjoch::metrics::compute_bbox;
use eisenjoch::netlist::NetId;
use eisenjoch::packer::passes::remove_nextpnr_iobs;
use eisenjoch::placer::heap::{PlacerHeap, PlacerHeapCfg};
use eisenjoch::placer::Placer;
use eisenjoch::router::net::{
    collect_routable_nets, collect_sink_wires, is_global_net, resolve_source_wire,
    source_wire_const_value,
};
use eisenjoch::router::nroute::profile::{self, CeilingHeuristic, Profile};
use eisenjoch::router::nroute::{NRoute, NRouteCfg, NRouteReport, RipUp};
use rustc_hash::FxHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Clone, Copy, PartialEq, strum::EnumString, strum::VariantNames)]
#[strum(serialize_all = "snake_case")]
enum Mode {
    Timing,
    Stats,
    Graph,
}

/// `every` reroutes every connection in each pass, `overused` only the overused ones.
fn rip_up() -> RipUp {
    match var::<String>("EISENJOCH_PROFILE_RIPUP").as_deref() {
        None => RipUp::default(),
        Some("every") => RipUp::EveryConnection,
        Some("overused") => RipUp::OverusedConnections,
        Some(other) => {
            panic!("EISENJOCH_PROFILE_RIPUP must be every or overused, got {other}")
        }
    }
}

fn fixture_context(dir: &Path) -> Context {
    let constids = dir.join("constids.inc");
    let db = load_chipdb(dir.join("shared_chipdb.bin"), Some(&constids));
    let mut ctx = unpacked_context(db, dir.join("placed.json"));
    remove_nextpnr_iobs(&mut ctx);
    let bels = bels_by_nextpnr_name(&ctx);
    let bel_attr = ctx.id("NEXTPNR_BEL");
    let cells = ctx.design.iter_alive_cells();
    let bindings: Vec<_> = cells
        .filter_map(|(cell, info)| Some((bels[&info.attrs.get(&bel_attr)?.as_str()], cell)))
        .collect();
    for (bel, cell) in bindings {
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
    }
    ctx
}

/// HeAP writes the `placement` checkpoint when it is absent. `EISENJOCH_PROFILE_CONSTIDS`
/// names the `constids.inc` of the chipdb when it is not the compiled-in one.
fn placed_context(chipdb: &str, design: &str, placement: &Path) -> Context {
    let constids = var::<PathBuf>("EISENJOCH_PROFILE_CONSTIDS");
    let mut ctx = packed_context(load_chipdb(chipdb, constids.as_deref()), design);
    if placement.exists() {
        let saved = Checkpoint::load_from_file(placement).expect("load placement");
        let report = checkpoint::restore(&mut ctx, &saved);
        assert!(
            report.cells_to_place.is_empty(),
            "placement checkpoint covers every cell"
        );
        return ctx;
    }
    let start = Instant::now();
    let default = PlacerHeapCfg::default();
    let cfg = PlacerHeapCfg {
        seed: 42,
        max_iterations: var("EISENJOCH_PROFILE_HEAP_ITERS").unwrap_or(default.max_iterations),
        ..default
    };
    PlacerHeap.place(&mut ctx, &cfg).expect("place");
    eprintln!("placed in {:.1}s", start.elapsed().as_secs_f64());
    checkpoint::save(&ctx, placement).expect("save placement");
    ctx
}

fn load_context() -> Context {
    if let Some(dir) = var::<PathBuf>("EISENJOCH_PROFILE_FIXTURE") {
        return fixture_context(&dir);
    }
    placed_context(
        &required("EISENJOCH_PROFILE_CHIPDB"),
        &required("EISENJOCH_PROFILE_DESIGN"),
        Path::new(&required("EISENJOCH_PROFILE_PLACEMENT")),
    )
}

fn write_lines(out: &Path, name: &str, lines: impl IntoIterator<Item = impl Display>) {
    let mut file = BufWriter::new(File::create(out.join(name)).expect("create output file"));
    for line in lines {
        writeln!(file, "{line}").expect("write output file");
    }
    file.flush().expect("write output file");
}

fn write_csv(out: &Path, name: &str, header: &str, rows: impl IntoIterator<Item = String>) {
    write_lines(out, name, std::iter::once(header.to_owned()).chain(rows));
}

fn write_graph(ctx: &Context, out: &Path) {
    let chipdb = ctx.chipdb();
    let start = Instant::now();
    let tile_wires = chipdb.tile_wires().count();
    let pips = chipdb.pips().count();
    let mut degrees: BTreeMap<usize, usize> = BTreeMap::new();
    let mut nodes = 0usize;
    let graph = chipdb.routing_graph();
    for wire in chipdb.wires() {
        let arcs = graph.expand(Direction::Downhill, graph.node(wire), &EveryArc);
        let degree = arcs.count();
        *degrees.entry(degree).or_default() += 1;
        nodes += 1;
    }
    let summary = format!(
        "grid {}x{} tiles {} tile_wires {tile_wires} nodes {nodes} pips {pips} secs {:.1}",
        chipdb.width(),
        chipdb.height(),
        chipdb.num_tiles(),
        start.elapsed().as_secs_f64()
    );
    let degrees = degrees
        .into_iter()
        .map(|(degree, count)| format!("outdeg {degree} {count}"));
    write_lines(out, "graph.txt", std::iter::once(summary).chain(degrees));
}

fn route_digest(ctx: &Context) -> u64 {
    let mut nets: Vec<NetId> = ctx.design.iter_net_indices().collect();
    nets.sort_unstable();
    let mut hasher = FxHasher::default();
    for net in nets {
        let mut wires: Vec<(u64, Option<u64>)> = ctx
            .design
            .net(net)
            .wires
            .iter()
            .map(|(wire, entry)| (wire.raw(), entry.pip.map(|pip| pip.raw())))
            .collect();
        wires.sort_unstable();
        (net.raw(), wires).hash(&mut hasher);
    }
    hasher.finish()
}

fn bound_wires_and_pips(ctx: &Context) -> (usize, usize) {
    ctx.design
        .iter_net_indices()
        .map(|net| ctx.design.net(net).wires.values())
        .fold((0, 0), |(wires, pips), entries| {
            entries.fold((wires, pips), |(wires, pips), entry| {
                (wires + 1, pips + usize::from(entry.pip.is_some()))
            })
        })
}

fn write_net_pips(ctx: &Context, out: &Path) {
    let rows = ctx.design.iter_net_indices().filter_map(|net| {
        let wires = ctx.design.net(net).wires.values();
        let pips = wires.filter(|entry| entry.pip.is_some()).count();
        (pips > 0).then(|| format!("{},{pips}", net.raw()))
    });
    write_csv(out, "net_pips.csv", "net,pips", rows);
}

fn write_searches(profile: &Profile, out: &Path) {
    let rows = profile.searches.iter().map(|r| {
        let c = r.counters;
        format!(
            "{:?},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:?},{},{},{},{},{},{},{},{},{}",
            r.kind,
            r.iteration,
            r.net.raw(),
            r.sink.raw(),
            r.sources,
            r.source_digest.map_or(-1, i128::from),
            r.path_digest,
            r.path_pips.map_or(-1, i64::from),
            r.manhattan.map_or(-1, i64::from),
            r.pops,
            c.pushes,
            c.expanded,
            c.stale_pops,
            c.source_estimate,
            c.reached_cost,
            c.reached_penalty,
            r.exit,
            r.reached_wires.map_or(-1, i64::from),
            r.elapsed.as_nanos(),
            r.reverse.settled,
            r.reverse.known,
            r.reverse.elapsed.as_nanos(),
            c.group_moves,
            r.nearest_source_cost.unwrap_or(-1),
            c.reverse_promoted,
            c.field_settled
        )
    });
    write_csv(out, "searches.csv", "kind,iteration,net,sink,sources,source_digest,path_digest,path_pips,manhattan,pops,pushes,expanded,stale_pops,source_estimate,reached_cost,reached_penalty,exit,reached_wires,ns,reverse_settled,reverse_known,reverse_ns,group_moves,nearest_source_cost,reverse_promoted,field_settled", rows);
}

fn write_ceiling(profile: &Profile, out: &Path) {
    let per_heuristic = CeilingHeuristic::ALL
        .iter()
        .map(|h| format!("pops_{h:?},cost_{h:?},path_{h:?}"))
        .collect::<Vec<_>>()
        .join(",");
    let header = format!(
        "iteration,net,sink,sources,path_pips,{per_heuristic},\
         exact_settled,admissibility_checks,consistency_checks"
    );
    let rows = profile.ceiling.iter().map(|c| {
        let runs = c.runs.iter();
        let runs = runs
            .map(|run| format!("{},{},{}", run.pops, run.cost, run.path_digest))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{},{},{},{},{},{runs},{},{},{}",
            c.iteration,
            c.net.raw(),
            c.sink.raw(),
            c.sources,
            c.path_pips,
            c.exact_settled,
            c.admissibility_checks,
            c.consistency_checks
        )
    });
    write_csv(out, "ceiling.csv", &header, rows);
}

fn write_passes(profile: &Profile, out: &Path) {
    let rows = profile.cost_diffs.iter().map(|d| {
        format!(
            "{},{},{},{},{},{},{},{}",
            d.iteration,
            d.tracked_wires,
            d.changed,
            d.usage_changed,
            d.history_changed,
            d.present_scale_changed,
            d.reached_previous_iteration,
            d.changed_and_reached
        )
    });
    write_csv(out, "cost_diffs.csv", "iteration,tracked_wires,changed,usage_changed,history_changed,present_scale_changed,reached_previous_iteration,changed_and_reached", rows);
    let rows = profile.pass_connections.iter().map(|p| {
        format!(
            "{},{},{},{},{},{}",
            p.iteration,
            p.nets,
            p.connections,
            p.nets_with_overuse,
            p.overused_connections,
            p.planned_pips
        )
    });
    write_csv(
        out,
        "pass_connections.csv",
        "iteration,nets,connections,nets_with_overuse,overused_connections,planned_pips",
        rows,
    );
    let rows = profile
        .overused_connections
        .iter()
        .map(|c| format!("{},{},{}", c.iteration, c.net.raw(), c.sink.raw()));
    write_csv(out, "overused_connections.csv", "iteration,net,sink", rows);
    let rows = profile
        .spans
        .iter()
        .map(|s| format!("{},{}", s.iteration, s.elapsed.as_nanos()));
    write_csv(out, "spans.csv", "iteration,ns", rows);
}

fn write_footprints(profile: &Profile, out: &Path) {
    let rows = profile.pass_memory.iter().map(|m| {
        format!(
            "{},{},{},{},{},{},{},{}",
            m.iteration,
            m.vm_rss_kb,
            m.vm_hwm_kb,
            m.malloc_arena,
            m.malloc_in_use,
            m.malloc_free,
            m.malloc_mmap,
            m.net_map_capacity
        )
    });
    write_csv(out, "pass_memory.csv", "iteration,vm_rss_kb,vm_hwm_kb,malloc_arena,malloc_in_use,malloc_free,malloc_mmap,net_map_capacity", rows);
    let rows = profile.sink_footprints.iter().map(|f| {
        let p = f.footprint;
        format!(
            "{},{},{},{},{},{},{},{}",
            f.iteration,
            f.net.raw(),
            f.sink.raw(),
            p.settled,
            p.boundary,
            p.retained_bytes,
            p.tiles,
            p.max_distance
        )
    });
    write_csv(
        out,
        "sink_footprint.csv",
        "iteration,net,sink,settled,boundary,retained_bytes,tiles,max_distance",
        rows,
    );
    let rows = profile.net_overlaps.iter().map(|o| {
        format!(
            "{},{},{},{},{},{}",
            o.iteration,
            o.net.raw(),
            o.sinks,
            o.settled_sum,
            o.settled_union,
            o.sink_map_capacity
        )
    });
    write_csv(
        out,
        "net_overlap.csv",
        "iteration,net,sinks,settled_sum,settled_union,sink_map_capacity",
        rows,
    );
}

fn write_nets(ctx: &Context, nets: &[NetId], out: &Path) {
    let rows = nets.iter().map(|&net| {
        let info = ctx.net(net);
        let driver = info
            .driver_cell_port()
            .expect("routable nets have a driver");
        let user_ports: BTreeSet<&str> = info
            .users()
            .iter()
            .map(|user| ctx.name_of(user.port))
            .collect();
        let const_value = resolve_source_wire(ctx, net)
            .expect("source wire resolves")
            .map_or(0, |wire| source_wire_const_value(ctx, wire));
        format!(
            "{},\"{}\",{},{},{},{},{},{},{}",
            net.raw(),
            ctx.name_of(info.name_id()),
            info.num_users(),
            collect_sink_wires(ctx, net)
                .expect("a routed net has every sink wire")
                .len(),
            const_value,
            is_global_net(ctx, net),
            ctx.cell(driver.cell).cell_type(),
            ctx.name_of(driver.port),
            user_ports.into_iter().collect::<Vec<_>>().join("|")
        )
    });
    write_csv(
        out,
        "nets.csv",
        "net,name,users,sinks,const_value,global,driver_type,driver_port,user_ports",
        rows,
    );
}

fn write_bboxes(ctx: &Context, nets: &[NetId], margin: i32, out: &Path) {
    let rows = nets.iter().map(|&net| {
        let bb = compute_bbox(ctx, net, margin);
        format!("{},{},{},{},{}", net.raw(), bb.x0, bb.y0, bb.x1, bb.y1)
    });
    write_csv(out, "net_bbox.csv", "net,x0,y0,x1,y1", rows);
}

fn write_folded(report: &pprof::Report, out: &Path) {
    let lines = report.data.iter().map(|(frames, count)| {
        let symbols = frames.frames.iter().flatten().rev();
        let stack: Vec<String> = symbols.map(pprof::Symbol::name).collect();
        format!("{};{} {count}", frames.thread_name, stack.join(";"))
    });
    write_lines(out, "folded.txt", lines);
}

fn write_iterations(report: &NRouteReport, out: &Path) {
    let rows = report.iterations.iter().enumerate().map(|(i, record)| {
        format!(
            "{i},{},{},{},{}",
            record.replanned_nets,
            record.rerouted_connections,
            record.device_sinks,
            record.overused_wires
        )
    });
    write_csv(
        out,
        "iterations.csv",
        "iteration,replanned_nets,rerouted_connections,device_sinks,overused_wires",
        rows,
    );
}

fn router_cfg() -> NRouteCfg {
    let default = NRouteCfg::default();
    NRouteCfg {
        bb_margin: var("EISENJOCH_PROFILE_BB_MARGIN").unwrap_or(default.bb_margin),
        bb_growth_period: var("EISENJOCH_PROFILE_BB_GROWTH_PERIOD")
            .unwrap_or(default.bb_growth_period),
        max_iterations: var("EISENJOCH_PROFILE_MAX_ITERS").unwrap_or(default.max_iterations),
        verbose: true,
        rip_up: rip_up(),
        ..default
    }
}

/// `EISENJOCH_PROFILE_FOOTPRINT=1` writes the cost-to-go and allocator footprint after every
/// pass. `EISENJOCH_PROFILE_NEAREST_RERUN=1` runs every search again with h capped at the
/// nearest source and the least unsettled distance, and asserts equal cost.
fn main() {
    eisenjoch::logging::to_stderr();
    let mode: Mode = choice("EISENJOCH_PROFILE_MODE").expect("EISENJOCH_PROFILE_MODE must be set");
    let out = PathBuf::from(required("EISENJOCH_PROFILE_OUT"));
    std::fs::create_dir_all(&out).expect("create output directory");
    let mut ctx = load_context();
    if mode == Mode::Graph {
        return write_graph(&ctx, &out);
    }

    let cfg = router_cfg();
    fixup_lut_pairs(&mut ctx);
    let nets = collect_routable_nets(&ctx);
    eprintln!("routable nets: {}", nets.len());
    write_bboxes(&ctx, &nets, cfg.bb_margin, &out);
    write_nets(&ctx, &nets, &out);

    profile::start(mode == Mode::Stats);
    profile::sample_ceiling(var("EISENJOCH_PROFILE_CEILING_RATE").unwrap_or(0));
    profile::rerun_at_nearest_source(flag("EISENJOCH_PROFILE_NEAREST_RERUN"));
    profile::record_footprints(flag("EISENJOCH_PROFILE_FOOTPRINT"));
    let sampler = (mode == Mode::Timing).then(|| {
        pprof::ProfilerGuardBuilder::default()
            .frequency(var("EISENJOCH_PROFILE_HZ").unwrap_or(499))
            .blocklist(&["libc", "libgcc", "pthread", "vdso"])
            .build()
            .expect("start sampler")
    });
    let start = Instant::now();
    let report = NRoute.route_nets_report(&mut ctx, &cfg, &nets);
    let route_secs = start.elapsed().as_secs_f64();
    let samples = sampler.map(|guard| guard.report().build().expect("sampler report"));
    let profile = profile::take();
    write_searches(&profile, &out);
    write_ceiling(&profile, &out);
    write_passes(&profile, &out);
    if !profile.pass_memory.is_empty() {
        write_footprints(&profile, &out);
    }
    if let Some(samples) = &samples {
        write_folded(samples, &out);
    }
    write_net_pips(&ctx, &out);

    let (status, iterations) = match &report {
        Ok(report) => {
            write_iterations(report, &out);
            ("converged".to_owned(), report.iterations.len())
        }
        Err(error) => {
            write_lines(&out, "iterations.csv", [format!("error {error}")]);
            (format!("error:{error}"), 0)
        }
    };
    let (wires, pips) = bound_wires_and_pips(&ctx);
    println!(
        "ROUTE status={status} route_secs={route_secs:.3} iterations={iterations} searches={} digest={:016x} wires={wires} pips={pips}",
        profile.searches.len(),
        route_digest(&ctx)
    );
}
