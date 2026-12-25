//! Route one placed design with nRoute and write its search profile.
//!
//!   EISENJOCH_PROFILE_MODE=timing|stats|graph EISENJOCH_PROFILE_OUT=<dir>
//!   EISENJOCH_PROFILE_FIXTURE=<npnr_baseline dir> | EISENJOCH_PROFILE_CHIPDB + EISENJOCH_PROFILE_DESIGN
//!   EISENJOCH_PROFILE_PLACEMENT=<checkpoint>, written by HeAP when absent
//!   EISENJOCH_PROFILE_CONSTIDS=<constids.inc> the chipdb was built with, when not the compiled-in one
//!   EISENJOCH_PROFILE_FOOTPRINT=1 writes the cost-to-go and allocator footprint after every pass
//!   EISENJOCH_PROFILE_NEAREST_RERUN=1 re-runs every search with h capped at the nearest source and the least unsettled distance, and asserts equal cost
//!   EISENJOCH_PROFILE_RIPUP=every|overused reroutes every connection or only overused ones each pass

use eisenjoch::checkpoint::{self, Checkpoint};
use eisenjoch::chipdb::{parse_constids_inc, BelId, ChipDb};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{fixup_lut_pairs, Context};
use eisenjoch::frontend::parse_json;
use eisenjoch::metrics::compute_bbox;
use eisenjoch::netlist::NetId;
use eisenjoch::packer;
use eisenjoch::placer::heap::{PlacerHeap, PlacerHeapCfg};
use eisenjoch::placer::Placer;
use eisenjoch::router::net::{
    collect_routable_nets, collect_sink_wires, is_global_net, resolve_source_wire,
    source_wire_const_value,
};
use eisenjoch::router::nroute::profile::{self, CeilingHeuristic, Profile};
use eisenjoch::router::nroute::{NRoute, NRouteCfg, RipUp};
use rustc_hash::FxHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Timing,
    Stats,
    Graph,
}

fn rip_up() -> RipUp {
    match env::var("EISENJOCH_PROFILE_RIPUP").as_deref() {
        Err(env::VarError::NotPresent) => RipUp::default(),
        Ok("every") => RipUp::EveryConnection,
        Ok("overused") => RipUp::OverusedConnections,
        other => panic!("EISENJOCH_PROFILE_RIPUP must be every or overused, got {other:?}"),
    }
}

fn required(var: &str) -> String {
    env::var(var).unwrap_or_else(|_| panic!("{var} must be set"))
}

fn parsed<T: std::str::FromStr>(var: &str, default: T) -> T {
    env::var(var).map_or(default, |value| {
        value
            .parse()
            .unwrap_or_else(|_| panic!("{var} must parse, got {value}"))
    })
}

