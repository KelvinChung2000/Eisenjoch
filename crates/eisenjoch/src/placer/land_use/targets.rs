//! Where the global placement wants each cell, before the legaliser moves it.

use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;

use super::algorithm::Assignment;
use super::config::LandUseCfg;
use super::control_sets::SliceGroups;
use super::failed;
use super::timing::Timing;

fn row_of(ctx: &Context, cell_row: &FxHashMap<CellId, u32>, c: CellId) -> Option<u32> {
    let cell = ctx.design.cell(c);
    cell_row
        .get(&c)
        .or_else(|| cell.cluster.and_then(|r| cell_row.get(&r)))
        .copied()
}

/// A row's target at the cell's height in its cluster, or a bound cell's tile.
fn cell_xy(
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    (x, y): (&[f64], &[f64]),
    c: CellId,
) -> Option<(f64, f64)> {
    match row_of(ctx, cell_row, c) {
        Some(i) => {
            let above = f64::from(ctx.cluster_offset(c).y);
            Some((x[i as usize], y[i as usize] + above))
        }
        None => ctx
            .cell_loc(c)
            .map(|loc| (f64::from(loc.x), f64::from(loc.y))),
    }
}

/// Centroid of each row's most likely zone.
pub(super) fn argmax_targets(asg: &Assignment) -> (Vec<f64>, Vec<f64>) {
    (0..asg.support.rows())
        .map(|i| asg.centroid(asg.best_entry(i)))
        .unzip()
}

/// Times the design again with every row at its most likely zone.
pub(super) fn retime(
    timing: &mut Timing,
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    asg: &Assignment,
) -> Result<(), PlacerError> {
    let (x, y) = argmax_targets(asg);
    timing.refresh(
        |a, b| row_of(ctx, cell_row, a) == row_of(ctx, cell_row, b),
        |c| {
            cell_xy(ctx, cell_row, (&x, &y), c).ok_or_else(|| {
                failed(format!(
                    "land_use timing: cell {} is neither movable nor bound",
                    ctx.name_of(ctx.design.cell(c).name)
                ))
            })
        },
    )
}

/// Centroids of the zones that keep every original row within the BEL and slice capacities.
pub(super) fn rounded_targets(
    groups: &SliceGroups,
    asg: &Assignment,
    cfg: &LandUseCfg,
) -> Result<(Vec<f64>, Vec<f64>), PlacerError> {
    let zones = groups.round(asg, (cfg.cost_x, cfg.cost_y))?;
    Ok(zones.into_iter().map(|z| asg.level.centre(z)).unzip())
}

/// HPWL (dx + dy) of the targets before legalisation.
pub(super) fn target_hpwl(
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    x: &[f64],
    y: &[f64],
) -> f64 {
    let at = |c: CellId| cell_xy(ctx, cell_row, (x, y), c);
    ctx.design
        .iter_alive_nets()
        .filter_map(|(_, net)| {
            let driver = net.driver()?;
            let points: Vec<(f64, f64)> = std::iter::once(driver.cell)
                .chain(
                    net.users()
                        .iter()
                        .filter(|u| u.is_connected())
                        .map(|u| u.cell),
                )
                .filter_map(at)
                .collect();
            (points.len() > 1).then(|| {
                let span = |f: fn(&(f64, f64)) -> f64| {
                    points.iter().map(f).fold(f64::NEG_INFINITY, f64::max)
                        - points.iter().map(f).fold(f64::INFINITY, f64::min)
                };
                span(|p| p.0) + span(|p| p.1)
            })
        })
        .sum()
}
