//! What one search measures for the nRoute profile. Without the `router-profile` feature a
//! [`Probe`] and a [`Stopwatch`] are empty and every call on them compiles to nothing.

use std::time::Duration;
#[cfg(feature = "router-profile")]
use std::time::Instant;

use super::astar::PathCost;
use crate::chipdb::WireId;

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchCounters {
    pub pushes: u32,
    pub expanded: u32,
    pub stale_pops: u32,
    pub source_estimate: PathCost,
    pub reached_cost: PathCost,
    pub reached_penalty: PathCost,
    pub group_moves: u32,
    pub reverse_settled: u32,
    pub reverse_promoted: u32,
    pub field_settled: u32,
    pub rerun_cap: PathCost,
    pub reverse_elapsed: Duration,
}

#[derive(Default)]
pub struct Probe {
    #[cfg(feature = "router-profile")]
    pub counters: SearchCounters,
    /// Every wire the search arrived at, while the profile retains reached sets.
    #[cfg(feature = "router-profile")]
    pub reached: Vec<WireId>,
}

#[cfg_attr(
    not(feature = "router-profile"),
    expect(
        clippy::unused_self,
        unused_variables,
        reason = "an empty probe records nothing"
    )
)]
impl Probe {
    #[inline]
    pub fn count(&mut self, update: impl FnOnce(&mut SearchCounters)) {
        #[cfg(feature = "router-profile")]
        update(&mut self.counters);
    }

    #[inline]
    pub fn reach(&mut self, wires: impl FnOnce() -> Vec<WireId>) {
        #[cfg(feature = "router-profile")]
        if crate::router::nroute::profile::retains_reached() {
            self.reached = wires();
        }
    }
}

pub struct Stopwatch {
    #[cfg(feature = "router-profile")]
    start: Instant,
}

impl Stopwatch {
    #[inline]
    pub fn start() -> Self {
        Self {
            #[cfg(feature = "router-profile")]
            start: Instant::now(),
        }
    }
}

#[cfg(feature = "router-profile")]
impl Stopwatch {
    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }
}
