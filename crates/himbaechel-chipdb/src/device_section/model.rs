/// A device without LUTs and without sites has an empty section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceSection {
    pub luts: Vec<LutType>,
    /// Only the tile types that have a site or a LUT slot.
    pub tile_types: Vec<TileType>,
}

/// The BELs of one type that hold a LUT. Two of them that share input wires are a fractured LUT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LutType {
    pub bel_type: String,
    /// The table inputs. Input `i` is bit `i` of the address in the table.
    pub inputs: Vec<String>,
    pub output: String,
    /// The output of the half that has fewer inputs.
    pub lower_output: Option<String>,
    /// The parameter of a cell that holds its table.
    pub table: String,
    /// The pins that only a memory uses: its write address, clock and write enable.
    pub write_port: Vec<String>,
    pub write_data: Vec<String>,
    /// A cell with one of these attributes is a memory or a shift register.
    pub mode_attributes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TileType {
    /// The tile type of the chip data.
    pub chip_type: u32,
    pub sites: Vec<Site>,
    /// The wires outside the site that feed each LUT slot, in the order of [`LutType::inputs`].
    pub lut_inputs: Vec<Vec<u32>>,
    /// The PIPs that no net may use.
    pub blocked_pips: Vec<u32>,
}

/// The wires that a PIP enters or leaves, and what the site has in one variant only.
/// A BEL is in the site that has the wires of its pins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Site {
    pub wires: Vec<u32>,
    /// The first one is variant 1. A site is in variant 0 when it uses none of them.
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Variant {
    pub bels: Vec<u32>,
    pub pips: Vec<u32>,
}
