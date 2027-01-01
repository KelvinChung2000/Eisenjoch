use super::{BelDataPod, ChipDb, RawRecords};
use crate::netlist::PortType;

/// A package pad. It has one BEL for each variant of its site, and a design can put the pad
/// on one variant and its I/O buffer on another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pad {
    bels: Vec<usize>,
}

impl Pad {
    /// The BELs of the pad in its tile type, in the order of the variants. There is at least one.
    pub fn bels(&self) -> &[usize] {
        &self.bels
    }
}

impl BelDataPod {
    /// Whether the BEL is a bare package pad. nextpnr also flags an I/O buffer that includes its
    /// pad as a package pin, but such a BEL has input or output pins.
    pub fn is_pad(&self) -> bool {
        let inout = PortType::InOut as i32;
        self.flags & Self::FLAG_PKGPIN != 0 && self.pins.get().iter().all(|pin| pin.dir() == inout)
    }
}

impl ChipDb {
    /// The package pads of the tile type at `index`.
    pub fn pads(&self, index: i32) -> Vec<Pad> {
        let bels = self.tile_type_by_index(index).bels.get();
        let mut pads = Vec::<(Option<u16>, Pad)>::new();
        for (index, bel) in bels.iter().enumerate().filter(|(_, bel)| bel.is_pad()) {
            let site = self.site_key(bel).map(|key| key.site);
            let same = |(other, _): &&mut (Option<u16>, Pad)| site.is_some() && *other == site;
            match pads.iter_mut().find(same) {
                Some((_, pad)) => pad.bels.push(index),
                None => pads.push((site, Pad { bels: vec![index] })),
            }
        }
        pads.into_iter().map(|(_, pad)| pad).collect()
    }
}
