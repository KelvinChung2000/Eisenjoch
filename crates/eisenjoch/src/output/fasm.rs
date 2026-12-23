//! FASM features of a routed design, named by the FASM section of the chip database.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use rustc_hash::FxHashSet;
use thiserror::Error;

use crate::chipdb::fasm_section::{FasmSection, Pip, PipKind, Tile, TileType};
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
    #[error("Chip database {chipdb} has no FASM names. Regenerate it with a generator that writes a FASM section.")]
    NoFasmSection { chipdb: String },
    #[error("Pip {pip} of net {net} is inside a site, and the FASM section does not say what configures it. Write the design as routed JSON.")]
    PipInsideSite { pip: String, net: String },
    #[error(
        "Pip {pip} of net {net} has unknown configuration bits. Route the net without this pip."
    )]
    UndocumentedPip { pip: String, net: String },
    #[error("Pip {pip} of net {net} also needs features in other tiles, and the FASM section does not name them. Route the net without this pip.")]
    PipNeedsOtherTiles { pip: String, net: String },
    #[error("Pseudo-pip chain end {pip} of net {net} has no chain start upstream. Route the net through a whole FABulous pseudo-pip chain.")]
    PseudoPipWithoutStart { pip: String, net: String },
    #[error(transparent)]
    UnknownPipFlags(#[from] UnknownPipFlags),
    #[error("BEL {bel} of cell {cell} has no feature prefix in the FASM section. Remove the parameters of the cell, or place it on a BEL with a prefix.")]
    BelWithoutPrefix { bel: String, cell: String },
    #[error("Parameter {param} of cell {cell} needs feature {feature}, which the FASM section does not have. Give the cell a parameter that names a feature of its BEL.")]
    UnknownFeature {
        cell: String,
        param: String,
        feature: String,
    },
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

/// The FASM names of a chip database, by the tiles, pips and BELs of the database.
pub(super) struct FasmNames<'a> {
    ctx: &'a Context,
    section: &'a FasmSection,
    /// The name of each feature with the FASM tile type that has it.
    features: FxHashSet<(u32, &'a str)>,
}

impl<'a> FasmNames<'a> {
    pub(super) fn of(ctx: &'a Context) -> Result<Self, FasmError> {
        let section = fasm_section(ctx)?;
        let features = (0..)
            .zip(&section.tile_types)
            .flat_map(|(index, tile_type)| {
                (tile_type.features.iter()).map(move |feature| (index, feature.name.as_str()))
            })
            .collect();
        Ok(Self {
            ctx,
            section,
            features,
        })
    }

    fn tile(&self, tile: i32) -> &'a Tile {
        &self.section.tiles[tile as usize]
    }

    fn tile_type(&self, tile: i32) -> &'a TileType {
        &self.section.tile_types[self.tile(tile).tile_type as usize]
    }

    fn pip(&self, pip: PipId) -> Option<&'a Pip> {
        self.tile_type(pip.tile()).pips[pip.index() as usize].as_ref()
    }

    fn has_feature(&self, tile: i32, name: &str) -> bool {
        self.features.contains(&(self.tile(tile).tile_type, name))
    }

    /// The features that switch `pip` on. A pip without configuration bits has a feature too.
    fn pip_features(&self, net: &NetInfo, pip: PipId) -> Result<Vec<String>, FasmError> {
        let fault = |fault: fn(String, String) -> FasmError| {
            let net = self.ctx.name_of(net.name).to_owned();
            Err(fault(pip_name(self.ctx, pip), net))
        };
        match self.pip(pip) {
            None => fault(|pip, net| FasmError::PipInsideSite { pip, net }),
            Some(names) if names.kind == PipKind::Undocumented => {
                fault(|pip, net| FasmError::UndocumentedPip { pip, net })
            }
            Some(names) if names.elsewhere => {
                fault(|pip, net| FasmError::PipNeedsOtherTiles { pip, net })
            }
            Some(names) => {
                let of_tile = &self.tile_type(pip.tile()).features;
                Ok((names.feature.iter().chain(&names.needs))
                    .map(|&feature| of_tile[feature as usize].name.clone())
                    .collect())
            }
        }
    }

    /// The name of the site that holds `bel`.
    pub(super) fn site_name(&self, bel: BelId) -> Option<&'a str> {
        let site = self.ctx.chipdb().bel_fasm_site(bel)?;
        Some(&self.tile(bel.tile()).sites[site as usize])
    }

    fn bel_prefix(&self, bel: BelId) -> Option<&'a str> {
        let site = self.ctx.chipdb().bel_fasm_site(bel)?;
        self.tile_type(bel.tile()).sites[site as usize]
            .prefix
            .as_deref()
    }
}

/// The FASM names of the chip database. Fails when it has none.
pub fn fasm_section(ctx: &Context) -> Result<&FasmSection, FasmError> {
    let chipdb = ctx.chipdb();
    chipdb.fasm().ok_or_else(|| FasmError::NoFasmSection {
        chipdb: chipdb.name().to_owned(),
    })
}

