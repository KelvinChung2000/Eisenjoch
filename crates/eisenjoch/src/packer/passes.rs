//! Architecture-generic packing passes: constant drivers, IO and BUFG.

use super::helpers::connect_port;
use super::PackerError;
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::{CellId, Cluster, NetId, PortType};

/// Ensure the `$PACKER_GND`/`$PACKER_VCC` driver cells and their `_NET` nets
/// exist. Idempotent.
pub fn pack_constants(ctx: &mut Context) -> Result<(), PackerError> {
    let default_out_port = ctx.id("Y");
    let (gnd_type, gnd_port) = constant_driver(
        ctx,
        &[("GND_DRV", "GND"), ("GND_DRV", "O"), ("PSEUDO_GND", "Y")],
        "GND",
    );
    let (vcc_type, vcc_port) = constant_driver(
        ctx,
        &[("VCC_DRV", "VCC"), ("VCC_DRV", "O"), ("PSEUDO_VCC", "Y")],
        "VCC",
    );

    let gnd_idx = ensure_const_driver(
        ctx,
        "$PACKER_GND",
        "$PACKER_GND_NET",
        gnd_type,
        gnd_port,
        default_out_port,
    );
    let vcc_idx = ensure_const_driver(
        ctx,
        "$PACKER_VCC",
        "$PACKER_VCC_NET",
        vcc_type,
        vcc_port,
        default_out_port,
    );

    // The router resolves their output wires through the bound BELs.
    bind_to_first_available_bel(ctx, gnd_idx, gnd_type);
    bind_to_first_available_bel(ctx, vcc_idx, vcc_type);

    Ok(())
}

/// The first `(bel type, output pin)` the chipdb has, else `generic` with pin `Y`.
/// The FABulous LUT generator names the constant pin `GND`/`VCC`, the CGRA one `O`.
fn constant_driver(
    ctx: &Context,
    candidates: &[(&str, &str)],
    generic: &str,
) -> (IdString, IdString) {
    candidates
        .iter()
        .map(|&(bel_type, pin)| (ctx.id(bel_type), ctx.id(pin)))
        .find(|&(bel_type, pin)| {
            ctx.has_bel_type(bel_type)
                && ctx
                    .bels_valid_for_cell_type(bel_type)
                    .first()
                    .is_some_and(|&bel| ctx.bel(bel).pin_wire(pin).is_some())
        })
        .unwrap_or_else(|| (ctx.id(generic), ctx.id("Y")))
}

/// Create the driver cell and net, or retype an existing cell and rename its `Y` port.
fn ensure_const_driver(
    ctx: &mut Context,
    cell_name: &str,
    net_name: &str,
    cell_type: IdString,
    out_port: IdString,
    default_out_port: IdString,
) -> CellId {
    let cell_name_id = ctx.id(cell_name);
    let net_name_id = ctx.id(net_name);

    let net_idx = ctx
        .design
        .net_by_name(net_name_id)
        .unwrap_or_else(|| ctx.design.add_net(net_name_id));

    if let Some(idx) = ctx.design.cell_by_name(cell_name_id) {
        ctx.design.cell_edit(idx).set_type(cell_type);
        if out_port != default_out_port {
            ctx.design
                .cell_edit(idx)
                .rename_port(default_out_port, out_port);
            ctx.design.net_edit(net_idx).set_driver(idx, out_port);
        }
        idx
    } else {
        let idx = ctx.design.add_cell(cell_name_id, cell_type);
        ctx.design.cell_edit(idx).add_port(out_port, PortType::Out);
        connect_port(ctx, idx, out_port, net_idx);
        idx
    }
}

/// Retype `$nextpnr_IBUF`/`OBUF`/`IOBUF` pseudo-cells as `IOB`.
pub fn pack_io(ctx: &mut Context) -> Result<(), PackerError> {
    let ibuf_type = ctx.id("$nextpnr_IBUF");
    let obuf_type = ctx.id("$nextpnr_OBUF");
    let iobuf_type = ctx.id("$nextpnr_IOBUF");
    let iob_type = ctx.id("IOB");

    let cells_to_remap: Vec<_> = ctx
        .design
        .iter_cell_indices()
        .filter(|&idx| {
            let cell = ctx.design.cell(idx);
            cell.alive
                && (cell.cell_type == ibuf_type
                    || cell.cell_type == obuf_type
                    || cell.cell_type == iobuf_type)
        })
        .collect();

    for idx in cells_to_remap {
        ctx.design.cell_edit(idx).set_type(iob_type);
    }

    Ok(())
}

/// Delete nextpnr's IO pseudo-cells when synthesis (`iopadmap`) already inserted
/// real buffers, where [`pack_io`] would double-book the IO site. Port of
/// upstream `HimbaechelHelpers::remove_nextpnr_iobs`, without its top-level
/// port-type check. Returns the number removed.
pub fn remove_nextpnr_iobs(ctx: &mut Context) -> Result<usize, PackerError> {
    let pseudo_ports = [ctx.id("I"), ctx.id("O"), ctx.id("IO")];
    let victims = nextpnr_iobs(ctx);

    for idx in &victims {
        for &port in &pseudo_ports {
            let cell = ctx.design.cell(*idx);
            let Some(net) = cell.port_net(port) else {
                continue;
            };
            let user_idx = cell.port_user_idx(port);
            let drives = ctx
                .design
                .net(net)
                .driver()
                .is_some_and(|d| d.cell == *idx && d.port == port);

            if drives {
                ctx.design.net_edit(net).clear_driver();
            } else if let Some(u) = user_idx {
                ctx.design.net_edit(net).disconnect_user(u as usize);
            }
            ctx.design.cell_edit(*idx).set_port_net(port, None, None);
        }
        ctx.design.cell_edit(*idx).mark_dead();
    }

    Ok(victims.len())
}

