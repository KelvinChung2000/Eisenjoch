//! Search effort of a solve pass, summed over its nets.

use crate::placer::opt_trans::path_solver::{DialLogitResult, PathStats};
use crate::placer::opt_trans::report::mean;

/// Net count and settled nodes of the nets in one histogram bucket.
#[derive(Clone, Copy, Default)]
struct Bucket {
    nets: usize,
    settled: usize,
}

const N_BUCKETS: usize = 6;

/// Label and largest value of each settle-count bucket.
const SETTLE_BUCKETS: [(&str, usize); N_BUCKETS] = [
    ("<100", 99),
    ("<1k", 999),
    ("<5k", 4_999),
    ("<20k", 19_999),
    ("<60k", 59_999),
    (">=60k", usize::MAX),
];
/// Label and largest value of each fanout bucket.
const FANOUT_BUCKETS: [(&str, usize); N_BUCKETS] = [
    ("fan1", 1),
    ("fan2-4", 4),
    ("fan5-16", 16),
    ("fan17-64", 64),
    ("fan65-256", 256),
    ("fan>256", usize::MAX),
];

fn bucket_of(value: usize, buckets: &[(&str, usize); N_BUCKETS]) -> usize {
    buckets.partition_point(|&(_, largest)| largest < value)
}

#[derive(Clone, Default)]
pub(super) struct SolveStats {
    pub(super) paths: PathStats,
    /// Searches whose usage and labels were kept; a retried net counts once.
    nets: usize,
    /// Nets whose sink-bounded cap armed; the rest pay the full corridor cost.
    cap_armed: usize,
    settled: usize,
    settled_max: usize,
    above_sink: usize,
    load_nonzero: usize,
    load_material: usize,
    by_settled: [Bucket; N_BUCKETS],
    by_fanout: [Bucket; N_BUCKETS],
}

impl SolveStats {
    pub(super) fn record_search(&mut self, result: &DialLogitResult) {
        self.paths.total_solves += 1;
        self.paths.total_heap_pops += result.heap_pops;
        self.paths.max_heap_pops = self.paths.max_heap_pops.max(result.heap_pops);
    }

    pub(super) fn record_net(&mut self, fanout: usize, settled: usize, result: &DialLogitResult) {
        self.paths.failures += usize::from(result.missing_demand > 0.0);
        self.nets += 1;
        self.cap_armed += usize::from(result.cap_armed);
        self.settled += settled;
        self.settled_max = self.settled_max.max(settled);
        self.above_sink += result.settle_above_sink;
        self.load_nonzero += result.load_nonzero;
        self.load_material += result.load_material;
        for bucket in [
            &mut self.by_settled[bucket_of(settled, &SETTLE_BUCKETS)],
            &mut self.by_fanout[bucket_of(fanout, &FANOUT_BUCKETS)],
        ] {
            bucket.nets += 1;
            bucket.settled += settled;
        }
    }

    pub(super) fn merge(&mut self, other: &Self) {
        self.paths.merge(&other.paths);
        self.nets += other.nets;
        self.cap_armed += other.cap_armed;
        self.settled += other.settled;
        self.settled_max = self.settled_max.max(other.settled_max);
        self.above_sink += other.above_sink;
        self.load_nonzero += other.load_nonzero;
        self.load_material += other.load_material;
        for (mine, theirs) in [
            (&mut self.by_settled, &other.by_settled),
            (&mut self.by_fanout, &other.by_fanout),
        ] {
            for (bucket, other) in mine.iter_mut().zip(theirs) {
                bucket.nets += other.nets;
                bucket.settled += other.settled;
            }
        }
    }

    pub(super) fn report(&self, pass: &str, outer: usize) {
        let per_net = |count: usize| mean(count as f64, self.nets);
        let share_of_settled = |count: usize| 100.0 * mean(count as f64, self.settled);
        log::info!(
            "    {pass}_diag[outer={outer}]: solves={} cap_armed={} ({:.1}%) settle_avg={:.0} settle_max={} above_sink_avg={:.0} ({:.1}%) load_nz_avg={:.0} ({:.1}%) load_material_avg={:.0} ({:.1}%)",
            self.nets,
            self.cap_armed,
            100.0 * per_net(self.cap_armed),
            per_net(self.settled),
            self.settled_max,
            per_net(self.above_sink),
            share_of_settled(self.above_sink),
            per_net(self.load_nonzero),
            share_of_settled(self.load_nonzero),
            per_net(self.load_material),
            share_of_settled(self.load_material),
        );
        for (name, labels, buckets) in [
            ("settle", &SETTLE_BUCKETS, &self.by_settled),
            ("fanout", &FANOUT_BUCKETS, &self.by_fanout),
        ] {
            let shares: Vec<String> = labels
                .iter()
                .zip(buckets)
                .map(|((label, _), bucket)| {
                    let work = share_of_settled(bucket.settled);
                    format!("{label}: {}nets/{work:.1}%work", bucket.nets)
                })
                .collect();
            log::info!("    {name}_hist[outer={outer}]: {}", shares.join("  "));
        }
    }
}
