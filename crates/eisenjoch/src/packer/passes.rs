//! Architecture-generic packing passes: constant drivers, IO and BUFG.

use super::helpers::{connect_port, disconnect_port, join_cluster, start_cluster, ClusterOffset};
use super::{GND_NET, VCC_NET};
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::{CellId, CellPin, NetId, PortType};

const GENERIC_OUT_PORT: &str = "Y";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellTypePort {
    pub cell_type: IdString,
    pub port: IdString,
}

impl CellTypePort {
    pub fn new(cell_type: IdString, port: IdString) -> Self {
        Self { cell_type, port }
    }

    fn matches(self, ctx: &Context, pin: CellPin) -> bool {
        self == Self::new(ctx.design.cell(pin.cell).cell_type, pin.port)
    }
}

/// The BEL type and output pin that drive one constant.
#[derive(Clone, Copy)]
struct ConstantDriver {
    cell_type: IdString,
    out_port: IdString,
}

/// Ensure the `$PACKER_GND`/`$PACKER_VCC` driver cells and their `_NET` nets exist, each bound to
/// a BEL through which the router resolves its output wire. Idempotent. Reads the BEL buckets.
pub fn pack_constants(ctx: &mut Context) {
    let drivers = [
        constant_driver(
            ctx,
            &[("GND_DRV", "GND"), ("GND_DRV", "O"), ("PSEUDO_GND", "Y")],
            "GND",
        ),
        constant_driver(
            ctx,
            &[("VCC_DRV", "VCC"), ("VCC_DRV", "O"), ("PSEUDO_VCC", "Y")],
            "VCC",
        ),
    ];
    let cells = [("$PACKER_GND", GND_NET), ("$PACKER_VCC", VCC_NET)];
    let mut placeable = Vec::with_capacity(drivers.len());
    for ((cell_name, net_name), driver) in cells.into_iter().zip(drivers) {
        let cell_name = ctx.id(cell_name);
        let net_name = ctx.id(net_name);
        let net = match ctx.design.net_by_name(net_name) {
            Some(net) => net,
            None => ctx.design.add_net(net_name),
        };
        let cell = match ctx.design.cell_by_name(cell_name) {
            Some(cell) => {
                retype_constant_driver(ctx, cell, net, driver);
                cell
            }
            None => add_constant_driver(ctx, cell_name, net, driver),
        };
        placeable.push((cell, driver.cell_type));
    }
    for (cell, bel_type) in placeable {
        bind_to_first_available_bel(ctx, cell, bel_type);
    }
}

/// The first `(bel type, output pin)` the chipdb has, else `generic` with pin `Y`.
/// The FABulous LUT generator names the constant pin `GND`/`VCC`, the CGRA one `O`.
fn constant_driver(ctx: &Context, candidates: &[(&str, &str)], generic: &str) -> ConstantDriver {
    let named = |&(bel_type, pin): &(&str, &str)| ConstantDriver {
        cell_type: ctx.id(bel_type),
        out_port: ctx.id(pin),
    };
    candidates
        .iter()
        .map(named)
        .find(|driver| {
            ctx.has_bel_type(driver.cell_type)
                && ctx
                    .bels_valid_for_cell_type(driver.cell_type)
                    .first()
                    .is_some_and(|&bel| ctx.bel(bel).pin_wire(driver.out_port).is_some())
        })
        .unwrap_or_else(|| named(&(generic, GENERIC_OUT_PORT)))
}

fn retype_constant_driver(ctx: &mut Context, cell: CellId, net: NetId, driver: ConstantDriver) {
    let generic_port = ctx.id(GENERIC_OUT_PORT);
    ctx.design.cell_edit(cell).set_type(driver.cell_type);
    if driver.out_port != generic_port {
        ctx.design
            .cell_edit(cell)
            .rename_port(generic_port, driver.out_port);
        ctx.design.net_edit(net).set_driver(cell, driver.out_port);
    }
}

fn add_constant_driver(
    ctx: &mut Context,
    name: IdString,
    net: NetId,
    driver: ConstantDriver,
) -> CellId {
    let cell = ctx.design.add_cell(name, driver.cell_type);
    ctx.design
        .cell_edit(cell)
        .add_port(driver.out_port, PortType::Out);
    connect_port(ctx, cell, driver.out_port, net);
    cell
}

