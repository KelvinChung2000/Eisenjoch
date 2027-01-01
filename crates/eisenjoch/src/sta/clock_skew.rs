use std::path::Path;

use rustc_hash::FxHashMap;
use ruststa::engine::incr::SessionNodeKey;
use ruststa::engine::prop::clocks::skew::{ClockSkew, LaunchClass, PinSkew};
use ruststa::engine::types::NodeId;
use serde::Deserialize;
use thiserror::Error;

use super::{RustSta, PS_IN_NS};
use crate::context::Context;
use crate::netlist::CellPin;

#[derive(Debug, Error)]
pub enum ClockSkewError {
    #[error("Read the clock skew table {path}: {error}")]
    Read {
        path: std::path::PathBuf,
        error: std::io::Error,
    },
    #[error("Parse the clock skew table: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the clock skew table is measured on part '{part}', the chipdb is for '{chipdb}'")]
    OtherPart { part: String, chipdb: String },
    #[error("{check} credits of the clock skew table are not a square of its {regions} regions")]
    CreditShape { check: &'static str, regions: usize },
    #[error("tile ({x}, {y}) of the clock skew table is in region {region}, the table has {regions} regions")]
    UnknownRegion {
        x: i32,
        y: i32,
        region: u16,
        regions: usize,
    },
    #[error("tile ({x}, {y}) is twice in the clock skew table")]
    DuplicateTile { x: i32, y: i32 },
    #[error("RustSTA rejects the clock skew table: {0}")]
    Rejected(String),
    #[error("register '{cell}' is clocked in tile ({x}, {y}), which the clock skew table does not cover")]
    UnmeasuredTile { cell: String, x: i32, y: i32 },
    #[error("register '{cell}' has no BEL, so its clock delay is unknown. Place the design before timing it with a clock skew table.")]
    UnplacedRegister { cell: String },
    #[error("clock net '{net}' is driven by '{driver}' of type '{cell_type}', the clock skew table is measured from a {clock_buffer}")]
    ClockSource {
        net: String,
        driver: String,
        cell_type: String,
        clock_buffer: String,
    },
    #[error("a NextCycle register has no BEL, so a clock skew table cannot time it")]
    NextCycleRegister,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableFile {
    part: String,
    clock_buffer: String,
    regions: Vec<String>,
    credits_ps: CreditsFile,
    tiles: Vec<TileFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreditsFile {
    setup: Vec<Vec<f64>>,
    hold: Vec<Vec<f64>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TileFile {
    x: i32,
    y: i32,
    region: u16,
    launch_setup_ps: f64,
    capture_setup_ps: f64,
    launch_hold_ps: f64,
    capture_hold_ps: f64,
}

/// The clock delay from the clock buffer to each tile of one part and the pessimism credit of each
/// pair of clock regions, as `chip_database/measure_clock_skew.py` measures them.
#[derive(Debug, Clone)]
pub struct ClockSkewTable {
    part: String,
    clock_buffer: String,
    /// Carries the credits and no pins.
    credits: ClockSkew<SessionNodeKey>,
    tiles: FxHashMap<(i32, i32), PinSkew>,
}

impl ClockSkewTable {
    pub fn load(path: &Path) -> Result<Self, ClockSkewError> {
        let text = std::fs::read_to_string(path).map_err(|error| ClockSkewError::Read {
            path: path.to_owned(),
            error,
        })?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Result<Self, ClockSkewError> {
        let file: TableFile = serde_json::from_str(text)?;
        let regions = file.regions.len();
        let credits = ClockSkew::new(
            regions,
            credits_ns("setup", regions, &file.credits_ps.setup)?,
            credits_ns("hold", regions, &file.credits_ps.hold)?,
        )
        .map_err(|diag| ClockSkewError::Rejected(diag.to_string()))?;
        let mut tiles: FxHashMap<(i32, i32), _> = FxHashMap::default();
        for tile in &file.tiles {
            let &TileFile { x, y, region, .. } = tile;
            if usize::from(region) >= regions {
                return Err(ClockSkewError::UnknownRegion {
                    x,
                    y,
                    region,
                    regions,
                });
            }
            if tiles.insert((x, y), tile.pin_skew()).is_some() {
                return Err(ClockSkewError::DuplicateTile { x, y });
            }
        }
        Ok(Self {
            part: file.part,
            clock_buffer: file.clock_buffer,
            credits,
            tiles,
        })
    }

    pub fn part(&self) -> &str {
        &self.part
    }

    pub(crate) fn check_part(&self, chipdb: &str) -> Result<(), ClockSkewError> {
        match self.part.starts_with(chipdb) {
            true => Ok(()),
            false => Err(ClockSkewError::OtherPart {
                part: self.part.clone(),
                chipdb: chipdb.to_owned(),
            }),
        }
    }

    /// The annotation of `clock_pins`, the clocked register pins of the placed design.
    pub(super) fn annotate(
        &self,
        ctx: &Context,
        sta: &RustSta,
        clock_pins: impl IntoIterator<Item = NodeId>,
    ) -> Result<ClockSkew<SessionNodeKey>, ClockSkewError> {
        let ids = sta.ids();
        let mut skew = self.credits.clone();
        for node in clock_pins {
            let pin = ids.node_pins[node.index()].ok_or(ClockSkewError::NextCycleRegister)?;
            skew.insert(ids.pins[&pin].key, self.pin_skew(ctx, pin)?)
                .map_err(|diag| ClockSkewError::Rejected(diag.to_string()))?;
        }
        Ok(skew)
    }

    fn pin_skew(&self, ctx: &Context, pin: CellPin) -> Result<PinSkew, ClockSkewError> {
        let register = ctx.design.cell(pin.cell);
        let net = ctx.design.net(
            register
                .port_net(pin.port)
                .expect("a clock reaches the pin through its net"),
        );
        let driver = ctx.design.cell(
            net.driver()
                .expect("RustSTA rejects a clock net without a driver")
                .cell,
        );
        let cell_type = ctx.name_of(driver.cell_type);
        if cell_type != self.clock_buffer {
            return Err(ClockSkewError::ClockSource {
                net: ctx.name_of(net.name).to_owned(),
                driver: ctx.name_of(driver.name).to_owned(),
                cell_type: cell_type.to_owned(),
                clock_buffer: self.clock_buffer.clone(),
            });
        }
        let cell = || ctx.name_of(register.name).to_owned();
        let bel = register
            .bel
            .ok_or_else(|| ClockSkewError::UnplacedRegister { cell: cell() })?;
        let loc = ctx.chipdb().bel_loc(bel);
        self.tiles
            .get(&(loc.x, loc.y))
            .copied()
            .ok_or_else(|| ClockSkewError::UnmeasuredTile {
                cell: cell(),
                x: loc.x,
                y: loc.y,
            })
    }
}

impl TileFile {
    fn pin_skew(&self) -> PinSkew {
        PinSkew {
            class: LaunchClass(self.region),
            launch_late_ns: self.launch_setup_ps * PS_IN_NS,
            launch_early_ns: self.launch_hold_ps * PS_IN_NS,
            capture_setup_ns: self.capture_setup_ps * PS_IN_NS,
            capture_hold_ns: self.capture_hold_ps * PS_IN_NS,
        }
    }
}

fn credits_ns(
    check: &'static str,
    regions: usize,
    rows_ps: &[Vec<f64>],
) -> Result<Vec<f64>, ClockSkewError> {
    if rows_ps.len() != regions || rows_ps.iter().any(|row| row.len() != regions) {
        return Err(ClockSkewError::CreditShape { check, regions });
    }
    Ok(rows_ps.iter().flatten().map(|ps| ps * PS_IN_NS).collect())
}
