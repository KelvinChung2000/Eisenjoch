//! Packs the tables and registers of a netlist into the logic cells of the device, which its
//! device section lists with the cells that become one. A register merges into the logic cell
//! that alone drives its data input, holds no register yet and requests no other BEL, else into a
//! new one whose table passes the data on.

use rustc_hash::{FxHashMap, FxHashSet};

use super::bel_pins::bus_bit_pin;
use super::bel_requests::BelRequests;
use super::helpers::{connect_port, disconnect_port, rename_connected_port};
use super::{PackerError, GND_NET, VCC_NET};
use crate::chipdb::device_section::{
    ConfiguredCell, LogicCell, OptionalPin, RegisterCell, TableCell,
};
use crate::chipdb::{Direction, EveryArc, WireId};
use crate::common::IdString;
use crate::context::{Context, PinWireFault};
use crate::netlist::{CellId, CellPin, NetId, PortType, Property};

#[derive(Clone, Copy)]
enum Source<'a> {
    Table(&'a TableCell),
    Configured(&'a ConfiguredCell),
    Register(&'a RegisterCell),
}

/// The cell types that become a logic cell.
pub(super) struct Sources<'a> {
    logic_cells: &'a [LogicCell],
    by_type: FxHashMap<&'a str, (&'a LogicCell, Source<'a>)>,
}

impl<'a> Sources<'a> {
    pub(super) fn new(logic_cells: &'a [LogicCell]) -> Self {
        let sources = logic_cells.iter().flat_map(|logic| {
            let tables = logic.tables.iter();
            let configured = logic.configured.iter();
            let registers = logic.registers.iter();
            tables
                .map(|cell| (cell.cell_type.as_str(), Source::Table(cell)))
                .chain(configured.map(|cell| (cell.cell_type.as_str(), Source::Configured(cell))))
                .chain(registers.map(|cell| (cell.cell_type.as_str(), Source::Register(cell))))
                .map(move |(cell_type, source)| (cell_type, (logic, source)))
        });
        Self {
            logic_cells,
            by_type: sources.collect(),
        }
    }

    /// The type that a cell of `cell_type` has after packing.
    pub(super) fn packed_type<'b>(&'b self, cell_type: &'b str) -> &'b str {
        let source = self.by_type.get(cell_type);
        source.map_or(cell_type, |(logic, _)| &logic.bel_type)
    }

    /// Whether packing changes cells of `cell_type`.
    pub(super) fn changes(&self, cell_type: &str) -> bool {
        let packed = self.packed_type(cell_type);
        self.logic_cells.iter().any(|cell| cell.bel_type == packed)
    }
}

/// Make a logic cell of each cell that the device section lists as one. A merged cell inherits the
/// BEL that its register requests. Fails on a cell of a reserved type that no logic cell takes and
/// on a malformed parameter.
pub(super) fn pack(
    ctx: &mut Context,
    sources: &Sources<'_>,
    requests: &mut BelRequests,
) -> Result<(), PackerError> {
    let mut cells = Vec::new();
    for (id, cell) in ctx.design.iter_alive_cells() {
        let cell_type = ctx.name_of(cell.cell_type);
        if let Some(&(logic, source)) = sources.by_type.get(cell_type) {
            cells.push((id, logic, source));
            continue;
        }
        let is_reserved = |logic: &&LogicCell| {
            let prefix = logic.reserved_prefix.as_deref();
            prefix.is_some_and(|prefix| cell_type.starts_with(prefix))
        };
        if let Some(logic) = sources.logic_cells.iter().find(is_reserved) {
            return Err(PackerError::UnsupportedCellType(format!(
                "{cell_type} (cell {}) has no {} mapping",
                ctx.name_of(cell.name),
                logic.bel_type
            )));
        }
    }
    for &(cell, logic, source) in &cells {
        if let Source::Table(table) = source {
            retype_table(ctx, cell, logic, table)?;
        }
    }
    for &(cell, logic, source) in &cells {
        if let Source::Configured(configured) = source {
            adopt(ctx, cell, logic, configured)?;
        }
    }
    for &(cell, logic, source) in &cells {
        if let Source::Register(register) = source {
            merge_register(ctx, cell, logic, register, requests)?;
        }
    }
    Ok(())
}

/// Give each constant pin that no constant reaches by a PIP a logic cell of its own, whose table
/// holds the constant. Does nothing on a device without logic cells.
pub(super) fn drive_far_constants(
    ctx: &mut Context,
    logic_cells: &[LogicCell],
) -> Result<(), PackerError> {
    let Some(logic) = logic_cells.first() else {
        return Ok(());
    };
    for (net_name, bit) in [(GND_NET, "0"), (VCC_NET, "1")] {
        drive_far_users(ctx, logic, net_name, bit)?;
    }
    Ok(())
}

fn drive_far_users(
    ctx: &mut Context,
    logic: &LogicCell,
    net_name: &str,
    bit: &str,
) -> Result<(), PackerError> {
    let net = constant_net(ctx, net_name)?;
    let users: Vec<CellPin> = ctx.net(net).connected_users().collect();
    if users.is_empty() {
        return Ok(());
    }
    let const_id = driven_const_value(ctx, net)?;
    let far: Vec<CellPin> = users
        .into_iter()
        .filter(|&user| !reaches_constant_locally(ctx, user, const_id))
        .collect();
    let [table, output, bel_type] =
        [&logic.table, &logic.output, &logic.bel_type].map(|name| ctx.id(name));
    for (index, CellPin { cell, port }) in far.into_iter().enumerate() {
        let name = ctx.id(&format!("{net_name}$lc{index}"));
        let driver = ctx.design.add_cell(name, bel_type);
        let bits = Property::bit_vector(bit.repeat(table_bits(logic)));
        ctx.design
            .cell_edit(driver)
            .set_param(table, bits)
            .add_port(output, PortType::Out);
        let driven = format!("{net_name}$lc{index}${}", logic.output);
        let driven = ctx.design.add_net(ctx.id(&driven));
        connect_port(ctx, driver, output, driven);
        disconnect_port(ctx, cell, port);
        connect_port(ctx, cell, port, driven);
    }
    Ok(())
}

fn table_bits(logic: &LogicCell) -> usize {
    1 << logic.inputs.len()
}

fn driven_const_value(ctx: &Context, net: NetId) -> Result<i32, PackerError> {
    let net_name = ctx.name_of(ctx.design.net(net).name).to_owned();
    let driver =
        ctx.design.net(net).driver().ok_or_else(|| {
            PackerError::Generic(format!("Constant net {net_name} has no driver."))
        })?;
    let wire = ctx.cell_pin_wire(driver).map_err(|fault| {
        PackerError::Generic(match fault {
            PinWireFault::Unplaced => format!(
                "The driver of constant net {net_name} is unplaced. The chipdb needs a BEL that drives each constant."
            ),
            PinWireFault::NoWire => {
                format!("The driver of constant net {net_name} has no output wire.")
            }
        })
    })?;
    let chipdb = ctx.chipdb();
    match chipdb.wire_constant(wire) {
        0 => Err(PackerError::Generic(format!(
            "Constant net {net_name} is driven onto wire {}, which has no const_value.",
            chipdb.wire_name(wire)
        ))),
        value => Ok(chipdb.constid_canon(value)),
    }
}

fn reaches_constant_locally(ctx: &Context, pin: CellPin, const_id: i32) -> bool {
    let candidates: Vec<Option<WireId>> = match ctx.cell_pin_wire(pin) {
        Ok(wire) => vec![Some(wire)],
        Err(PinWireFault::NoWire) => vec![None],
        Err(PinWireFault::Unplaced) => ctx
            .bels_for_bucket(ctx.design.cell(pin.cell).cell_type)
            .map(|bel| bel.pin_wire(pin.port).map(|wire| wire.id()))
            .collect(),
    };
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    candidates.into_iter().all(|wire| {
        wire.is_some_and(|wire| {
            let mut drivers = graph.expand(Direction::Uphill, graph.node(wire), &EveryArc);
            drivers.any(|arc| {
                let source = chipdb.wire_constant(graph.wire(arc.node));
                chipdb.constid_canon(source) == const_id
            })
        })
    })
}

fn merge_register(
    ctx: &mut Context,
    cell: CellId,
    logic: &LogicCell,
    register: &RegisterCell,
    requests: &mut BelRequests,
) -> Result<(), PackerError> {
    let data = ctx.id(&register.data);
    let output = ctx.id(&logic.output);
    let name = ctx.design.cell(cell).name;
    let data_net = ctx.design.cell(cell).port_net(data).ok_or_else(|| {
        PackerError::Generic(format!(
            "Register {} has no {} net.",
            ctx.name_of(name),
            register.data
        ))
    })?;
    let request = requests.remove(&cell);
    let host =
        sole_driver(ctx, logic, data_net).filter(|host| match (requests.get(host), request) {
            (Some(host), Some(request)) => host.bel == request.bel,
            _ => true,
        });
    let merged = if let Some(host) = host {
        disconnect_port(ctx, host, output);
        disconnect_port(ctx, cell, data);
        let data_name = ctx.design.net(data_net).name;
        ctx.design.remove_net(data_name);
        host
    } else {
        let merged = ctx.id(&format!("{}$lc", ctx.name_of(name)));
        let bel_type = ctx.id(&logic.bel_type);
        let merged = ctx.design.add_cell(merged, bel_type);
        let first_input = ctx.id(&logic.inputs[0]);
        let passes_first_input = Property::bit_vector("10".repeat(table_bits(logic) / 2));
        let table = ctx.id(&logic.table);
        ctx.design
            .cell_edit(merged)
            .set_param(table, passes_first_input);
        move_port(
            ctx,
            CellPin::new(cell, data),
            CellPin::new(merged, first_input),
        );
        merged
    };
    if let Some(request) = request {
        requests.entry(merged).or_insert(request);
    }
    set_parameter(ctx, merged, &logic.register, true);
    for (port, pin) in &register.ports {
        let [port, pin] = [port, pin].map(|name| ctx.id(name));
        move_port(ctx, CellPin::new(cell, port), CellPin::new(merged, pin));
    }
    for (pin, high) in &register.ties {
        tie(ctx, merged, pin, *high)?;
    }
    for (parameter, high) in &register.settings {
        set_parameter(ctx, merged, parameter, *high);
    }
    ctx.design.remove_cell(name);
    Ok(())
}

/// The logic cell without a register whose output drives nothing but one user of `net`.
fn sole_driver(ctx: &Context, logic: &LogicCell, net: NetId) -> Option<CellId> {
    let driver = ctx.net(net).driver()?;
    let is_logic_cell = ctx.cell(driver.cell).cell_type() == logic.bel_type;
    let is_sole_output = ctx.name_of(driver.port) == logic.output && ctx.net(net).fanout() == 1;
    let is_free = !is_enabled(ctx, driver.cell, &logic.register);
    (is_logic_cell && is_sole_output && is_free).then_some(driver.cell)
}

fn is_enabled(ctx: &Context, cell: CellId, parameter: &str) -> bool {
    let params = &ctx.design.cell(cell).params;
    params.get(&ctx.id(parameter)).and_then(Property::as_int) == Some(1)
}

fn set_parameter(ctx: &mut Context, cell: CellId, parameter: &str, high: bool) {
    let parameter = ctx.id(parameter);
    let value = Property::bit_vector(if high { "1" } else { "0" });
    ctx.design.cell_edit(cell).set_param(parameter, value);
}

fn move_port(ctx: &mut Context, from: CellPin, to: CellPin) {
    let cell = ctx.design.cell(from.cell);
    let (Some(net), Some(port_type)) = (cell.port_net(from.port), cell.port_type(from.port)) else {
        return;
    };
    disconnect_port(ctx, from.cell, from.port);
    ctx.design.cell_edit(to.cell).add_port(to.port, port_type);
    connect_port(ctx, to.cell, to.port, net);
}

fn constant_net(ctx: &Context, net_name: &str) -> Result<NetId, PackerError> {
    ctx.design.net_by_name(ctx.id(net_name)).ok_or_else(|| {
        PackerError::Generic(format!(
            "Constant net {net_name} is missing. Run pack_constants first."
        ))
    })
}

fn tie(ctx: &mut Context, cell: CellId, pin: &str, high: bool) -> Result<(), PackerError> {
    let net = constant_net(ctx, if high { VCC_NET } else { GND_NET })?;
    let pin = ctx.id(pin);
    ctx.design.cell_edit(cell).add_port(pin, PortType::In);
    connect_port(ctx, cell, pin, net);
    Ok(())
}

/// Repeat the table over the inputs that `cell` does not have, and name its other parameters as
/// the BEL does. Fails on another parameter, a malformed value, or a connected table input that
/// the parameters leave unread.
fn retype_table(
    ctx: &mut Context,
    cell: CellId,
    logic: &LogicCell,
    table: &TableCell,
) -> Result<(), PackerError> {
    reject_other_params(ctx, cell, logic, table)?;
    let width = 1 << table.inputs;
    let bits = table_of(ctx, cell, &logic.table, width)?.repeat(table_bits(logic) / width);
    let given = table.parameters.iter().filter_map(|(from, to)| {
        let value = one_bit_parameter(ctx, cell, from).transpose()?;
        Some(value.map(|value| (to.as_str(), value)))
    });
    let given: Vec<(&str, bool)> = given.collect::<Result<_, _>>()?;
    let name = ctx.id(&logic.table);
    let bel_type = ctx.id(&logic.bel_type);
    for (from, _) in &table.parameters {
        let from = ctx.id(from);
        ctx.design.cell_mut(cell).params.remove(&from);
    }
    ctx.design
        .cell_edit(cell)
        .set_type(bel_type)
        .set_param(name, Property::bit_vector(bits));
    let settings = table
        .settings
        .iter()
        .map(|(name, high)| (name.as_str(), *high));
    for (parameter, high) in settings.chain(given) {
        set_parameter(ctx, cell, parameter, high);
    }
    let unread = unread_pins(ctx, cell, logic).find(|optional| {
        let port = ctx.id(&optional.pin);
        logic.inputs.contains(&optional.pin) && ctx.design.cell(cell).port_net(port).is_some()
    });
    match unread {
        None => Ok(()),
        Some(OptionalPin { pin, parameter, .. }) => Err(PackerError::Generic(format!(
            "{} {} connects {pin}, but its {parameter} feeds another signal to that table input. \
             Leave {pin} unconnected or change {parameter}.",
            table.cell_type,
            ctx.cell(cell).name(),
        ))),
    }
}

/// The pins that the parameters and the connections of `cell` leave unread.
fn unread_pins<'a>(
    ctx: &'a Context,
    cell: CellId,
    logic: &'a LogicCell,
) -> impl Iterator<Item = &'a OptionalPin> {
    logic.optional_pins.iter().filter(move |optional| {
        let has_user = |output: &String| {
            let net = ctx.design.cell(cell).port_net(ctx.id(output));
            net.is_some_and(|net| ctx.net(net).fanout() > 0)
        };
        is_enabled(ctx, cell, &optional.parameter) != optional.set
            && !optional.output.as_ref().is_some_and(has_user)
    })
}

