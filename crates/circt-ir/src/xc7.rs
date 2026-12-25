use himbaechel_db::chipdb::ChipDb;

use crate::target::{
    Capacity, Cost, Delay, Delays, Dsps, Extent, LutCost, LutLibrary, NarrowArithmetic,
    OperandLimit, Picoseconds, Sites, TargetCosts,
};

const HALF_LUT: &str = "SLICE_LUTX";
const DSP: &str = "DSP48E1_DSP48E1";

const DSP_A_WIDTH: u32 = 25;
const DSP_B_WIDTH: u32 = 18;
const MIN_OPERAND: u32 = 2;
const MIN_PRODUCT: u32 = 9;

const DELAYS: Delays = Delays {
    register: Picoseconds(303),
    lut: Picoseconds(480),
    multiply: Picoseconds(2649),
    multiply_to_register: Picoseconds(1416),
    registered_product: Picoseconds(1671),
    accumulate: Picoseconds(1625),
    cascade: Picoseconds(1255),
    uncertainty: 0.11,
};

const NARROW_ARITHMETIC: NarrowArithmetic = NarrowArithmetic {
    sum: OperandLimit {
        variables: 3,
        with_constant: 6,
    },
    comparison: OperandLimit {
        variables: 8,
        with_constant: 64,
    },
};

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
        delay: Delay::of_all_bits(Picoseconds(delay.into())),
    }
}

fn shared(width: u32, count: u64, for_each_lut: u64, delay: u32) -> Cost {
    Cost {
        sites: Sites((u64::from(width) * count).div_ceil(for_each_lut)),
        ..logic(0, delay)
    }
}

impl TargetCosts for Xc7 {
    fn capacity(&self) -> Capacity {
        self.capacity
    }

    fn adder(&self, width: u32) -> Cost {
        let mut adder = logic(width, 1250);
        adder.delay.carry = Picoseconds(222) + Picoseconds(114) * width.div_ceil(4).into();
        adder
    }

    fn mux(&self, width: u32) -> Cost {
        logic(width, 707)
    }

    fn choices(&self, width: u32, count: u64) -> Cost {
        shared(width, count, 4, 236)
    }

    fn gates(&self, width: u32, count: u64) -> Cost {
        shared(width, count, 10, 177)
    }

    fn memory(&self, depth: u64, width: u32) -> Cost {
        match depth {
            0..=64 => logic((4 * width).div_ceil(3), 1000),
            _ => logic(0, 2454),
        }
    }

    fn comparison(&self, width: u32) -> Cost {
        logic((2 * width).div_ceil(3), 1746 + 114 * width.div_ceil(8))
    }

    fn comparison_with_constant(&self, width: u32) -> Cost {
        logic((2 * width).div_ceil(5), 772 + 42 * width)
    }

    fn multiplier(&self, left: Extent, right: Extent, width: u32) -> Option<Cost> {
        let dsps = Dsps(dsps(left, right, width));
        (dsps > Dsps(0)).then(|| Cost {
            sites: Sites(0),
            dsps,
            delay: Delay::of_all_bits(DELAYS.multiply + DELAYS.cascade * (dsps.0 - 1)),
        })
    }

    fn delays(&self) -> Delays {
        DELAYS
    }

    fn luts(&self) -> LutLibrary {
        let lut = LutCost {
            area: 1,
            delay: DELAYS.lut,
        };
        LutLibrary::new(vec![lut; 6]).expect("the costs do not depend on the size")
    }

    fn narrow_arithmetic(&self) -> NarrowArithmetic {
        NARROW_ARITHMETIC
    }
}

/// The DSP48E1 blocks that the `mul2dsp` rules of Yosys make for a multiplier.
fn dsps(left: Extent, right: Extent, width: u32) -> u64 {
    let is_signed = |extent: Extent| extent.signed || extent.width >= width;
    let signed = (left.signed && left.width < width) || (right.signed && right.width < width);
    let operand =
        |extent: Extent| extent.width.min(width) + u32::from(signed && !is_signed(extent));
    let wide = operand(left).max(operand(right));
    let narrow = operand(left).min(operand(right));
    if narrow < MIN_OPERAND || width < MIN_PRODUCT {
        return 0;
    }
    let sign_bit = u32::from(!signed);
    tiles(wide + sign_bit, narrow + sign_bit, width, width)
}

/// Counts the blocks of a signed multiplier whose product has `width` bits, of
/// which the low `used` ones have a use.
fn tiles(wide: u32, narrow: u32, width: u32, used: u32) -> u64 {
    if used == 0 || wide < MIN_OPERAND || narrow < MIN_OPERAND || width < MIN_PRODUCT {
        return 0;
    }
    let (split, other, limit) = if wide > DSP_A_WIDTH {
        (wide, narrow, DSP_A_WIDTH)
    } else if narrow > DSP_B_WIDTH {
        (narrow, wide, DSP_B_WIDTH)
    } else {
        return 1;
    };
    let tile = |part: u32, width: u32, index: u32| {
        let used = used.saturating_sub(index * (DSP_B_WIDTH - 1));
        if limit == DSP_A_WIDTH {
            tiles(part, other, width, used)
        } else {
            tiles(other, part, width, used)
        }
    };
    let count = (split - limit).div_ceil(DSP_B_WIDTH - 1);
    let last = split - count * (DSP_B_WIDTH - 1);
    let full: u64 = (0..count)
        .map(|index| tile(DSP_B_WIDTH, width.min(other + DSP_B_WIDTH), index))
        .sum();
    full + tile(last, other + last, count)
}
