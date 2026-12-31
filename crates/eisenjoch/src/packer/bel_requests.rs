//! The BELs that the netlist chooses for its cells: `BEL="X0Y14.B"` attributes and bindings from
//! before the packer. Packing changes the cells, so they get their BELs after it.

use std::collections::BTreeMap;

use super::logic_cells::Sources;
use super::{BindingFault, PackerError};
use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::{CellId, Property};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BelRequest {
    pub bel: BelId,
    pub strength: PlaceStrength,
}

pub(super) type BelRequests = BTreeMap<CellId, BelRequest>;

fn illegal_binding(ctx: &Context, cell: CellId, bel: BelId, fault: BindingFault) -> PackerError {
    PackerError::IllegalBinding {
        cell: ctx.cell(cell).name().to_owned(),
        bel: ctx.bel_location(bel).to_string(),
        fault,
    }
}

fn find_bel_attribute(ctx: &Context, cell: CellId, location: &str) -> Result<BelId, PackerError> {
    let cell_name = ctx.cell(cell).name();
    let (tile, bel_name) = location.split_once('.').ok_or_else(|| {
        PackerError::Generic(format!(
            "Cell {cell_name} has BEL attribute '{location}'. Write it as <tile>.<bel>, for example X0Y14.B."
        ))
    })?;
    let chipdb = ctx.chipdb();
    chipdb
        .bels()
        .find(|&bel| chipdb.tile_name(bel.tile()) == tile && chipdb.bel_name(bel) == bel_name)
        .ok_or_else(|| {
            PackerError::Generic(format!(
                "Cell {cell_name} names BEL {location}, which the chipdb does not have."
            ))
        })
}

/// Collect the binding of each cell that packing changes and, where the pads of the device have a
/// name only, each `BEL` attribute. The cells leave their BELs until packing ends.
///
/// Fails on a malformed or unknown BEL attribute, an attribute that names a BEL other than the
/// cell's binding, or a BEL whose type is not the type the cell packs to.
pub(super) fn take(ctx: &mut Context, sources: &Sources<'_>) -> Result<BelRequests, PackerError> {
    let named_by_attribute = ctx.pads_have_a_name_only()?;
    let bel_attr = ctx.id("BEL");
    let candidates: Vec<(CellId, Option<String>, Option<BelRequest>)> = ctx
        .design
        .iter_alive_cells()
        .filter_map(|(id, cell)| {
            let attr = cell.attrs.get(&bel_attr).filter(|_| named_by_attribute);
            let repacked = sources.changes(ctx.name_of(cell.cell_type));
            let bound = cell
                .bel
                .filter(|_| repacked || attr.is_some())
                .map(|bel| BelRequest {
                    bel,
                    strength: cell.bel_strength,
                });
            (attr.is_some() || bound.is_some()).then_some((id, attr.map(Property::as_str), bound))
        })
        .collect();
    let mut requests = BelRequests::new();
    for (cell, attr, bound) in candidates {
        let request = match attr {
            Some(location) => {
                let bel = find_bel_attribute(ctx, cell, &location)?;
                match bound {
                    Some(bound) if bound.bel != bel => {
                        let fault =
                            BindingFault::AlreadyBound(ctx.bel_location(bound.bel).to_string());
                        return Err(illegal_binding(ctx, cell, bel, fault));
                    }
                    Some(bound) => bound,
                    None => BelRequest {
                        bel,
                        strength: PlaceStrength::User,
                    },
                }
            }
            None => bound.expect("collected for its attribute or its binding"),
        };
        let packed = sources.packed_type(ctx.cell(cell).cell_type());
        let bel_type = ctx.chipdb().bel_type(request.bel);
        if bel_type != packed {
            let fault = BindingFault::TypeMismatch {
                bel_type: bel_type.to_owned(),
                packed_type: packed.to_owned(),
            };
            return Err(illegal_binding(ctx, cell, request.bel, fault));
        }
        requests.insert(cell, request);
    }
    for (&cell, request) in &requests {
        if ctx.design.cell(cell).bel.is_some() {
            ctx.unbind_bel(request.bel);
        }
    }
    Ok(requests)
}

/// Bind every surviving cell to its requested BEL.
///
/// Fails when another cell already holds the BEL, such as two cells that request one BEL.
pub(super) fn bind(ctx: &mut Context, requests: BelRequests) -> Result<(), PackerError> {
    for (cell, request) in requests {
        if let Some(holder) = ctx.conflicting_bel_cell(request.bel) {
            let holder = ctx.cell(holder).name().to_owned();
            let fault = BindingFault::Occupied(holder);
            return Err(illegal_binding(ctx, cell, request.bel, fault));
        }
        assert!(
            ctx.bind_bel(request.bel, cell, request.strength),
            "a free chipdb BEL accepts the binding"
        );
    }
    Ok(())
}
