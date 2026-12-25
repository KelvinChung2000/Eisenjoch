use std::path::Path;

use crate::chipdb::{PipId, WireId};
use crate::context::Context;
use crate::netlist::{CellInfo, NetInfo};

use super::types::{
    CellPlacement, CellSig, Checkpoint, CheckpointError, DesignFingerprint, NetRoute, NetSig,
    CHECKPOINT_VERSION,
};

pub fn save(ctx: &Context, path: &Path) -> Result<(), CheckpointError> {
    build_checkpoint(ctx).save_to_file(path)
}

pub fn build_checkpoint(ctx: &Context) -> Checkpoint {
    Checkpoint {
        version: CHECKPOINT_VERSION,
        placements: ctx
            .design
            .iter_alive_cells()
            .filter_map(|(_, cell)| placement(ctx, cell))
            .collect(),
        routes: ctx
            .design
            .iter_alive_nets()
            .filter(|(_, net)| !net.wires.is_empty())
            .map(|(_, net)| route(ctx, net))
            .collect(),
        fingerprint: fingerprint(ctx),
    }
}

fn placement(ctx: &Context, cell: &CellInfo) -> Option<CellPlacement> {
    let bel = cell.bel?;
    let chipdb = ctx.chipdb();
    Some(CellPlacement {
        cell_name: ctx.name_of(cell.name).to_owned(),
        cell_type: ctx.name_of(cell.cell_type).to_owned(),
        bel_tile: bel.tile(),
        bel_index: bel.index(),
        bel_name: chipdb.bel_name(bel).to_owned(),
        tile_name: chipdb.tile_name(bel.tile()),
        tile_type: chipdb.tile_type_name(bel.tile()).to_owned(),
        strength: cell.bel_strength as u8,
    })
}

fn route(ctx: &Context, net: &NetInfo) -> NetRoute {
    let mut route = NetRoute {
        net_name: ctx.name_of(net.name).to_owned(),
        source_wire_tile: 0,
        source_wire_index: 0,
        source_wire_name: String::new(),
        pips: Vec::new(),
        pip_names: Vec::new(),
    };
    for (&wire, binding) in &net.wires {
        if let Some(pip) = binding.pip {
            route.pips.push((pip.tile(), pip.index()));
            route.pip_names.push(pip_name(ctx, pip));
        } else {
            route.source_wire_tile = wire.tile();
            route.source_wire_index = wire.index();
            route.source_wire_name = wire_name(ctx, wire);
        }
    }
    route
}

fn wire_name(ctx: &Context, wire: WireId) -> String {
    let chipdb = ctx.chipdb();
    format!(
        "{}/{}",
        chipdb.tile_name(wire.tile()),
        chipdb.wire_name(wire)
    )
}

fn pip_name(ctx: &Context, pip: PipId) -> String {
    let chipdb = ctx.chipdb();
    format!(
        "{}/{}.{}",
        chipdb.tile_name(pip.tile()),
        chipdb.wire_name(chipdb.pip_dst_wire(pip)),
        chipdb.wire_name(chipdb.pip_src_wire(pip)),
    )
}

/// The signature of every alive cell and net, sorted by name.
pub(super) fn fingerprint(ctx: &Context) -> DesignFingerprint {
    let mut cell_signatures: Vec<CellSig> = ctx
        .design
        .iter_alive_cells()
        .map(|(_, cell)| CellSig {
            name: ctx.name_of(cell.name).to_owned(),
            cell_type: ctx.name_of(cell.cell_type).to_owned(),
            port_count: cell.num_ports(),
        })
        .collect();
    cell_signatures.sort_by(|a, b| a.name.cmp(&b.name));

    let mut net_signatures: Vec<NetSig> = ctx
        .design
        .iter_alive_nets()
        .map(|(_, net)| {
            let (driver_cell, driver_port) = net
                .driver()
                .filter(|pin| pin.is_valid())
                .map(|pin| (ctx.cell(pin.cell).name(), ctx.name_of(pin.port)))
                .unwrap_or_default();
            NetSig {
                name: ctx.name_of(net.name).to_owned(),
                driver_cell: driver_cell.to_owned(),
                driver_port: driver_port.to_owned(),
                user_count: net.num_users(),
            }
        })
        .collect();
    net_signatures.sort_by(|a, b| a.name.cmp(&b.name));

    DesignFingerprint {
        cell_signatures,
        net_signatures,
    }
}
