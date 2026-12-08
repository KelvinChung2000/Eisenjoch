use std::fmt;

use rustc_hash::FxHashMap;
use thiserror::Error;

use super::{Command, Located, NamePattern};
use crate::chipdb::BelId;
use crate::context::Context;
use crate::flow::clock_period_ps;
use crate::frontend::IO_CELL_PREFIX;
use crate::netlist::{CellId, Property};
use crate::packer::fabulous::{self, pad_peer};
use crate::packer::PackerError;

#[derive(Debug, Error)]
pub enum ApplyError {
    #[error("PCF constraints need a FABulous chipdb, but this one is {0}")]
    Uarch(String),
    #[error("PCF line {line}: {fault}")]
    Command { line: usize, fault: ApplyFault },
}

#[derive(Debug, Error)]
pub enum ApplyFault {
    #[error("the design has no top-level port '{0}'")]
    UnknownPort(String),
    #[error("the design has no cell '{0}'")]
    UnknownCell(String),
    #[error("the design has no net '{0}'")]
    UnknownNet(String),
    #[error("the chipdb has no BEL '{0}'")]
    UnknownBel(String),
    #[error(transparent)]
    Port(#[from] PackerError),
    #[error("BEL {bel} has type {bel_type}, but IO cell {cell} has type {cell_type}")]
    BelType {
        bel: String,
        bel_type: String,
        cell: String,
        cell_type: String,
    },
    #[error("cell {cell} is already constrained to BEL {bel}")]
    AlreadyConstrained { cell: String, bel: String },
    #[error("BEL {bel} is already taken by cell {holder} on line {line}")]
    BelTaken {
        bel: String,
        holder: String,
        line: usize,
    },
    #[error("BEL {0} is prohibited")]
    Prohibited(String),
    #[error("no BEL matches '{0}'")]
    NoMatch(String),
    #[error("{0} is not supported yet")]
    Unsupported(&'static str),
}

/// What one command changed, for the log.
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    Bel { cell: String, bel: String },
    Frequency { net: String, mhz: f64 },
    ProhibitedBels { pattern: String, count: usize },
}

impl fmt::Display for Applied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bel { cell, bel } => write!(f, "Constrained {cell} to BEL {bel}"),
            Self::Frequency { net, mhz } => write!(f, "Constrained {net} to {mhz} MHz"),
            Self::ProhibitedBels { pattern, count } => {
                write!(f, "Prohibited {count} BELs matching '{pattern}'")
            }
        }
    }
}

/// Apply parsed PCF commands to an unpacked FABulous design, before packing.
///
/// `set_io` and `set_cell` write the `BEL` attribute the FABulous packer binds from. Fails on the
/// first command naming something the design or chipdb lacks, or a BEL taken twice.
pub fn apply(ctx: &mut Context, commands: &[Located]) -> Result<Vec<Applied>, ApplyError> {
    let uarch = ctx.chipdb().uarch();
    if uarch != fabulous::UARCH {
        return Err(ApplyError::Uarch(uarch.to_owned()));
    }
    let mut taken: FxHashMap<BelId, (String, usize)> = FxHashMap::default();
    commands
        .iter()
        .map(|located| {
            apply_one(ctx, located, &mut taken).map_err(|fault| ApplyError::Command {
                line: located.line,
                fault,
            })
        })
        .collect()
}

