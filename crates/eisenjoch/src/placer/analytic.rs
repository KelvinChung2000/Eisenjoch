//! Helpers the analytical placers share: which nets count toward the cost, and
//! the clamp that keeps continuous positions on the grid.

use crate::context::Context;
use crate::netlist::NetId;

/// Which GND/VCC/clock nets count toward placement cost. Constants are skipped
/// by default: they use local switch-matrix tieoffs, so they would only add
/// phantom anchors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetFilter {
    /// Skip the packer's GND and VCC nets.
    pub skip_constants: bool,
    /// Skip nets whose name contains "clk" or "clock".
    pub skip_clocks: bool,
}

impl Default for NetFilter {
    fn default() -> Self {
        Self {
            skip_constants: true,
            skip_clocks: false,
        }
    }
}

impl NetFilter {
    /// The default filter with the environment's overrides applied.
    pub fn from_env() -> Self {
        let mut filter = Self::default();
        filter.apply_env_overrides();
        filter
    }

    /// `EISENJOCH_INCLUDE_CONSTANTS=1` counts GND/VCC nets;
    /// `EISENJOCH_EXCLUDE_CLOCKS=1` drops clock-like nets.
    pub fn apply_env_overrides(&mut self) {
        if crate::env::flag("EISENJOCH_INCLUDE_CONSTANTS") {
            self.skip_constants = false;
        }
        if crate::env::flag("EISENJOCH_EXCLUDE_CLOCKS") {
            self.skip_clocks = true;
        }
    }

    /// Also excludes the net from the HPWL used for acceptance decisions.
    pub fn should_skip(&self, ctx: &Context, net_id: NetId) -> bool {
        self.skips_name(ctx.name_of(ctx.design.net(net_id).name))
    }

    pub fn skips_name(&self, net_name: &str) -> bool {
        if self.skip_constants && (net_name == "$PACKER_GND_NET" || net_name == "$PACKER_VCC_NET") {
            return true;
        }
        if self.skip_clocks {
            let lower = net_name.to_ascii_lowercase();
            if lower.contains("clk") || lower.contains("clock") {
                return true;
            }
        }
        false
    }
}

pub(crate) fn clamp_positions(cell_x: &mut [f64], cell_y: &mut [f64], max_x: f64, max_y: f64) {
    for x in cell_x {
        *x = x.clamp(0.0, max_x);
    }
    for y in cell_y {
        *y = y.clamp(0.0, max_y);
    }
}
