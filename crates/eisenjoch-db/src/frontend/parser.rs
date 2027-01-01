//! Yosys JSON netlist parser.

use std::collections::hash_map::Entry;

use crate::common::{IdString, IdStringPool};
use crate::netlist::{CellId, Design, NetId, PortType};
use anyhow::{Context, Result};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use super::helpers::{
    infer_port_direction, parse_bit_value, parse_port_direction, parse_property, port_bit_name,
    prefer_netlabel, BitValue,
};

pub const IO_CELL_PREFIX: &str = "$io$";
const SCOPEINFO_CELL_TYPE: &str = "$scopeinfo";

/// Builds a [`Design`] from `yosys -o design.json` output.
pub fn parse_json(json_str: &str, pool: &IdStringPool) -> Result<Design> {
    let json: Value = serde_json::from_str(json_str).context("Failed to parse JSON")?;
    parse_netlist(&json, pool)
}

/// Builds a [`Design`] from the netlist that [`NetlistForm::read`](super::NetlistForm::read) gives.
pub fn parse_netlist(netlist: &Value, pool: &IdStringPool) -> Result<Design> {
    parse_netlist_value(netlist, pool, ConstantDrivers::Synthesise)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConstantDrivers {
    Synthesise,
    InNetlist,
}

/// The module whose `top` attribute evaluates to non-zero, else the first module.
pub(crate) fn top_module(json: &Value) -> Result<(&str, &Value)> {
    let modules = json
        .get("modules")
        .and_then(Value::as_object)
        .context("Missing or invalid 'modules' key in JSON")?;
    for (name, module) in modules {
        if let Some(top) = module.get("attributes").and_then(|attrs| attrs.get("top")) {
            if parse_property(top)?.as_int().is_some_and(|top| top != 0) {
                return Ok((name, module));
            }
        }
    }
    let (name, module) = modules.iter().next().context("No modules found in JSON")?;
    Ok((name, module))
}

pub(crate) fn parse_netlist_value(
    json: &Value,
    pool: &IdStringPool,
    constants: ConstantDrivers,
) -> Result<Design> {
    let (top_name, top_module) = top_module(json)?;
    let mut builder = Builder {
        design: Design::new(),
        pool,
        nets: FxHashMap::default(),
        constants: None,
    };
    builder.design.top_module = pool.intern(top_name);
    builder
        .add_module(top_module, constants)
        .with_context(|| format!("Failed to parse module '{top_name}'"))?;
    Ok(builder.design)
}

/// The members of the JSON object at `key`, or none when there is no such object.
fn members<'a>(json: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    json.get(key)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

fn connection_bits(connection: &Value) -> Result<&[Value]> {
    connection
        .as_array()
        .map(Vec::as_slice)
        .context("Cell connection bits must be an array")
}

#[derive(Debug, Clone, Copy)]
struct ConstantNets {
    gnd: NetId,
    vcc: NetId,
}

struct Builder<'a> {
    design: Design,
    pool: &'a IdStringPool,
    /// The net of each signal bit index.
    nets: FxHashMap<i64, NetId>,
    /// None when the netlist carries its own constant drivers.
    constants: Option<ConstantNets>,
}

