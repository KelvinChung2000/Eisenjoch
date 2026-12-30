//! A tile rule for settings that several BELs share, such as the edge of a slice clock. The
//! attribute `MODE_<pin>` of a cell names the setting that its pin needs, and cells on pins of
//! one wire need the same one. `TILE_MODE` does this for all cells of a tile.

use rustc_hash::FxHashMap;

use super::Context;
use crate::chipdb::BelId;
use crate::common::IdString;

const PIN_MODE: &str = "MODE_";
const TILE_MODE: &str = "TILE_MODE";

/// A pin with a mode, and the pins of the other BELs on its wire. A BEL is its place in the tile.
struct SharedPin {
    mode: IdString,
    sharers: Vec<(i32, IdString)>,
}

pub struct ModeRules {
    /// By tile type and by the place of the BEL in it.
    pins: FxHashMap<(i32, i32), Vec<SharedPin>>,
    tile_mode: IdString,
}

impl ModeRules {
    /// Reads the modes that the cells alive now have.
    pub fn new(ctx: &Context) -> Self {
        let cells = ctx.design.iter_alive_cells();
        let names = cells.flat_map(|(_, cell)| cell.attrs.keys().copied());
        let modes =
            names.filter_map(|name| Some((ctx.name_of(name).strip_prefix(PIN_MODE)?, name)));
        let modes: FxHashMap<&str, IdString> = modes.collect();
        let mut pins: FxHashMap<(i32, i32), Vec<SharedPin>> = FxHashMap::default();
        let chipdb = ctx.chipdb();
        let tile_types = 0..chipdb.num_tile_types() as i32;
        for tile_type in tile_types.filter(|_| !modes.is_empty()) {
            for (_wire, wire_pins) in chipdb.shared_wires_in_tile_type(tile_type) {
                let named = wire_pins.iter().filter_map(|&(bel, pin)| {
                    let mode = modes.get(chipdb.constid_str(pin)?)?;
                    Some((bel, *mode))
                });
                let named: Vec<(i32, IdString)> = named.collect();
                for &(bel, mode) in &named {
                    let sharers = named.iter().copied().filter(|&(other, _)| other != bel);
                    let sharers: Vec<_> = sharers.collect();
                    if !sharers.is_empty() {
                        let pins = pins.entry((tile_type, bel)).or_default();
                        pins.push(SharedPin { mode, sharers });
                    }
                }
            }
        }
        Self {
            pins,
            tile_mode: ctx.id(TILE_MODE),
        }
    }

    /// Whether the cell on `bel` has the modes of the cells that share its wires or its tile. A
    /// cell that does not name a mode takes any.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let tile = bel.tile();
        let place = (ctx.chipdb().tile_type_index(tile), bel.index());
        let mut pins = self.pins.get(&place).into_iter().flatten();
        let all = 0..ctx.chipdb().tile_type(tile).bels.get().len() as i32;
        agree(
            ctx,
            bel,
            self.tile_mode,
            all.map(|bel| (bel, self.tile_mode)),
        ) && pins.all(|pin| agree(ctx, bel, pin.mode, pin.sharers.iter().copied()))
    }
}

/// Whether each cell on `others` that names its mode has the mode `name` of the cell on `bel`.
fn agree(
    ctx: &Context,
    bel: BelId,
    name: IdString,
    mut others: impl Iterator<Item = (i32, IdString)>,
) -> bool {
    let mode = |bel: BelId, name: IdString| {
        let cell = ctx.conflicting_bel_cell(bel)?;
        ctx.design.cell(cell).attrs.get(&name)
    };
    mode(bel, name).is_none_or(|own| {
        others.all(|(other, name)| {
            mode(BelId::new(bel.tile(), other), name).is_none_or(|other| other == own)
        })
    })
}
