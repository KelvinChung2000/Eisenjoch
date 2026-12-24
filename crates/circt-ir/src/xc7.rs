use himbaechel_db::chipdb::ChipDb;

use crate::target::{Capacity, Cost, Dsps, Picoseconds, Sites, TargetCosts};

const HALF_LUT: &str = "SLICE_LUTX";
const DSP: &str = "DSP48E1_DSP48E1";

/// The chip database lacks a BEL type of the 7-series.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("The chip database has no `{bel_type}` BEL. Pass the database of a 7-series device with DSP48E1 blocks.")]
pub struct NotXc7 {
    pub bel_type: &'static str,
}

/// The costs of a 7-series device, fitted to Yosys `synth_xilinx` for 4 to 32 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xc7 {
    pub capacity: Capacity,
}

impl Xc7 {
    pub const XC7A100T: Self = match Capacity::new(Sites(63400), Dsps(240)) {
        Some(capacity) => Self { capacity },
        None => unreachable!(),
    };

    pub fn from_chipdb(database: &ChipDb) -> Result<Self, NotXc7> {
        Self::from_bel_types(database.bels().map(|bel| database.bel_type(bel)))
    }

    /// Reads the capacity from the type of every BEL. A fracturable LUT has two BELs.
    pub fn from_bel_types<'t>(types: impl IntoIterator<Item = &'t str>) -> Result<Self, NotXc7> {
        let mut half_luts = 0;
        let mut dsps = 0;
        for bel_type in types {
            match bel_type {
                HALF_LUT => half_luts += 1,
                DSP => dsps += 1,
                _ => {}
            }
        }
        let missing = if half_luts == 0 { HALF_LUT } else { DSP };
        Capacity::new(Sites(half_luts / 2), Dsps(dsps))
            .map(|capacity| Self { capacity })
            .ok_or(NotXc7 { bel_type: missing })
    }
}

fn logic(sites: u32, delay: u32) -> Cost {
    Cost {
        sites: Sites(sites.into()),
        dsps: Dsps(0),
        delay: Picoseconds(delay.into()),
    }
}

impl TargetCosts for Xc7 {
    fn capacity(&self) -> Capacity {
        self.capacity
    }

    fn adder(&self, width: u32) -> Cost {
        logic(width, 1472 + 114 * width.div_ceil(4))
    }

    fn mux(&self, width: u32) -> Cost {
        logic(width, 707)
    }

    fn comparison(&self, width: u32) -> Cost {
        logic((2 * width).div_ceil(3), 1746 + 114 * width.div_ceil(8))
    }

    fn comparison_with_constant(&self, width: u32) -> Cost {
        logic((2 * width).div_ceil(5), 772 + 42 * width)
    }

    fn multiplier(&self, left: u32, right: u32) -> Cost {
        let tiles = |wide: u32, narrow: u32| wide.div_ceil(24) * narrow.div_ceil(17);
        let dsps = tiles(left, right).min(tiles(right, left));
        Cost {
            sites: Sites(0),
            dsps: Dsps(dsps.into()),
            delay: Picoseconds((2015 + 1255 * dsps).into()),
        }
    }
}
