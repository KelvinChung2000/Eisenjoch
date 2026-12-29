use std::sync::{Arc, OnceLock};

use crate::chipdb::{PipArc, PipId, SpeedGradePod, WireId, NOTIONAL_PIP_DELAY};
use crate::common::DelayT;
use crate::netlist::{CellId, NetId};
use crate::sta::{ClockSkewError, ClockSkewTable};

use super::Context;

/// Delay per Manhattan tile. Must not exceed the cheapest PIP cost per tile, for A*
/// admissibility.
const DELAY_SCALE: DelayT = 10;

impl Context {
    pub fn set_speed_grade(&mut self, index: usize) {
        self.speed_grade_idx = index;
        self.class_max_delays = OnceLock::new();
        self.searched_delays = Arc::default();
    }

    pub fn speed_grade_idx(&self) -> usize {
        self.speed_grade_idx
    }

    /// Times routing and the routed sign-off with the clock skew of `table`. Fails when the table
    /// is for another part than the chipdb.
    pub fn set_clock_skew(&mut self, table: ClockSkewTable) -> Result<(), ClockSkewError> {
        table.check_part(self.chipdb.name())?;
        self.clock_skew = Some(Arc::new(table));
        Ok(())
    }

    pub fn clock_skew(&self) -> Option<&ClockSkewTable> {
        self.clock_skew.as_deref()
    }

    pub fn speed_grade(&self) -> Option<&SpeedGradePod> {
        self.chipdb.speed_grade(self.speed_grade_idx)
    }

    /// `self.pip(pip).delay().max_delay()`.
    pub fn pip_max_delay(&self, pip: PipId) -> DelayT {
        self.pip(pip).delay().max_delay()
    }

    /// [`Self::pip_max_delay`] of the pip of `arc`, without reading the chipdb.
    #[inline]
    pub fn arc_max_delay(&self, arc: &PipArc) -> DelayT {
        self.class_max_delays()[arc.class.index()]
    }

    /// The max delay of every [timing class](crate::chipdb::RoutingGraph::timing_classes) at
    /// the active speed grade, built on first use.
    pub fn class_max_delays(&self) -> &[DelayT] {
        self.class_max_delays.get_or_init(|| {
            let classes = self.chipdb.routing_graph().timing_classes().iter();
            let delay = |&class| match self.speed_grade() {
                Some(speed_grade) => speed_grade.class_delay(class),
                None => NOTIONAL_PIP_DELAY,
            };
            classes.map(delay).collect()
        })
    }

    /// Placed delays already searched at the active speed grade, shared by every timing session.
    pub(crate) fn searched_delays(&self) -> &Arc<crate::sta::SearchedDelays> {
        &self.searched_delays
    }

    pub fn estimate_delay(&self, src: impl Into<WireId>, dst: impl Into<WireId>) -> DelayT {
        manhattan_delay(
            self.chipdb.tile_xy(src.into().tile()),
            self.chipdb.tile_xy(dst.into().tile()),
        )
    }

    /// [`Self::estimate_delay`] between two cells. `None` when either is unplaced.
    pub(super) fn placed_delay(&self, driver: CellId, user: CellId) -> Option<DelayT> {
        let (driver, user) = (self.cell_loc(driver)?, self.cell_loc(user)?);
        Some(manhattan_delay((driver.x, driver.y), (user.x, user.y)))
    }

    /// The largest [`Self::placed_delay`] of the net, 0 when no user has one.
    pub fn estimate_delay_for_net(&self, net_idx: NetId) -> DelayT {
        let net = self.net(net_idx);
        let Some(driver) = net.driver() else {
            return 0;
        };
        net.connected_users()
            .filter_map(|user| self.placed_delay(driver.cell, user.cell))
            .max()
            .unwrap_or(0)
    }
}

fn manhattan_delay((ax, ay): (i32, i32), (bx, by): (i32, i32)) -> DelayT {
    ((ax - bx).abs() + (ay - by).abs()) * DELAY_SCALE
}
