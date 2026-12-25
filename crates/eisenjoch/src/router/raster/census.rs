//! Counts of the raster searches since the process started, and the timer of the progress logs.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::router::search::astar::{AStarExit, AStarTrace};

const PROGRESS_INTERVAL: Duration = Duration::from_secs(60);

/// Tells a verbose stage when to log its progress.
pub(super) struct Progress {
    verbose: bool,
    start: Instant,
    last: Instant,
}

impl Progress {
    pub(super) fn new(verbose: bool) -> Self {
        let start = Instant::now();
        Self {
            verbose,
            start,
            last: start,
        }
    }

    pub(super) fn seconds(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// The seconds since the start, at each `milestone` and at least once per interval, as a
    /// slow stage may never reach its next milestone.
    pub(super) fn due(&mut self, milestone: bool) -> Option<f64> {
        if !self.verbose || !(milestone || self.last.elapsed() >= PROGRESS_INTERVAL) {
            return None;
        }
        self.last = Instant::now();
        Some(self.seconds())
    }
}

/// Counts by value range, printed as `1=4 2-4=0 5+=2`. A smaller value than the first range
/// holds counts there.
pub(super) struct Bins<const N: usize> {
    first: usize,
    uppers: [usize; N],
    counts: [AtomicUsize; N],
}

impl<const N: usize> Bins<N> {
    /// Ranges from `first` up to each of `uppers`, the last of which is `usize::MAX`.
    pub(super) const fn new(first: usize, uppers: [usize; N]) -> Self {
        Self {
            first,
            uppers,
            counts: [const { AtomicUsize::new(0) }; N],
        }
    }

    pub(super) fn add(&self, value: usize, count: usize) {
        let range = self.uppers.partition_point(|&upper| upper < value);
        self.counts[range].fetch_add(count, Relaxed);
    }

    fn total(&self) -> usize {
        self.counts.iter().map(|count| count.load(Relaxed)).sum()
    }
}

impl<const N: usize> fmt::Display for Bins<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut lower = self.first;
        for (&upper, count) in self.uppers.iter().zip(&self.counts) {
            let separator = if lower == self.first { "" } else { " " };
            write!(f, "{separator}{lower}")?;
            if upper == usize::MAX {
                write!(f, "+")?;
            } else if upper > lower {
                write!(f, "-{upper}")?;
            }
            write!(f, "={}", count.load(Relaxed))?;
            lower = upper.saturating_add(1);
        }
        Ok(())
    }
}

/// The searches that ended in one way. `at_limit` counts those that used at least 90% of their
/// budget, which catches a search that only just beat its cap.
struct Searches {
    calls: AtomicUsize,
    pops: AtomicUsize,
    at_limit: AtomicUsize,
}

impl Searches {
    const fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            pops: AtomicUsize::new(0),
            at_limit: AtomicUsize::new(0),
        }
    }
}

static REACHED: Searches = Searches::new();
static DRAINED: Searches = Searches::new();
static LIMITED: Searches = Searches::new();

pub(super) fn note_search(trace: &AStarTrace) {
    let searches = match trace.exit {
        AStarExit::Reached => &REACHED,
        AStarExit::HeapDrained => &DRAINED,
        AStarExit::VisitLimit => &LIMITED,
    };
    searches.calls.fetch_add(1, Relaxed);
    searches.pops.fetch_add(trace.visit_count, Relaxed);
    if trace.max_visits > 0 && trace.visit_count * 10 >= trace.max_visits * 9 {
        searches.at_limit.fetch_add(1, Relaxed);
    }
}

pub(super) fn search_summary() -> String {
    let summary = |(name, searches): (&str, &Searches)| {
        let calls = searches.calls.load(Relaxed);
        let mean = searches.pops.load(Relaxed) as f64 / calls.max(1) as f64;
        let at_limit = searches.at_limit.load(Relaxed);
        format!(" {name}={calls} pops/sink={mean:.0} at_limit={at_limit}")
    };
    [
        ("reached", &REACHED),
        ("drained", &DRAINED),
        ("limited", &LIMITED),
    ]
    .map(summary)
    .concat()
}

