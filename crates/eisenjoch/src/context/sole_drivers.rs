//! A tile rule read from the switch matrix: a pin claims its wire and each wire that every
//! signal to it passes, so the pins behind such a wire must carry one net. The logic cells
//! of a tile can share their clock, enable and reset this way. A constant net takes a local
//! tie-off instead.

use rustc_hash::FxHashMap;

use super::{BelPin, Context};
use crate::chipdb::{BelId, DeviceMap, Direction, EveryArc, WireId};
use crate::common::IdString;
use crate::netlist::{CellId, NetId};

/// The pins of each BEL that share a wire or a sole driver with pins of other BELs.
pub struct SoleDriverRules {
    pins: FxHashMap<BelId, Vec<(IdString, usize)>>,
    groups: Vec<Vec<BelPin>>,
}

impl SoleDriverRules {
    pub fn new(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let mut by_driver: DeviceMap<WireId, Vec<BelPin>> = DeviceMap::default();
        for bel in chipdb.bels() {
            for pin in chipdb.bel_pins(bel) {
                let name = chipdb
                    .constid_str(pin.name())
                    .expect("a BEL pin names a valid constid");
                let pin = BelPin::new(bel, ctx.id(name));
                let wire = ctx.bel_pin_wire(pin).expect("a BEL pin has a wire").id();
                for driver in sole_drivers(ctx, wire) {
                    by_driver.entry(driver).or_default().push(pin);
                }
            }
        }
        let groups: Vec<Vec<BelPin>> = by_driver
            .into_values()
            .filter(|pins| pins.iter().any(|pin| pin.bel() != pins[0].bel()))
            .collect();
        let mut pins: FxHashMap<BelId, Vec<(IdString, usize)>> = FxHashMap::default();
        for (index, group) in groups.iter().enumerate() {
            for pin in group {
                pins.entry(pin.bel()).or_default().push((pin.port(), index));
            }
        }
        Self { pins, groups }
    }

    /// Whether the cell bound to `bel` agrees with every bound cell that shares a wire
    /// or a sole driver with it. True for an empty BEL.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let bound = |bel| ctx.bel(bel).bound_cell().map(|cell| cell.id());
        let (Some(cell), Some(pins)) = (bound(bel), self.pins.get(&bel)) else {
            return true;
        };
        pins.iter().all(|&(port, group)| {
            routed_net(ctx, cell, port).is_none_or(|net| {
                self.groups[group].iter().all(|other| {
                    bound(other.bel())
                        .and_then(|cell| routed_net(ctx, cell, other.port()))
                        .is_none_or(|other| other == net)
                })
            })
        })
    }
}

/// The nodes that every signal passes to reach `wire`: the wire itself, its only driver besides
/// constant wires, the only driver of that one, and so on.
fn sole_drivers(ctx: &Context, wire: WireId) -> Vec<WireId> {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let sole_driver = |wire: WireId| {
        let mut drivers = graph
            .expand(Direction::Uphill, graph.node(wire), &EveryArc)
            .map(|arc| graph.wire(arc.node))
            .filter(|&driver| chipdb.wire_constant(driver) == 0);
        let first = drivers.next()?;
        drivers.all(|driver| driver == first).then_some(first)
    };
    let mut passed = vec![chipdb.canonical_wire(wire)];
    while let Some(driver) = sole_driver(passed[passed.len() - 1]) {
        if passed.contains(&driver) {
            break;
        }
        passed.push(driver);
    }
    passed
}

/// The net of `port`, unless a constant drives it.
fn routed_net(ctx: &Context, cell: CellId, port: IdString) -> Option<NetId> {
    let net = ctx.design.cell(cell).port_net(port)?;
    let driver = ctx.net(net).driver_cell_port()?;
    let is_constant = ctx
        .cell_pin_wire(driver)
        .is_ok_and(|wire| ctx.chipdb().wire_constant(wire) != 0);
    (!is_constant).then_some(net)
}
