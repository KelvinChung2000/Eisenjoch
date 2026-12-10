//! Packing for FABulous CGRA fabrics. Yosys names the one bit of a 1-bit port
//! `P`, but the chipdb names every bit of a bus BEL pin `P[i]`, so a `WIDTH=1`
//! cell on a bus BEL takes `P[0]`.

use super::helpers::{connect_port, disconnect_port};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::CellId;

/// Rename each cell port `P` to `P[0]` where the BELs of the cell's type have
/// no pin `P` but have pin `P[0]`. Needs the BEL buckets populated.
pub fn index_single_bit_ports(ctx: &mut Context) {
    let renames = single_bit_port_renames(ctx);
    for (cell, port, indexed) in renames {
        let net = ctx.design.cell(cell).port_net(port);
        disconnect_port(ctx, cell, port);
        ctx.design.cell_edit(cell).rename_port(port, indexed);
        if let Some(net) = net {
            connect_port(ctx, cell, indexed, net);
        }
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
