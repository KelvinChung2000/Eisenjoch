use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::TechnologyError;
use crate::target::{BlockKind, Blocks, Capacity, Sites};

/// The BELs that hold the LUTs of a device.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LutSites {
    bel: String,
    /// The number of BELs in one site. The parts of a fracturable LUT share a site.
    bels_for_each_site: u64,
}

/// The BELs that a pass counts on a device, and the devices that the manifest names.
#[derive(Debug)]
pub(crate) struct Devices {
    lut_sites: Option<LutSites>,
    /// The BEL of each kind of block.
    blocks: Vec<String>,
    named: BTreeMap<String, BTreeMap<String, u64>>,
}

impl Devices {
    pub(super) fn new(
        lut_sites: Option<LutSites>,
        blocks: BTreeSet<String>,
        named: BTreeMap<String, BTreeMap<String, u64>>,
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
        let mut counts = named.iter().flat_map(|(device, counts)| {
            let bels = counts.keys();
            bels.map(move |bel| (device, bel))
        });
        let is_unknown = |bel: &String| {
            !blocks.contains(bel) && lut_sites.as_ref().is_none_or(|sites| sites.bel != *bel)
        };
        if let Some((device, bel)) = counts.find(|(_, bel)| is_unknown(bel)) {
            return Err(TechnologyError::UnknownBel {
                device: device.clone(),
                bel: bel.clone(),
            });
        }
        for (device, counts) in &named {
            let mut bels = lut_sites.iter().map(|sites| &sites.bel).chain(&blocks);
            if let Some(bel) = bels.find(|bel| !counts.contains_key(*bel)) {
                return Err(TechnologyError::UncountedBel {
                    device: device.clone(),
                    bel: bel.clone(),
                });
            }
        }
        Ok(Self {
            lut_sites,
            blocks: blocks.into_iter().collect(),
            named,
        })
    }

    pub(super) fn named(&self, name: &str) -> Result<Capacity, TechnologyError> {
        let counts = self.named.get(name);
        let counts = counts.ok_or_else(|| TechnologyError::UnknownDevice {
            name: name.to_owned(),
            known: self.named.keys().cloned().collect::<Vec<_>>().join(", "),
        })?;
        self.capacity(counts.iter().map(|(bel, count)| (bel.as_str(), *count)))
    }

    pub(super) fn capacity<'t>(
        &self,
        bels: impl IntoIterator<Item = (&'t str, u64)>,
    ) -> Result<Capacity, TechnologyError> {
        let sites = self.lut_sites.as_ref().ok_or(TechnologyError::NoLutSites)?;
        let mut luts = 0;
        let mut blocks = Blocks::NONE;
        for (bel, count) in bels {
            if bel == sites.bel {
                luts += count;
            } else if let Some(kind) = self.kind(bel) {
                blocks = blocks + Blocks::of(kind, count);
            }
        }
        let capacity = Capacity::new(Sites(luts / sites.bels_for_each_site), blocks);
        capacity.ok_or_else(|| TechnologyError::NoLutBel {
            bel: sites.bel.clone(),
        })
    }

    /// Blocks with the BEL of a shape.
    pub(crate) fn blocks(&self, bel: &str, count: u64) -> Blocks {
        let kind = self.kind(bel);
        Blocks::of(
            kind.expect("the technology lists the BEL of each shape"),
            count,
        )
    }

    fn kind(&self, bel: &str) -> Option<BlockKind> {
        self.blocks
            .iter()
            .position(|block| block == bel)
            .map(BlockKind)
    }
}