/// The alive `$nextpnr_IBUF`, `OBUF` and `IOBUF` pseudo-cells the frontend made for top-level ports.
pub fn nextpnr_iobs(ctx: &Context) -> Vec<CellId> {
    let pseudo_types = [
        ctx.id("$nextpnr_IBUF"),
        ctx.id("$nextpnr_OBUF"),
        ctx.id("$nextpnr_IOBUF"),
    ];
    ctx.design
        .iter_alive_cells()
        .filter(|(_, cell)| pseudo_types.contains(&cell.cell_type))
        .map(|(idx, _)| idx)
        .collect()
}

/// A (cell type, port) pair. Upstream's `CellTypePort`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CellTypePort {
    pub cell_type: IdString,
    pub port: IdString,
}

impl CellTypePort {
    pub fn new(cell_type: IdString, port: IdString) -> Self {
        Self { cell_type, port }
    }
}

/// Cluster driver-sink pairs at `delta_z` so site legality holds by
/// construction. Port of upstream `HimbaechelHelpers::constrain_cell_pairs`:
/// one sink per driver, clustered cells untouched, and without `allow_fanout`
/// a driver with more than one live user is skipped. Returns the pair count.
pub fn constrain_cell_pairs(
    ctx: &mut Context,
    src_ports: &[CellTypePort],
    sink_ports: &[CellTypePort],
    delta_z: i32,
    allow_fanout: bool,
) -> usize {
    let candidates: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| cell.cluster.is_none())
        .map(|(idx, _)| idx)
        .collect();

    let mut constrained = 0usize;
    for root in candidates {
        // A cell constrained as some earlier root's child is no longer free.
        if ctx.design.cell(root).cluster.is_some() {
            continue;
        }

        let Some(net) = driven_source_net(ctx, root, src_ports) else {
            continue;
        };

        // `users` keeps blanked slots after disconnect_user.
        let connected_users: Vec<_> = ctx
            .design
            .net(net)
            .users()
            .iter()
            .copied()
            .filter(|u| u.cell.is_some())
            .collect();
        if !allow_fanout && connected_users.len() > 1 {
            continue;
        }

        let Some(sink) = connected_users.into_iter().find(|u| {
            let sink_cell = ctx.design.cell(u.cell);
            sink_cell.cluster.is_none()
                && sink_ports
                    .iter()
                    .any(|p| p.cell_type == sink_cell.cell_type && p.port == u.port)
        }) else {
            continue;
        };

        ctx.design.cell_edit(root).set_cluster(Some(root));
        ctx.design.cell_edit(root).set_constraints(0, 0, 0, false);
        ctx.design.cell_edit(sink.cell).set_cluster(Some(root));
        ctx.design
            .cell_edit(sink.cell)
            .set_constraints(0, 0, delta_z, false);

        let cluster = ctx
            .design
            .clusters
            .entry(root)
            .or_insert_with(|| Cluster::new(root));
        cluster.members.push(sink.cell);
        cluster.constr_children.push(sink.cell);
        constrained += 1;
    }

    constrained
}

/// Bind BUFG cells to BUFG BELs; Yosys `clkbufmap` already wired them.
pub fn pack_bufg(ctx: &mut Context) -> Result<(), PackerError> {
    let bufg_type = ctx.id("BUFG");
    if !ctx.has_bel_type(bufg_type) {
        return Ok(());
    }

    let cells_to_bind: Vec<_> = ctx
        .design
        .iter_cell_indices()
        .filter(|&idx| {
            let cell = ctx.design.cell(idx);
            cell.alive && cell.cell_type == bufg_type
        })
        .collect();

    for idx in cells_to_bind {
        bind_to_first_available_bel(ctx, idx, bufg_type);
    }

    Ok(())
}

/// The net on the first of `cell`'s output ports listed in `src_ports`.
fn driven_source_net(ctx: &Context, cell_idx: CellId, src_ports: &[CellTypePort]) -> Option<NetId> {
    let cell = ctx.design.cell(cell_idx);
    src_ports
        .iter()
        .filter(|s| s.cell_type == cell.cell_type)
        .find_map(|s| {
            if cell.port_type(s.port) != Some(PortType::Out) {
                return None;
            }
            cell.port_net(s.port)
        })
}

/// Leaves the cell unbound when no BEL of `bel_type` is free.
fn bind_to_first_available_bel(ctx: &mut Context, cell_idx: CellId, bel_type: IdString) {
    if ctx.design.cell(cell_idx).bel.is_some() {
        return;
    }
    let bel = ctx
        .bels_for_bucket(bel_type)
        .find(|b| b.is_available())
        .map(|b| b.id());
    if let Some(bel) = bel {
        ctx.bind_bel(bel, cell_idx, PlaceStrength::Locked);
    }
}
