use std::collections::{BTreeSet, HashMap, HashSet};

use himbaechel_db::chipdb::{BelDataPod, BelId, ChipDb};
use serde::Deserialize;

use super::TechnologyError;
use crate::target::{BlockKind, Blocks, Capacity, Sites};

/// The BELs that hold the LUTs of a device.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LutSites {
    bel: String,
    /// The number of BELs in one site. The parts of a fracturable LUT share a site.
    bels_for_each_site: u64,
}

/// The BELs that a pass counts on a device.
#[derive(Debug)]
pub(crate) struct NamedBels {
    lut_sites: Option<LutSites>,
    /// The BEL of each kind of block.
    blocks: Vec<String>,
    /// The pin that only the LUT BELs with a memory have.
    memory_pin: Option<String>,
}

impl NamedBels {
    pub(crate) fn new(
        lut_sites: Option<LutSites>,
        blocks: BTreeSet<String>,
        memory_pins: BTreeSet<String>,
    ) -> Result<Self, TechnologyError> {
        if blocks.len() > Blocks::MAX_KINDS {
            return Err(TechnologyError::BlockKinds(blocks.len()));
        }
        if let Some(LutSites {
            bel,
            bels_for_each_site: 0,
        }) = &lut_sites
        {
            return Err(TechnologyError::EmptySite { bel: bel.clone() });
        }
        if memory_pins.len() > 1 {
            let pins = memory_pins.into_iter().collect::<Vec<_>>().join("`, `");
            return Err(TechnologyError::MemoryPins { pins });
        }
        Ok(Self {
            lut_sites,
            blocks: blocks.into_iter().collect(),
            memory_pin: memory_pins.into_iter().next(),
        })
    }

    /// The LUT sites and the blocks of a device.
    pub(super) fn capacity(&self, database: &ChipDb) -> Result<Capacity, TechnologyError> {
        let sites = self.lut_sites.as_ref().ok_or(TechnologyError::NoLutSites)?;
        let kinds = self.blocks.iter().enumerate();
        let blocks = kinds.fold(Blocks::NONE, |blocks, (kind, bel)| {
            blocks + Blocks::of(BlockKind(kind), count(database, bel, |_| true))
        });
        let luts = count(database, &sites.bel, |_| true);
        let capacity = Capacity::new(Sites(luts / sites.bels_for_each_site), blocks);
        capacity.ok_or_else(|| TechnologyError::NoLutBel {
            bel: sites.bel.clone(),
        })
    }

    /// The LUT sites whose BELs have the pin that the cells name.
    pub(super) fn memory_sites(&self, database: &ChipDb) -> Result<Sites, TechnologyError> {
        let sites = self.lut_sites.as_ref().ok_or(TechnologyError::NoLutSites)?;
        let Some(pin) = &self.memory_pin else {
            return Ok(Sites(0));
        };
        let has_pin = |bel: &BelDataPod| {
            let mut pins = bel.pins.get().iter();
            pins.any(|candidate| database.constid_str(candidate.name()) == Some(pin))
        };
        match count(database, &sites.bel, has_pin) / sites.bels_for_each_site {
            0 => Err(TechnologyError::NoMemoryPin {
                bel: sites.bel.clone(),
                pin: pin.clone(),
            }),
            fitting => Ok(Sites(fitting)),
        }
    }

    /// The kinds of which there are blocks, with their BELs.
    pub(crate) fn kinds_in(&self, blocks: Blocks) -> impl Iterator<Item = (BlockKind, &str)> {
        let kinds = self.blocks.iter().enumerate();
        let kinds = kinds.map(|(kind, bel)| (BlockKind(kind), bel.as_str()));
        kinds.filter(move |(kind, _)| blocks.count(*kind) > 0)
    }

    /// Blocks with the BEL of a cell that multiplies or has a memory.
    pub(crate) fn blocks(&self, bel: &str, count: u64) -> Blocks {
        let kind = self.blocks.iter().position(|block| block == bel);
        let kind = kind.expect("the technology lists the BEL of each block");
        Blocks::of(BlockKind(kind), count)
    }
}

/// The types of the BELs in the tiles of a device.
pub(super) fn bel_types(database: &ChipDb) -> HashSet<&str> {
    let tiles = 0..database.num_tiles();
    let types = tiles.map(|tile| (database.tile_type_index(tile), tile));
    let one_of_each: HashMap<_, _> = types.collect();
    let bels = one_of_each.into_values().flat_map(|tile| {
        let bels = 0..database.tile_type(tile).bels.len() as i32;
        bels.map(move |at| database.bel_type(BelId::new(tile, at)))
    });
    bels.collect()
}

/// The number of BELs of a type that `fits` accepts. It looks at one tile of each type.
fn count(database: &ChipDb, bel_type: &str, fits: impl Fn(&BelDataPod) -> bool) -> u64 {
    let mut tiles = vec![Vec::new(); database.num_tile_types()];
    for tile in 0..database.num_tiles() {
        tiles[database.tile_type_index(tile) as usize].push(tile);
    }
    let counts = tiles.iter().filter_map(|tiles| {
        let first = *tiles.first()?;
        let bels = (0..database.tile_type(first).bels.len() as i32).map(|at| BelId::new(first, at));
        let bels = bels.filter(|bel| database.bel_type(*bel) == bel_type);
        let fitting = bels.filter(|bel| fits(database.bel_info(*bel)));
        Some(fitting.count() * tiles.len())
    });
    counts.sum::<usize>() as u64
}