fn one_bit_parameter(
    ctx: &Context,
    cell: CellId,
    parameter: &str,
) -> Result<Option<bool>, PackerError> {
    let info = ctx.design.cell(cell);
    let Some(value) = info.params.get(&ctx.id(parameter)) else {
        return Ok(None);
    };
    match value.as_int() {
        Some(0) => Ok(Some(false)),
        Some(1) => Ok(Some(true)),
        _ => Err(PackerError::Generic(format!(
            "{} {} has {parameter} {value:?}. Give it as 0 or 1.",
            ctx.name_of(info.cell_type),
            ctx.name_of(info.name)
        ))),
    }
}

fn reject_other_params(
    ctx: &Context,
    cell: CellId,
    logic: &LogicCell,
    table: &TableCell,
) -> Result<(), PackerError> {
    let info = ctx.design.cell(cell);
    let is_known =
        |key: &str| key == logic.table || table.parameters.iter().any(|(from, _)| from == key);
    let mut names = info.params.keys().map(|&key| ctx.name_of(key));
    match names.find(|key| !is_known(key)) {
        Some(param) => Err(PackerError::Generic(format!(
            "{} {} has parameter {param}, which {} does not configure.",
            table.cell_type,
            ctx.name_of(info.name),
            logic.bel_type
        ))),
        None => Ok(()),
    }
}

