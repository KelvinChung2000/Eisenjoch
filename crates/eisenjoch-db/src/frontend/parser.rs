//! Yosys JSON netlist parser.

use crate::common::IdStringPool;
use crate::netlist::{Design, NetId, PortType};
use anyhow::{bail, Context, Result};
use rustc_hash::FxHashMap;
use serde_json::Value;

use super::helpers::{
    apply_net_names, collect_bit_indices, connect_port_to_net, create_constant_driver,
    create_constant_net, infer_port_direction, parse_bit_value, parse_port_direction,
    parse_property, port_bit_name, BitValue,
};

pub const IO_CELL_PREFIX: &str = "$io$";
const SCOPEINFO_CELL_TYPE: &str = "$scopeinfo";

/// The module whose `top` attribute evaluates to 1, else the first module.
fn find_top_module(modules: &serde_json::Map<String, Value>) -> Result<(&str, &Value)> {
    if modules.is_empty() {
        bail!("No modules found in JSON");
    }

    for (name, module) in modules {
        if let Some(attrs) = module.get("attributes").and_then(|a| a.as_object()) {
            if let Some(top_val) = attrs.get("top") {
                let prop = parse_property(top_val)?;
                if let Some(v) = prop.as_int() {
                    if v != 0 {
                        return Ok((name.as_str(), module));
                    }
                }
            }
        }
    }

    let (name, module) = modules.iter().next().unwrap();
    Ok((name.as_str(), module))
}

