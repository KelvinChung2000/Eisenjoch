use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::dialect::{from_mlir, to_mlir, WriteError};

/// The form of a netlist file, which its suffix gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetlistForm {
    /// The JSON of Yosys and nextpnr.
    Json,
    /// The `pnr` dialect of MLIR, in a file that ends in `.mlir`.
    Mlir,
}

impl NetlistForm {
    pub fn of(path: &Path) -> Self {
        match path.extension() {
            Some(suffix) if suffix == "mlir" => Self::Mlir,
            _ => Self::Json,
        }
    }

    pub fn read(self, text: &str) -> Result<Value> {
        match self {
            Self::Json => serde_json::from_str(text).context("Failed to parse JSON"),
            Self::Mlir => Ok(from_mlir(text)?),
        }
    }

    pub fn write(self, netlist: &Value) -> Result<String, WriteError> {
        match self {
            Self::Json => {
                Ok(serde_json::to_string_pretty(netlist).expect("a JSON value serialises"))
            }
            Self::Mlir => to_mlir(netlist),
        }
    }
}
