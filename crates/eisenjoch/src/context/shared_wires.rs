//! The site rule that follows from shared wires. The cells in a tile agree on each wire that their
//! BEL pins share, and each connected port has a BEL pin. So shared control wires give the control
//! set. A write port of a LUT counts only for a memory or shift register, and its data pins only
//! with a net. The halves of a fractured LUT follow the pair rule, as their inputs stay logical.

use std::sync::Arc;

use rustc_hash::FxHashSet;

use super::luts::{pair_is_valid, LutPorts, LutRole};
use super::{ArchValidityCheck, Context};
use crate::chipdb::{BelDataPod, BelId};
use crate::common::IdString;
use crate::netlist::{CellId, NetId};

/// A BEL pin, `role` its place on a LUT BEL and `None` on any other BEL.
#[derive(Clone, Copy)]
struct TilePin {
    bel: i32,
    pin: IdString,
    role: Option<LutRole>,
}

struct SharedPin {
    pin: TilePin,
    sharers: Vec<TilePin>,
}

struct BelRule {
    ports: FxHashSet<IdString>,
    shared: Vec<SharedPin>,
}

impl BelRule {
    fn new(tile: TileBels<'_>, index: i32) -> Self {
        let bel = &tile.bels[index as usize];
        let mut ports: FxHashSet<IdString> =
            tile.pin_names(bel).map(|name| tile.ctx.id(name)).collect();
        if let Some(lut) = tile.lut(bel).filter(|lut| lut.is_fracturable()) {
            ports.extend(lut.inputs());
            ports.insert(lut.output());
        }
        Self {
            ports,
            shared: Vec::new(),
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

    fn lut(self, bel: &BelDataPod) -> Option<&'a LutPorts> {
        self.ctx.device().lut(IdString(bel.bel_type()))
    }

    fn pin(self, (bel, pin): (i32, i32)) -> TilePin {
        let pin = self.ctx.id(self.pin_name(pin));
        TilePin {
            bel,
            pin,
            role: self.lut(&self.bels[bel as usize]).map(|lut| lut.role(pin)),
        }
    }
}

fn claims(ctx: &Context, cell: CellId, pin: TilePin) -> bool {
    match pin.role {
        Some(LutRole::WritePort) => ctx.device().uses_write_port(ctx, cell),
        Some(LutRole::WriteData) => pin_net(ctx, cell, pin).is_some(),
        _ => true,
    }
}

fn pin_net(ctx: &Context, cell: CellId, pin: TilePin) -> Option<NetId> {
    ctx.design
        .cell(cell)
        .port_net(ctx.device().pin_port(ctx, cell, pin.pin))
}

/// Whether the cells on two sharing pins agree on the wire. A pair of logical LUT inputs
/// always does, since the LUT pair rule decides it. Two pins of one cell, such as the read and the
/// write address of a memory in the last LUT of a site, agree if one of them is open.
fn agree(ctx: &Context, (cell, pin): (CellId, TilePin), other: (CellId, TilePin)) -> bool {
    let both_logical = [pin, other.1]
        .iter()
        .all(|pin| pin.role == Some(LutRole::LogicalInput));
    let nets = [(cell, pin), other].map(|(cell, pin)| pin_net(ctx, cell, pin));
    both_logical
        || !claims(ctx, other.0, other.1)
        || nets[0] == nets[1]
        || cell == other.0 && nets.contains(&None)
}

/// The rule for the slot of the LUT `cell` on `bel`.
fn slot_is_valid(ctx: &Context, cell: CellId, bel: BelId) -> bool {
    let device = ctx.device();
    let Some(site) = device.lut_bel(ctx.chipdb(), bel) else {
        return true;
    };
    let ports = device.ports_of(site);
    let partner = site
        .pair
        .as_ref()
        .and_then(|pair| ctx.conflicting_bel_cell(BelId::new(bel.tile(), pair.partner)));
    let (wide, narrow) = match site.is_narrow() {
        true => (partner, Some(cell)),
        false => (Some(cell), partner),
    };
    let design = &ctx.design;
    let fractured = narrow.is_some_and(|narrow| ports.is_fractured(design.cell(narrow)));
    let wide = wide.map(|wide| ports.tags(design.cell(wide), fractured));
    let narrow = narrow.map(|narrow| ports.tags(design.cell(narrow), false));
    pair_is_valid(
        wide.as_ref(),
        narrow.as_ref(),
        ports.inputs().len() - 1,
        site.takes_memory,
    )
}

struct SharedWireRules {
    tile_types: Vec<Vec<BelRule>>,
}

impl SharedWireRules {
    fn new(ctx: &Context) -> Self {
        let tile_types = (0..ctx.chipdb().num_tile_types() as i32)
            .map(|tile_type| tile_type_rules(ctx, tile_type))
            .collect();
        Self { tile_types }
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
        let pair_ok = slot_is_valid(ctx, cell, bel);
        let mut claimed = rule
            .shared
            .iter()
            .filter(|shared| claims(ctx, cell, shared.pin));
        pins_exist
            && pair_ok
            && claimed.all(|shared| {
                shared.sharers.iter().all(|&sharer| {
                    bound(sharer.bel)
                        .is_none_or(|other| agree(ctx, (cell, shared.pin), (other, sharer)))
                })
            })
    }
}

fn tile_type_rules(ctx: &Context, tile_type: i32) -> Vec<BelRule> {
    let bels = ctx.chipdb().tile_type_by_index(tile_type).bels.get();
    let tile = TileBels { ctx, bels };
    let mut rules: Vec<BelRule> = (0..bels.len() as i32)
        .map(|bel| BelRule::new(tile, bel))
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
