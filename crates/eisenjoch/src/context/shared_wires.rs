//! A site legality rule read from the chipdb: cells bound in one tile must agree
//! on every wire their BEL pins share, and every connected port needs a BEL pin.
//! Himbächel xilinx models the slice control set and the A5/A6 LUT inputs this way.
//! A LUT write-port pin takes part only for a DRAM or SRL, as upstream reads it.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use super::xc7_lut::{LutModes, LutPin, LUT_CELL_TYPE};
use super::{ArchValidityCheck, Context};
use crate::chipdb::BelId;
use crate::common::IdString;
use crate::netlist::CellId;

struct Sharer {
    bel: i32,
    pin: IdString,
    write_port: bool,
}

struct SharedPin {
    pin: IdString,
    write_port: bool,
    sharers: Box<[Sharer]>,
}

struct BelRule {
    pins: FxHashSet<IdString>,
    shared: Box<[SharedPin]>,
}

struct SharedWireRules {
    tile_types: Box<[Box<[BelRule]>]>,
    lut_modes: LutModes,
}

impl SharedWireRules {
    fn new(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let pin_id = |constid: i32| {
            ctx.id(chipdb
                .constid_str(constid)
                .expect("chipdb BEL pin name has no constid string"))
        };
        let is_write_port = |bels: &[crate::chipdb::BelDataPod], bel: i32, pin: i32| {
            let bel_type = chipdb.constid_str(bels[bel as usize].bel_type());
            bel_type == Some(LUT_CELL_TYPE)
                && LutPin::of(chipdb.constid_str(pin).expect("BEL pin constid"))
                    == LutPin::WritePort
        };
        let tile_types = (0..chipdb.num_tile_types() as i32)
            .map(|tt_idx| {
                let bels = chipdb.tile_type_by_index(tt_idx).bels.get();
                let mut rules: Box<[BelRule]> = bels
                    .iter()
                    .map(|bel| BelRule {
                        pins: bel.pins.get().iter().map(|p| pin_id(p.name())).collect(),
                        shared: Box::default(),
                    })
                    .collect();
                let mut shared: Vec<Vec<SharedPin>> = bels.iter().map(|_| Vec::new()).collect();
                for (_wire, bel_pins) in chipdb.shared_wires_in_tile_type(tt_idx) {
                    for &(bel, pin) in &bel_pins {
                        let sharers = bel_pins
                            .iter()
                            .filter(|&&(other, _)| other != bel)
                            .map(|&(other, other_pin)| Sharer {
                                bel: other,
                                pin: pin_id(other_pin),
                                write_port: is_write_port(bels, other, other_pin),
                            })
                            .collect();
                        shared[bel as usize].push(SharedPin {
                            pin: pin_id(pin),
                            write_port: is_write_port(bels, bel, pin),
                            sharers,
                        });
                    }
                }
                for (rule, pins) in rules.iter_mut().zip(shared) {
                    rule.shared = pins.into_boxed_slice();
                }
                rules
            })
            .collect();
        Self {
            tile_types,
            lut_modes: LutModes::new(ctx),
        }
    }

    fn claims(&self, ctx: &Context, cell: CellId, write_port: bool) -> bool {
        !write_port || self.lut_modes.uses_write_port(ctx, cell)
    }

    fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let bound = |bel: BelId| ctx.bel_slot(bel).copied().flatten();
        let Some(cell_id) = bound(bel) else {
            return true;
        };
        let tile = bel.tile();
        let rule =
            &self.tile_types[ctx.chipdb().tile_type_index(tile) as usize][bel.index() as usize];
        let cell = ctx.design.cell(cell_id);
        let pins_exist = cell
            .ports()
            .iter()
            .all(|(port, data)| data.net().is_none() || rule.pins.contains(port));
        pins_exist
            && rule
                .shared
                .iter()
                .filter(|shared| self.claims(ctx, cell_id, shared.write_port))
                .all(|shared| {
                    let net = cell.port_net(shared.pin);
                    shared.sharers.iter().all(|sharer| {
                        bound(BelId::new(tile, sharer.bel)).is_none_or(|other| {
                            !self.claims(ctx, other, sharer.write_port)
                                || ctx.design.cell(other).port_net(sharer.pin) == net
                        })
                    })
                })
    }
}

/// Build the rule for the loaded chipdb, to install with [`Context::set_validity_check`].
pub fn shared_wire_rule(ctx: &Context) -> ArchValidityCheck {
    let rules = SharedWireRules::new(ctx);
    Arc::new(move |ctx: &Context, bel: BelId| rules.is_valid(ctx, bel))
}
