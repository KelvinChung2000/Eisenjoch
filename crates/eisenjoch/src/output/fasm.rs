//! FASM features of a routed design, named by the FASM section of the chip database.

use std::borrow::Cow;
use std::sync::LazyLock;

use fasm::{Address, Annotation, Line, SetFeature, Value, ValueFormat};
use num_bigint::BigUint;
use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;

use super::routed_json::bel_name;
use crate::chipdb::fasm_section::{FasmSection, Pip, PipKind, Tile, TileType};
use crate::chipdb::{BelId, PipId};
use crate::context::Context;
use crate::netlist::{CellInfo, NetInfo, Property};

/// The names in annotated FASM, which [`annotated_fasm_text`] writes.
pub mod annotation {
    /// The program that wrote the file. The first line has it, with the next three.
    pub const PRODUCER: &str = "producer";
    pub const VERSION: &str = "version";
    pub const PART: &str = "part";
    pub const DESIGN: &str = "design";
    /// A placed cell, on a line with its [`SITE`].
    pub const CELL: &str = "cell";
    pub const SITE: &str = "site";
    /// The net of a routed feature.
    pub const NET: &str = "net";

    /// The value of [`PRODUCER`].
    pub const EISENJOCH: &str = "eisenjoch";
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
    #[error("Pip {pip} of net {net} ends a pip chain, and the net has no start of the chain upstream. Route the net through a whole chain.")]
    PipChainWithoutStart { pip: String, net: String },
    #[error("BEL {bel} of cell {cell} has no feature prefix in the FASM section. Remove the parameters of the cell, or place it on a BEL with a prefix.")]
    BelWithoutPrefix { bel: String, cell: String },
    #[error("Parameter {param} of cell {cell} needs feature {feature}, which the FASM section does not have. Give the cell a parameter that names a feature of its BEL.")]
    UnknownFeature {
        cell: String,
        param: String,
        feature: String,
    },
    #[error("BEL {bel} of cell {cell} is not one site of the FASM section. Write FASM without annotations.")]
    BelWithoutSite { bel: String, cell: String },
    #[error("The chip database serves the parts {}. Name one of them as the part of the design.", parts.join(", "))]
    UnnamedPart { parts: Vec<String> },
    #[error("The chip database does not serve the part {part}. Name one of its parts: {}.", parts.join(", "))]
    UnknownPart { part: String, parts: Vec<String> },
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
}

/// The FASM names of a chip database, by the tiles, pips and BELs of the database.
struct FasmNames<'a> {
    ctx: &'a Context,
    section: &'a FasmSection,
    /// The name of each feature with the FASM tile type that has it.
    features: FxHashSet<(u32, &'a str)>,
    /// The place in a chain of each pip that is in one, by the chip tile type.
    chain_places: FxHashMap<(i32, i32), ChainPlace>,
}

/// The place of a pip in a chain that one feature configures.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChainPlace {
    Start,
    Middle,
    End,
}

fn chain_places(ctx: &Context) -> FxHashMap<(i32, i32), ChainPlace> {
    let section = ctx.chipdb().device().into_iter();
    let tile_types = section.flat_map(|section| &section.tile_types);
    let places = tile_types.flat_map(|tile_type| {
        let chains = &tile_type.chains;
        let places = [
            (&chains.starts, ChainPlace::Start),
            (&chains.middles, ChainPlace::Middle),
            (&chains.ends, ChainPlace::End),
        ];
        let chip_type = tile_type.chip_type as i32;
        places.into_iter().flat_map(move |(pips, place)| {
            pips.iter()
                .map(move |&pip| ((chip_type, pip as i32), place))
        })
    });
    places.collect()
}

