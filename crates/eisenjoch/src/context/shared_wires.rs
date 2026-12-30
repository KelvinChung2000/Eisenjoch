//! A site legality rule read from the chipdb: cells bound in one tile must agree
//! on every wire their BEL pins share, and every connected port needs a BEL pin.
//! Himbächel xilinx models the slice control set this way. A LUT write-port pin takes part
//! only for a DRAM or SRL and its data pins only with a net, and the xN6LUT/xN5LUT pair follows
//! upstream's LUT pair rule instead of A-pin wire equality, since placement keeps LUT inputs logical.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use super::xc7_lut::{pair_is_valid, LutBel, LutPin, LutPorts, LUT_CELL_TYPE};
use super::{ArchValidityCheck, Context};
use crate::chipdb::{BelDataPod, BelId};
use crate::common::IdString;
use crate::netlist::{CellId, NetId};

/// A BEL pin, `role` its place on a LUT BEL and `None` on any other BEL.
#[derive(Clone, Copy)]
struct TilePin {
    bel: i32,
    pin: IdString,
    role: Option<LutPin>,
}

struct SharedPin {
    pin: TilePin,
    sharers: Vec<TilePin>,
}

struct LutSite {
    bel: LutBel,
    partner: i32,
    slicem: bool,
}

impl LutSite {
    fn new(tile: TileBels<'_>, bel: &BelDataPod) -> Self {
        let z = i32::from(bel.z());
        let kind = LutBel::of_z(z);
        let partner_z = kind.partner_z(z);
        let partner = tile
            .bels
            .iter()
            .position(|other| tile.is_lut(other) && i32::from(other.z()) == partner_z)
            .unwrap_or_else(|| panic!("SLICE_LUTX BEL at z {z} has no partner at z {partner_z}"));
        Self {
            bel: kind,
            partner: partner as i32,
            slicem: tile.pin_names(bel).any(|name| name == "WE"),
        }
    }
}

struct BelRule {
    ports: FxHashSet<IdString>,
    shared: Vec<SharedPin>,
    lut: Option<LutSite>,
}

impl BelRule {
    fn new(tile: TileBels<'_>, bel: &BelDataPod, lut: &LutPorts) -> Self {
        let site = tile.is_lut(bel).then(|| LutSite::new(tile, bel));
        let mut ports: FxHashSet<IdString> =
            tile.pin_names(bel).map(|name| tile.ctx.id(name)).collect();
        if let Some(site) = &site {
            ports.extend(lut.inputs());
            if site.bel == LutBel::Five {
                ports.insert(lut.o6());
            }
        }
        Self {
            ports,
            shared: Vec::new(),
            lut: site,
        }
    }
}

/// The BELs of one tile type.
#[derive(Clone, Copy)]
struct TileBels<'a> {
    ctx: &'a Context,
    bels: &'a [BelDataPod],
}

impl<'a> TileBels<'a> {
    fn pin_name(self, constid: i32) -> &'a str {
        self.ctx
            .chipdb()
            .constid_str(constid)
            .expect("chipdb BEL pin name has no constid string")
    }

    fn pin_names(self, bel: &'a BelDataPod) -> impl Iterator<Item = &'a str> {
        let pins = bel.pins.get().iter();
        pins.map(move |pin| self.pin_name(pin.name()))
    }

    fn is_lut(self, bel: &BelDataPod) -> bool {
        self.ctx.chipdb().constid_str(bel.bel_type()) == Some(LUT_CELL_TYPE)
    }

    fn pin(self, (bel, pin): (i32, i32)) -> TilePin {
        let name = self.pin_name(pin);
        TilePin {
            bel,
            pin: self.ctx.id(name),
            role: self
                .is_lut(&self.bels[bel as usize])
                .then(|| LutPin::of(name)),
        }
    }
}

struct SharedWireRules {
    tile_types: Vec<Vec<BelRule>>,
    lut: LutPorts,
}

