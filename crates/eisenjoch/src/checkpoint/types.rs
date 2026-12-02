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

#[derive(Serialize, Deserialize, Clone)]
pub struct CellSig {
    pub name: String,
    pub cell_type: String,
    pub port_count: usize,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct NetSig {
    pub name: String,
    /// Empty when the net has no driver.
    pub driver_cell: String,
    pub driver_port: String,
    pub user_count: usize,
}

/// Differences between two design fingerprints.
pub struct DesignDiff {
    pub added_cells: Vec<String>,
    pub removed_cells: Vec<String>,
    /// Cells present in both but with different signatures.
    pub changed_cells: Vec<String>,
    pub added_nets: Vec<String>,
    pub removed_nets: Vec<String>,
    pub changed_nets: Vec<String>,
}

impl DesignDiff {
    pub fn compute(old: &DesignFingerprint, new: &DesignFingerprint) -> Self {
        let (added_cells, removed_cells, changed_cells) = super::diff::diff_by_name(
            &old.cell_signatures,
            &new.cell_signatures,
            |c| c.name.as_str(),
            |a, b| a.cell_type == b.cell_type && a.port_count == b.port_count,
        );

        let (added_nets, removed_nets, changed_nets) = super::diff::diff_by_name(
            &old.net_signatures,
            &new.net_signatures,
            |n| n.name.as_str(),
            |a, b| {
                a.driver_cell == b.driver_cell
                    && a.driver_port == b.driver_port
                    && a.user_count == b.user_count
            },
        );

        Self {
            added_cells,
            removed_cells,
            changed_cells,
            added_nets,
            removed_nets,
            changed_nets,
        }
    }

    pub fn has_changes(&self) -> bool {
        !self.added_cells.is_empty()
            || !self.removed_cells.is_empty()
            || !self.changed_cells.is_empty()
            || !self.added_nets.is_empty()
            || !self.removed_nets.is_empty()
            || !self.changed_nets.is_empty()
    }
}

impl Checkpoint {
    pub fn save_to_file(&self, path: &std::path::Path) -> Result<(), CheckpointError> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| CheckpointError::SerializationFailed(e.to_string()))?;
        std::fs::write(path, json).map_err(|e| CheckpointError::IoFailed(e.to_string()))?;
        Ok(())
    }

    pub fn load_from_file(path: &std::path::Path) -> Result<Self, CheckpointError> {
        let json =
            std::fs::read_to_string(path).map_err(|e| CheckpointError::IoFailed(e.to_string()))?;
        let checkpoint: Self = serde_json::from_str(&json)
            .map_err(|e| CheckpointError::DeserializationFailed(e.to_string()))?;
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
    SerializationFailed(String),
    #[error("Checkpoint deserialization failed: {0}")]
    DeserializationFailed(String),
    #[error("Checkpoint I/O failed: {0}")]
    IoFailed(String),
    #[error("Checkpoint version mismatch: expected {expected}, found {found}")]
    VersionMismatch { expected: u32, found: u32 },
    #[error("Checkpoint restore failed: {0}")]
    RestoreFailed(String),
}
