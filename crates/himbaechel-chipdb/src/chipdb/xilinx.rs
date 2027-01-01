//! The records that nextpnr's `xilinx` architecture adds to a chip database.

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::validate::Fault;
use super::{BelDataPod, ChipDb, ChipDbError, RawRecords, RelSlice};

pub const XILINX_UARCH: &str = "xilinx";

/// The site of a BEL or PIP, numbered in its tile, and the variant of the site that has it.
/// A site such as an I/O block has one set of BELs for each variant.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SiteKey {
    pub site: u16,
    pub variant: u8,
}

impl SiteKey {
    /// `None` for a BEL or PIP outside every site.
    pub fn unpack(packed: i32) -> Option<Self> {
        let [variant, low, high, _] = packed.to_le_bytes();
        (packed >= 0).then_some(Self {
            site: u16::from_le_bytes([low, high]),
            variant,
        })
    }

    pub fn pack(self) -> i32 {
        let [low, high] = self.site.to_le_bytes();
        i32::from_le_bytes([self.variant, low, high, 0])
    }
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C, packed)]
pub(super) struct XilinxTilePod {
    pub(super) name_prefix: i32,
    pub(super) name_xy: [i16; 2],
    pub(super) sites: RelSlice<XilinxSitePod>,
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C, packed)]
pub(super) struct XilinxSitePod {
    pub(super) name_prefix: i32,
    pub(super) xy: [i16; 2],
    pub(super) xy_in_tile: [i16; 2],
    pub(super) interconnect_xy: [i16; 2],
    pub(super) variants: RelSlice<i32>,
}

/// A site of the device, such as `SLICE_X38Y58`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XilinxSite {
    pub name: String,
    pub tile: i32,
    /// The start of the names of its BELs and wires in the tile, such as `SLICE_X0Y0`.
    pub name_in_tile: String,
}

impl ChipDb {
    /// `None` for a BEL outside every site and for every BEL of another architecture.
    pub fn site_key(&self, bel: &BelDataPod) -> Option<SiteKey> {
        match self.uarch() {
            XILINX_UARCH => SiteKey::unpack(bel.site),
            _ => None,
        }
    }

    /// Every named site, in tile order. Empty for every other architecture.
    pub fn xilinx_sites(&self) -> Result<Vec<XilinxSite>, ChipDbError> {
        let mut sites = Vec::new();
        if self.uarch() != XILINX_UARCH {
            return Ok(sites);
        }
        for (tile, instance) in (0..).zip(self.chip_info().tile_insts.get()) {
            let record = self.extra_data::<XilinxTilePod>("xilinx_tile", &instance.extra_data)?;
            let Some(record) = record else {
                continue;
            };
            for site in self.extra_list("xilinx_tile.sites", &record.sites)? {
                let index = site.name_prefix;
                let prefix = self.constid_str(index).ok_or_else(|| {
                    self.site("xilinx_tile.sites.name_prefix", site)
                        .fault(Fault::MissingConstId { index })
                })?;
                let name = |[x, y]: [i16; 2]| format!("{prefix}_X{x}Y{y}");
                sites.push(XilinxSite {
                    name: name(site.xy),
                    tile,
                    name_in_tile: name(site.xy_in_tile),
                });
            }
        }
        Ok(sites)
    }
}