impl SharedWireRules {
    fn new(ctx: &Context) -> Self {
        let lut = LutPorts::new(ctx);
        let tile_types = (0..ctx.chipdb().num_tile_types() as i32)
            .map(|tile_type| tile_type_rules(ctx, tile_type, &lut))
            .collect();
        Self { tile_types, lut }
    }

    fn claims(&self, ctx: &Context, cell: CellId, pin: TilePin) -> bool {
        match pin.role {
            Some(LutPin::WritePort) => self.lut.uses_write_port(ctx, cell),
            Some(LutPin::WriteData) => self.pin_net(ctx, cell, pin).is_some(),
            _ => true,
        }
    }

    fn pin_net(&self, ctx: &Context, cell: CellId, pin: TilePin) -> Option<NetId> {
        ctx.design
            .cell(cell)
            .port_net(self.lut.pin_port(ctx, cell, pin.pin))
    }

    /// Whether the cells on two sharing pins agree on the wire. A pair of LUT inputs always
    /// does, since the LUT pair rule decides it. Two pins of one cell, such as the read and the
    /// write address of a memory in the last LUT of a slice, agree if one of them is open.
    fn agree(
        &self,
        ctx: &Context,
        (cell, pin): (CellId, TilePin),
        other: (CellId, TilePin),
    ) -> bool {
        let both_lut_inputs = [pin, other.1]
            .iter()
            .all(|pin| pin.role == Some(LutPin::Input));
        let nets = [(cell, pin), other].map(|(cell, pin)| self.pin_net(ctx, cell, pin));
        both_lut_inputs
            || !self.claims(ctx, other.0, other.1)
            || nets[0] == nets[1]
            || cell == other.0 && nets.contains(&None)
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
        let Some(cell) = ctx.conflicting_bel_cell(bel) else {
            return true;
        };
        let tile = bel.tile();
        let bound = |index: i32| ctx.conflicting_bel_cell(BelId::new(tile, index));
        let rule =
            &self.tile_types[ctx.chipdb().tile_type_index(tile) as usize][bel.index() as usize];
        let pins_exist = ctx
            .design
            .cell(cell)
            .ports()
            .iter()
            .all(|(port, data)| data.net().is_none() || rule.ports.contains(port));
        let pair_ok = rule
            .lut
            .as_ref()
            .is_none_or(|site| self.pair_is_valid(ctx, cell, bound(site.partner), site));
        let mut claimed = rule
            .shared
            .iter()
            .filter(|shared| self.claims(ctx, cell, shared.pin));
        pins_exist
            && pair_ok
            && claimed.all(|shared| {
                shared.sharers.iter().all(|&sharer| {
                    bound(sharer.bel)
                        .is_none_or(|other| self.agree(ctx, (cell, shared.pin), (other, sharer)))
                })
            })
    }
}

fn tile_type_rules(ctx: &Context, tile_type: i32, lut: &LutPorts) -> Vec<BelRule> {
    let bels = ctx.chipdb().tile_type_by_index(tile_type).bels.get();
    let tile = TileBels { ctx, bels };
    let mut rules: Vec<BelRule> = bels
        .iter()
        .map(|bel| BelRule::new(tile, bel, lut))
        .collect();
    for (_wire, bel_pins) in ctx.chipdb().shared_wires_in_tile_type(tile_type) {
        let pins: Vec<TilePin> = bel_pins.into_iter().map(|pin| tile.pin(pin)).collect();
        for &pin in &pins {
            let sharers = pins
                .iter()
                .copied()
                .filter(|other| (other.bel, other.pin) != (pin.bel, pin.pin))
                .collect();
            rules[pin.bel as usize]
                .shared
                .push(SharedPin { pin, sharers });
        }
    }
    rules
}

/// Build the rule for the loaded chipdb, to install with [`Context::set_validity_check`].
pub fn shared_wire_rule(ctx: &Context) -> ArchValidityCheck {
    let rules = SharedWireRules::new(ctx);
    Arc::new(move |ctx: &Context, bel: BelId| rules.is_valid(ctx, bel))
}