/// The `width` bits of the table of `cell`, MSB first. Fails unless it has exactly `width` 0/1 bits.
fn table_of(
    ctx: &Context,
    cell: CellId,
    parameter: &str,
    width: usize,
) -> Result<String, PackerError> {
    let cell = ctx.design.cell(cell);
    match cell.params.get(&ctx.id(parameter)) {
        Some(Property::BitVector(bits))
            if bits.len() == width && bits.chars().all(|bit| matches!(bit, '0' | '1')) =>
        {
            Ok(bits.clone())
        }
        other => Err(PackerError::Generic(format!(
            "{} {} has {parameter} {other:?}. Give it as a {width}-bit 0/1 vector.",
            ctx.name_of(cell.cell_type),
            ctx.name_of(cell.name)
        ))),
    }
}

/// Retype a cell that a technology mapper wrote with the parameters of the BEL, and give its ports
/// the names of the BEL pins. A mapper ties every unused pin to a constant, so a constant tie on a
/// pin that the parameters leave unread is dropped. Fails on a port that no pin takes.
fn adopt(
    ctx: &mut Context,
    cell: CellId,
    logic: &LogicCell,
    configured: &ConfiguredCell,
) -> Result<(), PackerError> {
    let pins = pin_names(ctx, logic);
    let ports: Vec<IdString> = ctx.design.cell(cell).ports().keys().copied().collect();
    for port in ports {
        let pin = pin_of(ctx, configured, port);
        let info = ctx.design.cell(cell);
        let fault = if !pins.contains(&pin) {
            Some("which no pin of the BEL takes. Give configuration bits as parameters")
        } else if pin != port && info.ports().contains_key(&pin) {
            Some("whose BEL pin the cell also connects by name")
        } else {
            None
        };
        if let Some(fault) = fault {
            return Err(PackerError::Generic(format!(
                "Cell {} of type {} becomes a {} and has port {}, {fault}.",
                ctx.name_of(info.name),
                configured.cell_type,
                logic.bel_type,
                ctx.name_of(port)
            )));
        }
        if pin != port {
            rename_connected_port(ctx, cell, port, pin);
        }
    }
    let bel_type = ctx.id(&logic.bel_type);
    ctx.design.cell_edit(cell).set_type(bel_type);
    drop_unread_constant_ties(ctx, cell, logic);
    Ok(())
}

