/// A device whose wires, BELs and PIPs show each fact has an empty section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceSection {
    pub luts: Vec<LutType>,
    pub logic_cells: Vec<LogicCell>,
    /// The BEL types that take a cell of the same type before placement.
    pub clock_buffers: Vec<String>,
    /// The switches lead to a BEL pin from few wires only, so a place is legal if a path of each
    /// net leads to it.
    pub sparse_switches: bool,
    pub contexts: Option<Contexts>,
    /// Only the tile types that have a fact of [`TileType`].
    pub tile_types: Vec<TileType>,
}

/// The BELs of a tile are there once for each configuration that the device cycles through, the
/// ones of the first configuration at the lowest z.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contexts {
    pub count: u32,
    /// The wires of this type lead to the next configuration.
    pub crossing_wire_type: String,
}

/// The BELs of one type that hold a LUT and a register behind it, and the cells that become one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogicCell {
    pub bel_type: String,
    /// The parameter that holds the table.
    pub table: String,
    /// The table inputs. Input `i` is bit `i` of the address in the table.
    pub inputs: Vec<String>,
    pub output: String,
    /// The parameter that puts the register before the output.
    pub register: String,
    pub optional_pins: Vec<OptionalPin>,
    /// The end of the name of the cell timing for each parameter that is set, in this order.
    pub timing_suffixes: Vec<(String, String)>,
    pub tables: Vec<TableCell>,
    pub registers: Vec<RegisterCell>,
    pub configured: Vec<ConfiguredCell>,
    /// A cell whose type starts with this text has to be one of the cells above.
    pub reserved_prefix: Option<String>,
}

/// A pin that the BEL reads if `parameter` has the value `set`, or if `output` has a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionalPin {
    pub pin: String,
    pub parameter: String,
    pub set: bool,
    pub output: Option<String>,
}

/// A cell that has a table of the first `inputs` inputs, on pins with the names of the BEL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableCell {
    pub cell_type: String,
    pub inputs: u32,
    /// The parameters of the BEL that the cell sets unless `parameters` gives them.
    pub settings: Vec<(String, bool)>,
    /// The parameter of the BEL for each one-bit parameter of the cell.
    pub parameters: Vec<(String, String)>,
}

/// A cell that is a register.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisterCell {
    pub cell_type: String,
    pub data: String,
    /// The BEL pin for each other port of the cell.
    pub ports: Vec<(String, String)>,
    /// The constant on each BEL pin that no port of the cell has.
    pub ties: Vec<(String, bool)>,
    pub settings: Vec<(String, bool)>,
}

/// A cell that has the parameters of the BEL already. A port that `ports` does not name has the
/// name of its pin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfiguredCell {
    pub cell_type: String,
    pub ports: Vec<(String, String)>,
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
    pub chains: PipChains,
}

/// The PIPs that one feature configures together. Its name has the wire after the last PIP and the
/// wire before the first one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PipChains {
    pub starts: Vec<u32>,
    pub middles: Vec<u32>,
    pub ends: Vec<u32>,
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
