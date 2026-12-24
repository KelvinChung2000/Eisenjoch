/// Area in LUT sites and the delay of the slowest path in picoseconds.
///
/// A LUT site is one LUT position of a slice. A carry chain needs one site per
/// bit even where the LUT function already exists elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cost {
    pub sites: u32,
    pub delay: u32,
}

/// What word-level operators cost on a device. A pass asks it before it makes
/// a rewrite whose gain depends on the device.
pub trait TargetCosts: Send + Sync {
    /// An adder or a subtractor of two operands. Each bit of one operand may be a
    /// function of up to four signals at no extra cost.
    fn adder(&self, width: u32) -> Cost;

    fn mux(&self, width: u32) -> Cost;

    /// An unsigned order comparison of two variables.
    fn comparison(&self, width: u32) -> Cost;

    fn comparison_with_constant(&self, width: u32) -> Cost;

    /// A multiplier of two unsigned operands with these active widths.
    fn multiplier(&self, left: u32, right: u32) -> Cost;
}

/// The costs of a 7-series device, fitted to Yosys `synth_xilinx` for 4 to 32 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xc7 {
    /// The price of one DSP48E1 in LUT sites.
    pub sites_per_dsp: u32,
}

impl Default for Xc7 {
    /// The ratio of the xc7a100t, 63400 LUTs to 240 DSP48E1.
    fn default() -> Self {
        Self { sites_per_dsp: 264 }
    }
}

impl TargetCosts for Xc7 {
    fn adder(&self, width: u32) -> Cost {
        Cost {
            sites: width,
            delay: 1472 + 114 * width.div_ceil(4),
        }
    }

    fn mux(&self, width: u32) -> Cost {
        Cost {
            sites: width,
            delay: 707,
        }
    }

    fn comparison(&self, width: u32) -> Cost {
        Cost {
            sites: (2 * width).div_ceil(3),
            delay: 1746 + 114 * width.div_ceil(8),
        }
    }

    fn comparison_with_constant(&self, width: u32) -> Cost {
        Cost {
            sites: (2 * width).div_ceil(5),
            delay: 772 + 42 * width,
        }
    }

    fn multiplier(&self, left: u32, right: u32) -> Cost {
        let tiles = |wide: u32, narrow: u32| wide.div_ceil(24) * narrow.div_ceil(17);
        let dsps = tiles(left, right).min(tiles(right, left));
        Cost {
            sites: dsps * self.sites_per_dsp,
            delay: 2015 + 1255 * dsps,
        }
    }
}
