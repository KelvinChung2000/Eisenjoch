//! `#[repr(C, packed)]` mirrors of upstream nextpnr-himbaechel's chipdb.h (version 6); field
//! order is the file layout and must not change. Name fields are `i32` constids resolved
//! through `ConstIdDataPod`. Databases must come from upstream's `himbaechel_dbgen`.

use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

use super::relptr::{RelPtr, RelSlice};

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelPinPod {
    /// Pin name (constid index).
    pub name: i32,
    /// Wire index in the tile's wire array.
    pub wire: i32,
    /// Port direction (PortType as i32).
    pub dir: i32,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelDataPod {
    /// BEL name (constid index).
    pub name: i32,
    /// BEL type (constid index, e.g. "LUT6", "FF").
    pub bel_type: i32,
    pub z: i16,
    pub padding: i16,
    /// Flags: bits [7..0] for himbaechel use, [31..8] for user use.
    pub flags: u32,
    /// 64 bits of general data (first 32 bits).
    pub site: i32,
    /// 64 bits of general data (second 32 bits).
    pub checker_idx: i32,
    pub pins: RelSlice<BelPinPod>,
    pub extra_data: RelPtr<u8>,
}

impl BelDataPod {
    pub const FLAG_GLOBAL: u32 = 0x01;
    pub const FLAG_HIDDEN: u32 = 0x02;

    #[inline]
    pub fn bel_type(&self) -> i32 {
        unsafe { crate::read_packed!(*self, bel_type) }
    }

    #[inline]
    pub fn z(&self) -> i16 {
        unsafe { crate::read_packed!(*self, z) }
    }

    #[inline]
    pub fn name(&self) -> i32 {
        unsafe { crate::read_packed!(*self, name) }
    }
}

impl BelPinPod {
    #[inline]
    pub fn name(&self) -> i32 {
        unsafe { crate::read_packed!(*self, name) }
    }

    #[inline]
    pub fn dir(&self) -> i32 {
        unsafe { crate::read_packed!(*self, dir) }
    }

    #[inline]
    pub fn wire(&self) -> i32 {
        unsafe { crate::read_packed!(*self, wire) }
    }
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelPinRefPod {
    /// BEL index within the tile.
    pub bel: i32,
    /// Pin name (constid index).
    pub pin: i32,
}

impl BelPinRefPod {
    #[inline]
    pub fn bel(&self) -> i32 {
        unsafe { crate::read_packed!(*self, bel) }
    }

    #[inline]
    pub fn pin(&self) -> i32 {
        unsafe { crate::read_packed!(*self, pin) }
    }
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileWireDataPod {
    /// Wire name (constid index).
    pub name: i32,
    /// Wire type/category (constid index).
    pub wire_type: i32,
    pub tile_wire: i32,
    pub const_value: i32,
    pub flags: i32,
    /// Timing index; used only when wire is not part of a node.
    pub timing_idx: i32,
    /// PIPs that drive this wire (indices into tile's pip array), as stored.
    /// Walk the fabric through [`RoutingGraph`](super::RoutingGraph).
    pub pips_uphill: RelSlice<i32>,
    /// PIPs driven by this wire (indices into tile's pip array), as stored.
    /// Walk the fabric through [`RoutingGraph`](super::RoutingGraph).
    pub pips_downhill: RelSlice<i32>,
    pub bel_pins: RelSlice<BelPinRefPod>,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PipDataPod {
    /// Source wire index in the tile's wire array.
    pub src_wire: i32,
    /// Destination wire index in the tile's wire array.
    pub dst_wire: i32,
    pub pip_type: u32,
    pub flags: u32,
    /// Index into timing data (-1 if no timing data).
    pub timing_idx: i32,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct RelTileWireRefPod {
    /// Delta X from the reference tile.
    pub dx: i16,
    /// Delta Y from the reference tile.
    pub dy: i16,
    /// Wire index in the target tile's wire array.
    pub wire: i16,
}

/// Wires across tiles that form one logical routing node.
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct NodeShapePod {
    pub tile_wires: RelSlice<RelTileWireRefPod>,
    pub timing_idx: i32,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct GroupDataPod {
    /// Group name (constid index).
    pub name: i32,
    /// Group type (constid index).
    pub group_type: i32,
    pub group_bels: RelSlice<i32>,
    pub group_wires: RelSlice<i32>,
    pub group_pips: RelSlice<i32>,
    pub group_groups: RelSlice<i32>,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileTypePod {
    /// Tile type name (constid index).
    pub type_name: i32,
    pub bels: RelSlice<BelDataPod>,
    pub wires: RelSlice<TileWireDataPod>,
    pub pips: RelSlice<PipDataPod>,
    pub groups: RelSlice<GroupDataPod>,
    pub extra_data: RelPtr<u8>,
}

/// A wire reference within a tile routing shape, using relative node refs.
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct RelNodeRefPod {
    /// Relative X-coord, or a special mode value.
    pub dx_mode: i16,
    /// Normally, relative Y-coord.
    pub dy: i16,
    /// Normally, node index in tile (x+dx, y+dy).
    pub wire: u16,
}

impl RelNodeRefPod {
    /// Wire is entirely internal to a single tile.
    pub const MODE_TILE_WIRE: i16 = 0x7000;
    /// This is the root; {wire, dy} form the node shape index.
    pub const MODE_IS_ROOT: i16 = 0x7001;
    /// Special case for row constant nets.
    pub const MODE_ROW_CONST: i16 = 0x7002;
    /// Special case for global constant nets.
    pub const MODE_GLB_CONST: i16 = 0x7003;
    /// Start of user-defined special modes.
    pub const MODE_USR_BEGIN: i16 = 0x7010;
}

/// Per-tile routing shape, mapping wires to nodes.
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileRoutingShapePod {
    pub wire_to_node: RelSlice<RelNodeRefPod>,
    pub timing_index: i32,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileInstPod {
    /// Tile name prefix (constid index).
    pub name_prefix: i32,
    /// Index into `ChipInfoPod::tile_types`.
    pub tile_type: i32,
    /// Index into `ChipInfoPod::tile_shapes`.
    pub shape: i32,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PadInfoPod {
    /// Package pin name (constid index).
    pub package_pin: i32,
    /// Tile name (constid index), as upstream `getBelByName` takes it.
    pub tile: i32,
    /// BEL name within the tile (constid index).
    pub bel: i32,
    /// Pin function name (constid index).
    pub pad_function: i32,
    pub pad_bank: i32,
    pub flags: u32,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PackageInfoPod {
    /// Package name (constid index).
    pub name: i32,
    pub pads: RelSlice<PadInfoPod>,
    pub extra_data: RelPtr<u8>,
}

/// Four-corner timing value (fast/slow x min/max).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TimingValue {
    pub fast_min: i32,
    pub fast_max: i32,
    pub slow_min: i32,
    pub slow_max: i32,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PipTimingPod {
    pub int_delay: TimingValue,
    pub in_cap: TimingValue,
    pub out_res: TimingValue,
    pub flags: u32,
}

impl PipTimingPod {
    pub const UNBUFFERED: u32 = 0x1;
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct NodeTimingPod {
    pub cap: TimingValue,
    pub res: TimingValue,
    pub delay: TimingValue,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPinCombArcPod {
    /// Input pin (constid index).
    pub input: i32,
    pub delay: TimingValue,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPinRegArcPod {
    /// Clock pin (constid index).
    pub clock: i32,
    pub edge: i32,
    pub setup: TimingValue,
    pub hold: TimingValue,
    pub clk_q: TimingValue,
}

/// Cell pin timing data.
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPinTimingPod {
    /// Pin name (constid index).
    pub pin: i32,
    /// Flags (FLAG_CLK = 1).
    pub flags: i32,
    pub comb_arcs: RelSlice<CellPinCombArcPod>,
    pub reg_arcs: RelSlice<CellPinRegArcPod>,
}

impl CellPinTimingPod {
    pub const FLAG_CLK: i32 = 1;
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellTimingPod {
    /// Type variant (constid index).
    pub type_variant: i32,
    pub pins: RelSlice<CellPinTimingPod>,
}

#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct SpeedGradePod {
    /// Speed grade name (constid index).
    pub name: i32,
    pub pip_classes: RelSlice<PipTimingPod>,
    pub node_classes: RelSlice<NodeTimingPod>,
    pub cell_types: RelSlice<CellTimingPod>,
    pub extra_data: RelPtr<u8>,
}

/// Constid strings. Ids `1..known_id_count` are compiled into C++ nextpnr from the uarch's
/// `constids.inc` and absent from the file; supply them via
/// [`ChipDb::load_with_known_constids`](super::ChipDb::load_with_known_constids).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ConstIdDataPod {
    /// Number of ids the arch compiles in ahead of `bba_ids`.
    pub known_id_count: i32,
    /// ID strings, one RelPtr per constid index.
    pub bba_ids: RelSlice<RelPtr<u8>>,
}

/// Root structure; the file starts with a `RelPtr<ChipInfoPod>` at offset 0.
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ChipInfoPod {
    /// Magic number (must be 0x00ca7ca7).
    pub magic: i32,
    /// Format version number (must match CHIPDB_VERSION = 6).
    pub version: i32,
    /// Grid width in tiles.
    pub width: i32,
    /// Grid height in tiles.
    pub height: i32,
    /// Micro-architecture name (null-terminated string).
    pub uarch: RelPtr<u8>,
    /// Chip name (null-terminated string).
    pub name: RelPtr<u8>,
    /// Generator tool name (null-terminated string).
    pub generator: RelPtr<u8>,
    pub tile_types: RelSlice<TileTypePod>,
    /// Array of tile instances (one per grid position).
    pub tile_insts: RelSlice<TileInstPod>,
    pub node_shapes: RelSlice<NodeShapePod>,
    pub tile_shapes: RelSlice<TileRoutingShapePod>,
    pub packages: RelSlice<PackageInfoPod>,
    pub speed_grades: RelSlice<SpeedGradePod>,
    pub extra_constids: RelPtr<ConstIdDataPod>,
    pub extra_data: RelPtr<u8>,
}

/// Cell type + port pair in a packing rule (matches C++ Cell_port_POD).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPortPod {
    /// Cell type (constid index).
    pub cell_type: i32,
    /// Port name (constid index).
    pub port: i32,
}

/// A packing rule stored in chipdb extra_data (matches C++ Packing_rule_POD).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PackingRulePod {
    pub driver: CellPortPod,
    pub user: CellPortPod,
    pub width: i32,
    pub base_z: i32,
    pub rel_x: i32,
    pub rel_y: i32,
    pub rel_z: i32,
    pub flag: i32,
}

impl PackingRulePod {
    pub const FLAG_BASE_RULE: i32 = 0x01;
    pub const FLAG_ABS_RULE: i32 = 0x02;

    #[inline]
    pub fn flag(&self) -> i32 {
        unsafe { crate::read_packed!(*self, flag) }
    }

    #[inline]
    pub fn rel_x(&self) -> i32 {
        unsafe { crate::read_packed!(*self, rel_x) }
    }

    #[inline]
    pub fn rel_y(&self) -> i32 {
        unsafe { crate::read_packed!(*self, rel_y) }
    }

    #[inline]
    pub fn rel_z(&self) -> i32 {
        unsafe { crate::read_packed!(*self, rel_z) }
    }

    #[inline]
    pub fn base_z(&self) -> i32 {
        unsafe { crate::read_packed!(*self, base_z) }
    }
}

impl CellPortPod {
    #[inline]
    pub fn cell_type(&self) -> i32 {
        unsafe { crate::read_packed!(*self, cell_type) }
    }

    #[inline]
    pub fn port(&self) -> i32 {
        unsafe { crate::read_packed!(*self, port) }
    }
}

/// Chip-level extra data containing packing rules (matches C++ Chip_extra_data_POD).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ChipExtraDataPod {
    pub context: i32,
    pub real_bel_count: i32,
    pub packing_rules: RelSlice<PackingRulePod>,
}

/// How a FABulous BEL pin reaches the routing fabric (matches C++ `Bel_pin_flag_POD`).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelPinFlagPod {
    pub pin: i32,
    pub flags: i32,
}

impl BelPinFlagPod {
    /// Only other BELs of the tile drive the pin, so its driver must share the cell's macro.
    pub const FLAG_INTERNAL: i32 = 0x01;
    /// The pin's wire is shared with pins of other BELs in the tile.
    pub const FLAG_SHARED: i32 = 0x02;
}

/// A FABulous BEL's configuration context and pin flags (matches C++ `Bel_extra_data_POD`).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelExtraDataPod {
    pub context: i32,
    pub pin_flags: RelSlice<BelPinFlagPod>,
}

/// The FASM name of a pip feature or BEL feature prefix, held in its `extra_data`.
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct FasmFeaturePod {
    /// Feature name relative to the tile (constid index).
    pub feature: i32,
}

const _: () = {
    assert!(std::mem::size_of::<RelPtr<u8>>() == 4);
    assert!(std::mem::size_of::<RelSlice<u8>>() == 8);

    assert!(std::mem::size_of::<BelPinPod>() == 12);
    assert!(std::mem::size_of::<BelDataPod>() == 36);
    assert!(std::mem::size_of::<BelPinRefPod>() == 8);
    assert!(std::mem::size_of::<TileWireDataPod>() == 48);
    assert!(std::mem::size_of::<PipDataPod>() == 24);
    assert!(std::mem::size_of::<FasmFeaturePod>() == 4);
    assert!(std::mem::size_of::<RelTileWireRefPod>() == 6);
    assert!(std::mem::size_of::<NodeShapePod>() == 12);
    assert!(std::mem::size_of::<GroupDataPod>() == 44);
    assert!(std::mem::size_of::<TileTypePod>() == 40);
    assert!(std::mem::size_of::<RelNodeRefPod>() == 6);
    assert!(std::mem::size_of::<TileRoutingShapePod>() == 12);
    assert!(std::mem::size_of::<TileInstPod>() == 16);
    assert!(std::mem::size_of::<PadInfoPod>() == 28);
    assert!(std::mem::size_of::<PackageInfoPod>() == 16);
    assert!(std::mem::size_of::<TimingValue>() == 16);
    assert!(std::mem::size_of::<PipTimingPod>() == 52);
    assert!(std::mem::size_of::<NodeTimingPod>() == 48);
    assert!(std::mem::size_of::<CellPinCombArcPod>() == 20);
    assert!(std::mem::size_of::<CellPinRegArcPod>() == 56);
    assert!(std::mem::size_of::<CellPinTimingPod>() == 24);
    assert!(std::mem::size_of::<CellTimingPod>() == 12);
    assert!(std::mem::size_of::<SpeedGradePod>() == 32);
    assert!(std::mem::size_of::<ConstIdDataPod>() == 12);
    assert!(std::mem::size_of::<ChipInfoPod>() == 84);

    assert!(std::mem::size_of::<CellPortPod>() == 8);
    assert!(std::mem::size_of::<PackingRulePod>() == 40);
    assert!(std::mem::size_of::<ChipExtraDataPod>() == 16);
    assert!(std::mem::size_of::<BelPinFlagPod>() == 8);
    assert!(std::mem::size_of::<BelExtraDataPod>() == 12);
};
