//! FASM features of a routed design, named by the chipdb's pip and BEL naming rule.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use thiserror::Error;

use crate::chipdb::{BelId, PipId, PseudoPip, UnknownPipFlags};
use crate::context::Context;
use crate::netlist::{CellInfo, NetInfo, Property};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureSetting {
    Enabled,
    Bits { lsb_first: Vec<bool> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FasmFeature {
    pub tile: String,
    pub feature: String,
    pub setting: FeatureSetting,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FasmError {
    #[error("Pip {pip} of net {net} has no FASM feature in the chipdb. Regenerate the chipdb with FASM data.")]
    PipWithoutFeature { pip: String, net: String },
    #[error("Pseudo-pip chain end {pip} of net {net} has no chain start upstream. Route the net through a whole FABulous pseudo-pip chain.")]
    PseudoPipWithoutStart { pip: String, net: String },
    #[error(transparent)]
    UnknownPipFlags(#[from] UnknownPipFlags),
    #[error("BEL {bel} of cell {cell} has no FASM prefix in the chipdb. Regenerate the chipdb with FASM data.")]
    BelWithoutPrefix { bel: String, cell: String },
    #[error("Cell {cell} is not placed on a BEL. Place the design before writing FASM.")]
    UnplacedCell { cell: String },
    #[error("Parameter {param} of cell {cell} is an integer with no bit width. Give it as a bit vector in the netlist.")]
    UnsizedParameter { cell: String, param: String },
    #[error(
        "Parameter {param} of cell {cell} has undefined bits '{bits}'. Set every bit to 0 or 1."
    )]
    UndefinedBits {
        cell: String,
        param: String,
        bits: String,
    },
    #[error("Feature {tile}.{feature} sets no bits, and FASM has no zero-width value.")]
    EmptyValue { tile: String, feature: String },
}

/// `features` as FASM text, one feature per line, in the form `fasm_toolkit` writes.
///
/// An enabled feature is `tile.feature`; a value is `tile.feature[w-1:0] = w'b<bits>`, most
/// significant set bit first. Fails on a value of no bits, which FASM cannot write.
pub fn fasm_text(features: &[FasmFeature]) -> Result<String, FasmError> {
    let mut text = String::new();
    for feature in features {
        text.push_str(&feature.tile);
        text.push('.');
        text.push_str(&feature.feature);
        if let FeatureSetting::Bits { lsb_first } = &feature.setting {
            let width = lsb_first.len();
            if width == 0 {
                return Err(FasmError::EmptyValue {
                    tile: feature.tile.clone(),
                    feature: feature.feature.clone(),
                });
            }
            let value: String = lsb_first
                .iter()
                .rev()
                .skip_while(|bit| !**bit)
                .map(|&bit| if bit { '1' } else { '0' })
                .collect();
            let value = if value.is_empty() { "0" } else { &value };
            text.push_str(&format!("[{}:0] = {width}'b{value}", width - 1));
        }
        text.push('\n');
    }
    if text.is_empty() {
        text.push('\n');
    }
    Ok(text)
}

/// Features of every bound pip and every BEL-placed cell parameter, sorted by tile then feature.
/// A FABulous pseudo-pip chain gives one feature, at its end pip. A region plug configures nothing.
///
/// Fails when the chipdb lacks FASM data, a chain is incomplete, a cell is unplaced or a parameter
/// has no exact bits.
pub fn fasm_features(ctx: &Context) -> Result<Vec<FasmFeature>, FasmError> {
    let mut features = pip_features(ctx)?;
    for (_, cell) in ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| cell.plug().is_none())
    {
        features.extend(cell_features(ctx, cell)?);
    }
    features.sort_by(|a, b| (&a.tile, &a.feature).cmp(&(&b.tile, &b.feature)));
    Ok(features)
}

fn pip_features(ctx: &Context) -> Result<Vec<FasmFeature>, FasmError> {
    let chipdb = ctx.chipdb();
    let mut features = Vec::new();
    for (_, net) in ctx.design.iter_alive_nets() {
        for pip in net.wires.values().filter_map(|binding| binding.pip) {
            let feature = match chipdb.pseudo_pip(pip)? {
                PseudoPip::Normal => chipdb
                    .pip_fasm_feature(pip)
                    .ok_or_else(|| FasmError::PipWithoutFeature {
                        pip: pip_name(ctx, pip),
                        net: ctx.name_of(net.name).to_owned(),
                    })?
                    .into_owned(),
                PseudoPip::Start | PseudoPip::Mid => continue,
                PseudoPip::End => pseudo_pip_chain_feature(ctx, net, pip)?,
            };
            features.push(FasmFeature {
                tile: chipdb.tile_name(pip.tile()),
                feature,
                setting: FeatureSetting::Enabled,
            });
        }
    }
    Ok(features)
}

/// The one feature of the pseudo-pip chain that `end` closes: `<end dst>.<start src>`, the
/// switch-matrix connection the chain configures, with bus indices `[N]` written `__N`.
fn pseudo_pip_chain_feature(ctx: &Context, net: &NetInfo, end: PipId) -> Result<String, FasmError> {
    let chipdb = ctx.chipdb();
    let mut pip = end;
    for _ in 0..net.wires.len() {
        let upstream = net
            .wires
            .get(&chipdb.pip_src_wire(pip))
            .and_then(|binding| binding.pip);
        let Some(upstream) = upstream else { break };
        if chipdb.pseudo_pip(upstream)? == PseudoPip::Start {
            return Ok(format!(
                "{}.{}",
                bus_index_names(chipdb.wire_name(chipdb.pip_dst_tile_wire(end))),
                bus_index_names(chipdb.wire_name(chipdb.pip_src_tile_wire(upstream))),
            ));
        }
        pip = upstream;
    }
    Err(FasmError::PseudoPipWithoutStart {
        pip: pip_name(ctx, end),
        net: ctx.name_of(net.name).to_owned(),
    })
}

fn bus_index_names(wire: &str) -> Cow<'_, str> {
    static BUS_INDEX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[(\d+)\]").expect("bus index pattern compiles"));
    BUS_INDEX.replace_all(wire, "__$1")
}

