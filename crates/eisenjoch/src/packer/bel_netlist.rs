//! What the map from library cells to BELs leaves to the packer, given by attributes that the
//! map puts on its cells: the BEL types that a cell fits and the feed-through cells.

use rustc_hash::{FxHashMap, FxHashSet};

use super::helpers::{connect_port, disconnect_port, rename_connected_port};
use super::PackerError;
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, CellPin, NetId, PortType, Property};

/// The BEL types that hold the cell, the one to prefer first, with spaces between them.
const BEL_TYPES: &str = "BEL_TYPES";
/// The output of the cell is its input. It stands in front of an input with a dedicated
/// connection, for a driver that is not at the other end of the connection.
const FEED_THROUGH: &str = "FEED_THROUGH";
const SOURCE: &str = "src";
/// The chipdb's pin direction encoding.
const PIN_DIR_INOUT: i32 = 2;

/// Give each cell with [`BEL_TYPES`] the first of its types that the device has.
pub(super) fn choose_bel_types(ctx: &mut Context) -> Result<(), PackerError> {
    let attribute = ctx.id(BEL_TYPES);
    let cells = ctx.design.iter_alive_cells();
    let cells = cells.filter_map(|(cell, info)| Some((cell, info.attrs.get(&attribute)?.as_str())));
    let cells: Vec<(CellId, String)> = cells.collect();
    for (cell, types) in cells {
        let mut types_of_device = types
            .split_whitespace()
            .map(|name| ctx.id(name))
            .filter(|&bel_type| ctx.has_bel_type(bel_type));
        let Some(bel_type) = types_of_device.next() else {
            return Err(PackerError::NoBelType {
                cell: ctx.cell(cell).name().to_owned(),
                types,
            });
        };
        ctx.design.cell_edit(cell).set_type(bel_type);
    }
    Ok(())
}

/// Fails for a cell whose type no BEL has.
pub(super) fn check_bel_types(ctx: &Context) -> Result<(), PackerError> {
    let mut cells = ctx.design.iter_alive_cells();
    match cells.find(|(_, info)| !ctx.has_bel_type(info.cell_type)) {
        None => Ok(()),
        Some((cell, _)) => Err(PackerError::NoBelType {
            cell: ctx.cell(cell).name().to_owned(),
            types: ctx.cell(cell).cell_type().to_owned(),
        }),
    }
}

/// Give each bit of a bus, such as `A[3]`, the name of its BEL pin, such as `A3`.
pub(super) fn name_bus_pins(ctx: &mut Context) {
    let mut pins: FxHashMap<IdString, FxHashSet<i32>> = FxHashMap::default();
    let mut renamed = Vec::new();
    for (cell, info) in ctx.design.iter_alive_cells() {
        for &port in info.ports().keys() {
            let name = ctx.name_of(port);
            let bit = name.strip_suffix(']').and_then(|name| name.split_once('['));
            let Some((bus, bit)) = bit else {
                continue;
            };
            let pin = ctx.id(&format!("{bus}{bit}"));
            let pins = pins.entry(info.cell_type);
            if pins
                .or_insert_with_key(|&bel_type| pins_of(ctx, bel_type))
                .contains(&pin.index())
            {
                renamed.push((cell, port, pin));
            }
        }
    }
    for (cell, port, pin) in renamed {
        rename_connected_port(ctx, cell, port, pin);
    }
}

fn pins_of(ctx: &Context, bel_type: IdString) -> FxHashSet<i32> {
    let bels = ctx.bels_valid_for_cell_type(bel_type);
    let pins = bels
        .first()
        .map(|&bel| ctx.chipdb().bel_info(bel).pins.get());
    pins.into_iter().flatten().map(|pin| pin.name()).collect()
}

/// Without a package, take the only one that the device has. Fails if a pad has no place yet
/// and there are several packages.
pub(super) fn choose_package(ctx: &mut Context) -> Result<(), PackerError> {
    let place = ctx.id("BEL");
    let two_way = two_way_pins(ctx);
    let has_free_pad = ctx.design.iter_alive_cells().any(|(_, info)| {
        let mut ports = info.ports().keys();
        !info.attrs.contains_key(&place)
            && ports.any(|&port| two_way.contains(&(info.cell_type, port)))
    });
    if !has_free_pad || ctx.has_package() {
        return Ok(());
    }
    let names: Vec<String> = ctx.package_names().map(str::to_owned).collect();
    match names.as_slice() {
        [] => Ok(()),
        [only] => Ok(ctx.set_package(only)?),
        several => Err(PackerError::ChoosePackage(several.join(", "))),
    }
}

/// Give each two-way pin of a pad its direction, which the netlist cannot state.
pub(super) fn direct_pads(ctx: &mut Context) {
    let two_way = two_way_pins(ctx);
    let is_two_way = |pin: &CellPin| {
        let cell_type = ctx.design.cell(pin.cell).cell_type;
        two_way.contains(&(cell_type, pin.port))
    };
    let pads: Vec<CellPin> = pins_with(ctx, PortType::In).filter(is_two_way).collect();
    for pad in pads {
        ctx.design.cell_edit(pad.cell).make_two_way(pad.port);
    }
    drive_from_pads(ctx);
}

