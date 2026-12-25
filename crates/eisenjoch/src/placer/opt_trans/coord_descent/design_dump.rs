//! One-off description of the design and the device, written with the per-sweep
//! CSV files.

use std::collections::BTreeMap;

use super::net_info::{CellNets, NetInfo};
use super::recorder::write_lines;
use super::DescentInputs;
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::network::PipeNetwork;
use crate::placer::opt_trans::report::mean;

/// A locked cell on its BEL.
struct FixedCell {
    x: i32,
    y: i32,
    csv_row: String,
}

pub(super) fn dump_design(
    ctx: &Context,
    network: &PipeNetwork,
    cfg: &OptTransPlacerCfg,
    inputs: &DescentInputs<'_>,
    net_infos: &[NetInfo],
    cell_nets: &CellNets,
) {
    let out_dir = &cfg.diagnostics.csv_dir;
    write_lines(
        &out_dir.join("cell_metadata.csv"),
        cell_metadata(ctx, inputs.idx_to_cell, net_infos, cell_nets),
    );
    let fixed = fixed_cells(ctx);
    let mut summary = vec![
        "=== Design summary ===".to_owned(),
        format!(
            "network: nodes={} pipes={} width={} height={}",
            network.num_nodes(),
            network.pipes.len(),
            network.width,
            network.height,
        ),
    ];
    summary.extend(cell_counts(ctx, inputs));
    summary.extend(fixed_cell_spread(&fixed, network.width, network.height));
    summary.extend(net_summary(ctx));
    write_lines(&out_dir.join("design_summary.txt"), summary);

    let header = "name,bucket,tile_x,tile_y,fanout".to_owned();
    write_lines(
        &out_dir.join("fixed_cells.csv"),
        std::iter::once(header).chain(fixed.into_iter().map(|cell| cell.csv_row)),
    );
}

fn bucket_name(ctx: &Context, cell_type: IdString) -> &str {
    ctx.name_of(ctx.resolve_bucket(cell_type))
}

fn cell_metadata(
    ctx: &Context,
    idx_to_cell: &[CellId],
    net_infos: &[NetInfo],
    cell_nets: &CellNets,
) -> Vec<String> {
    let header = "cell_idx,cell_name,bucket,num_nets,max_net_fanout,total_fanout,has_fixed_net";
    let mut lines = vec![header.to_owned()];
    for (idx, (&cell_id, nets)) in idx_to_cell.iter().zip(cell_nets).enumerate() {
        let cell = ctx.design.cell(cell_id);
        let infos = || nets.iter().map(|&(net, _)| &net_infos[net]);
        let fanouts = || infos().map(|info| info.sinks().len());
        lines.push(format!(
            "{idx},{},{},{},{},{},{}",
            ctx.name_of(cell.name),
            bucket_name(ctx, cell.cell_type),
            nets.len(),
            fanouts().max().unwrap_or(0),
            fanouts().sum::<usize>(),
            i32::from(infos().any(|info| info.has_fixed_pin)),
        ));
    }
    lines
}

fn cell_counts(ctx: &Context, inputs: &DescentInputs<'_>) -> Vec<String> {
    #[derive(Default)]
    struct Counts {
        total: usize,
        with_bel: usize,
        locked: usize,
    }
    let mut all = Counts::default();
    let mut by_bucket: BTreeMap<&str, Counts> = BTreeMap::new();
    for (_, cell) in ctx.design.iter_alive_cells() {
        let bucket = by_bucket
            .entry(bucket_name(ctx, cell.cell_type))
            .or_default();
        for counts in [&mut all, bucket] {
            counts.total += 1;
            counts.with_bel += usize::from(cell.bel.is_some());
            counts.locked += usize::from(cell.bel_strength.is_locked());
        }
    }
    let mut movable_by_bucket: BTreeMap<&str, usize> = BTreeMap::new();
    for &bucket in inputs.cell_buckets {
        *movable_by_bucket.entry(ctx.name_of(bucket)).or_default() += 1;
    }

    let mut lines = vec![
        String::new(),
        "=== Design cell counts ===".to_owned(),
        format!("total alive cells: {}", all.total),
        format!("cells with BEL assigned: {}", all.with_bel),
        format!("cells with LOCKED bel: {}", all.locked),
        format!(
            "{:<12} {:>6} {:>6} {:>6}",
            "bucket", "total", "w_bel", "locked"
        ),
    ];
    lines.extend(by_bucket.iter().map(|(bucket, counts)| {
        format!(
            "{bucket:<12} {:>6} {:>6} {:>6}",
            counts.total, counts.with_bel, counts.locked
        )
    }));
    lines.extend([
        String::new(),
        "=== Movable cells (placer sees these) ===".to_owned(),
        format!("n_movable: {}", inputs.idx_to_cell.len()),
    ]);
    let movable_counts = movable_by_bucket.iter();
    lines.extend(movable_counts.map(|(bucket, movable)| format!("{bucket:<12} {movable:>6}")));
    lines.push(String::new());
    lines.push("=== Chipdb BEL capacity (from TypeAwarePlacement) ===".to_owned());
    for (&bucket, tiles) in &inputs.type_aware.tile_capacity {
        let bucket = ctx.name_of(bucket);
        let bels: u32 = tiles.values().sum();
        let movable = movable_by_bucket.get(bucket).copied().unwrap_or(0);
        lines.push(format!(
            "{bucket:<12} tiles={:>5}  total_bels={bels:>8}  movable_need={movable:>5}  ratio={:.6}",
            tiles.len(),
            movable as f64 / f64::from(bels.max(1)),
        ));
    }
    lines
}