impl Builder<'_> {
    fn add_module(&mut self, module: &Value, constants: ConstantDrivers) -> Result<()> {
        for (_, cell) in members(module, "cells") {
            for (_, connection) in members(cell, "connections") {
                self.add_signal_nets(connection_bits(connection)?)?;
            }
        }
        for (_, port) in members(module, "ports") {
            if let Some(bits) = port.get("bits").and_then(Value::as_array) {
                self.add_signal_nets(bits)?;
            }
        }
        if constants == ConstantDrivers::Synthesise {
            let gnd = self.design.add_net(self.pool.intern("$PACKER_GND_NET"));
            let vcc = self.design.add_net(self.pool.intern("$PACKER_VCC_NET"));
            self.add_constant_driver("$PACKER_GND", "GND", gnd);
            self.add_constant_driver("$PACKER_VCC", "VCC", vcc);
            self.constants = Some(ConstantNets { gnd, vcc });
        }
        for (name, cell) in members(module, "cells") {
            self.add_cell(name, cell)
                .with_context(|| format!("Failed to parse cell '{name}'"))?;
        }
        for (name, port) in members(module, "ports") {
            self.add_top_port(name, port)
                .with_context(|| format!("Failed to parse top-level port '{name}'"))?;
        }
        self.name_nets(module)
    }

    /// One net per distinct signal bit, under a placeholder name.
    fn add_signal_nets(&mut self, bits: &[Value]) -> Result<()> {
        for bit in bits {
            if let BitValue::Signal(idx) = parse_bit_value(bit)? {
                self.nets.entry(idx).or_insert_with(|| {
                    let name = self.pool.intern(&format!("$signal${idx}"));
                    self.design.add_net(name)
                });
            }
        }
        Ok(())
    }

    fn add_constant_driver(&mut self, name: &str, cell_type: &str, net: NetId) {
        let (name, cell_type) = (self.pool.intern(name), self.pool.intern(cell_type));
        let output = self.pool.intern("Y");
        let cell = self.design.add_cell(name, cell_type);
        self.add_port(cell, output, PortType::Out, Some(net));
    }

    fn add_cell(&mut self, name: &str, json: &Value) -> Result<()> {
        let type_name = json
            .get("type")
            .and_then(Value::as_str)
            .context("Cell missing 'type' field")?;
        if type_name == SCOPEINFO_CELL_TYPE {
            return Ok(());
        }
        let (name, cell_type) = (self.pool.intern(name), self.pool.intern(type_name));
        let cell = self.design.add_cell(name, cell_type);

        let mut directions: FxHashMap<&String, _> = FxHashMap::default();
        for (port, direction) in members(json, "port_directions") {
            let direction = direction
                .as_str()
                .context("port_direction value must be a string")?;
            directions.insert(port, parse_port_direction(direction)?);
        }

        for (port, connection) in members(json, "connections") {
            let bits = connection_bits(connection)?;
            let port_type = directions
                .get(port)
                .copied()
                .unwrap_or_else(|| infer_port_direction(type_name, port));
            for (i, bit) in bits.iter().enumerate() {
                let port = self.pool.intern(&port_bit_name(port, i, bits.len()));
                let net = self.net_of(bit)?;
                self.add_port(cell, port, port_type, net);
            }
        }

        let mut cell = self.design.cell_edit(cell);
        for (name, value) in members(json, "parameters") {
            cell.set_param(self.pool.intern(name), parse_property(value)?);
        }
        for (name, value) in members(json, "attributes") {
            cell.set_attr(self.pool.intern(name), parse_property(value)?);
        }
        Ok(())
    }

    /// Inputs become `$nextpnr_IBUF` pseudo-cells, outputs `$nextpnr_OBUF`, inouts `$nextpnr_IOBUF`.
    fn add_top_port(&mut self, name: &str, json: &Value) -> Result<()> {
        let direction = json
            .get("direction")
            .and_then(Value::as_str)
            .context("Top-level port missing 'direction'")?;
        let (cell_type, port, port_type) = match parse_port_direction(direction)? {
            PortType::In => ("$nextpnr_IBUF", "O", PortType::Out),
            PortType::Out => ("$nextpnr_OBUF", "I", PortType::In),
            PortType::InOut => ("$nextpnr_IOBUF", "IO", PortType::InOut),
        };
        let bits = json
            .get("bits")
            .and_then(Value::as_array)
            .context("Top-level port missing 'bits'")?;

        for (i, bit) in bits.iter().enumerate() {
            let bit_name = port_bit_name(name, i, bits.len());
            let cell_name = self.pool.intern(&format!("{IO_CELL_PREFIX}{bit_name}"));
            let cell_type = self.pool.intern(cell_type);
            let port = self.pool.intern(port);
            let cell = self.design.add_cell(cell_name, cell_type);
            let net = self.net_of(bit)?;
            self.add_port(cell, port, port_type, net);
        }
        Ok(())
    }

    fn net_of(&self, bit: &Value) -> Result<Option<NetId>> {
        let constants = || {
            self.constants
                .context("Constant bit in a netlist that carries its own constant drivers")
        };
        Ok(match parse_bit_value(bit)? {
            BitValue::Signal(idx) => Some(
                *self
                    .nets
                    .get(&idx)
                    .context("Signal bit index not found in net map")?,
            ),
            BitValue::Zero => Some(constants()?.gnd),
            BitValue::One => Some(constants()?.vcc),
            BitValue::Undef => None,
        })
    }

    fn add_port(&mut self, cell: CellId, port: IdString, port_type: PortType, net: Option<NetId>) {
        self.design.cell_edit(cell).add_port(port, port_type);
        let Some(net) = net else { return };
        let user_idx = match port_type {
            PortType::Out => {
                self.design.net_edit(net).set_driver(cell, port);
                None
            }
            PortType::In | PortType::InOut => Some(self.design.net_edit(net).add_user(cell, port)),
        };
        self.design
            .cell_edit(cell)
            .set_port_net(port, Some(net), user_idx);
    }

    /// Every label is a candidate, `hide_name` ones included, since nextpnr's frontend ignores
    /// that flag too. Aliased nets take their primary name from [`prefer_netlabel`].
    fn name_nets(&mut self, module: &Value) -> Result<()> {
        let top_ports: FxHashSet<&str> = members(module, "ports")
            .map(|(name, _)| name.as_str())
            .collect();
        let mut best_labels: FxHashMap<NetId, String> = FxHashMap::default();

        for (name, json) in members(module, "netnames") {
            let bits = json
                .get("bits")
                .and_then(Value::as_array)
                .context("netnames entry missing 'bits'")?;
            for (i, bit) in bits.iter().enumerate() {
                let Some(net) = self.signal_net(bit)? else {
                    continue;
                };
                let label = port_bit_name(name, i, bits.len());
                match best_labels.entry(net) {
                    Entry::Vacant(best) => {
                        best.insert(label);
                    }
                    Entry::Occupied(mut best) => {
                        if prefer_netlabel(&label, best.get(), &top_ports) {
                            best.insert(label);
                        }
                    }
                }
            }
            let Some(first_bit) = bits.first() else {
                continue;
            };
            if let Some(net) = self.signal_net(first_bit)? {
                for (name, value) in members(json, "attributes") {
                    let (key, value) = (self.pool.intern(name), parse_property(value)?);
                    self.design.net_edit(net).set_attr(key, value);
                }
            }
        }

        for (net, label) in best_labels {
            self.design.rename_net(net, self.pool.intern(&label));
        }
        Ok(())
    }

    fn signal_net(&self, bit: &Value) -> Result<Option<NetId>> {
        Ok(match parse_bit_value(bit)? {
            BitValue::Signal(idx) => self.nets.get(&idx).copied(),
            BitValue::Zero | BitValue::One | BitValue::Undef => None,
        })
    }
}