/// Let the pad drive each net that enters the device, which has no other driver.
pub(super) fn drive_from_pads(ctx: &mut Context) {
    let pads: Vec<CellPin> = pins_with(ctx, PortType::InOut).collect();
    for pad in pads {
        let net = ctx.design.cell(pad.cell).port_net(pad.port);
        if let Some(net) = net.filter(|&net| ctx.design.net(net).driver().is_none()) {
            disconnect_port(ctx, pad.cell, pad.port);
            connect_port(ctx, pad.cell, pad.port, net);
        }
    }
}

fn pins_with(ctx: &Context, port_type: PortType) -> impl Iterator<Item = CellPin> + '_ {
    let cells = ctx.design.iter_alive_cells();
    cells.flat_map(move |(cell, info)| {
        let ports = info.ports().iter();
        let ports = ports.filter(move |(_, port)| port.port_type() == port_type);
        ports.map(move |(&port, _)| CellPin::new(cell, port))
    })
}

/// Each cell type of the design with each pin that is two-way on a BEL of that type.
fn two_way_pins(ctx: &Context) -> FxHashSet<(IdString, IdString)> {
    let chipdb = ctx.chipdb();
    let cells = ctx.design.iter_alive_cells();
    let cell_types: FxHashSet<IdString> = cells.map(|(_, info)| info.cell_type).collect();
    let mut two_way = FxHashSet::default();
    for cell_type in cell_types {
        for &bel in ctx.bels_valid_for_cell_type(cell_type).iter() {
            let pins = chipdb.bel_info(bel).pins.get().iter();
            let pins = pins.filter(|pin| pin.dir() == PIN_DIR_INOUT);
            two_way.extend(pins.map(|pin| (cell_type, IdString(pin.name()))));
        }
    }
    two_way
}

/// Remove each feed-through whose driver is a cell of the same type and the same attributes,
/// which can then take its place. One driver takes one place. Returns the number removed.
pub(super) fn remove_feed_throughs(ctx: &mut Context) -> usize {
    let attribute = ctx.id(FEED_THROUGH);
    let cells = ctx.design.iter_alive_cells();
    let cells = cells.filter(|(_, info)| info.attrs.contains_key(&attribute));
    let cells: Vec<CellId> = cells.map(|(cell, _)| cell).collect();
    let mut taken = FxHashSet::default();
    let mut removed = 0;
    for cell in cells {
        let Some((input, output)) = ends(ctx, cell) else {
            continue;
        };
        let source = ctx.design.net(input).driver();
        let Some(source) = source.filter(|&source| replaces(ctx, source, cell, output)) else {
            continue;
        };
        if taken.insert(source.cell) {
            bypass(ctx, cell, input, output);
            removed += 1;
        }
    }
    removed
}

/// The net of the only connected input, and the only output with its net.
fn ends(ctx: &Context, cell: CellId) -> Option<(NetId, (IdString, NetId))> {
    let ports = ctx.design.cell(cell).ports();
    let connected = |port_type: PortType| {
        let ports = ports
            .iter()
            .filter(move |(_, port)| port.port_type() == port_type);
        let mut ports = ports.filter_map(|(&port, data)| Some((port, data.net()?)));
        ports.next().filter(|_| ports.next().is_none())
    };
    let (_, input) = connected(PortType::In)?;
    Some((input, connected(PortType::Out)?))
}

fn replaces(ctx: &Context, source: CellPin, cell: CellId, output: (IdString, NetId)) -> bool {
    let attributes = |cell: CellId| {
        let attributes = ctx.design.cell(cell).attrs.iter();
        let names_place = |name| [FEED_THROUGH, SOURCE].contains(&ctx.name_of(name));
        let attributes = attributes.filter(move |(&name, _)| !names_place(name));
        attributes.collect::<Vec<_>>()
    };
    let (own, other) = (attributes(cell), attributes(source.cell));
    let marks = |cell: CellId| {
        ctx.design
            .cell(cell)
            .attrs
            .contains_key(&ctx.id(FEED_THROUGH))
    };
    source.port == output.0
        && ctx.design.cell(source.cell).cell_type == ctx.design.cell(cell).cell_type
        && !marks(source.cell)
        && own.len() == other.len()
        && own
            .iter()
            .all(|entry: &(&IdString, &Property)| other.contains(entry))
}

fn bypass(ctx: &mut Context, cell: CellId, input: NetId, (_, output): (IdString, NetId)) {
    let users: Vec<CellPin> = ctx.net(output).connected_users().collect();
    for user in users {
        disconnect_port(ctx, user.cell, user.port);
        connect_port(ctx, user.cell, user.port, input);
    }
    let ports: Vec<_> = ctx.design.cell(cell).ports().keys().copied().collect();
    for port in ports {
        disconnect_port(ctx, cell, port);
    }
    ctx.design.cell_edit(cell).mark_dead();
}
