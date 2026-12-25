//! Per-sweep CSV files, written when `EISENJOCH_OT_DIAG` is on.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use super::net_info::NetInfo;
use super::Objective;
use crate::placer::opt_trans::network::{PipeNetwork, Tile};
use crate::placer::opt_trans::positions::{bounding_extent, Positions};
use crate::placer::opt_trans::report::mean;

/// Sweeps a cell's position is remembered for, to detect oscillation.
const HISTORY_SWEEPS: usize = 3;
const TOP_NETS: usize = 20;
const TOP_PIPES: usize = 50;

/// How flat the cost surface of one cell is around its minimum.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PlateauStat {
    cost_min: f64,
    cost_max: f64,
    within_1pct: usize,
    within_5pct: usize,
    tied_at_min: usize,
    scanned: usize,
}

impl PlateauStat {
    /// `costs` holds the finite costs of the scanned tiles.
    pub(super) fn of_costs(costs: &[f64]) -> Self {
        let Some(cost_min) = costs.iter().copied().reduce(f64::min) else {
            return Self::default();
        };
        let within = |band: f64| costs.iter().filter(|&&c| c - cost_min <= band).count();
        let magnitude = cost_min.abs();
        Self {
            cost_min,
            cost_max: costs.iter().copied().fold(cost_min, f64::max),
            within_1pct: within(magnitude * 0.01),
            within_5pct: within(magnitude * 0.05),
            tied_at_min: within(1e-9_f64.max(magnitude * 1e-9)),
            scanned: costs.len(),
        }
    }

    pub(super) fn scanned(&self) -> usize {
        self.scanned
    }

    fn is_mostly_flat(&self) -> bool {
        self.scanned > 0 && self.within_5pct * 2 > self.scanned
    }
}

/// The outcome of one sweep, as the summary CSV reports it.
pub(super) struct SweepSummary<'a> {
    pub(super) objective: Objective,
    pub(super) previous: Option<Objective>,
    pub(super) moved: usize,
    pub(super) positions: &'a Positions,
    pub(super) net_infos: &'a [NetInfo],
    pub(super) network: &'a PipeNetwork,
}

pub(super) struct SweepRecorder {
    out_dir: PathBuf,
    summary: BufWriter<File>,
    sweep: usize,
    plateau: Vec<PlateauStat>,
    /// Chebyshev distance of each move of the current sweep.
    move_distances: Vec<u32>,
    /// Tiles per cell, newest first.
    history: Vec<VecDeque<Tile>>,
    previous_hpwl: Option<Vec<f64>>,
    friction_only_accepts: usize,
    rejects: usize,
}

/// Panics on failure, since a run asked for these files.
pub(super) fn write_lines(path: &Path, lines: impl IntoIterator<Item = String>) {
    let mut text = String::new();
    for line in lines {
        text.push_str(&line);
        text.push('\n');
    }
    fs::write(path, text).unwrap_or_else(|e| {
        panic!(
            "cannot write {}: {e}. Point the diagnostics at a writable directory.",
            path.display()
        )
    });
}

fn with_header(
    header: &str,
    rows: impl IntoIterator<Item = String>,
) -> impl Iterator<Item = String> {
    std::iter::once(header.to_owned()).chain(rows)
}

impl SweepRecorder {
    pub(super) fn create(out_dir: &Path, n_cells: usize) -> Self {
        log::info!(
            "DCD diag: instrumentation ON, output dir {}",
            out_dir.display()
        );
        let summary = fs::create_dir_all(out_dir)
            .and_then(|()| File::create(out_dir.join("sweep_summary.csv")))
            .and_then(|file| {
                let mut summary = BufWriter::new(file);
                writeln!(
                    summary,
                    "sweep,n_cells,n_nets,line,friction,max_overflow,n_overflow,overflow_excess,\
                     moves_committed,accept,accept_reason,d_friction,\
                     plateau_mean_n_within_1pct,plateau_mean_n_within_5pct,plateau_mean_tied,\
                     plateau_cells_with_ties,plateau_cells_flat,\
                     move_mag_mean,move_mag_p50,move_mag_p90,move_mag_max,oscillating_cells,\
                     movable_bb_w,movable_bb_h,movable_bb_area,movable_bb_fill,\
                     all_pin_bb_w,all_pin_bb_h"
                )?;
                Ok(summary)
            })
            .unwrap_or_else(|e| {
                panic!(
                    "cannot create diagnostics in {}: {e}. \
                     Set EISENJOCH_OT_DIAG_DIR to a writable directory.",
                    out_dir.display()
                )
            });
        Self {
            out_dir: out_dir.to_owned(),
            summary,
            sweep: 0,
            plateau: Vec::new(),
            move_distances: Vec::new(),
            history: vec![VecDeque::with_capacity(HISTORY_SWEEPS); n_cells],
            previous_hpwl: None,
            friction_only_accepts: 0,
            rejects: 0,
        }
    }