fn pip_name(ctx: &Context, pip: PipId) -> String {
    let chipdb = ctx.chipdb();
    format!(
        "{}/{}->{}",
        chipdb.tile_name(pip.tile()),
        chipdb.wire_name(chipdb.pip_src_tile_wire(pip)),
        chipdb.wire_name(chipdb.pip_dst_tile_wire(pip)),
    )
}

fn cell_features(ctx: &Context, cell: &CellInfo) -> Result<Vec<FasmFeature>, FasmError> {
    let cell_name = ctx.name_of(cell.name);
    let bel = cell.bel.ok_or_else(|| FasmError::UnplacedCell {
        cell: cell_name.to_owned(),
    })?;
    let prefix = bel_prefix(ctx, bel, cell_name)?;
    let tile = ctx.chipdb().tile_name(bel.tile());
    let mut features = Vec::new();
    for (param, value) in &cell.params {
        let param = ctx.name_of(*param);
        let feature = |name: String, setting: FeatureSetting| FasmFeature {
            tile: tile.clone(),
            feature: format!("{prefix}.{name}"),
            setting,
        };
        match value {
            Property::Int(_) => {
                return Err(FasmError::UnsizedParameter {
                    cell: cell_name.to_owned(),
                    param: param.to_owned(),
                });
            }
            Property::String(text) if is_undefined_bit_vector(text) => {
                return Err(FasmError::UndefinedBits {
                    cell: cell_name.to_owned(),
                    param: param.to_owned(),
                    bits: text.clone(),
                });
            }
            Property::String(text) => {
                features.push(feature(format!("{param}.{text}"), FeatureSetting::Enabled));
            }
            Property::BitVector(bits) if bits.is_empty() => {
                return Err(FasmError::UnsizedParameter {
                    cell: cell_name.to_owned(),
                    param: param.to_owned(),
                });
            }
            Property::BitVector(bits) if !bits.chars().all(|c| matches!(c, '0' | '1')) => {
                return Err(FasmError::UndefinedBits {
                    cell: cell_name.to_owned(),
                    param: param.to_owned(),
                    bits: bits.clone(),
                });
            }
            Property::BitVector(bits) if bits == "1" => {
                features.push(feature(param.to_owned(), FeatureSetting::Enabled));
            }
            Property::BitVector(bits) if bits == "0" => {}
            Property::BitVector(bits) => {
                let lsb_first = bits.chars().rev().map(|bit| bit == '1').collect();
                features.push(feature(
                    param.to_owned(),
                    FeatureSetting::Bits { lsb_first },
                ));
            }
        }
    }
    Ok(features)
}

fn bel_prefix<'a>(ctx: &'a Context, bel: BelId, cell: &str) -> Result<&'a str, FasmError> {
    let chipdb = ctx.chipdb();
    chipdb
        .bel_fasm_prefix(bel)
        .ok_or_else(|| FasmError::BelWithoutPrefix {
            bel: format!("{}/{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel)),
            cell: cell.to_owned(),
        })
}

fn is_undefined_bit_vector(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| matches!(c, '0' | '1' | 'x' | 'X' | 'z' | 'Z'))
        && text.chars().any(|c| !matches!(c, '0' | '1'))
}
