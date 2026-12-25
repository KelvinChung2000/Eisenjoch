//! Opt-in measurements of a placement. No placement decision reads them.

use std::path::PathBuf;

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use strum::IntoEnumIterator;

use super::network::PipeNetwork;
use super::positions::{bounding_extent, PinSource, Positions};
use crate::context::Context;
use crate::env;
use crate::netlist::{CellId, NetId};
use crate::placer::routability::{self, InfeasibleNet};

/// An opt-in report, named by the knob that turns it on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumIter, strum::IntoStaticStr)]
pub enum Report {
    /// Spread and occupancy grid of the cells before and after the descent.
    #[strum(serialize = "EISENJOCH_OT_DUMP_DIST")]
    CellDistribution,
    #[strum(serialize = "EISENJOCH_OT_DUMP_SPAN_USAGE")]
    SpanUtilization,
    /// Wirelength before and after legalisation.
    #[strum(serialize = "EISENJOCH_OT_REPORT_HPWL")]
    Wirelength,
    #[strum(serialize = "EISENJOCH_OT_CHECK_ROUTABILITY")]
    Routability,
    #[strum(serialize = "EISENJOCH_OT_REPORT_TOP_NETS")]
    TopNets,
    /// The pipes furthest above capacity.
    #[strum(serialize = "EISENJOCH_OT_HOT_NETS")]
    HotPipes,
    /// Distance labels against HPWL, Manhattan distance and a monotone walk.
    #[strum(serialize = "EISENJOCH_OT_HPWL_CHECK")]
    LabelsVsHpwl,
    #[strum(serialize = "EISENJOCH_OT_BIS_FS_DIAG")]
    BisectionVsFullscan,
    #[strum(serialize = "EISENJOCH_OT_BB_VS_FS_DIAG")]
    BranchBoundVsFullscan,
    #[strum(serialize = "EISENJOCH_OT_BB_PERF")]
    BranchBoundStats,
    #[strum(serialize = "EISENJOCH_OT_SEQ_PERF")]
    SequentialStats,
    /// Prints the cell colouring and exits the process.
    #[strum(serialize = "EISENJOCH_OT_COLOR_DIAG")]
    CellColoring,
    /// Hashes of the descent state, for comparing two runs.
    #[strum(serialize = "EISENJOCH_OT_DETERMINISM")]
    StateHashes,
    #[strum(serialize = "EISENJOCH_DIAG")]
    ResistancePercentiles,
    /// Per-sweep CSV files in `EISENJOCH_OT_DIAG_DIR`.
    #[strum(serialize = "EISENJOCH_OT_DIAG")]
    SweepCsv,
}

#[derive(Debug, Clone)]
pub struct Diagnostics {
    enabled: Vec<Report>,
    /// Random cell pairs per iteration whose swap is priced; 0 turns it off.
    pub(super) swap_probe_pairs: usize,
    pub(super) csv_dir: PathBuf,
    pub(super) bisection_csv: PathBuf,
}

impl Default for Diagnostics {
    fn default() -> Self {
        let temp_dir = std::env::temp_dir();
        Self {
            enabled: Vec::new(),
            swap_probe_pairs: 0,
            csv_dir: temp_dir.join("eisenjoch_ot_diag"),
            bisection_csv: temp_dir.join("eisenjoch_bis_fs_diag.csv"),
        }
    }
}

impl Diagnostics {
    pub(super) fn from_env() -> Self {
        let default = Self::default();
        Self {
            enabled: Report::iter()
                .filter(|&report| env::flag(report.into()))
                .collect(),
            swap_probe_pairs: env::var("EISENJOCH_OT_SWAP_PROBE")
                .unwrap_or(default.swap_probe_pairs),
            csv_dir: env::var("EISENJOCH_OT_DIAG_DIR").unwrap_or(default.csv_dir),
            bisection_csv: env::var("EISENJOCH_OT_BIS_FS_DIAG_PATH")
                .unwrap_or(default.bisection_csv),
        }
    }

