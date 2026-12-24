//! Helper types and functions for Yosys JSON netlist parsing.

use crate::common::IdString;
use crate::netlist::{CellId, Design, NetId, PortType, Property};
use anyhow::{bail, Context, Result};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

/// Yosys encodes a bit as a net index or a constant string ("0", "1", "x"/"z").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BitValue {
    Signal(i64),
    Zero,
    One,
    /// "x" or "z".
    Undef,
}

pub fn parse_bit_value(val: &Value) -> Result<BitValue> {
    match val {
        Value::Number(n) => {
            let idx = n.as_i64().context("Bit index is not a valid integer")?;
            Ok(BitValue::Signal(idx))
        }
        Value::String(s) => match s.as_str() {
            "0" => Ok(BitValue::Zero),
            "1" => Ok(BitValue::One),
            "x" | "z" => Ok(BitValue::Undef),
            other => bail!("Unknown constant bit value: {other:?}"),
        },
        _ => bail!("Invalid bit value in connections array: {val:?}"),
    }
}

/// Infer port direction from cell type and port name when `port_directions`
/// is missing from the Yosys JSON (common with BLIF import).
pub(super) fn infer_port_direction(cell_type: &str, port_name: &str) -> PortType {
    match cell_type {
        "LUT4" | "LUT6" => {
            if port_name == "F" {
                PortType::Out
            } else {
                PortType::In
            }
        }
        "CARRY4" => {
            if port_name.starts_with("CO") || port_name.starts_with('O') {
                PortType::Out
            } else {
                PortType::In
            }
        }
        "GND" | "VCC" | "GND_DRV" | "VCC_DRV" => PortType::Out,
        "IOB" => PortType::InOut,
        _ => {
            if is_common_output_port_name(port_name) {
                PortType::Out
            } else {
                PortType::In
            }
        }
    }
}

fn is_common_output_port_name(port_name: &str) -> bool {
    matches!(port_name, "Q" | "O" | "F" | "Y")
}

pub fn parse_port_direction(dir: &str) -> Result<PortType> {
    match dir {
        "input" => Ok(PortType::In),
        "output" => Ok(PortType::Out),
        "inout" => Ok(PortType::InOut),
        other => bail!("Unknown port direction: {other:?}"),
    }
}

/// A non-empty string of only '0'/'1' becomes a bit vector (Yosys's parameter encoding);
/// any other string stays a string.
pub fn parse_property(val: &Value) -> Result<Property> {
    match val {
        Value::Number(n) => {
            let v = n.as_i64().context("Property number is not a valid i64")?;
            Ok(Property::int(v))
        }
        Value::String(s) => {
            if !s.is_empty() && s.chars().all(|c| c == '0' || c == '1') {
                Ok(Property::bit_vector(s.clone()))
            } else {
                Ok(Property::string(s.clone()))
            }
        }
        _ => bail!("Unsupported property value type: {val:?}"),
    }
}

pub fn port_bit_name(base_name: &str, bit_index: usize, total_bits: usize) -> String {
    if total_bits == 1 {
        base_name.to_owned()
    } else {
        format!("{base_name}[{bit_index}]")
    }
}

/// Creates one net per distinct signal bit in the module, keyed by bit index.
pub(super) fn collect_bit_indices(
    module: &Value,
    bit_to_net: &mut FxHashMap<i64, NetId>,
    design: &mut Design,
    pool: &crate::common::IdStringPool,
) -> Result<()> {
    if let Some(cells) = module.get("cells").and_then(|c| c.as_object()) {
        for (_cell_name, cell_json) in cells {
            if let Some(conns) = cell_json.get("connections").and_then(|c| c.as_object()) {
                for (_port_name, bits_val) in conns {
                    let bits = bits_val
                        .as_array()
                        .context("Cell connection bits must be an array")?;
                    for bit in bits {
                        if let BitValue::Signal(idx) = parse_bit_value(bit)? {
                            bit_to_net.entry(idx).or_insert_with(|| {
                                let net_name = format!("$signal${idx}");

                                design.add_net(pool.intern(&net_name))
                            });
                        }
                    }
                }
            }
        }
    }

    if let Some(ports) = module.get("ports").and_then(|p| p.as_object()) {
        for (_port_name, port_json) in ports {
            if let Some(bits) = port_json.get("bits").and_then(|b| b.as_array()) {
                for bit in bits {
                    if let BitValue::Signal(idx) = parse_bit_value(bit)? {
                        bit_to_net.entry(idx).or_insert_with(|| {
                            let net_name = format!("$signal${idx}");

                            design.add_net(pool.intern(&net_name))
                        });
                    }
                }
            }
        }
    }

    Ok(())
}