static NETS: AtomicUsize = AtomicUsize::new(0);
static NETS_AT_DEADLINE: AtomicUsize = AtomicUsize::new(0);
static LOST_ALL: AtomicUsize = AtomicUsize::new(0);
static LOST: Bins<3> = Bins::new(1, [1, 3, usize::MAX]);
static SINKS_AT_DEADLINE: AtomicUsize = AtomicUsize::new(0);
static SINKS_FAILED: AtomicUsize = AtomicUsize::new(0);
static EXITS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static DISTANCE: Bins<4> = Bins::new(0, [15, 63, 255, usize::MAX]);
static TREE: Bins<4> = Bins::new(0, [0, 31, 255, usize::MAX]);
static TREE_DISTANCE: Bins<4> = Bins::new(0, [3, 15, 63, usize::MAX]);
static APPROACH: Bins<4> = Bins::new(0, [3, 15, 63, usize::MAX]);

/// A sink that a per-net search did not reach.
pub(super) struct FailedSink {
    pub(super) distance: i32,
    pub(super) tree: usize,
    pub(super) tree_distance: i32,
    pub(super) exit: AStarExit,
    pub(super) approach: usize,
}

/// Count `sink` and return how many failed before it.
pub(super) fn note_failed_sink(sink: &FailedSink) -> usize {
    let exit = match sink.exit {
        AStarExit::VisitLimit => 0,
        AStarExit::HeapDrained => 1,
        AStarExit::Reached => 2,
    };
    EXITS[exit].fetch_add(1, Relaxed);
    DISTANCE.add(sink.distance.unsigned_abs() as usize, 1);
    TREE.add(sink.tree, 1);
    TREE_DISTANCE.add(sink.tree_distance.unsigned_abs() as usize, 1);
    APPROACH.add(sink.approach, 1);
    SINKS_FAILED.fetch_add(1, Relaxed)
}

/// Count a net of `sinks` sinks, `routed` of which got a route and `skipped` of which the
/// deadline of the net left untried.
pub(super) fn note_net(sinks: usize, routed: usize, skipped: usize) {
    NETS.fetch_add(1, Relaxed);
    NETS_AT_DEADLINE.fetch_add(usize::from(skipped > 0), Relaxed);
    SINKS_AT_DEADLINE.fetch_add(skipped, Relaxed);
    match sinks - routed {
        0 => {}
        lost if lost == sinks => {
            LOST_ALL.fetch_add(1, Relaxed);
        }
        lost => LOST.add(lost, 1),
    }
}

/// Why nets end part-built: searches that failed, or sinks left at the deadline.
pub(super) fn partial_summary() -> String {
    let [limit, drain, reached] = EXITS.each_ref().map(|count| count.load(Relaxed));
    let all = LOST_ALL.load(Relaxed);
    format!(
        "nets={} part={} [lost {LOST} all={all}] sinks[astar={} deadline={}] \
         nets_hit_deadline={} dist[{DISTANCE}] tree[{TREE}] \
         exit[limit={limit} drain={drain} reached={reached}] treedist[{TREE_DISTANCE}] \
         approach[{APPROACH}]",
        NETS.load(Relaxed),
        LOST.total() + all,
        SINKS_FAILED.load(Relaxed),
        SINKS_AT_DEADLINE.load(Relaxed),
        NETS_AT_DEADLINE.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::Bins;

    #[test]
    fn bins_name_their_ranges() {
        let bins = Bins::new(1, [1, 4, usize::MAX]);
        for (value, count) in [(0, 1), (1, 1), (2, 1), (4, 3), (5, 1), (900, 1)] {
            bins.add(value, count);
        }
        assert_eq!(bins.to_string(), "1=2 2-4=4 5+=2");
    }
}
