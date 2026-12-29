use std::path::Path;

use serde::{Deserialize, Serialize};

pub const CHECKPOINT_VERSION: u32 = 1;

/// A saved snapshot of placement and routing state.
#[derive(Serialize, Deserialize)]
pub struct Checkpoint {
    pub version: u32,
    pub placements: Vec<CellPlacement>,
    pub routes: Vec<NetRoute>,
    pub fingerprint: DesignFingerprint,
}

/// Saved placement of a single cell, keyed by name so it survives across sessions.
#[derive(Serialize, Deserialize)]
pub struct CellPlacement {
    pub cell_name: String,
    pub cell_type: String,
    pub bel_tile: i32,
    pub bel_index: i32,
    #[serde(default)]
    pub bel_name: String,
    #[serde(default)]
    pub tile_name: String,
    #[serde(default)]
    pub tile_type: String,
    /// A `PlaceStrength` as `u8`.
    pub strength: u8,
}

#[derive(Serialize, Deserialize)]
pub struct NetRoute {
    pub net_name: String,
    pub source_wire_tile: i32,
    pub source_wire_index: i32,
    #[serde(default)]
    pub source_wire_name: String,
    pub pips: Vec<(i32, i32)>,
    #[serde(default)]
    pub pip_names: Vec<String>,
}

/// Fingerprint of a design for detecting changes between sessions.
#[derive(Serialize, Deserialize)]
pub struct DesignFingerprint {
    pub cell_signatures: Vec<CellSig>,
    pub net_signatures: Vec<NetSig>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct CellSig {
    pub name: String,
    pub cell_type: String,
    pub port_count: usize,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct NetSig {
    pub name: String,
    /// Empty when the net has no driver.
    pub driver_cell: String,
    pub driver_port: String,
    pub user_count: usize,
}

impl Checkpoint {
    pub fn save_to_file(&self, path: &Path) -> Result<(), CheckpointError> {
        let json =
            serde_json::to_string_pretty(self).map_err(CheckpointError::SerializationFailed)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn load_from_file(path: &Path) -> Result<Self, CheckpointError> {
        let json = std::fs::read_to_string(path)?;
        let checkpoint: Self =
            serde_json::from_str(&json).map_err(CheckpointError::DeserializationFailed)?;
        if checkpoint.version != CHECKPOINT_VERSION {
            return Err(CheckpointError::VersionMismatch {
                expected: CHECKPOINT_VERSION,
                found: checkpoint.version,
            });
        }
        Ok(checkpoint)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("Checkpoint serialization failed: {0}")]
    SerializationFailed(#[source] serde_json::Error),
    #[error("Checkpoint deserialization failed: {0}")]
    DeserializationFailed(#[source] serde_json::Error),
    #[error("Checkpoint I/O failed: {0}")]
    IoFailed(#[from] std::io::Error),
    #[error("Checkpoint version mismatch: expected {expected}, found {found}")]
    VersionMismatch { expected: u32, found: u32 },
}