fn fixture_context(dir: &Path) -> Context {
    let constids = std::fs::read_to_string(dir.join("constids.inc")).expect("fixture constids");
    let db = ChipDb::load_with_known_constids(
        &dir.join("shared_chipdb.bin"),
        &parse_constids_inc(&constids),
    )
    .expect("fixture chipdb loads");
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(dir.join("placed.json")).expect("fixture placed design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("placed design parses");
    packer::passes::remove_nextpnr_iobs(&mut ctx).expect("pseudo-cells trim");
    let bels: HashMap<String, BelId> = ctx
        .chipdb()
        .bels()
        .map(|bel| {
            let loc = ctx.chipdb().bel_loc(bel);
            (
                format!("X{}Y{}/{}", loc.x, loc.y, ctx.chipdb().bel_name(bel)),
                bel,
            )
        })
        .collect();
    let bel_attr = ctx.id("NEXTPNR_BEL");
    let bindings: Vec<_> = ctx
        .design
        .iter_alive_cells()
        .filter_map(|(cell, info)| Some((bels[info.attrs.get(&bel_attr)?.as_str().as_str()], cell)))
        .collect();
    for (bel, cell) in bindings {
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
    }
    ctx
}

fn placed_context(chipdb: &str, design: &str, placement: &Path) -> Context {
    let db = match env::var("EISENJOCH_PROFILE_CONSTIDS") {
        Ok(constids) => ChipDb::load_with_known_constids(
            Path::new(chipdb),
            &parse_constids_inc(&std::fs::read_to_string(constids).expect("read constids")),
        ),
        Err(_) => ChipDb::load(Path::new(chipdb)),
    }
    .expect("load chipdb");
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(design).expect("read design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parse design");
    packer::pack_default(&mut ctx).expect("pack");
    if placement.exists() {
        let saved = Checkpoint::load_from_file(placement).expect("load placement");
        let report = checkpoint::restore(&mut ctx, &saved).expect("restore placement");
        assert!(
            report.cells_to_place.is_empty(),
            "placement checkpoint covers every cell"
        );
        return ctx;
    }
    let start = Instant::now();
    let cfg = PlacerHeapCfg {
        seed: 42,
        max_iterations: parsed(
            "EISENJOCH_PROFILE_HEAP_ITERS",
            PlacerHeapCfg::default().max_iterations,
        ),
        ..PlacerHeapCfg::default()
    };
    PlacerHeap.place(&mut ctx, &cfg).expect("place");
    eprintln!("placed in {:.1}s", start.elapsed().as_secs_f64());
    checkpoint::save(&ctx, placement).expect("save placement");
    ctx
}

fn load_context() -> Context {
    match env::var("EISENJOCH_PROFILE_FIXTURE") {
        Ok(dir) => fixture_context(Path::new(&dir)),
        Err(_) => placed_context(
            &required("EISENJOCH_PROFILE_CHIPDB"),
            &required("EISENJOCH_PROFILE_DESIGN"),
            Path::new(&required("EISENJOCH_PROFILE_PLACEMENT")),
        ),
    }
}

fn create(out: &Path, name: &str) -> BufWriter<File> {
    BufWriter::new(File::create(out.join(name)).expect("create output file"))
}

fn write_graph(ctx: &Context, out: &Path) {
    let chipdb = ctx.chipdb();
    let start = Instant::now();
    let tile_wires = chipdb.tile_wires().count();
    let pips = chipdb.pips().count();
    let mut degrees: BTreeMap<usize, usize> = BTreeMap::new();
    let mut nodes = 0usize;
    for node in chipdb.wires() {
        let degree = chipdb.routing_graph().downhill_of(node).count();
        *degrees.entry(degree).or_default() += 1;
        nodes += 1;
    }
    let mut file = create(out, "graph.txt");
    writeln!(
        file,
        "grid {}x{} tiles {} tile_wires {tile_wires} nodes {nodes} pips {pips} secs {:.1}",
        chipdb.width(),
        chipdb.height(),
        chipdb.num_tiles(),
        start.elapsed().as_secs_f64()
    )
    .unwrap();
    for (degree, count) in degrees {
        writeln!(file, "outdeg {degree} {count}").unwrap();
    }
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
    let mut file = create(out, "net_pips.csv");
    writeln!(file, "net,pips").unwrap();
    for net in ctx.design.iter_net_indices() {
        let pips = ctx
            .design
            .net(net)
            .wires
            .values()
            .filter(|entry| entry.pip.is_some())
            .count();
        if pips > 0 {
            writeln!(file, "{},{pips}", net.raw()).unwrap();
        }
    }
}

fn write_profile(profile: &Profile, out: &Path) {
    let mut file = create(out, "searches.csv");
    writeln!(file, "kind,iteration,net,sink,sources,source_digest,path_digest,path_pips,manhattan,pops,pushes,expanded,stale_pops,source_estimate,reached_cost,reached_penalty,exit,reached_wires,ns,reverse_settled,reverse_known,reverse_ns,group_moves,nearest_source_cost,reverse_promoted,field_settled").unwrap();
    for r in &profile.searches {
        let c = r.counters;
        writeln!(
            file,
            "{:?},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:?},{},{},{},{},{},{},{},{},{}",
            r.kind,
            r.iteration,
            r.net.raw(),
            r.sink.raw(),
            r.sources,
            r.source_digest.map_or(-1, |digest| digest as i128),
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
        .unwrap();
    }
    let mut file = create(out, "ceiling.csv");
    write!(file, "iteration,net,sink,sources,path_pips").unwrap();
    for heuristic in CeilingHeuristic::ALL {
        write!(
            file,
            ",pops_{heuristic:?},cost_{heuristic:?},path_{heuristic:?}"
        )
        .unwrap();
    }
    writeln!(
        file,
        ",exact_settled,admissibility_checks,consistency_checks"
    )
    .unwrap();
    for c in &profile.ceiling {
        write!(
            file,
            "{},{},{},{},{}",
            c.iteration,
            c.net.raw(),
            c.sink.raw(),
            c.sources,
            c.path_pips
        )
        .unwrap();
        for run in &c.runs {
            write!(file, ",{},{},{}", run.pops, run.cost, run.path_digest).unwrap();
        }
        writeln!(
            file,
            ",{},{},{}",
            c.exact_settled, c.admissibility_checks, c.consistency_checks
        )
        .unwrap();
    }
    let mut file = create(out, "cost_diffs.csv");
    writeln!(file, "iteration,tracked_wires,changed,usage_changed,history_changed,present_scale_changed,reached_previous_iteration,changed_and_reached").unwrap();
    for d in &profile.cost_diffs {
        writeln!(
            file,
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
        .unwrap();
    }
    let mut file = create(out, "pass_connections.csv");
    writeln!(
        file,
        "iteration,nets,connections,nets_with_overuse,overused_connections,planned_pips"
    )
    .unwrap();
    for p in &profile.pass_connections {
        writeln!(
            file,
            "{},{},{},{},{},{}",
            p.iteration,
            p.nets,
            p.connections,
            p.nets_with_overuse,
            p.overused_connections,
            p.planned_pips
        )
        .unwrap();
    }
    let mut file = create(out, "overused_connections.csv");
    writeln!(file, "iteration,net,sink").unwrap();
    for c in &profile.overused_connections {
        writeln!(file, "{},{},{}", c.iteration, c.net.raw(), c.sink.raw()).unwrap();
    }
    let mut file = create(out, "spans.csv");
    writeln!(file, "iteration,ns").unwrap();
    for s in &profile.spans {
        writeln!(file, "{},{}", s.iteration, s.elapsed.as_nanos()).unwrap();
    }
    if profile.pass_memory.is_empty() {
        return;
    }
    let mut file = create(out, "pass_memory.csv");
    writeln!(file, "iteration,vm_rss_kb,vm_hwm_kb,malloc_arena,malloc_in_use,malloc_free,malloc_mmap,net_map_capacity").unwrap();
    for m in &profile.pass_memory {
        writeln!(
            file,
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
        .unwrap();
    }
    let mut file = create(out, "sink_footprint.csv");
    writeln!(
        file,
        "iteration,net,sink,settled,boundary,retained_bytes,tiles,max_distance"
    )
    .unwrap();
    for f in &profile.sink_footprints {
        let p = f.footprint;
        writeln!(
            file,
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
        .unwrap();
    }
    let mut file = create(out, "net_overlap.csv");
    writeln!(
        file,
        "iteration,net,sinks,settled_sum,settled_union,sink_map_capacity"
    )
    .unwrap();
    for o in &profile.net_overlaps {
        writeln!(
            file,
            "{},{},{},{},{},{}",
            o.iteration,
            o.net.raw(),
            o.sinks,
            o.settled_sum,
            o.settled_union,
            o.sink_map_capacity
        )
        .unwrap();
    }
}

fn write_nets(ctx: &Context, nets: &[NetId], out: &Path) {
    let mut file = create(out, "nets.csv");
    writeln!(
        file,
        "net,name,users,sinks,const_value,global,driver_type,driver_port,user_ports"
    )
    .unwrap();
    for &net in nets {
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
        writeln!(
            file,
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
        .unwrap();
    }
}

fn write_bboxes(ctx: &Context, nets: &[NetId], margin: i32, out: &Path) {
    let mut file = create(out, "net_bbox.csv");
    writeln!(file, "net,x0,y0,x1,y1").unwrap();
    for &net in nets {
        let bb = compute_bbox(ctx, net, margin);
        writeln!(
            file,
            "{},{},{},{},{}",
            net.raw(),
            bb.x0,
            bb.y0,
            bb.x1,
            bb.y1
        )
        .unwrap();
    }
}

fn write_folded(report: &pprof::Report, out: &Path) {
    let mut file = create(out, "folded.txt");
    for (frames, count) in &report.data {
        let stack: Vec<String> = frames
            .frames
            .iter()
            .flatten()
            .rev()
            .map(|symbol| symbol.name())
            .collect();
        writeln!(file, "{};{} {count}", frames.thread_name, stack.join(";")).unwrap();
    }
}

fn main() {
    eisenjoch::logging::to_stderr();
    let mode = match required("EISENJOCH_PROFILE_MODE").as_str() {
        "timing" => Mode::Timing,
        "stats" => Mode::Stats,
        "graph" => Mode::Graph,
        other => panic!("EISENJOCH_PROFILE_MODE must be timing, stats or graph, got {other}"),
    };
    let out = PathBuf::from(required("EISENJOCH_PROFILE_OUT"));
    std::fs::create_dir_all(&out).expect("create output directory");
    let mut ctx = load_context();
    if mode == Mode::Graph {
        write_graph(&ctx, &out);
        return;
    }

    let cfg = NRouteCfg {
        bb_margin: parsed(
            "EISENJOCH_PROFILE_BB_MARGIN",
            NRouteCfg::default().bb_margin,
        ),
        bb_growth_period: parsed(
            "EISENJOCH_PROFILE_BB_GROWTH_PERIOD",
            NRouteCfg::default().bb_growth_period,
        ),
        max_iterations: parsed(
            "EISENJOCH_PROFILE_MAX_ITERS",
            NRouteCfg::default().max_iterations,
        ),
        verbose: true,
        rip_up: rip_up(),
        ..NRouteCfg::default()
    };
    fixup_lut_pairs(&mut ctx);
    let nets = collect_routable_nets(&ctx);
    eprintln!("routable nets: {}", nets.len());
    write_bboxes(&ctx, &nets, cfg.bb_margin, &out);
    write_nets(&ctx, &nets, &out);

    profile::start(mode == Mode::Stats);
    profile::sample_ceiling(parsed("EISENJOCH_PROFILE_CEILING_RATE", 0));
    profile::rerun_at_nearest_source(parsed("EISENJOCH_PROFILE_NEAREST_RERUN", 0) == 1);
    profile::record_footprints(parsed("EISENJOCH_PROFILE_FOOTPRINT", 0) == 1);
    let sampler = (mode == Mode::Timing).then(|| {
        pprof::ProfilerGuardBuilder::default()
            .frequency(parsed("EISENJOCH_PROFILE_HZ", 499))
            .blocklist(&["libc", "libgcc", "pthread", "vdso"])
            .build()
            .expect("start sampler")
    });
    let start = Instant::now();
    let report = NRoute.route_nets_report(&mut ctx, &cfg, &nets);
    let route_secs = start.elapsed().as_secs_f64();
    let samples = sampler.map(|guard| guard.report().build().expect("sampler report"));
    let profile = profile::take();
    write_profile(&profile, &out);
    if let Some(samples) = &samples {
        write_folded(samples, &out);
    }

    let mut file = create(&out, "iterations.csv");
    match &report {
        Ok(report) => {
            writeln!(
                file,
                "iteration,replanned_nets,rerouted_connections,device_sinks,overused_wires"
            )
            .unwrap();
            for (i, record) in report.iterations.iter().enumerate() {
                writeln!(
                    file,
                    "{i},{},{},{},{}",
                    record.replanned_nets,
                    record.rerouted_connections,
                    record.device_sinks,
                    record.overused_wires
                )
                .unwrap();
            }
        }
        Err(error) => writeln!(file, "error {error}").unwrap(),
    }
    write_net_pips(&ctx, &out);
    let (wires, pips) = bound_wires_and_pips(&ctx);
    println!(
        "ROUTE status={} route_secs={route_secs:.3} iterations={} searches={} digest={:016x} wires={wires} pips={pips}",
        report
            .as_ref()
            .map_or_else(|e| format!("error:{e}"), |_| "converged".into()),
        report.as_ref().map_or(0, |r| r.iterations.len()),
        profile.searches.len(),
        route_digest(&ctx)
    );
}