    pub(super) fn begin_sweep(&mut self, sweep: usize) {
        self.sweep = sweep;
        self.plateau.clear();
        self.move_distances.clear();
    }

    /// One entry per cell.
    pub(super) fn record_plateaus(&mut self, plateau: Vec<PlateauStat>) {
        self.plateau = plateau;
    }

    pub(super) fn record_move(&mut self, from: Tile, to: Tile) {
        let distance = (to.0 - from.0).abs().max((to.1 - from.1).abs());
        self.move_distances.push(distance as u32);
    }

    pub(super) fn record_positions(&mut self, positions: &Positions) {
        for (cell, history) in self.history.iter_mut().enumerate() {
            history.truncate(HISTORY_SWEEPS - 1);
            history.push_front(positions.tile(cell));
        }
    }

    /// Cells that returned to a tile they had left within the history.
    fn oscillating_cells(&self) -> usize {
        self.history
            .iter()
            .filter(|tiles| tiles.iter().skip(2).any(|tile| tiles.front() == Some(tile)))
            .count()
    }

    pub(super) fn end_sweep(&mut self, summary: &SweepSummary<'_>) {
        self.move_distances.sort_unstable();
        let hpwl: Vec<f64> = summary
            .net_infos
            .iter()
            .map(|info| info.hpwl(summary.network))
            .collect();
        self.append_summary_row(summary);
        self.write_plateaus();
        self.write_move_histogram();
        self.write_top_nets(summary.net_infos, &hpwl);
        self.previous_hpwl = Some(hpwl);
    }

    fn append_summary_row(&mut self, summary: &SweepSummary<'_>) {
        let SweepSummary {
            objective,
            previous,
            moved,
            positions,
            net_infos,
            network,
        } = *summary;
        let accepted = previous.is_none_or(|prev| objective.line < prev.line);
        let friction_change = previous.map_or(0.0, |prev| objective.friction - prev.friction);
        let reason = if !accepted {
            self.rejects += 1;
            "reject"
        } else if friction_change < 0.0 {
            self.friction_only_accepts += 1;
            "friction"
        } else {
            "no_improve"
        };

        let scanned: Vec<&PlateauStat> = self.plateau.iter().filter(|s| s.scanned > 0).collect();
        let plateau_mean = |count: fn(&PlateauStat) -> usize| {
            mean(scanned.iter().map(|s| count(s) as f64).sum(), scanned.len())
        };
        let moves = &self.move_distances;
        let move_quantile = |q: f64| {
            let last = moves.len().saturating_sub(1);
            moves
                .get((last as f64 * q).round() as usize)
                .copied()
                .unwrap_or(0)
        };
        let n_cells = positions.len();
        let (movable_w, movable_h) =
            bounding_extent(positions.x.iter().copied().zip(positions.y.iter().copied()));
        let (movable_w, movable_h) = (movable_w.round(), movable_h.round());
        let movable_area = movable_w * movable_h;
        let (pins_w, pins_h) = bounding_extent(net_infos.iter().flat_map(|info| {
            info.pins.iter().map(|pin| {
                let (x, y) = network.node_xy(pin.node);
                (f64::from(x), f64::from(y))
            })
        }));

        writeln!(
            self.summary,
            "{},{n_cells},{},{:.1},{:.1},{:.2},{},{:.2},{moved},{},{reason},{friction_change:.1},\
             {:.1},{:.1},{:.2},{},{},\
             {:.2},{},{},{},{},\
             {movable_w},{movable_h},{movable_area},{:.3},{pins_w},{pins_h}",
            self.sweep,
            net_infos.len(),
            objective.line,
            objective.friction,
            objective.max_overflow,
            objective.n_overflow,
            objective.overflow_excess,
            i32::from(accepted),
            plateau_mean(|s| s.within_1pct),
            plateau_mean(|s| s.within_5pct),
            plateau_mean(|s| s.tied_at_min),
            scanned.iter().filter(|s| s.tied_at_min > 1).count(),
            scanned.iter().filter(|s| s.is_mostly_flat()).count(),
            mean(moves.iter().map(|&d| f64::from(d)).sum(), moves.len()),
            move_quantile(0.50),
            move_quantile(0.90),
            move_quantile(1.0),
            self.oscillating_cells(),
            if movable_area > 0.0 {
                n_cells as f64 / movable_area
            } else {
                0.0
            },
        )
        .and_then(|()| self.summary.flush())
        .expect("append to the open sweep summary");
    }

    fn sweep_file(&self, stem: &str) -> PathBuf {
        self.out_dir
            .join(format!("{stem}_sweep_{:02}.csv", self.sweep))
    }

