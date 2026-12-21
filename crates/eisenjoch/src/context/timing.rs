use crate::chipdb::SpeedGradePod;
use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::netlist::NetId;
use crate::sta::{ClockSkewError, ClockSkewTable};

use super::Context;

/// Delay per Manhattan tile. Must not exceed the cheapest PIP cost per tile, for A*
/// admissibility.
const DELAY_SCALE: i32 = 10;

pub(super) fn manhattan_delay(loc_a: (i32, i32), loc_b: (i32, i32)) -> DelayT {
    let dx = (loc_a.0 - loc_b.0).abs();
    let dy = (loc_a.1 - loc_b.1).abs();
    (dx + dy) * DELAY_SCALE
}

impl Context {
    pub fn set_speed_grade(&mut self, index: usize) {
        self.speed_grade_idx = index;
        self.pip_max_delays = std::sync::OnceLock::new();
        self.searched_delays = std::sync::Arc::default();
        self.reverse_arcs = std::sync::OnceLock::new();
        self.downhill_arcs = std::sync::OnceLock::new();
    }

    pub fn speed_grade_idx(&self) -> usize {
        self.speed_grade_idx
    }

    /// Times routing and the routed sign-off with the clock skew of `table`. Fails when the table
    /// is for another part than the chipdb.
    pub fn set_clock_skew(&mut self, table: ClockSkewTable) -> Result<(), ClockSkewError> {
        table.check_part(self.chipdb.name())?;
        self.clock_skew = Some(std::sync::Arc::new(table));
        Ok(())
    }

    pub fn clock_skew(&self) -> Option<&ClockSkewTable> {
        self.clock_skew.as_deref()
    }

    pub fn speed_grade(&self) -> Option<&SpeedGradePod> {
        self.chipdb.speed_grade(self.speed_grade_idx)
    }

    /// `self.pip(pip).delay().max_delay()`, read from [`Self::pip_max_delays`].
    #[inline]
    pub fn pip_max_delay(&self, pip: PipId) -> DelayT {
        self.pip_max_delays()[self.chipdb.flat_pips().flat(pip).index()]
    }

    /// `self.pip(pip).delay().max_delay()` of every pip, indexed by flat pip,
    /// built by the first call for the active speed grade.
    pub fn pip_max_delays(&self) -> &[DelayT] {
        self.pip_max_delays.get_or_init(|| {
            let delays: Box<[DelayT]> = self
                .chipdb
                .pips()
                .map(|pip| self.pip(pip).delay().max_delay())
                .collect();
            assert_eq!(
                delays.len(),
                self.chipdb.flat_pips().len(),
                "one delay per flat pip"
            );
            delays
        })
    }

    /// Placed delays already searched at the active speed grade, shared by every timing session.
    pub(crate) fn searched_delays(&self) -> &std::sync::Arc<crate::sta::SearchedDelays> {
        &self.searched_delays
    }

    /// The uphill arcs of every node at the active speed grade, built on first use.
    pub fn reverse_arcs(&self) -> &crate::router::nroute::reverse_arcs::ReverseArcs {
        self.reverse_arcs
            .get_or_init(|| crate::router::nroute::reverse_arcs::ReverseArcs::new(self))
    }

    /// The downhill arcs of every node at the active speed grade, built on first use.
    pub fn downhill_arcs(&self) -> &crate::router::nroute::downhill_arcs::DownhillArcs {
        self.downhill_arcs
            .get_or_init(|| crate::router::nroute::downhill_arcs::DownhillArcs::new(self))
    }

    pub fn estimate_delay(&self, src: impl Into<WireId>, dst: impl Into<WireId>) -> DelayT {
        let src_loc = self.chipdb.tile_xy(src.into().tile());
        let dst_loc = self.chipdb.tile_xy(dst.into().tile());
        manhattan_delay(src_loc, dst_loc)
    }

    /// Tighter than [`Self::estimate_delay`] for wires on long-range nodes: measures from
    /// the node's closest tile.
    pub fn estimate_delay_node_aware(
        &self,
        src: impl Into<WireId>,
        dst: impl Into<WireId>,
    ) -> DelayT {
        let src_wire = src.into();
        let dst_loc = self.chipdb.tile_xy(dst.into().tile());
        let mut best = manhattan_delay(self.chipdb.tile_xy(src_wire.tile()), dst_loc);
        self.chipdb.node_wires_cb(src_wire, |nw| {
            let d = manhattan_delay(self.chipdb.tile_xy(nw.tile()), dst_loc);
            if d < best {
                best = d;
            }
        });
        best
    }

    pub fn estimate_delay_for_net(&self, net_idx: NetId) -> DelayT {
        let net = self.design.net(net_idx);
        let Some(driver) = net.driver() else {
            return 0;
        };
        let Some(driver_loc) = self.cell_loc(driver.cell) else {
            return 0;
        };
        let mut max_delay: DelayT = 0;
        for user in net.users() {
            if !user.is_valid() {
                continue;
            }
            let Some(user_loc) = self.cell_loc(user.cell) else {
                continue;
            };
            max_delay = max_delay.max(manhattan_delay(
                (driver_loc.x, driver_loc.y),
                (user_loc.x, user_loc.y),
            ));
        }
        max_delay
    }
}
