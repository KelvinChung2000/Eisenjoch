//! A site legality rule read from the chipdb: cells bound in one tile must agree
//! on every wire their BEL pins share, and every connected port needs a BEL pin.
//! Himbächel xilinx models the slice control set this way. A LUT write-port pin takes part
//! only for a DRAM or SRL, and the xN6LUT/xN5LUT pair follows upstream's LUT pair rule
//! instead of A-pin wire equality, since placement keeps LUT inputs logical.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use super::xc7_lut::{pair_is_valid, LutBel, LutPin, LutPorts, LUT_CELL_TYPE};
use super::{ArchValidityCheck, Context};
use crate::chipdb::{BelDataPod, BelId};
use crate::common::IdString;
use crate::netlist::CellId;

struct Sharer {
    bel: i32,
    pin: IdString,
    role: Option<LutPin>,
}

struct SharedPin {
    pin: IdString,
    role: Option<LutPin>,
    sharers: Box<[Sharer]>,
}

struct LutSite {
    bel: LutBel,
    partner: i32,
    slicem: bool,
}

struct BelRule {
    ports: FxHashSet<IdString>,
    shared: Box<[SharedPin]>,
    lut: Option<LutSite>,
}

struct SharedWireRules {
    tile_types: Box<[Box<[BelRule]>]>,
    lut: LutPorts,
}

impl SharedWireRules {
    fn new(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let lut = LutPorts::new(ctx);
        let pin_str = |constid: i32| {
            chipdb
                .constid_str(constid)
                .expect("chipdb BEL pin name has no constid string")
        };
        let is_lut = |bel: &BelDataPod| chipdb.constid_str(bel.bel_type()) == Some(LUT_CELL_TYPE);
        let role = |bels: &[BelDataPod], bel: i32, pin: i32| {
            is_lut(&bels[bel as usize]).then(|| LutPin::of(pin_str(pin)))
        };
        let lut_site = |bels: &[BelDataPod], bel: &BelDataPod| {
            is_lut(bel).then(|| {
                let z = i32::from(bel.z());
                let kind = LutBel::of_z(z);
                let partner_z = kind.partner_z(z);
                let partner = bels
                    .iter()
                    .position(|other| is_lut(other) && i32::from(other.z()) == partner_z)
                    .unwrap_or_else(|| {
                        panic!("SLICE_LUTX BEL at z {z} has no partner at z {partner_z}")
                    });
                LutSite {
                    bel: kind,
                    partner: partner as i32,
                    slicem: bel.pins.get().iter().any(|p| pin_str(p.name()) == "WE"),
                }
            })
        };
        let tile_types = (0..chipdb.num_tile_types() as i32)
            .map(|tt_idx| {
                let bels = chipdb.tile_type_by_index(tt_idx).bels.get();
                let mut rules: Box<[BelRule]> = bels
                    .iter()
                    .map(|bel| {
                        let site = lut_site(bels, bel);
                        let mut ports: FxHashSet<IdString> = bel
                            .pins
                            .get()
                            .iter()
                            .map(|p| ctx.id(pin_str(p.name())))
                            .collect();
                        if let Some(site) = &site {
                            ports.extend(lut.inputs());
                            if site.bel == LutBel::Five {
                                ports.insert(lut.o6());
                            }
                        }
                        BelRule {
                            ports,
                            shared: Box::default(),
                            lut: site,
                        }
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
                                pin: ctx.id(pin_str(other_pin)),
                                role: role(bels, other, other_pin),
                            })
                            .collect();
                        shared[bel as usize].push(SharedPin {
                            pin: ctx.id(pin_str(pin)),
                            role: role(bels, bel, pin),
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
        Self { tile_types, lut }
    }

    fn claims(&self, ctx: &Context, cell: CellId, role: Option<LutPin>) -> bool {
        role != Some(LutPin::WritePort) || self.lut.uses_write_port(ctx, cell)
    }

    fn pin_net(&self, ctx: &Context, cell: CellId, pin: IdString) -> Option<crate::netlist::NetId> {
        ctx.design
            .cell(cell)
            .port_net(self.lut.pin_port(ctx, cell, pin))
    }

    fn pair_is_valid(
        &self,
        ctx: &Context,
        cell: CellId,
        partner: Option<CellId>,
        site: &LutSite,
    ) -> bool {
        let (six, five) = match site.bel {
            LutBel::Six => (Some(cell), partner),
            LutBel::Five => (partner, Some(cell)),
        };
        let fractured = five.is_some_and(|five| self.lut.is_fractured(ctx, five));
        let six = six.map(|six| self.lut.tags(ctx, six, fractured));
        let five = five.map(|five| self.lut.tags(ctx, five, false));
        pair_is_valid(six.as_ref(), five.as_ref(), site.slicem)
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
            .all(|(port, data)| data.net().is_none() || rule.ports.contains(port));
        let pair_ok = rule.lut.as_ref().is_none_or(|site| {
            self.pair_is_valid(ctx, cell_id, bound(BelId::new(tile, site.partner)), site)
        });
        pins_exist
            && pair_ok
            && rule
                .shared
                .iter()
                .filter(|shared| self.claims(ctx, cell_id, shared.role))
                .all(|shared| {
                    let net = self.pin_net(ctx, cell_id, shared.pin);
                    shared
                        .sharers
                        .iter()
                        .filter(|sharer| {
                            !(shared.role == Some(LutPin::Input)
                                && sharer.role == Some(LutPin::Input))
                        })
                        .all(|sharer| {
                            bound(BelId::new(tile, sharer.bel)).is_none_or(|other| {
                                !self.claims(ctx, other, sharer.role)
                                    || self.pin_net(ctx, other, sharer.pin) == net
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
