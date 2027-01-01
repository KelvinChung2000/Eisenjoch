use std::collections::{BTreeSet, HashMap, HashSet};

use eisenjoch_db::chipdb::{BelDataPod, BelId, ChipDb};

use super::TechnologyError;
use crate::target::{BlockKind, Blocks, Capacity, Sites};

/// The BELs that hold the LUTs of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LutSites {
    pub(crate) bel: String,
    /// The number of BELs that the largest LUT takes. The parts of a fracturable LUT share
    /// a site.
    pub(crate) bels: u64,
    /// The LUT sites that it takes.
    pub(crate) area: u64,
}

impl LutSites {
    fn among(&self, bels: u64) -> Sites {
        Sites(bels / self.bels * self.area)
    }
}

/// The BELs that a pass counts on a device.
#[derive(Debug)]
pub(crate) struct NamedBels {
    lut_sites: LutSites,
    /// The BEL of each kind of block.
    blocks: Vec<String>,
    /// The pin that only the LUT BELs with a memory have.
    memory_pin: Option<String>,
}

impl NamedBels {
    pub(crate) fn new(
        lut_sites: LutSites,
        mut blocks: BTreeSet<String>,
        memory_pins: BTreeSet<String>,
    ) -> Result<Self, TechnologyError> {
        blocks.remove(&lut_sites.bel);
        if blocks.len() > Blocks::MAX_KINDS {
            return Err(TechnologyError::BlockKinds(blocks.len()));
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
        let sites = &self.lut_sites;
        let kinds = self.blocks.iter().enumerate();
        let blocks = kinds.fold(Blocks::NONE, |blocks, (kind, bel)| {
            blocks + Blocks::of(BlockKind(kind), count(database, bel, |_| true))
        });
        let luts = count(database, &sites.bel, |_| true);
        let capacity = Capacity::new(sites.among(luts), blocks);
        capacity.ok_or_else(|| TechnologyError::NoLutBel {
            bel: sites.bel.clone(),
        })
    }

    /// The LUT sites whose BELs have the pin that the cells name.
    pub(super) fn memory_sites(&self, database: &ChipDb) -> Result<Sites, TechnologyError> {
        let sites = &self.lut_sites;
        let Some(pin) = &self.memory_pin else {
            return Ok(Sites(0));
        };
        let has_pin = |bel: &BelDataPod| {
            let mut pins = bel.pins.get().iter();
            pins.any(|candidate| database.constid_str(candidate.name()) == Some(pin))
        };
        match sites.among(count(database, &sites.bel, has_pin)) {
            Sites(0) => Err(TechnologyError::NoMemoryPin {
                bel: sites.bel.clone(),
                pin: pin.clone(),
            }),
            fitting => Ok(fitting),
        }
    }

    /// The kinds of which there are blocks, with their BELs.
    pub(crate) fn kinds_in(&self, blocks: Blocks) -> impl Iterator<Item = (BlockKind, &str)> {
        let kinds = self.blocks.iter().enumerate();
        let kinds = kinds.map(|(kind, bel)| (BlockKind(kind), bel.as_str()));
        kinds.filter(move |(kind, _)| blocks.count(*kind) > 0)
    }

    /// Blocks with the BEL of a cell that multiplies or has a memory. The BEL of the LUTs is
    /// no block.
    pub(crate) fn blocks(&self, bel: &str, count: u64) -> Blocks {
        if bel == self.lut_sites.bel {
            return Blocks::NONE;
        }
        let kind = self.blocks.iter().position(|block| block == bel);
        let kind = kind.expect("the technology lists the BEL of each block");
        Blocks::of(BlockKind(kind), count)
    }
}

/// The types of the BELs in the tiles of a device.
pub(super) fn bel_types(database: &ChipDb) -> HashSet<&str> {
    let tiles = 0..database.num_tiles();
    let types = tiles.map(|tile| (database.tile_type_index(tile), tile));
    let one_of_each: HashMap<i32, _> = types.collect();
    let bels = one_of_each.into_values().flat_map(|tile| {
        let bels = 0..database.num_bels_in_tile(tile) as i32;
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
        let bels = database
            .bels_of_type(database.tile_type_index(first))
            .iter();
        let bels = bels.filter(|bel| database.constid_str(bel.bel_type()) == Some(bel_type));
        let fitting = bels.filter(|bel| fits(bel));
        Some(fitting.count() * tiles.len())
    });
    counts.sum::<usize>() as u64
}