/// Features of every bound pip and every BEL-placed cell parameter, sorted by tile then feature.
/// A FABulous pseudo-pip chain gives one feature, at its end pip. A region plug configures nothing.
///
/// Fails when the FASM section does not name what the design uses, a chain is incomplete, a cell
/// is unplaced or a parameter has no exact bits.
pub fn fasm_features(ctx: &Context) -> Result<Vec<FasmFeature>, FasmError> {
    let names = FasmNames::of(ctx)?;
    let mut features = pip_features(ctx, &names)?;
    for (_, cell) in ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| cell.plug().is_none())
    {
        features.extend(cell_features(ctx, &names, cell)?);
    }
    features.sort_by(|a, b| (&a.tile, &a.feature).cmp(&(&b.tile, &b.feature)));
    Ok(features)
}

fn pip_features(ctx: &Context, names: &FasmNames) -> Result<Vec<FasmFeature>, FasmError> {
    let mut features = Vec::new();
    for (_, net) in ctx.design.iter_alive_nets() {
        for pip in net.wires.values().filter_map(|binding| binding.pip) {
            let of_pip = match ctx.chipdb().pseudo_pip(pip)? {
                PseudoPip::Normal => names.pip_features(net, pip)?,
                PseudoPip::Start | PseudoPip::Mid => continue,
                PseudoPip::End => vec![pseudo_pip_chain_feature(ctx, net, pip)?],
            };
            features.extend(of_pip.into_iter().map(|feature| FasmFeature {
                tile: names.tile(pip.tile()).name.clone(),
                feature,
                setting: FeatureSetting::Enabled,
            }));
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

pub(super) fn pip_name(ctx: &Context, pip: PipId) -> String {
    let chipdb = ctx.chipdb();
    format!(
        "{}/{}->{}",
        chipdb.tile_name(pip.tile()),
        chipdb.wire_name(chipdb.pip_src_tile_wire(pip)),
        chipdb.wire_name(chipdb.pip_dst_tile_wire(pip)),
    )
}

pub(super) fn bel_name(ctx: &Context, bel: BelId) -> String {
    let chipdb = ctx.chipdb();
    format!("{}/{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel))
}

pub(super) fn cell_features(
    ctx: &Context,
    names: &FasmNames,
    cell: &CellInfo,
) -> Result<Vec<FasmFeature>, FasmError> {
    let cell_name = ctx.name_of(cell.name);
    let bel = cell.bel.ok_or_else(|| FasmError::UnplacedCell {
        cell: cell_name.to_owned(),
    })?;
    let tile = &names.tile(bel.tile()).name;
    let mut features = Vec::new();
    for (&param, value) in &cell.params {
        let param = ctx.name_of(param);
        let Some((name, setting)) = parameter_feature(cell_name, param, value)? else {
            continue;
        };
        let prefix = (names.bel_prefix(bel)).ok_or_else(|| FasmError::BelWithoutPrefix {
            bel: bel_name(ctx, bel),
            cell: cell_name.to_owned(),
        })?;
        let feature = format!("{prefix}.{name}");
        if !names.has_feature(bel.tile(), &feature) {
            return Err(FasmError::UnknownFeature {
                cell: cell_name.to_owned(),
                param: param.to_owned(),
                feature: format!("{tile}.{feature}"),
            });
        }
        features.push(FasmFeature {
            tile: tile.clone(),
            feature,
            setting,
        });
    }
    Ok(features)
}

/// The feature that `param` sets, relative to the BEL. `None` for a cleared bit.
fn parameter_feature(
    cell: &str,
    param: &str,
    value: &Property,
) -> Result<Option<(String, FeatureSetting)>, FasmError> {
    let unsized_parameter = || FasmError::UnsizedParameter {
        cell: cell.to_owned(),
        param: param.to_owned(),
    };
    let undefined_bits = |bits: &str| FasmError::UndefinedBits {
        cell: cell.to_owned(),
        param: param.to_owned(),
        bits: bits.to_owned(),
    };
    Ok(match value {
        Property::Int(_) => return Err(unsized_parameter()),
        Property::String(text) if is_undefined_bit_vector(text) => {
            return Err(undefined_bits(text));
        }
        Property::String(text) => Some((format!("{param}.{text}"), FeatureSetting::Enabled)),
        Property::BitVector(bits) if bits.is_empty() => return Err(unsized_parameter()),
        Property::BitVector(bits) if !bits.chars().all(|c| matches!(c, '0' | '1')) => {
            return Err(undefined_bits(bits));
        }
        Property::BitVector(bits) if bits == "1" => {
            Some((param.to_owned(), FeatureSetting::Enabled))
        }
        Property::BitVector(bits) if bits == "0" => None,
        Property::BitVector(bits) => {
            let lsb_first = bits.chars().rev().map(|bit| bit == '1').collect();
            Some((param.to_owned(), FeatureSetting::Bits { lsb_first }))
        }
    })
}

fn is_undefined_bit_vector(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| matches!(c, '0' | '1' | 'x' | 'X' | 'z' | 'Z'))
        && text.chars().any(|c| !matches!(c, '0' | '1'))
}