pub(super) fn create_constant_net(
    design: &mut Design,
    pool: &crate::common::IdStringPool,
    name: &str,
) -> NetId {
    design.add_net(pool.intern(name))
}

pub(super) fn create_constant_driver(
    design: &mut Design,
    pool: &crate::common::IdStringPool,
    cell_name: &str,
    cell_type: &str,
    output_port: &str,
    net_idx: NetId,
) -> Result<()> {
    let name_id = pool.intern(cell_name);
    let type_id = pool.intern(cell_type);
    let port_id = pool.intern(output_port);

    let cell_idx = design.add_cell(name_id, type_id);

    design.cell_edit(cell_idx).add_port(port_id, PortType::Out);

    design
        .cell_edit(cell_idx)
        .set_port_net(port_id, Some(net_idx), None);
    design.net_edit(net_idx).set_driver(cell_idx, port_id);

    Ok(())
}

pub(super) fn connect_port_to_net(
    design: &mut Design,
    cell_idx: CellId,
    port_id: IdString,
    port_type: PortType,
    net_idx: NetId,
) -> Result<()> {
    match port_type {
        PortType::Out => {
            design
                .cell_edit(cell_idx)
                .set_port_net(port_id, Some(net_idx), None);
            design.net_edit(net_idx).set_driver(cell_idx, port_id);
        }
        PortType::In | PortType::InOut => {
            let user_idx = design.net_edit(net_idx).add_user(cell_idx, port_id);
            design
                .cell_edit(cell_idx)
                .set_port_net(port_id, Some(net_idx), Some(user_idx));
        }
    }

    Ok(())
}

/// Port of nextpnr's `prefer_netlabel` (`frontend/frontend_base.h`): top-level ports win,
/// then fewer `$`, then fewer `.`, then alphabetical. `top_ports` holds bus names as in
/// nextpnr, so a per-bit label like `din[5]` only matches single-bit ports; deliberate.
fn prefer_netlabel(a: &str, b: &str, top_ports: &FxHashSet<String>) -> bool {
    if top_ports.contains(a) {
        return true;
    }
    if top_ports.contains(b) {
        return false;
    }
    if b.is_empty() {
        return true;
    }

    let (a_dollars, b_dollars) = (a.matches('$').count(), b.matches('$').count());
    if a_dollars != b_dollars {
        return a_dollars < b_dollars;
    }
    let (a_dots, b_dots) = (a.matches('.').count(), b.matches('.').count());
    if a_dots != b_dots {
        return a_dots < b_dots;
    }
    a < b
}

/// Every label is a candidate, `hide_name` ones included, since nextpnr's frontend ignores
/// that flag too. Aliased nets take their primary name from [`prefer_netlabel`].
pub(super) fn apply_net_names(
    netnames: &serde_json::Map<String, Value>,
    design: &mut Design,
    pool: &crate::common::IdStringPool,
    bit_to_net: &FxHashMap<i64, NetId>,
    top_ports: &FxHashSet<String>,
) -> Result<()> {
    let mut candidates: FxHashMap<NetId, Vec<String>> = FxHashMap::default();

    for (net_name, nn_json) in netnames {
        let bits = nn_json
            .get("bits")
            .and_then(|b| b.as_array())
            .context("netnames entry missing 'bits'")?;

        let total_bits = bits.len();

        for (i, bit) in bits.iter().enumerate() {
            if let BitValue::Signal(idx) = parse_bit_value(bit)? {
                if let Some(&net_idx) = bit_to_net.get(&idx) {
                    candidates
                        .entry(net_idx)
                        .or_default()
                        .push(port_bit_name(net_name, i, total_bits));
                }
            }
        }

        if let Some(attrs) = nn_json.get("attributes").and_then(|a| a.as_object()) {
            if let Some(first_bit) = bits.first() {
                if let BitValue::Signal(idx) = parse_bit_value(first_bit)? {
                    if let Some(&net_idx) = bit_to_net.get(&idx) {
                        for (attr_name, attr_val) in attrs {
                            let key = pool.intern(attr_name);
                            let prop = parse_property(attr_val)?;
                            design.net_edit(net_idx).set_attr(key, prop);
                        }
                    }
                }
            }
        }
    }

    for (net_idx, names) in candidates {
        let mut best = names[0].as_str();
        for name in &names[1..] {
            if prefer_netlabel(name, best, top_ports) {
                best = name;
            }
        }
        let name_id = pool.intern(best);
        design.rename_net(net_idx, name_id);
    }

    Ok(())
}