impl<'a> FasmNames<'a> {
    fn of(ctx: &'a Context) -> Result<Self, FasmError> {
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
            chain_places: chain_places(ctx),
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

    fn chain_place(&self, pip: PipId) -> Option<ChainPlace> {
        let chip_type = self.ctx.chipdb().tile_type_index(pip.tile());
        self.chain_places.get(&(chip_type, pip.index())).copied()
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

    fn site_name(&self, bel: BelId) -> Option<&'a str> {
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

/// The routed design as FASM text, one feature per line. Fails as [`fasm_features`] does.
pub fn fasm_text(ctx: &Context) -> Result<String, FasmError> {
    let features = fasm_features(ctx)?;
    Ok(fasm::to_text(features.into_iter().map(Line::from)))
}

/// [`fasm_text`] with annotations that name the parts of the design, for a tool that needs more
/// than the bits. A first line describes the file. Then each placed cell has a line with its site,
/// and each feature of a routed pip has its net. The canonical form is that of [`fasm_text`].
///
/// Fails as [`fasm_features`] and [`design_part`] do, and for a cell on a BEL without a site.
pub fn annotated_fasm_text(ctx: &Context, part: Option<&str>) -> Result<String, FasmError> {
    let names = FasmNames::of(ctx)?;
    let head = annotated([
        (annotation::PRODUCER, annotation::EISENJOCH),
        (annotation::VERSION, env!("CARGO_PKG_VERSION")),
        (annotation::PART, design_part(ctx, part)?),
        (annotation::DESIGN, ctx.name_of(ctx.design.top_module)),
    ]);
    let mut sites = placed_cells(ctx)
        .map(|cell| cell_site(ctx, &names, cell))
        .collect::<Result<Vec<_>, _>>()?;
    sites.sort_unstable();
    let sites = sites
        .into_iter()
        .map(|(cell, site)| annotated([(annotation::CELL, cell), (annotation::SITE, site)]));
    let features = (design_features(ctx, &names)?.into_iter()).map(|feature| Line {
        set_feature: Some(feature.set),
        ..annotated(feature.net.map(|net| (annotation::NET, net)))
    });
    Ok(fasm::to_text(
        std::iter::once(head).chain(sites).chain(features),
    ))
}

/// The part of the chip database that `part` names. `None` stands for the only one.
pub fn design_part<'a>(ctx: &'a Context, part: Option<&str>) -> Result<&'a str, FasmError> {
    let parts = &fasm_section(ctx)?.parts;
    match (part, parts.as_slice()) {
        (None, [only]) => Ok(only),
        (None, _) => Err(FasmError::UnnamedPart {
            parts: parts.clone(),
        }),
        (Some(part), _) => {
            let found = parts.iter().find(|name| *name == part);
            found
                .map(String::as_str)
                .ok_or_else(|| FasmError::UnknownPart {
                    part: part.to_owned(),
                    parts: parts.clone(),
                })
        }
    }
}

fn annotated<'a>(annotations: impl IntoIterator<Item = (&'a str, &'a str)>) -> Line {
    let annotations = annotations.into_iter();
    Line {
        annotations: annotations
            .map(|(name, text)| Annotation::from_text(name, text))
            .collect(),
        ..Line::default()
    }
}

/// Every cell but the plugs of regions, which configure nothing.
fn placed_cells(ctx: &Context) -> impl Iterator<Item = &CellInfo> {
    let cells = ctx.design.iter_alive_cells().map(|(_, cell)| cell);
    cells.filter(|cell| cell.plug().is_none())
}

fn cell_site<'a>(
    ctx: &'a Context,
    names: &FasmNames<'a>,
    cell: &CellInfo,
) -> Result<(&'a str, &'a str), FasmError> {
    let bel = cell_bel(ctx, cell)?;
    let cell = ctx.name_of(cell.name);
    let site = names
        .site_name(bel)
        .ok_or_else(|| FasmError::BelWithoutSite {
            bel: bel_name(ctx, bel),
            cell: cell.to_owned(),
        })?;
    Ok((cell, site))
}

fn cell_bel(ctx: &Context, cell: &CellInfo) -> Result<BelId, FasmError> {
    cell.bel.ok_or_else(|| FasmError::UnplacedCell {
        cell: ctx.name_of(cell.name).to_owned(),
    })
}

/// A feature that the design sets, with the net that a routed one belongs to.
struct DesignFeature<'a> {
    set: SetFeature,
    net: Option<&'a str>,
}

/// Features of every bound pip and placed cell parameter, sorted by name. A pip chain
/// gives one feature, at its end pip.
///
/// Fails when the FASM section does not name what the design uses, a chain is incomplete, a cell
/// is unplaced or a parameter has no exact bits.
pub fn fasm_features(ctx: &Context) -> Result<Vec<SetFeature>, FasmError> {
    let features = design_features(ctx, &FasmNames::of(ctx)?)?;
    Ok(features.into_iter().map(|feature| feature.set).collect())
}

fn design_features<'a>(
    ctx: &'a Context,
    names: &FasmNames<'a>,
) -> Result<Vec<DesignFeature<'a>>, FasmError> {
    let mut features = pip_features(ctx, names)?;
    for cell in placed_cells(ctx) {
        let of_cell = cell_features(ctx, names, cell)?.into_iter();
        features.extend(of_cell.map(|set| DesignFeature { set, net: None }));
    }
    features.sort_by(|a, b| (a.set.feature(), a.net).cmp(&(b.set.feature(), b.net)));
    Ok(features)
}