/// Retype `$nextpnr_IBUF`/`OBUF`/`IOBUF` pseudo-cells as `IOB`.
pub fn pack_io(ctx: &mut Context) {
    let buffers = nextpnr_iobs(ctx);
    let iob_type = ctx.id("IOB");
    for buffer in buffers {
        ctx.design.cell_edit(buffer).set_type(iob_type);
    }
}

/// Delete nextpnr's IO pseudo-cells when synthesis (`iopadmap`) already inserted
/// real buffers, where [`pack_io`] would double-book the IO site. Port of
/// upstream `HimbaechelHelpers::remove_nextpnr_iobs`, without its top-level
/// port-type check. Returns the number removed.
pub fn remove_nextpnr_iobs(ctx: &mut Context) -> usize {
    let ports = ["I", "O", "IO"].map(|port| ctx.id(port));
    let buffers = nextpnr_iobs(ctx);
    for &buffer in &buffers {
        for port in ports {
            let info = ctx.design.cell(buffer);
            let Some(net) = info.port_net(port) else {
                continue;
            };
            let other_drives = info.port_user_idx(port).is_none()
                && ctx.design.net(net).driver() != Some(CellPin::new(buffer, port));
            if other_drives {
                ctx.design.cell_edit(buffer).set_port_net(port, None, None);
            } else {
                disconnect_port(ctx, buffer, port);
            }
        }
        ctx.design.cell_edit(buffer).mark_dead();
    }
    buffers.len()
}

/// The alive `$nextpnr_IBUF`, `OBUF` and `IOBUF` pseudo-cells the frontend made for top-level ports.
pub fn nextpnr_iobs(ctx: &Context) -> Vec<CellId> {
    let types = ["$nextpnr_IBUF", "$nextpnr_OBUF", "$nextpnr_IOBUF"].map(|name| ctx.id(name));
    alive_cells_of(ctx, &types)
}

fn alive_cells_of(ctx: &Context, types: &[IdString]) -> Vec<CellId> {
    ctx.design
        .iter_alive_cells()
        .filter(|(_, cell)| types.contains(&cell.cell_type))
        .map(|(cell, _)| cell)
        .collect()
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
    let is_free = |ctx: &Context, cell: CellId| ctx.design.cell(cell).cluster.is_none();
    let cells: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .map(|(cell, _)| cell)
        .collect();
    let mut constrained = 0;
    for root in cells {
        if !is_free(ctx, root) {
            continue;
        }
        let Some(net) = driven_source_net(ctx, root, src_ports) else {
            continue;
        };
        let users: Vec<CellPin> = ctx.net(net).connected_users().collect();
        if !allow_fanout && users.len() > 1 {
            continue;
        }
        let Some(sink) = users.into_iter().find(|&user| {
            is_free(ctx, user.cell) && sink_ports.iter().any(|port| port.matches(ctx, user))
        }) else {
            continue;
        };
        start_cluster(ctx, root, 0, false);
        let offset = ClusterOffset {
            x: 0,
            y: 0,
            z: delta_z,
            abs_z: false,
        };
        join_cluster(ctx, root, sink.cell, offset);
        constrained += 1;
    }
    constrained
}

/// The net on the first of `cell`'s output ports listed in `src_ports`.
fn driven_source_net(ctx: &Context, cell: CellId, src_ports: &[CellTypePort]) -> Option<NetId> {
    let cell = ctx.design.cell(cell);
    src_ports
        .iter()
        .filter(|source| {
            source.cell_type == cell.cell_type && cell.port_type(source.port) == Some(PortType::Out)
        })
        .find_map(|source| cell.port_net(source.port))
}

/// Bind BUFG cells to BUFG BELs; Yosys `clkbufmap` already wired them.
pub fn pack_bufg(ctx: &mut Context) {
    let bufg_type = ctx.id("BUFG");
    for cell in alive_cells_of(ctx, &[bufg_type]) {
        bind_to_first_available_bel(ctx, cell, bufg_type);
    }
}

/// Leaves the cell unbound when no BEL of `bel_type` is free.
fn bind_to_first_available_bel(ctx: &mut Context, cell: CellId, bel_type: IdString) {
    if ctx.design.cell(cell).bel.is_some() {
        return;
    }
    let free = ctx
        .bels_for_bucket(bel_type)
        .find(|bel| bel.is_available())
        .map(|bel| bel.id());
    if let Some(bel) = free {
        ctx.bind_bel(bel, cell, PlaceStrength::Locked);
    }
}
