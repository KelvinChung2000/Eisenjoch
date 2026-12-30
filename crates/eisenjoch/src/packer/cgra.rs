//! Packing for FABulous CGRA fabrics. Yosys names the one bit of a 1-bit port
//! `P`, but the chipdb names every bit of a bus BEL pin `P[i]`, so a `WIDTH=1`
//! cell on a bus BEL takes `P[0]`.

use super::helpers::rename_connected_port;
use super::PackerError;
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, NetId};

/// Rename each cell port `P` to `P[0]` where the BELs of the cell's type have
/// no pin `P` but have pin `P[0]`. Needs the BEL buckets populated.
pub fn index_single_bit_ports(ctx: &mut Context) {
    let renames = single_bit_port_renames(ctx);
    for (cell, port, indexed) in renames {
        rename_connected_port(ctx, cell, port, indexed);
    }
}

fn single_bit_port_renames(ctx: &Context) -> Vec<(CellId, IdString, IdString)> {
    ctx.design
        .iter_alive_cells()
        .flat_map(|(cell, info)| {
            let bel = ctx
                .bels_valid_for_cell_type(info.cell_type)
                .first()
                .copied();
            bel.into_iter().flat_map(move |bel| {
                info.ports().keys().filter_map(move |&port| {
                    let has_pin = |pin: IdString| ctx.bel(bel).pin_wire(pin).is_some();
                    let indexed = ctx.id(&format!("{}[0]", ctx.name_of(port)));
                    (!has_pin(port) && has_pin(indexed)).then_some((cell, port, indexed))
                })
            })
        })
        .collect()
}

/// Errors on the first port of a placeable cell that shares a net with another
/// cell but has no pin on the BELs of the cell's type.
pub fn check_bel_pins(ctx: &Context) -> Result<(), PackerError> {
    for (cell, info) in ctx.design.iter_alive_cells() {
        let Some(&bel) = ctx.bels_valid_for_cell_type(info.cell_type).first() else {
            continue;
        };
        let missing = info.ports().iter().find(|(&port, data)| {
            data.net()
                .is_some_and(|net| net_reaches_another_cell(ctx, net, cell))
                && ctx.bel(bel).pin_wire(port).is_none()
        });
        if let Some((&port, _)) = missing {
            return Err(PackerError::MissingBelPin {
                cell: ctx.cell(cell).name().to_owned(),
                port: ctx.name_of(port).to_owned(),
                bel_type: ctx.chipdb().bel_type(bel).to_owned(),
            });
        }
    }
    Ok(())
}

fn net_reaches_another_cell(ctx: &Context, net: NetId, cell: CellId) -> bool {
    let net = ctx.net(net);
    net.driver()
        .into_iter()
        .chain(net.connected_users())
        .any(|end| end.cell != cell)
}