fn pin_names(ctx: &Context, logic: &LogicCell) -> FxHashSet<IdString> {
    let chipdb = ctx.chipdb();
    let bel = ctx.bels_valid_for_cell_type(ctx.id(&logic.bel_type));
    let bel = bel
        .first()
        .expect("the device section checked that the BEL exists");
    let pins = chipdb.bel_pins(*bel).iter();
    pins.map(|pin| IdString(pin.name())).collect()
}

fn pin_of(ctx: &Context, configured: &ConfiguredCell, port: IdString) -> IdString {
    let name = ctx.name_of(port);
    let renamed = configured.ports.iter().find(|(from, _)| from == name);
    match renamed {
        Some((_, pin)) => ctx.id(pin),
        None => bus_bit_pin(name).map_or(port, |pin| ctx.id(&pin)),
    }
}

fn drop_unread_constant_ties(ctx: &mut Context, cell: CellId, logic: &LogicCell) {
    let constants = [GND_NET, VCC_NET].map(|name| ctx.design.net_by_name(ctx.id(name)));
    let tied: Vec<IdString> = unread_pins(ctx, cell, logic)
        .map(|optional| ctx.id(&optional.pin))
        .filter(|&pin| {
            let net = ctx.design.cell(cell).port_net(pin);
            net.is_some_and(|net| constants.contains(&Some(net)))
        })
        .collect();
    for pin in tied {
        disconnect_port(ctx, cell, pin);
    }
}