fn fixed_cells(ctx: &Context) -> Vec<FixedCell> {
    let locked = ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| cell.bel_strength.is_locked());
    locked
        .filter_map(|(_, cell)| {
            let loc = ctx.bel(cell.bel?).loc();
            let nets = cell.ports().values().filter_map(|port| port.net());
            let max_fanout = nets
                .map(|net_id| ctx.design.net(net_id).num_users())
                .max()
                .unwrap_or(0);
            Some(FixedCell {
                x: loc.x,
                y: loc.y,
                csv_row: format!(
                    "{},{},{},{},{max_fanout}",
                    ctx.name_of(cell.name),
                    bucket_name(ctx, cell.cell_type),
                    loc.x,
                    loc.y,
                ),
            })
        })
        .collect()
}

fn fixed_cell_spread(cells: &[FixedCell], width: i32, height: i32) -> Vec<String> {
    const EDGE_BAND_FRAC: f64 = 0.05;
    let range = |axis: fn(&FixedCell) -> i32| {
        let min = cells.iter().map(axis).min()?;
        Some((min, cells.iter().map(axis).max()?))
    };
    let (Some((min_x, max_x)), Some((min_y, max_y))) = (range(|c| c.x), range(|c| c.y)) else {
        return Vec::new();
    };
    let count = |holds: &dyn Fn(&FixedCell) -> bool| cells.iter().filter(|c| holds(c)).count();
    let in_quadrant = |west: bool, south: bool| {
        count(&|c| (c.x < width / 2) == west && (c.y < height / 2) == south)
    };
    let edge_x = (f64::from(width) * EDGE_BAND_FRAC).round() as i32;
    let edge_y = (f64::from(height) * EDGE_BAND_FRAC).round() as i32;
    let near_edge = count(&|c| {
        c.x <= edge_x || c.x >= width - edge_x || c.y <= edge_y || c.y >= height - edge_y
    });
    vec![
        String::new(),
        "=== Fixed/locked cell positions (IOs and locked cells) ===".to_owned(),
        format!("n_fixed: {}", cells.len()),
        format!(
            "BB: x=[{min_x},{max_x}] w={}  y=[{min_y},{max_y}] h={}",
            max_x - min_x,
            max_y - min_y
        ),
        format!(
            "chip frac: w={:.2}%  h={:.2}%",
            100.0 * f64::from(max_x - min_x) / f64::from(width),
            100.0 * f64::from(max_y - min_y) / f64::from(height),
        ),
        format!(
            "quadrant counts (chip-center split): SW={} SE={} NW={} NE={}",
            in_quadrant(true, true),
            in_quadrant(false, true),
            in_quadrant(true, false),
            in_quadrant(false, false),
        ),
        format!("near chip edge (<5%): {near_edge}/{}", cells.len()),
    ]
}

fn net_summary(ctx: &Context) -> Vec<String> {
    let is_locked = |cell_id: CellId| ctx.design.cell(cell_id).bel_strength.is_locked();
    let mut nets = 0usize;
    let mut nets_with_fixed = 0usize;
    let mut by_fanout: BTreeMap<usize, usize> = BTreeMap::new();
    for (_, net) in ctx.design.iter_alive_nets() {
        nets += 1;
        let upper_bound = [0, 1, 2, 5, 20, 50, 200]
            .into_iter()
            .find(|&bound| net.num_users() <= bound)
            .unwrap_or(10_000);
        *by_fanout.entry(upper_bound).or_default() += 1;
        let has_fixed = net.driver().is_some_and(|driver| is_locked(driver.cell))
            || net.users().iter().any(|user| is_locked(user.cell));
        nets_with_fixed += usize::from(has_fixed);
    }
    let mut lines = vec![
        String::new(),
        "=== Net summary ===".to_owned(),
        format!("total alive nets: {nets}"),
        format!(
            "nets with fixed pin: {nets_with_fixed} ({:.1}%)",
            100.0 * mean(nets_with_fixed as f64, nets)
        ),
        "fanout histogram (upper bucket bound):".to_owned(),
    ];
    lines.extend(
        by_fanout
            .iter()
            .map(|(bound, count)| format!("  <={bound:<5}  {count:>5}")),
    );
    lines
}