    pub(super) fn wants(&self, report: Report) -> bool {
        self.enabled.contains(&report)
    }
}

/// `sum / count`, or 0 for no samples.
pub(super) fn mean(sum: f64, count: usize) -> f64 {
    if count == 0 {
        0.0
    } else {
        sum / count as f64
    }
}

pub(super) fn mebibytes(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

pub(super) fn cell_distribution(stage: &str, positions: &Positions, network: &PipeNetwork) {
    const BINS: usize = 8;
    let cells = || positions.x.iter().copied().zip(positions.y.iter().copied());
    let n = positions.len();
    let mean_x = mean(positions.x.iter().sum(), n);
    let mean_y = mean(positions.y.iter().sum(), n);
    let std_x = mean(cells().map(|(x, _)| (x - mean_x).powi(2)).sum(), n).sqrt();
    let std_y = mean(cells().map(|(_, y)| (y - mean_y).powi(2)).sum(), n).sqrt();
    let (width, height) = bounding_extent(cells());
    let near_centroid = cells()
        .filter(|(x, y)| (x - mean_x).abs() <= 1.0 && (y - mean_y).abs() <= 1.0)
        .count();
    log::info!(
        "[dist {stage}] n={n} centroid=({mean_x:.1},{mean_y:.1}) std=({std_x:.2},{std_y:.2}) \
         bbox={width:.0}x{height:.0} piled<=1tile={:.1}%",
        100.0 * mean(near_centroid as f64, n),
    );

    let bin = |v: f64, size: i32| ((v * BINS as f64 / f64::from(size)) as usize).min(BINS - 1);
    let mut occupancy = [[0u32; BINS]; BINS];
    for (x, y) in cells() {
        occupancy[bin(y, network.height)][bin(x, network.width)] += 1;
    }
    log::info!("[dist {stage}] {BINS}x{BINS} occupancy (row top->bottom):");
    for row in occupancy.iter().rev() {
        let line: Vec<String> = row.iter().map(|count| format!("{count:>6}")).collect();
        log::info!("  {}", line.join(" "));
    }
}

/// HPWL from continuous cell positions; mirrors `metrics::wirelength::total_hpwl`.
pub(super) fn continuous_hpwl(
    ctx: &Context,
    cell_to_idx: &FxHashMap<CellId, usize>,
    positions: &Positions,
) -> f64 {
    let net_ids: Vec<NetId> = ctx.design.iter_alive_nets().map(|(id, _)| id).collect();
    net_ids
        .par_iter()
        .map(|&net_id| {
            let net = ctx.design.net(net_id);
            let Some(driver) = net.driver() else {
                return 0.0;
            };
            let users = net.users().iter().filter(|user| user.is_valid());
            let (width, height) = bounding_extent(
                std::iter::once(driver.cell)
                    .chain(users.map(|user| user.cell))
                    .filter_map(|cell_id| PinSource::find(ctx, cell_id, cell_to_idx))
                    .map(|source| source.position(positions)),
            );
            width + height
        })
        .sum()
}

pub(super) fn routability(ctx: &Context) {
    for (scope, report) in [
        ("global", routability::check_routability_global(ctx)),
        ("per-pair", routability::check_routability(ctx)),
    ] {
        log::info!(
            "Routability ({scope}): {} nets ({} skipped), {} pairs in {:.1}ms, {} infeasible, {} inconclusive",
            report.n_checked,
            report.n_skipped,
            report.n_pairs,
            report.elapsed_ms,
            report.infeasible.len(),
            report.n_inconclusive,
        );
        for InfeasibleNet {
            net_id,
            driver_wire,
            unreached,
        } in report.infeasible.iter().take(15)
        {
            log::info!(
                "  {scope}-infeasible: net='{}' driver={driver_wire:?} unreached={}",
                ctx.name_of(ctx.design.net(*net_id).name),
                unreached.len(),
            );
        }
    }
}
