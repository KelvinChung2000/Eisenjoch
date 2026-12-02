//! Per-cell constraints and compatible tile types read from the chipdb, for
//! the packer's validators.

use crate::context::Context;
use crate::netlist::{CellId, NetId};

#[derive(Debug, Clone)]
pub enum ResourceConstraint {
    /// Every user of a shared wire must agree on its net.
    SharedWire {
        wire_index: i32,
        tile_type: i32,
        net: NetId,
        inverted: bool,
    },
}

#[derive(Debug, Default)]
pub struct CellTags {
    pub constraints: Vec<ResourceConstraint>,
    pub compatible_tile_types: Vec<i32>,
}

pub trait Extractor {
    fn extract(&self, ctx: &Context, cell: CellId, tags: &mut CellTags);
}

pub struct TileTypeExtractor;

impl Extractor for TileTypeExtractor {
    fn extract(&self, ctx: &Context, cell: CellId, tags: &mut CellTags) {
        let cell_type = ctx.design.cell(cell).cell_type;
        let type_str = ctx.name_of(cell_type);
        tags.compatible_tile_types = ctx.chipdb().compatible_tile_types_for_bel_type(type_str);
    }
}

pub struct SharedWireExtractor;

impl Extractor for SharedWireExtractor {
    fn extract(&self, ctx: &Context, cell: CellId, tags: &mut CellTags) {
        let cell_info = ctx.design.cell(cell);
        let chipdb = ctx.chipdb();

        for &tile_type_idx in &tags.compatible_tile_types {
            let shared = chipdb.shared_wires_in_tile_type(tile_type_idx);
            for (wire_idx, bel_pins) in &shared {
                for &(_bel_idx, pin_constid) in bel_pins {
                    let Some(pin_str) = chipdb.constid_str(pin_constid) else {
                        continue;
                    };
                    let pin_name = ctx.id(pin_str);

                    if let Some(net_idx) = cell_info.port_net(pin_name) {
                        let neg_key = ctx.id(&format!("NEG_{}", pin_str));
                        let inverted = cell_info
                            .params
                            .get(&neg_key)
                            .and_then(|p| p.as_int())
                            .is_some_and(|v| v != 0);
                        tags.constraints.push(ResourceConstraint::SharedWire {
                            wire_index: *wire_idx,
                            tile_type: tile_type_idx,
                            net: net_idx,
                            inverted,
                        });
                    }
                }
            }
        }
    }
}
