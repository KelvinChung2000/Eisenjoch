//! Log reports on pipe capacity and utilisation.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;

use super::super::resistance::borrow_slack;
use super::PipeNetwork;
use crate::chipdb::ChipDb;

const THIN_PIPE_MAX_CAP: f64 = 2.0;
const THIN_PIPE_REPORT_TOP: usize = 20;

struct SpanCapacity {
    count: usize,
    sum: f64,
    min: f64,
    max: f64,
}

/// The `q` quantile by nearest rank of a sorted, non-empty slice.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    sorted[((sorted.len() as f64 - 1.0) * q).round() as usize]
}

impl PipeNetwork {
    pub(super) fn report_capacity_by_span(&self) {
        let mut by_span: BTreeMap<i32, SpanCapacity> = BTreeMap::new();
        for pipe in &self.pipes {
            let entry = by_span.entry(pipe.span()).or_insert(SpanCapacity {
                count: 0,
                sum: 0.0,
                min: f64::INFINITY,
                max: 0.0,
            });
            entry.count += 1;
            entry.sum += pipe.capacity;
            entry.min = entry.min.min(pipe.capacity);
            entry.max = entry.max.max(pipe.capacity);
        }
        log::info!("  Pipe capacity by span:");
        for (
            span,
            SpanCapacity {
                count,
                sum,
                min,
                max,
            },
        ) in by_span
        {
            log::info!(
                "    span={span:3}: {count} pipes, cap min={min:.0} avg={:.1} max={max:.0}",
                sum / count as f64,
            );
        }
    }

    pub(super) fn report_thin_span1_pipes(&self, chipdb: &ChipDb) {
        let tile_type_name = |node: u32| {
            let (x, y) = self.node_xy(node as usize);
            chipdb.tile_type_name(chipdb.tile_by_xy(x, y))
        };
        let mut n_thin = 0usize;
        let mut by_type_pair: FxHashMap<[&str; 2], usize> = FxHashMap::default();
        for pipe in &self.pipes {
            if pipe.span() == 1 && pipe.capacity <= THIN_PIPE_MAX_CAP {
                n_thin += 1;
                let mut pair = [tile_type_name(pipe.from), tile_type_name(pipe.to)];
                pair.sort_unstable();
                *by_type_pair.entry(pair).or_insert(0) += 1;
            }
        }
        let mut ranked: Vec<_> = by_type_pair.into_iter().collect();
        ranked.sort_by_key(|&(pair, count)| (std::cmp::Reverse(count), pair));
        log::info!("  Thin span-1 pipes (cap<=2): {n_thin} total, by tile-type pair (top 20):");
        for ([a, b], count) in ranked.iter().take(THIN_PIPE_REPORT_TOP) {
            log::info!("    {a} <-> {b}: {count}");
        }
    }

    /// Per-span utilization percentiles against `capacity * borrow_slack(span)`,
    /// as the BPR model measures it.
    pub(in super::super) fn report_span_utilization(&self) {
        let mut by_span: BTreeMap<i32, Vec<(f64, f64)>> = BTreeMap::new();
        for pipe in self.pipes.iter().filter(|pipe| pipe.capacity > 0.0) {
            by_span
                .entry(pipe.span())
                .or_default()
                .push((pipe.net_count.max(0.0), pipe.capacity));
        }
        log::info!("Pipe span utilization (post-DCD):");
        log::info!(
            "  span  pipes  cap_sum  use_sum  raw_avg   raw_p99  raw_max   eff_p99  eff_max  pct_over_eff_1"
        );
        for (span, usage_and_capacity) in by_span {
            let n = usage_and_capacity.len();
            let use_sum: f64 = usage_and_capacity.iter().map(|(usage, _)| usage).sum();
            let cap_sum: f64 = usage_and_capacity.iter().map(|(_, cap)| cap).sum();
            let ratios = |slack: f64| {
                let mut ratios: Vec<f64> = usage_and_capacity
                    .iter()
                    .map(|(usage, cap)| usage / (cap * slack))
                    .collect();
                ratios.sort_by(f64::total_cmp);
                ratios
            };
            let raw = ratios(1.0);
            let eff = ratios(borrow_slack(span));
            let n_over = eff.iter().filter(|&&ratio| ratio > 1.0).count();
            log::info!(
                "  {span:>3}   {n:>5}  {cap_sum:>7.0}  {use_sum:>7.0}  {:>6.3}   {:>6.3}   {:>6.3}   {:>6.3}   {:>6.3}   {:>5.1}%",
                use_sum / cap_sum,
                quantile(&raw, 0.99),
                quantile(&raw, 1.0),
                quantile(&eff, 0.99),
                quantile(&eff, 1.0),
                100.0 * n_over as f64 / n as f64,
            );
        }
    }
}