    fn write_plateaus(&self) {
        let mut rows = self
            .plateau
            .iter()
            .enumerate()
            .filter(|(_, stat)| stat.scanned > 0)
            .map(|(cell, stat)| {
                format!(
                    "{cell},{:.3},{:.3},{:.3},{},{},{},{}",
                    stat.cost_min,
                    stat.cost_min,
                    stat.cost_max,
                    stat.within_1pct,
                    stat.within_5pct,
                    stat.tied_at_min,
                    stat.scanned
                )
            })
            .peekable();
        if rows.peek().is_some() {
            let header = "cell_idx,best_cost,cost_min,cost_max,n_within_1pct,n_within_5pct,n_tied_at_min,n_scanned";
            write_lines(&self.sweep_file("plateau"), with_header(header, rows));
        }
    }

    fn write_move_histogram(&self) {
        if self.move_distances.is_empty() {
            return;
        }
        let rows = self
            .move_distances
            .chunk_by(|a, b| a == b)
            .map(|equal| format!("{},{}", equal[0], equal.len()));
        write_lines(
            &self.sweep_file("move_hist"),
            with_header("cheb_distance,count", rows),
        );
    }

    fn write_top_nets(&self, net_infos: &[NetInfo], hpwl: &[f64]) {
        if hpwl.is_empty() {
            return;
        }
        let change = |net: usize| {
            self.previous_hpwl
                .as_ref()
                .map_or(0.0, |previous| hpwl[net] - previous[net])
        };
        let ranked =
            |kind: &'static str, key: &dyn Fn(usize) -> f64, delta: &dyn Fn(usize) -> f64| {
                let mut nets: Vec<usize> = (0..hpwl.len()).collect();
                nets.sort_by(|&a, &b| key(b).total_cmp(&key(a)));
                nets.truncate(TOP_NETS);
                let rows = nets.into_iter().enumerate().map(|(rank, net)| {
                    let info = &net_infos[net];
                    format!(
                        "{kind},{rank},{net},{},{},{:.2},{:.2}",
                        info.name,
                        info.sinks().len(),
                        hpwl[net],
                        delta(net)
                    )
                });
                rows.collect::<Vec<_>>()
            };
        let mut rows = ranked("hpwl", &|net| hpwl[net], &change);
        if self.previous_hpwl.is_some() {
            let churn = |net| change(net).abs();
            rows.extend(ranked("churn", &churn, &churn));
        }
        write_lines(
            &self.sweep_file("net_top"),
            with_header("rank_kind,rank,net_idx,name,fanout,hpwl,delta_hpwl", rows),
        );
    }

    pub(super) fn finish(&self, network: &PipeNetwork) {
        let pipes = &network.pipes;
        let usage_rows = [
            ("0", 0.0..=0.0),
            ("0.5+", 0.5..=f64::INFINITY),
            ("1+", 1.0..=f64::INFINITY),
            ("2+", 2.0..=f64::INFINITY),
            ("5+", 5.0..=f64::INFINITY),
            ("10+", 10.0..=f64::INFINITY),
        ]
        .map(|(label, usage)| {
            let count = pipes
                .iter()
                .filter(|p| usage.contains(&p.net_count))
                .count();
            format!("{label},{count},{}", pipes.len())
        });
        write_lines(
            &self.out_dir.join("pipe_usage_hist.csv"),
            with_header("bucket,count,total_pipes", usage_rows),
        );

        let mut busiest_first: Vec<usize> = (0..pipes.len()).collect();
        busiest_first.sort_unstable_by(|&a, &b| pipes[b].net_count.total_cmp(&pipes[a].net_count));
        let top_rows = busiest_first
            .iter()
            .take(TOP_PIPES)
            .enumerate()
            .map(|(rank, &i)| {
                let pipe = &pipes[i];
                format!(
                    "{rank},{i},{},{},{:.3},{:.1},{:.3},{:.3}",
                    pipe.from,
                    pipe.to,
                    pipe.net_count,
                    pipe.capacity,
                    pipe.base_resistance,
                    1.0 / network.pipe_costs[i],
                )
            });
        write_lines(
            &self.out_dir.join("pipe_top.csv"),
            with_header(
                "rank,pipe_idx,from,to,net_count,capacity,base_resistance,eff_conductance",
                top_rows,
            ),
        );

        let ascending_usage = busiest_first.iter().rev().map(|&i| pipes[i].net_count);
        write_lines(
            &self.out_dir.join("acceptance_summary.txt"),
            [
                format!("accept_friction_only={}", self.friction_only_accepts),
                format!("reject={}", self.rejects),
                format!("pipe_gini={:.4}", gini(ascending_usage)),
            ],
        );
    }
}

/// Gini coefficient of non-negative values in ascending order.
fn gini(ascending: impl ExactSizeIterator<Item = f64>) -> f64 {
    let n = ascending.len() as f64;
    let (mut sum, mut weighted) = (0.0f64, 0.0f64);
    for (rank, value) in ascending.enumerate() {
        sum += value;
        weighted += (rank + 1) as f64 * value;
    }
    if sum > 0.0 {
        (2.0 * weighted) / (n * sum) - (n + 1.0) / n
    } else {
        0.0
    }
}