fn pip_features<'a>(
    ctx: &'a Context,
    names: &FasmNames<'a>,
) -> Result<Vec<DesignFeature<'a>>, FasmError> {
    let mut features = Vec::new();
    for (_, net) in ctx.design.iter_alive_nets() {
        for pip in net.wires.values().filter_map(|binding| binding.pip) {
            let of_pip = match names.chain_place(pip) {
                None => names.pip_features(net, pip)?,
                Some(ChainPlace::Start | ChainPlace::Middle) => continue,
                Some(ChainPlace::End) => vec![pip_chain_feature(names, net, pip)?],
            };
            let tile = &names.tile(pip.tile()).name;
            let of_pip = of_pip.into_iter();
            features.extend(of_pip.map(|name| DesignFeature {
                set: SetFeature::enabled(format!("{tile}.{name}"), None),
                net: Some(ctx.name_of(net.name)),
            }));
        }
    }
    Ok(features)
}

/// The one feature of the pip chain that `end` closes: `<end dst>.<start src>`, the
/// switch-matrix connection the chain configures, with bus indices `[N]` written `__N`.
fn pip_chain_feature(
    names: &FasmNames<'_>,
    net: &NetInfo,
    end: PipId,
) -> Result<String, FasmError> {
    let ctx = names.ctx;
    let chipdb = ctx.chipdb();
    let mut pip = end;
    for _ in 0..net.wires.len() {
        let upstream = net
            .wires
            .get(&chipdb.pip_src_wire(pip))
            .and_then(|binding| binding.pip);
        let Some(upstream) = upstream else { break };
        if names.chain_place(upstream) == Some(ChainPlace::Start) {
            return Ok(format!(
                "{}.{}",
                bus_index_names(chipdb.wire_name(chipdb.pip_dst_tile_wire(end))),
                bus_index_names(chipdb.wire_name(chipdb.pip_src_tile_wire(upstream))),
            ));
        }
        pip = upstream;
    }
    Err(FasmError::PipChainWithoutStart {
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

fn cell_features(
    ctx: &Context,
    names: &FasmNames,
    cell: &CellInfo,
) -> Result<Vec<SetFeature>, FasmError> {
    let cell_name = ctx.name_of(cell.name);
    let bel = cell_bel(ctx, cell)?;
    let tile = &names.tile(bel.tile()).name;
    let mut features = Vec::new();
    for (&param, value) in &cell.params {
        let param = ctx.name_of(param);
        let Some(setting) = parameter_feature(cell_name, param, value)? else {
            continue;
        };
        let prefix = (names.bel_prefix(bel)).ok_or_else(|| FasmError::BelWithoutPrefix {
            bel: bel_name(ctx, bel),
            cell: cell_name.to_owned(),
        })?;
        let in_tile = format!("{prefix}.{}", setting.feature());
        let feature = format!("{tile}.{in_tile}");
        if !names.has_feature(bel.tile(), &in_tile) {
            return Err(FasmError::UnknownFeature {
                cell: cell_name.to_owned(),
                param: param.to_owned(),
                feature,
            });
        }
        features.push(setting.renamed(feature));
    }
    Ok(features)
}

/// The feature that `param` sets, relative to the BEL. `None` for a cleared bit.
fn parameter_feature(
    cell: &str,
    param: &str,
    value: &Property,
) -> Result<Option<SetFeature>, FasmError> {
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
        Property::String(text) => Some(SetFeature::enabled(format!("{param}.{text}"), None)),
        Property::BitVector(bits) if bits.is_empty() => return Err(unsized_parameter()),
        Property::BitVector(bits) if !bits.chars().all(|c| matches!(c, '0' | '1')) => {
            return Err(undefined_bits(bits));
        }
        Property::BitVector(bits) if bits == "1" => Some(SetFeature::enabled(param, None)),
        Property::BitVector(bits) if bits == "0" => None,
        Property::BitVector(bits) => {
            let high = u32::try_from(bits.len() - 1).expect("a parameter has fewer than 2^32 bits");
            let address = Address::range(high, 0).expect("no index is below 0");
            let value = Value {
                bits: BigUint::parse_bytes(bits.as_bytes(), 2).expect("each bit is 0 or 1"),
                format: ValueFormat::Binary,
            };
            let feature = SetFeature::assigned(param, Some(address), value);
            Some(feature.expect("the address has one index for each bit"))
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