fn apply_one(
    ctx: &mut Context,
    located: &Located,
    taken: &mut FxHashMap<BelId, (String, usize)>,
) -> Result<Applied, ApplyFault> {
    match &located.command {
        Command::SetIo { port, pin } => {
            let buffer = ctx
                .design
                .cell_by_name(ctx.id(format!("{IO_CELL_PREFIX}{port}").as_str()))
                .ok_or_else(|| ApplyFault::UnknownPort(port.clone()))?;
            let io_cell = pad_peer(ctx, buffer)?;
            let bel = find_bel(ctx, pin)?;
            let bel_type = ctx.chipdb().bel_type(bel);
            let cell_type = ctx.name_of(ctx.design.cell(io_cell).cell_type);
            if bel_type != cell_type {
                return Err(ApplyFault::BelType {
                    bel: pin.clone(),
                    bel_type: bel_type.to_owned(),
                    cell: ctx.name_of(ctx.design.cell(io_cell).name).to_owned(),
                    cell_type: cell_type.to_owned(),
                });
            }
            constrain(ctx, io_cell, bel, pin, located.line, taken)
        }
        Command::SetCell { cell, bel: name } => {
            let cell_id = ctx
                .design
                .cell_by_name(ctx.id(cell.as_str()))
                .ok_or_else(|| ApplyFault::UnknownCell(cell.clone()))?;
            let bel = find_bel(ctx, name)?;
            constrain(ctx, cell_id, bel, name, located.line, taken)
        }
        Command::SetFrequency { net, mhz } => {
            let net_id = ctx
                .design
                .net_by_name(ctx.id(net.as_str()))
                .ok_or_else(|| ApplyFault::UnknownNet(net.clone()))?;
            ctx.design
                .net_edit(net_id)
                .set_clock_constraint(clock_period_ps(*mhz));
            Ok(Applied::Frequency {
                net: net.clone(),
                mhz: *mhz,
            })
        }
        Command::ProhibitBel(pattern) => prohibit_bels(ctx, pattern, taken),
        Command::ProhibitWire(_) => Err(ApplyFault::Unsupported("prohibit_wire")),
        Command::ProhibitPip(_) => Err(ApplyFault::Unsupported("prohibit_pip")),
        Command::SetPseudoPlug { .. } => Err(ApplyFault::Unsupported("set_pseudo_plug")),
    }
}

fn bel_name(ctx: &Context, bel: BelId) -> String {
    let chipdb = ctx.chipdb();
    format!("{}/{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel))
}

fn find_bel(ctx: &Context, name: &str) -> Result<BelId, ApplyFault> {
    ctx.chipdb()
        .bels()
        .find(|&bel| bel_name(ctx, bel) == name)
        .ok_or_else(|| ApplyFault::UnknownBel(name.to_owned()))
}

fn constrain(
    ctx: &mut Context,
    cell: CellId,
    bel: BelId,
    bel_label: &str,
    line: usize,
    taken: &mut FxHashMap<BelId, (String, usize)>,
) -> Result<Applied, ApplyFault> {
    let bel_attr = ctx.id("BEL");
    let info = ctx.design.cell(cell);
    let cell_name = ctx.name_of(info.name).to_owned();
    let existing = info
        .attrs
        .get(&bel_attr)
        .map(|attr| attr.as_str().to_owned())
        .or_else(|| info.bel.map(|bound| bel_name(ctx, bound)));
    if let Some(existing) = existing {
        return Err(ApplyFault::AlreadyConstrained {
            cell: cell_name,
            bel: existing,
        });
    }
    if ctx.is_bel_prohibited(bel) {
        return Err(ApplyFault::Prohibited(bel_label.to_owned()));
    }
    if let Some((holder, line)) = taken.get(&bel) {
        return Err(ApplyFault::BelTaken {
            bel: bel_label.to_owned(),
            holder: holder.clone(),
            line: *line,
        });
    }
    taken.insert(bel, (cell_name.clone(), line));
    let chipdb = ctx.chipdb();
    let attribute = format!("{}.{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel));
    ctx.design
        .cell_edit(cell)
        .set_attr(bel_attr, Property::string(attribute));
    Ok(Applied::Bel {
        cell: cell_name,
        bel: bel_label.to_owned(),
    })
}

fn prohibit_bels(
    ctx: &mut Context,
    pattern: &NamePattern,
    taken: &FxHashMap<BelId, (String, usize)>,
) -> Result<Applied, ApplyFault> {
    let matched: Vec<BelId> = ctx
        .chipdb()
        .bels()
        .filter(|&bel| pattern.matches(&bel_name(ctx, bel)))
        .collect();
    if matched.is_empty() {
        return Err(ApplyFault::NoMatch(pattern.source.clone()));
    }
    if let Some((bel, (holder, line))) = matched.iter().find_map(|bel| Some((bel, taken.get(bel)?)))
    {
        return Err(ApplyFault::BelTaken {
            bel: bel_name(ctx, *bel),
            holder: holder.clone(),
            line: *line,
        });
    }
    for &bel in &matched {
        ctx.prohibit_bel(bel);
    }
    Ok(Applied::ProhibitedBels {
        pattern: pattern.source.clone(),
        count: matched.len(),
    })
}
