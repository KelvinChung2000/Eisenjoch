use rustc_hash::FxHashMap;

use crate::chipdb::{Loc, WireId};
use crate::common::{DelayPair, IdString};

/// Upstream nextpnr's `RegionPlug`: a cell with no BEL whose ports connect straight to routing
/// nodes. `loc` is notional and feeds placement cost only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionPlug {
    pub loc: Loc,
    pub port_wires: FxHashMap<IdString, WireId>,
    pub arcs: Vec<PlugArc>,
}

/// A combinational delay through a plug, from an input port to an output port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlugArc {
    pub from: IdString,
    pub to: IdString,
    pub delay: DelayPair,
}
