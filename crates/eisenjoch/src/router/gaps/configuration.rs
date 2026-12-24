//! The configuration bits that pips need, as the FASM section of the chip database gives them.

use rustc_hash::FxHashMap;

use crate::chipdb::fasm_section::{FasmSection, Pip, PipKind, TileType};
use crate::chipdb::PipId;
use crate::context::Context;

/// One configuration bit of a tile. Two features that give it different values exclude each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConfigBit {
    pub tile: i32,
    pub number: u32,
}

/// Which pips can be configured, and the bits that each one needs.
#[derive(Clone, Debug)]
pub enum PipConfiguration<'a> {
    /// No bits are known, so every pip can be on beside every other.
    Unknown,
    Known(DesignBits<'a>),
}

/// The bits that a design sets, on a chip database that says what each pip needs.
#[derive(Clone, Debug)]
pub struct DesignBits<'a> {
    section: &'a FasmSection,
    values: FxHashMap<ConfigBit, bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigurationError {
    #[error("chip database {chipdb} has no FASM section, so the bits of its pips are not known. Regenerate it with a FASM section, or route with PipConfiguration::Unknown.")]
    NoFasmSection { chipdb: String },
    #[error("bit {} of tile {} is already set to {}. Remove one of the two settings that disagree.", bit.number, bit.tile, u8::from(*held))]
    BitConflict { bit: ConfigBit, held: bool },
    #[error("bound pip {pip} disagrees with another bound pip on bit {} of tile {}. Unbind one of them.", bit.number, bit.tile)]
    BoundPipConflict { pip: PipId, bit: ConfigBit },
}

impl<'a> DesignBits<'a> {
    /// The bits of every pip bound in `ctx`. Fails when the chip database has no FASM section or
    /// two of the pips disagree.
    pub fn of_bound_pips(ctx: &'a Context) -> Result<Self, ConfigurationError> {
        let chipdb = ctx.chipdb();
        let no_section = || ConfigurationError::NoFasmSection {
            chipdb: chipdb.name().to_owned(),
        };
        let mut design = Self {
            section: chipdb.fasm().ok_or_else(no_section)?,
            values: FxHashMap::default(),
        };
        let mut pips: Vec<PipId> = ctx.bound_pips().map(|(pip, ..)| pip).collect();
        pips.sort_unstable();
        for pip in pips {
            for (bit, value) in pip_bits(design.section, pip) {
                if design.held(bit, value) != value {
                    return Err(ConfigurationError::BoundPipConflict { pip, bit });
                }
            }
        }
        Ok(design)
    }

    /// States that the design sets `bit` to `value`. Fails when it has the other value already.
    pub fn set(&mut self, bit: ConfigBit, value: bool) -> Result<(), ConfigurationError> {
        let held = self.held(bit, value);
        match held == value {
            true => Ok(()),
            false => Err(ConfigurationError::BitConflict { bit, held }),
        }
    }

    /// The value of `bit`, which is `value` from now on if it had none.
    fn held(&mut self, bit: ConfigBit, value: bool) -> bool {
        *self.values.entry(bit).or_insert(value)
    }
}

impl PipConfiguration<'_> {
    /// Whether the section names everything that switches `pip` on.
    #[inline]
    pub(super) fn can_configure(&self, pip: PipId) -> bool {
        let Self::Known(design) = self else {
            return true;
        };
        let (_, names) = named_pip(design.section, pip);
        names.is_some_and(|names| names.kind != PipKind::Undocumented && !names.elsewhere)
    }

    /// The bits that switch `pip` on, with the value of each.
    pub(super) fn bits(&self, pip: PipId) -> impl Iterator<Item = (ConfigBit, bool)> + '_ {
        let section = match self {
            Self::Unknown => None,
            Self::Known(design) => Some(design.section),
        };
        let bits = section.map(|section| pip_bits(section, pip));
        bits.into_iter().flatten()
    }

    /// The first bit of `pip` that the design sets to the other value.
    pub(super) fn disagreement(&self, pip: PipId) -> Option<ConfigBit> {
        let Self::Known(design) = self else {
            return None;
        };
        pip_bits(design.section, pip)
            .find(|(bit, value)| (design.values.get(bit)).is_some_and(|held| held != value))
            .map(|(bit, _)| bit)
    }
}

fn named_pip(section: &FasmSection, pip: PipId) -> (&TileType, Option<&Pip>) {
    let tile = &section.tiles[pip.tile() as usize];
    let tile_type = &section.tile_types[tile.tile_type as usize];
    (tile_type, tile_type.pips[pip.index() as usize].as_ref())
}

fn pip_bits(section: &FasmSection, pip: PipId) -> impl Iterator<Item = (ConfigBit, bool)> + '_ {
    let (tile_type, names) = named_pip(section, pip);
    let features = names
        .into_iter()
        .flat_map(|names| names.feature.iter().chain(&names.needs));
    features
        .flat_map(|&feature| &tile_type.features[feature as usize].bits)
        .filter(|bit| bit.address == 0)
        .map(move |bit| {
            let (tile, number) = (pip.tile(), bit.number);
            (ConfigBit { tile, number }, bit.value)
        })
}