/// Builds a [`Design`] from `yosys -o design.json` output.
pub fn parse_json(json_str: &str, pool: &IdStringPool) -> Result<Design> {
    parse_netlist(json_str, pool, ConstantDrivers::Synthesise)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConstantDrivers {
    Synthesise,
    InNetlist,
}

#[derive(Debug, Clone, Copy)]
struct ConstantNets {
    gnd: NetId,
    vcc: NetId,
}

pub(crate) fn parse_netlist(
    json_str: &str,
    pool: &IdStringPool,
    constants: ConstantDrivers,
) -> Result<Design> {
    let json: Value = serde_json::from_str(json_str).context("Failed to parse JSON")?;
    parse_netlist_value(&json, pool, constants)
}

pub(crate) fn top_module(json: &Value) -> Result<(&str, &Value)> {
    let modules = json
        .get("modules")
        .and_then(|m| m.as_object())
        .context("Missing or invalid 'modules' key in JSON")?;
    find_top_module(modules)
}

pub(crate) fn parse_netlist_value(
    json: &Value,
    pool: &IdStringPool,
    constants: ConstantDrivers,
) -> Result<Design> {
    let (top_name, top_module) = top_module(json)?;

    let mut design = Design::new();
    design.top_module = pool.intern(top_name);

    parse_module(top_module, &mut design, pool, constants)
        .with_context(|| format!("Failed to parse module '{}'", top_name))?;

    Ok(design)
}

fn parse_module(
    module: &Value,
    design: &mut Design,
    pool: &IdStringPool,
    constants: ConstantDrivers,
) -> Result<()> {
    let mut bit_to_net: FxHashMap<i64, NetId> = FxHashMap::default();
    collect_bit_indices(module, &mut bit_to_net, design, pool)?;

    let constants = match constants {
        ConstantDrivers::Synthesise => {
            let gnd = create_constant_net(design, pool, "$PACKER_GND_NET");
            let vcc = create_constant_net(design, pool, "$PACKER_VCC_NET");
            create_constant_driver(design, pool, "$PACKER_GND", "GND", "Y", gnd)?;
            create_constant_driver(design, pool, "$PACKER_VCC", "VCC", "Y", vcc)?;
            Some(ConstantNets { gnd, vcc })
        }
        ConstantDrivers::InNetlist => None,
    };

    if let Some(cells) = module.get("cells").and_then(|c| c.as_object()) {
        for (cell_name, cell_json) in cells {
            parse_cell(cell_name, cell_json, design, pool, &bit_to_net, constants)
                .with_context(|| format!("Failed to parse cell '{}'", cell_name))?;
        }
    }

    if let Some(ports) = module.get("ports").and_then(|p| p.as_object()) {
        for (port_name, port_json) in ports {
            parse_top_port(port_name, port_json, design, pool, &bit_to_net, constants)
                .with_context(|| format!("Failed to parse top-level port '{}'", port_name))?;
        }
    }

    // Top-level port names outrank every other label, so collect them first.
    if let Some(netnames) = module.get("netnames").and_then(|n| n.as_object()) {
        let top_ports: rustc_hash::FxHashSet<String> = module
            .get("ports")
            .and_then(|p| p.as_object())
            .map(|ports| ports.keys().cloned().collect())
            .unwrap_or_default();
        apply_net_names(netnames, design, pool, &bit_to_net, &top_ports)?;
    }

    Ok(())
}

fn constant_net(constants: Option<ConstantNets>) -> Result<ConstantNets> {
    constants.context("Constant bit in a netlist that carries its own constant drivers")
}

fn parse_cell(
    cell_name: &str,
    cell_json: &Value,
    design: &mut Design,
    pool: &IdStringPool,
    bit_to_net: &FxHashMap<i64, NetId>,
    constants: Option<ConstantNets>,
) -> Result<()> {
    let cell_type_str = cell_json
        .get("type")
        .and_then(|t| t.as_str())
        .context("Cell missing 'type' field")?;
    if cell_type_str == SCOPEINFO_CELL_TYPE {
        return Ok(());
    }

    let name_id = pool.intern(cell_name);
    let type_id = pool.intern(cell_type_str);

    let cell_idx = design.add_cell(name_id, type_id);

    let port_dirs: FxHashMap<String, PortType> =
        if let Some(dirs) = cell_json.get("port_directions").and_then(|d| d.as_object()) {
            let mut map = FxHashMap::default();
            for (pname, dir_val) in dirs {
                let dir_str = dir_val
                    .as_str()
                    .context("port_direction value must be a string")?;
                map.insert(pname.clone(), parse_port_direction(dir_str)?);
            }
            map
        } else {
            FxHashMap::default()
        };

    if let Some(conns) = cell_json.get("connections").and_then(|c| c.as_object()) {
        for (port_name, bits_val) in conns {
            let bits = bits_val
                .as_array()
                .context("Connection bits must be an array")?;

            let port_type = port_dirs
                .get(port_name)
                .copied()
                .unwrap_or_else(|| infer_port_direction(cell_type_str, port_name));
            let total_bits = bits.len();

            for (i, bit) in bits.iter().enumerate() {
                let bit_val = parse_bit_value(bit)?;
                let actual_port_name = port_bit_name(port_name, i, total_bits);
                let port_id = pool.intern(&actual_port_name);

                design.cell_edit(cell_idx).add_port(port_id, port_type);

                let net_idx = match &bit_val {
                    BitValue::Signal(idx) => Some(
                        *bit_to_net
                            .get(idx)
                            .context("Signal bit index not found in net map")?,
                    ),
                    BitValue::Zero => Some(constant_net(constants)?.gnd),
                    BitValue::One => Some(constant_net(constants)?.vcc),
                    BitValue::Undef => None,
                };

                if let Some(net_idx) = net_idx {
                    connect_port_to_net(design, cell_idx, port_id, port_type, net_idx)?;
                }
            }
        }
    }

    if let Some(params) = cell_json.get("parameters").and_then(|p| p.as_object()) {
        for (param_name, param_val) in params {
            let key = pool.intern(param_name);
            let prop = parse_property(param_val)?;
            design.cell_edit(cell_idx).set_param(key, prop);
        }
    }

    if let Some(attrs) = cell_json.get("attributes").and_then(|a| a.as_object()) {
        for (attr_name, attr_val) in attrs {
            let key = pool.intern(attr_name);
            let prop = parse_property(attr_val)?;
            design.cell_edit(cell_idx).set_attr(key, prop);
        }
    }

    Ok(())
}

/// Inputs become `$nextpnr_IBUF` pseudo-cells, outputs `$nextpnr_OBUF`, inouts `$nextpnr_IOBUF`.
fn parse_top_port(
    port_name: &str,
    port_json: &Value,
    design: &mut Design,
    pool: &IdStringPool,
    bit_to_net: &FxHashMap<i64, NetId>,
    constants: Option<ConstantNets>,
) -> Result<()> {
    let dir_str = port_json
        .get("direction")
        .and_then(|d| d.as_str())
        .context("Top-level port missing 'direction'")?;
    let port_dir = parse_port_direction(dir_str)?;

    let bits = port_json
        .get("bits")
        .and_then(|b| b.as_array())
        .context("Top-level port missing 'bits'")?;

    let total_bits = bits.len();

    for (i, bit) in bits.iter().enumerate() {
        let bit_val = parse_bit_value(bit)?;
        let actual_port_name = port_bit_name(port_name, i, total_bits);

        let (cell_type, internal_port_name, internal_port_type) = match port_dir {
            PortType::In => ("$nextpnr_IBUF", "O", PortType::Out),
            PortType::Out => ("$nextpnr_OBUF", "I", PortType::In),
            PortType::InOut => ("$nextpnr_IOBUF", "IO", PortType::InOut),
        };

        let cell_name = format!("{IO_CELL_PREFIX}{actual_port_name}");
        let cell_name_id = pool.intern(&cell_name);
        let cell_type_id = pool.intern(cell_type);
        let internal_port_id = pool.intern(internal_port_name);

        let cell_idx = design.add_cell(cell_name_id, cell_type_id);

        design
            .cell_edit(cell_idx)
            .add_port(internal_port_id, internal_port_type);

        let net_idx = match &bit_val {
            BitValue::Signal(idx) => Some(
                *bit_to_net
                    .get(idx)
                    .context("Signal bit index not found in net map")?,
            ),
            BitValue::Zero => Some(constant_net(constants)?.gnd),
            BitValue::One => Some(constant_net(constants)?.vcc),
            BitValue::Undef => None,
        };

        if let Some(net_idx) = net_idx {
            connect_port_to_net(
                design,
                cell_idx,
                internal_port_id,
                internal_port_type,
                net_idx,
            )?;
        }
    }

    Ok(())
}
