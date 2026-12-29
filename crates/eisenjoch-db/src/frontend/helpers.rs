//! Helper types and functions for Yosys JSON netlist parsing.

use crate::netlist::{PortType, Property};
use anyhow::{bail, Context, Result};
use rustc_hash::FxHashSet;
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
    let is_output = match cell_type {
        "LUT4" | "LUT6" => port_name == "F",
        "CARRY4" => port_name.starts_with("CO") || port_name.starts_with('O'),
        "GND" | "VCC" | "GND_DRV" | "VCC_DRV" => true,
        "IOB" => return PortType::InOut,
        _ => matches!(port_name, "Q" | "O" | "F" | "Y"),
    };
    if is_output {
        PortType::Out
    } else {
        PortType::In
    }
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

/// Port of nextpnr's `prefer_netlabel` (`frontend/frontend_base.h`): top-level ports win,
/// then fewer `$`, then fewer `.`, then alphabetical. `top_ports` holds bus names as in
/// nextpnr, so a per-bit label like `din[5]` only matches single-bit ports; deliberate.
pub(super) fn prefer_netlabel(a: &str, b: &str, top_ports: &FxHashSet<&str>) -> bool {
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
