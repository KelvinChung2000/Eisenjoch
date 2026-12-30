//! Tile rules from FABulous BEL pin flags. Only other BELs of the tile drive an
//! INTERNAL pin, so a cell reading one must sit in the tile of its driver. A
//! SHARED pin's wire also feeds pins of other BELs, so cells on those BELs must
//! connect the same net to it.

use rustc_hash::FxHashMap;

use super::{BelPin, Context};
use crate::chipdb::{BelId, BelPinFlagPod, WireId};
use crate::common::IdString;
use crate::netlist::PortType;

/// The INTERNAL and SHARED pins of each FABulous BEL.
pub struct FabulousPinRules {
    internal: FxHashMap<BelId, Vec<IdString>>,
    shared: FxHashMap<BelId, Vec<(IdString, WireId)>>,
}

impl FabulousPinRules {
    pub fn new(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let mut internal: FxHashMap<BelId, Vec<IdString>> = FxHashMap::default();
        let mut shared: FxHashMap<BelId, Vec<(IdString, WireId)>> = FxHashMap::default();
        for bel in chipdb.bels() {
            for flag in chipdb.fabulous_bel_extra(bel).pin_flags.get() {
                let (pin, flags) = (flag.pin, flag.flags);
                let name = chipdb
                    .constid_str(pin)
                    .expect("a BEL pin flag names a valid constid");
                let pin = ctx.id(name);
                match flags {
                    BelPinFlagPod::FLAG_INTERNAL => internal.entry(bel).or_default().push(pin),
                    BelPinFlagPod::FLAG_SHARED => {
                        let wire = ctx
                            .bel_pin_wire(BelPin::new(bel, pin))
                            .expect("a flagged BEL pin has a wire")
                            .id();
                        shared.entry(bel).or_default().push((pin, wire));
                    }
                    _ => {}
                }
            }
        }
        Self { internal, shared }
    }

    /// Whether the cell bound to `bel` keeps both pin rules. True for an empty BEL.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let Some(cell) = ctx.bel(bel).bound_cell().map(|cell| cell.id()) else {
            return true;
        };
        let info = ctx.design.cell(cell);
        let reads = |pin: &IdString| {
            info.port_type(*pin) == Some(PortType::In) && info.port_net(*pin).is_some()
        };
        let comes_from_tile = |pin: &IdString| {
            let driver = info.port_net(*pin).and_then(|net| ctx.net(net).driver());
            let driver_bel = driver.and_then(|driver| ctx.design.cell(driver.cell).bel);
            driver_bel.is_some_and(|driver| driver.tile() == bel.tile())
        };
        let internal_ok = info.cluster.is_some()
            || self
                .internal
                .get(&bel)
                .is_none_or(|pins| pins.iter().filter(|pin| reads(pin)).all(comes_from_tile));
        internal_ok && self.shared_ok(ctx, bel, cell)
    }

    fn shared_ok(&self, ctx: &Context, bel: BelId, cell: crate::netlist::CellId) -> bool {
        let Some(pins) = self.shared.get(&bel) else {
            return true;
        };
        let info = ctx.design.cell(cell);
        let loc = ctx.chipdb().bel_loc(bel);
        ctx.bels_by_tile(loc.x, loc.y).into_iter().all(|other| {
            let Some(other_cell) = ctx.bel(other).bound_cell().map(|c| c.id()) else {
                return true;
            };
            let other_info = ctx.design.cell(other_cell);
            other_cell == cell
                || self.shared.get(&other).is_none_or(|other_pins| {
                    pins.iter().all(|&(pin, wire)| {
                        other_pins.iter().all(|&(other_pin, other_wire)| {
                            wire != other_wire
                                || info.port_net(pin) == other_info.port_net(other_pin)
                        })
                    })
                })
        })
    }
}
